//! Use case: plan new names for media files, then execute the plan (or only show it).

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fmt;
use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::sync::Arc;

use mediasort_format::{BlockFailure, Format, RenderOptions};

use mediasort_domain::photo::{bursts, events};
use mediasort_domain::{
    DateSource, Episode, Movie, Photo, Quality, ReleaseInfo, SeriesInfo, Taken, Track,
};

use crate::bindings::FileContext;
use crate::media_files::{
    MediaKind, PhotoFile, companion_video, extension, media_kind, photo_file, photo_stem,
    subtitle_language,
};
use crate::naming::{Edit, Identified, Naming, clean_name, name_file};
use crate::ports::{
    AudioIdentifier, EpisodeResolver, FileSystem, MediaInspector, MovieResolver, PhotoReader,
    ReleaseParser, TagEdit, TagReader, TrackResolver,
};

/// What to do with a planned rename.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum RenameAction {
    /// Only show what would happen.
    #[default]
    Test,
    Move,
    Copy,
    HardLink,
}

impl RenameAction {
    pub fn as_str(self) -> &'static str {
        match self {
            RenameAction::Test => "test",
            RenameAction::Move => "move",
            RenameAction::Copy => "copy",
            RenameAction::HardLink => "hardlink",
        }
    }
}

impl FromStr for RenameAction {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "test" => Ok(RenameAction::Test),
            "move" => Ok(RenameAction::Move),
            "copy" => Ok(RenameAction::Copy),
            "hardlink" | "link" => Ok(RenameAction::HardLink),
            other => Err(format!(
                "unknown action '{other}' (expected test, move, copy or hardlink)"
            )),
        }
    }
}

/// Why a file is not renamed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SkipReason {
    NotRecognized,
    /// A kind of media (episode, movie, music) that is not sorted this time.
    OtherKind(&'static str),
    /// An audio file without artist and title tags.
    NoTags,
    /// The tags of an audio file could not be read.
    TagsUnreadable(String),
    /// An other file (cover, nfo …) in a folder without renamed media files.
    NoMediaInFolder,
    NoMatch,
    LookupFailed(String),
    EmptyName,
    /// The last part of the format (the file name) rendered empty.
    NoFileName(String),
    AlreadyNamed,
    DuplicateTarget(PathBuf),
    /// The target exists and conflicts are skipped (see [`Conflict::Skip`]).
    TargetExists(PathBuf),
    /// The target exists and is at least as good (see [`Conflict::Better`]).
    ExistingIsBetter {
        target: PathBuf,
        existing: String,
        new: String,
    },
    /// The preview was stopped before this file was looked up.
    Cancelled,
    /// The format uses `{drive}` but no drive is set.
    NoDrive,
    /// No drive for `{drive}` can be reached or has room for the file (why, per drive).
    NoDriveAvailable(String),
    /// An `.xmp` / `.aae` file without a photo of the same name.
    Sidecar,
}

impl fmt::Display for SkipReason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            SkipReason::NotRecognized => f.write_str("not recognized as an episode or movie"),
            SkipReason::OtherKind("episode") => {
                f.write_str("an episode (series are not sorted this time)")
            }
            SkipReason::OtherKind("movie") => {
                f.write_str("a movie (movies are not sorted this time)")
            }
            SkipReason::OtherKind(kind) => write!(f, "{kind} (not sorted this time)"),
            SkipReason::NoTags => f.write_str("no music tags (artist and title) found"),
            SkipReason::TagsUnreadable(e) => write!(f, "cannot read the music tags: {e}"),
            SkipReason::NoMediaInFolder => f.write_str("no media file of this folder is renamed"),
            SkipReason::NoMatch => f.write_str("no match found in the database"),
            SkipReason::LookupFailed(e) => write!(f, "lookup failed: {e}"),
            SkipReason::EmptyName => f.write_str("format produced an empty name"),
            SkipReason::NoFileName(blocks) => write!(
                f,
                "the format gives no file name: the part after the last / or \\ is empty{}",
                if blocks.is_empty() {
                    String::new()
                } else {
                    format!(" ({blocks})")
                }
            ),
            SkipReason::AlreadyNamed => f.write_str("already named correctly"),
            SkipReason::DuplicateTarget(t) => {
                write!(f, "another file is renamed to {}", t.display())
            }
            SkipReason::TargetExists(t) => write!(f, "{} already exists", t.display()),
            SkipReason::ExistingIsBetter { existing, new, .. } => write!(
                f,
                "the existing file is as good or better ({existing}) than this one ({new})"
            ),
            SkipReason::Cancelled => f.write_str("not looked up: the preview was stopped"),
            SkipReason::NoDrive => {
                f.write_str("the format uses {drive}, but no drive is set (Formats tab → Drives)")
            }
            SkipReason::NoDriveAvailable(why) => {
                write!(f, "no drive for {{drive}} available: {why}")
            }
            SkipReason::Sidecar => f.write_str("no photo of the same name is renamed"),
        }
    }
}

/// One format per kind of media. A kind without format is not renamed.
#[derive(Debug, Clone, Default)]
pub struct Formats {
    pub series: Option<Format>,
    pub movie: Option<Format>,
    pub music: Option<Format>,
    /// Photo mode: images and videos are named by when they were taken; nothing else is sorted.
    pub photo: Option<Format>,
}

impl Formats {
    pub fn new(series: Option<Format>, movie: Option<Format>) -> Self {
        Self {
            series,
            movie,
            music: None,
            photo: None,
        }
    }

    /// Photo mode (only photos and videos, see [`Formats::photo`]).
    pub fn photos(photo: Format) -> Self {
        Self {
            photo: Some(photo),
            ..Self::default()
        }
    }

    pub fn with_music(mut self, music: Option<Format>) -> Self {
        self.music = music;
        self
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum PlanOutcome {
    Rename {
        target: PathBuf,
        failures: Vec<BlockFailure>,
        /// The target exists and is replaced; why (shown to the user).
        replaces: Option<String>,
    },
    Skip(SkipReason),
}

impl PlanOutcome {
    /// Where the file goes, or would go if the target were free.
    pub fn target(&self) -> Option<&PathBuf> {
        match self {
            PlanOutcome::Rename { target, .. }
            | PlanOutcome::Skip(
                SkipReason::TargetExists(target)
                | SkipReason::DuplicateTarget(target)
                | SkipReason::ExistingIsBetter { target, .. },
            ) => Some(target),
            PlanOutcome::Skip(_) => None,
        }
    }
}

/// What happens when a target already exists.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Conflict {
    /// Keep the existing file, skip the new one.
    #[default]
    Skip,
    /// Replace the existing file when the new one has a better quality (resolution, HDR,
    /// codecs, size).
    Better,
    /// Always replace the existing file.
    Replace,
}

impl FromStr for Conflict {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "skip" => Ok(Conflict::Skip),
            "better" | "auto" => Ok(Conflict::Better),
            "replace" | "override" => Ok(Conflict::Replace),
            other => Err(format!(
                "unknown conflict handling {other:?} (skip, better or replace)"
            )),
        }
    }
}

/// Replaced files are moved into this folder next to them (undo brings them back).
pub const REPLACED_DIR: &str = ".mediasort-replaced";

/// What a media file was recognized as; each category has its own format and post-processing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Category {
    Series,
    Movie,
    Music,
    Photo,
}

impl Category {
    pub const ALL: [Category; 4] = [
        Category::Series,
        Category::Movie,
        Category::Music,
        Category::Photo,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Category::Series => "series",
            Category::Movie => "movie",
            Category::Music => "music",
            Category::Photo => "photo",
        }
    }
}

impl FromStr for Category {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Category::ALL
            .into_iter()
            .find(|c| c.as_str().eq_ignore_ascii_case(s.trim()))
            .ok_or_else(|| format!("unknown kind {s:?} (series, movie, music or photo)"))
    }
}

impl fmt::Display for Category {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// What a file was matched with in the database, and the search that found it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Match {
    pub category: Category,
    pub title: String,
    pub year: Option<i32>,
    /// Database id (TMDb); `None` offline.
    pub id: Option<u64>,
    /// Title and year taken from the file name (the key for [`RenameService::with_matches`]).
    pub query: String,
    pub query_year: Option<i32>,
    /// Season and episode, for an episode.
    pub episode: Option<(u32, u32)>,
}

/// Normalized lookup key of a title, as used by [`RenameService::with_matches`].
pub fn match_key(title: &str) -> String {
    title.trim().to_lowercase()
}

#[derive(Debug, Clone, PartialEq)]
pub struct PlanItem {
    pub source: PathBuf,
    pub outcome: PlanOutcome,
    pub warnings: Vec<String>,
    /// An other file (cover, nfo …) that only follows the media files of its folder.
    pub extra: bool,
    /// What the file was recognized as (`None` when it was not recognized, and for other files).
    pub category: Option<Category>,
    /// The series or movie it was matched with.
    pub matched: Option<Match>,
    /// Air date of the episode or release date of the movie (`YYYY-MM-DD`), when known.
    pub released: Option<String>,
    /// How the name came about, for [`RenameService::edit_plan`]; `None` for other files.
    pub origin: Option<Arc<Origin>>,
    /// Changes of the user that are written into the tags of a music file.
    pub tags: Option<TagEdit>,
}

/// How a planned name came about.
#[derive(Debug, Clone, PartialEq)]
pub struct Origin {
    /// What the name is made from, with the changes of the user. Also there for files that were
    /// not recognized, as far as their name tells, so the user can fill in the rest.
    pub naming: Option<Naming>,
    /// The name before looking for existing files …
    named: PlanOutcome,
    /// … and after.
    checked: PlanOutcome,
}

#[derive(Debug, Clone, PartialEq)]
pub enum ExecResult {
    /// Test mode: this would be done.
    Planned {
        source: PathBuf,
        target: PathBuf,
    },
    Done {
        source: PathBuf,
        target: PathBuf,
        /// Where the file that was at `target` went (see [`REPLACED_DIR`]).
        replaced: Option<PathBuf>,
    },
    Skipped {
        source: PathBuf,
        reason: String,
    },
    Failed {
        source: PathBuf,
        target: PathBuf,
        error: String,
    },
}

/// What happens to one plan item while a plan is executed.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum ExecProgress<'a> {
    /// The item is being worked on now.
    Started,
    /// File data copied so far (copy, or a move to another drive or share).
    Bytes { done: u64, total: u64 },
    /// The item is finished.
    Finished(&'a ExecResult),
}

/// Plans and executes renames. All dependencies are ports, injected at construction.
pub struct RenameService {
    fs: Arc<dyn FileSystem>,
    parser: Arc<dyn ReleaseParser>,
    resolver: Arc<dyn EpisodeResolver>,
    movie_resolver: Option<Arc<dyn MovieResolver>>,
    inspector: Option<Arc<dyn MediaInspector>>,
    tag_reader: Option<Arc<dyn TagReader>>,
    track_resolver: Option<Arc<dyn TrackResolver>>,
    audio_identifier: Option<Arc<dyn AudioIdentifier>>,
    /// Matches picked by the user: (category, title key) → database id.
    matches: HashMap<(Category, String), u64>,
    conflict: Conflict,
    /// Drives for `{drive}`: the chosen one first, then the ones to fall back to.
    drives: Vec<String>,
    /// Bytes a drive must keep free after a file was put on it.
    min_free: u64,
    /// Per plan: what is known about each drive (index in `drives`).
    drive_state: std::sync::Mutex<HashMap<usize, DriveState>>,
    photo_reader: Option<Arc<dyn PhotoReader>>,
    /// ISO 639-1 code for `{monthName}`.
    photo_language: String,
    /// Hours without a photo that end an event.
    event_gap: u32,
}

/// A drive for `{drive}` during one plan.
#[derive(Debug, Clone, Copy)]
enum DriveState {
    Unreachable,
    /// Free bytes (`None`: unknown) and the bytes of files of this plan put on it.
    Reachable {
        free: Option<u64>,
        planned: u64,
    },
}

/// `1.5 GB`
fn gigabytes(bytes: u64) -> String {
    format!("{:.1} GB", bytes as f64 / 1e9)
}

impl RenameService {
    pub fn new(
        fs: Arc<dyn FileSystem>,
        parser: Arc<dyn ReleaseParser>,
        resolver: Arc<dyn EpisodeResolver>,
    ) -> Self {
        Self {
            fs,
            parser,
            resolver,
            movie_resolver: None,
            inspector: None,
            tag_reader: None,
            track_resolver: None,
            audio_identifier: None,
            matches: HashMap::new(),
            conflict: Conflict::Skip,
            drives: Vec::new(),
            min_free: 0,
            drive_state: std::sync::Mutex::new(HashMap::new()),
            photo_reader: None,
            photo_language: "en".into(),
            event_gap: 4,
        }
    }

    /// The target drive formats use as `{drive}` (e.g. `\\NAS\Movies`); a format with
    /// `{drive}` skips its files while none is set.
    pub fn with_drive(mut self, drive: Option<String>) -> Self {
        self.drives = drive.filter(|d| !d.trim().is_empty()).into_iter().collect();
        self
    }

    /// Like [`Self::with_drive`], with drives to fall back to: a file goes to the first drive
    /// (`chosen`, else the first of `all`) that can be reached and keeps `min_free` bytes free
    /// after the file.
    pub fn with_drives(mut self, chosen: Option<String>, all: &[String], min_free: u64) -> Self {
        let mut drives: Vec<String> = chosen
            .filter(|d| !d.trim().is_empty())
            .into_iter()
            .collect();
        for d in all.iter().filter(|d| !d.trim().is_empty()) {
            if !drives.iter().any(|known| known.eq_ignore_ascii_case(d)) {
                drives.push(d.clone());
            }
        }
        self.drives = drives;
        self.min_free = min_free;
        self
    }

    /// The drive for a file of `size` bytes and a note when it is not the chosen one.
    fn pick_drive(&self, size: u64) -> Result<(String, Option<String>), SkipReason> {
        let mut state = self.drive_state.lock().unwrap_or_else(|e| e.into_inner());
        let mut why = Vec::new();
        for (i, drive) in self.drives.iter().enumerate() {
            let known = *state.entry(i).or_insert_with(|| {
                if self.fs.is_dir(Path::new(drive)) {
                    let free = self.fs.free_space(Path::new(drive)).ok().flatten();
                    DriveState::Reachable { free, planned: 0 }
                } else {
                    DriveState::Unreachable
                }
            });
            match known {
                DriveState::Unreachable => why.push(format!("{drive} cannot be reached")),
                DriveState::Reachable {
                    free: Some(free),
                    planned,
                } if free.saturating_sub(planned) < size.saturating_add(self.min_free) => {
                    why.push(format!(
                        "{drive} has {} free",
                        gigabytes(free.saturating_sub(planned))
                    ));
                }
                DriveState::Reachable { free, planned } => {
                    state.insert(
                        i,
                        DriveState::Reachable {
                            free,
                            planned: planned + size,
                        },
                    );
                    let note = (i > 0).then(|| format!("{}, so {drive} is used", why.join(", ")));
                    return Ok((drive.clone(), note));
                }
            }
        }
        Err(SkipReason::NoDriveAvailable(why.join(", ")))
    }

    /// What to do with targets that already exist.
    pub fn with_conflict(mut self, conflict: Conflict) -> Self {
        self.conflict = conflict;
        self
    }

    /// Uses these database ids instead of searching: (category, [`match_key`] of the title) → id.
    pub fn with_matches(mut self, matches: HashMap<(Category, String), u64>) -> Self {
        self.matches = matches;
        self
    }

    /// Reads the date and camera of photos (photo mode); month names in `language`.
    pub fn with_photo_reader(mut self, reader: Arc<dyn PhotoReader>, language: &str) -> Self {
        self.photo_reader = Some(reader);
        self.photo_language = language.to_string();
        self
    }

