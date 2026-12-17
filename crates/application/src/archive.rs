//! Archives (RAR, ZIP, 7z) as folders: the files inside are planned like any other file and
//! unpacked when they are moved, copied or linked. A file inside an archive has the path
//! `<archive>/<path inside>`, e.g. `D:\dl\Show.rar\Show.S01E01.mkv`.

use std::collections::HashMap;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use mediasort_domain::{MediaInfo, Track};

use crate::media_files::{MediaKind, media_kind};
use crate::ports::{
    ArchiveEntry, ArchiveReader, FileStat, FileSystem, Fingerprint, Fingerprinter, MediaInspector,
    PortError, ProgressFn, TagReader,
};

/// File extensions of archives, as Explorer sees them (`x.tar.gz` ends in `.gz`).
pub const ARCHIVE_EXTENSIONS: &[&str] = &[
    "rar", "zip", "7z", "tar", "tgz", "tbz2", "txz", "gz", "bz2", "xz", "zst",
];

/// Compressions that make an archive only after `.tar` (`x.tar.gz`, not a lone `x.gz`).
const TAR_COMPRESSIONS: &[&str] = &["gz", "bz2", "xz", "zst"];

/// How much of a video is unpacked to read its media info (the container header is at the
/// start; MP4 files with the index at the end report no media info).
pub const VIDEO_HEAD: u64 = 64 * 1024 * 1024;

/// Suffix of a file while it is being unpacked; renamed to its name once complete.
const PART_SUFFIX: &str = ".mediasort-part";

/// Written into a folder that archives inside an archive were unpacked to (see
/// [`ArchiveFileSystem::unpack_nested`]); holds the name of the outer archive.
pub const UNPACKED_MARKER: &str = ".mediasort-unpacked";

/// A sample: `sample` or `samples` as a word in the file name or in a folder inside the
/// archive. Samples in archives are never unpacked.
pub fn is_sample(name: &str) -> bool {
    name.to_lowercase()
        .split(|c: char| !c.is_alphanumeric())
        .any(|w| w == "sample" || w == "samples")
}

/// An archive or a volume of one, by name.
pub fn is_archive_file(name: &str) -> bool {
    let path = Path::new(name);
    is_archive(path) || is_extra_volume(path)
}

/// Where the archives inside `archive` are unpacked to: a folder next to it, named like it
/// without the archive extensions (`Film.tar.gz` → `Film`).
pub fn unpack_folder(archive: &Path) -> PathBuf {
    let name = archive
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let mut stem = name.as_str();
    for _ in 0..2 {
        match stem.rsplit_once('.') {
            Some((s, ext))
                if !s.is_empty() && ARCHIVE_EXTENSIONS.contains(&ext.to_lowercase().as_str()) =>
            {
                stem = s
            }
            _ => break,
        }
    }
    if stem == name {
        archive.with_file_name(format!("{name}-unpacked"))
    } else {
        archive.with_file_name(stem)
    }
}

fn lower_name(path: &Path) -> String {
    path.file_name()
        .map(|n| n.to_string_lossy().to_lowercase())
        .unwrap_or_default()
}

fn digits(s: &str) -> bool {
    !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit())
}

/// `show.part02.rar` → (`show`, 2).
fn rar_part(name: &str) -> Option<(&str, u32)> {
    let stem = name.strip_suffix(".rar")?;
    let (base, part) = stem.rsplit_once(".part")?;
    digits(part).then(|| (base, part.parse().unwrap_or(0)))
}

/// True for an archive, or the first volume of a split one.
pub fn is_archive(path: &Path) -> bool {
    let name = lower_name(path);
    let Some((stem, ext)) = name.rsplit_once('.') else {
        return false;
    };
    if TAR_COMPRESSIONS.contains(&ext) {
        return stem.ends_with(".tar");
    }
    ARCHIVE_EXTENSIONS.contains(&ext) && rar_part(&name).is_none_or(|(_, n)| n <= 1)
}

/// The further volumes of a split archive (`.r00`, `.part2.rar`, `.z01`, `.7z.002`): only the
/// first volume is read, the others are never planned on their own.
pub fn is_extra_volume(path: &Path) -> bool {
    let name = lower_name(path);
    if let Some((_, n)) = rar_part(&name) {
        return n > 1;
    }
    let Some((stem, ext)) = name.rsplit_once('.') else {
        return false;
    };
    let old_style =
        ext.len() == 3 && (ext.starts_with('r') || ext.starts_with('z')) && digits(&ext[1..]);
    let numbered = digits(ext)
        && ext.trim_start_matches('0') != "1"
        && ARCHIVE_EXTENSIONS
            .iter()
            .any(|a| stem.ends_with(&format!(".{a}")));
    old_style || numbered
}

/// The archive a path points into, and the path inside it (`/`-separated). Only by name.
pub fn archive_of(path: &Path) -> Option<(PathBuf, String)> {
    let archive = path
        .ancestors()
        .skip(1)
        .find(|a| a.file_name().is_some() && is_archive(a))?;
    let inside: Vec<String> = path
        .strip_prefix(archive)
        .ok()?
        .components()
        .map(|c| c.as_os_str().to_string_lossy().into_owned())
        .collect();
    (!inside.is_empty()).then(|| (archive.to_path_buf(), inside.join("/")))
}

