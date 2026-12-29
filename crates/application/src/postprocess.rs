//! Use case: steps that run after files were renamed – built-in ones (playlists, time stamps,
//! artwork, clean-up, media server refresh …) and user scripts. Each category (series, movie,
//! music) has its own list of steps.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crate::media_files::{MediaKind, PhotoFile, extension, media_kind, photo_file};
use crate::ports::{
    FileSystem, MediaDetails, MediaServer, MetadataProvider, PhotoEdit, PhotoEditor, ScriptRunner,
    SubtitleCandidate, SubtitleProvider, SubtitleQuery, TagEdit, TagWriter,
};
use crate::rename::{Category, ExecResult, Match, PlanItem, RenameAction};

/// A step that comes with mediasort.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Builtin {
    pub id: &'static str,
    pub label: &'static str,
    pub description: &'static str,
}

pub const BUILTINS: &[Builtin] = &[
    Builtin {
        id: "playlist",
        label: "Create playlist",
        description: "Writes <folder>.m3u into every target folder, listing all its audio files \
                      (video files for series and movies), also those of earlier runs.",
    },
    Builtin {
        id: "touch",
        label: "Update time stamp",
        description: "Sets the modification time of the new files to now, \
                      so media servers list them as new.",
    },
    Builtin {
        id: "artwork",
        label: "Download artwork",
        description: "Series and movies: poster.jpg and fanart.jpg from TMDb into the movie folder \
                      or the series folder (above Season folders). Existing pictures are kept.",
    },
    Builtin {
        id: "nfo",
        label: "Write NFO",
        description: "Series and movies: tvshow.nfo in the series folder, <video name>.nfo next to \
                      a movie – title, plot, genres and ids for Kodi, Jellyfin, Emby and Plex \
                      add-ons. Existing NFO files are kept.",
    },
    Builtin {
        id: "subtitles",
        label: "Download subtitles",
        description: "Series and movies: subtitles in the languages of Settings → Subtitles from \
                      OpenSubtitles, saved as <video name>.<language>.srt. Ones made for exactly \
                      this release are preferred; languages that already have a subtitle are \
                      skipped. Needs an OpenSubtitles API key.",
    },
    Builtin {
        id: "url",
        label: "Create web link",
        description: "Series and movies: <folder>.url in the movie or series folder, a shortcut \
                      to the TMDb page. Existing links are kept.",
    },
    Builtin {
        id: "date",
        label: "Set air / release date",
        description: "Sets the modification time of episodes to their air date and of movies to \
                      their release date (when TMDb knows it).",
    },
    Builtin {
        id: "chmod",
        label: "Set permissions",
        description: "Linux, NAS, Docker: sets the permissions of the new files (Settings → \
                      Post-processing, default 664). No effect on Windows.",
    },
    Builtin {
        id: "clean",
        label: "Clean up source folders",
        description: "After moving: deletes what is left in the old folder of a release – NFO, \
                      text, pictures, links, checksums, samples – and removes the empty folder. \
                      Folders that still hold other files, input and watch folders are kept. \
                      Deleted files cannot be restored by undo.",
    },
    Builtin {
        id: "prune",
        label: "Remove empty folders",
        description: "After moving: removes the old folders that became empty. Input and watch \
                      folders themselves are kept.",
    },
    Builtin {
        id: "refresh",
        label: "Refresh media server",
        description: "Asks Jellyfin / Emby, Plex and Kodi (Settings → Post-processing) to scan \
                      their libraries for the new files.",
    },
];

/// Permissions the `chmod` step sets when nothing else is configured.
pub const DEFAULT_FILE_MODE: u32 = 0o664;

/// A script written by the user; it runs on the system shell (PowerShell on Windows, sh elsewhere).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct UserScript {
    pub name: String,
    pub command: String,
}

/// Which steps run for which category, and the user scripts they can refer to by name.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct PostConfig {
    pub series: Vec<String>,
    pub movie: Vec<String>,
    pub music: Vec<String>,
    pub photo: Vec<String>,
    pub scripts: Vec<UserScript>,
}

impl PostConfig {
    /// Step ids (built-in id or script name) of a category, in order.
    pub fn steps(&self, category: Category) -> &[String] {
        match category {
            Category::Series => &self.series,
            Category::Movie => &self.movie,
            Category::Music => &self.music,
            Category::Photo => &self.photo,
        }
    }

    pub fn script(&self, name: &str) -> Option<&UserScript> {
        self.scripts.iter().find(|s| s.name == name)
    }

    /// Script names must be unique, non-empty and differ from the built-in ids;
    /// every selected step must exist.
    pub fn validate(&self) -> Result<(), String> {
        let mut names = BTreeSet::new();
        for script in &self.scripts {
            let name = script.name.trim();
            if name.is_empty() {
                return Err("a script needs a name".into());
            }
            if name != script.name {
                return Err(format!(
                    "script name '{}' starts or ends with spaces",
                    script.name
                ));
            }
            if BUILTINS.iter().any(|b| b.id.eq_ignore_ascii_case(name)) {
                return Err(format!("'{name}' is the name of a built-in step"));
            }
            if !names.insert(name.to_lowercase()) {
                return Err(format!("there are two scripts named '{name}'"));
            }
            if script.command.trim().is_empty() {
                return Err(format!("script '{name}' is empty"));
            }
        }
        for category in Category::ALL {
            for step in self.steps(category) {
                if !is_builtin(step) && self.script(step).is_none() {
                    return Err(format!("{category} post-processing: unknown step '{step}'"));
                }
            }
        }
        Ok(())
    }
}

fn is_builtin(id: &str) -> bool {
    BUILTINS.iter().any(|b| b.id == id)
}

/// What one step did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PostReport {
    pub category: Category,
    /// Built-in id or script name.
    pub step: String,
    pub ok: bool,
    pub message: String,
    /// Files the step created (not those it replaced); undo deletes them again.
    pub created: Vec<PathBuf>,
    /// Photos the step changed, and where their original data is kept; undo puts it back.
    pub edited: Vec<(PathBuf, PathBuf)>,
}

/// All files the steps created.
pub fn created_files(reports: &[PostReport]) -> Vec<PathBuf> {
    reports.iter().flat_map(|r| r.created.clone()).collect()
}

/// Runs the configured steps for the files a rename produced.
pub struct PostProcessor {
    fs: Arc<dyn FileSystem>,
    runner: Option<Arc<dyn ScriptRunner>>,
    metadata: Option<Arc<dyn MetadataProvider>>,
    servers: Vec<Arc<dyn MediaServer>>,
    subtitles: Option<Subtitles>,
    photo_edit: Option<(Arc<dyn PhotoEditor>, PhotoEdit)>,
    tag_writer: Option<Arc<dyn TagWriter>>,
    file_mode: u32,
    delete_archives: bool,
    config: PostConfig,
}

/// The `subtitles` step's source and wishes.
struct Subtitles {
    provider: Arc<dyn SubtitleProvider>,
    /// ISO 639-1 codes, in the order they are fetched.
    languages: Vec<String>,
    /// Prefer subtitles for the hearing impaired.
    hearing_impaired: bool,
}

/// `Film.mkv` → `Film.de.srt`
fn subtitle_path(video: &Path, language: &str) -> PathBuf {
    let stem = video
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default();
    video.with_file_name(format!("{stem}.{language}.srt"))
}

/// A subtitle file in `language` next to `video`: `Film.de.srt`, `Film.ger.srt`,
/// `Film.deu.forced.srt` … (ISO 639-1 or -2 after the video's name).
fn has_subtitle(fs: &dyn FileSystem, video: &Path, language: &str) -> bool {
    let (Some(dir), Some(stem)) = (video.parent(), video.file_stem()) else {
        return false;
    };
    let stem = format!("{}.", stem.to_string_lossy().to_lowercase());
    let codes: Vec<String> = match mediasort_domain::Language::find(language) {
        Some(l) => [l.iso2(), l.iso3(), l.iso3b(), l.name()]
            .iter()
            .map(|c| c.to_lowercase())
            .collect(),
        None => vec![language.to_lowercase()],
    };
    fs.list_files(dir, false)
        .unwrap_or_default()
        .iter()
        .filter(|f| media_kind(f) == Some(MediaKind::Subtitle))
        .filter_map(|f| f.file_name().map(|n| n.to_string_lossy().to_lowercase()))
        .filter_map(|n| n.strip_prefix(&stem).map(str::to_string))
        .any(|rest| rest.split('.').any(|part| codes.iter().any(|c| c == part)))
}

/// Made for this file first, then (not) for the hearing impaired as wished, then the most
/// downloaded; machine translations only when there is nothing else.
fn best_subtitle(
    found: &[SubtitleCandidate],
    hearing_impaired: bool,
) -> Option<&SubtitleCandidate> {
    found.iter().max_by_key(|c| {
        (
            !c.machine_translated,
            c.hash_match,
            c.hearing_impaired == hearing_impaired,
            c.downloads,
        )
    })
}

/// The folders the user gave a run (input or watch folders): `prune` and `clean` never remove
/// them or anything above, only folders below. A file stands for its folder.
pub fn kept_folders(fs: &dyn FileSystem, inputs: &[PathBuf]) -> Vec<PathBuf> {
    inputs
        .iter()
        .filter_map(|p| {
            if fs.is_dir(p) {
                Some(p.clone())
            } else {
                p.parent().map(Path::to_path_buf)
            }
        })
        .collect()
}

#[derive(Clone, Copy, PartialEq)]
enum MediaStep {
    Artwork,
    Nfo,
}

/// Script output shown in reports is cut after this many characters.
const MAX_OUTPUT: usize = 2000;

impl PostProcessor {
    pub fn new(fs: Arc<dyn FileSystem>, config: PostConfig) -> Self {
        Self {
            fs,
            runner: None,
            metadata: None,
            servers: Vec::new(),
            subtitles: None,
            photo_edit: None,
            tag_writer: None,
            file_mode: DEFAULT_FILE_MODE,
            delete_archives: false,
            config,
        }
    }

    /// Writes the tags changed by the user into songs before the steps run.
    pub fn with_tag_writer(mut self, writer: Arc<dyn TagWriter>) -> Self {
        self.tag_writer = Some(writer);
        self
    }

    /// Changes the metadata of renamed photos (tags, location …) before the steps run.
    pub fn with_photo_edit(mut self, editor: Arc<dyn PhotoEditor>, edit: PhotoEdit) -> Self {
        self.photo_edit = (!edit.is_empty()).then_some((editor, edit));
        self
    }

    /// Where the `subtitles` step gets subtitles and in which languages (ISO 639-1).
    pub fn with_subtitles(
        mut self,
        provider: Arc<dyn SubtitleProvider>,
        languages: Vec<String>,
        hearing_impaired: bool,
    ) -> Self {
        self.subtitles = Some(Subtitles {
            provider,
            languages,
            hearing_impaired,
        });
        self
    }

    /// Media servers for the `refresh` step.
    pub fn with_servers(mut self, servers: Vec<Arc<dyn MediaServer>>) -> Self {
        self.servers = servers;
        self
    }

    /// Permissions for the `chmod` step.
    pub fn with_file_mode(mut self, mode: u32) -> Self {
        self.file_mode = mode;
        self
    }

    /// Deletes an archive (with all its volumes) after moving when every media file in it was
    /// unpacked.
    pub fn with_archive_deletion(mut self, delete: bool) -> Self {
        self.delete_archives = delete;
        self
    }

