//! Use case: watch folders and rename new media files once they are complete.
//!
//! Polling instead of OS file events: it works the same on local disks, SMB/NFS shares (QNAP),
//! Docker volumes and Windows, where change notifications are unreliable or missing.
//! A file counts as complete when its size and modification time did not change for `settle`.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use mediasort_format::RenderOptions;

use crate::archive::{ArchiveFileSystem, archive_of, is_archive_file};
use crate::history::HistoryService;
use crate::media_files::{MediaKind, companion_video, media_kind};
use crate::ports::{Clock, FileStat, FileSystem};
use crate::postprocess::{PostProcessor, PostReport, created_files};
use crate::rename::{
    ExecResult, Formats, PlanItem, PlanOutcome, RenameAction, RenameService, SkipReason,
};

/// What one check of the folders did.
#[derive(Debug, Clone, PartialEq)]
pub struct WatchEvent {
    pub item: PlanItem,
    pub result: ExecResult,
}

/// Something a check did besides renaming, e.g. unpacking archives inside an archive.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WatchNote {
    pub ok: bool,
    pub message: String,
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
    /// Unpacks archives inside archives (a split RAR in a tar) once the outer one is complete.
    archives: Option<Arc<ArchiveFileSystem>>,
    nested_pending: HashMap<PathBuf, Pending>,
    nested_done: HashMap<PathBuf, FileStat>,
    notes: Vec<WatchNote>,
    /// Files that found no drive to go to at the last check.
    waiting_drive: HashSet<PathBuf>,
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
            archives: None,
            nested_pending: HashMap::new(),
            nested_done: HashMap::new(),
            notes: Vec::new(),
            waiting_drive: HashSet::new(),
        }
    }

    /// Archives inside archives in the watched folders are unpacked next to them (see
    /// [`ArchiveFileSystem::unpack_nested`]) once the outer archive is complete; the archives
    /// they hold are then renamed like any other.
    pub fn with_archives(mut self, archives: Option<Arc<ArchiveFileSystem>>) -> Self {
        self.archives = archives;
        self
    }

    /// What was done besides renaming since the last call.
    pub fn take_notes(&mut self) -> Vec<WatchNote> {
        std::mem::take(&mut self.notes)
    }

    /// Uses new settings (another rename service, file system, post-processing, settle time)
    /// from the next check on. Files waiting to settle and files already handled are kept, so
    /// nothing is renamed twice.
    pub fn reconfigure(
        &mut self,
        rename: RenameService,
        fs: Arc<dyn FileSystem>,
        post: Option<PostProcessor>,
        archives: Option<Arc<ArchiveFileSystem>>,
        settle: Duration,
    ) {
        self.rename = rename;
        self.fs = fs;
        self.post = post;
        self.archives = archives;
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
        self.pending.len() + self.nested_pending.len()
    }

    /// Unpacks the archives inside complete archives (not in test mode).
    fn unpack_nested(&mut self, folders: &[PathBuf], action: RenameAction) {
        let Some(archives) = self.archives.clone() else {
            return;
        };
        let now = self.clock.now();
        let mut outer = BTreeSet::new();
        for folder in folders.iter().filter(|f| self.fs.is_dir(f)) {
            for file in archives.list_files(folder, true).unwrap_or_default() {
                if let Some((archive, inside)) = archive_of(&file) {
                    if is_archive_file(&inside) {
                        outer.insert(archive);
                    }
                }
            }
        }
        self.nested_pending.retain(|a, _| outer.contains(a));
        self.nested_done.retain(|a, _| outer.contains(a));
        for archive in outer {
            let Ok(stat) = archives.stat(&archive) else {
                continue;
            };
            if self.nested_done.get(&archive) == Some(&stat) {
                continue;
            }
            match self.nested_pending.get(&archive) {
                Some(p) if p.stat == stat => {
                    if now.duration_since(p.since).unwrap_or_default() < self.settle {
                        continue;
                    }
                }
                _ => {
                    self.nested_pending
                        .insert(archive, Pending { stat, since: now });
                    continue;
                }
            }
            self.nested_pending.remove(&archive);
            self.nested_done.insert(archive.clone(), stat);
            let name = archive.display();
            let note = if action == RenameAction::Test {
                WatchNote {
                    ok: true,
                    message: format!(
                        "{name} holds archives: they are unpacked when the action is not test"
                    ),
                }
            } else {
                match archives.unpack_nested(&archive, &mut |_, _| {}) {
                    Ok(folder) => WatchNote {
                        ok: true,
                        message: format!("unpacked the archives in {name} to {}", folder.display()),
                    },
                    Err(e) => WatchNote {
                        ok: false,
                        message: format!("cannot unpack the archives in {name}: {e}"),
                    },
                }
            };
            self.notes.push(note);
        }
    }

    /// Checks the folders once and renames the files that became complete.
    pub fn tick(
        &mut self,
        folders: &[PathBuf],
        formats: &Formats,
        options: &RenderOptions,
        action: RenameAction,
    ) -> Vec<WatchEvent> {
        self.unpack_nested(folders, action);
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
        // Files with no drive to go to wait for one (a NAS that is off, a full disk): they are
        // planned again after the next settle time, reported only the first time.
        let waiting: HashSet<PathBuf> = plan
            .iter()
            .filter(|i| {
                matches!(
                    i.outcome,
                    PlanOutcome::Skip(SkipReason::NoDriveAvailable(_))
                )
            })
            .map(|i| i.source.clone())
            .collect();
        for file in &ready {
            if waiting.contains(file) {
                if let Some(p) = self.pending.get_mut(file) {
                    p.since = now;
                }
            } else if let Some(p) = self.pending.remove(file) {
                self.handled.insert(file.clone(), p.stat);
            }
        }
        let reported = std::mem::take(&mut self.waiting_drive);
        self.waiting_drive = waiting.clone();
        plan.into_iter()
            .zip(results)
            .filter(|(item, _)| {
                !(waiting.contains(&item.source) && reported.contains(&item.source))
            })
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
    fn files_wait_while_no_drive_is_available() {
        let mut s = setup(0);
        let parser = StubParser::default().with("Dark.S01E01.mkv", episode_release("Dark", 1, 1));
        s.watch.rename =
            RenameService::new(s.fs.clone(), Arc::new(parser), Arc::new(ParsedNameResolver))
                .with_drive(Some("/nas".into()));
        s.fs.set_size("/in/Dark.S01E01.mkv", 10);
        let formats = Formats::new(Some(Format::parse("{drive}/{n} {s00e00}").unwrap()), None);
        let tick = |s: &mut Setup| {
            s.clock.advance(1);
            s.watch
                .tick(
                    &[PathBuf::from("/in")],
                    &formats,
                    &SLASH,
                    RenameAction::Move,
                )
                .into_iter()
                .map(|e| match e.result {
                    ExecResult::Done { target, .. } => {
                        target.display().to_string().replace('\\', "/")
                    }
                    other => format!("{other:?}"),
                })
                .collect::<Vec<_>>()
        };
        let first = tick(&mut s);
        assert_eq!(first.len(), 1);
        assert!(first[0].contains("/nas cannot be reached"), "{first:?}");
        assert!(tick(&mut s).is_empty(), "reported once");
        assert_eq!(s.watch.pending(), 1, "still waiting");
        s.fs.set_free("/nas", u64::MAX);
        assert_eq!(tick(&mut s), ["/nas/Dark S01E01.mkv"]);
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
        s.watch.reconfigure(
            rename,
            s.fs.clone(),
            Some(post),
            None,
            Duration::from_secs(0),
        );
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

    /// `/in/Film.tar` holds a split RAR; unpacking writes the entry name.
    struct TarWithRar(Arc<InMemoryFileSystem>);

    impl crate::ports::ArchiveReader for TarWithRar {
        fn entries(
            &self,
            archive: &Path,
        ) -> Result<Vec<crate::ports::ArchiveEntry>, crate::ports::PortError> {
            if archive != Path::new("/in/Film.tar") {
                return Err(crate::ports::PortError("not readable".into()));
            }
            Ok(["film.rar", "film.r00"]
                .map(|name| crate::ports::ArchiveEntry {
                    name: name.into(),
                    size: 8,
                })
                .to_vec())
        }

        fn extract(
            &self,
            _: &Path,
            entry: &str,
            target: &Path,
            _: Option<u64>,
            _: crate::ports::ProgressFn<'_>,
        ) -> Result<(), crate::ports::PortError> {
            self.0.write_file(target, entry.as_bytes()).unwrap();
            Ok(())
        }
    }

    #[test]
    fn archives_inside_archives_are_unpacked_once_complete() {
        let mut s = setup(60);
        s.fs.set_size("/in/Film.tar", 16);
        let archives = Arc::new(ArchiveFileSystem::new(
            s.fs.clone(),
            Arc::new(TarWithRar(s.fs.clone())),
            PathBuf::from("/tmp"),
        ));
        s.watch.archives = Some(archives.clone());

        tick(&mut s, RenameAction::Move);
        assert!(s.watch.take_notes().is_empty(), "waits for the tar");
        assert_eq!(s.watch.pending(), 1);
        s.clock.advance(60);
        tick(&mut s, RenameAction::Test);
        let notes = s.watch.take_notes();
        assert!(
            notes[0]
                .message
                .contains("unpacked when the action is not test"),
            "{notes:?}"
        );
        assert!(!s.fs.exists(Path::new("/in/Film/film.rar")));
        tick(&mut s, RenameAction::Move);
        assert!(s.watch.take_notes().is_empty(), "told once");

        // The tar changes (copied again): now it is unpacked.
        s.fs.set_size("/in/Film.tar", 17);
        tick(&mut s, RenameAction::Move);
        s.clock.advance(60);
        tick(&mut s, RenameAction::Move);
        let notes = s.watch.take_notes();
        assert_eq!(notes.len(), 1);
        assert!(notes[0].ok);
        assert!(
            notes[0]
                .message
                .starts_with("unpacked the archives in /in/Film.tar to /in"),
            "{notes:?}"
        );
        assert!(s.fs.exists(Path::new("/in/Film/film.rar")));
        assert!(archives.is_unpacked(Path::new("/in/Film.tar")));
        s.clock.advance(60);
        tick(&mut s, RenameAction::Move);
        assert!(s.watch.take_notes().is_empty());
        assert_eq!(s.watch.pending(), 0);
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