    /// Hours without a photo that end an event (`{event}`).
    pub fn with_event_gap(mut self, hours: u32) -> Self {
        self.event_gap = hours;
        self
    }

    /// Enables music (audio files, named from their tags).
    pub fn with_tag_reader(mut self, reader: Arc<dyn TagReader>) -> Self {
        self.tag_reader = Some(reader);
        self
    }

    /// Completes incomplete music tags online (album, year, track number); files without tags
    /// are looked up by the `Artist - Title` in their name.
    pub fn with_track_resolver(mut self, resolver: Arc<dyn TrackResolver>) -> Self {
        self.track_resolver = Some(resolver);
        self
    }

    /// Recognizes audio files without usable tags by their sound (AcoustID), before the file
    /// name is tried.
    pub fn with_audio_identifier(mut self, identifier: Arc<dyn AudioIdentifier>) -> Self {
        self.audio_identifier = Some(identifier);
        self
    }

    /// Enables movies (files that are no episodes).
    pub fn with_movie_resolver(mut self, resolver: Arc<dyn MovieResolver>) -> Self {
        self.movie_resolver = Some(resolver);
        self
    }

    pub fn with_inspector(mut self, inspector: Arc<dyn MediaInspector>) -> Self {
        self.inspector = Some(inspector);
        self
    }

    /// Expands folders (recursively) and keeps media files only. Sorted, without duplicates.
    pub fn collect(&self, inputs: &[PathBuf]) -> Vec<PathBuf> {
        self.collect_for(inputs, false)
    }

    /// [`Self::collect`]; in photo mode photos, videos and their sidecar files.
    fn collect_for(&self, inputs: &[PathBuf], photos: bool) -> Vec<PathBuf> {
        let mut files = BTreeSet::new();
        for input in inputs {
            if self.fs.is_dir(input) {
                files.extend(self.fs.list_files(input, true).unwrap_or_default());
            } else {
                files.insert(input.clone());
            }
        }
        files
            .into_iter()
            .filter(|f| {
                if photos {
                    photo_file(f).is_some() && !is_system_file(f)
                } else {
                    media_kind(f).is_some()
                }
            })
            .collect()
    }

    pub fn plan(
        &self,
        inputs: &[PathBuf],
        formats: &Formats,
        options: &RenderOptions,
    ) -> Vec<PlanItem> {
        self.plan_with_progress(inputs, formats, options, &|_| {})
    }

