//! `mediasort watch`: checks folders periodically and renames new files once they are complete.

use std::io::Write;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Result, anyhow, bail};
use clap::Args;
use mediasort_application::rename::RenameAction;
use mediasort_application::watch::WatchService;
use mediasort_infra::settings::Settings;
use mediasort_infra::{LocalFileSystem, SystemClock};

use crate::rename_cmd::{Counts, ProcessArgs, compose, parse_action, write_item};

#[derive(Args, Debug)]
pub struct WatchArgs {
    /// Folders to watch (default: watch.folders from the settings)
    pub folders: Vec<PathBuf>,

    #[command(flatten)]
    pub process: ProcessArgs,

    /// move, copy, hardlink or test (default: watch.action from the settings)
    #[arg(long, value_parser = parse_action)]
    pub action: Option<RenameAction>,

    /// Seconds between two checks (default: watch.interval)
    #[arg(long)]
    pub interval: Option<u64>,

    /// Seconds a file must stay unchanged before it is renamed (default: watch.settle)
    #[arg(long)]
    pub settle: Option<u64>,

    /// Check once and exit, without waiting for files to settle (for scheduled tasks;
    /// only use it when no downloads are running)
    #[arg(long)]
    pub once: bool,
}

/// Effective watch configuration (arguments over settings).
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct WatchConfig {
    pub folders: Vec<PathBuf>,
    pub action: RenameAction,
    pub interval: Duration,
    pub settle: Duration,
}

pub(crate) fn config(args: &WatchArgs, settings: &Settings) -> Result<WatchConfig> {
    let folders: Vec<PathBuf> = if args.folders.is_empty() {
        settings.watch.folders.iter().map(PathBuf::from).collect()
    } else {
        args.folders.clone()
    };
    if folders.is_empty() {
        bail!(
            "no folders to watch: pass them as arguments or set watch.folders (mediasort config set watch.folders D:\\Downloads)"
        );
    }
    let action = match args.action {
        Some(a) => a,
        None => settings
            .watch
            .action
            .parse()
            .map_err(|e| anyhow!("watch.action in the settings: {e}"))?,
    };
    let settle = if args.once {
        0
    } else {
        args.settle.unwrap_or(settings.watch.settle)
    };
    Ok(WatchConfig {
        folders,
        action,
        interval: Duration::from_secs(args.interval.unwrap_or(settings.watch.interval).max(1)),
        settle: Duration::from_secs(settle),
    })
}

fn timestamp() -> String {
    chrono::Local::now().format("%Y-%m-%d %H:%M:%S").to_string()
}

pub fn run(args: &WatchArgs, settings: &Settings, out: &mut dyn Write) -> Result<()> {
    run_loop(args, settings, out, &mut std::thread::sleep, None)
}

/// The watch loop; `sleep` and `max_checks` make it testable.
pub(crate) fn run_loop(
    args: &WatchArgs,
    settings: &Settings,
    out: &mut dyn Write,
    sleep: &mut dyn FnMut(Duration),
    max_checks: Option<u64>,
) -> Result<()> {
    let config = config(args, settings)?;
    let setup = compose(&args.process, settings)?;
    let fs = Arc::new(LocalFileSystem);
    let mut watch = WatchService::new(setup.service, fs, Arc::new(SystemClock), config.settle);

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
            "Watching {} every {} s; files are renamed after {} s without changes (action: {:?}). Press Ctrl+C to stop.",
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
    out.flush()?;

    let max_checks = if args.once { Some(1) } else { max_checks };
    let mut checks = 0;
    loop {
        let events = watch.tick(
            &config.folders,
            &setup.formats,
            &setup.options,
            config.action,
        );
        let prefix = format!("{} ", timestamp());
        let mut counts = Counts::default();
        for event in &events {
            write_item(
                out,
                &prefix,
                &event.item,
                &event.result,
                config.action,
                args.process.explain,
                &mut counts,
            )?;
        }
        out.flush()?;
        checks += 1;
        if max_checks.is_some_and(|max| checks >= max) {
            return Ok(());
        }
        sleep(config.interval);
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
        let mut settings = Settings::default();
        settings.watch.folders = vec!["D:/in".into()];
        let c = config(&args(&[]), &settings).unwrap();
        assert_eq!(c.folders, vec![PathBuf::from("D:/in")]);
        assert_eq!(c.action, RenameAction::Move);
        assert_eq!((c.interval.as_secs(), c.settle.as_secs()), (30, 60));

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
        assert_eq!(c.folders, vec![PathBuf::from("E:/x")]);
        assert_eq!(c.action, RenameAction::Copy);
        assert_eq!(
            (c.interval.as_secs(), c.settle.as_secs()),
            (1, 5),
            "interval is at least 1 s"
        );

        assert_eq!(
            config(&args(&["--once"]), &settings).unwrap().settle,
            Duration::ZERO
        );
    }

    #[test]
    fn config_errors() {
        let err = config(&args(&[]), &Settings::default()).unwrap_err();
        assert!(err.to_string().contains("no folders to watch"), "{err}");
        let mut settings = Settings::default();
        settings.watch.folders = vec!["D:/in".into()];
        settings.watch.action = "delete".into();
        assert!(
            config(&args(&[]), &settings)
                .unwrap_err()
                .to_string()
                .contains("watch.action")
        );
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
        run_loop(
            &a,
            &Settings::default(),
            &mut out,
            &mut |d| sleeps.push(d),
            Some(3),
        )
        .unwrap();
        let out = String::from_utf8(out).unwrap();
        assert!(out.starts_with("Watching "), "{out}");
        assert_eq!(out.matches("[MOVE] ").count(), 1, "{out}");
        assert!(lib.join("Dark").join("Dark S01E01.mkv").exists());
        assert_eq!(sleeps, vec![Duration::from_secs(30); 2]);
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
        run_loop(
            &a,
            &Settings::default(),
            &mut out,
            &mut |_| panic!("no sleep with --once"),
            None,
        )
        .unwrap();
        let out = String::from_utf8(out).unwrap();
        assert!(out.starts_with("Checking "), "{out}");
        assert!(out.contains("does not exist (yet)"), "{out}");
        assert!(out.contains("Test mode"), "{out}");
    }
}
