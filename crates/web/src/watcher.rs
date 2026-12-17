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
use mediasort_infra::settings::{Settings, WatchFolder, same_folder};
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

/// One watched folder as the UI shows it: its options from the settings and its state.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct FolderStatus {
    #[serde(flatten)]
    pub options: WatchFolder,
    /// Watched right now.
    pub running: bool,
    /// Files seen but not complete yet.
    pub pending: usize,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct WatcherStatus {
    /// At least one folder is watched right now.
    pub running: bool,
    /// Every folder from the settings, watched or not.
    pub folders: Vec<FolderStatus>,
}

struct Running {
    folder: String,
    stop: Arc<AtomicBool>,
    thread: JoinHandle<()>,
    pending: Arc<AtomicUsize>,
}

/// Everything one folder's watcher takes from the settings.
struct Config {
    action: RenameAction,
    interval: Duration,
    settle: Duration,
    setup: Setup,
}

impl Config {
    fn new(
        settings: &Settings,
        folder: &WatchFolder,
        config: Option<&Path>,
    ) -> Result<Self, String> {
        let action: RenameAction = folder.action.parse()?;
        let overrides = Overrides {
            cache_dir: config.map(mediasort_bootstrap::cache_dir),
            ..Default::default()
        }
        .for_watch_folder(folder, settings)?;
        Ok(Self {
            action,
            interval: Duration::from_secs(folder.interval.max(1)),
            settle: Duration::from_secs(folder.settle),
            setup: compose(settings, &overrides).map_err(|e| e.to_string())?,
        })
    }
}

/// The settings without the watched folders: a change there concerns every folder.
fn shared(settings: &Settings) -> Settings {
    Settings {
        watchers: Vec::new(),
        watch: Default::default(),
        ..settings.clone()
    }
}

fn find(settings: &Settings, folder: &str) -> Option<WatchFolder> {
    settings
        .watch_folders()
        .into_iter()
        .find(|w| same_folder(&w.folder, folder))
}

/// Starts and stops the watched folders; shared by the API handlers. Every folder runs on
/// its own thread with its own options.
#[derive(Default)]
pub struct Watcher {
    running: Mutex<Vec<Running>>,
    pub log: Arc<Log>,
}

