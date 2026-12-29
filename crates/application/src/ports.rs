//! Ports: interfaces the use cases depend on. Adapters (infra, providers) implement them.

use std::collections::BTreeSet;
use std::io;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use mediasort_domain::{Episode, ExternalIds, MediaInfo, Movie, Photo, ReleaseInfo, Taken, Track};
use thiserror::Error;

/// Error reported by an adapter (external tool, web service …).
#[derive(Debug, Clone, PartialEq, Eq, Error)]
#[error("{0}")]
pub struct PortError(pub String);

/// Size and modification time of a file (used to detect files that are still being written).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FileStat {
    pub size: u64,
    pub modified: Option<SystemTime>,
}

/// Current time (a port, so tests can control it).
pub trait Clock: Send + Sync {
    fn now(&self) -> SystemTime;
}

/// Called with (bytes copied, total bytes) while file data is copied.
pub type ProgressFn<'a> = &'a mut dyn FnMut(u64, u64);

/// Access to files and folders.
pub trait FileSystem: Send + Sync {
    fn is_dir(&self, path: &Path) -> bool;
    fn exists(&self, path: &Path) -> bool;
    fn stat(&self, path: &Path) -> io::Result<FileStat>;
    /// Files in `dir` (sorted); with `recursive` also in all subfolders.
    fn list_files(&self, dir: &Path, recursive: bool) -> io::Result<Vec<PathBuf>>;
    fn create_dir_all(&self, path: &Path) -> io::Result<()>;
    fn move_file(&self, from: &Path, to: &Path) -> io::Result<()>;
    fn copy_file(&self, from: &Path, to: &Path) -> io::Result<()>;
    fn hard_link(&self, from: &Path, to: &Path) -> io::Result<()>;
    /// Creates or replaces a file with the given contents.
    fn write_file(&self, path: &Path, contents: &[u8]) -> io::Result<()>;
    /// Sets the modification time of a file to now.
    fn touch(&self, path: &Path) -> io::Result<()>;
    /// Sets the modification time of a file.
    fn set_modified(&self, path: &Path, time: SystemTime) -> io::Result<()>;
    /// Sets the Unix permission bits of a file (`0o664`); does nothing where there are none
    /// (Windows).
    fn set_mode(&self, path: &Path, mode: u32) -> io::Result<()>;
    fn remove_file(&self, path: &Path) -> io::Result<()>;
    /// Removes a folder only when it is empty.
    fn remove_dir(&self, path: &Path) -> io::Result<()>;

    /// Bytes free for new files on the drive or share holding `path`; `None` when unknown.
    fn free_space(&self, path: &Path) -> io::Result<Option<u64>> {
        let _ = path;
        Ok(None)
    }

    /// Like [`FileSystem::move_file`], reporting progress while data is copied
    /// (to another drive or share; a plain rename may report nothing).
    fn move_file_with_progress(
        &self,
        from: &Path,
        to: &Path,
        progress: ProgressFn<'_>,
    ) -> io::Result<()> {
        let _ = progress;
        self.move_file(from, to)
    }

    /// Like [`FileSystem::copy_file`], reporting progress.
    fn copy_file_with_progress(
        &self,
        from: &Path,
        to: &Path,
        progress: ProgressFn<'_>,
    ) -> io::Result<()> {
        let _ = progress;
        self.copy_file(from, to)
    }
}

/// What a subtitle is wanted for: a renamed video and what it was recognized as.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SubtitleQuery {
    /// The video (its hash finds subtitles made for exactly this release).
    pub video: PathBuf,
    /// TMDb id of the movie, or of the series for an episode.
    pub tmdb_id: Option<u64>,
    /// Season and episode of an episode.
    pub episode: Option<(u32, u32)>,
    /// ISO 639-1 code, e.g. `de`.
    pub language: String,
}

/// A subtitle found by a [`SubtitleProvider`].
#[derive(Debug, Clone, PartialEq)]
pub struct SubtitleCandidate {
    /// Id to download it with.
    pub file_id: u64,
    /// Release it was made for.
    pub release: String,
    /// Made for exactly this video file (same hash).
    pub hash_match: bool,
    pub downloads: u64,
    pub hearing_impaired: bool,
    /// Translated by a machine or an AI.
    pub machine_translated: bool,
}

/// Finds and downloads subtitles (OpenSubtitles).
pub trait SubtitleProvider: Send + Sync {
    fn search(&self, query: &SubtitleQuery) -> Result<Vec<SubtitleCandidate>, PortError>;
    /// The subtitle file (SRT).
    fn download(&self, file_id: u64) -> Result<Vec<u8>, PortError>;
}