    /// Enables artwork and NFO files (TMDb).
    pub fn with_metadata(mut self, metadata: Arc<dyn MetadataProvider>) -> Self {
        self.metadata = Some(metadata);
        self
    }

    /// Enables user scripts.
    pub fn with_runner(mut self, runner: Arc<dyn ScriptRunner>) -> Self {
        self.runner = Some(runner);
        self
    }

    pub fn config(&self) -> &PostConfig {
        &self.config
    }

    /// Runs the steps of every category that has renamed files. Nothing runs in test mode.
    /// `kept`: input and watch folders (see [`kept_folders`]), which `prune` and `clean` keep.
    pub fn run<'a>(
        &self,
        executed: impl IntoIterator<Item = (&'a PlanItem, &'a ExecResult)>,
        action: RenameAction,
        kept: &[PathBuf],
    ) -> Vec<PostReport> {
        if action == RenameAction::Test {
            return Vec::new();
        }
        let executed: Vec<(&PlanItem, &ExecResult)> = executed.into_iter().collect();
        let mut reports = Vec::new();
        if self.delete_archives && action == RenameAction::Move {
            reports.extend(self.delete_unpacked(&executed));
        }
        reports.extend(self.edit_photos(&executed, action));
        reports.extend(self.write_tags(&executed, action));
        let mut done: BTreeMap<Category, Vec<PathBuf>> = BTreeMap::new();
        let mut matched: BTreeMap<Category, Vec<(PathBuf, &Match)>> = BTreeMap::new();
        let mut dated: BTreeMap<Category, Vec<(PathBuf, Option<&str>)>> = BTreeMap::new();
        let mut sources: BTreeMap<Category, Vec<PathBuf>> = BTreeMap::new();
        let mut videos: BTreeMap<Category, Vec<(PathBuf, Option<&Match>)>> = BTreeMap::new();
        let mut targets = Vec::new();
        for &(item, result) in &executed {
            let ExecResult::Done { source, target, .. } = result else {
                continue;
            };
            targets.push(target.clone());
            let Some(category) = item.category else {
                continue;
            };
            done.entry(category).or_default().push(target.clone());
            if media_kind(target) == Some(MediaKind::Video) {
                videos
                    .entry(category)
                    .or_default()
                    .push((target.clone(), item.matched.as_ref()));
            }
            // A file from an archive leaves the archive's folder.
            sources
                .entry(category)
                .or_default()
                .push(crate::archive::outside(source));
            dated
                .entry(category)
                .or_default()
                .push((target.clone(), item.released.as_deref()));
            if let Some(m) = &item.matched {
                matched
                    .entry(category)
                    .or_default()
                    .push((target.clone(), m));
            }
        }
        let folders = Folders {
            kept,
            targets: &targets,
        };
        let mut details = HashMap::new();
        let mut refreshed = HashSet::new();
        let mut all_created: Vec<PathBuf> = Vec::new();
        for (category, files) in done {
            let sources = sources.get(&category).map(Vec::as_slice).unwrap_or(&[]);
            for step in self.config.steps(category) {
                let mut created = Vec::new();
                let outcome = match step.as_str() {
                    "playlist" => self.playlists(category, &files, &mut created),
                    "touch" => self.touch(&files),
                    "date" => self.dates(dated.get(&category).map(Vec::as_slice).unwrap_or(&[])),
                    "url" => {
                        let entries = matched.get(&category).map(Vec::as_slice).unwrap_or(&[]);
                        self.urls(category, entries, &mut created)
                    }
                    "chmod" => self.chmod(files.iter().chain(&all_created)),
                    "subtitles" => {
                        let entries = videos.get(&category).map(Vec::as_slice).unwrap_or(&[]);
                        self.subtitles(category, entries, &mut created)
                    }
                    "prune" => self.prune(action, sources, &folders),
                    "clean" => self.clean(action, sources, &folders),
                    "refresh" => self.refresh(category, &mut refreshed),
                    "artwork" | "nfo" => {
                        let step = if step == "nfo" {
                            MediaStep::Nfo
                        } else {
                            MediaStep::Artwork
                        };
                        let entries = matched.get(&category).map(Vec::as_slice).unwrap_or(&[]);
                        self.media_files(step, category, entries, &mut details, &mut created)
                    }
                    name => self.script(name, category, action, &files),
                };
                let (ok, message) = match outcome {
                    Ok(message) => (true, message),
                    Err(message) => (false, message),
                };
                all_created.extend(created.iter().cloned());
                reports.push(PostReport {
                    category,
                    step: step.clone(),
                    ok,
                    message,
                    created,
                    edited: Vec::new(),
                });
            }
        }
        reports
    }

    /// `<video>.<language>.srt` for every renamed video and wanted language without one.
    fn subtitles(
        &self,
        category: Category,
        videos: &[(PathBuf, Option<&Match>)],
        created: &mut Vec<PathBuf>,
    ) -> Result<String, String> {
        if category == Category::Music {
            return Ok("only for series and movies".into());
        }
        let Some(subs) = &self.subtitles else {
            return Err("no OpenSubtitles API key (Settings → Subtitles)".into());
        };
        if subs.languages.is_empty() {
            return Err("no subtitle languages chosen (Settings → Subtitles)".into());
        }
        let mut saved = Vec::new();
        let mut missing = Vec::new();
        let mut errors = Vec::new();
        'videos: for (video, matched) in videos {
            let name = video
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
            for language in &subs.languages {
                if has_subtitle(self.fs.as_ref(), video, language) {
                    continue;
                }
                let query = SubtitleQuery {
                    video: video.clone(),
                    tmdb_id: matched.and_then(|m| m.id),
                    episode: matched.and_then(|m| m.episode),
                    language: language.clone(),
                };
                let found = match subs.provider.search(&query) {
                    Ok(found) => found,
                    Err(e) => {
                        errors.push(format!("{name}: {e}"));
                        break 'videos;
                    }
                };
                let Some(best) = best_subtitle(&found, subs.hearing_impaired) else {
                    missing.push(format!("{name} ({language})"));
                    continue;
                };
                let bytes = match subs.provider.download(best.file_id) {
                    Ok(bytes) => bytes,
                    Err(e) => {
                        // Mostly the daily download limit: the next videos would fail too.
                        errors.push(format!("{name}: {e}"));
                        break 'videos;
                    }
                };
                let path = subtitle_path(video, language);
                match self.fs.write_file(&path, &bytes) {
                    Ok(()) => {
                        created.push(path.clone());
                        let exact = if best.hash_match {
                            ", made for this file"
                        } else {
                            ""
                        };
                        saved.push(format!("{} ({}{exact})", path.display(), best.release));
                    }
                    Err(e) => errors.push(format!("{}: {e}", path.display())),
                }
            }
        }
        let mut parts = Vec::new();
        if !saved.is_empty() {
            parts.push(format!("saved {}", saved.join("; ")));
        }
        if !missing.is_empty() {
            parts.push(format!("none found for {}", missing.join(", ")));
        }
        if errors.is_empty() {
            Ok(if parts.is_empty() {
                "every video has its subtitles".into()
            } else {
                parts.join("; ")
            })
        } else {
            parts.extend(errors);
            Err(parts.join("; "))
        }
    }

    /// One `<folder>.m3u` per target folder with all audio (music) or video files in it.
    fn playlists(
        &self,
        category: Category,
        files: &[PathBuf],
        created: &mut Vec<PathBuf>,
    ) -> Result<String, String> {
        let wanted = if category == Category::Music {
            MediaKind::Audio
        } else {
            MediaKind::Video
        };
        let mut written = Vec::new();
        let mut errors = Vec::new();
        for dir in folders(files) {
            let Some(name) = dir.file_name().map(|n| n.to_string_lossy().into_owned()) else {
                continue;
            };
            let mut entries: Vec<String> = match self.fs.list_files(&dir, false) {
                Ok(list) => list
                    .iter()
                    .filter(|f| media_kind(f) == Some(wanted))
                    .filter_map(|f| f.file_name().map(|n| n.to_string_lossy().into_owned()))
                    .collect(),
                Err(e) => {
                    errors.push(format!("{}: {e}", dir.display()));
                    continue;
                }
            };
            entries.sort_by_key(|e| e.to_lowercase());
            let playlist = dir.join(format!("{name}.m3u"));
            let mut text = String::from("#EXTM3U\n");
            for entry in &entries {
                text.push_str(entry);
                text.push('\n');
            }
            let existed = self.fs.exists(&playlist);
            match self.fs.write_file(&playlist, text.as_bytes()) {
                Ok(()) if !existed => {
                    created.push(playlist.clone());
                    written.push(format!("{} ({} titles)", playlist.display(), entries.len()));
                }
                Ok(()) => {
                    written.push(format!("{} ({} titles)", playlist.display(), entries.len()))
                }
                Err(e) => errors.push(format!("{}: {e}", playlist.display())),
            }
        }
        if errors.is_empty() {
            Ok(written.join("; "))
        } else {
            Err(errors.join("; "))
        }
    }

    /// Artwork or NFO files for every series/movie (by TMDb id) among the renamed files.
    fn media_files(
        &self,
        step: MediaStep,
        category: Category,
        entries: &[(PathBuf, &Match)],
        details: &mut HashMap<(Category, u64), Option<MediaDetails>>,
        created: &mut Vec<PathBuf>,
    ) -> Result<String, String> {
        if category == Category::Music {
            return Ok("only for series and movies".into());
        }
        let provider = self
            .metadata
            .as_ref()
            .ok_or("needs a TMDb API key (Settings)")?;
        let mut by_id: BTreeMap<u64, Vec<&PathBuf>> = BTreeMap::new();
        let mut unmatched = 0;
        for (target, m) in entries {
            match m.id {
                Some(id) => by_id.entry(id).or_default().push(target),
                None => unmatched += 1,
            }
        }
        let mut written = Vec::new();
        let mut kept = 0;
        let mut errors = Vec::new();
        for (id, targets) in by_id {
            let found = match details.get(&(category, id)) {
                Some(found) => Ok(found.clone()),
                None => {
                    let found = if category == Category::Series {
                        provider.series_details(id)
                    } else {
                        provider.movie_details(id)
                    };
                    if let Ok(found) = &found {
                        details.insert((category, id), found.clone());
                    }
                    found
                }
            };
            let info = match found {
                Ok(Some(info)) => info,
                Ok(None) => {
                    errors.push(format!("TMDb {id}: not found"));
                    continue;
                }
                Err(e) => {
                    errors.push(format!("TMDb {id}: {e}"));
                    continue;
                }
            };
            let Some(first) = targets.first().and_then(|t| t.parent()) else {
                continue;
            };
            let folder = if category == Category::Series {
                series_folder(first)
            } else {
                first.to_path_buf()
            };
            let mut files: Vec<(PathBuf, Option<String>)> = Vec::new();
            match step {
                MediaStep::Artwork => {
                    for (name, url) in [("poster.jpg", &info.poster), ("fanart.jpg", &info.fanart)]
                    {
                        if let Some(url) = url {
                            files.push((folder.join(name), Some(url.clone())));
                        }
                    }
                }
                MediaStep::Nfo if category == Category::Series => {
                    files.push((folder.join("tvshow.nfo"), None));
                }
                MediaStep::Nfo => {
                    let videos = targets
                        .iter()
                        .filter(|t| media_kind(t) == Some(MediaKind::Video))
                        .map(|t| (t.with_extension("nfo"), None));
                    files.extend(videos);
                }
            }
            for (path, url) in files {
                if self.fs.exists(&path) {
                    kept += 1;
                    continue;
                }
                let bytes = match &url {
                    Some(url) => match provider.download(url) {
                        Ok(bytes) => bytes,
                        Err(e) => {
                            errors.push(format!("{}: {e}", path.display()));
                            continue;
                        }
                    },
                    None => nfo(category, &info).into_bytes(),
                };
                match self.fs.write_file(&path, &bytes) {
                    Ok(()) => {
                        written.push(path.display().to_string());
                        created.push(path);
                    }
                    Err(e) => errors.push(format!("{}: {e}", path.display())),
                }
            }
        }
        if !errors.is_empty() {
            return Err(errors.join("; "));
        }
        let mut parts = Vec::new();
        if !written.is_empty() {
            parts.push(written.join("; "));
        }
        if kept > 0 {
            parts.push(format!("{kept} existing file(s) kept"));
        }
        if unmatched > 0 {
            parts.push(format!("{unmatched} file(s) without a TMDb match"));
        }
        if parts.is_empty() {
            parts.push("nothing to do".into());
        }
        Ok(parts.join("; "))
    }

    /// Modification time = air date (episodes) or release date (movies).
    fn dates(&self, files: &[(PathBuf, Option<&str>)]) -> Result<String, String> {
        let mut set = 0;
        let mut unknown = 0;
        let mut errors = Vec::new();
        for (file, date) in files {
            let Some(time) = date.and_then(parse_date) else {
                unknown += 1;
                continue;
            };
            match self.fs.set_modified(file, time) {
                Ok(()) => set += 1,
                Err(e) => errors.push(format!("{}: {e}", file.display())),
            }
        }
        if !errors.is_empty() {
            return Err(errors.join("; "));
        }
        let mut message = format!("{set} file(s) dated");
        if unknown > 0 {
            message.push_str(&format!(", {unknown} without a known date"));
        }
        Ok(message)
    }

    /// Writes the values the user changed into the tags of songs (not for hard links: the
    /// original would change).
    fn write_tags(
        &self,
        executed: &[(&PlanItem, &ExecResult)],
        action: RenameAction,
    ) -> Option<PostReport> {
        let writer = self.tag_writer.as_ref()?;
        let songs: Vec<(&TagEdit, &PathBuf, &PathBuf)> = executed
            .iter()
            .filter_map(|(item, result)| match result {
                ExecResult::Done { source, target, .. } => {
                    Some((item.tags.as_ref()?, source, target))
                }
                _ => None,
            })
            .collect();
        if songs.is_empty() {
            return None;
        }
        let report = |ok, message: String, edited| PostReport {
            category: Category::Music,
            step: "tags".into(),
            ok,
            message,
            created: Vec::new(),
            edited,
        };
        if action == RenameAction::HardLink {
            return Some(report(
                false,
                "not written: a hard link shares its data with the original".into(),
                Vec::new(),
            ));
        }
        let (mut written, mut problems, mut edited) = (0, Vec::new(), Vec::new());
        for (tags, source, song) in songs {
            // A copied or unpacked song still has its original.
            let undoable =
                action == RenameAction::Move && crate::archive::archive_of(source).is_none();
            match writer.write_tags(song, tags, undoable) {
                Ok(original) => {
                    written += 1;
                    edited.extend(original.map(|o| (song.clone(), o)));
                }
                Err(e) => problems.push(format!("{}: {e}", song.display())),
            }
        }
        let mut message = format!("written into {written} file(s)");
        if !problems.is_empty() {
            message.push_str(&format!("; failed: {}", problems.join("; ")));
        }
        Some(report(problems.is_empty(), message, edited))
    }

    /// The photo edit for every renamed photo (not for hard links: the original would change).
    fn edit_photos(
        &self,
        executed: &[(&PlanItem, &ExecResult)],
        action: RenameAction,
    ) -> Option<PostReport> {
        let (editor, edit) = self.photo_edit.as_ref()?;
        if edit.is_empty() {
            return None;
        }
        let removes = edit.remove_location || edit.remove_private;
        // Videos and `.xmp` files have places too, but no tags; `.aae` files have neither.
        let has_metadata = |target: &Path| match photo_file(target) {
            Some(PhotoFile::Image) => true,
            Some(PhotoFile::Video) => removes,
            Some(PhotoFile::Sidecar) => {
                removes
                    && target
                        .extension()
                        .is_some_and(|e| e.eq_ignore_ascii_case("xmp"))
            }
            None => false,
        };
        let photos: Vec<(&PathBuf, &PathBuf)> = executed
            .iter()
            .filter(|(item, _)| item.category == Some(Category::Photo))
            .filter_map(|(_, result)| match result {
                ExecResult::Done { source, target, .. } => Some((source, target)),
                _ => None,
            })
            .filter(|(_, target)| has_metadata(target))
            .collect();
        if photos.is_empty() {
            return None;
        }
        let report = |ok, message: String, edited| PostReport {
            category: Category::Photo,
            step: "photo-metadata".into(),
            ok,
            message,
            created: Vec::new(),
            edited,
        };
        if action == RenameAction::HardLink {
            return Some(report(
                false,
                "metadata not changed: a hard link shares its data with the original".into(),
                Vec::new(),
            ));
        }
        let (mut changed, mut unsupported) = (0, 0);
        let (mut problems, mut edited) = (Vec::new(), Vec::new());
        for (source, photo) in photos {
            // A copied or unpacked photo still has its original.
            let undoable =
                action == RenameAction::Move && crate::archive::archive_of(source).is_none();
            match editor.edit(photo, edit, undoable) {
                Ok(done) => {
                    if done.supported {
                        changed += 1;
                    } else {
                        unsupported += 1;
                    }
                    edited.extend(done.original.map(|o| (photo.clone(), o)));
                    problems.extend(done.note.map(|n| format!("{}: {n}", photo.display())));
                }
                Err(e) => problems.push(format!("{}: {e}", photo.display())),
            }
        }
        let mut what = Vec::new();
        if !edit.tags.is_empty() {
            what.push(format!("tags {}", edit.tags.join(", ")));
        }
        if edit.remove_location {
            what.push("location removed".into());
        }
        if edit.remove_private {
            what.push("private data removed".into());
        }
        let mut message = format!("{changed} file(s): {}", what.join(", "));
        if unsupported > 0 {
            message.push_str(&format!(
                "; {unsupported} not changed (format not supported)"
            ));
        }
        if !problems.is_empty() {
            message.push_str(&format!("; failed: {}", problems.join("; ")));
        }
        Some(report(problems.is_empty(), message, edited))
    }

    /// `<folder>.url` with the TMDb page in every movie / series folder.
    fn urls(
        &self,
        category: Category,
        entries: &[(PathBuf, &Match)],
        created: &mut Vec<PathBuf>,
    ) -> Result<String, String> {
        let kind = match category {
            Category::Series => "tv",
            Category::Movie => "movie",
            Category::Music | Category::Photo => return Ok("only for series and movies".into()),
        };
        let mut links: BTreeMap<PathBuf, u64> = BTreeMap::new();
        let mut unmatched = 0;
        for (target, m) in entries {
            let (Some(id), Some(dir)) = (m.id, target.parent()) else {
                unmatched += 1;
                continue;
            };
            let folder = if category == Category::Series {
                series_folder(dir)
            } else {
                dir.to_path_buf()
            };
            links.entry(folder).or_insert(id);
        }
        let mut written = Vec::new();
        let mut kept = 0;
        let mut errors = Vec::new();
        for (folder, id) in links {
            let Some(name) = folder.file_name().map(|n| n.to_string_lossy().into_owned()) else {
                continue;
            };
            let path = folder.join(format!("{name}.url"));
            if self.fs.exists(&path) {
                kept += 1;
                continue;
            }
            let text =
                format!("[InternetShortcut]\r\nURL=https://www.themoviedb.org/{kind}/{id}\r\n");
            match self.fs.write_file(&path, text.as_bytes()) {
                Ok(()) => {
                    written.push(path.display().to_string());
                    created.push(path);
                }
                Err(e) => errors.push(format!("{}: {e}", path.display())),
            }
        }
        if !errors.is_empty() {
            return Err(errors.join("; "));
        }
        let mut parts = written;
        if kept > 0 {
            parts.push(format!("{kept} existing link(s) kept"));
        }
        if unmatched > 0 {
            parts.push(format!("{unmatched} file(s) without a TMDb match"));
        }
        if parts.is_empty() {
            parts.push("nothing to do".into());
        }
        Ok(parts.join("; "))
    }

    fn chmod<'f>(&self, files: impl Iterator<Item = &'f PathBuf>) -> Result<String, String> {
        let mut count = 0;
        let mut errors = Vec::new();
        for file in files {
            match self.fs.set_mode(file, self.file_mode) {
                Ok(()) => count += 1,
                Err(e) => errors.push(format!("{}: {e}", file.display())),
            }
        }
        if !errors.is_empty() {
            return Err(errors.join("; "));
        }
        let note = if cfg!(windows) {
            " (no effect on Windows)"
        } else {
            ""
        };
        Ok(format!("{count} file(s) set to {:o}{note}", self.file_mode))
    }

    /// Removes the old folders of moved files that are empty now, and their empty parents.
    /// Deletes archives all of whose media files were unpacked by a move.
    /// After `archive` was deleted: when it came out of another archive (see
    /// [`crate::archive::ArchiveFileSystem::unpack_nested`]) and its folder holds nothing else,
    /// that archive and the folder are deleted too.
    fn delete_outer(&self, archive: &Path) -> Option<String> {
        use crate::archive::{UNPACKED_MARKER, is_archive, unpack_folder, volumes};
        let folder = archive
            .ancestors()
            .skip(1)
            .find(|d| self.fs.exists(&d.join(UNPACKED_MARKER)))?;
        let marker = folder.join(UNPACKED_MARKER);
        let rest = self.fs.list_files(folder, true).ok()?;
        if rest.iter().any(|f| f != &marker) {
            return None;
        }
        let outer = self
            .fs
            .list_files(folder.parent()?, false)
            .ok()?
            .into_iter()
            .find(|f| is_archive(f) && unpack_folder(f) == folder)?;
        let all = volumes(self.fs.as_ref(), &outer);
        if all.iter().any(|v| self.fs.remove_file(v).is_err()) {
            return Some(format!("cannot delete {}", outer.display()));
        }
        let _ = self.fs.remove_file(&marker);
        for dir in archive.ancestors().skip(1) {
            let _ = self.fs.remove_dir(dir);
            if dir == folder {
                break;
            }
        }
        Some(format!(
            "deleted {} it was unpacked from ({} file(s)) and {}",
            outer.display(),
            all.len(),
            folder.display()
        ))
    }

    fn delete_unpacked(&self, executed: &[(&PlanItem, &ExecResult)]) -> Vec<PostReport> {
        // Archive → (category of an unpacked file, all media files unpacked).
        let mut archives: BTreeMap<PathBuf, (Option<Category>, bool)> = BTreeMap::new();
        for (item, result) in executed {
            let Some((archive, _)) = crate::archive::archive_of(&item.source) else {
                continue;
            };
            let entry = archives.entry(archive).or_insert((None, true));
            match result {
                ExecResult::Done { .. } => entry.0 = entry.0.or(item.category),
                _ if item.extra => {}
                _ => entry.1 = false,
            }
        }
        let mut reports = Vec::new();
        for (archive, (category, complete)) in archives {
            let Some(category) = category else {
                continue;
            };
            let name = archive.display();
            let (ok, message) = if !complete {
                (
                    true,
                    format!("kept {name}: not every file in it was unpacked"),
                )
            } else {
                let volumes = crate::archive::volumes(self.fs.as_ref(), &archive);
                let failed: Vec<String> = volumes
                    .iter()
                    .filter_map(|v| {
                        self.fs
                            .remove_file(v)
                            .err()
                            .map(|e| format!("{}: {e}", v.display()))
                    })
                    .collect();
                if failed.is_empty() {
                    let outer = self
                        .delete_outer(&archive)
                        .map(|m| format!("; {m}"))
                        .unwrap_or_default();
                    (
                        true,
                        format!("deleted {name} ({} file(s)){outer}", volumes.len()),
                    )
                } else {
                    (false, format!("cannot delete {}", failed.join("; ")))
                }
            };
            reports.push(PostReport {
                category,
                step: "archive".into(),
                ok,
                message,
                created: vec![],
                edited: Vec::new(),
            });
        }
        reports
    }

    fn prune(
        &self,
        action: RenameAction,
        sources: &[PathBuf],
        folders: &Folders<'_>,
    ) -> Result<String, String> {
        if action != RenameAction::Move {
            return Ok("only after moving".into());
        }
        let mut removed = Vec::new();
        for dir in self::folders(sources) {
            self.remove_empty(&dir, folders, &mut removed);
        }
        Ok(removed_message(0, &removed))
    }

    /// Deletes the clutter left in the old folders of moved files, then removes them when empty.
    fn clean(
        &self,
        action: RenameAction,
        sources: &[PathBuf],
        folders: &Folders<'_>,
    ) -> Result<String, String> {
        if action != RenameAction::Move {
            return Ok("only after moving".into());
        }
        let mut deleted = 0;
        let mut removed = Vec::new();
        let mut errors = Vec::new();
        for dir in self::folders(sources) {
            if !folders.removable(&dir) {
                continue;
            }
            let Ok(files) = self.fs.list_files(&dir, true) else {
                continue;
            };
            // Something worth keeping is still there: leave the folder alone.
            if files.iter().any(|f| !is_clutter(f, &dir)) {
                continue;
            }
            let mut emptied = BTreeSet::new();
            for file in &files {
                match self.fs.remove_file(file) {
                    Ok(()) => {
                        deleted += 1;
                        if let Some(parent) = file.parent() {
                            emptied.insert(parent.to_path_buf());
                        }
                    }
                    Err(e) => errors.push(format!("{}: {e}", file.display())),
                }
            }
            // Deepest folders first, so sub folders (Sample/) go before the release folder.
            for sub in emptied.iter().rev() {
                self.remove_empty(sub, folders, &mut removed);
            }
            self.remove_empty(&dir, folders, &mut removed);
        }
        if !errors.is_empty() {
            return Err(errors.join("; "));
        }
        Ok(removed_message(deleted, &removed))
    }

    /// Removes `dir` and its parents while they are empty and may be removed.
    fn remove_empty(&self, dir: &Path, folders: &Folders<'_>, removed: &mut Vec<PathBuf>) {
        let mut current = Some(dir);
        while let Some(dir) = current {
            if !folders.removable(dir) {
                break;
            }
            if self.fs.exists(dir) {
                if self.fs.remove_dir(dir).is_err() {
                    break;
                }
                removed.push(dir.to_path_buf());
            }
            current = dir.parent();
        }
    }

    /// Tells every media server about the new files, once per run (Kodi: video and music).
    fn refresh(
        &self,
        category: Category,
        refreshed: &mut HashSet<(usize, bool)>,
    ) -> Result<String, String> {
        if self.servers.is_empty() {
            return Err("no media server set up (Settings → Post-processing)".into());
        }
        let mut done = Vec::new();
        let mut errors = Vec::new();
        for (index, server) in self.servers.iter().enumerate() {
            if !refreshed.insert((index, category == Category::Music)) {
                done.push(format!("{} (already asked)", server.name()));
                continue;
            }
            match server.refresh(category) {
                Ok(()) => done.push(server.name()),
                Err(e) => errors.push(format!("{}: {e}", server.name())),
            }
        }
        if errors.is_empty() {
            Ok(format!("refreshed: {}", done.join(", ")))
        } else {
            Err(errors.join("; "))
        }
    }

    fn touch(&self, files: &[PathBuf]) -> Result<String, String> {
        let errors: Vec<String> = files
            .iter()
            .filter_map(|f| {
                self.fs
                    .touch(f)
                    .err()
                    .map(|e| format!("{}: {e}", f.display()))
            })
            .collect();
        if errors.is_empty() {
            Ok(format!("{} file(s) updated", files.len()))
        } else {
            Err(errors.join("; "))
        }
    }

    fn script(
        &self,
        name: &str,
        category: Category,
        action: RenameAction,
        files: &[PathBuf],
    ) -> Result<String, String> {
        let script = self
            .config
            .script(name)
            .ok_or_else(|| format!("unknown step '{name}'"))?;
        let runner = self
            .runner
            .as_ref()
            .ok_or("user scripts are not available here")?;
        let join = |paths: &mut dyn Iterator<Item = &Path>| {
            paths
                .map(|p| p.display().to_string())
                .collect::<Vec<_>>()
                .join("\n")
        };
        let env = [
            ("MEDIASORT_KIND", category.as_str().to_string()),
            ("MEDIASORT_ACTION", action.as_str().to_string()),
            (
                "MEDIASORT_FILES",
                join(&mut files.iter().map(PathBuf::as_path)),
            ),
            (
                "MEDIASORT_FOLDERS",
                join(&mut folders(files).iter().map(PathBuf::as_path)),
            ),
        ];
        runner
            .run(&script.command, &env)
            .map(|out| shorten(out.trim()))
            .map_err(|e| shorten(e.0.trim()))
    }
}