/// The archive for a path inside one, else the path itself.
pub fn outside(path: &Path) -> PathBuf {
    archive_of(path).map_or_else(|| path.to_path_buf(), |(archive, _)| archive)
}

/// All files of an archive: itself first, then its further volumes in the same folder.
pub fn volumes(fs: &dyn FileSystem, archive: &Path) -> Vec<PathBuf> {
    let name = lower_name(archive);
    let belongs = |other: &str| {
        if let Some((base, _)) = rar_part(&name) {
            return rar_part(other).is_some_and(|(b, n)| b == base && n > 1);
        }
        let Some((stem, ext)) = name.rsplit_once('.') else {
            return false;
        };
        let Some((other_stem, other_ext)) = other.rsplit_once('.') else {
            return false;
        };
        let old_style = other_stem == stem
            && other_ext.len() == 3
            && digits(&other_ext[1..])
            && matches!(
                (ext, other_ext.as_bytes()[0]),
                ("rar", b'r') | ("rar", b's') | ("zip", b'z')
            );
        old_style || (other_stem == name && digits(other_ext))
    };
    let mut all = vec![archive.to_path_buf()];
    if let Some(dir) = archive.parent() {
        let mut more: Vec<PathBuf> = fs
            .list_files(dir, false)
            .unwrap_or_default()
            .into_iter()
            .filter(|f| f != archive && belongs(&lower_name(f)))
            .collect();
        more.sort();
        all.extend(more);
    }
    all
}

struct Listing {
    stat: FileStat,
    entries: Option<Arc<Vec<ArchiveEntry>>>,
}

/// A [`FileSystem`] that shows archives as folders (in recursive listings and when asked
/// directly) and unpacks their files when they are moved, copied or linked. The archives
/// themselves are left alone.
pub struct ArchiveFileSystem {
    inner: Arc<dyn FileSystem>,
    reader: Arc<dyn ArchiveReader>,
    /// Where files are unpacked for a moment, to read their tags or media info.
    temp: PathBuf,
    listings: Mutex<HashMap<PathBuf, Listing>>,
    counter: AtomicU64,
}

impl ArchiveFileSystem {
    pub fn new(inner: Arc<dyn FileSystem>, reader: Arc<dyn ArchiveReader>, temp: PathBuf) -> Self {
        Self {
            inner,
            reader,
            temp,
            listings: Mutex::new(HashMap::new()),
            counter: AtomicU64::new(0),
        }
    }

    /// The files of an archive (read once while it does not change); `None` for anything that
    /// is no readable archive.
    fn listing(&self, archive: &Path) -> Option<Arc<Vec<ArchiveEntry>>> {
        if !is_archive(archive) || self.inner.is_dir(archive) {
            return None;
        }
        let stat = self.inner.stat(archive).ok()?;
        if let Some(listing) = self.listings.lock().expect("listing lock").get(archive) {
            if listing.stat == stat {
                return listing.entries.clone();
            }
        }
        let entries = self.reader.entries(archive).ok().map(|entries| {
            // Names that could point outside the archive (`../x`, `C:/x`) are left out, and
            // so are samples: they are never unpacked.
            let safe = |name: &str| {
                !name.contains(':')
                    && name
                        .split('/')
                        .all(|part| !part.is_empty() && part != "." && part != "..")
            };
            Arc::new(
                entries
                    .into_iter()
                    .filter(|e| safe(&e.name) && !is_sample(&e.name))
                    .collect(),
            )
        });
        self.listings.lock().expect("listing lock").insert(
            archive.to_path_buf(),
            Listing {
                stat,
                entries: entries.clone(),
            },
        );
        entries
    }

    /// The archive and entry of a file inside an archive.
    fn entry(&self, path: &Path) -> Option<(PathBuf, ArchiveEntry)> {
        let (archive, name) = archive_of(path)?;
        let entries = self.listing(&archive)?;
        let entry = entries.iter().find(|e| e.name == name)?.clone();
        Some((archive, entry))
    }

    /// An archive, or a folder inside one: the archive, the folder's path inside it (empty for
    /// the archive itself) and the archive's files.
    fn folder(&self, path: &Path) -> Option<(PathBuf, String, Arc<Vec<ArchiveEntry>>)> {
        if let Some(entries) = self.listing(path) {
            return Some((path.to_path_buf(), String::new(), entries));
        }
        let (archive, inside) = archive_of(path)?;
        let entries = self.listing(&archive)?;
        let prefix = format!("{inside}/");
        entries
            .iter()
            .any(|e| e.name.starts_with(&prefix))
            .then_some((archive, inside, entries))
    }

    /// Size of the entry, and the newest time stamp of all volumes: a split archive whose
    /// volumes are still arriving keeps changing, so the watcher waits for it.
    fn entry_stat(&self, archive: &Path, entry: &ArchiveEntry) -> FileStat {
        let modified = volumes(self.inner.as_ref(), archive)
            .iter()
            .filter_map(|v| self.inner.stat(v).ok()?.modified)
            .max();
        FileStat {
            size: entry.size,
            modified,
        }
    }