/// Reads what a photo (or a video in photo mode) says about itself.
pub trait PhotoReader: Send + Sync {
    /// EXIF data, or what a video says about its recording; an empty [`Photo`] when the file
    /// has nothing (screenshots).
    fn read_photo(&self, path: &Path) -> Result<Photo, PortError>;
    /// When a video was recorded, from its UTC time stamp converted to the local time zone
    /// (used when neither the phone's own date nor the file name says it).
    fn recorded(&self, path: &Path) -> Option<Taken> {
        let _ = path;
        None
    }
    /// The file's modification time in local time (the last fallback for the date).
    fn modified(&self, path: &Path) -> Option<Taken>;
}

/// Changes to the metadata of a photo after it is moved or copied.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PhotoEdit {
    /// Removes the place: GPS position (EXIF, XMP, videos) and place names (XMP, IPTC).
    pub remove_location: bool,
    /// Removes everything but date, camera, exposure, orientation and keywords
    /// (serial numbers, owner, maker notes, software, comments …).
    pub remove_private: bool,
    /// Keywords added to the photo (Windows "Tags", EXIF XPKeywords); existing ones stay.
    pub tags: Vec<String>,
}

impl PhotoEdit {
    pub fn is_empty(&self) -> bool {
        !self.remove_location && !self.remove_private && self.tags.is_empty()
    }
}

/// What [`PhotoEditor::edit`] did with one file.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PhotoEdited {
    /// False when the file type cannot be edited (RAW, MKV) and nothing was done.
    pub supported: bool,
    /// Where the original data was kept, for [`PhotoEditor::restore`].
    pub original: Option<PathBuf>,
    /// Something that could not be removed.
    pub note: Option<String>,
}

/// Writes [`PhotoEdit`]s into photo files.
pub trait PhotoEditor: Send + Sync {
    /// With `undoable` the replaced data is kept first; nothing is changed when that fails.
    fn edit(&self, path: &Path, edit: &PhotoEdit, undoable: bool)
    -> Result<PhotoEdited, PortError>;
    /// Puts the data kept in `original` back into the file; fails when it was changed since.
    fn restore(&self, path: &Path, original: &Path) -> Result<(), PortError>;
}

/// A value in the tags of a music file.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum TagField {
    Artist,
    AlbumArtist,
    Album,
    Title,
    Genre,
    Year,
    Track,
    TrackTotal,
    Disc,
    DiscTotal,
}

/// New values for the tags of a music file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TagEdit {
    /// The fields that are written; all others stay as they are in the file.
    pub fields: BTreeSet<TagField>,
    /// Their values; `None` removes the tag.
    pub values: Track,
}

/// Writes music tags.
pub trait TagWriter: Send + Sync {
    /// With `undoable` the replaced data is kept first, for [`PhotoEditor::restore`]; returns
    /// where. Nothing is changed when that, or writing any of the values, is not possible.
    fn write_tags(
        &self,
        path: &Path,
        edit: &TagEdit,
        undoable: bool,
    ) -> Result<Option<PathBuf>, PortError>;
}

/// A media server whose library can be told to look for new files (Jellyfin, Emby, Plex, Kodi).
pub trait MediaServer: Send + Sync {
    /// Shown in reports ("Jellyfin", "Plex" …).
    fn name(&self) -> String;
    /// Asks the server to scan its library for new files of `category`.
    fn refresh(&self, category: crate::rename::Category) -> Result<(), PortError>;
}

/// Runs a user script on the system shell (PowerShell on Windows, `sh` elsewhere).
pub trait ScriptRunner: Send + Sync {
    /// Runs `script` with the given extra environment variables; returns its output.
    /// A script that exits with an error is an `Err` with its output.
    fn run(&self, script: &str, env: &[(&str, String)]) -> Result<String, PortError>;
}

/// Extracts information from a file name.
pub trait ReleaseParser: Send + Sync {
    fn parse(&self, file_name: &str) -> ReleaseInfo;
}

/// Reads technical properties of a media file.
pub trait MediaInspector: Send + Sync {
    fn inspect(&self, path: &Path) -> Result<MediaInfo, PortError>;
}

/// Finds the episode a parsed release refers to (online database or offline).
pub trait EpisodeResolver: Send + Sync {
    fn resolve(&self, release: &ReleaseInfo) -> Result<Option<Episode>, PortError>;

