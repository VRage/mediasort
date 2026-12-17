//! Test doubles for the ports (only compiled for tests).

use std::collections::{BTreeSet, HashMap};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::SystemTime;

use mediasort_domain::{MediaInfo, ReleaseInfo, Track};

use crate::ports::{
    Clock, FileStat, FileSystem, MediaInspector, PortError, ProgressFn, ReleaseParser,
    ScriptRunner, TagReader,
};

/// A file system that lives in memory. Folders exist implicitly through their files.
#[derive(Debug, Default)]
pub struct InMemoryFileSystem {
    files: Mutex<BTreeSet<PathBuf>>,
    dirs: Mutex<BTreeSet<PathBuf>>,
    sizes: Mutex<HashMap<PathBuf, u64>>,
    /// Contents of files written with `write_file`.
    pub contents: Mutex<HashMap<PathBuf, Vec<u8>>>,
    /// Files whose time stamp was updated.
    pub touched: Mutex<Vec<PathBuf>>,
    /// Modification times set with `set_modified`.
    pub modified: Mutex<HashMap<PathBuf, SystemTime>>,
    /// Permission bits set with `set_mode`.
    pub modes: Mutex<HashMap<PathBuf, u32>>,
    /// Paths whose move/copy/link fails.
    pub failing: Mutex<BTreeSet<PathBuf>>,
    /// Free bytes of a drive (a folder and everything below it).
    pub free: Mutex<HashMap<PathBuf, u64>>,
}

impl InMemoryFileSystem {
    pub fn with_files(files: &[&str]) -> Self {
        let fs = Self::default();
        fs.files
            .lock()
            .unwrap()
            .extend(files.iter().map(PathBuf::from));
        fs
    }

    pub fn files(&self) -> Vec<PathBuf> {
        self.files.lock().unwrap().iter().cloned().collect()
    }

    /// Adds or grows a file (simulates a download in progress).
    pub fn set_size(&self, path: &str, size: u64) {
        self.files.lock().unwrap().insert(PathBuf::from(path));
        self.sizes.lock().unwrap().insert(PathBuf::from(path), size);
    }

    /// A drive (folder) with this many free bytes.
    pub fn set_free(&self, drive: &str, bytes: u64) {
        self.dirs.lock().unwrap().insert(PathBuf::from(drive));
        self.free
            .lock()
            .unwrap()
            .insert(PathBuf::from(drive), bytes);
    }

    pub fn remove(&self, path: &str) {
        self.files.lock().unwrap().remove(Path::new(path));
    }

    pub fn fail_on(&self, path: &str) {
        self.failing.lock().unwrap().insert(PathBuf::from(path));
    }

    fn check(&self, path: &Path) -> io::Result<()> {
        if self.failing.lock().unwrap().contains(path) {
            return Err(io::Error::other(format!(
                "simulated failure for {}",
                path.display()
            )));
        }
        Ok(())
    }

    fn insert(&self, from: &Path, to: &Path, remove: bool) -> io::Result<()> {
        self.check(from)?;
        let mut files = self.files.lock().unwrap();
        if !files.contains(from) {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                from.display().to_string(),
            ));
        }
        if remove {
            files.remove(from);
        }
        files.insert(to.to_path_buf());
        Ok(())
    }
}

impl FileSystem for InMemoryFileSystem {
    fn free_space(&self, path: &Path) -> io::Result<Option<u64>> {
        let free = self.free.lock().unwrap();
        Ok(free
            .iter()
            .filter(|(drive, _)| path.starts_with(drive))
            .max_by_key(|(drive, _)| drive.as_os_str().len())
            .map(|(_, bytes)| *bytes))
    }

    fn is_dir(&self, path: &Path) -> bool {
        self.dirs.lock().unwrap().contains(path)
            || self
                .files
                .lock()
                .unwrap()
                .iter()
                .any(|f| f != path && f.starts_with(path))
    }

    fn exists(&self, path: &Path) -> bool {
        self.files.lock().unwrap().contains(path) || self.is_dir(path)
    }