/// What `prune` and `clean` may remove.
struct Folders<'a> {
    /// Input and watch folders: kept, like everything above them.
    kept: &'a [PathBuf],
    /// Where files went: their folders stay.
    targets: &'a [PathBuf],
}

impl Folders<'_> {
    /// Only folders below an input or watch folder that hold no renamed file.
    fn removable(&self, dir: &Path) -> bool {
        let dir = comparable(dir);
        let below_kept = self.kept.iter().any(|k| {
            let k = comparable(k);
            dir.starts_with(&k) && dir != k
        });
        let holds_kept = self.kept.iter().any(|k| comparable(k).starts_with(&dir));
        let holds_target = self.targets.iter().any(|t| comparable(t).starts_with(&dir));
        below_kept && !holds_kept && !holds_target
    }
}

/// Paths compared the way the system does: case-insensitive with `\` on Windows.
fn comparable(path: &Path) -> PathBuf {
    if cfg!(windows) {
        PathBuf::from(path.to_string_lossy().to_lowercase().replace('/', "\\"))
    } else {
        path.to_path_buf()
    }
}

/// Files a release leaves behind that nobody needs once the media is gone.
const CLUTTER_EXTENSIONS: &[&str] = &[
    "nfo", "txt", "url", "lnk", "jpg", "jpeg", "png", "gif", "bmp", "webp", "htm", "html", "sfv",
    "md5", "sha1", "srr", "srs", "nzb", "par2", "log", "db", "ini", "exe", "torrent",
];
const CLUTTER_NAMES: &[&str] = &["thumbs.db", "desktop.ini", ".ds_store"];

