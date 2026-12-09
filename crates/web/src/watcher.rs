//! Runs the watch use case on a background thread and keeps a log for the UI.

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

use mediasort_application::rename::{ExecResult, RenameAction};
use mediasort_application::watch::{WatchEvent, WatchService};
use mediasort_bootstrap::{Overrides, Setup, compose};
use mediasort_infra::SystemClock;
use mediasort_infra::settings::Settings;
use serde::Serialize;

const LOG_SIZE: usize = 500;

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct LogEntry {
    pub seq: u64,
    pub time: String,
    /// info, move (renamed or planned), skip, fail
    pub kind: &'static str,
    pub source: Option<String>,
    pub target: Option<String>,
    pub message: String,
}

/// Ring buffer of the latest log entries.
#[derive(Debug, Default)]
pub struct Log {
    entries: Mutex<(VecDeque<LogEntry>, u64)>,
}

impl Log {
    pub fn push(
        &self,
        kind: &'static str,
        source: Option<String>,
        target: Option<String>,
        message: impl Into<String>,
    ) {
        let mut guard = self.entries.lock().expect("log lock");
        let (entries, next) = &mut *guard;
        *next += 1;
        entries.push_back(LogEntry {
            seq: *next,
            time: chrono::Local::now().format("%Y-%m-%d %H:%M:%S").to_string(),
            kind,
            source,
            target,
            message: message.into(),
        });
        while entries.len() > LOG_SIZE {
            entries.pop_front();
        }
    }

    fn push_event(&self, event: &WatchEvent) {
        let mut warnings = event.item.warnings.clone();
        if let ExecResult::Done {
            replaced: Some(aside),
            ..
        } = &event.result
        {
            warnings.push(format!(
                "replaced the existing file (kept in {})",
                aside.display()
            ));
        }
        let warnings = warnings.join("; ");
        match &event.result {
            ExecResult::Done { source, target, .. } | ExecResult::Planned { source, target } => {
                self.push(
                    "move",
                    Some(source.display().to_string()),
                    Some(target.display().to_string()),
                    warnings,
                )
            }
            ExecResult::Skipped { source, reason } => self.push(
                "skip",
                Some(source.display().to_string()),
                None,
                reason.clone(),
            ),
            ExecResult::Failed {
                source,
                target,
                error,
            } => self.push(
                "fail",
                Some(source.display().to_string()),
                Some(target.display().to_string()),
                error.clone(),
            ),
        }
    }

    /// Entries newer than `after` (sequence number).
    pub fn since(&self, after: u64) -> Vec<LogEntry> {
        let guard = self.entries.lock().expect("log lock");
        guard.0.iter().filter(|e| e.seq > after).cloned().collect()
    }
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct WatcherStatus {
    pub running: bool,
    pub folders: Vec<String>,
    pub action: String,
    pub interval: u64,
    pub settle: u64,
    /// Files seen but not complete yet.
    pub pending: usize,
}

struct Running {
    stop: Arc<AtomicBool>,
    thread: JoinHandle<()>,
    /// Folders, action and times; change when the settings file changes.
    status: Arc<Mutex<WatcherStatus>>,
}

/// Everything the watcher takes from the settings.
struct Config {
    folders: Vec<PathBuf>,
    action: RenameAction,
    interval: Duration,
    settle: Duration,
    setup: Setup,
}

impl Config {
    fn new(settings: &Settings, config: Option<&Path>) -> Result<Self, String> {
        let action: RenameAction = settings.watch.action.parse()?;
        let overrides = Overrides {
            cache_dir: config.map(mediasort_bootstrap::cache_dir),
            ..Default::default()
        };
        Ok(Self {
            folders: settings.watch.folders.iter().map(PathBuf::from).collect(),
            action,
            interval: Duration::from_secs(settings.watch.interval.max(1)),
            settle: Duration::from_secs(settings.watch.settle),
            setup: compose(settings, &overrides).map_err(|e| e.to_string())?,
        })
    }

    fn status(&self, settings: &Settings) -> WatcherStatus {
        WatcherStatus {
            running: true,
            folders: self
                .folders
                .iter()
                .map(|f| f.display().to_string())
                .collect(),
            action: settings.watch.action.clone(),
            interval: self.interval.as_secs(),
            settle: self.settle.as_secs(),
            pending: 0,
        }
    }
}

/// The settings file's text when it differs from `last` (`None`: unchanged or unreadable).
fn changed_text(config: &Path, last: &Option<String>) -> Option<String> {
    let text = std::fs::read_to_string(config).ok()?;
    (last.as_ref() != Some(&text)).then_some(text)
}

/// Start/stop handle shared by the API handlers.
#[derive(Default)]
pub struct Watcher {
    running: Mutex<Option<Running>>,
    pending: Arc<AtomicUsize>,
    pub log: Arc<Log>,
}

impl Watcher {
    pub fn status(&self) -> WatcherStatus {
        let mut guard = self.running.lock().expect("watcher lock");
        if guard.as_ref().is_some_and(|r| r.thread.is_finished()) {
            *guard = None;
        }
        match guard.as_ref() {
            Some(r) => WatcherStatus {
                pending: self.pending.load(Ordering::SeqCst),
                ..r.status.lock().expect("status lock").clone()
            },
            None => WatcherStatus {
                running: false,
                folders: vec![],
                action: String::new(),
                interval: 0,
                settle: 0,
                pending: 0,
            },
        }
    }

