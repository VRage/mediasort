//! User settings stored as TOML (`config.toml`).
//!
//! Location: `$MEDIASORT_CONFIG`, else `%APPDATA%\mediasort\config.toml` (Windows),
//! `$XDG_CONFIG_HOME/mediasort/config.toml` or `~/.config/mediasort/config.toml` (Linux, QNAP, Docker).

use std::fs;
use std::path::{Path, PathBuf};

use mediasort_application::postprocess::{PostConfig, UserScript};
use mediasort_domain::Language;
use serde::{Deserialize, Serialize};
use thiserror::Error;
use toml_edit::{Array, ArrayOfTables, DocumentMut, Item, Table, value};

#[derive(Debug, Clone, PartialEq, Eq, Error)]
#[error("{0}")]
pub struct SettingsError(pub String);

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct Settings {
    pub general: General,
    pub formats: Formats,
    pub rename: Rename,
    pub tmdb: Tmdb,
    pub musicbrainz: MusicBrainz,
    pub acoustid: AcoustId,
    pub tvdb: Tvdb,
    pub omdb: Omdb,
    pub anime: Anime,
    pub ffprobe: Ffprobe,
    /// Old single watcher (`[watch]`); read only to move its folders to `watchers`.
    #[serde(skip_serializing)]
    pub watch: Watch,
    /// Watched folders, each with its own options (`[[watchers]]`).
    pub watchers: Vec<WatchFolder>,
    pub web: Web,
    pub postprocess: PostProcess,
    pub refresh: Refresh,
    pub chmod: Chmod,
    pub archives: Archives,
    pub drives: Drives,
    pub photos: Photos,
    /// Named formats for single runs (Rename tab) and watched folders (`[[presets]]`).
    pub presets: Vec<Preset>,
    pub subtitles: SubtitleSettings,
}

/// OpenSubtitles for the `subtitles` post-processing step; empty key = off.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SubtitleSettings {
    pub api_key: String,
    /// Account for its download quota (without: a few downloads a day).
    pub username: String,
    pub password: String,
    /// ISO 639-1 codes, fetched in this order.
    pub languages: Vec<String>,
    /// Prefer subtitles for the hearing impaired.
    pub hearing_impaired: bool,
}

impl Default for SubtitleSettings {
    fn default() -> Self {
        Self {
            api_key: String::new(),
            username: String::new(),
            password: String::new(),
            languages: vec!["de".into(), "en".into()],
            hearing_impaired: false,
        }
    }
}

/// A named format that applies to series, movies and music alike.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct Preset {
    pub name: String,
    pub format: String,
}

/// How photos are grouped.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Photos {
    /// Hours without a photo that end an event (`{event}`).
    pub event_gap_hours: u32,
}

impl Default for Photos {
    fn default() -> Self {
        Self { event_gap_hours: 4 }
    }
}

/// Target drives for `{drive}`: one is chosen per watched folder and in the Rename tab.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Drives {
    /// E.g. `\\NAS\Movies` and `\\ExternDrive\Movies`; the first is the default.
    pub paths: Vec<String>,
    /// Use the next drive of the list when the chosen one cannot be reached or is full.
    pub fallback: bool,
    /// GB a drive keeps free: a file that would leave less goes to the next drive.
    pub min_free_gb: u64,
}

impl Default for Drives {
    fn default() -> Self {
        Self {
            paths: Vec::new(),
            fallback: true,
            min_free_gb: 5,
        }
    }
}

impl Drives {
    /// Drives to fall back to (none when `fallback` is off) and the bytes to keep free.
    pub fn fallbacks(&self) -> (&[String], u64) {
        let all: &[String] = if self.fallback { &self.paths } else { &[] };
        (all, self.min_free_gb.saturating_mul(1_000_000_000))
    }

    /// The drive used when none is chosen.
    pub fn default_drive(&self) -> Option<String> {
        self.paths.first().cloned()
    }
}

/// Media servers the `refresh` step asks to scan their libraries; empty URL = not used.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct Refresh {
    /// Jellyfin or Emby, e.g. `http://localhost:8096`.
    pub jellyfin_url: String,
    pub jellyfin_key: String,
    /// Plex, e.g. `http://localhost:32400`.
    pub plex_url: String,
    pub plex_token: String,
    /// Kodi web server, e.g. `http://localhost:8080`.
    pub kodi_url: String,
    pub kodi_user: String,
    pub kodi_password: String,
}

/// Permissions the `chmod` step sets (Linux, NAS, Docker).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Chmod {
    /// Octal, e.g. `"664"`.
    pub mode: String,
}

impl Default for Chmod {
    fn default() -> Self {
        Self { mode: "664".into() }
    }
}

impl Chmod {
    /// The mode as a number; `None` when it is not a valid octal mode.
    pub fn bits(&self) -> Option<u32> {
        parse_mode(&self.mode)
    }
}

/// `"664"`, `"0775"` → permission bits.
pub fn parse_mode(text: &str) -> Option<u32> {
    let text = text.trim();
    if !(3..=4).contains(&text.len()) {
        return None;
    }
    u32::from_str_radix(text, 8).ok().filter(|m| *m <= 0o7777)
}

/// Steps after renaming, per kind: a built-in id (see `postprocess::BUILTINS`) or a script name.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct PostProcess {
    pub series: Vec<String>,
    pub movie: Vec<String>,
    pub music: Vec<String>,
    pub photo: Vec<String>,
    pub scripts: Vec<Script>,
}

/// A user script (PowerShell on Windows, sh elsewhere).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct Script {
    pub name: String,
    pub command: String,
}

impl PostProcess {
    pub fn to_config(&self) -> PostConfig {
        PostConfig {
            series: self.series.clone(),
            movie: self.movie.clone(),
            music: self.music.clone(),
            photo: self.photo.clone(),
            scripts: self
                .scripts
                .iter()
                .map(|s| UserScript {
                    name: s.name.clone(),
                    command: s.command.clone(),
                })
                .collect(),
        }
    }