/// Clutter, or a sample video (`sample` in its name or in a folder below the release folder).
fn is_clutter(file: &Path, release: &Path) -> bool {
    let name = file
        .file_name()
        .map(|n| n.to_string_lossy().to_lowercase())
        .unwrap_or_default();
    if CLUTTER_NAMES.contains(&name.as_str()) {
        return true;
    }
    if media_kind(file) == Some(MediaKind::Video) {
        let sample_word = |text: &str| {
            text.split(|c: char| !c.is_alphanumeric())
                .any(|w| w == "sample" || w == "samples")
        };
        let in_sample_folder = file
            .strip_prefix(release)
            .ok()
            .and_then(Path::parent)
            .is_some_and(|sub| {
                sub.iter()
                    .any(|c| sample_word(&c.to_string_lossy().to_lowercase()))
            });
        return sample_word(&name) || in_sample_folder;
    }
    extension(file).is_some_and(|e| CLUTTER_EXTENSIONS.contains(&e.as_str()))
}

fn removed_message(deleted: usize, removed: &[PathBuf]) -> String {
    let mut parts = Vec::new();
    if deleted > 0 {
        parts.push(format!("{deleted} file(s) deleted"));
    }
    if !removed.is_empty() {
        let list: Vec<String> = removed.iter().map(|d| d.display().to_string()).collect();
        parts.push(format!("removed {}", list.join(", ")));
    }
    if parts.is_empty() {
        "nothing to remove".into()
    } else {
        parts.join("; ")
    }
}

/// `YYYY-MM-DD` → noon UTC of that day (noon, so the day is right in every time zone).
fn parse_date(text: &str) -> Option<SystemTime> {
    let mut parts = text.trim().splitn(3, '-');
    let year: i64 = parts.next()?.parse().ok()?;
    let month: i64 = parts.next()?.parse().ok()?;
    let day: i64 = parts.next()?.get(..2)?.parse().ok()?;
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) || year < 1970 {
        return None;
    }
    // Days since 1970-01-01 (Howard Hinnant's days_from_civil).
    let y = if month <= 2 { year - 1 } else { year };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (month + 9) % 12;
    let doy = (153 * mp + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    let seconds = u64::try_from(days * 86_400 + 12 * 3600).ok()?;
    Some(UNIX_EPOCH + Duration::from_secs(seconds))
}

/// The series folder: the folder of an episode, or the one above when that is a season folder
/// (`Season 01`, `Staffel 1`, `S01`, `Specials`).
fn series_folder(episode_dir: &Path) -> PathBuf {
    let name = episode_dir
        .file_name()
        .map(|n| n.to_string_lossy().to_lowercase())
        .unwrap_or_default();
    let number = ["season", "staffel", "saison", "temporada", "stagione", "s"]
        .iter()
        .find_map(|prefix| name.strip_prefix(prefix))
        .map(|rest| rest.trim_start_matches([' ', '.', '_', '-']))
        .is_some_and(|rest| !rest.is_empty() && rest.chars().all(|c| c.is_ascii_digit()));
    match episode_dir.parent() {
        Some(parent) if number || name == "specials" => parent.to_path_buf(),
        _ => episode_dir.to_path_buf(),
    }
}