    fn unpack(&self, from: &Path, to: &Path, progress: ProgressFn<'_>) -> io::Result<bool> {
        let Some((archive, entry)) = self.entry(from) else {
            return Ok(false);
        };
        let name = to.file_name().unwrap_or_default().to_string_lossy();
        let part = to.with_file_name(format!("{name}{PART_SUFFIX}"));
        let unpacked = self
            .reader
            .extract(&archive, &entry.name, &part, None, progress)
            .map_err(|e| io::Error::other(e.0))
            .and_then(|()| self.inner.move_file(&part, to));
        if unpacked.is_err() {
            let _ = self.inner.remove_file(&part);
        }
        unpacked.map(|()| true)
    }

    /// Runs `f` on a local copy of a file inside an archive (only the start of a video), or on
    /// the file itself when it is not in an archive. The copy is deleted afterwards.
    pub fn with_local<R>(
        &self,
        path: &Path,
        f: impl FnOnce(&Path) -> Result<R, PortError>,
    ) -> Result<R, PortError> {
        let Some((archive, entry)) = self.entry(path) else {
            return f(path);
        };
        let limit = (media_kind(path) == Some(MediaKind::Video)).then_some(VIDEO_HEAD);
        let n = self.counter.fetch_add(1, Ordering::Relaxed);
        let dir = self.temp.join(format!("{}-{n}", std::process::id()));
        let file = dir.join(path.file_name().unwrap_or_default());
        let result = self
            .inner
            .create_dir_all(&dir)
            .map_err(|e| PortError(format!("cannot unpack {}: {e}", entry.name)))
            .and_then(|()| {
                self.reader
                    .extract(&archive, &entry.name, &file, limit, &mut |_, _| {})
            })
            .and_then(|()| f(&file));
        let _ = self.inner.remove_file(&file);
        let _ = self.inner.remove_dir(&dir);
        result
    }

    /// The archives (with all their volumes) inside `archive`, e.g. a split RAR in a tar.
    /// They cannot be read in place; [`Self::unpack_nested`] unpacks them.
    pub fn nested(&self, archive: &Path) -> Vec<String> {
        self.listing(archive)
            .map(|entries| {
                entries
                    .iter()
                    .filter(|e| is_archive_file(&e.name))
                    .map(|e| e.name.clone())
                    .collect()
            })
            .unwrap_or_default()
    }

    /// True when the archives inside `archive` were unpacked (see [`Self::unpack_nested`]).
    pub fn is_unpacked(&self, archive: &Path) -> bool {
        self.inner
            .exists(&unpack_folder(archive).join(UNPACKED_MARKER))
    }

    /// Unpacks the archives inside `archive` into [`unpack_folder`], where they are read like any
    /// other archive. Further volumes come first and the first volume last, so the archive is
    /// complete once it shows up. Files already there with the right size are kept. Returns the
    /// folder.
    pub fn unpack_nested(&self, archive: &Path, progress: ProgressFn<'_>) -> io::Result<PathBuf> {
        let mut nested: Vec<ArchiveEntry> = self
            .listing(archive)
            .map(|entries| {
                entries
                    .iter()
                    .filter(|e| is_archive_file(&e.name))
                    .cloned()
                    .collect()
            })
            .unwrap_or_default();
        if nested.is_empty() {
            return Err(io::Error::other(format!(
                "{} holds no archives",
                archive.display()
            )));
        }
        nested.sort_by_key(|e| (is_archive(Path::new(&e.name)), e.name.clone()));
        let folder = unpack_folder(archive);
        let total: u64 = nested.iter().map(|e| e.size).sum();
        let mut done = 0;
        for entry in &nested {
            let mut target = folder.clone();
            target.extend(entry.name.split('/'));
            if let Some(parent) = target.parent() {
                self.inner.create_dir_all(parent)?;
            }
            if self.inner.stat(&target).is_ok_and(|s| s.size == entry.size) {
                done += entry.size;
                continue;
            }
            let name = target.file_name().unwrap_or_default().to_string_lossy();
            let part = target.with_file_name(format!("{name}{PART_SUFFIX}"));
            let unpacked = self
                .reader
                .extract(archive, &entry.name, &part, None, &mut |n, _| {
                    progress(done + n, total)
                })
                .map_err(|e| io::Error::other(format!("{}: {}", entry.name, e.0)))
                .and_then(|()| self.inner.move_file(&part, &target));
            if unpacked.is_err() {
                let _ = self.inner.remove_file(&part);
            }
            unpacked?;
            done += entry.size;
        }
        let outer = archive
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        self.inner
            .write_file(&folder.join(UNPACKED_MARKER), outer.as_bytes())?;
        Ok(folder)
    }

    fn entry_paths(archive: &Path, names: impl Iterator<Item = String>) -> Vec<PathBuf> {
        let mut paths: Vec<PathBuf> = names
            .map(|name| {
                let mut path = archive.to_path_buf();
                path.extend(name.split('/'));
                path
            })
            .collect();
        paths.sort();
        paths
    }
}