impl Watcher {
    fn running_list(&self) -> std::sync::MutexGuard<'_, Vec<Running>> {
        let mut guard = self.running.lock().expect("watcher lock");
        guard.retain(|r| !r.thread.is_finished());
        guard
    }

    /// Number of folders watched right now.
    pub fn running_count(&self) -> usize {
        self.running_list().len()
    }

    fn is_running(&self, folder: &str) -> bool {
        self.running_list()
            .iter()
            .any(|r| same_folder(&r.folder, folder))
    }

    /// The folders from the settings with their state.
    pub fn status(&self, settings: &Settings) -> WatcherStatus {
        let guard = self.running_list();
        let folders = settings
            .watch_folders()
            .into_iter()
            .map(|options| {
                let running = guard
                    .iter()
                    .find(|r| same_folder(&r.folder, &options.folder));
                FolderStatus {
                    running: running.is_some(),
                    pending: running.map_or(0, |r| r.pending.load(Ordering::SeqCst)),
                    options,
                }
            })
            .collect();
        WatcherStatus {
            running: !guard.is_empty(),
            folders,
        }
    }

    /// Starts every enabled folder that is not watched yet; returns how many were started.
    /// A folder that cannot start is logged and does not keep the others from starting.
    pub fn start_all(&self, settings: &Settings, config: Option<&Path>) -> Result<usize, String> {
        let folders: Vec<WatchFolder> = settings
            .watch_folders()
            .into_iter()
            .filter(|w| w.enabled)
            .collect();
        if folders.is_empty() {
            return Err("no folders to watch: add one in the Watcher tab".into());
        }
        let mut started = 0;
        let mut errors = Vec::new();
        for folder in &folders {
            if self.is_running(&folder.folder) {
                continue;
            }
            match self.start(settings, folder, config) {
                Ok(()) => started += 1,
                Err(e) => {
                    self.log
                        .push("fail", None, None, format!("{}: {e}", folder.folder));
                    errors.push(format!("{}: {e}", folder.folder));
                }
            }
        }
        if started == 0 && !errors.is_empty() {
            return Err(errors.join("; "));
        }
        Ok(started)
    }

    /// Brings one folder in line with the settings: watches it when it is enabled, stops it
    /// when it is stopped or removed. A running folder keeps running when only its options
    /// changed (it picks them up at its next check).
    pub fn apply(
        &self,
        settings: &Settings,
        folder: &str,
        config: Option<&Path>,
    ) -> Result<(), String> {
        match find(settings, folder) {
            Some(w) if w.enabled => {
                if self.is_running(&w.folder) {
                    Ok(())
                } else {
                    self.start(settings, &w, config)
                }
            }
            _ => {
                self.stop_folder(folder);
                Ok(())
            }
        }
    }

    /// Watches one folder. With `config`, that settings file is checked before each check:
    /// when it changed, the folder uses the new settings (its options, formats,
    /// post-processing, keys …) without a restart, and stops when it was stopped or removed.
    fn start(
        &self,
        settings: &Settings,
        folder: &WatchFolder,
        config: Option<&Path>,
    ) -> Result<(), String> {
        let current = Config::new(settings, folder, config)?;
        let name = folder.folder.clone();
        let stop = Arc::new(AtomicBool::new(false));
        let pending = Arc::new(AtomicUsize::new(0));
        let (log, thread_pending, stop_flag) = (self.log.clone(), pending.clone(), stop.clone());
        let config = config.map(Path::to_path_buf);
        let mut last_text = config
            .as_deref()
            .and_then(|c| std::fs::read_to_string(c).ok());
        let mut last = (shared(settings), folder.clone());
        log.push(
            "info",
            None,
            None,
            format!(
                "Watching {} ({}, every {} s)",
                folder.folder,
                folder.action,
                current.interval.as_secs()
            ),
        );
        if let Some(note) = current.setup.note {
            log.push("info", None, None, note);
        }
        let thread_name = name.clone();
        let thread = std::thread::spawn(move || {
            let name = thread_name;
            let folders = vec![PathBuf::from(&name)];
            let mut watch = WatchService::new(
                current.setup.service,
                current.setup.fs.clone(),
                Arc::new(SystemClock),
                current.settle,
            );
            if let Some(config) = &config {
                watch = watch.with_history(Arc::new(mediasort_bootstrap::history(config)));
            }
            watch = watch
                .with_post(current.setup.post)
                .with_archives(current.setup.archives);
            let (mut formats, mut options) = (current.setup.formats, current.setup.options);
            let (mut action, mut interval) = (current.action, current.interval);
            while !stop_flag.load(Ordering::SeqCst) {
                if let Some((path, text)) = config
                    .as_deref()
                    .and_then(|c| changed_text(c, &last_text).map(|t| (c, t)))
                {
                    last_text = Some(text);
                    match mediasort_infra::settings::load(path) {
                        Ok(settings) => match find(&settings, &name) {
                            Some(own) if own.enabled => {
                                let now = (shared(&settings), own);
                                if now != last {
                                    match Config::new(&settings, &now.1, Some(path)) {
                                        Ok(new) => {
                                            log.push(
                                                "info",
                                                None,
                                                None,
                                                format!("{name}: uses the changed settings"),
                                            );
                                            watch.reconfigure(
                                                new.setup.service,
                                                new.setup.fs,
                                                Some(new.setup.post),
                                                new.setup.archives,
                                                new.settle,
                                            );
                                            (formats, options) =
                                                (new.setup.formats, new.setup.options);
                                            (action, interval) = (new.action, new.interval);
                                            last = now;
                                        }
                                        Err(e) => log.push(
                                            "fail",
                                            None,
                                            None,
                                            format!(
                                                "{name}: changed settings not used, keeps the old ones: {e}"
                                            ),
                                        ),
                                    }
                                }
                            }
                            _ => break,
                        },
                        Err(e) => log.push(
                            "fail",
                            None,
                            None,
                            format!("{name}: changed settings not used, keeps the old ones: {e}"),
                        ),
                    }
                }
                let events = watch.tick(&folders, &formats, &options, action);
                for event in &events {
                    log.push_event(event);
                }
                for note in watch.take_notes() {
                    log.push(
                        if note.ok { "info" } else { "fail" },
                        None,
                        None,
                        note.message,
                    );
                }
                for r in watch.take_post_reports() {
                    log.push(
                        if r.ok { "info" } else { "fail" },
                        None,
                        None,
                        format!("Post-processing {} · {}: {}", r.category, r.step, r.message),
                    );
                }
                thread_pending.store(watch.pending(), Ordering::SeqCst);
                let mut waited = Duration::ZERO;
                while waited < interval && !stop_flag.load(Ordering::SeqCst) {
                    std::thread::sleep(Duration::from_millis(100));
                    waited += Duration::from_millis(100);
                }
            }
            log.push("info", None, None, format!("Stopped watching {name}"));
        });
        self.running_list().push(Running {
            folder: name,
            stop,
            thread,
            pending,
        });
        Ok(())
    }

    /// Stops one folder after its current check; blocks until its thread has finished.
    pub fn stop_folder(&self, folder: &str) {
        let stopped: Vec<Running> = {
            let mut guard = self.running.lock().expect("watcher lock");
            let (stop, keep) = std::mem::take(&mut *guard)
                .into_iter()
                .partition(|r| same_folder(&r.folder, folder));
            *guard = keep;
            stop
        };
        join(stopped);
    }

    /// Stops every folder after its current check; blocks until all threads have finished.
    pub fn stop_all(&self) {
        let stopped = std::mem::take(&mut *self.running.lock().expect("watcher lock"));
        join(stopped);
    }
}