    /// Like [`EpisodeResolver::resolve`], for the series with this database id (a match the
    /// user picked). Resolvers without ids ignore it.
    fn resolve_series(&self, id: u64, release: &ReleaseInfo) -> Result<Option<Episode>, PortError> {
        let _ = id;
        self.resolve(release)
    }

    /// Series that could be meant by `query` (for picking another match).
    fn series_candidates(
        &self,
        query: &str,
        year: Option<i32>,
    ) -> Result<Vec<Candidate>, PortError> {
        let _ = (query, year);
        Ok(Vec::new())
    }
}

/// Description and pictures of a series or movie, for NFO files and artwork.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct MediaDetails {
    pub title: String,
    pub original_title: String,
    pub year: Option<i32>,
    /// First air date / release date (`2017-12-01`).
    pub premiered: Option<String>,
    pub plot: String,
    pub genres: Vec<String>,
    /// Average user rating, 0–10.
    pub rating: Option<f32>,
    /// IMDb rating (0–10) and number of votes, from OMDb.
    pub imdb_rating: Option<f32>,
    pub imdb_votes: Option<u64>,
    pub ids: ExternalIds,
    /// Picture URLs.
    pub poster: Option<String>,
    pub fanart: Option<String>,
}

/// Details of series and movies by database id, and picture downloads.
pub trait MetadataProvider: Send + Sync {
    fn series_details(&self, id: u64) -> Result<Option<MediaDetails>, PortError>;
    fn movie_details(&self, id: u64) -> Result<Option<MediaDetails>, PortError>;
    fn download(&self, url: &str) -> Result<Vec<u8>, PortError>;
}

/// A possible match in an online database.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Candidate {
    pub id: u64,
    pub title: String,
    pub original_title: String,
    pub year: Option<i32>,
    pub overview: String,
}

/// Reads the music tags of an audio file (ID3, Vorbis comments, MP4 atoms …).
pub trait TagReader: Send + Sync {
    /// `None` when the file has no tags at all.
    fn read_tags(&self, path: &Path) -> Result<Option<Track>, PortError>;
}

/// Chromaprint fingerprint of an audio file, as AcoustID wants it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Fingerprint {
    /// Length of the whole file in seconds.
    pub duration: u32,
    /// Compressed fingerprint, URL-safe Base64 (like `fpcalc` prints it).
    pub value: String,
}

/// Computes audio fingerprints (Chromaprint).
pub trait Fingerprinter: Send + Sync {
    fn fingerprint(&self, path: &Path) -> Result<Fingerprint, PortError>;
}

/// Recognizes a recording by its sound (AcoustID): artist and title, `None` when unknown.
pub trait AudioIdentifier: Send + Sync {
    fn identify(&self, path: &Path) -> Result<Option<Track>, PortError>;
}

/// Completes music tags from an online database (MusicBrainz).
pub trait TrackResolver: Send + Sync {
    /// The best match for the artist and title (and album, if known) of `track`.
    fn resolve_track(&self, track: &Track) -> Result<Option<Track>, PortError>;
}

/// Finds the movie a parsed release refers to (online database or offline).
pub trait MovieResolver: Send + Sync {
    fn resolve_movie(&self, release: &ReleaseInfo) -> Result<Option<Movie>, PortError>;

    /// The movie with this database id (a match the user picked). Resolvers without ids
    /// fall back to the file name.
    fn resolve_movie_id(&self, id: u64, release: &ReleaseInfo) -> Result<Option<Movie>, PortError> {
        let _ = id;
        self.resolve_movie(release)
    }

    /// Movies that could be meant by `query`.
    fn movie_candidates(
        &self,
        query: &str,
        year: Option<i32>,
    ) -> Result<Vec<Candidate>, PortError> {
        let _ = (query, year);
        Ok(Vec::new())
    }
}

/// A file inside an archive.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArchiveEntry {
    /// Path inside the archive, folders separated by `/` (`Show/Show.S01E01.mkv`).
    pub name: String,
    /// Unpacked size in bytes.
    pub size: u64,
}

/// Reads archives (RAR – also split into volumes –, ZIP, 7z).
pub trait ArchiveReader: Send + Sync {
    /// The files in the archive (no folders).
    fn entries(&self, archive: &Path) -> Result<Vec<ArchiveEntry>, PortError>;

    /// Unpacks `entry` into the file `target` (created or replaced); with `limit` only its first
    /// `limit` bytes (enough for ffprobe). `progress` gets (bytes written, entry size).
    fn extract(
        &self,
        archive: &Path,
        entry: &str,
        target: &Path,
        limit: Option<u64>,
        progress: ProgressFn<'_>,
    ) -> Result<(), PortError>;
}