    fn stat(&self, path: &Path) -> io::Result<FileStat> {
        if !self.files.lock().unwrap().contains(path) {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                path.display().to_string(),
            ));
        }
        let size = self.sizes.lock().unwrap().get(path).copied().unwrap_or(0);
        Ok(FileStat {
            size,
            modified: self.modified.lock().unwrap().get(path).copied(),
        })
    }

    fn list_files(&self, dir: &Path, recursive: bool) -> io::Result<Vec<PathBuf>> {
        Ok(self
            .files
            .lock()
            .unwrap()
            .iter()
            .filter(|f| {
                if recursive {
                    f.starts_with(dir) && *f != dir
                } else {
                    f.parent() == Some(dir)
                }
            })
            .cloned()
            .collect())
    }

    fn create_dir_all(&self, path: &Path) -> io::Result<()> {
        self.dirs.lock().unwrap().insert(path.to_path_buf());
        Ok(())
    }

    fn move_file(&self, from: &Path, to: &Path) -> io::Result<()> {
        self.insert(from, to, true)
    }

    fn copy_file(&self, from: &Path, to: &Path) -> io::Result<()> {
        self.insert(from, to, false)
    }

    fn hard_link(&self, from: &Path, to: &Path) -> io::Result<()> {
        self.insert(from, to, false)
    }

    fn write_file(&self, path: &Path, contents: &[u8]) -> io::Result<()> {
        self.check(path)?;
        self.files.lock().unwrap().insert(path.to_path_buf());
        self.contents
            .lock()
            .unwrap()
            .insert(path.to_path_buf(), contents.to_vec());
        Ok(())
    }

    /// Reports the start and the end of the copy (sizes from `set_size`).
    fn copy_file_with_progress(
        &self,
        from: &Path,
        to: &Path,
        progress: ProgressFn<'_>,
    ) -> io::Result<()> {
        let total = self.sizes.lock().unwrap().get(from).copied().unwrap_or(0);
        progress(0, total);
        self.insert(from, to, false)?;
        progress(total, total);
        Ok(())
    }

    fn remove_file(&self, path: &Path) -> io::Result<()> {
        self.check(path)?;
        if self.files.lock().unwrap().remove(path) {
            Ok(())
        } else {
            Err(io::Error::new(
                io::ErrorKind::NotFound,
                path.display().to_string(),
            ))
        }
    }

    fn remove_dir(&self, path: &Path) -> io::Result<()> {
        if self
            .files
            .lock()
            .unwrap()
            .iter()
            .any(|f| f.starts_with(path))
        {
            return Err(io::Error::other(format!("{} is not empty", path.display())));
        }
        let mut dirs = self.dirs.lock().unwrap();
        if dirs.iter().any(|d| d != path && d.starts_with(path)) {
            return Err(io::Error::other(format!("{} is not empty", path.display())));
        }
        dirs.remove(path);
        Ok(())
    }

    fn touch(&self, path: &Path) -> io::Result<()> {
        self.check(path)?;
        self.stat(path)?;
        self.touched.lock().unwrap().push(path.to_path_buf());
        Ok(())
    }

    fn set_modified(&self, path: &Path, time: SystemTime) -> io::Result<()> {
        self.check(path)?;
        self.stat(path)?;
        self.modified
            .lock()
            .unwrap()
            .insert(path.to_path_buf(), time);
        Ok(())
    }

    fn set_mode(&self, path: &Path, mode: u32) -> io::Result<()> {
        self.check(path)?;
        self.stat(path)?;
        self.modes.lock().unwrap().insert(path.to_path_buf(), mode);
        Ok(())
    }
}

/// A media server that records its refreshes; `fail` makes them fail.
#[derive(Debug, Default)]
pub struct RecordingServer {
    pub fail: bool,
    pub refreshed: Mutex<Vec<crate::rename::Category>>,
}

impl crate::ports::MediaServer for RecordingServer {
    fn name(&self) -> String {
        "Test server".into()
    }