    pub fn from_config(config: &PostConfig) -> Self {
        Self {
            series: config.series.clone(),
            movie: config.movie.clone(),
            music: config.music.clone(),
            photo: config.photo.clone(),
            scripts: config
                .scripts
                .iter()
                .map(|s| Script {
                    name: s.name.clone(),
                    command: s.command.clone(),
                })
                .collect(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct General {
    /// Primary metadata language (`{n}`, `{t}`), ISO 639-1.
    pub language: String,
    /// Extra languages for `{localize.<lang>.n}`.
    pub localize: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Formats {
    pub series: String,
    pub movie: String,
    pub music: String,
    /// Photo mode: photos and phone videos by the time they were taken.
    pub photo: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct Tmdb {
    pub api_key: String,
}

/// How files are renamed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Rename {
    /// When the target exists: "skip", "better" (replace it when the new file is better) or
    /// "replace".
    pub conflict: String,
}

impl Default for Rename {
    fn default() -> Self {
        Self {
            conflict: "skip".into(),
        }
    }
}

/// Archives (RAR, ZIP, 7z) given or found in input and watch folders.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Archives {
    /// Look into archives and unpack the media files in them.
    pub enabled: bool,
    /// Delete an archive (all volumes) after moving, once every media file in it was unpacked.
    pub delete: bool,
}

impl Default for Archives {
    fn default() -> Self {
        Self {
            enabled: true,
            delete: false,
        }
    }
}

/// Completing music tags online (no key needed).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct MusicBrainz {
    pub enabled: bool,
}

/// Where anime-style names (`[Group] Show - 12`) are looked up.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Anime {
    /// "tmdb" or "anilist".
    pub source: String,
    /// AniList title for `{n}`: "romaji" or "english".
    pub title: String,
}

impl Default for Anime {
    fn default() -> Self {
        Self {
            source: "tmdb".into(),
            title: "romaji".into(),
        }
    }
}

impl Anime {
    pub fn uses_anilist(&self) -> bool {
        self.source.eq_ignore_ascii_case("anilist")
    }
}

/// TheTVDB, asked when TMDb does not know a series or episode; empty key = off.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct Tvdb {
    pub api_key: String,
    /// Subscriber PIN for user-supported keys.
    pub pin: String,
}

/// OMDb: IMDb ratings for NFO files; empty key = off.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct Omdb {
    pub api_key: String,
}

/// Recognizes music without tags by its sound.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct AcoustId {
    /// Free application key from https://acoustid.org/new-application; empty = off.
    pub api_key: String,
}

impl Default for MusicBrainz {
    fn default() -> Self {
        Self { enabled: true }
    }
}

/// `mediasort serve` (web UI) and the desktop app.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Web {
    /// Address the web UI listens on.
    pub listen: String,
    /// When set, the web UI asks for this password (HTTP Basic, any user name).
    pub password: String,
}

pub const DEFAULT_LISTEN: &str = "127.0.0.1:8080";

impl Default for Web {
    fn default() -> Self {
        Self {
            listen: DEFAULT_LISTEN.into(),
            password: String::new(),
        }
    }
}

/// The old `[watch]` table: one set of options for all folders. Files that still have it
/// are moved to `[[watchers]]` the next time a watcher is changed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Watch {
    pub folders: Vec<String>,
    pub action: String,
    /// Seconds between two checks.
    pub interval: u64,
    /// Seconds a file must stay unchanged before it is renamed.
    pub settle: u64,
}

impl Default for Watch {
    fn default() -> Self {
        Self {
            folders: Vec::new(),
            action: "move".into(),
            interval: 30,
            settle: 60,
        }
    }
}

/// One watched folder with its own options.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct WatchFolder {
    pub folder: String,
    /// `false`: stopped (kept in the list).
    pub enabled: bool,
    /// move, copy, hardlink or test
    pub action: String,
    /// Seconds between two checks.
    pub interval: u64,
    /// Seconds a file must stay unchanged before it is renamed.
    pub settle: u64,
    /// auto, series, movie or music (like "Treat as" in the Rename tab).
    pub kind: String,
    /// Formats for this folder; empty = the format from the Formats tab.
    pub series_format: String,
    pub movie_format: String,
    pub music_format: String,
    /// Target drive for `{drive}`; empty = the first of `[drives]`.
    pub drive: String,
    /// Name of a format preset used for every kind of file (own formats above still win).
    pub preset: String,
    pub photo_format: String,
    /// Photo mode: keywords added to every photo (comma-separated).
    pub photo_tags: String,
    /// Photo mode: remove the GPS position.
    pub remove_location: bool,
    /// Photo mode: remove serial numbers, owner, maker notes … (date and camera stay).
    pub remove_private: bool,
}

impl Default for WatchFolder {
    fn default() -> Self {
        Self {
            folder: String::new(),
            enabled: true,
            action: "move".into(),
            interval: 30,
            settle: 60,
            kind: "auto".into(),
            series_format: String::new(),
            movie_format: String::new(),
            music_format: String::new(),
            drive: String::new(),
            preset: String::new(),
            photo_format: String::new(),
            photo_tags: String::new(),
            remove_location: false,
            remove_private: false,
        }
    }
}

pub const WATCH_KINDS: &[&str] = &["auto", "series", "movie", "music", "photo"];

impl WatchFolder {
    pub fn new(folder: &str) -> Self {
        Self {
            folder: folder.trim().to_string(),
            ..Self::default()
        }
    }

    /// Lower-cases action and kind; errors on an empty folder, an unknown action or kind.
    pub fn normalized(mut self) -> Result<Self, SettingsError> {
        self.folder = self.folder.trim().to_string();
        if self.folder.is_empty() {
            return Err(SettingsError("empty folder".into()));
        }
        self.action = self.action.trim().to_ascii_lowercase();
        self.action
            .parse::<mediasort_application::rename::RenameAction>()
            .map_err(SettingsError)?;
        self.kind = self.kind.trim().to_ascii_lowercase();
        if self.kind.is_empty() {
            self.kind = "auto".into();
        }
        if !WATCH_KINDS.contains(&self.kind.as_str()) {
            return Err(SettingsError(format!(
                "unknown kind '{}' (expected auto, series, movie, music or photo)",
                self.kind
            )));
        }
        self.interval = self.interval.max(1);
        Ok(self)
    }
}

