//! `mediasort watch`: checks folders periodically and renames new files once they are complete.

use std::io::Write;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use anyhow::{Result, anyhow, bail};
use clap::Args;
use mediasort_application::history::HistoryService;
use mediasort_application::rename::RenameAction;
use mediasort_application::watch::WatchService;
use mediasort_bootstrap::Kind;
use mediasort_infra::SystemClock;
use mediasort_infra::settings::{Settings, WatchFolder};

use crate::rename_cmd::{Counts, ProcessArgs, compose_with, overrides, parse_action, write_item};

#[derive(Args, Debug)]
pub struct WatchArgs {
    /// Folders to watch (default: the enabled folders of the Watcher tab, each with its options)
    pub folders: Vec<PathBuf>,

    #[command(flatten)]
    pub process: ProcessArgs,

    /// move, copy, hardlink or test (default: move, or each folder's action)
    #[arg(long, value_parser = parse_action)]
    pub action: Option<RenameAction>,

    /// Seconds between two checks (default: 30, or each folder's interval)
    #[arg(long)]
    pub interval: Option<u64>,

    /// Seconds a file must stay unchanged before it is renamed (default: 60, or each folder's)
    #[arg(long)]
    pub settle: Option<u64>,

    /// Check once and exit, without waiting for files to settle (for scheduled tasks;
    /// only use it when no downloads are running)
    #[arg(long)]
    pub once: bool,
}

/// One watcher of the loop: folders with their options (arguments over settings).
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct WatchConfig {
    pub folders: Vec<PathBuf>,
    pub action: RenameAction,
    pub interval: Duration,
    pub settle: Duration,
    /// The watched folder from the settings (its kind and formats); `None` for folders given
    /// as arguments.
    pub options: Option<WatchFolder>,
}

/// Folders given as arguments form one watcher; otherwise every enabled folder of the
/// settings is its own watcher.
pub(crate) fn config(args: &WatchArgs, settings: &Settings) -> Result<Vec<WatchConfig>> {
    let settle = |own: u64| {
        if args.once {
            0
        } else {
            args.settle.unwrap_or(own)
        }
    };
    let timing = |action: RenameAction, interval: u64, own_settle: u64| {
        (
            args.action.unwrap_or(action),
            Duration::from_secs(args.interval.unwrap_or(interval).max(1)),
            Duration::from_secs(settle(own_settle)),
        )
    };
    if !args.folders.is_empty() {
        let d = WatchFolder::default();
        let (action, interval, settle) = timing(RenameAction::Move, d.interval, d.settle);
        return Ok(vec![WatchConfig {
            folders: args.folders.clone(),
            action,
            interval,
            settle,
            options: None,
        }]);
    }
    let mut list = Vec::new();
    for w in settings.watch_folders().into_iter().filter(|w| w.enabled) {
        let action: RenameAction = w
            .action
            .parse()
            .map_err(|e| anyhow!("action of the watched folder {}: {e}", w.folder))?;
        let (action, interval, settle) = timing(action, w.interval, w.settle);
        list.push(WatchConfig {
            folders: vec![PathBuf::from(&w.folder)],
            action,
            interval,
            settle,
            options: Some(w),
        });
    }
    if list.is_empty() {
        bail!(
            "no folders to watch: pass them as arguments or add them in the Watcher tab of the web UI (or `mediasort config add-folder D:\\Downloads`)"
        );
    }
    Ok(list)
}

/// An unattended watcher must not run on built-in defaults (relative formats would rename files
/// inside the watched folders): it needs a settings file, or both formats on the command line.
pub(crate) fn require_settings(args: &WatchArgs, config_path: &std::path::Path) -> Result<()> {
    let p = &args.process;
    let formats_given = (p.source.format.is_some() || p.source.format_file.is_some())
        && (p.movie_format.is_some() || p.movie_format_file.is_some())
        && (p.music_format.is_some() || p.music_format_file.is_some());
    if config_path.exists() || formats_given {
        return Ok(());
    }
    bail!(
        "no settings file at {path}
         Create it with `mediasort config init`, set formats.series / formats.movie / formats.music (and tmdb.api_key),          or pass all formats (-f/-F, -m/-M and --music-format).",
        path = config_path.display()
    )
}

