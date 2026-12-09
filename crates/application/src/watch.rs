//! Use case: watch folders and rename new media files once they are complete.
//!
//! Polling instead of OS file events: it works the same on local disks, SMB/NFS shares (QNAP),
//! Docker volumes and Windows, where change notifications are unreliable or missing.
//! A file counts as complete when its size and modification time did not change for `settle`.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use mediasort_format::RenderOptions;

use crate::history::HistoryService;
use crate::media_files::{MediaKind, companion_video, media_kind};
use crate::ports::{Clock, FileStat, FileSystem};
use crate::postprocess::{PostProcessor, PostReport, created_files};
use crate::rename::{ExecResult, Formats, PlanItem, RenameAction, RenameService};

/// What one check of the folders did.
#[derive(Debug, Clone, PartialEq)]
pub struct WatchEvent {
    pub item: PlanItem,
    pub result: ExecResult,
}

#[derive(Debug, Clone, Copy)]
struct Pending {
    stat: FileStat,
    since: std::time::SystemTime,
}

pub struct WatchService {
    rename: RenameService,
    fs: Arc<dyn FileSystem>,
    clock: Arc<dyn Clock>,
    settle: Duration,
    pending: HashMap<PathBuf, Pending>,
    /// Files already handled (renamed, skipped or shown), with their state at that time.
    /// A file that changes afterwards (replaced by a new download) is handled again.
    handled: HashMap<PathBuf, FileStat>,
    history: Option<Arc<HistoryService>>,
    post: Option<PostProcessor>,
    post_reports: Vec<PostReport>,
}

impl WatchService {
    pub fn new(
        rename: RenameService,
        fs: Arc<dyn FileSystem>,
        clock: Arc<dyn Clock>,
        settle: Duration,
    ) -> Self {
        Self {
            rename,
            fs,
            clock,
            settle,
            pending: HashMap::new(),
            handled: HashMap::new(),
            history: None,
            post: None,
            post_reports: Vec::new(),
        }
    }

    /// Uses new settings (another rename service, file system, post-processing, settle time)
    /// from the next check on. Files waiting to settle and files already handled are kept, so
    /// nothing is renamed twice.
    pub fn reconfigure(
        &mut self,
        rename: RenameService,
        fs: Arc<dyn FileSystem>,
        post: Option<PostProcessor>,
        settle: Duration,
    ) {
        self.rename = rename;
        self.fs = fs;
        self.post = post;
        self.settle = settle;
    }

    /// Runs the post-processing steps after each check that renamed files.
    pub fn with_post(mut self, post: PostProcessor) -> Self {
        self.post = Some(post);
        self
    }

    /// What post-processing did since the last call.
    pub fn take_post_reports(&mut self) -> Vec<PostReport> {
        std::mem::take(&mut self.post_reports)
    }

    /// Records every check that renamed files in the history (origin "watcher").
    pub fn with_history(mut self, history: Arc<HistoryService>) -> Self {
        self.history = Some(history);
        self
    }

    /// Files seen but not complete yet.
    pub fn pending(&self) -> usize {
        self.pending.len()
    }