impl Settings {
    /// The watched folders, including those of an old `[watch]` table.
    pub fn watch_folders(&self) -> Vec<WatchFolder> {
        let mut list = self.watchers.clone();
        for folder in &self.watch.folders {
            if !list.iter().any(|w| same_folder(&w.folder, folder)) {
                list.push(WatchFolder {
                    folder: folder.clone(),
                    action: self.watch.action.clone(),
                    interval: self.watch.interval,
                    settle: self.watch.settle,
                    ..WatchFolder::default()
                });
            }
        }
        list
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Ffprobe {
    pub path: String,
}

pub const DEFAULT_SERIES_FORMAT: &str = "{n} ({y})/Season {s.pad(2)}/{n} - {s00e00} - {t}";
pub const DEFAULT_MOVIE_FORMAT: &str = r#"{n} ({y})/{n} ({y}){" CD"+pi}"#;
pub const DEFAULT_MUSIC_FORMAT: &str = r#"{n}/{album}{" ("+y+")"}/{pi.pad(2)+" - "}{t}"#;
pub const DEFAULT_PHOTO_FORMAT: &str = "{y}/{y}-{month.pad(2)}/{date} {time}";

impl Default for General {
    fn default() -> Self {
        Self {
            language: "en".into(),
            localize: vec!["de".into()],
        }
    }
}

impl Default for Formats {
    fn default() -> Self {
        Self {
            series: DEFAULT_SERIES_FORMAT.into(),
            movie: DEFAULT_MOVIE_FORMAT.into(),
            music: DEFAULT_MUSIC_FORMAT.into(),
            photo: DEFAULT_PHOTO_FORMAT.into(),
        }
    }
}

impl Default for Ffprobe {
    fn default() -> Self {
        Self {
            path: "ffprobe".into(),
        }
    }
}

impl Settings {
    /// Primary language; unknown codes fall back to English.
    pub fn language(&self) -> Language {
        Language::find(&self.general.language)
            .unwrap_or_else(|| Language::find("en").expect("English is known"))
    }

    /// Localization languages; unknown codes are ignored.
    pub fn localize(&self) -> Vec<Language> {
        self.general
            .localize
            .iter()
            .filter_map(|c| Language::find(c))
            .collect()
    }

    pub fn has_tmdb_key(&self) -> bool {
        !self.tmdb.api_key.trim().is_empty()
    }

    /// Copy with secrets (API key, password) masked as `****1234`.
    pub fn masked(&self) -> Settings {
        let mut copy = self.clone();
        copy.tmdb.api_key = mask(&copy.tmdb.api_key);
        copy.web.password = mask(&copy.web.password);
        copy.acoustid.api_key = mask(&copy.acoustid.api_key);
        copy.tvdb.api_key = mask(&copy.tvdb.api_key);
        copy.tvdb.pin = mask(&copy.tvdb.pin);
        copy.omdb.api_key = mask(&copy.omdb.api_key);
        copy.subtitles.api_key = mask(&copy.subtitles.api_key);
        copy.subtitles.password = mask(&copy.subtitles.password);
        copy.refresh.jellyfin_key = mask(&copy.refresh.jellyfin_key);
        copy.refresh.plex_token = mask(&copy.refresh.plex_token);
        copy.refresh.kodi_password = mask(&copy.refresh.kodi_password);
        copy
    }

    /// TOML for display, with secrets masked.
    pub fn to_masked_toml(&self) -> String {
        toml::to_string_pretty(&self.masked()).expect("settings serialize")
    }
}

fn mask(secret: &str) -> String {
    let secret = secret.trim();
    if secret.is_empty() {
        return String::new();
    }
    let visible: String = secret
        .chars()
        .rev()
        .take(4)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect();
    format!("****{visible}")
}

const TEMPLATE: &str = r#"# mediasort settings

[general]
# Primary metadata language for {n} and {t} (ISO 639-1, e.g. "en", "de")
language = "en"
# Extra languages available as {localize.<lang>.n} and {localize.<lang>.t}
localize = ["de"]

[formats]
# Format for series, used when `rename` gets no --format / --format-file
series = '{n} ({y})/Season {s.pad(2)}/{n} - {s00e00} - {t}'
# Format for movies, used when `rename` gets no --movie-format / --movie-format-file
movie = '{n} ({y})/{n} ({y}){" CD"+pi}'
# Format for music, named from the tags (artist, album, title, track …); --music-format overrides it
music = '{n}/{album}{" ("+y+")"}/{pi.pad(2)+" - "}{t}'
# Format for photos and phone videos ("Treat as: Photos"), named by when they were taken
# ({y} {month} {monthName} {day} {date} {time} {camera} {lens} {width} {height} {iso} …)
photo = '{y}/{y}-{month.pad(2)}/{date} {time}'

[rename]
# When the target already exists: "skip" (keep the existing file), "better" (replace it when the
# new file has a better quality: resolution, HDR, codecs, size) or "replace" (always). Replaced
# files go to a ".mediasort-replaced" folder next to them; undo puts them back.
conflict = "skip"

[drives]
# Target drives for {drive} in the formats, e.g. ['\\NAS\Movies', '\\ExternDrive\Movies'].
# The first is used unless a watched folder or the Rename tab chooses another one.
paths = []
# Use the next drive of the list when the chosen one cannot be reached (NAS off) or would keep
# less than min_free_gb free; the watcher keeps files waiting while no drive is available.
fallback = true
min_free_gb = 5

[photos]
# {event} in the photo format: photos belong to the same event until no photo was taken for this
# many hours.
event_gap_hours = 4

[archives]
# Look into RAR (also split into volumes), ZIP and 7z archives: their media files are planned like
# any other file and unpacked to their new place when moved, copied or linked.
enabled = true
# Delete the archive (all its volumes) after moving once every media file in it was unpacked.
# Off by default: torrents need their archives to keep seeding.
delete = false

[tmdb]
# Free API key from https://www.themoviedb.org/settings/api (v3 key or v4 read access token)
api_key = ""

[tvdb]
# TheTVDB, asked when TMDb does not know a series or has no episode under the numbers of the file
# (specials, anime). Project API key from https://thetvdb.com/api-information and, for
# user-supported keys, your subscriber PIN (https://thetvdb.com/subscribe). Empty = off.
api_key = ""
pin = ""

[subtitles]
# OpenSubtitles for the "subtitles" post-processing step: API key from
# https://www.opensubtitles.com/en/consumers (empty = off). With username and password downloads
# count against the account (more per day than without).
api_key = ""
username = ""
password = ""
# ISO 639-1 codes, saved as <video name>.<code>.srt
languages = ["de", "en"]
hearing_impaired = false

[omdb]
# OMDb: IMDb ratings in the NFO files of the "nfo" step. Free key from
# https://www.omdbapi.com/apikey.aspx (1000 requests a day). Empty = off.
api_key = ""

[musicbrainz]
# Complete music files with missing album, year or track number (and files without tags, from an
# "Artist - Title" file name) from MusicBrainz. Free, no key; one request per second.
enabled = true

[acoustid]
# Recognize music files without tags by their sound (audio fingerprint), then complete them from
# MusicBrainz. Free application key from https://acoustid.org/new-application; empty = off.
api_key = ""

[anime]
# Where anime-style names ("[Group] Show - 12": absolute number, no season) are looked up:
# "tmdb" (episode titles, needs the key) or "anilist" (romaji titles, AniList/MAL ids, no episode
# titles; free, no key). Anime AniList does not know fall back to TMDb.
source = "tmdb"
# AniList title for {n}: "romaji" or "english"
title = "romaji"

[ffprobe]
# ffprobe executable (part of FFmpeg) used to read media info
path = "ffprobe"

[web]
# Address of the web UI; "0.0.0.0:8080" makes it reachable from the network (set a password then)
listen = "127.0.0.1:8080"
# Password for the web UI (`mediasort serve`); empty = no password (only safe on localhost)
password = ""

[postprocess]
# Steps after renaming, per kind: "playlist" (an .m3u per target folder), "touch" (update the
# time stamp), "artwork" (poster.jpg/fanart.jpg from TMDb), "nfo" (tvshow.nfo / <movie>.nfo),
# "url" (link to the TMDb page), "date" (air / release date as time stamp), "chmod" (see [chmod]),
# "clean" (delete clutter left in the old folders), "prune" (remove empty old folders), "refresh"
# (see [refresh]) or the name of a script below. They run after move/copy/hardlink, not in test mode.
series = []
movie = []
music = []
photo = []

# User scripts run on PowerShell (Windows) or sh (Linux, Docker). They get MEDIASORT_FILES and
# MEDIASORT_FOLDERS (one path per line), MEDIASORT_KIND and MEDIASORT_ACTION.
# [[postprocess.scripts]]
# name = "Notify me"
# command = 'Write-Output "renamed: $env:MEDIASORT_FILES"'

[refresh]
# Media servers the "refresh" step asks to scan their libraries (empty URL = not used).
# Jellyfin or Emby: URL and an API key (Dashboard → API Keys)
jellyfin_url = ""
jellyfin_key = ""
# Plex: URL and an X-Plex-Token
plex_url = ""
plex_token = ""
# Kodi: URL of its web server (Settings → Services → Control) and its login
kodi_url = ""
kodi_user = ""
kodi_password = ""

[chmod]
# Permissions the "chmod" step sets on new files (Linux, NAS, Docker; octal)
mode = "664"

# Watched folders (Watcher tab of the web UI), each with its own options:
# [[watchers]]
# folder = 'D:\Downloads'
# enabled = true          # false = stopped
# action = "move"         # move, copy, hardlink or test
# interval = 30           # seconds between two checks
# settle = 60             # seconds a file must stay unchanged (download finished)
# kind = "auto"           # auto, series, movie, music or photo
# series_format = ""      # empty = formats.series (same for movie_format, music_format, photo_format)
# photo_tags = ""         # photo mode: keywords added to every photo, comma-separated
# remove_location = false # photo mode: remove the GPS position
# remove_private = false  # photo mode: remove serial numbers, owner, maker notes …
"#;

/// Resolves the config file location from environment variables.
pub fn config_path_from(env: impl Fn(&str) -> Option<String>, windows: bool) -> Option<PathBuf> {
    let non_empty = |name: &str| env(name).filter(|v| !v.trim().is_empty());
    if let Some(explicit) = non_empty("MEDIASORT_CONFIG") {
        return Some(PathBuf::from(explicit));
    }
    let base = if windows {
        non_empty("APPDATA").map(PathBuf::from)
    } else {
        non_empty("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .or_else(|| non_empty("HOME").map(|h| PathBuf::from(h).join(".config")))
    };
    base.map(|b| b.join("mediasort").join("config.toml"))
}

/// Config location for this process (falls back to `./mediasort.toml`).
pub fn default_config_path() -> PathBuf {
    config_path_from(|n| std::env::var(n).ok(), cfg!(windows))
        .unwrap_or_else(|| PathBuf::from("mediasort.toml"))
}

/// Loads settings; a missing file yields the defaults.
pub fn load(path: &Path) -> Result<Settings, SettingsError> {
    match fs::read_to_string(path) {
        Ok(text) => toml::from_str(&text)
            .map_err(|e| SettingsError(format!("invalid settings in {}: {e}", path.display()))),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Settings::default()),
        Err(e) => Err(SettingsError(format!(
            "cannot read {}: {e}",
            path.display()
        ))),
    }
}

fn write(path: &Path, text: &str) -> Result<(), SettingsError> {
    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        fs::create_dir_all(parent)
            .map_err(|e| SettingsError(format!("cannot create {}: {e}", parent.display())))?;
    }
    fs::write(path, text)
        .map_err(|e| SettingsError(format!("cannot write {}: {e}", path.display())))
}

/// Writes a commented default file. Refuses to overwrite unless `force`.
pub fn init(path: &Path, force: bool) -> Result<(), SettingsError> {
    if path.exists() && !force {
        return Err(SettingsError(format!(
            "{} already exists (use --force to overwrite)",
            path.display()
        )));
    }
    write(path, TEMPLATE)
}

/// Keys accepted by [`set`].
pub const KEYS: &[&str] = &[
    "general.language",
    "general.localize",
    "formats.series",
    "formats.movie",
    "formats.music",
    "formats.photo",
    "tmdb.api_key",
    "rename.conflict",
    "musicbrainz.enabled",
    "archives.enabled",
    "archives.delete",
    "acoustid.api_key",
    "tvdb.api_key",
    "tvdb.pin",
    "omdb.api_key",
    "subtitles.api_key",
    "subtitles.username",
    "subtitles.password",
    "subtitles.languages",
    "subtitles.hearing_impaired",
    "anime.source",
    "anime.title",
    "ffprobe.path",
    "drives.paths",
    "drives.fallback",
    "drives.min_free_gb",
    "photos.event_gap_hours",
    "web.listen",
    "web.password",
    "refresh.jellyfin_url",
    "refresh.jellyfin_key",
    "refresh.plex_url",
    "refresh.plex_token",
    "refresh.kodi_url",
    "refresh.kodi_user",
    "refresh.kodi_password",
    "chmod.mode",
];

/// Changes one setting, keeping comments and formatting of the file.
pub fn set(path: &Path, key: &str, new_value: &str) -> Result<(), SettingsError> {
    let text = match fs::read_to_string(path) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => TEMPLATE.to_string(),
        Err(e) => {
            return Err(SettingsError(format!(
                "cannot read {}: {e}",
                path.display()
            )));
        }
    };
    let mut doc: DocumentMut = text
        .parse()
        .map_err(|e| SettingsError(format!("invalid settings in {}: {e}", path.display())))?;
    let (table, field) = key
        .split_once('.')
        .filter(|_| KEYS.contains(&key))
        .ok_or_else(|| {
            SettingsError(format!("unknown key '{key}' (known: {})", KEYS.join(", ")))
        })?;
    let item = match key {
        "general.language" => {
            let l = Language::find(new_value)
                .ok_or_else(|| SettingsError(format!("unknown language '{new_value}'")))?;
            value(l.iso2())
        }
        "drives.paths" => {
            let mut array = Array::new();
            for path in new_value.lines().map(str::trim).filter(|p| !p.is_empty()) {
                array.push(path);
            }
            value(array)
        }
        "subtitles.languages" => {
            let mut array = Array::new();
            for code in new_value
                .split(',')
                .map(str::trim)
                .filter(|c| !c.is_empty())
            {
                let l = Language::find(code)
                    .ok_or_else(|| SettingsError(format!("unknown language '{code}'")))?;
                array.push(l.iso2());
            }
            value(array)
        }
        "general.localize" => {
            let mut array = Array::new();
            for code in new_value
                .split(',')
                .map(str::trim)
                .filter(|c| !c.is_empty())
            {
                let l = Language::find(code)
                    .ok_or_else(|| SettingsError(format!("unknown language '{code}'")))?;
                array.push(l.iso2());
            }
            value(array)
        }
        "anime.source" | "anime.title" | "rename.conflict" => {
            let allowed: &[&str] = if key == "rename.conflict" {
                &["skip", "better", "replace"]
            } else if key == "anime.source" {
                &["tmdb", "anilist"]
            } else {
                &["romaji", "english"]
            };
            let wanted = new_value.trim().to_ascii_lowercase();
            if !allowed.contains(&wanted.as_str()) {
                return Err(SettingsError(format!(
                    "{key} must be {}, got '{new_value}'",
                    allowed.join(" or ")
                )));
            }
            value(wanted)
        }
        "photos.event_gap_hours" => {
            let hours = new_value.trim().parse::<u32>().ok().filter(|h| *h > 0);
            let hours = hours.ok_or_else(|| {
                SettingsError(format!(
                    "{key} must be a number of hours (1 or more), got '{new_value}'"
                ))
            })?;
            value(hours as i64)
        }
        "drives.min_free_gb" => {
            let gb: u64 = new_value.trim().parse().map_err(|_| {
                SettingsError(format!("{key} must be a number of GB, got '{new_value}'"))
            })?;
            value(gb as i64)
        }
        "musicbrainz.enabled"
        | "archives.enabled"
        | "archives.delete"
        | "drives.fallback"
        | "subtitles.hearing_impaired" => match new_value.trim().to_ascii_lowercase().as_str() {
            "true" | "yes" | "on" | "1" => value(true),
            "false" | "no" | "off" | "0" => value(false),
            _ => {
                return Err(SettingsError(format!(
                    "{key} must be true or false, got '{new_value}'"
                )));
            }
        },
        "web.listen" => {
            new_value
                .trim()
                .parse::<std::net::SocketAddr>()
                .map_err(|_| {
                    SettingsError(format!(
                        "web.listen must be an address like 127.0.0.1:8080, got '{new_value}'"
                    ))
                })?;
            value(new_value.trim())
        }
        "chmod.mode" => {
            parse_mode(new_value).ok_or_else(|| {
                SettingsError(format!(
                    "chmod.mode must be an octal mode like 664, got '{new_value}'"
                ))
            })?;
            value(new_value.trim())
        }
        "refresh.kodi_password" => value(new_value),
        _ => value(new_value.trim()),
    };
    if doc.get(table).is_none() {
        doc[table] = toml_edit::table();
    }
    doc[table][field] = item;
    write(path, &doc.to_string())
}