    fn refresh(&self, category: crate::rename::Category) -> Result<(), PortError> {
        self.refreshed.lock().unwrap().push(category);
        if self.fail {
            Err(PortError("HTTP 401: unauthorized".into()))
        } else {
            Ok(())
        }
    }
}

/// History kept in memory.
#[derive(Debug, Default)]
pub struct MemoryHistoryStore(pub Mutex<Vec<crate::history::HistoryRecord>>);

impl crate::history::HistoryStore for MemoryHistoryStore {
    fn append(&self, record: &crate::history::HistoryRecord) -> Result<(), PortError> {
        self.0.lock().unwrap().push(record.clone());
        Ok(())
    }

    fn load(&self) -> Result<Vec<crate::history::HistoryRecord>, PortError> {
        Ok(self.0.lock().unwrap().clone())
    }
}

/// A script run: the script and its environment variables.
pub type ScriptRun = (String, Vec<(String, String)>);

/// Records the scripts it runs; fails scripts that contain `fail`.
#[derive(Debug, Default)]
pub struct RecordingRunner {
    pub runs: Mutex<Vec<ScriptRun>>,
}

impl ScriptRunner for RecordingRunner {
    fn run(&self, script: &str, env: &[(&str, String)]) -> Result<String, PortError> {
        self.runs.lock().unwrap().push((
            script.to_string(),
            env.iter()
                .map(|(k, v)| (k.to_string(), v.clone()))
                .collect(),
        ));
        if script.contains("fail") {
            Err(PortError("exit code 1: boom".into()))
        } else {
            Ok("ran".into())
        }
    }
}

/// Returns prepared results per file name; unknown names parse to an empty release.
#[derive(Debug, Default)]
pub struct StubParser(pub HashMap<String, ReleaseInfo>);

impl StubParser {
    pub fn with(mut self, name: &str, release: ReleaseInfo) -> Self {
        self.0.insert(name.to_string(), release);
        self
    }
}

impl ReleaseParser for StubParser {
    fn parse(&self, file_name: &str) -> ReleaseInfo {
        self.0.get(file_name).cloned().unwrap_or_default()
    }
}

/// Returns prepared media info per path; unknown paths fail.
#[derive(Debug, Default)]
pub struct StubInspector(pub HashMap<PathBuf, MediaInfo>);

impl MediaInspector for StubInspector {
    fn inspect(&self, path: &Path) -> Result<MediaInfo, PortError> {
        self.0
            .get(path)
            .cloned()
            .ok_or_else(|| PortError(format!("cannot read {}", path.display())))
    }
}

/// Returns prepared tags per path; paths in `broken` fail, unknown paths have no tags.
#[derive(Debug, Default)]
pub struct StubTagReader {
    pub tags: HashMap<PathBuf, Track>,
    pub broken: Vec<PathBuf>,
}

impl StubTagReader {
    pub fn with(mut self, path: &str, track: Track) -> Self {
        self.tags.insert(PathBuf::from(path), track);
        self
    }
}

impl TagReader for StubTagReader {
    fn read_tags(&self, path: &Path) -> Result<Option<Track>, PortError> {
        if self.broken.iter().any(|b| b == path) {
            return Err(PortError("not an audio file".into()));
        }
        Ok(self.tags.get(path).cloned())
    }
}

/// A clock that only moves when told to.
#[derive(Debug)]
pub struct ManualClock(Mutex<std::time::SystemTime>);

impl Default for ManualClock {
    fn default() -> Self {
        Self(Mutex::new(
            std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_000_000),
        ))
    }
}

impl ManualClock {
    pub fn advance(&self, seconds: u64) {
        *self.0.lock().unwrap() += std::time::Duration::from_secs(seconds);
    }
}

impl Clock for ManualClock {
    fn now(&self) -> std::time::SystemTime {
        *self.0.lock().unwrap()
    }
}

pub fn episode_release(title: &str, season: u32, episode: u32) -> ReleaseInfo {
    ReleaseInfo {
        title: title.into(),
        season: Some(season),
        episodes: vec![episode],
        ..Default::default()
    }
}