impl FileSystem for ArchiveFileSystem {
    fn is_dir(&self, path: &Path) -> bool {
        self.inner.is_dir(path) || self.folder(path).is_some()
    }

    fn exists(&self, path: &Path) -> bool {
        self.inner.exists(path) || self.entry(path).is_some() || self.folder(path).is_some()
    }

    fn stat(&self, path: &Path) -> io::Result<FileStat> {
        match self.entry(path) {
            Some((archive, entry)) => Ok(self.entry_stat(&archive, &entry)),
            None => self.inner.stat(path),
        }
    }

    fn list_files(&self, dir: &Path, recursive: bool) -> io::Result<Vec<PathBuf>> {
        if let Some((archive, inside, entries)) = self.folder(dir) {
            let prefix = if inside.is_empty() {
                String::new()
            } else {
                format!("{inside}/")
            };
            let names = entries.iter().filter_map(|e| {
                let rest = e.name.strip_prefix(&prefix)?;
                (recursive || !rest.contains('/')).then(|| e.name.clone())
            });
            return Ok(Self::entry_paths(&archive, names));
        }
        let mut files = Vec::new();
        for file in self.inner.list_files(dir, recursive)? {
            if is_extra_volume(&file) {
                continue;
            }
            match self.listing(&file).filter(|_| recursive) {
                Some(entries) => {
                    // Archives inside it that were unpacked are listed in their folder.
                    let unpacked = self.is_unpacked(&file);
                    files.extend(Self::entry_paths(
                        &file,
                        entries
                            .iter()
                            .filter(|e| !(unpacked && is_archive_file(&e.name)))
                            .map(|e| e.name.clone()),
                    ))
                }
                None => files.push(file),
            }
        }
        files.sort();
        Ok(files)
    }

    fn create_dir_all(&self, path: &Path) -> io::Result<()> {
        self.inner.create_dir_all(path)
    }

    fn move_file(&self, from: &Path, to: &Path) -> io::Result<()> {
        self.move_file_with_progress(from, to, &mut |_, _| {})
    }

    fn copy_file(&self, from: &Path, to: &Path) -> io::Result<()> {
        self.copy_file_with_progress(from, to, &mut |_, _| {})
    }

    /// A file inside an archive cannot be linked: it is unpacked.
    fn hard_link(&self, from: &Path, to: &Path) -> io::Result<()> {
        if self.unpack(from, to, &mut |_, _| {})? {
            return Ok(());
        }
        self.inner.hard_link(from, to)
    }

    fn write_file(&self, path: &Path, contents: &[u8]) -> io::Result<()> {
        self.inner.write_file(path, contents)
    }

    fn touch(&self, path: &Path) -> io::Result<()> {
        self.inner.touch(path)
    }

    fn set_modified(&self, path: &Path, time: std::time::SystemTime) -> io::Result<()> {
        self.inner.set_modified(path, time)
    }

    fn set_mode(&self, path: &Path, mode: u32) -> io::Result<()> {
        self.inner.set_mode(path, mode)
    }

    fn remove_file(&self, path: &Path) -> io::Result<()> {
        if self.entry(path).is_some() {
            return Err(io::Error::other(format!(
                "{} is inside an archive",
                path.display()
            )));
        }
        self.inner.remove_file(path)
    }

    fn remove_dir(&self, path: &Path) -> io::Result<()> {
        self.inner.remove_dir(path)
    }

    fn free_space(&self, path: &Path) -> io::Result<Option<u64>> {
        self.inner.free_space(path)
    }

    /// Moving a file out of an archive unpacks it; the archive stays as it is.
    fn move_file_with_progress(
        &self,
        from: &Path,
        to: &Path,
        progress: ProgressFn<'_>,
    ) -> io::Result<()> {
        if self.unpack(from, to, progress)? {
            return Ok(());
        }
        self.inner.move_file_with_progress(from, to, progress)
    }

    fn copy_file_with_progress(
        &self,
        from: &Path,
        to: &Path,
        progress: ProgressFn<'_>,
    ) -> io::Result<()> {
        if self.unpack(from, to, progress)? {
            return Ok(());
        }
        self.inner.copy_file_with_progress(from, to, progress)
    }
}

/// Lets a port that needs a real file (ffprobe, tag reader, fingerprinter) read files inside
/// archives: they are unpacked to a temporary file first (see [`ArchiveFileSystem::with_local`]).
pub struct Unpacking<T: ?Sized> {
    archives: Arc<ArchiveFileSystem>,
    inner: Arc<T>,
}

impl<T: ?Sized> Unpacking<T> {
    pub fn new(archives: Arc<ArchiveFileSystem>, inner: Arc<T>) -> Self {
        Self { archives, inner }
    }
}

impl MediaInspector for Unpacking<dyn MediaInspector> {
    fn inspect(&self, path: &Path) -> Result<MediaInfo, PortError> {
        self.archives.with_local(path, |p| self.inner.inspect(p))
    }
}

impl TagReader for Unpacking<dyn TagReader> {
    fn read_tags(&self, path: &Path) -> Result<Option<Track>, PortError> {
        self.archives.with_local(path, |p| self.inner.read_tags(p))
    }
}