/// Saves the post-processing steps and scripts (validated first), keeping the rest of the file.
pub fn set_postprocess(path: &Path, post: &PostProcess) -> Result<(), SettingsError> {
    post.to_config().validate().map_err(SettingsError)?;
    let text = match fs::read_to_string(path) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => TEMPLATE.to_string(),
        Err(e) => {
            return Err(SettingsError(format!(
                "cannot read {}: {e}",
                path.display()
            )));
        }
    };
    let mut doc: DocumentMut = text
        .parse()
        .map_err(|e| SettingsError(format!("invalid settings in {}: {e}", path.display())))?;
    if !doc.get("postprocess").is_some_and(Item::is_table) {
        doc["postprocess"] = toml_edit::table();
    }
    let table = doc["postprocess"].as_table_mut().expect("table");
    for (key, steps) in [
        ("series", &post.series),
        ("movie", &post.movie),
        ("music", &post.music),
        ("photo", &post.photo),
    ] {
        table[key] = value(steps.iter().map(String::as_str).collect::<Array>());
    }
    table.remove("scripts");
    if !post.scripts.is_empty() {
        let mut scripts = ArrayOfTables::new();
        for script in &post.scripts {
            let mut t = Table::new();
            t["name"] = value(script.name.as_str());
            t["command"] = value(script.command.as_str());
            scripts.push(t);
        }
        table["scripts"] = Item::ArrayOfTables(scripts);
    }
    write(path, &doc.to_string())
}