    /// [`Self::plan`], telling `progress` how many files there are and each item once it is
    /// ready (in any order; duplicates are only marked in the returned plan).
    pub fn plan_with_progress(
        &self,
        inputs: &[PathBuf],
        formats: &Formats,
        options: &RenderOptions,
        progress: &(dyn Fn(PlanProgress<'_>) + Sync),
    ) -> Vec<PlanItem> {
        self.plan_cancellable(inputs, formats, options, progress, &|| false)
    }

    /// [`Self::plan_with_progress`] that stops looking up files once `cancelled` returns true:
    /// files not started yet are skipped with [`SkipReason::Cancelled`], the ones being looked
    /// up are finished.
    pub fn plan_cancellable(
        &self,
        inputs: &[PathBuf],
        formats: &Formats,
        options: &RenderOptions,
        progress: &(dyn Fn(PlanProgress<'_>) + Sync),
        cancelled: &(dyn Fn() -> bool + Sync),
    ) -> Vec<PlanItem> {
        let files = self.collect_for(inputs, formats.photo.is_some());
        // Drives are checked again for every plan (a NAS may be back, a disk fuller).
        self.drive_state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clear();
        progress(PlanProgress::Files(&files));
        let music = if cancelled() {
            PlanTags::default()
        } else {
            self.read_music_tags(&files)
        };
        let music = PlanTags {
            photos: self.group_photos(&files, formats, cancelled),
            ..music
        };
        // In parallel: lookups and ffprobe on a network share take most of the time.
        let mut items = parallel_map_with(
            &files,
            |f| {
                if cancelled() {
                    PlanItem {
                        source: f.clone(),
                        outcome: PlanOutcome::Skip(SkipReason::Cancelled),
                        warnings: Vec::new(),
                        extra: false,
                        category: None,
                        matched: None,
                        released: None,
                        origin: None,
                        tags: None,
                    }
                } else {
                    self.plan_file(f, formats, options, &music)
                }
            },
            |index, item| progress(PlanProgress::Item(index, item)),
        );
        if formats.photo.is_some() {
            self.arrange_photos(&mut items);
        }
        mark_duplicates(&mut items);
        items
    }

    /// Reads the tags of all audio files once, and finds albums whose disc numbers are missing.
    fn read_music_tags(&self, files: &[PathBuf]) -> PlanTags {
        let mut music = PlanTags::default();
        let Some(reader) = &self.tag_reader else {
            return music;
        };
        let audio: Vec<PathBuf> = files
            .iter()
            .filter(|f| media_kind(f) == Some(MediaKind::Audio))
            .cloned()
            .collect();
        let read = parallel_map(&audio, |f| reader.read_tags(f).map_err(|e| e.to_string()));
        let mut numbers: HashMap<(String, String), Vec<u32>> = HashMap::new();
        for (file, tags) in audio.iter().zip(read) {
            if let Ok(Some(track)) = &tags {
                if let (None, Some(number), Some(key)) = (track.disc, track.track, album_key(track))
                {
                    numbers.entry(key).or_default().push(number);
                }
            }
            music.tags.insert(file.clone(), tags);
        }
        for (album, mut list) in numbers {
            let count = list.len();
            list.sort_unstable();
            list.dedup();
            if list.len() < count {
                music.discless.insert(album);
            }
        }
        music
    }

    fn plan_file(
        &self,
        path: &Path,
        formats: &Formats,
        options: &RenderOptions,
        music: &PlanTags,
    ) -> PlanItem {
        let mut warnings = Vec::new();
        let mut matched = None;
        let (naming, named) =
            self.name_media(path, (formats, options, music), &mut warnings, &mut matched);
        // Photos are checked together with their companions (see `arrange_photos`).
        let outcome = if formats.photo.is_some() {
            named.clone()
        } else {
            self.check_existing(path, named.clone(), true)
        };
        // Not recognized: the naming is only a guess for editing it.
        let known = naming.as_ref().filter(|_| !is_unrecognized(&named));
        PlanItem {
            source: path.to_path_buf(),
            warnings,
            extra: false,
            category: known.map(Naming::category),
            matched,
            released: known.and_then(Naming::released),
            origin: Some(Arc::new(Origin {
                naming,
                named,
                checked: outcome.clone(),
            })),
            tags: None,
            outcome,
        }
    }

    /// The plan with the changes of the user (source → edit). `original` is the plan as it was
    /// made; nothing is looked up again. Subtitles follow their video, and the companions of a
    /// photo follow the photo.
    pub fn edit_plan(
        &self,
        original: &[PlanItem],
        edits: &BTreeMap<PathBuf, Edit>,
    ) -> Vec<PlanItem> {
        let edits: BTreeMap<&PathBuf, &Edit> =
            edits.iter().filter(|(_, e)| !e.is_empty()).collect();
        let is_photo = |o: &Arc<Origin>| {
            let category = o.naming.as_ref().map(Naming::category);
            category == Some(Category::Photo)
        };
        let photos = original
            .iter()
            .any(|i| i.origin.as_ref().is_some_and(is_photo));
        let media: Vec<&PlanItem> = original.iter().filter(|i| !i.extra).collect();
        let mut items = parallel_map(&media, |item| {
            let mut item = (*item).clone();
            let Some(origin) = item.origin.clone() else {
                return item;
            };
            let Some(edit) = self.edit_for(&item.source, &edits, photos) else {
                item.outcome = origin.checked.clone();
                return item;
            };
            let naming = match origin.naming.as_ref().map(|n| n.edited(&edit.bindings)) {
                Some(Ok(naming)) => Some(naming),
                Some(Err(e)) => {
                    item.warnings.push(format!("change ignored: {e}"));
                    origin.naming.clone()
                }
                None => None,
            };
            let named = name_file(&item.source, naming.as_ref(), &edit);
            item.outcome = if named == origin.named {
                origin.checked.clone()
            } else if photos {
                named
            } else {
                self.check_existing(&item.source, named, true)
            };
            if let Some(naming) = naming {
                item.category = Some(naming.category());
                item.released = naming.released();
                item.tags = naming.tag_edit(&edit.bindings).filter(|_| edit.tags);
                item.origin = Some(Arc::new(Origin {
                    naming: Some(naming),
                    ..(*origin).clone()
                }));
            }
            let in_archive = crate::archive::archive_of(&item.source).is_some();
            if item.tags.is_some()
                && item.outcome == PlanOutcome::Skip(SkipReason::AlreadyNamed)
                && !in_archive
            {
                // The name is right already, but the tags change.
                item.outcome = PlanOutcome::Rename {
                    target: item.source.clone(),
                    failures: Vec::new(),
                    replaces: None,
                };
            }
            item
        });
        if photos {
            self.arrange_photos(&mut items);
        }
        mark_duplicates(&mut items);
        let others = original.iter().filter(|i| i.extra);
        let others = self.place_extras(others.map(|i| i.source.clone()).collect(), &items);
        items.extend(others.into_iter().map(|mut item| {
            if let Some(edit) = edits.get(&item.source) {
                let mut edit = (*edit).clone();
                // Next to the media files, unless another folder is wanted.
                if let (None, Some(target)) = (&edit.folder, item.outcome.target()) {
                    edit.folder = target.parent().map(|p| p.to_string_lossy().into_owned());
                }
                let named = name_file(&item.source, None, &edit);
                item.outcome = self.check_existing(&item.source, named, false);
            }
            item
        }));
        mark_duplicates(&mut items);
        items
    }

    /// The changes for a file: its own, and those of the file it follows.
    fn edit_for(
        &self,
        path: &Path,
        edits: &BTreeMap<&PathBuf, &Edit>,
        photos: bool,
    ) -> Option<Edit> {
        let own = edits.get(&path.to_path_buf()).copied();
        if edits.is_empty() {
            return None;
        }
        if photos {
            let stem = photo_stem(path);
            let leader = edits.iter().find(|(other, _)| {
                other.as_path() != path
                    && other.parent() == path.parent()
                    && photo_stem(other) == stem
            });
            if let Some((_, edit)) = leader {
                return Some(edit.for_follower(edit.name.clone(), own));
            }
        } else if media_kind(path) == Some(MediaKind::Subtitle) {
            let video = companion_video(self.fs.as_ref(), path);
            if let Some((video, edit)) = video.and_then(|v| edits.get_key_value(&v)) {
                // `Movie.de.srt` next to `Movie.mkv` keeps `.de`.
                let stem = |p: &Path| {
                    p.file_stem()
                        .unwrap_or_default()
                        .to_string_lossy()
                        .into_owned()
                };
                let own_stem = stem(path);
                let suffix = own_stem.get(stem(video).len()..).unwrap_or_default();
                let ext = extension(video)
                    .map(|e| format!(".{e}"))
                    .unwrap_or_default();
                let name = edit.name.as_ref();
                let name = name.map(|n| format!("{}{suffix}", clean_name(n, &ext)));
                return Some(edit.for_follower(name, own));
            }
        }
        own.cloned()
    }

    /// Applies the conflict handling when the target already exists. Other files (`media` false)
    /// are only replaced with [`Conflict::Replace`].
    fn check_existing(&self, source: &Path, outcome: PlanOutcome, media: bool) -> PlanOutcome {
        let PlanOutcome::Rename {
            target, failures, ..
        } = outcome
        else {
            return outcome;
        };
        let same_file =
            target.to_string_lossy().to_lowercase() == source.to_string_lossy().to_lowercase();
        if same_file || !self.fs.exists(&target) {
            return PlanOutcome::Rename {
                target,
                failures,
                replaces: None,
            };
        }
        let replaces = match (self.conflict, media) {
            (Conflict::Replace, _) => "replaces the existing file".to_string(),
            (Conflict::Better, true) => {
                let new = self.quality(source);
                let existing = self.quality(&target);
                if new <= existing {
                    return PlanOutcome::Skip(SkipReason::ExistingIsBetter {
                        target,
                        existing: existing.to_string(),
                        new: new.to_string(),
                    });
                }
                format!("replaces the existing file: {existing} → {new}")
            }
            _ => return PlanOutcome::Skip(SkipReason::TargetExists(target)),
        };
        PlanOutcome::Rename {
            target,
            failures,
            replaces: Some(replaces),
        }
    }

    fn quality(&self, path: &Path) -> Quality {
        let info = self.inspector.as_ref().and_then(|i| i.inspect(path).ok());
        let size = self.fs.stat(path).map_or(0, |s| s.size);
        Quality::of(info.as_ref(), size)
    }

    /// Files in the input folders that are no media files (cover.jpg, .nfo, .cue …),
    /// without system files like `Thumbs.db`.
    pub fn collect_extras(&self, inputs: &[PathBuf]) -> Vec<PathBuf> {
        let mut files = BTreeSet::new();
        for input in inputs.iter().filter(|i| self.fs.is_dir(i)) {
            files.extend(self.fs.list_files(input, true).unwrap_or_default());
        }
        files
            .into_iter()
            .filter(|f| media_kind(f).is_none() && !is_system_file(f))
            .collect()
    }

    /// Other files keep their name and go to the folder most media files of their folder go to.
    /// They are planned separately, so a front end can show them and let the user opt in.
    pub fn plan_extras(&self, inputs: &[PathBuf], media: &[PlanItem]) -> Vec<PlanItem> {
        let planned: HashSet<&PathBuf> = media.iter().map(|i| &i.source).collect();
        let mut files = self.collect_extras(inputs);
        files.retain(|f| !planned.contains(f));
        self.place_extras(files, media)
    }

    fn place_extras(&self, files: Vec<PathBuf>, media: &[PlanItem]) -> Vec<PlanItem> {
        // Source folder → target folder → number of media files going there.
        let mut votes: HashMap<PathBuf, HashMap<PathBuf, usize>> = HashMap::new();
        let mut taken = BTreeSet::new();
        for item in media {
            // A media file kept out because its target exists still says where its folder goes.
            let target = match &item.outcome {
                PlanOutcome::Rename { target, .. } => Some(target),
                PlanOutcome::Skip(
                    SkipReason::TargetExists(target) | SkipReason::ExistingIsBetter { target, .. },
                ) => Some(target),
                PlanOutcome::Skip(_) => None,
            };
            if let (Some(dir), Some(target)) = (item.source.parent(), target) {
                taken.insert(target.clone());
                if let Some(target_dir) = target.parent() {
                    *votes
                        .entry(dir.to_path_buf())
                        .or_default()
                        .entry(target_dir.to_path_buf())
                        .or_default() += 1;
                }
            }
        }
        let destination = |dir: &Path| {
            votes.get(dir).and_then(|targets| {
                targets
                    .iter()
                    .max_by(|a, b| a.1.cmp(b.1).then_with(|| b.0.cmp(a.0)))
                    .map(|(target, _)| target.clone())
            })
        };
        files
            .into_iter()
            .map(|source| {
                let outcome = match (source.parent().and_then(destination), source.file_name()) {
                    (Some(dir), Some(name)) => {
                        let target = dir.join(name);
                        if target == source {
                            PlanOutcome::Skip(SkipReason::AlreadyNamed)
                        } else if !taken.insert(target.clone()) {
                            PlanOutcome::Skip(SkipReason::DuplicateTarget(target))
                        } else {
                            let planned = PlanOutcome::Rename {
                                target,
                                failures: vec![],
                                replaces: None,
                            };
                            self.check_existing(&source, planned, false)
                        }
                    }
                    _ => PlanOutcome::Skip(SkipReason::NoMediaInFolder),
                };
                PlanItem {
                    source,
                    outcome,
                    warnings: vec![],
                    extra: true,
                    category: None,
                    matched: None,
                    released: None,
                    origin: None,
                    tags: None,
                }
            })
            .collect()
    }

    /// What the name of a media file is made from, and the name.
    fn name_media(
        &self,
        path: &Path,
        (formats, options, music): (&Formats, &RenderOptions, &PlanTags),
        warnings: &mut Vec<String>,
        matched: &mut Option<Match>,
    ) -> (Option<Naming>, PlanOutcome) {
        let name = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        let release = self.parser.parse(&name);
        let kind = media_kind(path);
        let found = if formats.photo.is_some() {
            self.identify_photo(path, &name, formats, music, warnings)
        } else if kind == Some(MediaKind::Audio) {
            self.identify_track(path, formats, music, warnings)
        } else {
            self.identify(&release, formats)
        };
        let (identified, format) = match found {
            Ok(found) => found,
            Err(reason) => {
                if reason == SkipReason::NoMatch {
                    // Nothing found: keep the search, so the user can pick a match.
                    *matched = Some(Match {
                        category: if release.is_episode() {
                            Category::Series
                        } else {
                            Category::Movie
                        },
                        title: String::new(),
                        year: None,
                        id: None,
                        query: release.title.trim().to_string(),
                        query_year: release.year,
                        episode: None,
                    });
                }
                let named = PlanOutcome::Skip(reason);
                let guess = is_unrecognized(&named)
                    .then(|| guess(path, &release, formats))
                    .flatten()
                    .map(|(identified, format)| {
                        let drive = self.drives.first().cloned();
                        self.naming(
                            path,
                            &release,
                            (identified, format, options),
                            drive,
                            &mut vec![],
                        )
                    });
                return (guess, named);
            }
        };
        let drive = if format.binding_names().contains("drive") {
            if self.drives.is_empty() {
                return (None, PlanOutcome::Skip(SkipReason::NoDrive));
            }
            let size = self.fs.stat(path).map(|s| s.size).unwrap_or(0);
            match self.pick_drive(size) {
                Ok((drive, note)) => {
                    warnings.extend(note);
                    Some(drive)
                }
                Err(reason) => return (None, PlanOutcome::Skip(reason)),
            }
        } else {
            None
        };
        let found = |category, title: &str, year, id| Match {
            category,
            title: title.to_string(),
            year,
            id,
            query: release.title.trim().to_string(),
            query_year: release.year,
            episode: None,
        };
        *matched = match &identified {
            Identified::Episode(e) => Some(found(
                Category::Series,
                &e.series.name,
                e.series.year,
                e.series.ids.tmdb,
            )),
            Identified::Movie(m) => Some(found(Category::Movie, &m.name, m.year, m.ids.tmdb)),
            Identified::Track(_) | Identified::Photo(_) => None,
        };
        if let (Some(m), Identified::Episode(e)) = (matched.as_mut(), &identified) {
            m.episode = e.season.zip(e.episode);
        }
        let naming = self.naming(
            path,
            &release,
            (identified, format, options),
            drive,
            warnings,
        );
        let named = name_file(path, Some(&naming), &Edit::default());
        (Some(naming), named)
    }

    /// Adds what is known about the file itself.
    fn naming(
        &self,
        path: &Path,
        release: &ReleaseInfo,
        (identified, format, options): (Identified, &Format, &RenderOptions),
        drive: Option<String>,
        warnings: &mut Vec<String>,
    ) -> Naming {
        let subtitle = media_kind(path) == Some(MediaKind::Subtitle);
        let media_path = if subtitle {
            companion_video(self.fs.as_ref(), path)
        } else {
            Some(path.to_path_buf())
        };
        let photo = matches!(identified, Identified::Photo(_));
        let media = match (&self.inspector, media_path) {
            // ffprobe is slow to start; only when the format uses media info.
            (Some(inspector), Some(media_path))
                if !photo && crate::bindings::uses_media(format) =>
            {
                match inspector.inspect(&media_path) {
                    Ok(m) => Some(m),
                    Err(e) => {
                        warnings.push(format!("media info unavailable: {e}"));
                        None
                    }
                }
            }
            _ => None,
        };
        Naming {
            identified,
            media,
            file: FileContext {
                part_index: release.part,
                subtitle_language: if subtitle {
                    subtitle_language(path)
                } else {
                    None
                },
                original_name: path.file_stem().map(|s| s.to_string_lossy().into_owned()),
                extension: Some(extension(path).unwrap_or_default()),
                drive,
            },
            format: format.clone(),
            options: *options,
            language: self.photo_language.clone(),
            overrides: BTreeMap::new(),
        }
    }

    /// A photo or video by when it was taken: EXIF, else a date in the name, else the file's
    /// modification time.
    fn identify_photo<'f>(
        &self,
        path: &Path,
        name: &str,
        formats: &'f Formats,
        music: &PlanTags,
        warnings: &mut Vec<String>,
    ) -> Result<(Identified, &'f Format), SkipReason> {
        let format = formats
            .photo
            .as_ref()
            .ok_or(SkipReason::OtherKind("photo"))?;
        let video = match photo_file(path) {
            Some(PhotoFile::Image) => false,
            Some(PhotoFile::Video) => true,
            Some(PhotoFile::Sidecar) => return Err(SkipReason::Sidecar),
            None => return Err(SkipReason::OtherKind("no photo")),
        };
        let (photo, notes) = music
            .photos
            .get(path)
            .cloned()
            .unwrap_or_else(|| self.read_photo(path, name, video));
        warnings.extend(notes);
        Ok((Identified::Photo(photo), format))
    }

    /// A photo with its date: from its metadata, else its name, else the UTC time of a video,
    /// else the modification time.
    fn read_photo(&self, path: &Path, name: &str, video: bool) -> (Photo, Vec<String>) {
        let mut warnings = Vec::new();
        let reader = self.photo_reader.as_ref();
        let mut photo = match reader.map(|r| r.read_photo(path)) {
            Some(Ok(photo)) => photo,
            Some(Err(e)) => {
                warnings.push(format!("cannot read the metadata: {e}"));
                Photo::default()
            }
            None => Photo::default(),
        };
        photo.video = video;
        if photo.taken.is_some() {
            photo.taken_from = DateSource::Exif;
        } else if let Some(taken) = Taken::from_file_name(name) {
            photo.taken = Some(taken);
            photo.taken_from = DateSource::FileName;
        } else if let Some(taken) = reader.filter(|_| video).and_then(|r| r.recorded(path)) {
            photo.taken = Some(taken);
            photo.taken_from = DateSource::Exif;
        } else if let Some(taken) = reader.and_then(|r| r.modified(path)) {
            photo.taken = Some(taken);
            photo.taken_from = DateSource::Modified;
            warnings
                .push("no date in the file or its name: the time it was changed is used".into());
        }
        (photo, warnings)
    }

    /// Reads all photos first and finds events and bursts, when the format uses them.
    fn group_photos(
        &self,
        files: &[PathBuf],
        formats: &Formats,
        cancelled: &(dyn Fn() -> bool + Sync),
    ) -> HashMap<PathBuf, (Photo, Vec<String>)> {
        const GROUPS: [&str; 5] = ["event", "eventEnd", "eventTime", "burst", "burstIndex"];
        let grouped = formats.photo.as_ref().is_some_and(|f| {
            let names = f.binding_names();
            GROUPS.iter().any(|g| names.contains(*g))
        });
        if !grouped {
            return HashMap::new();
        }
        let files: Vec<(PathBuf, bool)> = files
            .iter()
            .filter_map(|f| match photo_file(f)? {
                PhotoFile::Image => Some((f.clone(), false)),
                PhotoFile::Video => Some((f.clone(), true)),
                PhotoFile::Sidecar => None,
            })
            .collect();
        let mut photos = parallel_map_with(
            &files,
            |(path, video)| {
                if cancelled() {
                    return (Photo::default(), Vec::new());
                }
                let name = path.file_name().unwrap_or_default().to_string_lossy();
                self.read_photo(path, &name, *video)
            },
            |_, _| {},
        );
        // (index, time, time of day known)
        let dated: Vec<(usize, Taken, bool)> = photos
            .iter()
            .enumerate()
            .filter_map(|(i, (p, _))| {
                let t = p.taken?;
                let date_only = p.taken_from == DateSource::FileName
                    && (t.hour, t.minute, t.second) == (0, 0, 0);
                Some((i, t, !date_only))
            })
            .collect();
        let times: Vec<_> = dated.iter().map(|&(_, t, exact)| (t, exact)).collect();
        for (&(i, ..), event) in dated.iter().zip(events(&times, self.event_gap)) {
            photos[i].0.event = Some(event);
        }
        // Per camera and folder; a RAW and its JPEG are one photo.
        type Shots = BTreeMap<String, (Taken, Vec<usize>)>;
        let mut cameras: BTreeMap<(PathBuf, Option<String>), Shots> = BTreeMap::new();
        for &(i, time, exact) in &dated {
            let photo = &photos[i].0;
            if photo.video || !exact || photo.taken_from == DateSource::Modified {
                continue;
            }
            let path = &files[i].0;
            let folder = path.parent().map(Path::to_path_buf).unwrap_or_default();
            cameras
                .entry((folder, photo.camera()))
                .or_default()
                .entry(photo_stem(path))
                .or_insert((time, Vec::new()))
                .1
                .push(i);
        }
        for shots in cameras.into_values() {
            let times: Vec<Taken> = shots.values().map(|s| s.0).collect();
            for ((_, members), burst) in shots.into_values().zip(bursts(&times)) {
                for i in members {
                    photos[i].0.burst = burst;
                }
            }
        }
        files.into_iter().map(|f| f.0).zip(photos).collect()
    }

    /// Photo mode: files of a folder with the same name (`IMG_1.HEIC`, `IMG_1.MOV` of a Live
    /// Photo, `IMG_1.AAE`, `IMG_1.xmp`, a RAW and its JPEG) follow the photo and keep their
    /// extension. Names taken by other photos get a number (`… (2)`); a photo whose target
    /// already exists with the same size is skipped as already sorted.
    fn arrange_photos(&self, items: &mut [PlanItem]) {
        let key = |p: &Path| p.to_string_lossy().to_lowercase();
        let mut groups: BTreeMap<(PathBuf, String), Vec<usize>> = BTreeMap::new();
        for (index, item) in items.iter().enumerate() {
            let folder = item
                .source
                .parent()
                .map(Path::to_path_buf)
                .unwrap_or_default();
            groups
                .entry((folder, photo_stem(&item.source)))
                .or_default()
                .push(index);
        }
        let mut taken: HashSet<String> = HashSet::new();
        for ((_, stem_key), members) in groups {
            let lead_target = |kind: PhotoFile| {
                members.iter().find_map(|&i| {
                    let item = &items[i];
                    if photo_file(&item.source) != Some(kind) {
                        return None;
                    }
                    match &item.outcome {
                        PlanOutcome::Rename { target, .. } => Some((i, target.clone())),
                        PlanOutcome::Skip(SkipReason::AlreadyNamed) => {
                            Some((i, item.source.clone()))
                        }
                        PlanOutcome::Skip(_) => None,
                    }
                })
            };
            let Some((lead, target)) =
                lead_target(PhotoFile::Image).or_else(|| lead_target(PhotoFile::Video))
            else {
                continue;
            };
            let (Some(dir), Some(stem)) = (target.parent(), target.file_stem()) else {
                continue;
            };
            let stem = stem.to_string_lossy().into_owned();
            // What each member keeps of its name: `.mov`, `.jpg.xmp` …
            let suffixes: Vec<(usize, String)> = members
                .iter()
                .map(|&i| {
                    let name = items[i]
                        .source
                        .file_name()
                        .map(|n| n.to_string_lossy().to_lowercase())
                        .unwrap_or_default();
                    let suffix = name
                        .strip_prefix(&stem_key)
                        .filter(|s| s.starts_with('.'))
                        .map(str::to_string)
                        .unwrap_or_else(|| {
                            format!(".{}", extension(&items[i].source).unwrap_or_default())
                        });
                    (i, suffix)
                })
                .collect();
            let mut number = 1;
            let targets = loop {
                let base = if number == 1 {
                    stem.clone()
                } else {
                    format!("{stem} ({number})")
                };
                let targets: Vec<(usize, PathBuf)> = suffixes
                    .iter()
                    .map(|(i, suffix)| (*i, dir.join(format!("{base}{suffix}"))))
                    .collect();
                let exists =
                    |i: usize, t: &PathBuf| key(t) != key(&items[i].source) && self.fs.exists(t);
                // Another photo of this plan has the name (with any extension).
                let stem_key = key(&dir.join(&base));
                let clash = taken.contains(&stem_key) || targets.iter().any(|(i, t)| exists(*i, t));
                if !clash {
                    taken.insert(stem_key);
                    break Some(targets);
                }
                // The same photo was sorted before.
                let lead_to = &targets.iter().find(|(i, _)| *i == lead).expect("lead").1;
                if exists(lead, lead_to) && self.same_size(&items[lead].source, lead_to) {
                    for (i, t) in &targets {
                        items[*i].outcome = PlanOutcome::Skip(SkipReason::TargetExists(t.clone()));
                    }
                    break None;
                }
                number += 1;
                if number > 9999 {
                    break None;
                }
            };
            let Some(targets) = targets else {
                continue;
            };
            let released = items[lead].released.clone();
            for (i, target) in targets {
                let item = &mut items[i];
                let failures = match &item.outcome {
                    PlanOutcome::Rename { failures, .. } if i == lead => failures.clone(),
                    _ => Vec::new(),
                };
                item.outcome = if key(&target) == key(&item.source) {
                    PlanOutcome::Skip(SkipReason::AlreadyNamed)
                } else {
                    PlanOutcome::Rename {
                        target,
                        failures,
                        replaces: None,
                    }
                };
                if i != lead {
                    item.category = Some(Category::Photo);
                    item.released = released.clone();
                    // Its own date (or the lack of one) no longer matters.
                    item.warnings.clear();
                }
            }
        }
    }

    fn same_size(&self, a: &Path, b: &Path) -> bool {
        match (self.fs.stat(a), self.fs.stat(b)) {
            (Ok(a), Ok(b)) => a.size == b.size,
            _ => false,
        }
    }

    /// Episode if the name has episode markers, else movie (when enabled); with the matching format.
    fn identify<'f>(
        &self,
        release: &ReleaseInfo,
        formats: &'f Formats,
    ) -> Result<(Identified, &'f Format), SkipReason> {
        let lookup = |e: crate::ports::PortError| SkipReason::LookupFailed(e.to_string());
        if release.is_episode() {
            let format = formats
                .series
                .as_ref()
                .ok_or(SkipReason::OtherKind("episode"))?;
            let picked = self
                .matches
                .get(&(Category::Series, match_key(&release.title)));
            let episode = match picked {
                Some(&id) => self.resolver.resolve_series(id, release),
                None => self.resolver.resolve(release),
            }
            .map_err(lookup)?
            .ok_or(SkipReason::NoMatch)?;
            return Ok((Identified::Episode(episode), format));
        }
        match (&self.movie_resolver, &formats.movie) {
            (Some(resolver), Some(format)) if release.is_movie() => {
                let picked = self
                    .matches
                    .get(&(Category::Movie, match_key(&release.title)));
                let movie = match picked {
                    Some(&id) => resolver.resolve_movie_id(id, release),
                    None => resolver.resolve_movie(release),
                }
                .map_err(lookup)?
                .ok_or(SkipReason::NoMatch)?;
                Ok((Identified::Movie(movie), format))
            }
            (Some(_), None) if release.is_movie() => Err(SkipReason::OtherKind("movie")),
            _ => Err(SkipReason::NotRecognized),
        }
    }

    /// Audio files are named from their tags.
    fn identify_track<'f>(
        &self,
        path: &Path,
        formats: &'f Formats,
        music: &PlanTags,
        warnings: &mut Vec<String>,
    ) -> Result<(Identified, &'f Format), SkipReason> {
        let format = formats
            .music
            .as_ref()
            .ok_or(SkipReason::OtherKind("music"))?;
        let reader = self
            .tag_reader
            .as_ref()
            .ok_or(SkipReason::OtherKind("music"))?;
        let tags = match music.tags.get(path) {
            Some(tags) => tags.clone(),
            None => reader.read_tags(path).map_err(|e| e.to_string()),
        };
        let mut track = tags
            .map_err(SkipReason::TagsUnreadable)?
            .unwrap_or_default();
        if let (Some(identifier), false) = (&self.audio_identifier, track.is_identified()) {
            match identifier.identify(path) {
                // Whatever the tags have (track number …) stays.
                Ok(Some(found)) => track = fill_track(track, found),
                Ok(None) => {}
                Err(e) => warnings.push(format!("AcoustID lookup failed: {e}")),
            }
        }
        // Several tracks of the album share a number and none has a disc number.
        let discless = track.disc.is_none()
            && album_key(&track).is_some_and(|key| music.discless.contains(&key));
        let incomplete = !track.is_identified()
            || track.album.is_none()
            || track.year.is_none()
            || track.track.is_none()
            || discless;
        if let (Some(resolver), true) = (&self.track_resolver, incomplete) {
            // Without tags, the file name may say who and what it is.
            let query = if track.is_identified() {
                track.clone()
            } else {
                fill_track(track.clone(), track_from_name(path))
            };
            if query.is_identified() {
                match resolver.resolve_track(&query) {
                    // Tags win; the database fills the gaps.
                    Ok(Some(found)) => track = fill_track(track, found),
                    Ok(None) => {}
                    Err(e) => warnings.push(format!("MusicBrainz lookup failed: {e}")),
                }
            }
        }
        if !track.is_identified() {
            return Err(SkipReason::NoTags);
        }
        if discless && track.disc.is_none() {
            warnings.push(
                "several tracks of this album have the same number, but there are no disc \
                 numbers ({medium}) in the tags"
                    .into(),
            );
        }
        Ok((Identified::Track(track), format))
    }

    pub fn execute(&self, plan: &[PlanItem], action: RenameAction) -> Vec<ExecResult> {
        self.execute_with_progress(plan, action, &mut |_, _| {})
    }

    /// Executes the plan item by item and reports each step as `(index in plan, progress)`.
    pub fn execute_with_progress(
        &self,
        plan: &[PlanItem],
        action: RenameAction,
        on_progress: &mut dyn FnMut(usize, ExecProgress<'_>),
    ) -> Vec<ExecResult> {
        plan.iter()
            .enumerate()
            .map(|(index, item)| {
                on_progress(index, ExecProgress::Started);
                let result = self.execute_item(item, action, &mut |done, total| {
                    on_progress(index, ExecProgress::Bytes { done, total })
                });
                on_progress(index, ExecProgress::Finished(&result));
                result
            })
            .collect()
    }

    fn execute_item(
        &self,
        item: &PlanItem,
        action: RenameAction,
        progress: &mut dyn FnMut(u64, u64),
    ) -> ExecResult {
        let source = item.source.clone();
        let target = match &item.outcome {
            PlanOutcome::Skip(reason) => {
                return ExecResult::Skipped {
                    source,
                    reason: reason.to_string(),
                };
            }
            PlanOutcome::Rename {
                target, replaces, ..
            } => (target.clone(), replaces.is_some()),
        };
        let (target, replace) = target;
        if action == RenameAction::Test {
            return ExecResult::Planned { source, target };
        }
        if source == target {
            // Only the tags change (see `edit_plan`).
            return match action {
                RenameAction::Move => ExecResult::Done {
                    source,
                    target,
                    replaced: None,
                },
                _ => ExecResult::Skipped {
                    source,
                    reason: "already named correctly; choose Move to change only its tags".into(),
                },
            };
        }
        let mut replaced = None;
        if self.fs.exists(&target) {
            if !replace {
                return ExecResult::Skipped {
                    source,
                    reason: format!("{} already exists", target.display()),
                };
            }
            match self.set_aside(&target) {
                Ok(aside) => replaced = Some(aside),
                Err(e) => {
                    return ExecResult::Failed {
                        source,
                        target,
                        error: format!("cannot move the existing file away: {e}"),
                    };
                }
            }
        }
        let result = target
            .parent()
            .map_or(Ok(()), |parent| self.fs.create_dir_all(parent))
            .and_then(|()| match action {
                RenameAction::Move => self.fs.move_file_with_progress(&source, &target, progress),
                RenameAction::Copy => self.fs.copy_file_with_progress(&source, &target, progress),
                RenameAction::HardLink => self.fs.hard_link(&source, &target),
                RenameAction::Test => unreachable!("handled above"),
            });
        match result {
            Ok(()) => ExecResult::Done {
                source,
                target,
                replaced,
            },
            Err(e) => {
                // Put the replaced file back.
                if let Some(aside) = &replaced {
                    let _ = self.fs.move_file(aside, &target);
                }
                ExecResult::Failed {
                    source,
                    target,
                    error: e.to_string(),
                }
            }
        }
    }

    /// Moves an existing target into [`REPLACED_DIR`] next to it (same drive, so it is quick);
    /// returns where it went.
    fn set_aside(&self, target: &Path) -> std::io::Result<PathBuf> {
        let dir = target.parent().unwrap_or(Path::new("")).join(REPLACED_DIR);
        self.fs.create_dir_all(&dir)?;
        let name = target.file_name().unwrap_or_default().to_string_lossy();
        let (stem, ext) = match name.rsplit_once('.') {
            Some((stem, ext)) if !stem.is_empty() => (stem.to_string(), format!(".{ext}")),
            _ => (name.to_string(), String::new()),
        };
        let mut aside = dir.join(name.as_ref());
        let mut n = 2;
        while self.fs.exists(&aside) {
            aside = dir.join(format!("{stem} ({n}){ext}"));
            n += 1;
        }
        self.fs.move_file(target, &aside)?;
        Ok(aside)
    }
}

/// The first file wins a target; later files with the same target are skipped.
/// Files the operating system creates by itself; they are never moved.
fn is_system_file(path: &Path) -> bool {
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().to_lowercase())
        .unwrap_or_default();
    name.starts_with('.') || matches!(name.as_str(), "thumbs.db" | "desktop.ini")
}

/// The file could not be recognized; the user may know better.
fn is_unrecognized(outcome: &PlanOutcome) -> bool {
    matches!(
        outcome,
        PlanOutcome::Skip(
            SkipReason::NoMatch
                | SkipReason::NotRecognized
                | SkipReason::NoTags
                | SkipReason::TagsUnreadable(_)
                | SkipReason::LookupFailed(_)
        )
    )
}

/// What the file name alone says, for a file that was not recognized.
fn guess<'f>(
    path: &Path,
    release: &ReleaseInfo,
    formats: &'f Formats,
) -> Option<(Identified, &'f Format)> {
    if media_kind(path) == Some(MediaKind::Audio) {
        let track = Identified::Track(track_from_name(path));
        return Some((track, formats.music.as_ref()?));
    }
    let title = match release.title.trim() {
        "" => path.file_stem()?.to_string_lossy().into_owned(),
        title => title.to_string(),
    };
    // Unknown names are series only when nothing else is sorted.
    if let (true, Some(format)) = (
        release.is_episode() || formats.movie.is_none(),
        &formats.series,
    ) {
        let mut series = SeriesInfo::new(title);
        series.year = release.year;
        let mut episode = Episode::default();
        episode.series = series;
        episode.season = release.season;
        episode.episode = release.episodes.first().copied();
        return Some((Identified::Episode(episode), format));
    }
    let mut movie = Movie::new(title);
    movie.year = release.year;
    Some((Identified::Movie(movie), formats.movie.as_ref()?))
}