fn xml_escape(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

/// Kodi-style NFO (`<tvshow>` or `<movie>`), also read by Jellyfin and Emby.
fn nfo(category: Category, info: &MediaDetails) -> String {
    let root = if category == Category::Series {
        "tvshow"
    } else {
        "movie"
    };
    let mut out =
        format!("<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\n<{root}>\n");
    let mut tag = |name: &str, value: &str| {
        if !value.trim().is_empty() {
            out.push_str(&format!(
                "  <{name}>{}</{name}>\n",
                xml_escape(value.trim())
            ));
        }
    };
    tag("title", &info.title);
    tag("originaltitle", &info.original_title);
    tag(
        "year",
        &info.year.map(|y| y.to_string()).unwrap_or_default(),
    );
    tag("premiered", info.premiered.as_deref().unwrap_or_default());
    tag("plot", &info.plot);
    tag(
        "rating",
        &info.rating.map(|r| format!("{r:.1}")).unwrap_or_default(),
    );
    for genre in &info.genres {
        tag("genre", genre);
    }
    // Kodi's ratings: IMDb first (the default) when known, then TMDb.
    let ratings: Vec<(&str, f32, Option<u64>)> = [
        info.imdb_rating.map(|r| ("imdb", r, info.imdb_votes)),
        info.rating.map(|r| ("themoviedb", r, None)),
    ]
    .into_iter()
    .flatten()
    .collect();
    if !ratings.is_empty() {
        out.push_str("  <ratings>\n");
        for (i, (name, value, votes)) in ratings.iter().enumerate() {
            let default = if i == 0 { " default=\"true\"" } else { "" };
            let votes = votes
                .map(|v| format!("<votes>{v}</votes>"))
                .unwrap_or_default();
            out.push_str(&format!(
                "    <rating name=\"{name}\" max=\"10\"{default}><value>{value:.1}</value>{votes}</rating>\n"
            ));
        }
        out.push_str("  </ratings>\n");
    }
    let ids = [
        ("tmdb", info.ids.tmdb.map(|i| i.to_string())),
        ("imdb", info.ids.imdb.clone()),
        ("tvdb", info.ids.tvdb.map(|i| i.to_string())),
    ];
    let mut first = true;
    for (kind, id) in ids {
        if let Some(id) = id.filter(|i| !i.is_empty()) {
            let default = if first { " default=\"true\"" } else { "" };
            first = false;
            out.push_str(&format!(
                "  <uniqueid type=\"{kind}\"{default}>{}</uniqueid>\n",
                xml_escape(&id)
            ));
        }
    }
    out.push_str(&format!("</{root}>\n"));
    out
}

/// Distinct parent folders, sorted.
fn folders(files: &[PathBuf]) -> Vec<PathBuf> {
    files
        .iter()
        .filter_map(|f| f.parent().map(Path::to_path_buf))
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect()
}

fn shorten(text: &str) -> String {
    if text.chars().count() <= MAX_OUTPUT {
        return text.to_string();
    }
    let cut: String = text.chars().take(MAX_OUTPUT).collect();
    format!("{cut} …")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ports::PortError;
    use crate::rename::PlanOutcome;
    use crate::testing::{InMemoryFileSystem, RecordingRunner};
    use std::sync::Mutex;

    fn item(source: &str, target: &str, category: Option<Category>) -> (PlanItem, ExecResult) {
        (
            PlanItem {
                source: source.into(),
                outcome: PlanOutcome::Rename {
                    target: target.into(),
                    failures: vec![],
                    replaces: None,
                },
                warnings: vec![],
                extra: category.is_none(),
                category,
                matched: None,
                released: None,
                origin: None,
                tags: None,
            },
            ExecResult::Done {
                source: source.into(),
                target: target.into(),
                replaced: None,
            },
        )
    }

    fn config(music: &[&str], movie: &[&str], scripts: &[(&str, &str)]) -> PostConfig {
        PostConfig {
            series: vec![],
            movie: movie.iter().map(|s| s.to_string()).collect(),
            music: music.iter().map(|s| s.to_string()).collect(),
            photo: vec![],
            scripts: scripts
                .iter()
                .map(|(name, command)| UserScript {
                    name: name.to_string(),
                    command: command.to_string(),
                })
                .collect(),
        }
    }

    fn run(
        fs: &Arc<InMemoryFileSystem>,
        config: PostConfig,
        items: &[(PlanItem, ExecResult)],
        action: RenameAction,
    ) -> (Vec<PostReport>, Arc<RecordingRunner>) {
        let runner = Arc::new(RecordingRunner::default());
        let post = PostProcessor::new(fs.clone(), config).with_runner(runner.clone());
        let reports = post.run(items.iter().map(|(i, r)| (i, r)), action, &[]);
        (reports, runner)
    }

    #[test]
    fn playlist_lists_all_audio_files_of_each_target_folder() {
        let fs = Arc::new(InMemoryFileSystem::with_files(&[
            "/music/Queen/Opera/02 - b.flac",
            "/music/Queen/Opera/01 - A.mp3",
            "/music/Queen/Opera/10 - older run.mp3",
            "/music/Queen/Opera/cover.jpg",
            "/music/Queen/Opera/sub/x.mp3",
        ]));
        let items = [
            item(
                "/in/a.mp3",
                "/music/Queen/Opera/01 - A.mp3",
                Some(Category::Music),
            ),
            item(
                "/in/b.flac",
                "/music/Queen/Opera/02 - b.flac",
                Some(Category::Music),
            ),
            item("/in/cover.jpg", "/music/Queen/Opera/cover.jpg", None),
        ];
        let (reports, _) = run(
            &fs,
            config(&["playlist"], &[], &[]),
            &items,
            RenameAction::Copy,
        );
        assert_eq!(reports.len(), 1, "{reports:?}");
        assert!(reports[0].ok, "{reports:?}");
        assert_eq!(reports[0].category, Category::Music);
        assert!(
            reports[0].message.contains("Opera.m3u (3 titles)"),
            "{reports:?}"
        );
        assert_eq!(
            created_files(&reports),
            vec![PathBuf::from("/music/Queen/Opera/Opera.m3u")]
        );
        let (again, _) = run(
            &fs,
            config(&["playlist"], &[], &[]),
            &items,
            RenameAction::Copy,
        );
        assert!(
            again[0].created.is_empty(),
            "a replaced playlist is not new"
        );
        let contents = fs.contents.lock().unwrap();
        let text =
            String::from_utf8(contents[&PathBuf::from("/music/Queen/Opera/Opera.m3u")].clone())
                .unwrap();
        assert_eq!(
            text,
            "#EXTM3U\n01 - A.mp3\n02 - b.flac\n10 - older run.mp3\n"
        );
    }

    struct FakeTmdb;

    impl MetadataProvider for FakeTmdb {
        fn series_details(&self, id: u64) -> Result<Option<MediaDetails>, PortError> {
            Ok((id == 70523).then(|| MediaDetails {
                title: "Dark".into(),
                year: Some(2017),
                plot: "Kids & <secrets>".into(),
                genres: vec!["Drama".into(), "Mystery".into()],
                ids: mediasort_domain::ExternalIds {
                    tmdb: Some(70523),
                    tvdb: Some(334824),
                    imdb: Some("tt5753856".into()),
                    anidb: None,
                    ..Default::default()
                },
                poster: Some("https://img/poster".into()),
                fanart: None,
                rating: Some(8.4),
                imdb_rating: Some(8.7),
                imdb_votes: Some(512_345),
                ..Default::default()
            }))
        }
        fn movie_details(&self, id: u64) -> Result<Option<MediaDetails>, PortError> {
            Ok(Some(MediaDetails {
                title: format!("Movie {id}"),
                ids: mediasort_domain::ExternalIds {
                    tmdb: Some(id),
                    ..Default::default()
                },
                poster: Some("https://img/broken".into()),
                fanart: Some("https://img/fanart".into()),
                ..Default::default()
            }))
        }
        fn download(&self, url: &str) -> Result<Vec<u8>, PortError> {
            if url.ends_with("broken") {
                return Err(PortError("HTTP 404".into()));
            }
            Ok(format!("image {url}").into_bytes())
        }
    }

    fn matched(
        mut entry: (PlanItem, ExecResult),
        category: Category,
        id: Option<u64>,
    ) -> (PlanItem, ExecResult) {
        entry.0.matched = Some(Match {
            category,
            title: "x".into(),
            year: None,
            id,
            query: "x".into(),
            query_year: None,
            episode: None,
        });
        entry
    }

    struct FakeSubtitles {
        found: Vec<SubtitleCandidate>,
        searched: Mutex<Vec<SubtitleQuery>>,
        fail_download: bool,
    }

    impl SubtitleProvider for FakeSubtitles {
        fn search(&self, query: &SubtitleQuery) -> Result<Vec<SubtitleCandidate>, PortError> {
            self.searched.lock().unwrap().push(query.clone());
            Ok(if query.language == "de" {
                self.found.clone()
            } else {
                vec![]
            })
        }
        fn download(&self, file_id: u64) -> Result<Vec<u8>, PortError> {
            if self.fail_download {
                return Err(PortError("download limit reached".into()));
            }
            Ok(format!("1\nsubtitle {file_id}\n").into_bytes())
        }
    }

    fn candidate(file_id: u64, hash_match: bool, downloads: u64) -> SubtitleCandidate {
        SubtitleCandidate {
            file_id,
            release: format!("release {file_id}"),
            hash_match,
            downloads,
            hearing_impaired: false,
            machine_translated: false,
        }
    }

    #[test]
    fn subtitles_are_saved_next_to_the_video_unless_there_is_one() {
        let fs = Arc::new(InMemoryFileSystem::with_files(&[
            "/in/Dark.S01E01.mkv",
            "/in/Dark.S01E02.mkv",
            "/tv/Dark/Dark S01E02.ger.srt",
        ]));
        let provider = Arc::new(FakeSubtitles {
            found: vec![
                candidate(1, false, 900),
                candidate(2, true, 10),
                SubtitleCandidate {
                    machine_translated: true,
                    ..candidate(3, true, 5000)
                },
            ],
            searched: Mutex::new(vec![]),
            fail_download: false,
        });
        let config = PostConfig {
            series: vec!["subtitles".into()],
            ..Default::default()
        };
        let post = PostProcessor::new(fs.clone(), config).with_subtitles(
            provider.clone(),
            vec!["de".into(), "en".into()],
            false,
        );
        let matched = |episode| Match {
            category: Category::Series,
            title: "Dark".into(),
            year: None,
            id: Some(70523),
            query: "Dark".into(),
            query_year: None,
            episode: Some((1, episode)),
        };
        let items: Vec<(PlanItem, ExecResult)> = [1, 2]
            .into_iter()
            .map(|e| {
                let source = PathBuf::from(format!("/in/Dark.S01E0{e}.mkv"));
                let target = PathBuf::from(format!("/tv/Dark/Dark S01E0{e}.mkv"));
                fs.set_size(target.to_str().unwrap(), 1);
                let mut item = item(
                    source.to_str().unwrap(),
                    target.to_str().unwrap(),
                    Some(Category::Series),
                );
                item.0.matched = Some(matched(e));
                item
            })
            .collect();
        let reports = post.run(items.iter().map(|(i, r)| (i, r)), RenameAction::Move, &[]);
        assert!(reports[0].ok, "{reports:?}");
        let saved = fs
            .contents
            .lock()
            .unwrap()
            .get(Path::new("/tv/Dark/Dark S01E01.de.srt"))
            .cloned();
        assert_eq!(
            saved,
            Some(b"1\nsubtitle 2\n".to_vec()),
            "made for this file beats more downloads"
        );
        assert_eq!(
            reports[0].created,
            [PathBuf::from("/tv/Dark/Dark S01E01.de.srt")]
        );
        assert!(
            reports[0].message.contains("made for this file"),
            "{}",
            reports[0].message
        );
        assert!(
            reports[0]
                .message
                .contains("none found for Dark S01E01.mkv (en), Dark S01E02.mkv (en)"),
            "{}",
            reports[0].message
        );
        let searched = provider.searched.lock().unwrap();
        assert_eq!(searched.len(), 3, "S01E02 already has German subtitles");
        assert_eq!(searched[0].tmdb_id, Some(70523));
        assert_eq!(searched[0].episode, Some((1, 1)));

        let failing = Arc::new(FakeSubtitles {
            found: vec![candidate(1, false, 1)],
            searched: Mutex::new(vec![]),
            fail_download: true,
        });
        let config = PostConfig {
            series: vec!["subtitles".into()],
            ..Default::default()
        };
        let post = PostProcessor::new(fs.clone(), config.clone()).with_subtitles(
            failing.clone(),
            vec!["de".into()],
            false,
        );
        fs.remove("/tv/Dark/Dark S01E01.de.srt");
        let reports = post.run(items.iter().map(|(i, r)| (i, r)), RenameAction::Move, &[]);
        assert!(!reports[0].ok);
        assert!(reports[0].message.contains("download limit reached"));
        assert_eq!(
            failing.searched.lock().unwrap().len(),
            1,
            "stops after the first failure"
        );

        let without = PostProcessor::new(fs.clone(), config);
        let reports = without.run(items.iter().map(|(i, r)| (i, r)), RenameAction::Move, &[]);
        assert!(!reports[0].ok && reports[0].message.contains("API key"));
    }

    #[test]
    fn artwork_and_nfo_go_to_the_series_folder_and_existing_files_are_kept() {
        let fs = Arc::new(InMemoryFileSystem::with_files(&[
            "/tv/Dark/Season 01/Dark - S01E01.mkv",
            "/tv/Dark/Season 01/Dark - S01E02.mkv",
            "/tv/Dark/fanart.jpg",
        ]));
        let series = |n: u32, id| {
            matched(
                item(
                    &format!("/in/{n}.mkv"),
                    &format!("/tv/Dark/Season 01/Dark - S01E0{n}.mkv"),
                    Some(Category::Series),
                ),
                Category::Series,
                id,
            )
        };
        let items = [
            series(1, Some(70523)),
            series(2, Some(70523)),
            series(3, None),
        ];
        let mut config = config(&[], &[], &[]);
        config.series = vec!["artwork".into(), "nfo".into()];
        let post = PostProcessor::new(fs.clone(), config.clone()).with_metadata(Arc::new(FakeTmdb));
        let reports = post.run(items.iter().map(|(i, r)| (i, r)), RenameAction::Move, &[]);
        assert!(reports.iter().all(|r| r.ok), "{reports:?}");
        assert_eq!(
            created_files(&reports),
            vec![
                PathBuf::from("/tv/Dark/poster.jpg"),
                PathBuf::from("/tv/Dark/tvshow.nfo")
            ]
        );
        assert!(
            reports[1]
                .message
                .contains("1 file(s) without a TMDb match"),
            "{reports:?}"
        );
        let contents = fs.contents.lock().unwrap();
        assert_eq!(
            contents[&PathBuf::from("/tv/Dark/poster.jpg")],
            b"image https://img/poster"
        );
        let nfo =
            String::from_utf8(contents[&PathBuf::from("/tv/Dark/tvshow.nfo")].clone()).unwrap();
        assert!(
            nfo.contains("<tvshow>\n  <title>Dark</title>\n  <year>2017</year>\n"),
            "{nfo}"
        );
        assert!(
            nfo.contains("<plot>Kids &amp; &lt;secrets&gt;</plot>"),
            "{nfo}"
        );
        assert!(nfo.contains("<genre>Mystery</genre>"), "{nfo}");
        assert!(
            nfo.contains(
                "  <ratings>\n    <rating name=\"imdb\" max=\"10\" default=\"true\"><value>8.7</value><votes>512345</votes></rating>\n    <rating name=\"themoviedb\" max=\"10\"><value>8.4</value></rating>\n  </ratings>\n"
            ),
            "{nfo}"
        );
        assert!(
            nfo.contains("<uniqueid type=\"tmdb\" default=\"true\">70523</uniqueid>"),
            "{nfo}"
        );
        assert!(
            nfo.contains("<uniqueid type=\"tvdb\">334824</uniqueid>"),
            "{nfo}"
        );
        drop(contents);

        let again = post.run(items.iter().map(|(i, r)| (i, r)), RenameAction::Move, &[]);
        assert!(created_files(&again).is_empty());
        assert!(
            again[0].message.contains("1 existing file(s) kept"),
            "{again:?}"
        );

        let offline = PostProcessor::new(fs.clone(), config);
        let reports = offline.run(items.iter().map(|(i, r)| (i, r)), RenameAction::Move, &[]);
        assert!(!reports[0].ok && reports[0].message.contains("TMDb API key"));
    }

    #[test]
    fn movie_nfo_sits_next_to_each_video_and_download_errors_are_reported() {
        let fs = Arc::new(InMemoryFileSystem::with_files(&[
            "/movies/M (2000)/M (2000) CD1.mkv",
            "/movies/M (2000)/M (2000) CD1.en.srt",
        ]));
        let movie = |name: &str| {
            matched(
                item(
                    "/in/x",
                    &format!("/movies/M (2000)/{name}"),
                    Some(Category::Movie),
                ),
                Category::Movie,
                Some(7),
            )
        };
        let items = [movie("M (2000) CD1.mkv"), movie("M (2000) CD1.en.srt")];
        let post = PostProcessor::new(fs.clone(), config(&[], &["nfo", "artwork"], &[]))
            .with_metadata(Arc::new(FakeTmdb));
        let reports = post.run(items.iter().map(|(i, r)| (i, r)), RenameAction::Copy, &[]);
        assert!(reports[0].ok, "{reports:?}");
        assert_eq!(
            reports[0].created,
            vec![PathBuf::from("/movies/M (2000)/M (2000) CD1.nfo")]
        );
        assert!(!reports[1].ok, "poster failed: {reports:?}");
        assert!(
            reports[1].message.contains("poster.jpg: HTTP 404"),
            "{reports:?}"
        );
        assert_eq!(
            reports[1].created,
            vec![PathBuf::from("/movies/M (2000)/fanart.jpg")]
        );
    }

    #[test]
    fn season_folders_are_recognized() {
        for dir in [
            "/tv/X/Season 1",
            "/tv/X/staffel_02",
            "/tv/X/S01",
            "/tv/X/Specials",
        ] {
            assert_eq!(
                series_folder(Path::new(dir)),
                PathBuf::from("/tv/X"),
                "{dir}"
            );
        }
        for dir in ["/tv/X", "/tv/Seasons", "/tv/X/Season"] {
            assert_eq!(series_folder(Path::new(dir)), PathBuf::from(dir), "{dir}");
        }
    }

    #[test]
    fn steps_follow_the_category_and_never_run_in_test_mode() {
        let fs = Arc::new(InMemoryFileSystem::with_files(&[
            "/movies/Dune (2024)/Dune (2024).mkv",
        ]));
        let items = [item(
            "/in/dune.mkv",
            "/movies/Dune (2024)/Dune (2024).mkv",
            Some(Category::Movie),
        )];
        let cfg = config(&["playlist"], &["touch", "playlist"], &[]);
        let (reports, _) = run(&fs, cfg.clone(), &items, RenameAction::Test);
        assert!(reports.is_empty());
        let (reports, _) = run(&fs, cfg, &items, RenameAction::Move);
        let steps: Vec<_> = reports.iter().map(|r| r.step.as_str()).collect();
        assert_eq!(steps, ["touch", "playlist"]);
        assert!(reports.iter().all(|r| r.ok), "{reports:?}");
        assert_eq!(
            *fs.touched.lock().unwrap(),
            vec![PathBuf::from("/movies/Dune (2024)/Dune (2024).mkv")]
        );
        let contents = fs.contents.lock().unwrap();
        assert_eq!(
            contents[&PathBuf::from("/movies/Dune (2024)/Dune (2024).m3u")],
            b"#EXTM3U\nDune (2024).mkv\n"
        );
    }

    #[test]
    fn scripts_get_the_files_in_the_environment() {
        let fs = Arc::new(InMemoryFileSystem::default());
        let items = [
            item("/in/a.mp3", "/m/A/1.mp3", Some(Category::Music)),
            item("/in/b.mp3", "/m/B/2.mp3", Some(Category::Music)),
            (
                PlanItem {
                    source: "/in/c.mp3".into(),
                    outcome: PlanOutcome::Skip(crate::rename::SkipReason::NoTags),
                    warnings: vec![],
                    extra: false,
                    category: None,
                    matched: None,
                    released: None,
                    origin: None,
                    tags: None,
                },
                ExecResult::Skipped {
                    source: "/in/c.mp3".into(),
                    reason: "no tags".into(),
                },
            ),
        ];
        let cfg = config(
            &["Refresh", "Broken"],
            &[],
            &[("Refresh", "echo refresh"), ("Broken", "fail now")],
        );
        let (reports, runner) = run(&fs, cfg, &items, RenameAction::Copy);
        assert_eq!(reports.len(), 2);
        assert!(reports[0].ok);
        assert_eq!(reports[0].message, "ran");
        assert!(!reports[1].ok);
        assert_eq!(reports[1].message, "exit code 1: boom");
        let runs = runner.runs.lock().unwrap();
        assert_eq!(runs[0].0, "echo refresh");
        let env: BTreeMap<_, _> = runs[0].1.iter().cloned().collect();
        assert_eq!(env["MEDIASORT_KIND"], "music");
        assert_eq!(env["MEDIASORT_ACTION"], "copy");

        assert_eq!(env["MEDIASORT_FILES"].lines().count(), 2);
        assert_eq!(env["MEDIASORT_FOLDERS"].lines().count(), 2);
        assert!(env["MEDIASORT_FILES"].contains("1.mp3"));
    }

    #[test]
    fn scripts_need_a_runner_and_must_exist() {
        let fs = Arc::new(InMemoryFileSystem::default());
        let items = [item("/in/a.mp3", "/m/A/1.mp3", Some(Category::Music))];
        let post = PostProcessor::new(
            fs.clone(),
            config(&["Mine", "Gone"], &[], &[("Mine", "echo")]),
        );
        let reports = post.run(items.iter().map(|(i, r)| (i, r)), RenameAction::Move, &[]);
        assert_eq!(reports[0].message, "user scripts are not available here");
        assert_eq!(reports[1].message, "unknown step 'Gone'");
        assert!(reports.iter().all(|r| !r.ok));
    }

    #[test]
    fn validate_checks_names_and_steps() {
        assert!(
            config(&["playlist", "A"], &["touch"], &[("A", "x")])
                .validate()
                .is_ok()
        );
        let err = |c: PostConfig| c.validate().unwrap_err();
        assert_eq!(err(config(&[], &[], &[("", "x")])), "a script needs a name");
        assert!(err(config(&[], &[], &[(" A", "x")])).contains("spaces"));
        assert!(err(config(&[], &[], &[("Playlist", "x")])).contains("built-in"));
        assert!(err(config(&[], &[], &[("A", "x"), ("a", "y")])).contains("two scripts"));
        assert!(err(config(&[], &[], &[("A", " ")])).contains("empty"));
        assert_eq!(
            err(config(&[], &["B"], &[])),
            "movie post-processing: unknown step 'B'"
        );
    }

    #[test]
    fn long_output_is_shortened() {
        let long = "x".repeat(MAX_OUTPUT + 10);
        assert!(shorten(&long).ends_with(" …"));
        assert_eq!(shorten("short"), "short");
    }

    fn only(category: Category, steps: &[&str]) -> PostConfig {
        let steps: Vec<String> = steps.iter().map(|s| s.to_string()).collect();
        let mut config = PostConfig::default();
        match category {
            Category::Series => config.series = steps,
            Category::Movie => config.movie = steps,
            Category::Music => config.music = steps,
            Category::Photo => config.photo = steps,
        }
        config
    }

    fn run_kept(
        post: &PostProcessor,
        items: &[(PlanItem, ExecResult)],
        action: RenameAction,
        kept: &[&str],
    ) -> Vec<PostReport> {
        let kept: Vec<PathBuf> = kept.iter().map(PathBuf::from).collect();
        post.run(items.iter().map(|(i, r)| (i, r)), action, &kept)
    }

    #[test]
    fn dates_parse_to_noon_utc() {
        let secs = |d: &str| parse_date(d).map(|t| t.duration_since(UNIX_EPOCH).unwrap().as_secs());
        assert_eq!(secs("1970-01-01"), Some(12 * 3600));
        assert_eq!(secs("2017-12-01"), Some(1_512_129_600));
        assert_eq!(secs("2000-02-29"), Some(951_825_600));
        assert_eq!(secs("2017-12-01T10:00:00"), Some(1_512_129_600));
        assert_eq!(secs("2017-13-01"), None);
        assert_eq!(secs("1960-01-01"), None);
        assert_eq!(secs("soon"), None);
    }

    #[test]
    fn date_sets_the_air_date_as_modification_time() {
        let fs = Arc::new(InMemoryFileSystem::with_files(&["/tv/a.mkv", "/tv/b.mkv"]));
        let mut a = item("/in/a.mkv", "/tv/a.mkv", Some(Category::Series));
        a.0.released = Some("2017-12-01".into());
        let b = item("/in/b.mkv", "/tv/b.mkv", Some(Category::Series));
        let post = PostProcessor::new(fs.clone(), only(Category::Series, &["date"]));
        let reports = run_kept(&post, &[a, b], RenameAction::Move, &[]);
        assert!(reports[0].ok);
        assert_eq!(
            reports[0].message,
            "1 file(s) dated, 1 without a known date"
        );
        assert_eq!(
            fs.stat(Path::new("/tv/a.mkv")).unwrap().modified,
            parse_date("2017-12-01")
        );
        assert_eq!(fs.stat(Path::new("/tv/b.mkv")).unwrap().modified, None);
    }

    #[test]
    fn url_links_to_tmdb_once_per_folder_and_keeps_existing_links() {
        let fs = Arc::new(InMemoryFileSystem::with_files(&[
            "/tv/Dark/Season 01/e1.mkv",
            "/tv/Dark/Season 02/e2.mkv",
            "/movies/Old (1990)/Old (1990).url",
        ]));
        let items = [
            matched(
                item(
                    "/in/e1.mkv",
                    "/tv/Dark/Season 01/e1.mkv",
                    Some(Category::Series),
                ),
                Category::Series,
                Some(70523),
            ),
            matched(
                item(
                    "/in/e2.mkv",
                    "/tv/Dark/Season 02/e2.mkv",
                    Some(Category::Series),
                ),
                Category::Series,
                Some(70523),
            ),
            matched(
                item(
                    "/in/m.mkv",
                    "/movies/Matrix (1999)/m.mkv",
                    Some(Category::Movie),
                ),
                Category::Movie,
                Some(603),
            ),
            matched(
                item(
                    "/in/o.mkv",
                    "/movies/Old (1990)/o.mkv",
                    Some(Category::Movie),
                ),
                Category::Movie,
                Some(1),
            ),
            matched(
                item("/in/x.mkv", "/movies/X/x.mkv", Some(Category::Movie)),
                Category::Movie,
                None,
            ),
        ];
        let mut config = only(Category::Series, &["url"]);
        config.movie = vec!["url".into()];
        let post = PostProcessor::new(fs.clone(), config);
        let reports = run_kept(&post, &items, RenameAction::Copy, &[]);
        let contents = fs.contents.lock().unwrap();
        assert_eq!(
            contents[Path::new("/tv/Dark/Dark.url")],
            b"[InternetShortcut]\r\nURL=https://www.themoviedb.org/tv/70523\r\n"
        );
        assert_eq!(
            contents[Path::new("/movies/Matrix (1999)/Matrix (1999).url")],
            b"[InternetShortcut]\r\nURL=https://www.themoviedb.org/movie/603\r\n"
        );
        assert!(!contents.contains_key(Path::new("/movies/Old (1990)/Old (1990).url")));
        let movie = reports
            .iter()
            .find(|r| r.category == Category::Movie)
            .unwrap();
        assert!(
            movie.message.contains("1 existing link(s) kept"),
            "{}",
            movie.message
        );
        assert!(movie.message.contains("1 file(s) without a TMDb match"));
        assert_eq!(
            created_files(&reports),
            vec![
                PathBuf::from("/tv/Dark/Dark.url"),
                PathBuf::from("/movies/Matrix (1999)/Matrix (1999).url"),
            ]
        );
    }

    #[test]
    fn chmod_sets_the_mode_of_new_and_created_files() {
        let fs = Arc::new(InMemoryFileSystem::with_files(&["/music/A/01.mp3"]));
        let items = [item("/in/01.mp3", "/music/A/01.mp3", Some(Category::Music))];
        let post = PostProcessor::new(fs.clone(), only(Category::Music, &["playlist", "chmod"]))
            .with_file_mode(0o660);
        let reports = run_kept(&post, &items, RenameAction::Move, &[]);
        assert!(reports[1].ok, "{}", reports[1].message);
        assert!(reports[1].message.starts_with("2 file(s) set to 660"));
        let modes = fs.modes.lock().unwrap();
        assert_eq!(modes[Path::new("/music/A/01.mp3")], 0o660);
        assert_eq!(modes[Path::new("/music/A/A.m3u")], 0o660);
    }

    #[test]
    fn archives_are_deleted_after_moving_when_every_media_file_was_unpacked() {
        let fs = Arc::new(InMemoryFileSystem::with_files(&[
            "/dl/Show/Show.part1.rar",
            "/dl/Show/Show.part2.rar",
            "/dl/Show/Show.nfo",
            "/dl/Half.zip",
            "/dl/Other.7z",
        ]));
        fs.create_dir_all(Path::new("/dl/Show")).unwrap();
        let skipped = |source: &str| {
            let (mut item, _) = item(source, "/x", Some(Category::Series));
            item.outcome = PlanOutcome::Skip(crate::rename::SkipReason::NotRecognized);
            let result = ExecResult::Skipped {
                source: source.into(),
                reason: "not recognized".into(),
            };
            (item, result)
        };
        let items = [
            item(
                "/dl/Show/Show.part1.rar/e1.mkv",
                "/tv/e1.mkv",
                Some(Category::Series),
            ),
            item(
                "/dl/Show/Show.part1.rar/e2.mkv",
                "/tv/e2.mkv",
                Some(Category::Series),
            ),
            item("/dl/Half.zip/a.mkv", "/tv/a.mkv", Some(Category::Series)),
            skipped("/dl/Half.zip/sample.mkv"),
            skipped("/dl/Other.7z/x.mkv"),
        ];
        let post = PostProcessor::new(fs.clone(), only(Category::Series, &["prune"]))
            .with_archive_deletion(true);
        let copy = run_kept(&post, &items, RenameAction::Copy, &["/dl"]);
        assert!(
            copy.iter().all(|r| r.step != "archive"),
            "only after moving"
        );

        let reports = run_kept(&post, &items, RenameAction::Move, &["/dl"]);
        let archive: Vec<&str> = reports
            .iter()
            .filter(|r| r.step == "archive")
            .map(|r| r.message.as_str())
            .collect();
        assert_eq!(
            archive,
            [
                "kept /dl/Half.zip: not every file in it was unpacked",
                "deleted /dl/Show/Show.part1.rar (2 file(s))"
            ]
        );
        assert_eq!(
            fs.files(),
            ["/dl/Half.zip", "/dl/Other.7z", "/dl/Show/Show.nfo"]
                .map(PathBuf::from)
                .to_vec()
        );
        // Prune looked at the archive's folder, not into the archive.
        let prune = reports.iter().find(|r| r.step == "prune").unwrap();
        assert_eq!(prune.message, "nothing to remove");

        let off = PostProcessor::new(fs.clone(), only(Category::Series, &[]));
        assert!(run_kept(&off, &items, RenameAction::Move, &["/dl"]).is_empty());
    }

    #[test]
    fn archives_unpacked_from_another_archive_take_it_along() {
        let fs = Arc::new(InMemoryFileSystem::with_files(&[
            "/dl/Film.tar",
            "/dl/Film/.mediasort-unpacked",
            "/dl/Film/Film/film.rar",
            "/dl/Film/Film/film.r00",
            "/dl/Keep.tar",
            "/dl/Keep/.mediasort-unpacked",
            "/dl/Keep/keep.rar",
            "/dl/Keep/other.rar",
        ]));
        let items = [
            item(
                "/dl/Film/Film/film.rar/film.mkv",
                "/movies/film.mkv",
                Some(Category::Movie),
            ),
            item(
                "/dl/Keep/keep.rar/keep.mkv",
                "/movies/keep.mkv",
                Some(Category::Movie),
            ),
        ];
        let post =
            PostProcessor::new(fs.clone(), only(Category::Movie, &[])).with_archive_deletion(true);
        let reports = run_kept(&post, &items, RenameAction::Move, &["/dl"]);
        let messages: Vec<&str> = reports.iter().map(|r| r.message.as_str()).collect();
        assert_eq!(
            messages,
            [
                "deleted /dl/Film/Film/film.rar (2 file(s)); deleted /dl/Film.tar it was unpacked from (1 file(s)) and /dl/Film",
                "deleted /dl/Keep/keep.rar (1 file(s))"
            ]
        );
        assert_eq!(
            fs.files(),
            [
                "/dl/Keep/.mediasort-unpacked",
                "/dl/Keep/other.rar",
                "/dl/Keep.tar"
            ]
            .map(PathBuf::from)
            .to_vec(),
            "another archive in the folder keeps the tar"
        );
    }

    #[test]
    fn prune_removes_empty_source_folders_below_the_input_folder_only() {
        let fs = Arc::new(InMemoryFileSystem::with_files(&[
            "/movies/Matrix (1999)/Matrix.mkv",
            "/dl/Other.Release/other.mkv",
        ]));
        for dir in [
            "/dl",
            "/dl/Matrix.1999",
            "/dl/Matrix.1999/Subs",
            "/dl/Other.Release",
        ] {
            fs.create_dir_all(Path::new(dir)).unwrap();
        }
        let items = [
            item(
                "/dl/Matrix.1999/Subs/matrix.mkv",
                "/movies/Matrix (1999)/Matrix.mkv",
                Some(Category::Movie),
            ),
            item(
                "/dl/Other.Release/x.mkv",
                "/movies/X/x.mkv",
                Some(Category::Movie),
            ),
        ];
        let post = PostProcessor::new(fs.clone(), only(Category::Movie, &["prune"]));
        let copy = run_kept(&post, &items, RenameAction::Copy, &["/dl"]);
        assert_eq!(copy[0].message, "only after moving");
        let reports = run_kept(&post, &items, RenameAction::Move, &["/dl"]);
        assert!(reports[0].ok);
        assert_eq!(
            reports[0].message,
            "removed /dl/Matrix.1999/Subs, /dl/Matrix.1999"
        );
        assert!(!fs.is_dir(Path::new("/dl/Matrix.1999")));
        assert!(fs.is_dir(Path::new("/dl")), "the input folder stays");
        assert!(fs.is_dir(Path::new("/dl/Other.Release")), "not empty");
    }

    #[test]
    fn prune_without_kept_folders_removes_nothing() {
        let fs = Arc::new(InMemoryFileSystem::default());
        fs.create_dir_all(Path::new("/dl/Release")).unwrap();
        let items = [item(
            "/dl/Release/a.mkv",
            "/movies/a.mkv",
            Some(Category::Movie),
        )];
        let post = PostProcessor::new(fs.clone(), only(Category::Movie, &["prune"]));
        let reports = run_kept(&post, &items, RenameAction::Move, &[]);
        assert_eq!(reports[0].message, "nothing to remove");
        assert!(fs.is_dir(Path::new("/dl/Release")));
    }

    #[test]
    fn prune_keeps_folders_that_received_files() {
        let fs = Arc::new(InMemoryFileSystem::default());
        fs.create_dir_all(Path::new("/media/in/Show")).unwrap();
        // Renamed in place: the target lies below the source folder.
        let items = [item(
            "/media/in/Show/a.mkv",
            "/media/in/Show/Season 01/a.mkv",
            Some(Category::Series),
        )];
        let post = PostProcessor::new(fs.clone(), only(Category::Series, &["prune"]));
        let reports = run_kept(&post, &items, RenameAction::Move, &["/media/in"]);
        assert_eq!(reports[0].message, "nothing to remove");
    }

    #[test]
    fn clean_deletes_clutter_and_samples_then_the_folder() {
        let fs = Arc::new(InMemoryFileSystem::with_files(&[
            "/dl/Matrix.1999/matrix.nfo",
            "/dl/Matrix.1999/Thumbs.db",
            "/dl/Matrix.1999/Sample/matrix-sample.mkv",
            "/dl/Matrix.1999/Proof/cover.JPG",
            "/dl/Keep.Me/keep.nfo",
            "/dl/Keep.Me/notes.pdf",
            "/dl/Subs.Left/movie.srt",
            "/dl/loose.nfo",
        ]));
        let items = [
            item(
                "/dl/Matrix.1999/matrix.mkv",
                "/movies/M/m.mkv",
                Some(Category::Movie),
            ),
            item(
                "/dl/Keep.Me/k.mkv",
                "/movies/K/k.mkv",
                Some(Category::Movie),
            ),
            item(
                "/dl/Subs.Left/s.mkv",
                "/movies/S/s.mkv",
                Some(Category::Movie),
            ),
            item("/dl/loose.mkv", "/movies/L/l.mkv", Some(Category::Movie)),
        ];
        let post = PostProcessor::new(fs.clone(), only(Category::Movie, &["clean"]));
        let reports = run_kept(&post, &items, RenameAction::Move, &["/dl"]);
        assert!(reports[0].ok, "{}", reports[0].message);
        assert!(
            reports[0].message.starts_with("4 file(s) deleted"),
            "{}",
            reports[0].message
        );
        let left = fs.files();
        assert!(!left.iter().any(|f| f.starts_with("/dl/Matrix.1999")));
        assert!(!fs.is_dir(Path::new("/dl/Matrix.1999")));
        // A folder with something else in it, subtitles and files in the input folder stay.
        assert!(left.contains(&PathBuf::from("/dl/Keep.Me/keep.nfo")));
        assert!(left.contains(&PathBuf::from("/dl/Subs.Left/movie.srt")));
        assert!(left.contains(&PathBuf::from("/dl/loose.nfo")));
    }

    #[test]
    fn clutter_and_samples() {
        let release = Path::new("/dl/R");
        assert!(is_clutter(Path::new("/dl/R/r.sfv"), release));
        assert!(is_clutter(Path::new("/dl/R/.DS_Store"), release));
        assert!(is_clutter(Path::new("/dl/R/r-sample.mkv"), release));
        assert!(is_clutter(Path::new("/dl/R/Samples/r.mkv"), release));
        assert!(!is_clutter(Path::new("/dl/R/r.mkv"), release));
        assert!(!is_clutter(Path::new("/dl/R/Sampler.Show.mkv"), release));
        assert!(!is_clutter(Path::new("/dl/R/r.srt"), release));
        assert!(!is_clutter(Path::new("/dl/R/r.flac"), release));
        assert!(!is_clutter(Path::new("/dl/R/r.rar"), release));
    }

    use crate::ports::PhotoEdited;

    #[derive(Default)]
    struct RecordingEditor(std::sync::Mutex<Vec<PathBuf>>);

    impl PhotoEditor for RecordingEditor {
        fn edit(
            &self,
            path: &Path,
            _: &PhotoEdit,
            undoable: bool,
        ) -> Result<PhotoEdited, crate::ports::PortError> {
            self.0.lock().unwrap().push(path.to_path_buf());
            Ok(PhotoEdited {
                supported: !path.to_string_lossy().ends_with(".cr2"),
                original: (undoable && path.ends_with("a.jpg")).then(|| "/keep/a".into()),
                note: path.ends_with("gopro.mp4").then(|| "positions stay".into()),
            })
        }
        fn restore(&self, _: &Path, _: &Path) -> Result<(), crate::ports::PortError> {
            unreachable!()
        }
    }

    #[test]
    fn renamed_photos_get_their_metadata_changed() {
        let fs = Arc::new(InMemoryFileSystem::default());
        let items = [
            item("/in/a.jpg", "/fotos/a.jpg", Some(Category::Photo)),
            item("/in/a.mov", "/fotos/a.mov", Some(Category::Photo)),
            item("/in/a.xmp", "/fotos/a.xmp", Some(Category::Photo)),
            item("/in/a.aae", "/fotos/a.aae", Some(Category::Photo)),
            item("/in/b.cr2", "/fotos/b.cr2", Some(Category::Photo)),
            item("/in/c.jpg", "/movies/c.jpg", None),
        ];
        let editor = Arc::new(RecordingEditor::default());
        let edit = PhotoEdit {
            remove_location: true,
            tags: vec!["Urlaub".into()],
            ..Default::default()
        };
        let post = PostProcessor::new(fs.clone(), PostConfig::default())
            .with_photo_edit(editor.clone(), edit.clone());
        let reports = run_kept(&post, &items, RenameAction::Move, &[]);
        assert_eq!(
            *editor.0.lock().unwrap(),
            [
                "/fotos/a.jpg",
                "/fotos/a.mov",
                "/fotos/a.xmp",
                "/fotos/b.cr2"
            ]
            .map(PathBuf::from)
        );
        assert_eq!(reports.len(), 1);
        assert!(reports[0].ok);
        assert_eq!(
            reports[0].message,
            "3 file(s): tags Urlaub, location removed; 1 not changed (format not supported)"
        );
        assert_eq!(
            reports[0].edited,
            vec![(PathBuf::from("/fotos/a.jpg"), PathBuf::from("/keep/a"))]
        );
        let linked = run_kept(&post, &items, RenameAction::HardLink, &[]);
        assert!(!linked[0].ok, "hard links share the data of the original");
        assert_eq!(editor.0.lock().unwrap().len(), 4);
        let copied = run_kept(&post, &items, RenameAction::Copy, &[]);
        assert!(copied[0].edited.is_empty(), "a copy has its original");
        let gopro = [item(
            "/in/gopro.mp4",
            "/fotos/gopro.mp4",
            Some(Category::Photo),
        )];
        let noted = run_kept(&post, &gopro, RenameAction::Move, &[]);
        assert!(!noted[0].ok && noted[0].message.contains("positions stay"));
        // Tags alone do not concern videos.
        let tags = PhotoEdit {
            tags: vec!["Urlaub".into()],
            ..Default::default()
        };
        let tagger = PostProcessor::new(fs.clone(), PostConfig::default())
            .with_photo_edit(editor.clone(), tags);
        assert!(run_kept(&tagger, &gopro, RenameAction::Move, &[]).is_empty());
        let nothing = PostProcessor::new(fs, PostConfig::default())
            .with_photo_edit(editor, PhotoEdit::default());
        assert!(run_kept(&nothing, &items, RenameAction::Move, &[]).is_empty());
    }

    struct RecordingWriter(std::sync::Mutex<Vec<(PathBuf, bool)>>);

    impl TagWriter for RecordingWriter {
        fn write_tags(
            &self,
            path: &Path,
            _: &TagEdit,
            undoable: bool,
        ) -> Result<Option<PathBuf>, crate::ports::PortError> {
            self.0.lock().unwrap().push((path.into(), undoable));
            if path.ends_with("broken.mp3") {
                return Err(crate::ports::PortError("read-only".into()));
            }
            Ok(undoable.then(|| PathBuf::from("/keep/1")))
        }
    }

    #[test]
    fn changed_tags_are_written_into_the_moved_songs() {
        let fs = Arc::new(InMemoryFileSystem::default());
        let music = Some(Category::Music);
        let mut items = [
            item("/in/a.mp3", "/music/a.mp3", music),
            item("/in/b.mp3", "/music/b.mp3", music),
            item("/in/broken.mp3", "/music/broken.mp3", music),
        ];
        let tags = TagEdit {
            fields: [crate::ports::TagField::Title].into(),
            values: Default::default(),
        };
        items[0].0.tags = Some(tags.clone());
        let writer = Arc::new(RecordingWriter(Default::default()));
        let post = PostProcessor::new(fs, PostConfig::default()).with_tag_writer(writer.clone());
        let reports = run_kept(&post, &items, RenameAction::Move, &[]);
        assert_eq!(reports.len(), 1);
        assert!(reports[0].ok);
        assert_eq!(reports[0].message, "written into 1 file(s)");
        assert_eq!(
            reports[0].edited,
            vec![(PathBuf::from("/music/a.mp3"), PathBuf::from("/keep/1"))]
        );
        let copied = run_kept(&post, &items, RenameAction::Copy, &[]);
        assert!(copied[0].edited.is_empty(), "a copy has its original");
        assert!(!run_kept(&post, &items, RenameAction::HardLink, &[])[0].ok);
        assert_eq!(writer.0.lock().unwrap().len(), 2);
        items[2].0.tags = Some(tags);
        let failed = run_kept(&post, &items, RenameAction::Move, &[]);
        assert!(!failed[0].ok && failed[0].message.contains("read-only"));
        assert_eq!(failed[0].edited.len(), 1);
    }

    #[test]
    fn refresh_asks_every_server_once_per_run() {
        use crate::testing::RecordingServer;
        let fs = Arc::new(InMemoryFileSystem::default());
        let items = [
            item("/in/a.mkv", "/tv/a.mkv", Some(Category::Series)),
            item("/in/b.mkv", "/movies/b.mkv", Some(Category::Movie)),
            item("/in/c.mp3", "/music/c.mp3", Some(Category::Music)),
        ];
        let config = PostConfig {
            series: vec!["refresh".into()],
            movie: vec!["refresh".into()],
            music: vec!["refresh".into()],
            photo: vec![],
            scripts: vec![],
        };
        let none = PostProcessor::new(fs.clone(), config.clone());
        let reports = run_kept(&none, &items[..1], RenameAction::Move, &[]);
        assert!(!reports[0].ok);
        assert!(reports[0].message.contains("no media server"));

        let server = Arc::new(RecordingServer::default());
        let failing = Arc::new(RecordingServer {
            fail: true,
            ..Default::default()
        });
        let post =
            PostProcessor::new(fs, config).with_servers(vec![server.clone(), failing.clone()]);
        let reports = run_kept(&post, &items, RenameAction::Move, &[]);
        // Video once, music once.
        assert_eq!(
            *server.refreshed.lock().unwrap(),
            vec![Category::Series, Category::Music]
        );
        assert!(!reports[0].ok);
        assert_eq!(reports[0].message, "Test server: HTTP 401: unauthorized");
        assert!(
            reports[1].message.contains("already asked"),
            "{}",
            reports[1].message
        );
        assert_eq!(reports.len(), 3);
    }
}