/// Whether two folder paths name the same folder (ignores trailing separators,
/// `/` vs `\` and, on Windows, case).
pub fn same_folder(a: &str, b: &str) -> bool {
    let norm = |p: &str| {
        let p = p.trim().replace('\\', "/");
        let p = p.trim_end_matches('/').to_string();
        if cfg!(windows) { p.to_lowercase() } else { p }
    };
    norm(a) == norm(b)
}

/// Writes the watched folders as `[[watchers]]` and drops an old `[watch]` table.
fn write_watchers(path: &Path, watchers: &[WatchFolder]) -> Result<(), SettingsError> {
    let text = match fs::read_to_string(path) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => TEMPLATE.to_string(),
        Err(e) => {
            return Err(SettingsError(format!(
                "cannot read {}: {e}",
                path.display()
            )));
        }
    };
    let mut doc: DocumentMut = text
        .parse()
        .map_err(|e| SettingsError(format!("invalid settings in {}: {e}", path.display())))?;
    doc.remove("watch");
    let mut tables = ArrayOfTables::new();
    for w in watchers {
        let mut t = Table::new();
        t["folder"] = value(w.folder.as_str());
        t["enabled"] = value(w.enabled);
        t["action"] = value(w.action.as_str());
        t["interval"] = value(w.interval as i64);
        t["settle"] = value(w.settle as i64);
        t["kind"] = value(w.kind.as_str());
        for (key, format) in [
            ("series_format", &w.series_format),
            ("movie_format", &w.movie_format),
            ("music_format", &w.music_format),
            ("drive", &w.drive),
            ("preset", &w.preset),
            ("photo_format", &w.photo_format),
            ("photo_tags", &w.photo_tags),
        ] {
            if !format.trim().is_empty() {
                t[key] = value(format.as_str());
            }
        }
        for (key, on) in [
            ("remove_location", w.remove_location),
            ("remove_private", w.remove_private),
        ] {
            if on {
                t[key] = value(true);
            }
        }
        tables.push(t);
    }
    if tables.is_empty() {
        doc.remove("watchers");
    } else {
        doc["watchers"] = Item::ArrayOfTables(tables);
    }
    write(path, &doc.to_string())
}