fn timestamp() -> String {
    chrono::Local::now().format("%Y-%m-%d %H:%M:%S").to_string()
}

/// Set by Ctrl+C / SIGTERM (`docker stop`); the loop finishes the current check and exits.
static STOP: AtomicBool = AtomicBool::new(false);

pub fn run(
    args: &WatchArgs,
    settings: &Settings,
    history: Option<Arc<HistoryService>>,
    out: &mut dyn Write,
) -> Result<()> {
    // A second handler cannot be installed (only matters in tests); then Ctrl+C just kills.
    let _ = ctrlc::set_handler(|| STOP.store(true, Ordering::SeqCst));
    run_loop(args, settings, history, out, &mut |d| {
        wait_unless_stopped(d, &STOP)
    })
}

/// Sleeps `duration` in small steps; false as soon as `stop` is set.
pub(crate) fn wait_unless_stopped(duration: Duration, stop: &AtomicBool) -> bool {
    let step = Duration::from_millis(200);
    let mut waited = Duration::ZERO;
    while waited < duration {
        if stop.load(Ordering::SeqCst) {
            return false;
        }
        let chunk = step.min(duration - waited);
        std::thread::sleep(chunk);
        waited += chunk;
    }
    !stop.load(Ordering::SeqCst)
}

/// The watch loop. `wait` sleeps between checks and returns false to stop (Ctrl+C, tests).
pub(crate) fn run_loop(
    args: &WatchArgs,
    settings: &Settings,
    history: Option<Arc<HistoryService>>,
    out: &mut dyn Write,
    wait: &mut dyn FnMut(Duration) -> bool,
) -> Result<()> {
    struct Job {
        config: WatchConfig,
        watch: WatchService,
        formats: mediasort_application::rename::Formats,
        options: mediasort_format::RenderOptions,
        /// Time until the next check.
        due: Duration,
    }
    let mut jobs = Vec::new();
    for config in config(args, settings)? {
        let mut o = overrides(&args.process, Kind::Auto)?;
        if let Some(folder) = &config.options {
            o = o
                .for_watch_folder(folder, settings)
                .map_err(|e| anyhow!("{}: {e}", folder.folder))?;
        }
        let setup = compose_with(settings, &o)?;
        let mut watch = WatchService::new(
            setup.service,
            setup.fs,
            Arc::new(SystemClock),
            config.settle,
        );
        if let Some(history) = &history {
            watch = watch.with_history(history.clone());
        }
        watch = watch.with_post(setup.post).with_archives(setup.archives);

        let names: Vec<String> = config
            .folders
            .iter()
            .map(|f| f.display().to_string())
            .collect();
        if args.once {
            writeln!(
                out,
                "Checking {} once (action: {:?}).",
                names.join(", "),
                config.action
            )?;
        } else {
            writeln!(
                out,
                "Watching {} every {} s; files are renamed after {} s without changes (action: {:?}).",
                names.join(", "),
                config.interval.as_secs(),
                config.settle.as_secs(),
                config.action
            )?;
        }
        for folder in &config.folders {
            if !folder.is_dir() {
                writeln!(out, "  ! {} does not exist (yet)", folder.display())?;
            }
        }
        if let Some(note) = setup.note {
            writeln!(out, "{note}")?;
        }
        if config.action == RenameAction::Test {
            writeln!(
                out,
                "Test mode: nothing is changed. Use --action move|copy|hardlink to apply."
            )?;
        }
        jobs.push(Job {
            config,
            watch,
            formats: setup.formats,
            options: setup.options,
            due: Duration::ZERO,
        });
    }
    if !args.once {
        writeln!(out, "Press Ctrl+C to stop.")?;
    }
    out.flush()?;

    loop {
        for job in jobs.iter_mut().filter(|j| j.due.is_zero()) {
            let events = job.watch.tick(
                &job.config.folders,
                &job.formats,
                &job.options,
                job.config.action,
            );
            let prefix = format!("{} ", timestamp());
            let mut counts = Counts::default();
            for event in &events {
                write_item(
                    out,
                    &prefix,
                    &event.item,
                    &event.result,
                    job.config.action,
                    args.process.explain,
                    &mut counts,
                )?;
            }
            for note in job.watch.take_notes() {
                let mark = if note.ok { "[INFO]" } else { "[FAIL]" };
                writeln!(out, "{prefix}{mark} {}", note.message)?;
            }
            let reports = job.watch.take_post_reports();
            crate::rename_cmd::write_post(out, &prefix, &reports)?;
            job.due = job.config.interval;
        }
        out.flush()?;
        if args.once {
            return Ok(());
        }
        let sleep = jobs
            .iter()
            .map(|j| j.due)
            .min()
            .unwrap_or(Duration::from_secs(1));
        if !wait(sleep) {
            writeln!(out, "{} Stopped.", timestamp())?;
            out.flush()?;
            return Ok(());
        }
        for job in &mut jobs {
            job.due = job.due.saturating_sub(sleep);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::commands::{Cli, Command};
    use clap::Parser;
    use std::fs;
    use std::path::Path;

    fn args(list: &[&str]) -> WatchArgs {
        let cli = Cli::try_parse_from(
            ["mediasort", "watch"]
                .into_iter()
                .chain(list.iter().copied()),
        )
        .unwrap();
        match cli.command {
            Command::Watch(a) => a,
            other => panic!("unexpected {other:?}"),
        }
    }

    fn s(p: &Path) -> &str {
        p.to_str().unwrap()
    }

    #[test]
    fn config_prefers_arguments_over_settings() {
        let settings = Settings {
            watchers: vec![
                WatchFolder {
                    action: "copy".into(),
                    interval: 10,
                    settle: 20,
                    kind: "movie".into(),
                    ..WatchFolder::new("D:/in")
                },
                WatchFolder {
                    enabled: false,
                    ..WatchFolder::new("D:/stopped")
                },
                WatchFolder::new("D:/other"),
            ],
            ..Default::default()
        };
        let c = config(&args(&[]), &settings).unwrap();
        assert_eq!(c.len(), 2, "stopped folders are left out");
        assert_eq!(c[0].folders, vec![PathBuf::from("D:/in")]);
        assert_eq!(c[0].action, RenameAction::Copy);
        assert_eq!((c[0].interval.as_secs(), c[0].settle.as_secs()), (10, 20));
        assert_eq!(c[0].options.as_ref().unwrap().kind, "movie");
        assert_eq!(c[1].action, RenameAction::Move);
        assert_eq!((c[1].interval.as_secs(), c[1].settle.as_secs()), (30, 60));

        let c = config(&args(&["--action", "test", "--settle", "5"]), &settings).unwrap();
        assert_eq!(c[0].action, RenameAction::Test);
        assert_eq!(c[0].settle.as_secs(), 5);

        let c = config(
            &args(&[
                "E:/x",
                "--action",
                "copy",
                "--interval",
                "0",
                "--settle",
                "5",
            ]),
            &settings,
        )
        .unwrap();
        assert_eq!(c.len(), 1);
        assert_eq!(c[0].folders, vec![PathBuf::from("E:/x")]);
        assert_eq!(c[0].action, RenameAction::Copy);
        assert_eq!(c[0].options, None);
        assert_eq!(
            (c[0].interval.as_secs(), c[0].settle.as_secs()),
            (1, 5),
            "interval is at least 1 s"
        );

        assert_eq!(
            config(&args(&["--once"]), &settings).unwrap()[0].settle,
            Duration::ZERO
        );
    }

    #[test]
    fn config_errors() {
        let err = config(&args(&[]), &Settings::default()).unwrap_err();
        assert!(err.to_string().contains("no folders to watch"), "{err}");
        let settings = Settings {
            watchers: vec![WatchFolder {
                action: "delete".into(),
                ..WatchFolder::new("D:/in")
            }],
            ..Default::default()
        };
        assert!(
            config(&args(&[]), &settings)
                .unwrap_err()
                .to_string()
                .contains("action of the watched folder D:/in")
        );
    }

    #[test]
    fn folders_from_the_settings_use_their_own_formats() {
        let dir = tempfile::tempdir().unwrap();
        let input = dir.path().join("in");
        fs::create_dir_all(&input).unwrap();
        fs::write(input.join("Dark.S01E01.mkv"), b"x").unwrap();
        let lib = dir.path().join("lib");
        let settings = Settings {
            watchers: vec![WatchFolder {
                series_format: format!("{}/own/{{n}} {{s00e00}}", s(&lib).replace('\\', "/")),
                ..WatchFolder::new(s(&input))
            }],
            ..Default::default()
        };
        let a = args(&["--once", "--offline", "--no-media-info"]);
        let mut out = Vec::new();
        run_loop(&a, &settings, None, &mut out, &mut |_| {
            panic!("no sleep with --once")
        })
        .unwrap();
        let out = String::from_utf8(out).unwrap();
        assert!(lib.join("own").join("Dark S01E01.mkv").exists(), "{out}");
    }

    #[test]
    fn loop_renames_files_after_they_settle() {
        let dir = tempfile::tempdir().unwrap();
        let input = dir.path().join("in");
        fs::create_dir_all(&input).unwrap();
        fs::write(input.join("Dark.S01E01.mkv"), b"x").unwrap();
        let lib = dir.path().join("lib");
        let format = format!("{}/{{n}}/{{n}} {{s00e00}}", s(&lib).replace('\\', "/"));
        let a = args(&[
            s(&input),
            "--offline",
            "--no-media-info",
            "--action",
            "move",
            "--settle",
            "0",
            "-f",
            &format,
        ]);

        let mut out = Vec::new();
        let mut sleeps = Vec::new();
        run_loop(&a, &Settings::default(), None, &mut out, &mut |d| {
            sleeps.push(d);
            sleeps.len() < 3
        })
        .unwrap();
        let out = String::from_utf8(out).unwrap();
        assert!(out.starts_with("Watching "), "{out}");
        assert!(out.contains("Press Ctrl+C"), "{out}");
        assert_eq!(out.matches("[MOVE] ").count(), 1, "{out}");
        assert!(lib.join("Dark").join("Dark S01E01.mkv").exists());
        assert_eq!(sleeps, vec![Duration::from_secs(30); 3]);
        assert!(out.trim_end().ends_with("Stopped."), "{out}");
    }

    #[test]
    fn once_checks_a_single_time_and_reports_missing_folders() {
        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("missing");
        let a = args(&[
            s(&missing),
            "--once",
            "--offline",
            "--action",
            "test",
            "-f",
            "{n}",
        ]);
        let mut out = Vec::new();
        run_loop(&a, &Settings::default(), None, &mut out, &mut |_| {
            panic!("no sleep with --once")
        })
        .unwrap();
        let out = String::from_utf8(out).unwrap();
        assert!(out.starts_with("Checking "), "{out}");
        assert!(out.contains("does not exist (yet)"), "{out}");
        assert!(out.contains("Test mode"), "{out}");
    }

    #[test]
    fn watch_requires_settings_or_formats() {
        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("config.toml");
        let err = require_settings(&args(&["D:/in"]), &missing).unwrap_err();
        assert!(err.to_string().contains("no settings file"), "{err}");
        assert!(
            require_settings(&args(&["D:/in", "-f", "{n}"]), &missing).is_err(),
            "movie format missing"
        );
        assert!(
            require_settings(&args(&["D:/in", "-f", "{n}", "-m", "{ny}"]), &missing).is_err(),
            "music would use the relative default"
        );
        assert!(
            require_settings(
                &args(&[
                    "D:/in",
                    "-f",
                    "{n}",
                    "-m",
                    "{ny}",
                    "--music-format",
                    "/m/{t}"
                ]),
                &missing
            )
            .is_ok()
        );
        fs::write(&missing, "").unwrap();
        assert!(require_settings(&args(&["D:/in"]), &missing).is_ok());

        let cli = Cli::try_parse_from([
            "mediasort",
            "--config",
            s(&dir.path().join("none.toml")),
            "watch",
            "D:/in",
        ])
        .unwrap();
        let err = crate::commands::run(cli, &mut Vec::new()).unwrap_err();
        assert!(err.to_string().contains("config init"), "{err}");
    }

    #[test]
    fn wait_stops_early_when_flag_is_set() {
        let flag = AtomicBool::new(false);
        let start = std::time::Instant::now();
        assert!(wait_unless_stopped(Duration::from_millis(50), &flag));
        flag.store(true, Ordering::SeqCst);
        assert!(!wait_unless_stopped(Duration::from_secs(60), &flag));
        assert!(start.elapsed() < Duration::from_secs(5));
    }
}