fn mark_duplicates(items: &mut [PlanItem]) {
    let mut seen: HashMap<PathBuf, ()> = HashMap::new();
    for item in items.iter_mut() {
        if let PlanOutcome::Rename { target, .. } = &item.outcome {
            if seen.insert(target.clone(), ()).is_some() {
                item.outcome = PlanOutcome::Skip(SkipReason::DuplicateTarget(target.clone()));
            }
        }
    }
}

/// Most threads used for planning (each may run ffprobe or wait for a lookup).
const MAX_WORKERS: usize = 8;

/// `items.iter().map(f)` on several threads; the results keep the order of `items`.
fn parallel_map<T: Sync, R: Send>(items: &[T], f: impl Fn(&T) -> R + Sync) -> Vec<R> {
    parallel_map_with(items, f, |_, _| {})
}

/// [`parallel_map`] that hands every result to `done` (with its index) as soon as it is ready.
fn parallel_map_with<T: Sync, R: Send>(
    items: &[T],
    f: impl Fn(&T) -> R + Sync,
    done: impl Fn(usize, &R) + Sync,
) -> Vec<R> {
    let workers = std::thread::available_parallelism()
        .map_or(4, |n| n.get())
        .clamp(2, MAX_WORKERS)
        .min(items.len());
    if workers <= 1 {
        return items
            .iter()
            .enumerate()
            .map(|(i, item)| {
                let result = f(item);
                done(i, &result);
                result
            })
            .collect();
    }
    let next = std::sync::atomic::AtomicUsize::new(0);
    let results = std::sync::Mutex::new((0..items.len()).map(|_| None).collect::<Vec<_>>());
    std::thread::scope(|scope| {
        for _ in 0..workers {
            scope.spawn(|| {
                loop {
                    let i = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    let Some(item) = items.get(i) else { break };
                    let result = f(item);
                    done(i, &result);
                    results.lock().expect("results lock")[i] = Some(result);
                }
            });
        }
    });
    results
        .into_inner()
        .expect("results lock")
        .into_iter()
        .map(|r| r.expect("every item was mapped"))
        .collect()
}