/// Parses the settings file (the template when there is none), changes it and writes it back.
fn edit_doc(path: &Path, change: impl FnOnce(&mut DocumentMut)) -> Result<(), SettingsError> {
    let text = match fs::read_to_string(path) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => TEMPLATE.to_string(),
        Err(e) => {
            return Err(SettingsError(format!(
                "cannot read {}: {e}",
                path.display()
            )));
        }
    };
    let mut doc: DocumentMut = text
        .parse()
        .map_err(|e| SettingsError(format!("invalid settings in {}: {e}", path.display())))?;
    change(&mut doc);
    write(path, &doc.to_string())
}

fn write_presets(path: &Path, presets: &[Preset]) -> Result<(), SettingsError> {
    edit_doc(path, |doc| {
        let mut tables = ArrayOfTables::new();
        for p in presets {
            let mut t = Table::new();
            t["name"] = value(p.name.as_str());
            t["format"] = value(p.format.as_str());
            tables.push(t);
        }
        if tables.is_empty() {
            doc.remove("presets");
        } else {
            doc["presets"] = Item::ArrayOfTables(tables);
        }
    })
}

/// Adds a format preset or replaces the one with the same name (case ignored).
pub fn save_preset(path: &Path, name: &str, format: &str) -> Result<(), SettingsError> {
    let name = name.trim();
    if name.is_empty() {
        return Err(SettingsError("a preset needs a name".into()));
    }
    if format.trim().is_empty() {
        return Err(SettingsError("the format is empty".into()));
    }
    let mut presets = load(path)?.presets;
    let new = Preset {
        name: name.to_string(),
        format: format.to_string(),
    };
    match presets
        .iter_mut()
        .find(|p| p.name.eq_ignore_ascii_case(name))
    {
        Some(existing) => *existing = new,
        None => presets.push(new),
    }
    write_presets(path, &presets)
}

/// Removes a format preset; `false` when there is none with this name.
pub fn remove_preset(path: &Path, name: &str) -> Result<bool, SettingsError> {
    let mut presets = load(path)?.presets;
    let before = presets.len();
    presets.retain(|p| !p.name.eq_ignore_ascii_case(name.trim()));
    if presets.len() == before {
        return Ok(false);
    }
    write_presets(path, &presets)?;
    Ok(true)
}

impl Settings {
    /// The preset with this name (case ignored).
    pub fn preset(&self, name: &str) -> Option<&Preset> {
        self.presets
            .iter()
            .find(|p| p.name.eq_ignore_ascii_case(name.trim()))
    }
}

/// Adds a watched folder with the default options unless it is already watched.
/// Returns `false` when it was already there.
pub fn add_watch_folder(path: &Path, folder: &str) -> Result<bool, SettingsError> {
    let new = WatchFolder::new(folder).normalized()?;
    let mut watchers = load(path)?.watch_folders();
    if watchers.iter().any(|w| same_folder(&w.folder, &new.folder)) {
        return Ok(false);
    }
    watchers.push(new);
    write_watchers(path, &watchers)?;
    Ok(true)
}

/// Replaces the options of the watched folder with the same folder.
pub fn update_watch_folder(path: &Path, changed: &WatchFolder) -> Result<(), SettingsError> {
    let changed = changed.clone().normalized()?;
    let mut watchers = load(path)?.watch_folders();
    let entry = watchers
        .iter_mut()
        .find(|w| same_folder(&w.folder, &changed.folder))
        .ok_or_else(|| SettingsError(format!("{} is not watched", changed.folder)))?;
    *entry = WatchFolder {
        folder: entry.folder.clone(),
        ..changed
    };
    write_watchers(path, &watchers)
}

