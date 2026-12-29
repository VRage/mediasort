//! Use case: remember what was renamed (one entry per run) and undo a run.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::UNIX_EPOCH;

use crate::ports::{Clock, FileSystem, PhotoEditor, PortError};
use crate::postprocess::{PostReport, created_files};
use crate::rename::{ExecResult, PlanItem, PlanOutcome, RenameAction};

/// One file of a run: where it came from and where it went.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HistoryFile {
    pub from: PathBuf,
    pub to: PathBuf,
    /// The file that was at `to` before and was set aside (undo puts it back).
    pub replaced: Option<PathBuf>,
}

/// One executed rename run (Apply in the UI, one watcher check, one `rename` call).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HistoryRun {
    /// Unique, increasing (milliseconds since 1970 when it was recorded).
    pub id: u64,
    /// Seconds since 1970.
    pub time: u64,
    pub action: RenameAction,
    /// Who renamed: "rename" (UI), "watcher", "cli" …
    pub origin: String,
    pub files: Vec<HistoryFile>,
    /// Folders the run created; undo removes them again when they are empty.
    pub created: Vec<PathBuf>,
    /// Files post-processing created (playlists …); undo deletes them.
    pub generated: Vec<PathBuf>,
    /// Photos and songs whose metadata was changed, and where their original data is kept.
    pub edited: Vec<(PathBuf, PathBuf)>,
    /// When the run was undone (seconds since 1970).
    pub undone: Option<u64>,
}

/// What the history file stores, line by line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HistoryRecord {
    Run(HistoryRun),
    Undo {
        run: u64,
        time: u64,
    },
    /// Files post-processing created for a run (recorded after it).
    Generated {
        run: u64,
        files: Vec<PathBuf>,
    },
    /// Photos and songs post-processing changed, with their kept original data (recorded after the run).
    Edited {
        run: u64,
        files: Vec<(PathBuf, PathBuf)>,
    },
}

/// Persistent, append-only storage of the history.
pub trait HistoryStore: Send + Sync {
    fn append(&self, record: &HistoryRecord) -> Result<(), PortError>;
    /// All records in the order they were appended.
    fn load(&self) -> Result<Vec<HistoryRecord>, PortError>;
}

