//! Runs the watch use case on a background thread and keeps a log for the UI.

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

use mediasort_application::rename::{ExecResult, RenameAction};
use mediasort_application::watch::{WatchEvent, WatchService};
use mediasort_bootstrap::{Overrides, compose};
use mediasort_infra::settings::Settings;
use mediasort_infra::{LocalFileSystem, SystemClock};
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
    status: WatcherStatus,
    /// Current folders; changes when the settings file changes.
    folders: Arc<Mutex<Vec<String>>>,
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
                folders: r.folders.lock().expect("folders lock").clone(),
                ..r.status.clone()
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

    /// Starts watching `watch.folders` with the current settings. With `config`, the folder
    /// list is re-read from that settings file before each check, so added folders are
    /// picked up without a restart (formats and other settings need a restart).
    pub fn start(
        &self,
        settings: &Settings,
        config: Option<&Path>,
    ) -> Result<WatcherStatus, String> {
        let mut guard = self.running.lock().expect("watcher lock");
        if guard.as_ref().is_some_and(|r| !r.thread.is_finished()) {
            return Err("the watcher is already running".into());
        }
        let folders: Vec<PathBuf> = settings.watch.folders.iter().map(PathBuf::from).collect();
        if folders.is_empty() {
            return Err("no folders to watch: add them in the settings (Watch folders)".into());
        }
        let action: RenameAction = settings.watch.action.parse()?;
        let overrides = Overrides {
            cache_dir: config.map(mediasort_bootstrap::cache_dir),
            ..Default::default()
        };
        let setup = compose(settings, &overrides).map_err(|e| e.to_string())?;
        let interval = Duration::from_secs(settings.watch.interval.max(1));
        let settle = Duration::from_secs(settings.watch.settle);
        let status = WatcherStatus {
            running: true,
            folders: folders.iter().map(|f| f.display().to_string()).collect(),
            action: settings.watch.action.clone(),
            interval: interval.as_secs(),
            settle: settle.as_secs(),
            pending: 0,
        };

        let stop = Arc::new(AtomicBool::new(false));
        let (log, pending, stop_flag) = (self.log.clone(), self.pending.clone(), stop.clone());
        let shared_folders = Arc::new(Mutex::new(status.folders.clone()));
        let thread_folders = shared_folders.clone();
        let config = config.map(Path::to_path_buf);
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
        if let Some(note) = setup.note {
            log.push("info", None, None, note);
        }
        let thread = std::thread::spawn(move || {
            let mut watch = WatchService::new(
                setup.service,
                Arc::new(LocalFileSystem),
                Arc::new(SystemClock),
                settle,
            );
            if let Some(config) = &config {
                watch = watch.with_history(Arc::new(mediasort_bootstrap::history(config)));
            }
            watch = watch.with_post(setup.post);
            let mut folders = folders;
            while !stop_flag.load(Ordering::SeqCst) {
                if let Some(changed) = config.as_deref().and_then(|c| reload_folders(c, &folders)) {
                    let shown: Vec<String> =
                        changed.iter().map(|f| f.display().to_string()).collect();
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
                    *thread_folders.lock().expect("folders lock") = shown;
                    folders = changed;
                }
                let events = watch.tick(&folders, &setup.formats, &setup.options, action);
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
            status: status.clone(),
            folders: shared_folders,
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

/// The folders from the settings file when they differ from `current`.
/// A file that cannot be read keeps the current folders.
fn reload_folders(config: &Path, current: &[PathBuf]) -> Option<Vec<PathBuf>> {
    if !config.exists() {
        return None;
    }
    let settings = mediasort_infra::settings::load(config).ok()?;
    let folders: Vec<PathBuf> = settings.watch.folders.iter().map(PathBuf::from).collect();
    (folders != current).then_some(folders)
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
        mediasort_infra::settings::set(&config, "watch.folders", &settings.watch.folders[0])
            .unwrap();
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