/// Removes a watched folder; `false` when it was not watched.
pub fn remove_watch_folder(path: &Path, folder: &str) -> Result<bool, SettingsError> {
    let mut watchers = load(path)?.watch_folders();
    let before = watchers.len();
    watchers.retain(|w| !same_folder(&w.folder, folder));
    if watchers.len() == before {
        return Ok(false);
    }
    write_watchers(path, &watchers)?;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    fn env(vars: &[(&str, &str)]) -> impl Fn(&str) -> Option<String> {
        let map: HashMap<String, String> = vars
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();
        move |name| map.get(name).cloned()
    }

    #[test]
    fn config_path_resolution() {
        assert_eq!(
            config_path_from(
                env(&[("MEDIASORT_CONFIG", "/c.toml"), ("APPDATA", "A")]),
                true
            ),
            Some(PathBuf::from("/c.toml"))
        );
        assert_eq!(
            config_path_from(env(&[("APPDATA", "A")]), true),
            Some(PathBuf::from("A").join("mediasort").join("config.toml"))
        );
        assert_eq!(
            config_path_from(env(&[("XDG_CONFIG_HOME", "/x"), ("HOME", "/h")]), false),
            Some(PathBuf::from("/x/mediasort/config.toml"))
        );
        assert_eq!(
            config_path_from(env(&[("HOME", "/h")]), false),
            Some(PathBuf::from("/h/.config/mediasort/config.toml"))
        );
        assert_eq!(
            config_path_from(env(&[("MEDIASORT_CONFIG", " ")]), false),
            None
        );
        assert_eq!(config_path_from(env(&[]), true), None);
        assert!(!default_config_path().as_os_str().is_empty());
    }

    #[test]
    fn defaults() {
        let s = Settings::default();
        assert_eq!(s.language().iso2(), "en");
        assert_eq!(s.localize(), vec![Language::find("de").unwrap()]);
        assert_eq!(s.formats.series, DEFAULT_SERIES_FORMAT);
        assert_eq!(s.formats.movie, DEFAULT_MOVIE_FORMAT);
        assert_eq!(s.formats.music, DEFAULT_MUSIC_FORMAT);
        assert_eq!(s.ffprobe.path, "ffprobe");
        assert!(!s.has_tmdb_key());
    }

    #[test]
    fn template_parses_to_defaults() {
        let s: Settings = toml::from_str(TEMPLATE).unwrap();
        assert_eq!(s, Settings::default());
    }

    #[test]
    fn invalid_languages_fall_back() {
        let mut s = Settings::default();
        s.general.language = "xx".into();
        s.general.localize = vec!["de".into(), "zz".into()];
        assert_eq!(s.language().iso2(), "en");
        assert_eq!(s.localize().len(), 1);
    }

    #[test]
    fn masking() {
        assert_eq!(mask(""), "");
        assert_eq!(mask("abcdef123456"), "****3456");
        let mut s = Settings::default();
        s.tmdb.api_key = "secretkey1234".into();
        let shown = s.to_masked_toml();
        assert!(shown.contains("****1234"));
        assert!(!shown.contains("secretkey"));
    }

    #[test]
    fn load_missing_file_gives_defaults() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(
            load(&dir.path().join("none.toml")).unwrap(),
            Settings::default()
        );
    }

    #[test]
    fn load_partial_and_invalid_files() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("c.toml");
        fs::write(&path, "[tmdb]\napi_key = \"k\"\n").unwrap();
        let s = load(&path).unwrap();
        assert_eq!(s.tmdb.api_key, "k");
        assert_eq!(s.general, General::default());
        fs::write(&path, "[tmdb\n").unwrap();
        assert!(load(&path).unwrap_err().0.contains("invalid settings"));
        assert!(load(dir.path()).unwrap_err().0.contains("cannot read"));
    }

    #[test]
    fn init_writes_template_once() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sub").join("config.toml");
        init(&path, false).unwrap();
        assert!(
            fs::read_to_string(&path)
                .unwrap()
                .contains("# mediasort settings")
        );
        assert!(init(&path, false).unwrap_err().0.contains("already exists"));
        init(&path, true).unwrap();
    }

    #[test]
    fn set_keeps_comments_and_validates() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        set(&path, "tmdb.api_key", " abc ").unwrap();
        set(&path, "general.language", "German").unwrap();
        set(&path, "general.localize", "de, fr").unwrap();
        let format = r#"\\NAS\Serien/{n}{"_"+vf}{'.'+lang}"#;
        set(&path, "formats.series", format).unwrap();
        set(&path, "ffprobe.path", "/usr/bin/ffprobe").unwrap();

        let text = fs::read_to_string(&path).unwrap();
        assert!(text.contains("# Free API key"), "comments are kept");
        let s = load(&path).unwrap();
        assert_eq!(s.tmdb.api_key, "abc");
        assert_eq!(s.general.language, "de");
        assert_eq!(s.general.localize, vec!["de", "fr"]);
        assert_eq!(s.formats.series, format);
        set(&path, "formats.movie", "{ny}").unwrap();
        assert_eq!(load(&path).unwrap().formats.movie, "{ny}");
        set(&path, "formats.music", "M:/{n}/{t}").unwrap();
        assert_eq!(load(&path).unwrap().formats.music, "M:/{n}/{t}");
        assert_eq!(s.ffprobe.path, "/usr/bin/ffprobe");
        assert!(s.musicbrainz.enabled, "on by default");
        set(&path, "musicbrainz.enabled", "Off").unwrap();
        assert!(!load(&path).unwrap().musicbrainz.enabled);
        assert!(set(&path, "musicbrainz.enabled", "maybe").is_err());
        assert!(
            s.archives.enabled && !s.archives.delete,
            "archives read, kept"
        );
        set(&path, "archives.delete", "yes").unwrap();
        set(&path, "archives.enabled", "no").unwrap();
        let archives = load(&path).unwrap().archives;
        assert!(archives.delete && !archives.enabled);
        assert!(!s.anime.uses_anilist(), "TMDb by default");
        assert_eq!(s.rename.conflict, "skip", "skip by default");
        set(&path, "rename.conflict", "Better").unwrap();
        assert_eq!(load(&path).unwrap().rename.conflict, "better");
        assert!(set(&path, "rename.conflict", "sometimes").is_err());
        set(&path, "anime.source", "AniList").unwrap();
        set(&path, "anime.title", "english").unwrap();
        let anime = load(&path).unwrap().anime;
        assert!(anime.uses_anilist());
        assert_eq!(anime.title, "english");
        assert!(set(&path, "anime.title", "native").is_err());
        assert_eq!(s.chmod.bits(), Some(0o664), "664 by default");
        set(&path, "chmod.mode", "0775").unwrap();
        assert_eq!(load(&path).unwrap().chmod.bits(), Some(0o775));
        assert!(set(&path, "chmod.mode", "rwx").is_err());
        assert!(set(&path, "chmod.mode", "99").is_err());
        set(&path, "refresh.jellyfin_url", " http://nas:8096 ").unwrap();
        set(&path, "refresh.kodi_password", " p w ").unwrap();
        let refresh = load(&path).unwrap().refresh;
        assert_eq!(refresh.jellyfin_url, "http://nas:8096");
        assert_eq!(
            refresh.kodi_password, " p w ",
            "passwords are kept as typed"
        );

        assert!(
            set(&path, "tmdb.secret", "x")
                .unwrap_err()
                .0
                .contains("unknown key")
        );
        assert!(
            set(&path, "general.language", "xx")
                .unwrap_err()
                .0
                .contains("unknown language")
        );
        assert!(
            set(&path, "general.localize", "de,zz")
                .unwrap_err()
                .0
                .contains("unknown language")
        );
    }

    #[test]
    fn watch_folders_have_their_own_options() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        init(&path, false).unwrap();
        assert!(load(&path).unwrap().watch_folders().is_empty());
        assert!(add_watch_folder(&path, "D:/Downloads").unwrap());
        assert!(add_watch_folder(&path, r"\\NAS\in").unwrap());
        let mut changed = WatchFolder {
            action: "Copy".into(),
            interval: 10,
            settle: 0,
            kind: "Series".into(),
            series_format: "{n}/{s00e00}".into(),
            enabled: false,
            ..WatchFolder::new(r"D:\Downloads\")
        };
        update_watch_folder(&path, &changed).unwrap();
        let watchers = load(&path).unwrap().watch_folders();
        assert_eq!(watchers.len(), 2);
        assert_eq!(
            watchers[0],
            WatchFolder {
                folder: "D:/Downloads".into(),
                enabled: false,
                action: "copy".into(),
                interval: 10,
                settle: 0,
                kind: "series".into(),
                series_format: "{n}/{s00e00}".into(),
                ..WatchFolder::default()
            }
        );
        assert_eq!(watchers[1], WatchFolder::new(r"\\NAS\in"));

        changed.action = "delete".into();
        assert!(
            update_watch_folder(&path, &changed)
                .unwrap_err()
                .0
                .contains("unknown action")
        );
        changed.action = "move".into();
        changed.kind = "anime".into();
        assert!(
            update_watch_folder(&path, &changed)
                .unwrap_err()
                .0
                .contains("unknown kind")
        );
        assert!(
            update_watch_folder(&path, &WatchFolder::new("E:/x"))
                .unwrap_err()
                .0
                .contains("not watched")
        );

        assert!(remove_watch_folder(&path, "d:/downloads").unwrap() || !cfg!(windows));
        assert!(!remove_watch_folder(&path, "E:/x").unwrap());
        // The rest of the file is kept.
        assert!(fs::read_to_string(&path).unwrap().contains("[chmod]"));
    }

    #[test]
    fn old_watch_table_is_moved_to_watchers() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        fs::write(
            &path,
            "[watch]\nfolders = ['D:/a', 'D:/b']\naction = \"copy\"\ninterval = 5\nsettle = 7\n\n[web]\nlisten = \"0.0.0.0:8080\"\n",
        )
        .unwrap();
        let watchers = load(&path).unwrap().watch_folders();
        assert_eq!(watchers.len(), 2);
        assert_eq!(
            (
                watchers[1].action.as_str(),
                watchers[1].interval,
                watchers[1].settle
            ),
            ("copy", 5, 7)
        );
        assert!(add_watch_folder(&path, "D:/c").unwrap());
        let text = fs::read_to_string(&path).unwrap();
        assert!(!text.contains("[watch]"), "{text}");
        let s = load(&path).unwrap();
        assert!(s.watch.folders.is_empty());
        assert_eq!(s.watchers.len(), 3);
        assert_eq!(s.watchers[0].action, "copy");
        assert_eq!(s.web.listen, "0.0.0.0:8080");
    }

    #[test]
    fn adding_a_watch_folder_skips_duplicates() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        assert!(add_watch_folder(&path, "D:/Downloads").unwrap());
        assert!(!add_watch_folder(&path, "D:/Downloads/").unwrap());
        assert!(!add_watch_folder(&path, r"D:\Downloads").unwrap());
        assert!(add_watch_folder(&path, " ").is_err());
        assert_eq!(load(&path).unwrap().watchers.len(), 1);
    }

    #[test]
    fn presets_are_saved_replaced_and_removed() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        init(&path, false).unwrap();
        assert!(load(&path).unwrap().presets.is_empty());
        save_preset(&path, "Kids", "{drive}/Kinder/{n}").unwrap();
        save_preset(&path, " Docs ", "/docs/{n}").unwrap();
        save_preset(&path, "kids", "/kids/{n}").unwrap();
        let s = load(&path).unwrap();
        assert_eq!(s.presets.len(), 2);
        assert_eq!(s.preset("KIDS").unwrap().format, "/kids/{n}");
        assert_eq!(s.preset("Docs").unwrap().name, "Docs");
        assert!(save_preset(&path, " ", "{n}").is_err());
        assert!(save_preset(&path, "x", " ").is_err());
        assert!(remove_preset(&path, "docs").unwrap());
        assert!(!remove_preset(&path, "docs").unwrap());
        assert_eq!(load(&path).unwrap().presets.len(), 1);
        let text = fs::read_to_string(&path).unwrap();
        assert!(text.contains("[drives]"), "the rest of the file stays");
    }

    #[test]
    fn subtitle_languages_are_iso_639_1() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        init(&path, false).unwrap();
        assert_eq!(load(&path).unwrap().subtitles.languages, ["de", "en"]);
        set(&path, "subtitles.languages", "German, eng,fr").unwrap();
        set(&path, "subtitles.api_key", "secret-key").unwrap();
        let s = load(&path).unwrap();
        assert_eq!(s.subtitles.languages, ["de", "en", "fr"]);
        assert!(!s.to_masked_toml().contains("secret-key"));
        assert!(set(&path, "subtitles.languages", "klingon").is_err());
    }

    #[test]
    fn drives_fall_back_unless_switched_off() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        init(&path, false).unwrap();
        set(&path, "drives.paths", "D:/a\nE:/b").unwrap();
        let s = load(&path).unwrap();
        assert_eq!(s.drives.fallbacks().0.len(), 2);
        assert_eq!(s.drives.fallbacks().1, 5_000_000_000);
        set(&path, "drives.fallback", "off").unwrap();
        set(&path, "drives.min_free_gb", "20").unwrap();
        let s = load(&path).unwrap();
        assert!(s.drives.fallbacks().0.is_empty());
        assert_eq!(s.drives.min_free_gb, 20);
        assert!(set(&path, "drives.min_free_gb", "lots").is_err());
        set(&path, "photos.event_gap_hours", "12").unwrap();
        assert_eq!(load(&path).unwrap().photos.event_gap_hours, 12);
        assert!(set(&path, "photos.event_gap_hours", "0").is_err());
        assert_eq!(Settings::default().drives, Drives::default());
    }

    #[test]
    fn drives_are_one_per_line() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        init(&path, false).unwrap();
        assert!(load(&path).unwrap().drives.paths.is_empty());
        set(&path, "drives.paths", "\\\\NAS\\Movies\n\n D:\\Media \n").unwrap();
        assert_eq!(
            load(&path).unwrap().drives.paths,
            vec!["\\\\NAS\\Movies", "D:\\Media"]
        );
        add_watch_folder(&path, "D:/in").unwrap();
        update_watch_folder(
            &path,
            &WatchFolder {
                drive: "D:\\Media".into(),
                ..WatchFolder::new("D:/in")
            },
        )
        .unwrap();
        assert_eq!(load(&path).unwrap().watchers[0].drive, "D:\\Media");
    }

    #[test]
    fn web_listen() {
        assert_eq!(Settings::default().web.listen, DEFAULT_LISTEN);
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        set(&path, "web.listen", "0.0.0.0:9000").unwrap();
        assert_eq!(load(&path).unwrap().web.listen, "0.0.0.0:9000");
        assert!(
            set(&path, "web.listen", "localhost")
                .unwrap_err()
                .0
                .contains("web.listen")
        );
    }

    #[test]
    fn set_adds_missing_table() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        fs::write(&path, "[general]\nlanguage = \"en\"\n").unwrap();
        set(&path, "tmdb.api_key", "k").unwrap();
        assert_eq!(load(&path).unwrap().tmdb.api_key, "k");
        fs::write(&path, "[broken\n").unwrap();
        assert!(
            set(&path, "tmdb.api_key", "k")
                .unwrap_err()
                .0
                .contains("invalid settings")
        );
    }
}