/// What undo did with one file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UndoStatus {
    /// Moved back to where it came from.
    Restored,
    /// The copy or hard link was deleted (the original is still there).
    Removed,
    Skipped(String),
    Failed(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UndoResult {
    pub file: HistoryFile,
    pub status: UndoStatus,
}

pub struct HistoryService {
    store: Arc<dyn HistoryStore>,
    fs: Arc<dyn FileSystem>,
    clock: Arc<dyn Clock>,
    photos: Option<Arc<dyn PhotoEditor>>,
    last_id: Mutex<u64>,
}

impl HistoryService {
    pub fn new(
        store: Arc<dyn HistoryStore>,
        fs: Arc<dyn FileSystem>,
        clock: Arc<dyn Clock>,
    ) -> Self {
        Self {
            store,
            fs,
            clock,
            photos: None,
            last_id: Mutex::new(0),
        }
    }

    /// Lets undo put removed photo metadata back.
    pub fn with_photo_editor(mut self, editor: Arc<dyn PhotoEditor>) -> Self {
        self.photos = Some(editor);
        self
    }

    fn now_millis(&self) -> u64 {
        self.clock
            .now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_millis() as u64)
    }

    /// Folders the plan will create (call before executing it), deepest first.
    pub fn missing_dirs(&self, plan: &[PlanItem]) -> Vec<PathBuf> {
        let mut missing = BTreeSet::new();
        for item in plan {
            if let PlanOutcome::Rename { target, .. } = &item.outcome {
                let mut dir = target.parent();
                while let Some(d) = dir.filter(|d| !d.as_os_str().is_empty()) {
                    if self.fs.exists(d) {
                        break;
                    }
                    missing.insert(d.to_path_buf());
                    dir = d.parent();
                }
            }
        }
        deepest_first(missing)
    }

    /// Stores the files a run renamed. Nothing is stored in test mode or when nothing was done.
    pub fn record(
        &self,
        action: RenameAction,
        origin: &str,
        results: &[ExecResult],
        created: Vec<PathBuf>,
    ) -> Result<Option<u64>, PortError> {
        let files: Vec<HistoryFile> = results
            .iter()
            .filter_map(|r| match r {
                ExecResult::Done {
                    source,
                    target,
                    replaced,
                } => Some(HistoryFile {
                    from: source.clone(),
                    to: target.clone(),
                    replaced: replaced.clone(),
                }),
                _ => None,
            })
            .collect();
        if action == RenameAction::Test || files.is_empty() {
            return Ok(None);
        }
        let now = self.now_millis();
        let id = {
            let mut last = self.last_id.lock().expect("history id lock");
            *last = now.max(*last + 1);
            *last
        };
        let created = created.into_iter().filter(|d| self.fs.is_dir(d)).collect();
        self.store.append(&HistoryRecord::Run(HistoryRun {
            id,
            time: now / 1000,
            action,
            origin: origin.to_string(),
            files,
            created,
            generated: vec![],
            edited: vec![],
            undone: None,
        }))?;
        Ok(Some(id))
    }

    /// Adds the files post-processing created for a run, so undo deletes them too.
    pub fn add_generated(&self, run: u64, files: Vec<PathBuf>) -> Result<(), PortError> {
        if files.is_empty() {
            return Ok(());
        }
        self.store.append(&HistoryRecord::Generated { run, files })
    }

    /// Adds what post-processing did for a run (files created, photos changed), so undo can
    /// revert it.
    pub fn add_post(&self, run: u64, reports: &[PostReport]) -> Result<(), PortError> {
        let files: Vec<_> = reports.iter().flat_map(|r| r.edited.clone()).collect();
        if !files.is_empty() {
            self.store.append(&HistoryRecord::Edited { run, files })?;
        }
        self.add_generated(run, created_files(reports))
    }

    /// All runs, newest first, with their undo state.
    pub fn list(&self) -> Result<Vec<HistoryRun>, PortError> {
        let mut runs: Vec<HistoryRun> = Vec::new();
        for record in self.store.load()? {
            match record {
                HistoryRecord::Run(run) => runs.push(run),
                HistoryRecord::Undo { run, time } => {
                    if let Some(r) = runs.iter_mut().find(|r| r.id == run) {
                        r.undone = Some(time);
                    }
                }
                HistoryRecord::Generated { run, files } => {
                    if let Some(r) = runs.iter_mut().find(|r| r.id == run) {
                        r.generated.extend(files);
                    }
                }
                HistoryRecord::Edited { run, files } => {
                    if let Some(r) = runs.iter_mut().find(|r| r.id == run) {
                        r.edited.extend(files);
                    }
                }
            }
        }
        runs.reverse();
        Ok(runs)
    }

    /// Reverts a run: moved files go back, copies and hard links are deleted (only while the
    /// original still exists), then empty folders the run created are removed.
    pub fn undo(&self, id: u64) -> Result<Vec<UndoResult>, String> {
        let run = self
            .list()
            .map_err(|e| e.to_string())?
            .into_iter()
            .find(|r| r.id == id)
            .ok_or_else(|| format!("there is no history entry {id}"))?;
        if run.undone.is_some() {
            return Err("this run was already undone".into());
        }
        let results: Vec<UndoResult> = run
            .files
            .iter()
            .rev()
            .map(|file| {
                let mut status = self.undo_file(run.action, file);
                if matches!(status, UndoStatus::Restored | UndoStatus::Removed) {
                    if let Err(e) = self.put_back(file) {
                        status = UndoStatus::Failed(e);
                    }
                }
                if status == UndoStatus::Restored {
                    if let Err(e) = self.restore_metadata(&run, file) {
                        status = UndoStatus::Failed(e);
                    }
                }
                UndoResult {
                    status,
                    file: file.clone(),
                }
            })
            .collect();
        for file in run.generated.iter().filter(|f| self.fs.exists(f)) {
            let _ = self.fs.remove_file(file);
        }
        for dir in &run.created {
            let _ = self.fs.remove_dir(dir);
        }
        self.store
            .append(&HistoryRecord::Undo {
                run: id,
                time: self.now_millis() / 1000,
            })
            .map_err(|e| e.to_string())?;
        Ok(results)
    }

    /// Puts the original metadata of a photo or song back, once it is where it came from.
    fn restore_metadata(&self, run: &HistoryRun, file: &HistoryFile) -> Result<(), String> {
        let original = run.edited.iter().find(|(photo, _)| *photo == file.to);
        let (Some((_, original)), Some(photos)) = (original, &self.photos) else {
            return Ok(());
        };
        photos
            .restore(&file.from, original)
            .map_err(|e| format!("the file is back, but not its original metadata: {e}"))
    }

    /// Moves the file the run replaced back to its place.
    fn put_back(&self, file: &HistoryFile) -> Result<(), String> {
        let Some(aside) = &file.replaced else {
            return Ok(());
        };
        if !self.fs.exists(aside) {
            return Err(format!(
                "the replaced file {} is gone, it cannot be put back",
                aside.display()
            ));
        }
        if self.fs.exists(&file.to) {
            return Err(format!(
                "{} exists, the replaced file stays in {}",
                file.to.display(),
                aside.display()
            ));
        }
        self.fs
            .move_file(aside, &file.to)
            .map_err(|e| format!("cannot put the replaced file back: {e}"))?;
        if let Some(dir) = aside.parent() {
            let _ = self.fs.remove_dir(dir);
        }
        Ok(())
    }

    fn undo_file(&self, action: RenameAction, file: &HistoryFile) -> UndoStatus {
        let (from, to) = (&file.from, &file.to);
        if !self.fs.exists(to) {
            return UndoStatus::Skipped(format!("{} no longer exists", to.display()));
        }
        if from == to {
            // Only its tags were changed: they are put back next.
            return UndoStatus::Restored;
        }
        // A file from an archive was unpacked: the archive still has it, like a copy.
        let action = match (action, crate::archive::archive_of(from)) {
            (RenameAction::Move, Some(_)) => RenameAction::Copy,
            _ => action,
        };
        let original = crate::archive::outside(from);
        match action {
            RenameAction::Move => {
                if self.fs.exists(from) {
                    return UndoStatus::Skipped(format!("{} exists again", from.display()));
                }
                let moved = from
                    .parent()
                    .map_or(Ok(()), |dir| self.fs.create_dir_all(dir))
                    .and_then(|()| self.fs.move_file(to, from));
                match moved {
                    Ok(()) => UndoStatus::Restored,
                    Err(e) => UndoStatus::Failed(e.to_string()),
                }
            }
            RenameAction::Copy | RenameAction::HardLink => {
                if !self.fs.exists(&original) {
                    return UndoStatus::Skipped(format!(
                        "the original {} is gone, the copy is kept",
                        from.display()
                    ));
                }
                match self.fs.remove_file(to) {
                    Ok(()) => UndoStatus::Removed,
                    Err(e) => UndoStatus::Failed(e.to_string()),
                }
            }
            RenameAction::Test => UndoStatus::Skipped("test mode changed nothing".into()),
        }
    }
}