fn join(stopped: Vec<Running>) {
    for r in &stopped {
        r.stop.store(true, Ordering::SeqCst);
    }
    for r in stopped {
        let _ = r.thread.join();
    }
}

/// The settings file's text when it differs from `last` (`None`: unchanged or unreadable).
fn changed_text(config: &Path, last: &Option<String>) -> Option<String> {
    let text = std::fs::read_to_string(config).ok()?;
    (last.as_ref() != Some(&text)).then_some(text)
}

#[cfg(test)]
mod tests {
    use super::*;
    use mediasort_infra::settings::{add_watch_folder, load, update_watch_folder};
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
    fn start_requires_folders_and_valid_options() {
        let watcher = Watcher::default();
        assert!(
            watcher
                .start_all(&Settings::default(), None)
                .unwrap_err()
                .contains("no folders")
        );
        let mut settings = Settings {
            watchers: vec![WatchFolder {
                action: "delete".into(),
                ..WatchFolder::new("/x")
            }],
            ..Default::default()
        };
        assert!(
            watcher
                .start_all(&settings, None)
                .unwrap_err()
                .contains("unknown action")
        );
        settings.watchers[0].action = "test".into();
        settings.watchers[0].movie_format = "{n".into();
        assert!(
            watcher
                .start_all(&settings, None)
                .unwrap_err()
                .contains("movie format")
        );
        settings.watchers[0].enabled = false;
        assert!(
            watcher
                .start_all(&settings, None)
                .unwrap_err()
                .contains("no folders")
        );
        assert!(!watcher.status(&settings).running);
    }