impl Fingerprinter for Unpacking<dyn Fingerprinter> {
    fn fingerprint(&self, path: &Path) -> Result<Fingerprint, PortError> {
        self.archives
            .with_local(path, |p| self.inner.fingerprint(p))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::InMemoryFileSystem;
    use std::time::{Duration, SystemTime};

    /// Archives with fixed contents; unpacking writes the entry name into the target.
    struct FakeReader {
        fs: Arc<InMemoryFileSystem>,
        archives: HashMap<PathBuf, Vec<ArchiveEntry>>,
        /// (entry, target, limit) of every extraction.
        extracted: Mutex<Vec<(String, PathBuf, Option<u64>)>>,
        reads: Mutex<usize>,
    }

    impl ArchiveReader for FakeReader {
        fn entries(&self, archive: &Path) -> Result<Vec<ArchiveEntry>, PortError> {
            *self.reads.lock().unwrap() += 1;
            self.archives
                .get(archive)
                .cloned()
                .ok_or_else(|| PortError("not an archive".into()))
        }

        fn extract(
            &self,
            archive: &Path,
            entry: &str,
            target: &Path,
            limit: Option<u64>,
            progress: ProgressFn<'_>,
        ) -> Result<(), PortError> {
            let size = self.archives[archive]
                .iter()
                .find(|e| e.name == entry)
                .ok_or_else(|| PortError(format!("no {entry}")))?
                .size;
            self.extracted
                .lock()
                .unwrap()
                .push((entry.to_string(), target.to_path_buf(), limit));
            if entry.contains("broken") {
                self.fs.write_file(target, b"half").unwrap();
                return Err(PortError("CRC error".into()));
            }
            self.fs.write_file(target, entry.as_bytes()).unwrap();
            progress(size, size);
            Ok(())
        }
    }

    fn entry(name: &str, size: u64) -> ArchiveEntry {
        ArchiveEntry {
            name: name.into(),
            size,
        }
    }

    fn setup() -> (Arc<InMemoryFileSystem>, Arc<FakeReader>, ArchiveFileSystem) {
        let fs = Arc::new(InMemoryFileSystem::with_files(&[
            "/dl/Show/Show.S01.part1.rar",
            "/dl/Show/Show.S01.part2.rar",
            "/dl/Show/Show.S01.nfo",
            "/dl/Movie.zip",
            "/dl/Broken.7z",
            "/dl/Other.mkv",
        ]));
        let reader = Arc::new(FakeReader {
            fs: fs.clone(),
            archives: HashMap::from([
                (
                    PathBuf::from("/dl/Show/Show.S01.part1.rar"),
                    vec![
                        entry("Show.S01E01.mkv", 700),
                        entry("Show.S01E02.mkv", 800),
                        entry("Subs/Show.S01E01.de.srt", 5),
                        entry("Show.S01E03.broken.mkv", 9),
                    ],
                ),
                (
                    PathBuf::from("/dl/Movie.zip"),
                    vec![
                        entry("Movie.2020.mkv", 1000),
                        entry("01 Song.flac", 30),
                        entry("../evil.mkv", 1),
                        entry("/abs.mkv", 1),
                        entry("C:/x.mkv", 1),
                    ],
                ),
            ]),
            extracted: Mutex::new(Vec::new()),
            reads: Mutex::new(0),
        });
        let archives = ArchiveFileSystem::new(fs.clone(), reader.clone(), PathBuf::from("/tmp"));
        (fs, reader, archives)
    }

    #[test]
    fn archive_names_and_volumes() {
        for first in [
            "a.rar",
            "A.ZIP",
            "a.7z",
            "a.part1.rar",
            "a.part01.rar",
            "a.tar",
            "a.tar.gz",
            "A.TGZ",
            "a.tar.bz2",
            "a.tbz2",
            "a.tar.xz",
            "a.txz",
            "a.tar.zst",
        ] {
            assert!(is_archive(Path::new(first)), "{first}");
            assert!(!is_extra_volume(Path::new(first)), "{first}");
        }
        for extra in [
            "a.part2.rar",
            "a.part10.rar",
            "a.r00",
            "a.R15",
            "a.z01",
            "a.7z.002",
        ] {
            assert!(!is_archive(Path::new(extra)), "{extra}");
            assert!(is_extra_volume(Path::new(extra)), "{extra}");
        }
        for neither in [
            "a.mkv",
            "a.rarx",
            "a.part.mkv",
            "rar",
            "a.mp3",
            "a.gz",
            "notes.bz2",
            "a.zst",
        ] {
            assert!(!is_archive(Path::new(neither)), "{neither}");
            assert!(!is_extra_volume(Path::new(neither)), "{neither}");
        }

        assert_eq!(
            archive_of(Path::new("/dl/Show.rar/Season 1/a.mkv")),
            Some((PathBuf::from("/dl/Show.rar"), "Season 1/a.mkv".into()))
        );
        assert_eq!(archive_of(Path::new("/dl/Show.rar")), None);
        assert_eq!(archive_of(Path::new("/dl/Show/a.mkv")), None);
        assert_eq!(
            outside(Path::new("/dl/Show.rar/a.mkv")),
            PathBuf::from("/dl/Show.rar")
        );
        assert_eq!(outside(Path::new("/dl/a.mkv")), PathBuf::from("/dl/a.mkv"));

        let fs = InMemoryFileSystem::with_files(&[
            "/dl/a.rar",
            "/dl/a.r00",
            "/dl/a.r01",
            "/dl/b.rar",
            "/dl/b.r00",
            "/dl/c.part1.rar",
            "/dl/c.part2.rar",
            "/dl/cc.part2.rar",
            "/dl/d.7z",
            "/dl/d.7z.002",
        ]);
        let names = |archive: &str| {
            volumes(&fs, Path::new(archive))
                .iter()
                .map(|v| lower_name(v))
                .collect::<Vec<_>>()
        };
        assert_eq!(names("/dl/a.rar"), ["a.rar", "a.r00", "a.r01"]);
        assert_eq!(names("/dl/c.part1.rar"), ["c.part1.rar", "c.part2.rar"]);
        assert_eq!(names("/dl/d.7z"), ["d.7z", "d.7z.002"]);
    }

    #[test]
    fn archives_are_folders_in_recursive_listings() {
        let (_, reader, archives) = setup();
        let files = archives.list_files(Path::new("/dl"), true).unwrap();
        let expected: Vec<PathBuf> = [
            "/dl/Broken.7z",
            "/dl/Movie.zip/01 Song.flac",
            "/dl/Movie.zip/Movie.2020.mkv",
            "/dl/Other.mkv",
            "/dl/Show/Show.S01.nfo",
            "/dl/Show/Show.S01.part1.rar/Show.S01E01.mkv",
            "/dl/Show/Show.S01.part1.rar/Show.S01E02.mkv",
            "/dl/Show/Show.S01.part1.rar/Show.S01E03.broken.mkv",
            "/dl/Show/Show.S01.part1.rar/Subs/Show.S01E01.de.srt",
        ]
        .iter()
        .map(PathBuf::from)
        .collect();
        assert_eq!(
            files, expected,
            "second volume hidden, broken archive stays a file"
        );
        // Listed once while unchanged.
        archives.list_files(Path::new("/dl"), true).unwrap();
        assert_eq!(*reader.reads.lock().unwrap(), 3);

        let flat = archives.list_files(Path::new("/dl"), false).unwrap();
        assert!(flat.contains(&PathBuf::from("/dl/Movie.zip")));

        let rar = Path::new("/dl/Show/Show.S01.part1.rar");
        assert!(archives.is_dir(rar));
        assert!(archives.is_dir(&rar.join("Subs")));
        assert!(!archives.is_dir(&rar.join("Show.S01E01.mkv")));
        assert!(!archives.is_dir(Path::new("/dl/Broken.7z")));
        assert_eq!(
            archives.list_files(rar, false).unwrap().len(),
            3,
            "not into Subs"
        );
        assert_eq!(
            archives.list_files(&rar.join("Subs"), false).unwrap(),
            vec![rar.join("Subs").join("Show.S01E01.de.srt")]
        );
        assert!(archives.exists(&rar.join("Show.S01E02.mkv")));
        assert!(!archives.exists(&rar.join("Show.S01E09.mkv")));
    }

    #[test]
    fn samples_in_archives_are_left_out() {
        assert!(is_sample("Movie.2020.sample.mkv"));
        assert!(is_sample("Sample/movie.mkv"));
        assert!(is_sample("movie-SAMPLE.mkv"));
        assert!(!is_sample("Samplers.2020.mkv"));
        let fs = Arc::new(InMemoryFileSystem::with_files(&["/dl/Movie.zip"]));
        let reader = Arc::new(FakeReader {
            fs: fs.clone(),
            archives: HashMap::from([(
                PathBuf::from("/dl/Movie.zip"),
                vec![
                    entry("Movie.2020.mkv", 9),
                    entry("Movie.2020.sample.mkv", 1),
                    entry("Sample/movie.mkv", 1),
                ],
            )]),
            extracted: Mutex::new(Vec::new()),
            reads: Mutex::new(0),
        });
        let archives = ArchiveFileSystem::new(fs, reader, PathBuf::from("/tmp"));
        assert_eq!(
            archives.list_files(Path::new("/dl"), true).unwrap(),
            vec![PathBuf::from("/dl/Movie.zip/Movie.2020.mkv")]
        );
        assert!(!archives.exists(Path::new("/dl/Movie.zip/Movie.2020.sample.mkv")));
        assert!(
            archives
                .copy_file(
                    Path::new("/dl/Movie.zip/Movie.2020.sample.mkv"),
                    Path::new("/lib/x.mkv")
                )
                .is_err(),
            "never unpacked"
        );
    }

    fn nested_setup() -> (Arc<InMemoryFileSystem>, Arc<FakeReader>, ArchiveFileSystem) {
        let fs = Arc::new(InMemoryFileSystem::with_files(&["/dl/Film.tar"]));
        let reader = Arc::new(FakeReader {
            fs: fs.clone(),
            archives: HashMap::from([(
                PathBuf::from("/dl/Film.tar"),
                vec![
                    entry("Film/film.nfo", 3),
                    entry("Film/film.rar", 13),
                    entry("Film/film.r00", 13),
                    entry("Film/film.r01", 13),
                    entry("Film/Sample/film.rar", 13),
                ],
            )]),
            extracted: Mutex::new(Vec::new()),
            reads: Mutex::new(0),
        });
        let archives = ArchiveFileSystem::new(fs.clone(), reader.clone(), PathBuf::from("/tmp"));
        (fs, reader, archives)
    }

    #[test]
    fn archives_inside_archives_are_unpacked_next_to_it() {
        assert_eq!(
            unpack_folder(Path::new("/dl/Film.tar")),
            Path::new("/dl/Film")
        );
        assert_eq!(
            unpack_folder(Path::new("/dl/Film.2020.tar.gz")),
            Path::new("/dl/Film.2020")
        );
        assert_eq!(
            unpack_folder(Path::new("/dl/.zip")),
            Path::new("/dl/.zip-unpacked")
        );

        let (fs, reader, archives) = nested_setup();
        let tar = Path::new("/dl/Film.tar");
        assert_eq!(
            archives.nested(tar),
            vec!["Film/film.rar", "Film/film.r00", "Film/film.r01"],
            "the sample is left out"
        );
        assert!(!archives.is_unpacked(tar));
        let mut seen = Vec::new();
        let folder = archives
            .unpack_nested(tar, &mut |done, total| seen.push((done, total)))
            .unwrap();
        assert_eq!(folder, Path::new("/dl/Film"));
        let order: Vec<String> = reader
            .extracted
            .lock()
            .unwrap()
            .iter()
            .map(|(e, _, _)| e.clone())
            .collect();
        assert_eq!(
            order,
            ["Film/film.r00", "Film/film.r01", "Film/film.rar"],
            "first volume last"
        );
        assert_eq!(seen.last(), Some(&(39, 39)));
        assert!(fs.exists(Path::new("/dl/Film/Film/film.rar")));
        assert!(fs.exists(Path::new("/dl/Film/Film/film.r01")));
        assert!(!fs.exists(Path::new("/dl/Film/Film/film.rar.mediasort-part")));
        assert!(archives.is_unpacked(tar));
        // The tar lists its other files only; the RAR is read in its folder.
        let listed = archives.list_files(Path::new("/dl"), true).unwrap();
        assert!(listed.contains(&PathBuf::from("/dl/Film.tar/Film/film.nfo")));
        assert!(!listed.contains(&PathBuf::from("/dl/Film.tar/Film/film.rar")));

        // Again: what is there already is kept, a file with another size is unpacked again.
        for name in ["film.rar", "film.r00", "film.r01"] {
            fs.set_size(&format!("/dl/Film/Film/{name}"), 13);
        }
        fs.set_size("/dl/Film/Film/film.r01", 5);
        archives.unpack_nested(tar, &mut |_, _| {}).unwrap();
        assert_eq!(reader.extracted.lock().unwrap().len(), 4);
        assert!(
            archives
                .unpack_nested(Path::new("/dl/Other.zip"), &mut |_, _| {})
                .is_err()
        );
    }

    #[test]
    fn entries_have_their_size_and_the_newest_time_of_all_volumes() {
        let (fs, _, archives) = setup();
        let t = |s| SystemTime::UNIX_EPOCH + Duration::from_secs(s);
        fs.set_modified(Path::new("/dl/Show/Show.S01.part1.rar"), t(100))
            .unwrap();
        fs.set_modified(Path::new("/dl/Show/Show.S01.part2.rar"), t(200))
            .unwrap();
        let stat = archives
            .stat(Path::new("/dl/Show/Show.S01.part1.rar/Show.S01E02.mkv"))
            .unwrap();
        assert_eq!(stat.size, 800);
        assert_eq!(stat.modified, Some(t(200)));
        assert!(archives.stat(Path::new("/dl/Show/x.rar/a.mkv")).is_err());
    }

    #[test]
    fn moving_or_copying_out_of_an_archive_unpacks_and_keeps_the_archive() {
        let (fs, reader, archives) = setup();
        let source = Path::new("/dl/Movie.zip/Movie.2020.mkv");
        let target = Path::new("/movies/Movie (2020)/Movie (2020).mkv");
        let mut seen = Vec::new();
        archives
            .move_file_with_progress(source, target, &mut |done, total| seen.push((done, total)))
            .unwrap();
        assert_eq!(seen, [(1000, 1000)]);
        assert_eq!(
            fs.contents.lock().unwrap()
                [&PathBuf::from("/movies/Movie (2020)/Movie (2020).mkv.mediasort-part")],
            b"Movie.2020.mkv",
            "unpacked under a temporary name …"
        );
        let files = fs.files();
        assert!(files.contains(&target.to_path_buf()), "… then renamed");
        assert!(
            !files
                .iter()
                .any(|f| f.to_string_lossy().ends_with(PART_SUFFIX))
        );
        assert!(files.contains(&PathBuf::from("/dl/Movie.zip")));
        assert!(archives.exists(source), "the archive still has it");

        archives
            .copy_file(
                Path::new("/dl/Movie.zip/01 Song.flac"),
                Path::new("/m/a.flac"),
            )
            .unwrap();
        archives
            .hard_link(
                Path::new("/dl/Movie.zip/01 Song.flac"),
                Path::new("/m/b.flac"),
            )
            .unwrap();
        assert_eq!(reader.extracted.lock().unwrap().len(), 3);
        assert!(fs.files().contains(&PathBuf::from("/m/b.flac")));

        // A failed unpack leaves nothing behind.
        let broken = Path::new("/dl/Show/Show.S01.part1.rar/Show.S01E03.broken.mkv");
        let err = archives
            .move_file(broken, Path::new("/tv/e3.mkv"))
            .unwrap_err();
        assert_eq!(err.to_string(), "CRC error");
        assert!(!fs.files().iter().any(|f| f.starts_with("/tv")));

        assert!(archives.remove_file(source).is_err());
        // Other files are moved as usual.
        archives
            .move_file(Path::new("/dl/Other.mkv"), Path::new("/x/Other.mkv"))
            .unwrap();
        assert!(fs.files().contains(&PathBuf::from("/x/Other.mkv")));
    }

    #[test]
    fn files_in_archives_are_planned_and_renamed_next_to_the_archive() {
        use crate::rename::{Formats, PlanOutcome, RenameAction, RenameService};
        use crate::resolver::ParsedNameResolver;
        use crate::testing::{StubParser, episode_release};
        use mediasort_format::{Format, RenderOptions};

        let (fs, _, archives) = setup();
        let parser = StubParser::default()
            .with("Show.S01E01.mkv", episode_release("Show", 1, 1))
            .with("Show.S01E01.de.srt", episode_release("Show", 1, 1));
        let service = RenameService::new(
            Arc::new(archives),
            Arc::new(parser),
            Arc::new(ParsedNameResolver),
        );
        let formats = Formats::new(Some(Format::parse("{n} - {s00e00}").unwrap()), None);
        let options = RenderOptions { separator: '/' };
        let plan = service.plan(
            &[PathBuf::from("/dl/Show/Show.S01.part1.rar")],
            &formats,
            &options,
        );
        let targets: Vec<(String, String)> = plan
            .iter()
            .filter_map(|item| match &item.outcome {
                PlanOutcome::Rename { target, .. } => Some((
                    item.source.to_string_lossy().replace('\\', "/"),
                    target.to_string_lossy().replace('\\', "/"),
                )),
                PlanOutcome::Skip(_) => None,
            })
            .collect();
        assert_eq!(
            targets,
            [
                (
                    "/dl/Show/Show.S01.part1.rar/Show.S01E01.mkv".to_string(),
                    "/dl/Show/Show - S01E01.mkv".to_string()
                ),
                (
                    "/dl/Show/Show.S01.part1.rar/Subs/Show.S01E01.de.srt".to_string(),
                    "/dl/Show/Show - S01E01.srt".to_string()
                ),
            ]
        );
        let results = service.execute(&plan, RenameAction::Move);
        assert!(
            fs.files()
                .contains(&PathBuf::from("/dl/Show/Show - S01E01.mkv"))
        );
        assert!(
            fs.files()
                .contains(&PathBuf::from("/dl/Show/Show.S01.part1.rar")),
            "{results:?}"
        );
    }

    struct Size(Arc<InMemoryFileSystem>);

    impl MediaInspector for Size {
        fn inspect(&self, path: &Path) -> Result<MediaInfo, PortError> {
            let data = self.0.contents.lock().unwrap().get(path).cloned();
            Ok(MediaInfo {
                container: data.map(|d| d.len().to_string()),
                ..Default::default()
            })
        }
    }

    #[test]
    fn ports_read_a_temporary_copy_of_files_inside_archives() {
        let (fs, reader, archives) = setup();
        let archives = Arc::new(archives);
        let inspector: Arc<dyn MediaInspector> = Arc::new(Size(fs.clone()));
        let unpacking = Unpacking::new(archives.clone(), inspector);
        let info = unpacking
            .inspect(Path::new("/dl/Movie.zip/Movie.2020.mkv"))
            .unwrap();
        assert_eq!(
            info.container.as_deref(),
            Some("14"),
            "ran on the unpacked copy"
        );
        archives
            .with_local(Path::new("/dl/Movie.zip/01 Song.flac"), |p| {
                assert_eq!(p.file_name().unwrap(), "01 Song.flac", "keeps the name");
                Ok(())
            })
            .unwrap();
        let extracted = reader.extracted.lock().unwrap().clone();
        assert_eq!(
            extracted[0].2,
            Some(VIDEO_HEAD),
            "only the start of a video"
        );
        assert_eq!(extracted[1].2, None, "audio in full");
        assert!(extracted[0].1.starts_with("/tmp"));
        assert!(
            !fs.files().iter().any(|f| f.starts_with("/tmp")),
            "copies are deleted"
        );
        // Other files are read where they are.
        let info = unpacking.inspect(Path::new("/dl/Other.mkv")).unwrap();
        assert_eq!(info.container, None);
        assert_eq!(reader.extracted.lock().unwrap().len(), 2);
    }
}