fn deepest_first(dirs: BTreeSet<PathBuf>) -> Vec<PathBuf> {
    let mut dirs: Vec<PathBuf> = dirs.into_iter().collect();
    dirs.sort_by_key(|d| std::cmp::Reverse(depth(d)));
    dirs
}

fn depth(path: &Path) -> usize {
    path.components().count()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::{InMemoryFileSystem, ManualClock, MemoryHistoryStore};

    fn rename(from: &str, to: &str) -> PlanItem {
        PlanItem {
            source: from.into(),
            outcome: PlanOutcome::Rename {
                target: to.into(),
                failures: vec![],
                replaces: None,
            },
            warnings: vec![],
            extra: false,
            category: None,
            matched: None,
            released: None,
            origin: None,
            tags: None,
        }
    }

    fn setup(files: &[&str]) -> (Arc<InMemoryFileSystem>, HistoryService) {
        let fs = Arc::new(InMemoryFileSystem::with_files(files));
        let service = HistoryService::new(
            Arc::new(MemoryHistoryStore::default()),
            fs.clone(),
            Arc::new(ManualClock::default()),
        );
        (fs, service)
    }

    fn done(from: &str, to: &str) -> ExecResult {
        ExecResult::Done {
            source: from.into(),
            target: to.into(),
            replaced: None,
        }
    }

    #[test]
    fn undo_puts_a_replaced_file_back() {
        let (fs, h) = setup(&["/tv/A/a.mkv", "/tv/A/.mediasort-replaced/a.mkv"]);
        let result = ExecResult::Done {
            source: "/in/a.mkv".into(),
            target: "/tv/A/a.mkv".into(),
            replaced: Some("/tv/A/.mediasort-replaced/a.mkv".into()),
        };
        let id = h
            .record(RenameAction::Move, "rename", &[result], vec![])
            .unwrap()
            .unwrap();
        let undone = h.undo(id).unwrap();
        assert_eq!(undone[0].status, UndoStatus::Restored);
        assert_eq!(fs.files(), ["/in/a.mkv", "/tv/A/a.mkv"].map(PathBuf::from));
        assert!(!fs.is_dir(Path::new("/tv/A/.mediasort-replaced")));
    }

    #[derive(Default)]
    struct Restorer(Mutex<Vec<(PathBuf, PathBuf)>>);

    impl PhotoEditor for Restorer {
        fn edit(
            &self,
            _: &Path,
            _: &crate::ports::PhotoEdit,
            _: bool,
        ) -> Result<crate::ports::PhotoEdited, PortError> {
            unreachable!()
        }
        fn restore(&self, path: &Path, original: &Path) -> Result<(), PortError> {
            if original.ends_with("gone") {
                return Err(PortError("not found".into()));
            }
            let mut done = self.0.lock().unwrap();
            done.push((path.to_path_buf(), original.to_path_buf()));
            Ok(())
        }
    }

    #[test]
    fn undo_restores_the_metadata_of_photos() {
        let (_, h) = setup(&["/f/a.jpg", "/f/b.jpg", "/f/c.jpg", "/f/d.mp3"]);
        let restorer = Arc::new(Restorer::default());
        let h = h.with_photo_editor(restorer.clone());
        let results = [
            done("/in/1.jpg", "/f/a.jpg"),
            done("/in/2.jpg", "/f/b.jpg"),
            done("/in/3.jpg", "/f/c.jpg"),
            // Only its tags were changed.
            done("/f/d.mp3", "/f/d.mp3"),
        ];
        let id = h
            .record(RenameAction::Move, "rename", &results, vec![])
            .unwrap()
            .unwrap();
        let report = PostReport {
            category: crate::rename::Category::Photo,
            step: "photo-metadata".into(),
            ok: true,
            message: String::new(),
            created: vec![],
            edited: vec![
                ("/f/a.jpg".into(), "/keep/1".into()),
                ("/f/b.jpg".into(), "/keep/gone".into()),
                ("/f/d.mp3".into(), "/keep/4".into()),
            ],
        };
        h.add_post(id, &[report]).unwrap();
        let undone = h.undo(id).unwrap();
        assert_eq!(undone[0].status, UndoStatus::Restored);
        assert!(matches!(&undone[2].status, UndoStatus::Failed(e) if e.contains("is back")));
        assert_eq!(undone[1].status, UndoStatus::Restored);
        assert_eq!(undone[3].status, UndoStatus::Restored);
        assert_eq!(
            *restorer.0.lock().unwrap(),
            [("/f/d.mp3", "/keep/4"), ("/in/1.jpg", "/keep/1")]
                .map(|(file, kept)| (PathBuf::from(file), PathBuf::from(kept)))
        );
    }

    #[test]
    fn records_only_done_files_and_never_in_test_mode() {
        let (_, h) = setup(&[]);
        let results = [
            done("/in/a.mkv", "/tv/A/a.mkv"),
            ExecResult::Skipped {
                source: "/in/b.mkv".into(),
                reason: "x".into(),
            },
        ];
        assert_eq!(
            h.record(RenameAction::Test, "cli", &results, vec![]),
            Ok(None)
        );
        assert_eq!(
            h.record(RenameAction::Move, "cli", &results[1..], vec![]),
            Ok(None)
        );
        let first = h
            .record(RenameAction::Move, "rename", &results, vec![])
            .unwrap()
            .unwrap();
        let second = h
            .record(RenameAction::Copy, "watcher", &results, vec![])
            .unwrap()
            .unwrap();
        assert!(
            second > first,
            "ids increase even within the same millisecond"
        );
        let runs = h.list().unwrap();
        assert_eq!(runs.len(), 2);
        assert_eq!(runs[0].id, second, "newest first");
        assert_eq!(runs[1].origin, "rename");
        assert_eq!(
            runs[1].files,
            vec![HistoryFile {
                from: "/in/a.mkv".into(),
                to: "/tv/A/a.mkv".into(),
                replaced: None,
            }]
        );
    }

    #[test]
    fn undo_moves_back_and_removes_created_folders() {
        let (fs, h) = setup(&["/in/a.mkv", "/in/b.mkv", "/tv/Other/x.mkv"]);
        let plan = [
            rename("/in/a.mkv", "/tv/Dark/Season 1/a.mkv"),
            rename("/in/b.mkv", "/tv/Other/b.mkv"),
        ];
        let created = h.missing_dirs(&plan);
        assert_eq!(
            created,
            vec![
                PathBuf::from("/tv/Dark/Season 1"),
                PathBuf::from("/tv/Dark")
            ]
        );
        for dir in &created {
            fs.create_dir_all(dir).unwrap();
        }
        fs.move_file(Path::new("/in/a.mkv"), Path::new("/tv/Dark/Season 1/a.mkv"))
            .unwrap();
        fs.move_file(Path::new("/in/b.mkv"), Path::new("/tv/Other/b.mkv"))
            .unwrap();
        let results = [
            done("/in/a.mkv", "/tv/Dark/Season 1/a.mkv"),
            done("/in/b.mkv", "/tv/Other/b.mkv"),
        ];
        let id = h
            .record(RenameAction::Move, "rename", &results, created)
            .unwrap()
            .unwrap();
        fs.write_file(Path::new("/tv/Dark/Season 1/Season 1.m3u"), b"#EXTM3U\n")
            .unwrap();
        h.add_generated(id, vec!["/tv/Dark/Season 1/Season 1.m3u".into()])
            .unwrap();
        h.add_generated(id, vec![]).unwrap();
        assert_eq!(h.list().unwrap()[0].generated.len(), 1);

        let undone = h.undo(id).unwrap();
        assert!(
            undone.iter().all(|r| r.status == UndoStatus::Restored),
            "{undone:?}"
        );
        assert_eq!(
            fs.files(),
            vec![
                PathBuf::from("/in/a.mkv"),
                PathBuf::from("/in/b.mkv"),
                PathBuf::from("/tv/Other/x.mkv")
            ]
        );
        assert!(
            !fs.is_dir(Path::new("/tv/Dark")),
            "created folders are gone"
        );
        assert!(
            fs.is_dir(Path::new("/tv/Other")),
            "an existing folder stays"
        );
        assert!(h.list().unwrap()[0].undone.is_some());
        assert_eq!(h.undo(id).unwrap_err(), "this run was already undone");
        assert!(h.undo(42).unwrap_err().contains("no history entry"));
    }

    #[test]
    fn undo_deletes_copies_only_while_the_original_exists() {
        let (fs, h) = setup(&["/in/a.mkv", "/tv/a.mkv", "/tv/b.mkv"]);
        let results = [
            done("/in/a.mkv", "/tv/a.mkv"),
            done("/in/b.mkv", "/tv/b.mkv"),
            done("/in/c.mkv", "/tv/c.mkv"),
        ];
        let id = h
            .record(RenameAction::Copy, "rename", &results, vec![])
            .unwrap()
            .unwrap();
        let undone = h.undo(id).unwrap();
        let status: Vec<_> = undone.iter().map(|r| &r.status).collect();
        assert!(matches!(status[0], UndoStatus::Skipped(m) if m.contains("no longer exists")));
        assert!(matches!(status[1], UndoStatus::Skipped(m) if m.contains("copy is kept")));
        assert_eq!(status[2], &UndoStatus::Removed);
        assert_eq!(
            fs.files(),
            vec![PathBuf::from("/in/a.mkv"), PathBuf::from("/tv/b.mkv")]
        );
    }

    #[test]
    fn undo_deletes_files_unpacked_from_archives_while_the_archive_exists() {
        let (fs, h) = setup(&["/in/a.rar", "/tv/a.mkv", "/tv/b.mkv"]);
        let results = [
            done("/in/a.rar/a.mkv", "/tv/a.mkv"),
            done("/in/gone.zip/b.mkv", "/tv/b.mkv"),
        ];
        let id = h
            .record(RenameAction::Move, "rename", &results, vec![])
            .unwrap()
            .unwrap();
        let undone = h.undo(id).unwrap();
        let status: Vec<_> = undone.iter().map(|r| &r.status).collect();
        assert!(matches!(status[0], UndoStatus::Skipped(m) if m.contains("copy is kept")));
        assert_eq!(status[1], &UndoStatus::Removed);
        assert_eq!(
            fs.files(),
            vec![PathBuf::from("/in/a.rar"), PathBuf::from("/tv/b.mkv")]
        );
    }

    #[test]
    fn undo_never_overwrites_a_file_that_came_back() {
        let (fs, h) = setup(&["/in/a.mkv", "/tv/a.mkv"]);
        let id = h
            .record(
                RenameAction::Move,
                "watcher",
                &[done("/in/a.mkv", "/tv/a.mkv")],
                vec![],
            )
            .unwrap()
            .unwrap();
        let undone = h.undo(id).unwrap();
        assert!(matches!(&undone[0].status, UndoStatus::Skipped(m) if m.contains("exists again")));
        assert_eq!(fs.files().len(), 2);
    }
}