    fn wait_for(what: &str, deadline: Instant, watcher: &Watcher, done: impl Fn() -> bool) {
        while !done() {
            assert!(
                Instant::now() < deadline,
                "{what}: {:?}",
                watcher.log.since(0)
            );
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    #[test]
    fn every_folder_runs_with_its_own_options() {
        let dir = tempfile::tempdir().unwrap();
        let lib = dir.path().join("lib");
        let slash = |p: &Path| p.display().to_string().replace('\\', "/");
        let (tv, movies) = (dir.path().join("tv"), dir.path().join("movies"));
        fs::create_dir_all(&tv).unwrap();
        fs::create_dir_all(&movies).unwrap();
        fs::write(tv.join("Dark.S01E01.mkv"), b"x").unwrap();

        let config = dir.path().join("config.toml");
        mediasort_infra::settings::set(&config, "ffprobe.path", "no-such-ffprobe-xyz").unwrap();
        mediasort_infra::settings::set(
            &config,
            "formats.series",
            &format!("{}/{{n}} {{s00e00}}", slash(&lib)),
        )
        .unwrap();
        for folder in [&tv, &movies] {
            add_watch_folder(&config, &folder.display().to_string()).unwrap();
        }
        let fast = |folder: &Path| WatchFolder {
            interval: 1,
            settle: 0,
            ..WatchFolder::new(&folder.display().to_string())
        };
        update_watch_folder(&config, &fast(&tv)).unwrap();
        // The movie folder sorts everything as series with its own format.
        update_watch_folder(
            &config,
            &WatchFolder {
                kind: "series".into(),
                series_format: format!("{}/own/{{n}} {{s00e00}}", slash(&lib)),
                enabled: false,
                ..fast(&movies)
            },
        )
        .unwrap();

        let watcher = Watcher::default();
        let settings = load(&config).unwrap();
        assert_eq!(watcher.start_all(&settings, Some(&config)).unwrap(), 1);
        let status = watcher.status(&settings);
        assert!(status.running);
        assert_eq!(
            status.folders.iter().map(|f| f.running).collect::<Vec<_>>(),
            [true, false]
        );

        let deadline = Instant::now() + Duration::from_secs(15);
        wait_for("tv not sorted", deadline, &watcher, || {
            lib.join("Dark S01E01.mkv").exists()
        });
        let moved = watcher
            .log
            .since(0)
            .into_iter()
            .find(|e| e.kind == "move")
            .unwrap();
        // The format uses no media info, so ffprobe is not started (no warning about it).
        assert_eq!(moved.message, "", "{moved:?}");

        // Starting the second folder.
        fs::write(movies.join("Dark.S01E02.mkv"), b"x").unwrap();
        let mut second = load(&config).unwrap().watchers[1].clone();
        second.enabled = true;
        update_watch_folder(&config, &second).unwrap();
        watcher
            .apply(&load(&config).unwrap(), &second.folder, Some(&config))
            .unwrap();
        wait_for("own format not used", deadline, &watcher, || {
            lib.join("own").join("Dark S01E02.mkv").exists()
        });
        assert_eq!(watcher.running_count(), 2);

        // Changed settings are used while running: here a new post-processing step.
        let mut post = load(&config).unwrap().postprocess;
        post.series = vec!["touch".into()];
        mediasort_infra::settings::set_postprocess(&config, &post).unwrap();
        fs::write(tv.join("Dark.S01E03.mkv"), b"x").unwrap();
        wait_for("new step not used", deadline, &watcher, || {
            watcher
                .log
                .since(0)
                .iter()
                .any(|e| e.message.starts_with("Post-processing series · touch"))
        });

        // Stopping one folder keeps the other running.
        second.enabled = false;
        update_watch_folder(&config, &second).unwrap();
        watcher
            .apply(&load(&config).unwrap(), &second.folder, Some(&config))
            .unwrap();
        assert_eq!(watcher.running_count(), 1);

        watcher.stop_all();
        assert_eq!(watcher.running_count(), 0);
        assert!(
            watcher
                .log
                .since(0)
                .last()
                .unwrap()
                .message
                .starts_with("Stopped watching")
        );
        watcher.stop_all();
    }
}