    /// Starts watching `watch.folders` with the current settings. With `config`, that settings
    /// file is checked before each check: when it changed, the watcher uses the new settings
    /// (folders, formats, post-processing, keys …) without a restart.
    pub fn start(
        &self,
        settings: &Settings,
        config: Option<&Path>,
    ) -> Result<WatcherStatus, String> {
        let mut guard = self.running.lock().expect("watcher lock");
        if guard.as_ref().is_some_and(|r| !r.thread.is_finished()) {
            return Err("the watcher is already running".into());
        }
        if settings.watch.folders.is_empty() {
            return Err("no folders to watch: add them in the settings (Watch folders)".into());
        }
        let current = Config::new(settings, config)?;
        let status = current.status(settings);
        let shared = Arc::new(Mutex::new(status.clone()));
        let stop = Arc::new(AtomicBool::new(false));
        let (log, pending, stop_flag) = (self.log.clone(), self.pending.clone(), stop.clone());
        let thread_status = shared.clone();
        let config = config.map(Path::to_path_buf);
        let mut last_text = config
            .as_deref()
            .and_then(|c| std::fs::read_to_string(c).ok());
        log.push(
            "info",
            None,
            None,
            format!(
                "Watching {} (action: {})",
                status.folders.join(", "),
                status.action
            ),
        );
        if let Some(note) = current.setup.note {
            log.push("info", None, None, note);
        }
        let thread = std::thread::spawn(move || {
            let mut watch = WatchService::new(
                current.setup.service,
                current.setup.fs.clone(),
                Arc::new(SystemClock),
                current.settle,
            );
            if let Some(config) = &config {
                watch = watch.with_history(Arc::new(mediasort_bootstrap::history(config)));
            }
            watch = watch.with_post(current.setup.post);
            let (mut formats, mut options) = (current.setup.formats, current.setup.options);
            let (mut folders, mut action, mut interval) =
                (current.folders, current.action, current.interval);
            while !stop_flag.load(Ordering::SeqCst) {
                if let Some((path, text)) = config
                    .as_deref()
                    .and_then(|c| changed_text(c, &last_text).map(|t| (c, t)))
                {
                    last_text = Some(text);
                    let reloaded = mediasort_infra::settings::load(path)
                        .map_err(|e| e.to_string())
                        .and_then(|s| Config::new(&s, Some(path)).map(|c| (c, s)));
                    match reloaded {
                        Ok((new, settings)) => {
                            if new.folders != folders {
                                let shown: Vec<String> = new
                                    .folders
                                    .iter()
                                    .map(|f| f.display().to_string())
                                    .collect();
                                log.push(
                                    "info",
                                    None,
                                    None,
                                    if shown.is_empty() {
                                        "No folders to watch any more".to_string()
                                    } else {
                                        format!("Now watching {}", shown.join(", "))
                                    },
                                );
                            }
                            log.push(
                                "info",
                                None,
                                None,
                                "Settings changed: the watcher uses them now",
                            );
                            *thread_status.lock().expect("status lock") = new.status(&settings);
                            watch.reconfigure(
                                new.setup.service,
                                new.setup.fs,
                                Some(new.setup.post),
                                new.settle,
                            );
                            (formats, options) = (new.setup.formats, new.setup.options);
                            (folders, action, interval) = (new.folders, new.action, new.interval);
                        }
                        Err(e) => log.push(
                            "fail",
                            None,
                            None,
                            format!(
                                "Changed settings not used, the watcher keeps the old ones: {e}"
                            ),
                        ),
                    }
                }
                let events = watch.tick(&folders, &formats, &options, action);
                for event in &events {
                    log.push_event(event);
                }
                for r in watch.take_post_reports() {
                    log.push(
                        if r.ok { "info" } else { "fail" },
                        None,
                        None,
                        format!("Post-processing {} · {}: {}", r.category, r.step, r.message),
                    );
                }
                pending.store(watch.pending(), Ordering::SeqCst);
                let mut waited = Duration::ZERO;
                while waited < interval && !stop_flag.load(Ordering::SeqCst) {
                    std::thread::sleep(Duration::from_millis(100));
                    waited += Duration::from_millis(100);
                }
            }
            log.push("info", None, None, "Watcher stopped");
        });
        *guard = Some(Running {
            stop,
            thread,
            status: shared,
        });
        Ok(status)
    }