    /// Checks the folders once and renames the files that became complete.
    pub fn tick(
        &mut self,
        folders: &[PathBuf],
        formats: &Formats,
        options: &RenderOptions,
        action: RenameAction,
    ) -> Vec<WatchEvent> {
        let now = self.clock.now();
        let mut present = HashSet::new();
        for file in self.rename.collect(folders) {
            let Ok(stat) = self.fs.stat(&file) else {
                continue;
            };
            present.insert(file.clone());
            if self.handled.get(&file) == Some(&stat) {
                continue;
            }
            self.handled.remove(&file);
            match self.pending.get(&file) {
                Some(p) if p.stat == stat => {}
                _ => {
                    self.pending.insert(file, Pending { stat, since: now });
                }
            }
        }
        self.pending.retain(|f, _| present.contains(f));
        self.handled.retain(|f, _| present.contains(f));

        let settled: HashSet<PathBuf> = self
            .pending
            .iter()
            .filter(|(_, p)| now.duration_since(p.since).unwrap_or_default() >= self.settle)
            .map(|(f, _)| f.clone())
            .collect();
        let mut ready: Vec<PathBuf> = settled
            .iter()
            .filter(|f| self.companions_settled(f, &settled))
            .cloned()
            .collect();
        if ready.is_empty() {
            return Vec::new();
        }
        ready.sort();

        let plan = self.rename.plan(&ready, formats, options);
        let created = self
            .history
            .as_ref()
            .map(|h| h.missing_dirs(&plan))
            .unwrap_or_default();
        let results = self.rename.execute(&plan, action);
        // A history that cannot be written must not stop the watcher.
        let recorded = self.history.as_ref().and_then(|h| {
            h.record(action, "watcher", &results, created)
                .ok()
                .flatten()
        });
        if let Some(post) = &self.post {
            let reports = post.run(plan.iter().zip(&results), action, folders);
            if let (Some(history), Some(id)) = (&self.history, recorded) {
                let _ = history.add_generated(id, created_files(&reports));
            }
            self.post_reports.extend(reports);
        }
        for file in &ready {
            if let Some(p) = self.pending.remove(file) {
                self.handled.insert(file.clone(), p.stat);
            }
        }
        plan.into_iter()
            .zip(results)
            .map(|(item, result)| WatchEvent { item, result })
            .collect()
    }