/// What [`RenameService::plan_with_progress`] reports while it works.
#[derive(Debug)]
pub enum PlanProgress<'a> {
    /// The media files found, in plan order (before anything is looked up).
    Files(&'a [PathBuf]),
    /// The item of the file at this position of the plan is ready.
    Item(usize, &'a PlanItem),
}

/// Tags of the audio files and grouped photos of one plan, read once.
#[derive(Debug, Default)]
struct PlanTags {
    tags: HashMap<PathBuf, Result<Option<Track>, String>>,
    /// Albums (see [`album_key`]) with repeated track numbers and no disc numbers.
    discless: HashSet<(String, String)>,
    /// Photos with their events and bursts and their warnings; empty when the format does not
    /// use them.
    photos: HashMap<PathBuf, (Photo, Vec<String>)>,
}

/// (artist, album), lower case.
fn album_key(track: &Track) -> Option<(String, String)> {
    let album = track.album.as_deref()?.trim();
    if album.is_empty() {
        return None;
    }
    Some((
        track.main_artist()?.trim().to_lowercase(),
        album.to_lowercase(),
    ))
}

/// Every field of `base` that is missing, taken from `other`.
fn fill_track(base: Track, other: Track) -> Track {
    let text = |a: Option<String>, b: Option<String>| a.filter(|s| !s.trim().is_empty()).or(b);
    Track {
        artist: text(base.artist, other.artist),
        album_artist: text(base.album_artist, other.album_artist),
        album: text(base.album, other.album),
        title: text(base.title, other.title),
        track: base.track.or(other.track),
        track_total: base.track_total.or(other.track_total),
        disc: base.disc.or(other.disc),
        disc_total: base.disc_total.or(other.disc_total),
        year: base.year.or(other.year),
        genre: text(base.genre, other.genre),
    }
}

/// Artist and title from a file name like `03 - Queen - Bohemian Rhapsody` (first and last part).
fn track_from_name(path: &Path) -> Track {
    let stem = path
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default();
    let digits = stem.chars().take_while(char::is_ascii_digit).count();
    let rest = if (1..=3).contains(&digits) {
        let after = &stem[digits..];
        if after.starts_with([' ', '.', '-', '_']) {
            after.trim_start_matches([' ', '.', '-', '_'])
        } else {
            stem.as_str()
        }
    } else {
        stem.as_str()
    };
    let parts: Vec<&str> = rest
        .split(" - ")
        .map(str::trim)
        .filter(|p| !p.is_empty())
        .collect();
    match parts.as_slice() {
        [artist, .., title] => Track {
            artist: Some(artist.to_string()),
            title: Some(title.to_string()),
            ..Default::default()
        },
        _ => Track::default(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ports::PortError;
    use crate::resolver::ParsedNameResolver;
    use crate::testing::{
        InMemoryFileSystem, StubInspector, StubParser, StubTagReader, episode_release,
    };
    use mediasort_domain::{
        AudioCodec, AudioStream, Episode, Language, MediaInfo, ReleaseInfo, VideoStream,
    };

    const SLASH: RenderOptions = RenderOptions { separator: '/' };

    fn parser() -> StubParser {
        StubParser::default()
            .with("Dark.S01E01.mkv", episode_release("Dark", 1, 1))
            .with("Dark.S01E01.de.srt", episode_release("Dark", 1, 1))
            .with("Dark.S01E02.mkv", episode_release("Dark", 1, 2))
            .with("dark.s01e02.mp4", episode_release("Dark", 1, 2))
    }

    fn fs(files: &[&str]) -> Arc<InMemoryFileSystem> {
        Arc::new(InMemoryFileSystem::with_files(files))
    }

    fn service(fs: Arc<InMemoryFileSystem>) -> RenameService {
        RenameService::new(fs, Arc::new(parser()), Arc::new(ParsedNameResolver))
    }

    /// Series format only.
    fn format(src: &str) -> Formats {
        Formats::new(Some(Format::parse(src).unwrap()), None)
    }

    fn both(series: &str, movie: &str) -> Formats {
        Formats::new(
            Some(Format::parse(series).unwrap()),
            Some(Format::parse(movie).unwrap()),
        )
    }

    fn movie_release(title: &str, year: i32) -> ReleaseInfo {
        ReleaseInfo {
            title: title.into(),
            year: Some(year),
            ..Default::default()
        }
    }

    fn mixed_service(fs: Arc<InMemoryFileSystem>) -> RenameService {
        let parser = parser()
            .with("Inception.2010.1080p.mkv", movie_release("Inception", 2010))
            .with(
                "Inception.2010.1080p.de.srt",
                movie_release("Inception", 2010),
            );
        RenameService::new(fs, Arc::new(parser), Arc::new(ParsedNameResolver))
            .with_movie_resolver(Arc::new(ParsedNameResolver))
    }

    fn queen() -> Track {
        Track {
            artist: Some("Queen".into()),
            album: Some("A Night at the Opera".into()),
            title: Some("Bohemian Rhapsody".into()),
            track: Some(11),
            year: Some(1975),
            ..Default::default()
        }
    }

    fn music_service(files: &[&str]) -> RenameService {
        let reader = StubTagReader {
            broken: vec![PathBuf::from("/in/broken.mp3")],
            ..Default::default()
        }
        .with("/in/track11.MP3", queen())
        .with(
            "/in/untitled.flac",
            Track {
                artist: Some("Queen".into()),
                ..Default::default()
            },
        );
        service(fs(files)).with_tag_reader(Arc::new(reader))
    }

    /// Source, bindings, file name, folder.
    type Change<'a> = (
        &'a str,
        &'a [(&'a str, &'a str)],
        Option<&'a str>,
        Option<&'a str>,
    );

    fn edits(list: &[Change]) -> BTreeMap<PathBuf, Edit> {
        list.iter()
            .map(|(source, bindings, name, folder)| {
                let pair = |(k, v): &(&str, &str)| (k.to_string(), v.to_string());
                let edit = Edit {
                    bindings: bindings.iter().map(pair).collect(),
                    name: name.map(str::to_string),
                    folder: folder.map(str::to_string),
                    ..Default::default()
                };
                (PathBuf::from(source), edit)
            })
            .collect()
    }

    /// Target with `/`, or why the file is skipped.
    fn result(plan: &[PlanItem], source: &str) -> String {
        let item = plan.iter().find(|i| i.source == Path::new(source));
        match &item.unwrap_or_else(|| panic!("{source}")).outcome {
            PlanOutcome::Rename { target, .. } => target.to_string_lossy().replace('\\', "/"),
            PlanOutcome::Skip(reason) => format!("skip: {reason}").replace('\\', "/"),
        }
    }

    #[test]
    fn music_bindings_can_be_changed_after_planning() {
        let s = music_service(&["/in/track11.MP3", "/in/untitled.flac", "/in/cover.jpg"]);
        let inputs = [PathBuf::from("/in")];
        let mut plan = s.plan(&inputs, &music_format(), &SLASH);
        plan.extend(s.plan_extras(&inputs, &plan));
        assert_eq!(s.edit_plan(&plan, &BTreeMap::new()), plan, "no changes");

        let changed = s.edit_plan(
            &plan,
            &edits(&[(
                "/in/track11.MP3",
                &[("albumArtist", "AC/DC"), ("y", "1976")],
                None,
                None,
            )]),
        );
        let album = "/music/AC-DC/A Night at the Opera (1976)";
        assert_eq!(
            result(&changed, "/in/track11.MP3"),
            format!("{album}/11 - Bohemian Rhapsody.mp3")
        );
        assert_eq!(
            result(&changed, "/in/cover.jpg"),
            format!("{album}/cover.jpg")
        );

        // Without title tag: skipped, until the user fills it in.
        assert_eq!(
            result(&plan, "/in/untitled.flac"),
            "skip: no music tags (artist and title) found"
        );
        assert_eq!(plan[1].category, None);
        let tags: &[(&str, &str)] = &[
            ("albumArtist", "Queen"),
            ("album", "Jazz"),
            ("y", "1978"),
            ("pi", "3"),
            ("t", "Mustapha"),
        ];
        let filled = s.edit_plan(&plan, &edits(&[("/in/untitled.flac", tags, None, None)]));
        assert_eq!(
            result(&filled, "/in/untitled.flac"),
            "/music/Queen/Jazz (1978)/03 - Mustapha.flac"
        );
        let item = filled.iter().find(|i| i.source.ends_with("untitled.flac"));
        assert_eq!(item.unwrap().category, Some(Category::Music));

        let wrong = s.edit_plan(
            &plan,
            &edits(&[("/in/track11.MP3", &[("pi", "x")], None, None)]),
        );
        assert!(
            wrong
                .iter()
                .any(|i| i.warnings.iter().any(|w| w.contains("must be a number")))
        );
    }

    #[test]
    fn changed_values_can_go_into_the_tags_of_music() {
        use crate::ports::TagField;
        let source = "/music/Queen/Hits (1975)/11 - Song.mp3";
        let song = Track {
            album: Some("Hits".into()),
            title: Some("Song".into()),
            ..queen()
        };
        let files = fs(&[source]);
        let s = service(files.clone())
            .with_tag_reader(Arc::new(StubTagReader::default().with(source, song)));
        let plan = s.plan(&[PathBuf::from("/music")], &music_format(), &SLASH);
        assert_eq!(result(&plan, source), "skip: already named correctly");
        let edit = |name: &str, value: &str, tags| {
            let edit = Edit {
                bindings: BTreeMap::from([(name.to_string(), value.to_string())]),
                tags,
                ..Default::default()
            };
            s.edit_plan(&plan, &BTreeMap::from([(PathBuf::from(source), edit)]))
        };
        let artist = edit("albumArtist", "AC/DC", true);
        assert_eq!(
            result(&artist, source),
            "/music/AC-DC/Hits (1975)/11 - Song.mp3"
        );
        let tags = artist[0].tags.as_ref().unwrap();
        assert_eq!(tags.fields, BTreeSet::from([TagField::AlbumArtist]));
        assert_eq!(tags.values.album_artist.as_deref(), Some("AC/DC"));
        let naming = artist[0].origin.as_ref().unwrap().naming.as_ref().unwrap();
        let field = &naming.fields()[0];
        assert_eq!(field.name, "albumArtist");
        assert_eq!(field.value.as_deref(), Some("AC/DC"), "as in the tags");
        assert_eq!(edit("albumArtist", "AC/DC", false)[0].tags, None);

        // The genre is not in the name: only the tags change.
        assert_eq!(
            result(&edit("genre", "Pop", false), source),
            "skip: already named correctly"
        );
        let genre = edit("genre", "Pop", true);
        assert_eq!(result(&genre, source), source);
        let done = s.execute(&genre, RenameAction::Move);
        assert!(matches!(&done[0], ExecResult::Done { source, target, .. } if source == target));
        assert!(files.exists(Path::new(source)));
        let copied = s.execute(&genre, RenameAction::Copy);
        assert!(matches!(&copied[0], ExecResult::Skipped { .. }));
    }

    #[test]
    fn a_file_name_can_be_typed_and_subtitles_follow() {
        let files = fs(&[
            "/in/Dark.S01E01.mkv",
            "/in/Dark.S01E01.de.srt",
            "/in/Dark.S01E02.mkv",
            "/in/x.nfo",
            "/tv/Taken.mkv",
        ]);
        let s = service(files);
        let inputs = [PathBuf::from("/in")];
        let mut plan = s.plan(&inputs, &format("/tv/{n}/{n} {s00e00}{'.'+lang}"), &SLASH);
        plan.extend(s.plan_extras(&inputs, &plan));
        let run = |list: &[Change]| s.edit_plan(&plan, &edits(list));
        let one = "/in/Dark.S01E01.mkv";
        let sub = "/in/Dark.S01E01.de.srt";
        let two = "/in/Dark.S01E02.mkv";
        let named = run(&[(one, &[], Some(" Pilot: a/b?.MKV"), None)]);
        assert_eq!(result(&named, one), "/tv/Dark/Pilot - a-b.mkv");
        assert_eq!(result(&named, sub), "/tv/Dark/Pilot - a-b.de.srt");
        let named = run(&[(one, &[], Some("Pilot"), Some("/x/../Neu"))]);
        assert_eq!(result(&named, one), "/x/Neu/Pilot.mkv");
        assert_eq!(result(&named, sub), "/x/Neu/Pilot.de.srt");
        // Bindings made from the changed ones follow, for the subtitle too.
        let season = run(&[(one, &[("s", "2"), ("n", "1899")], None, None)]);
        assert_eq!(result(&season, one), "/tv/1899/1899 S02E01.mkv");
        assert_eq!(result(&season, sub), "/tv/1899/1899 S02E01.ger.srt");
        // Its own change wins.
        let own = run(&[
            (one, &[("n", "1899")], None, None),
            (sub, &[("lang", "en")], None, None),
        ]);
        assert_eq!(result(&own, sub), "/tv/1899/1899 S01E01.eng.srt");
        // The other rules still hold.
        let same = run(&[(two, &[("e", "1")], None, None)]);
        assert_eq!(
            result(&same, two),
            "skip: another file is renamed to /tv/Dark/Dark S01E01.mkv"
        );
        let exists = run(&[(one, &[], Some("Taken"), Some("/tv"))]);
        assert_eq!(result(&exists, one), "skip: /tv/Taken.mkv already exists");
        let other = run(&[("/in/x.nfo", &[], Some("info"), None)]);
        assert_eq!(result(&other, "/in/x.nfo"), "/tv/Dark/info.nfo");
    }

    #[test]
    fn photos_keep_their_companions_when_the_name_is_changed() {
        let photo = Photo {
            taken: Taken::new(2024, 5, 17, 14, 3, 22),
            ..Default::default()
        };
        let exif = HashMap::from([(PathBuf::from("/in/a.jpg"), photo)]);
        let s = service(fs(&["/in/a.jpg", "/in/a.mov", "/in/a.xmp"]))
            .with_photo_reader(Arc::new(StubPhotos(exif)), "de");
        let formats = Formats::photos(Format::parse("/out/{y}/{date} {time}").unwrap());
        let plan = s.plan(&[PathBuf::from("/in")], &formats, &SLASH);
        for edited in ["/in/a.jpg", "/in/a.mov"] {
            let named = s.edit_plan(&plan, &edits(&[(edited, &[], Some("Oma"), None)]));
            for ext in ["jpg", "mov", "xmp"] {
                let source = format!("/in/a.{ext}");
                assert_eq!(result(&named, &source), format!("/out/2024/Oma.{ext}"));
            }
        }
        let dated = s.edit_plan(
            &plan,
            &edits(&[("/in/a.jpg", &[("date", "2023-01-02")], None, None)]),
        );
        assert_eq!(
            result(&dated, "/in/a.xmp"),
            "/out/2023/2023-01-02 14-03-22.xmp"
        );
        assert_eq!(dated[0].released.as_deref(), Some("2023-01-02"));
    }

    #[test]
    fn a_new_name_in_an_already_sorted_folder_stays_there() {
        let s = service(fs(&["/tv/Dark/Dark.S01E01.mkv"]));
        let format = format("{n}/{fn}");
        let plan = s.plan(&[PathBuf::from("/tv")], &format, &SLASH);
        let source = "/tv/Dark/Dark.S01E01.mkv";
        assert_eq!(result(&plan, source), "skip: already named correctly");
        let named = s.edit_plan(&plan, &edits(&[(source, &[], Some("Pilot"), None)]));
        assert_eq!(result(&named, source), "/tv/Dark/Pilot.mkv");
    }

    /// Knows one song; records what it was asked.
    #[derive(Default)]
    struct OneSong {
        asked: std::sync::Mutex<Vec<String>>,
        broken: bool,
    }

    impl TrackResolver for OneSong {
        fn resolve_track(&self, track: &Track) -> Result<Option<Track>, PortError> {
            let artist = track.artist.clone().unwrap_or_default();
            let title = track.title.clone().unwrap_or_default();
            self.asked.lock().unwrap().push(format!("{artist}|{title}"));
            if self.broken {
                return Err(PortError("timeout".into()));
            }
            Ok((artist == "Queen" && title.eq_ignore_ascii_case("bohemian rhapsody")).then(queen))
        }
    }

    #[test]
    fn incomplete_or_missing_tags_are_completed_online() {
        let files = [
            "/in/no album.flac",
            "/in/track11.MP3",
            "/in/03 - Queen - BOHEMIAN RHAPSODY.ogg",
            "/in/Nobody - Nothing.mp3",
            "/in/untagged.mp3",
        ];
        let reader = StubTagReader::default()
            .with(
                "/in/no album.flac",
                Track {
                    artist: Some("Queen".into()),
                    title: Some("Bohemian Rhapsody".into()),
                    genre: Some("Rock".into()),
                    ..Default::default()
                },
            )
            .with("/in/track11.MP3", queen());
        let songs = Arc::new(OneSong::default());
        let s = service(fs(&files))
            .with_tag_reader(Arc::new(reader))
            .with_track_resolver(songs.clone());
        let plan = s.plan(&[PathBuf::from("/in")], &music_format(), &SLASH);
        let outcome = |name: &str| {
            plan.iter()
                .find(|i| i.source.ends_with(name))
                .unwrap()
                .outcome
                .clone()
        };
        let renamed = |target: &str| PlanOutcome::Rename {
            target: PathBuf::from(target),
            failures: vec![],
            replaces: None,
        };
        assert_eq!(
            outcome("no album.flac"),
            renamed("/music/Queen/A Night at the Opera (1975)/11 - Bohemian Rhapsody.flac")
        );
        assert_eq!(
            outcome("03 - Queen - BOHEMIAN RHAPSODY.ogg"),
            renamed("/music/Queen/A Night at the Opera (1975)/11 - Bohemian Rhapsody.ogg"),
            "no tags: name from the file name, spelling from the database"
        );
        assert_eq!(
            outcome("Nobody - Nothing.mp3"),
            PlanOutcome::Skip(SkipReason::NoTags)
        );
        assert_eq!(
            outcome("untagged.mp3"),
            PlanOutcome::Skip(SkipReason::NoTags)
        );
        let mut asked = songs.asked.lock().unwrap().clone();
        asked.sort();
        assert_eq!(
            asked,
            vec![
                "Nobody|Nothing",
                "Queen|BOHEMIAN RHAPSODY",
                "Queen|Bohemian Rhapsody"
            ],
            "complete tags and names without artist are not looked up"
        );
    }

    /// Knows which disc each track of "Meteora 20" is on.
    #[derive(Default)]
    struct Discs {
        asked: std::sync::Mutex<Vec<String>>,
    }

    impl TrackResolver for Discs {
        fn resolve_track(&self, track: &Track) -> Result<Option<Track>, PortError> {
            let title = track.title.clone().unwrap_or_default();
            self.asked.lock().unwrap().push(title.clone());
            Ok(Some(Track {
                disc: Some(if title.contains("Demo") { 2 } else { 1 }),
                disc_total: Some(2),
                ..Default::default()
            }))
        }
    }

    #[test]
    fn repeated_track_numbers_without_discs_ask_for_the_disc() {
        let song = |album: &str, n, title: &str| Track {
            artist: Some("Linkin Park".into()),
            album: Some(album.into()),
            title: Some(title.into()),
            track: Some(n),
            year: Some(2023),
            ..Default::default()
        };
        let files = ["/in/a.flac", "/in/b.flac", "/in/c.flac", "/in/d.flac"];
        let reader = || {
            StubTagReader::default()
                .with("/in/a.flac", song("Meteora 20", 1, "Foreword"))
                .with("/in/b.flac", song("Meteora 20", 1, "Lost (Demo)"))
                .with("/in/c.flac", song("METEORA 20", 2, "Don't Stay"))
                .with("/in/d.flac", song("Hybrid Theory", 1, "Papercut"))
        };
        let format = format("/tv/{n}").with_music(Some(
            Format::parse("/m/{album}{mediumCount > 1 ? '/CD' + medium : ''}/{pi.pad(2)} - {t}")
                .unwrap(),
        ));
        let discs = Arc::new(Discs::default());
        let s = service(fs(&files))
            .with_tag_reader(Arc::new(reader()))
            .with_track_resolver(discs.clone());
        let plan = s.plan(&[PathBuf::from("/in")], &format, &SLASH);
        let target = |i: usize| match &plan[i].outcome {
            PlanOutcome::Rename { target, .. } => target.display().to_string(),
            other => panic!("{other:?}"),
        };
        assert_eq!(target(0), "/m/Meteora 20/CD1/01 - Foreword.flac");
        assert_eq!(target(1), "/m/Meteora 20/CD2/01 - Lost (Demo).flac");
        assert_eq!(target(2), "/m/METEORA 20/CD1/02 - Don't Stay.flac");
        assert_eq!(target(3), "/m/Hybrid Theory/01 - Papercut.flac");
        let mut asked = discs.asked.lock().unwrap().clone();
        asked.sort();
        assert_eq!(
            asked,
            vec!["Don't Stay", "Foreword", "Lost (Demo)"],
            "complete albums are not looked up"
        );

        // Without MusicBrainz: a warning, and the duplicate names are caught as before.
        let offline = service(fs(&files)).with_tag_reader(Arc::new(reader()));
        let plan = offline.plan(&[PathBuf::from("/in")], &format, &SLASH);
        assert!(
            plan[0]
                .warnings
                .iter()
                .any(|w| w.contains("no disc numbers")),
            "{plan:?}"
        );
        assert!(plan[3].warnings.is_empty());
    }

    #[test]
    fn parallel_map_keeps_the_order_and_uses_several_threads() {
        let items: Vec<u64> = (0..200).collect();
        let threads = std::sync::Mutex::new(std::collections::HashSet::new());
        let out = parallel_map(&items, |n| {
            threads.lock().unwrap().insert(std::thread::current().id());
            std::thread::sleep(std::time::Duration::from_millis(1));
            n * 2
        });
        assert_eq!(out, items.iter().map(|n| n * 2).collect::<Vec<_>>());
        assert!(threads.lock().unwrap().len() > 1);
        assert_eq!(parallel_map(&[] as &[u8], |_| 0), Vec::<i32>::new());
    }

    #[test]
    fn the_plan_reports_each_item_when_it_is_ready() {
        let files = [
            "/in/Dark.S01E01.mkv",
            "/in/Dark.S01E02.mkv",
            "/in/Dark.S01E03.mkv",
        ];
        let s = service(fs(&files));
        let seen = std::sync::Mutex::new(Vec::new());
        let plan = s.plan_with_progress(
            &[PathBuf::from("/in")],
            &format("/tv/{n} {s00e00}"),
            &SLASH,
            &|p| {
                let entry = match p {
                    PlanProgress::Files(files) => format!("files {}", files.len()),
                    PlanProgress::Item(i, item) => format!("{i} {}", item.source.display()),
                };
                seen.lock().unwrap().push(entry);
            },
        );
        let mut seen = seen.into_inner().unwrap();
        assert_eq!(seen.remove(0), "files 3", "the count comes first");
        seen.sort();
        let expected: Vec<String> = plan
            .iter()
            .enumerate()
            .map(|(i, item)| format!("{i} {}", item.source.display()))
            .collect();
        assert_eq!(seen, expected);
    }

    #[test]
    fn the_drive_binding_comes_from_the_chosen_drive() {
        let input = [PathBuf::from("/in")];
        let format = format("{drive}/Serien/{n} {s00e00}");
        let without = service(fs(&["/in/Dark.S01E01.mkv"])).plan(&input, &format, &SLASH);
        assert_eq!(without[0].outcome, PlanOutcome::Skip(SkipReason::NoDrive));
        let reachable = fs(&["/in/Dark.S01E01.mkv"]);
        reachable.set_free("//NAS/Movies", u64::MAX);
        let with = service(reachable)
            .with_drive(Some("//NAS/Movies".into()))
            .plan(&input, &format, &SLASH);
        assert!(
            matches!(&with[0].outcome, PlanOutcome::Rename { target, .. }
                if target == Path::new("//NAS/Movies/Serien/Dark S01E01.mkv")),
            "{:?}",
            with[0].outcome
        );
        let empty = service(fs(&["/in/Dark.S01E01.mkv"])).with_drive(Some(" ".into()));
        assert_eq!(
            empty.plan(&input, &format, &SLASH)[0].outcome,
            PlanOutcome::Skip(SkipReason::NoDrive)
        );
    }

    /// EXIF data per file; every file was changed on 2022-02-02 10:00.
    struct StubPhotos(HashMap<PathBuf, Photo>);

    impl PhotoReader for StubPhotos {
        fn read_photo(&self, path: &Path) -> Result<Photo, crate::ports::PortError> {
            Ok(self.0.get(path).cloned().unwrap_or_default())
        }
        fn recorded(&self, path: &Path) -> Option<Taken> {
            path.ends_with("clip.mp4")
                .then(|| Taken::new(2024, 5, 18, 0, 30, 0))?
        }
        fn modified(&self, _: &Path) -> Option<Taken> {
            Taken::new(2022, 2, 2, 10, 0, 0)
        }
    }

    #[test]
    fn photos_are_grouped_into_events_and_bursts() {
        let shot = |name: &str, h, mi, s| {
            let photo = Photo {
                taken: Taken::new(2024, 5, 17, h, mi, s),
                model: Some("X".into()),
                ..Default::default()
            };
            (PathBuf::from("/in").join(name), photo)
        };
        let exif = HashMap::from([
            shot("a.jpg", 21, 0, 0),
            shot("b1.jpg", 22, 0, 5),
            shot("b1.cr2", 22, 0, 5),
            shot("b2.jpg", 22, 0, 5),
            shot("b3.jpg", 22, 0, 6),
            shot("morning.jpg", 9, 0, 0),
        ]);
        let mut names: Vec<String> = exif.keys().map(|p| p.display().to_string()).collect();
        names.push("/in/clip.mp4".into());
        let names: Vec<&str> = names.iter().map(String::as_str).collect();
        let s = service(fs(&names))
            .with_photo_reader(Arc::new(StubPhotos(exif)), "de")
            .with_event_gap(4);
        let format = r#"/out/{event} {eventTime}/{"Burst "+burst+"/"}{time}{" #"+burstIndex}"#;
        let formats = Formats::photos(Format::parse(format).unwrap());
        let plan = s.plan(&[PathBuf::from("/in")], &formats, &SLASH);
        let target = |name: &str| {
            let item = plan.iter().find(|i| i.source.ends_with(name)).unwrap();
            assert!(item.warnings.is_empty(), "{:?}", item.warnings);
            match &item.outcome {
                PlanOutcome::Rename { target, .. } => target.to_string_lossy().replace('\\', "/"),
                other => panic!("{other:?}"),
            }
        };
        let party = "/out/2024-05-17 21-00-00";
        assert_eq!(
            target("morning.jpg"),
            "/out/2024-05-17 09-00-00/09-00-00.jpg"
        );
        assert_eq!(target("a.jpg"), format!("{party}/21-00-00.jpg"));
        assert_eq!(
            target("clip.mp4"),
            format!("{party}/00-30-00.mp4"),
            "past midnight, by the video's own date"
        );
        let burst = format!("{party}/Burst 22-00-05");
        assert_eq!(target("b1.jpg"), format!("{burst}/22-00-05 #1.jpg"));
        assert_eq!(target("b1.cr2"), format!("{burst}/22-00-05 #1.cr2"));
        assert_eq!(target("b2.jpg"), format!("{burst}/22-00-05 #2.jpg"));
        assert_eq!(target("b3.jpg"), format!("{burst}/22-00-06 #3.jpg"));
    }

    #[test]
    fn photos_are_named_by_date_with_their_companions() {
        let files = fs(&[
            "/in/IMG_1.HEIC",
            "/in/IMG_1.MOV",
            "/in/IMG_1.AAE",
            "/in/IMG_2.JPG",
            "/in/IMG-20230101-WA0001.jpg",
            "/in/scan.png",
            "/in/orphan.xmp",
            "/in/notes.txt",
            "/out/2023/2023-01-01 00-00-00.jpg",
        ]);
        files.set_size("/in/IMG-20230101-WA0001.jpg", 700);
        files.set_size("/out/2023/2023-01-01 00-00-00.jpg", 700);
        let taken = Photo {
            taken: Taken::new(2024, 5, 17, 14, 3, 22),
            ..Default::default()
        };
        let exif = HashMap::from([
            (PathBuf::from("/in/IMG_1.HEIC"), taken.clone()),
            (PathBuf::from("/in/IMG_2.JPG"), taken),
        ]);
        let s = service(files).with_photo_reader(Arc::new(StubPhotos(exif)), "de");
        let formats = Formats::photos(Format::parse("/out/{y}/{date} {time}").unwrap());
        let plan = s.plan(&[PathBuf::from("/in")], &formats, &SLASH);
        let outcome = |name: &str| {
            let item = plan
                .iter()
                .find(|i| i.source == Path::new("/in").join(name))
                .unwrap_or_else(|| panic!("{name} not planned"));
            match &item.outcome {
                PlanOutcome::Rename { target, .. } => target.to_string_lossy().replace('\\', "/"),
                PlanOutcome::Skip(reason) => format!("skip: {reason}").replace('\\', "/"),
            }
        };
        assert_eq!(outcome("IMG_1.HEIC"), "/out/2024/2024-05-17 14-03-22.heic");
        assert_eq!(outcome("IMG_1.MOV"), "/out/2024/2024-05-17 14-03-22.mov");
        assert_eq!(outcome("IMG_1.AAE"), "/out/2024/2024-05-17 14-03-22.aae");
        assert_eq!(
            outcome("IMG_2.JPG"),
            "/out/2024/2024-05-17 14-03-22 (2).jpg"
        );
        assert_eq!(
            outcome("IMG-20230101-WA0001.jpg"),
            "skip: /out/2023/2023-01-01 00-00-00.jpg already exists"
        );
        assert_eq!(outcome("scan.png"), "/out/2022/2022-02-02 10-00-00.png");
        assert_eq!(
            outcome("orphan.xmp"),
            "skip: no photo of the same name is renamed"
        );
        assert!(!plan.iter().any(|i| i.source.ends_with("notes.txt")));
        let mov = plan
            .iter()
            .find(|i| i.source.ends_with("IMG_1.MOV"))
            .unwrap();
        assert_eq!(mov.category, Some(Category::Photo));
        assert_eq!(mov.released.as_deref(), Some("2024-05-17"));
        let scan = plan
            .iter()
            .find(|i| i.source.ends_with("scan.png"))
            .unwrap();
        assert_eq!(scan.warnings.len(), 1, "{:?}", scan.warnings);
        // Extras do not take the photos again.
        let extras = s.plan_extras(&[PathBuf::from("/in")], &plan);
        let extra_names: Vec<_> = extras.iter().map(|e| e.source.clone()).collect();
        assert_eq!(extra_names, vec![PathBuf::from("/in/notes.txt")]);
        // Outside photo mode pictures are no media (the video is).
        assert_eq!(
            s.collect(&[PathBuf::from("/in")]),
            vec![PathBuf::from("/in/IMG_1.MOV")]
        );
    }

    #[test]
    fn a_full_or_unreachable_drive_falls_back_to_the_next() {
        let input = [PathBuf::from("/in")];
        let format = format("{drive}/{n} {s00e00}");
        let files = fs(&["/in/Dark.S01E01.mkv", "/in/Dark.S01E02.mkv"]);
        files.set_size("/in/Dark.S01E01.mkv", 4_000);
        files.set_size("/in/Dark.S01E02.mkv", 4_000);
        files.set_free("/nas", 5_500);
        files.set_free("/ext", 100_000);
        let drives = ["/nas".to_string(), "/ext".to_string()];
        let full = service(files).with_drives(Some("/nas".into()), &drives, 1_000);
        let plan = full.plan(&input, &format, &SLASH);
        let targets: Vec<_> = plan
            .iter()
            .map(|i| match &i.outcome {
                PlanOutcome::Rename { target, .. } => target.clone(),
                other => panic!("{other:?}"),
            })
            .collect();
        assert_eq!(
            targets.iter().filter(|t| t.starts_with("/nas")).count(),
            1,
            "one file fits on /nas with 1000 bytes to spare: {targets:?}"
        );
        assert_eq!(targets.iter().filter(|t| t.starts_with("/ext")).count(), 1);
        let moved = plan
            .iter()
            .find(|i| {
                matches!(&i.outcome,
            PlanOutcome::Rename { target, .. } if target.starts_with("/ext"))
            })
            .unwrap();
        assert_eq!(
            moved.warnings,
            vec!["/nas has 0.0 GB free, so /ext is used"]
        );
        assert_eq!(
            full.plan(&input, &format, &SLASH)
                .iter()
                .map(|i| i.warnings.len())
                .sum::<usize>(),
            1,
            "every plan starts with the free space of the drives"
        );

        let offline = fs(&["/in/Dark.S01E01.mkv"]);
        offline.set_free("/ext", 100_000);
        let only_nas = service(offline).with_drives(Some("/nas".into()), &["/nas".into()], 0);
        assert_eq!(
            only_nas.plan(&input, &format, &SLASH)[0].outcome,
            PlanOutcome::Skip(SkipReason::NoDriveAvailable(
                "/nas cannot be reached".into()
            ))
        );
        let fallback = only_nas.with_drives(None, &drives, 0);
        assert!(matches!(&fallback.plan(&input, &format, &SLASH)[0].outcome,
            PlanOutcome::Rename { target, .. } if target.starts_with("/ext")));
    }

    #[test]
    fn a_stopped_plan_skips_the_files_not_looked_up_yet() {
        let s = service(fs(&["/in/Dark.S01E01.mkv", "/in/Dark.S01E02.mkv"]));
        let input = [PathBuf::from("/in")];
        let stopped = s.plan_cancellable(
            &input,
            &format("/tv/{n} {s00e00}"),
            &SLASH,
            &|_| {},
            &|| true,
        );
        assert_eq!(stopped.len(), 2);
        assert!(
            stopped
                .iter()
                .all(|i| i.outcome == PlanOutcome::Skip(SkipReason::Cancelled))
        );
        let running = s.plan_cancellable(
            &input,
            &format("/tv/{n} {s00e00}"),
            &SLASH,
            &|_| {},
            &|| false,
        );
        assert!(
            running
                .iter()
                .all(|i| matches!(i.outcome, PlanOutcome::Rename { .. }))
        );
        assert_eq!(
            SkipReason::Cancelled.to_string(),
            "not looked up: the preview was stopped"
        );
    }

    #[test]
    fn a_failed_music_lookup_keeps_the_tags_and_warns() {
        let reader = StubTagReader::default().with(
            "/in/a.mp3",
            Track {
                artist: Some("Queen".into()),
                title: Some("Bohemian Rhapsody".into()),
                ..Default::default()
            },
        );
        let s = service(fs(&["/in/a.mp3"]))
            .with_tag_reader(Arc::new(reader))
            .with_track_resolver(Arc::new(OneSong {
                broken: true,
                ..Default::default()
            }));
        let plan = s.plan(&[PathBuf::from("/in")], &music_format(), &SLASH);
        assert!(
            matches!(plan[0].outcome, PlanOutcome::Rename { .. }),
            "{plan:?}"
        );
        assert_eq!(plan[0].warnings, vec!["MusicBrainz lookup failed: timeout"]);
    }

    /// Knows the sound of one file.
    struct Ears;

    impl AudioIdentifier for Ears {
        fn identify(&self, path: &Path) -> Result<Option<Track>, PortError> {
            match path.file_name().and_then(|n| n.to_str()) {
                Some("untagged.mp3") => Ok(Some(Track {
                    artist: Some("Queen".into()),
                    title: Some("Bohemian Rhapsody".into()),
                    ..Default::default()
                })),
                Some("broken.mp3") => Err(PortError("invalid API key".into())),
                _ => Ok(None),
            }
        }
    }

    #[test]
    fn files_without_tags_are_recognized_by_their_sound_first() {
        let files = [
            "/in/untagged.mp3",
            "/in/Wrong Artist - Wrong Title.mp3",
            "/in/broken.mp3",
            "/in/tagged.mp3",
        ];
        let reader = StubTagReader::default()
            .with(
                "/in/untagged.mp3",
                Track {
                    track: Some(7),
                    ..Default::default()
                },
            )
            .with(
                "/in/tagged.mp3",
                Track {
                    artist: Some("Queen".into()),
                    title: Some("Bohemian Rhapsody".into()),
                    ..Default::default()
                },
            );
        let songs = Arc::new(OneSong::default());
        let s = service(fs(&files))
            .with_tag_reader(Arc::new(reader))
            .with_audio_identifier(Arc::new(Ears))
            .with_track_resolver(songs.clone());
        let plan = s.plan(&[PathBuf::from("/in")], &music_format(), &SLASH);
        let by_name = |name: &str| {
            plan.iter()
                .find(|i| i.source.ends_with(name))
                .unwrap_or_else(|| panic!("{name} in {plan:?}"))
        };
        // Recognized by sound, completed by MusicBrainz; the track number of the tags stays.
        assert!(
            matches!(&by_name("untagged.mp3").outcome, PlanOutcome::Rename { target, .. }
                if target == Path::new("/music/Queen/A Night at the Opera (1975)/07 - Bohemian Rhapsody.mp3")),
            "{:?}",
            by_name("untagged.mp3")
        );
        // Unknown sound: the file name is used as before.
        assert!(
            songs
                .asked
                .lock()
                .unwrap()
                .contains(&"Wrong Artist|Wrong Title".to_string())
        );
        assert_eq!(
            by_name("broken.mp3").warnings,
            vec!["AcoustID lookup failed: invalid API key"]
        );
        assert!(by_name("tagged.mp3").warnings.is_empty());
    }

    #[test]
    fn artist_and_title_from_file_names() {
        let name = |n: &str| {
            let t = track_from_name(Path::new(n));
            (t.artist.unwrap_or_default(), t.title.unwrap_or_default())
        };
        assert_eq!(
            name("/a/01 - Queen - Love of My Life.flac"),
            ("Queen".into(), "Love of My Life".into())
        );
        assert_eq!(
            name("/a/Queen - Opera - 02 - Love.mp3"),
            ("Queen".into(), "Love".into())
        );
        assert_eq!(name("/a/02. Love.mp3"), (String::new(), String::new()));
        assert_eq!(
            name("/a/2001 - A Space Odyssey.mp3"),
            ("2001".into(), "A Space Odyssey".into())
        );
    }

    fn music_format() -> Formats {
        format("/tv/{n}").with_music(Some(
            Format::parse("/music/{n}/{album} ({y})/{pi.pad(2)} - {t}").unwrap(),
        ))
    }

    #[test]
    fn extras_follow_the_media_of_their_folder() {
        let files = [
            "/in/Album/track11.MP3",
            "/in/Album/cover.jpg",
            "/in/Album/Thumbs.db",
            "/in/Album/.hidden",
            "/in/Empty/readme.txt",
            "/in/Album/sub/booklet.pdf",
        ];
        let reader = StubTagReader::default().with("/in/Album/track11.MP3", queen());
        let s = service(fs(&files)).with_tag_reader(Arc::new(reader));
        let inputs = [PathBuf::from("/in")];
        let media = s.plan(&inputs, &music_format(), &SLASH);
        assert_eq!(media.len(), 1);
        assert!(!media[0].extra);
        assert_eq!(media[0].category, Some(Category::Music));
        assert_eq!(
            s.collect_extras(&inputs),
            vec![
                PathBuf::from("/in/Album/cover.jpg"),
                PathBuf::from("/in/Album/sub/booklet.pdf"),
                PathBuf::from("/in/Empty/readme.txt"),
            ]
        );
        let extras = s.plan_extras(&inputs, &media);
        assert!(extras.iter().all(|e| e.extra));
        assert_eq!(
            extras[0].outcome,
            PlanOutcome::Rename {
                target: PathBuf::from("/music/Queen/A Night at the Opera (1975)/cover.jpg"),
                failures: vec![],
                replaces: None,
            }
        );
        assert_eq!(
            extras[1].outcome,
            PlanOutcome::Skip(SkipReason::NoMediaInFolder),
            "a subfolder without media stays"
        );
        assert_eq!(
            extras[2].outcome,
            PlanOutcome::Skip(SkipReason::NoMediaInFolder)
        );
        assert!(
            s.collect_extras(&[PathBuf::from("/in/Album/track11.MP3")])
                .is_empty(),
            "a single file has no extras"
        );
    }

    #[test]
    fn extras_go_where_most_media_go_and_never_collide() {
        let files = ["/in/a.mp3", "/in/b.mp3", "/in/c.mp3", "/in/cover.jpg"];
        let track = |album: &str, title: &str| Track {
            album: Some(album.into()),
            title: Some(title.into()),
            ..queen()
        };
        let reader = StubTagReader::default()
            .with("/in/a.mp3", track("One", "A"))
            .with("/in/b.mp3", track("Two", "B"))
            .with("/in/c.mp3", track("Two", "C"));
        let s = service(fs(&files)).with_tag_reader(Arc::new(reader));
        let format =
            format("/tv/{n}").with_music(Some(Format::parse("/music/{album}/{t}").unwrap()));
        let inputs = [PathBuf::from("/in")];
        let media = s.plan(&inputs, &format, &SLASH);
        let extras = s.plan_extras(&inputs, &media);
        let cover = extras
            .iter()
            .find(|e| e.source.ends_with("cover.jpg"))
            .unwrap();
        assert_eq!(
            cover.outcome,
            PlanOutcome::Rename {
                target: PathBuf::from("/music/Two/cover.jpg"),
                failures: vec![],
                replaces: None,
            }
        );
        let again = s.plan_extras(&[PathBuf::from("/in"), PathBuf::from("/in")], &media);
        assert_eq!(again.len(), extras.len(), "inputs are de-duplicated");
        assert_eq!(
            SkipReason::NoMediaInFolder.to_string(),
            "no media file of this folder is renamed"
        );
    }

    /// Knows two series called "Dark"; searching finds the wrong one.
    struct TwoDarks;

    impl EpisodeResolver for TwoDarks {
        fn resolve(&self, release: &ReleaseInfo) -> Result<Option<Episode>, PortError> {
            self.resolve_series(1, release)
        }
        fn resolve_series(
            &self,
            id: u64,
            release: &ReleaseInfo,
        ) -> Result<Option<Episode>, PortError> {
            let mut episode = ParsedNameResolver.resolve(release)?.unwrap();
            episode.series.name = if id == 2 {
                "Dark (DE)".into()
            } else {
                "Dark (US)".into()
            };
            episode.series.ids.tmdb = Some(id);
            Ok(Some(episode))
        }
    }

    #[test]
    fn picked_matches_replace_the_search() {
        let make = || {
            RenameService::new(
                fs(&["/in/Dark.S01E01.mkv"]),
                Arc::new(parser()),
                Arc::new(TwoDarks),
            )
        };
        let format = format("/tv/{n}/{s00e00}");
        let plan = make().plan(&[PathBuf::from("/in")], &format, &SLASH);
        let matched = plan[0].matched.clone().unwrap();
        assert_eq!(matched.title, "Dark (US)");
        assert_eq!(matched.id, Some(1));
        assert_eq!(matched.query, "Dark");
        assert_eq!(matched.category, Category::Series);

        let picked = HashMap::from([((Category::Series, match_key(" DARK ")), 2)]);
        let plan = make()
            .with_matches(picked)
            .plan(&[PathBuf::from("/in")], &format, &SLASH);
        assert_eq!(plan[0].matched.as_ref().unwrap().id, Some(2));
        assert!(
            format!("{:?}", plan[0].outcome).contains("Dark (DE)"),
            "{:?}",
            plan[0].outcome
        );
    }

    #[test]
    fn execute_reports_progress_per_item() {
        let files = fs(&["/in/Dark.S01E01.mkv", "/in/Dark.S01E02.mkv"]);
        files.set_size("/in/Dark.S01E01.mkv", 700);
        files.fail_on("/in/Dark.S01E02.mkv");
        let s = service(files.clone());
        let plan = s.plan(&[PathBuf::from("/in")], &format("/tv/{n} {s00e00}"), &SLASH);
        let mut events = Vec::new();
        let results = s.execute_with_progress(&plan, RenameAction::Copy, &mut |i, p| {
            events.push(match p {
                ExecProgress::Started => format!("{i} start"),
                ExecProgress::Bytes { done, total } => format!("{i} {done}/{total}"),
                ExecProgress::Finished(r) => format!(
                    "{i} {}",
                    match r {
                        ExecResult::Done { .. } => "done",
                        ExecResult::Failed { .. } => "failed",
                        _ => "other",
                    }
                ),
            })
        });
        assert_eq!(
            events,
            [
                "0 start",
                "0 0/700",
                "0 700/700",
                "0 done",
                "1 start",
                "1 0/0",
                "1 failed"
            ]
        );
        assert_eq!(results.len(), 2);
        assert_eq!(s.execute(&plan, RenameAction::Test).len(), 2);
    }

    #[test]
    fn an_empty_file_name_part_skips_instead_of_naming_the_file_after_its_folder() {
        let reader = StubTagReader::default().with("/in/track11.mp3", queen());
        let s = service(fs(&["/in/track11.mp3"])).with_tag_reader(Arc::new(reader));
        let format = format("/tv/{n}").with_music(Some(
            Format::parse("/music/{artist}/{album} ({y})/{name}").unwrap(),
        ));
        let plan = s.plan(&[PathBuf::from("/in")], &format, &SLASH);
        let PlanOutcome::Skip(reason) = &plan[0].outcome else {
            panic!("must not become '/music/Queen/A Night at the Opera (1975).mp3': {plan:?}");
        };
        assert!(matches!(reason, SkipReason::NoFileName(_)), "{reason:?}");
        let text = reason.to_string();
        assert!(text.starts_with("the format gives no file name"), "{text}");
        assert!(text.contains("{name}"), "names the empty block: {text}");
    }

    #[test]
    fn plan_names_audio_files_from_their_tags() {
        let files = [
            "/in/track11.MP3",
            "/in/untitled.flac",
            "/in/notags.ogg",
            "/in/broken.mp3",
            "/in/Dark.S01E01.mkv",
        ];
        let s = music_service(&files);
        let plan = s.plan(&[PathBuf::from("/in")], &music_format(), &SLASH);
        let outcome = |name: &str| {
            plan.iter()
                .find(|i| i.source.ends_with(name))
                .unwrap()
                .outcome
                .clone()
        };
        match outcome("track11.MP3") {
            PlanOutcome::Rename { target, .. } => assert_eq!(
                target,
                PathBuf::from(
                    "/music/Queen/A Night at the Opera (1975)/11 - Bohemian Rhapsody.mp3"
                )
            ),
            other => panic!("{other:?}"),
        }
        assert_eq!(
            outcome("untitled.flac"),
            PlanOutcome::Skip(SkipReason::NoTags)
        );
        assert_eq!(outcome("notags.ogg"), PlanOutcome::Skip(SkipReason::NoTags));
        assert!(matches!(
            outcome("broken.mp3"),
            PlanOutcome::Skip(SkipReason::TagsUnreadable(e)) if e == "not an audio file"
        ));
        assert!(matches!(
            outcome("Dark.S01E01.mkv"),
            PlanOutcome::Rename { .. }
        ));
        assert_eq!(
            SkipReason::NoTags.to_string(),
            "no music tags (artist and title) found"
        );
    }

    #[test]
    fn music_without_format_or_reader_is_another_kind() {
        let s = music_service(&["/in/track11.MP3"]);
        let plan = s.plan(&[PathBuf::from("/in")], &format("/tv/{n}"), &SLASH);
        assert_eq!(
            plan[0].outcome,
            PlanOutcome::Skip(SkipReason::OtherKind("music"))
        );
        assert_eq!(
            SkipReason::OtherKind("music").to_string(),
            "music (not sorted this time)"
        );
        let no_reader = service(fs(&["/in/track11.MP3"]));
        let plan = no_reader.plan(&[PathBuf::from("/in")], &music_format(), &SLASH);
        assert_eq!(
            plan[0].outcome,
            PlanOutcome::Skip(SkipReason::OtherKind("music"))
        );
    }

    #[test]
    fn plan_uses_movie_format_for_movies() {
        let s = mixed_service(fs(&[
            "/in/Dark.S01E01.mkv",
            "/in/Inception.2010.1080p.mkv",
            "/in/Inception.2010.1080p.de.srt",
            "/in/holiday.mp4",
        ]));
        let plan = s.plan(
            &[PathBuf::from("/in")],
            &both("/tv/{n} {s00e00}", "/movies/{ny}/{ny}{'.'+lang}"),
            &SLASH,
        );
        assert_eq!(
            targets(&plan),
            vec![
                "/tv/Dark S01E01.mkv",
                "/movies/Inception (2010)/Inception (2010).ger.srt",
                "/movies/Inception (2010)/Inception (2010).mkv",
                "SKIP not recognized as an episode or movie"
            ]
        );
    }

    #[test]
    fn kinds_without_format_or_resolver_are_not_recognized() {
        let files = ["/in/Dark.S01E01.mkv", "/in/Inception.2010.1080p.mkv"];
        let s = mixed_service(fs(&files));
        let series_only = s.plan(&[PathBuf::from("/in")], &format("/tv/{n}"), &SLASH);
        assert_eq!(
            series_only[1].outcome,
            PlanOutcome::Skip(SkipReason::OtherKind("movie"))
        );
        let movies_only = Formats::new(None, Some(Format::parse("/m/{n}").unwrap()));
        let plan = s.plan(&[PathBuf::from("/in")], &movies_only, &SLASH);
        assert_eq!(
            plan[0].outcome,
            PlanOutcome::Skip(SkipReason::OtherKind("episode"))
        );
        assert_eq!(
            SkipReason::OtherKind("episode").to_string(),
            "an episode (series are not sorted this time)"
        );
        assert!(matches!(plan[1].outcome, PlanOutcome::Rename { .. }));

        let parser = StubParser::default()
            .with("Inception.2010.1080p.mkv", movie_release("Inception", 2010));
        let no_movie_resolver =
            RenameService::new(fs(&files), Arc::new(parser), Arc::new(ParsedNameResolver));
        let plan = no_movie_resolver.plan(
            &[PathBuf::from("/in/Inception.2010.1080p.mkv")],
            &both("{n}", "{n}"),
            &SLASH,
        );
        assert_eq!(
            plan[0].outcome,
            PlanOutcome::Skip(SkipReason::NotRecognized)
        );
    }

    #[test]
    fn movie_resolver_outcomes() {
        struct NoMovie;
        impl MovieResolver for NoMovie {
            fn resolve_movie(&self, _: &ReleaseInfo) -> Result<Option<Movie>, PortError> {
                Ok(None)
            }
        }
        struct Broken;
        impl MovieResolver for Broken {
            fn resolve_movie(&self, _: &ReleaseInfo) -> Result<Option<Movie>, PortError> {
                Err(PortError("offline".into()))
            }
        }
        let parser = || {
            Arc::new(
                StubParser::default()
                    .with("Inception.2010.1080p.mkv", movie_release("Inception", 2010)),
            )
        };
        let input = [PathBuf::from("/in/Inception.2010.1080p.mkv")];
        let files = ["/in/Inception.2010.1080p.mkv"];
        let none = RenameService::new(fs(&files), parser(), Arc::new(ParsedNameResolver))
            .with_movie_resolver(Arc::new(NoMovie));
        let plan = none.plan(&input, &both("{n}", "{n}"), &SLASH);
        assert_eq!(plan[0].outcome, PlanOutcome::Skip(SkipReason::NoMatch));
        let search = plan[0].matched.clone().expect("the search is kept");
        assert_eq!(
            (
                search.category,
                search.query.as_str(),
                search.query_year,
                search.id
            ),
            (Category::Movie, "Inception", Some(2010), None)
        );
        assert_eq!(search.title, "");
        let broken = RenameService::new(fs(&files), parser(), Arc::new(ParsedNameResolver))
            .with_movie_resolver(Arc::new(Broken));
        assert_eq!(
            broken.plan(&input, &both("{n}", "{n}"), &SLASH)[0].outcome,
            PlanOutcome::Skip(SkipReason::LookupFailed("offline".into()))
        );
    }

    fn targets(plan: &[PlanItem]) -> Vec<String> {
        plan.iter()
            .map(|i| match &i.outcome {
                PlanOutcome::Rename { target, .. } => target.to_string_lossy().replace('\\', "/"),
                PlanOutcome::Skip(r) => format!("SKIP {r}"),
            })
            .collect()
    }

    #[test]
    fn action_from_str() {
        assert_eq!("test".parse::<RenameAction>().unwrap(), RenameAction::Test);
        assert_eq!("MOVE".parse::<RenameAction>().unwrap(), RenameAction::Move);
        assert_eq!("copy".parse::<RenameAction>().unwrap(), RenameAction::Copy);
        assert_eq!(
            "hardlink".parse::<RenameAction>().unwrap(),
            RenameAction::HardLink
        );
        assert_eq!(
            "link".parse::<RenameAction>().unwrap(),
            RenameAction::HardLink
        );
        assert!(
            "delete"
                .parse::<RenameAction>()
                .unwrap_err()
                .contains("unknown action")
        );
        assert_eq!(RenameAction::default(), RenameAction::Test);
    }

    #[test]
    fn skip_reason_messages() {
        assert_eq!(
            SkipReason::NotRecognized.to_string(),
            "not recognized as an episode or movie"
        );
        assert_eq!(
            SkipReason::NoMatch.to_string(),
            "no match found in the database"
        );
        assert_eq!(
            SkipReason::LookupFailed("x".into()).to_string(),
            "lookup failed: x"
        );
        assert_eq!(
            SkipReason::EmptyName.to_string(),
            "format produced an empty name"
        );
        assert_eq!(
            SkipReason::AlreadyNamed.to_string(),
            "already named correctly"
        );
        assert!(
            SkipReason::DuplicateTarget(PathBuf::from("a"))
                .to_string()
                .contains("another file")
        );
    }

    #[test]
    fn collect_expands_folders_and_filters_media() {
        let fs = fs(&[
            "/in/Dark.S01E01.mkv",
            "/in/sub/Dark.S01E02.mkv",
            "/in/info.nfo",
            "/x/single.mp4",
        ]);
        let s = service(fs);
        let files = s.collect(&[
            PathBuf::from("/in"),
            PathBuf::from("/x/single.mp4"),
            PathBuf::from("/in"),
        ]);
        assert_eq!(
            files,
            vec![
                PathBuf::from("/in/Dark.S01E01.mkv"),
                PathBuf::from("/in/sub/Dark.S01E02.mkv"),
                PathBuf::from("/x/single.mp4")
            ]
        );
    }

    #[test]
    fn plan_relative_format_renames_in_place() {
        let s = service(fs(&["/in/Dark.S01E01.mkv"]));
        let plan = s.plan(&[PathBuf::from("/in")], &format("{n} - {s00e00}"), &SLASH);
        assert_eq!(targets(&plan), vec!["/in/Dark - S01E01.mkv"]);
    }

    #[test]
    fn files_already_where_a_relative_format_puts_them_are_not_sorted_again() {
        let parser = parser().with("Dark S01E01.mkv", episode_release("Dark", 1, 1));
        let s = RenameService::new(
            fs(&["/in/Dark/Season 1/Dark S01E01.mkv"]),
            Arc::new(parser),
            Arc::new(ParsedNameResolver),
        );
        let plan = s.plan(
            &[PathBuf::from("/in")],
            &format("{n}/Season {s}/{n} {s00e00}"),
            &SLASH,
        );
        assert_eq!(
            plan[0].outcome,
            PlanOutcome::Skip(SkipReason::AlreadyNamed),
            "not into /in/Dark/Season 1/Dark/Season 1/"
        );
    }

    #[test]
    fn plan_absolute_format_moves_to_library() {
        let s = service(fs(&["/in/Dark.S01E01.mkv"]));
        let plan = s.plan(
            &[PathBuf::from("/in")],
            &format("/tv/{n}/Season {s}/{n} {s00e00}"),
            &SLASH,
        );
        assert_eq!(targets(&plan), vec!["/tv/Dark/Season 1/Dark S01E01.mkv"]);
    }

    #[test]
    fn plan_skips_unrecognized_and_already_named() {
        let fs = fs(&["/in/holiday.mp4", "/in/Dark.S01E01.mkv"]);
        let s = service(fs);
        let plan = s.plan(&[PathBuf::from("/in")], &format("Dark.S01E01"), &SLASH);
        assert_eq!(
            targets(&plan),
            vec![
                "SKIP already named correctly",
                "SKIP not recognized as an episode or movie"
            ]
        );
    }

    #[test]
    fn plan_skips_empty_names() {
        let s = service(fs(&["/in/Dark.S01E01.mkv"]));
        let plan = s.plan(&[PathBuf::from("/in")], &format("{pi}"), &SLASH);
        assert_eq!(targets(&plan), vec!["SKIP format produced an empty name"]);
    }

    #[test]
    fn plan_marks_duplicate_targets() {
        let s = service(fs(&["/in/Dark.S01E02.mkv", "/in/dark.s01e02.mp4"]));
        let plan = s.plan(&[PathBuf::from("/in")], &format("{n} {s00e00}"), &SLASH);
        let t = targets(&plan);
        assert_eq!(t[0], "/in/Dark S01E02.mkv");
        assert_eq!(t[1], "/in/Dark S01E02.mp4");
        // same extension → duplicate
        let s = service(fs(&["/a/Dark.S01E02.mkv", "/b/Dark.S01E02.mkv"]));
        let plan = s.plan(
            &[PathBuf::from("/a"), PathBuf::from("/b")],
            &format("/tv/{n} {s00e00}"),
            &SLASH,
        );
        assert_eq!(
            targets(&plan)[1],
            "SKIP another file is renamed to /tv/Dark S01E02.mkv"
        );
    }

    struct NoMatch;
    impl EpisodeResolver for NoMatch {
        fn resolve(&self, _: &ReleaseInfo) -> Result<Option<Episode>, PortError> {
            Ok(None)
        }
    }

    struct Broken;
    impl EpisodeResolver for Broken {
        fn resolve(&self, _: &ReleaseInfo) -> Result<Option<Episode>, PortError> {
            Err(PortError("offline".into()))
        }
    }

    #[test]
    fn plan_reports_resolver_outcomes() {
        let s = RenameService::new(
            fs(&["/in/Dark.S01E01.mkv"]),
            Arc::new(parser()),
            Arc::new(NoMatch),
        );
        assert_eq!(
            targets(&s.plan(&[PathBuf::from("/in")], &format("{n}"), &SLASH)),
            vec!["SKIP no match found in the database"]
        );
        let s = RenameService::new(
            fs(&["/in/Dark.S01E01.mkv"]),
            Arc::new(parser()),
            Arc::new(Broken),
        );
        assert_eq!(
            targets(&s.plan(&[PathBuf::from("/in")], &format("{n}"), &SLASH)),
            vec!["SKIP lookup failed: offline"]
        );
    }

    #[test]
    fn plan_uses_media_info_and_subtitle_language() {
        let de = Language::find("de").unwrap();
        let media = MediaInfo {
            video: vec![VideoStream::new(1920, 1080)],
            audio: vec![AudioStream::new(AudioCodec::Eac3).with_language(de)],
            ..Default::default()
        };
        let mut inspector = StubInspector::default();
        inspector
            .0
            .insert(PathBuf::from("/in/Dark.S01E01.mkv"), media);
        let s = service(fs(&["/in/Dark.S01E01.mkv", "/in/Dark.S01E01.de.srt"]))
            .with_inspector(Arc::new(inspector));
        let plan = s.plan(
            &[PathBuf::from("/in")],
            &format("{n} {s00e00}{'.'+lang}_{vf}_{ac}"),
            &SLASH,
        );
        assert_eq!(
            targets(&plan),
            vec![
                "/in/Dark S01E01.ger_1080p_EAC3.srt",
                "/in/Dark S01E01_1080p_EAC3.mkv"
            ]
        );
        assert!(plan.iter().all(|i| i.warnings.is_empty()));
    }

    #[test]
    fn plan_warns_when_media_info_is_unavailable() {
        let s = service(fs(&["/in/Dark.S01E01.mkv"]))
            .with_inspector(Arc::new(StubInspector::default()));
        let plan = s.plan(&[PathBuf::from("/in")], &format("{n}{'_'+vf}"), &SLASH);
        assert_eq!(targets(&plan), vec!["/in/Dark.mkv"]);
        assert_eq!(
            plan[0].warnings,
            vec!["media info unavailable: cannot read /in/Dark.S01E01.mkv"]
        );
        let PlanOutcome::Rename { failures, .. } = &plan[0].outcome else {
            panic!()
        };
        assert_eq!(failures.len(), 1);
    }

    #[test]
    fn execute_test_mode_changes_nothing() {
        let fs = fs(&["/in/Dark.S01E01.mkv"]);
        let s = service(fs.clone());
        let plan = s.plan(&[PathBuf::from("/in")], &format("/tv/{n}"), &SLASH);
        let results = s.execute(&plan, RenameAction::Test);
        assert!(
            matches!(&results[0], ExecResult::Planned { target, .. } if target == Path::new("/tv/Dark.mkv"))
        );
        assert_eq!(fs.files(), vec![PathBuf::from("/in/Dark.S01E01.mkv")]);
    }

    #[test]
    fn execute_move_copy_and_link() {
        for (action, expected) in [
            (RenameAction::Move, vec!["/tv/Dark.mkv"]),
            (
                RenameAction::Copy,
                vec!["/in/Dark.S01E01.mkv", "/tv/Dark.mkv"],
            ),
            (
                RenameAction::HardLink,
                vec!["/in/Dark.S01E01.mkv", "/tv/Dark.mkv"],
            ),
        ] {
            let fs = fs(&["/in/Dark.S01E01.mkv"]);
            let s = service(fs.clone());
            let plan = s.plan(&[PathBuf::from("/in")], &format("/tv/{n}"), &SLASH);
            let results = s.execute(&plan, action);
            assert!(matches!(results[0], ExecResult::Done { .. }), "{action:?}");
            let expected: Vec<PathBuf> = expected.into_iter().map(PathBuf::from).collect();
            assert_eq!(fs.files(), expected, "{action:?}");
            assert!(fs.is_dir(Path::new("/tv")));
        }
    }

    #[test]
    fn execute_skips_existing_targets_and_skipped_items() {
        let fs = fs(&["/in/Dark.S01E01.mkv", "/tv/Dark.mkv", "/in/holiday.mp4"]);
        let s = service(fs);
        let plan = s.plan(&[PathBuf::from("/in")], &format("/tv/{n}"), &SLASH);
        let results = s.execute(&plan, RenameAction::Move);
        assert!(
            matches!(&results[0], ExecResult::Skipped { reason, .. } if reason.contains("already exists"))
        );
        assert!(
            matches!(&results[1], ExecResult::Skipped { reason, .. } if reason == "not recognized as an episode or movie")
        );
    }

    fn hd(height: u32) -> mediasort_domain::MediaInfo {
        mediasort_domain::MediaInfo {
            video: vec![mediasort_domain::VideoStream::new(height * 16 / 9, height)],
            ..Default::default()
        }
    }

    #[test]
    fn existing_targets_are_skipped_replaced_or_compared() {
        let files = ["/in/Dark.S01E01.mkv", "/tv/Dark.mkv"];
        let inspector = || {
            let mut stub = crate::testing::StubInspector::default();
            stub.0.insert("/in/Dark.S01E01.mkv".into(), hd(1080));
            stub.0.insert("/tv/Dark.mkv".into(), hd(720));
            Arc::new(stub)
        };
        let plan_with = |conflict, fs: Arc<InMemoryFileSystem>| {
            let s = service(fs)
                .with_inspector(inspector())
                .with_conflict(conflict);
            s.plan(&[PathBuf::from("/in")], &format("/tv/{n}"), &SLASH)
                .remove(0)
                .outcome
        };
        assert_eq!(
            plan_with(Conflict::Skip, fs(&files)),
            PlanOutcome::Skip(SkipReason::TargetExists("/tv/Dark.mkv".into()))
        );
        let PlanOutcome::Rename {
            replaces: Some(why),
            ..
        } = plan_with(Conflict::Better, fs(&files))
        else {
            panic!("1080p replaces 720p");
        };
        assert!(why.contains("720p") && why.contains("1080p"), "{why}");
        assert!(matches!(
            plan_with(Conflict::Replace, fs(&files)),
            PlanOutcome::Rename {
                replaces: Some(_),
                ..
            }
        ));

        // The existing file is better: kept.
        let worse = {
            let mut stub = crate::testing::StubInspector::default();
            stub.0.insert("/in/Dark.S01E01.mkv".into(), hd(480));
            stub.0.insert("/tv/Dark.mkv".into(), hd(720));
            Arc::new(stub)
        };
        let s = service(fs(&files))
            .with_inspector(worse)
            .with_conflict(Conflict::Better);
        let plan = s.plan(&[PathBuf::from("/in")], &format("/tv/{n}"), &SLASH);
        assert!(
            matches!(&plan[0].outcome, PlanOutcome::Skip(SkipReason::ExistingIsBetter { existing, .. }) if existing.starts_with("720p")),
            "{plan:?}"
        );
        assert_eq!("better".parse::<Conflict>(), Ok(Conflict::Better));
        assert!("maybe".parse::<Conflict>().is_err());
    }

    #[test]
    fn replacing_sets_the_old_file_aside() {
        let fs = fs(&[
            "/in/Dark.S01E01.mkv",
            "/tv/Dark.mkv",
            "/tv/.mediasort-replaced/Dark.mkv",
        ]);
        let s = service(fs.clone()).with_conflict(Conflict::Replace);
        let plan = s.plan(&[PathBuf::from("/in")], &format("/tv/{n}"), &SLASH);
        let results = s.execute(&plan, RenameAction::Move);
        assert_eq!(
            results[0],
            ExecResult::Done {
                source: "/in/Dark.S01E01.mkv".into(),
                target: "/tv/Dark.mkv".into(),
                replaced: Some("/tv/.mediasort-replaced/Dark (2).mkv".into()),
            }
        );
        assert_eq!(
            fs.files(),
            [
                "/tv/.mediasort-replaced/Dark (2).mkv",
                "/tv/.mediasort-replaced/Dark.mkv",
                "/tv/Dark.mkv"
            ]
            .map(PathBuf::from)
        );

        // A failed move puts the old file back.
        let fs2 = self::fs(&["/in/Dark.S01E01.mkv", "/tv/Dark.mkv"]);
        fs2.fail_on("/in/Dark.S01E01.mkv");
        let s = service(fs2.clone()).with_conflict(Conflict::Replace);
        let plan = s.plan(&[PathBuf::from("/in")], &format("/tv/{n}"), &SLASH);
        assert!(matches!(
            s.execute(&plan, RenameAction::Move)[0],
            ExecResult::Failed { .. }
        ));
        assert!(fs2.exists(Path::new("/tv/Dark.mkv")), "{:?}", fs2.files());
    }

    #[test]
    fn execute_reports_failures() {
        let fs = fs(&["/in/Dark.S01E01.mkv"]);
        fs.fail_on("/in/Dark.S01E01.mkv");
        let s = service(fs);
        let plan = s.plan(&[PathBuf::from("/in")], &format("/tv/{n}"), &SLASH);
        let results = s.execute(&plan, RenameAction::Move);
        assert!(
            matches!(&results[0], ExecResult::Failed { error, .. } if error.contains("simulated failure"))
        );
    }
}