    /// Stops after the current check; blocks until the thread has finished.
    pub fn stop(&self) -> WatcherStatus {
        let running = self.running.lock().expect("watcher lock").take();
        if let Some(r) = running {
            r.stop.store(true, Ordering::SeqCst);
            let _ = r.thread.join();
        }
        self.pending.store(0, Ordering::SeqCst);
        self.status()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::time::Instant;

    #[test]
    fn log_keeps_latest_entries() {
        let log = Log::default();
        for i in 0..(LOG_SIZE + 5) {
            log.push("info", None, None, format!("{i}"));
        }
        let all = log.since(0);
        assert_eq!(all.len(), LOG_SIZE);
        assert_eq!(all.last().unwrap().seq, (LOG_SIZE + 5) as u64);
        assert_eq!(log.since(all.last().unwrap().seq - 2).len(), 2);
    }

    #[test]
    fn start_requires_folders_and_valid_action() {
        let watcher = Watcher::default();
        assert!(
            watcher
                .start(&Settings::default(), None)
                .unwrap_err()
                .contains("no folders")
        );
        let mut settings = Settings::default();
        settings.watch.folders = vec!["/x".into()];
        settings.watch.action = "delete".into();
        assert!(
            watcher
                .start(&settings, None)
                .unwrap_err()
                .contains("unknown action")
        );
        settings.watch.action = "test".into();
        settings.formats.movie = "{n".into();
        assert!(
            watcher
                .start(&settings, None)
                .unwrap_err()
                .contains("movie format")
        );
        assert!(!watcher.status().running);
    }

    #[test]
    fn runs_until_stopped_and_logs_moves() {
        let dir = tempfile::tempdir().unwrap();
        let input = dir.path().join("in");
        fs::create_dir_all(&input).unwrap();
        fs::write(input.join("Dark.S01E01.mkv"), b"x").unwrap();
        let mut settings = Settings::default();
        settings.watch.folders = vec![input.display().to_string()];
        settings.watch.settle = 0;
        settings.watch.interval = 1;
        settings.ffprobe.path = "no-such-ffprobe-xyz".into();
        settings.formats.series = format!(
            "{}/{{n}} {{s00e00}}",
            dir.path()
                .join("lib")
                .display()
                .to_string()
                .replace('\\', "/")
        );

        let config = dir.path().join("config.toml");
        for (key, value) in [
            ("watch.folders", settings.watch.folders[0].clone()),
            ("watch.settle", "0".into()),
            ("watch.interval", "1".into()),
            ("ffprobe.path", settings.ffprobe.path.clone()),
            ("formats.series", settings.formats.series.clone()),
        ] {
            mediasort_infra::settings::set(&config, key, &value).unwrap();
        }
        let watcher = Watcher::default();
        let status = watcher.start(&settings, Some(&config)).unwrap();
        assert!(status.running);
        assert!(
            watcher
                .start(&settings, None)
                .unwrap_err()
                .contains("already running")
        );

        let deadline = Instant::now() + Duration::from_secs(10);
        while !watcher.log.since(0).iter().any(|e| e.kind == "move") {
            assert!(
                Instant::now() < deadline,
                "no move logged: {:?}",
                watcher.log.since(0)
            );
            std::thread::sleep(Duration::from_millis(50));
        }
        assert!(dir.path().join("lib").join("Dark S01E01.mkv").exists());
        let moved = watcher
            .log
            .since(0)
            .into_iter()
            .find(|e| e.kind == "move")
            .unwrap();
        // The format uses no media info, so ffprobe is not started (no warning about it).
        assert_eq!(moved.message, "", "{moved:?}");

        // A folder added to the settings file is picked up while running.
        let second = dir.path().join("in2");
        fs::create_dir_all(&second).unwrap();
        fs::write(second.join("Dark.S01E02.mkv"), b"x").unwrap();
        mediasort_infra::settings::add_watch_folder(&config, &second.display().to_string())
            .unwrap();
        while !dir.path().join("lib").join("Dark S01E02.mkv").exists() {
            assert!(
                Instant::now() < deadline,
                "added folder not watched: {:?}",
                watcher.log.since(0)
            );
            std::thread::sleep(Duration::from_millis(50));
        }
        assert_eq!(watcher.status().folders.len(), 2);

        // Other changed settings are used too: here a new post-processing step.
        let mut post = mediasort_infra::settings::load(&config)
            .unwrap()
            .postprocess;
        post.series = vec!["touch".into()];
        mediasort_infra::settings::set_postprocess(&config, &post).unwrap();
        fs::write(second.join("Dark.S01E03.mkv"), b"x").unwrap();
        while !watcher
            .log
            .since(0)
            .iter()
            .any(|e| e.message.starts_with("Post-processing series · touch"))
        {
            assert!(
                Instant::now() < deadline,
                "new step not used: {:?}",
                watcher.log.since(0)
            );
            std::thread::sleep(Duration::from_millis(50));
        }
        assert!(
            watcher
                .log
                .since(0)
                .iter()
                .any(|e| e.message.starts_with("Now watching"))
        );

        let status = watcher.stop();
        assert!(!status.running);
        assert_eq!(
            watcher.log.since(0).last().unwrap().message,
            "Watcher stopped"
        );
        assert!(!watcher.stop().running, "stopping twice is fine");
    }
}