    /// A video waits for its subtitles and a subtitle for its video, so both are renamed together
    /// (the subtitle's name depends on the video's media info).
    fn companions_settled(&self, file: &Path, settled: &HashSet<PathBuf>) -> bool {
        let waiting =
            |other: &PathBuf| self.pending.contains_key(other) && !settled.contains(other);
        match media_kind(file) {
            Some(MediaKind::Subtitle) => {
                companion_video(self.fs.as_ref(), file).is_none_or(|video| !waiting(&video))
            }
            _ => {
                let Some(stem) = file
                    .file_stem()
                    .map(|s| format!("{}.", s.to_string_lossy()))
                else {
                    return true;
                };
                !self.pending.keys().any(|other| {
                    other.parent() == file.parent()
                        && media_kind(other) == Some(MediaKind::Subtitle)
                        && other
                            .file_name()
                            .is_some_and(|n| n.to_string_lossy().starts_with(&stem))
                        && waiting(other)
                })
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::resolver::ParsedNameResolver;
    use crate::testing::{InMemoryFileSystem, ManualClock, StubParser, episode_release};
    use mediasort_format::Format;

    const SLASH: RenderOptions = RenderOptions { separator: '/' };

    struct Setup {
        fs: Arc<InMemoryFileSystem>,
        clock: Arc<ManualClock>,
        watch: WatchService,
    }

    fn setup(settle: u64) -> Setup {
        let fs = Arc::new(InMemoryFileSystem::default());
        let clock = Arc::new(ManualClock::default());
        let parser = StubParser::default()
            .with("Dark.S01E01.mkv", episode_release("Dark", 1, 1))
            .with("Dark.S01E01.de.srt", episode_release("Dark", 1, 1))
            .with("Dark.S01E02.mkv", episode_release("Dark", 1, 2));
        let rename = RenameService::new(fs.clone(), Arc::new(parser), Arc::new(ParsedNameResolver));
        let watch = WatchService::new(
            rename,
            fs.clone(),
            clock.clone(),
            Duration::from_secs(settle),
        );
        Setup { fs, clock, watch }
    }

    #[test]
    fn sorted_files_inside_the_watch_folder_are_left_alone() {
        let mut s = setup(0);
        let parser = StubParser::default()
            .with("Dark.S01E01.mkv", episode_release("Dark", 1, 1))
            .with("Dark S01E01.mkv", episode_release("Dark", 1, 1));
        s.watch.rename =
            RenameService::new(s.fs.clone(), Arc::new(parser), Arc::new(ParsedNameResolver));
        s.fs.set_size("/in/Dark.S01E01.mkv", 10);
        let relative = Formats::new(Some(Format::parse("{n}/{n} {s00e00}").unwrap()), None);
        let mut done = Vec::new();
        for _ in 0..4 {
            s.clock.advance(1);
            for event in s.watch.tick(
                &[PathBuf::from("/in")],
                &relative,
                &SLASH,
                RenameAction::Copy,
            ) {
                if let ExecResult::Done { target, .. } = event.result {
                    done.push(target.display().to_string().replace('\\', "/"));
                }
            }
        }
        assert_eq!(done, ["/in/Dark/Dark S01E01.mkv"], "sorted once, not again");
    }

    fn formats() -> Formats {
        Formats::new(
            Some(Format::parse("/tv/{n}/{n} {s00e00}{'.'+lang}").unwrap()),
            None,
        )
    }

    fn tick(s: &mut Setup, action: RenameAction) -> Vec<String> {
        s.watch
            .tick(&[PathBuf::from("/in")], &formats(), &SLASH, action)
            .into_iter()
            .map(|e| match e.result {
                ExecResult::Done { target, .. } | ExecResult::Planned { target, .. } => {
                    target.display().to_string().replace('\\', "/")
                }
                ExecResult::Skipped { reason, .. } => format!("SKIP {reason}"),
                ExecResult::Failed { error, .. } => format!("FAIL {error}"),
            })
            .collect()
    }

    #[test]
    fn new_settings_apply_to_new_files_only() {
        let mut s = setup(0);
        s.fs.set_size("/in/Dark.S01E01.mkv", 10);
        assert_eq!(
            tick(&mut s, RenameAction::Test),
            ["/tv/Dark/Dark S01E01.mkv"]
        );

        let parser = StubParser::default()
            .with("Dark.S01E01.mkv", episode_release("Dark", 1, 1))
            .with("Dark.S01E02.mkv", episode_release("Dark", 1, 2));
        let rename =
            RenameService::new(s.fs.clone(), Arc::new(parser), Arc::new(ParsedNameResolver));
        let post = PostProcessor::new(
            s.fs.clone(),
            crate::postprocess::PostConfig {
                series: vec!["touch".into()],
                ..Default::default()
            },
        );
        s.watch
            .reconfigure(rename, s.fs.clone(), Some(post), Duration::from_secs(0));
        s.clock.advance(1);
        assert!(
            tick(&mut s, RenameAction::Test).is_empty(),
            "handled before"
        );

        s.fs.set_size("/in/Dark.S01E02.mkv", 10);
        s.clock.advance(1);
        assert_eq!(
            tick(&mut s, RenameAction::Move),
            ["/tv/Dark/Dark S01E02.mkv"]
        );
        let reports = s.watch.take_post_reports();
        assert_eq!(reports.len(), 1);
        assert_eq!(reports[0].step, "touch", "the new post-processing ran");
    }

    #[test]
    fn waits_until_file_is_stable() {
        let mut s = setup(60);
        s.fs.set_size("/in/Dark.S01E01.mkv", 100);
        assert!(tick(&mut s, RenameAction::Move).is_empty(), "just seen");
        assert_eq!(s.watch.pending(), 1);

        s.clock.advance(30);
        s.fs.set_size("/in/Dark.S01E01.mkv", 200);
        assert!(tick(&mut s, RenameAction::Move).is_empty(), "still growing");

        s.clock.advance(59);
        assert!(
            tick(&mut s, RenameAction::Move).is_empty(),
            "stable for 59 s only"
        );

        s.clock.advance(1);
        assert_eq!(
            tick(&mut s, RenameAction::Move),
            vec!["/tv/Dark/Dark S01E01.mkv"]
        );
        assert!(
            s.fs.files()
                .contains(&PathBuf::from("/tv/Dark/Dark S01E01.mkv"))
        );
        assert_eq!(s.watch.pending(), 0);
    }

    #[test]
    fn renamed_files_are_recorded_in_the_history() {
        let mut s = setup(0);
        let history = Arc::new(HistoryService::new(
            Arc::new(crate::testing::MemoryHistoryStore::default()),
            s.fs.clone(),
            s.clock.clone(),
        ));
        let watch = setup(0).watch;
        s.watch = std::mem::replace(&mut s.watch, watch).with_history(history.clone());
        s.fs.set_size("/in/Dark.S01E01.mkv", 1);
        assert_eq!(tick(&mut s, RenameAction::Test).len(), 1);
        assert!(
            history.list().unwrap().is_empty(),
            "test mode is not recorded"
        );
        s.fs.set_size("/in/Dark.S01E02.mkv", 1);
        assert_eq!(tick(&mut s, RenameAction::Move).len(), 1);
        let runs = history.list().unwrap();
        assert_eq!(runs.len(), 1);
        assert_eq!(runs[0].origin, "watcher");
        assert_eq!(
            runs[0].created,
            vec![PathBuf::from("/tv/Dark"), PathBuf::from("/tv")]
        );
    }

    #[test]
    fn handles_each_file_once_unless_it_changes() {
        let mut s = setup(0);
        s.fs.set_size("/in/Dark.S01E02.mkv", 5);
        s.fs.set_size("/in/notes.txt", 1);
        assert_eq!(
            tick(&mut s, RenameAction::Test),
            vec!["/tv/Dark/Dark S01E02.mkv"]
        );
        assert!(
            tick(&mut s, RenameAction::Test).is_empty(),
            "test mode: shown once"
        );

        s.fs.set_size("/in/Dark.S01E02.mkv", 6);
        assert_eq!(
            tick(&mut s, RenameAction::Test).len(),
            1,
            "replaced file is handled again"
        );

        s.fs.remove("/in/Dark.S01E02.mkv");
        assert!(tick(&mut s, RenameAction::Test).is_empty());
        s.fs.set_size("/in/Dark.S01E02.mkv", 6);
        assert_eq!(
            tick(&mut s, RenameAction::Test).len(),
            1,
            "file that came back is new"
        );
    }

    #[test]
    fn skipped_files_are_reported_once() {
        let mut s = setup(0);
        s.fs.set_size("/in/holiday.mp4", 5);
        assert_eq!(
            tick(&mut s, RenameAction::Move),
            vec!["SKIP not recognized as an episode or movie"]
        );
        assert!(tick(&mut s, RenameAction::Move).is_empty());
    }

    #[test]
    fn video_and_subtitle_wait_for_each_other() {
        let mut s = setup(10);
        s.fs.set_size("/in/Dark.S01E01.mkv", 100);
        s.clock.advance(5);
        s.fs.set_size("/in/Dark.S01E01.de.srt", 1);
        s.clock.advance(5);
        assert!(tick(&mut s, RenameAction::Move).is_empty(), "first sight");
        s.clock.advance(5);
        s.fs.set_size("/in/Dark.S01E01.de.srt", 2);
        s.clock.advance(5);
        assert!(
            tick(&mut s, RenameAction::Move).is_empty(),
            "video stable, subtitle still changing"
        );
        s.clock.advance(10);
        assert_eq!(
            tick(&mut s, RenameAction::Move),
            vec!["/tv/Dark/Dark S01E01.ger.srt", "/tv/Dark/Dark S01E01.mkv"]
        );
    }

    #[test]
    fn subtitle_without_video_and_missing_folders() {
        let mut s = setup(0);
        s.fs.set_size("/in/Dark.S01E01.de.srt", 1);
        assert_eq!(
            tick(&mut s, RenameAction::Move),
            vec!["/tv/Dark/Dark S01E01.ger.srt"]
        );
        let events = s.watch.tick(
            &[PathBuf::from("/nowhere")],
            &formats(),
            &SLASH,
            RenameAction::Move,
        );
        assert!(events.is_empty());
    }
}
