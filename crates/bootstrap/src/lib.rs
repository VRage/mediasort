//! Composition root shared by all front ends (CLI, web): builds the rename use case from the
//! settings with the real adapters – local file system, release parser, ffprobe, TMDb or offline.

use std::fmt;
use std::path::{MAIN_SEPARATOR, PathBuf};
use std::sync::Arc;

use mediasort_application::archive::{ArchiveFileSystem, Unpacking};
use mediasort_application::history::HistoryService;
use mediasort_application::ports::{
    EpisodeResolver, FileSystem, Fingerprinter, MediaInspector, MediaServer, MetadataProvider,
    MovieResolver, PhotoEdit, TagReader,
};
use mediasort_application::postprocess::PostProcessor;
use mediasort_application::rename::{Formats, RenameService};
use mediasort_application::resolver::ParsedNameResolver;
use mediasort_application::resolver::{AnimeFirst, Fallback};
use mediasort_format::{Format, ParseError, RenderOptions};
use mediasort_infra::settings::{Refresh, Settings, WatchFolder};
use mediasort_infra::{
    ChromaprintFingerprinter, ExifEditor, ExifPhotos, FfprobeInspector, JsonlHistoryStore,
    LocalArchiveReader, LocalFileSystem, LoftyTagReader, LoftyTagWriter, ReleaseNameParser,
    ShellScriptRunner, SystemClock,
};
use mediasort_providers::acoustid::AcoustIdIdentifier;
use mediasort_providers::anilist::{AniListResolver, TitleLanguage};
use mediasort_providers::cache::FileResponseCache;
use mediasort_providers::http::{HttpClient, UreqHttpClient};
use mediasort_providers::media_server::{Jellyfin, Kodi, Plex};
use mediasort_providers::musicbrainz::MusicBrainzResolver;
use mediasort_providers::omdb::OmdbRatings;
use mediasort_providers::tmdb::{TmdbClient, TmdbEpisodeResolver};
use mediasort_providers::tmdb_meta::TmdbMetadata;
use mediasort_providers::tmdb_movie::TmdbMovieResolver;
use mediasort_providers::tvdb::{TvdbClient, TvdbEpisodeResolver};

pub const OFFLINE_NOTE: &str = "Offline: no TMDb API key set, titles and translations stay empty (mediasort config set tmdb.api_key <KEY>).";

/// Which kinds of media to rename.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Kind {
    /// Episodes with the series format, movies with the movie format.
    #[default]
    Auto,
    /// Only episodes (everything else is skipped).
    Series,
    /// Only movies (files with episode markers are skipped).
    Movie,
    /// Only music (audio files, named from their tags).
    Music,
    /// Only photos and videos, named by when they were taken.
    Photo,
}

impl std::str::FromStr for Kind {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "auto" => Ok(Kind::Auto),
            "series" | "tv" | "episode" => Ok(Kind::Series),
            "movie" | "movies" | "film" => Ok(Kind::Movie),
            "music" | "audio" | "song" => Ok(Kind::Music),
            "photo" | "photos" | "image" | "images" | "picture" | "pictures" => Ok(Kind::Photo),
            other => Err(format!(
                "unknown kind '{other}' (expected auto, series, movie, music or photo)"
            )),
        }
    }
}

/// Values that replace the settings for one run (command line options, unsaved UI input).
#[derive(Debug, Clone, Default)]
pub struct Overrides {
    pub series_format: Option<String>,
    pub movie_format: Option<String>,
    pub music_format: Option<String>,
    pub photo_format: Option<String>,
    /// Photo mode: tags and metadata removal for the renamed photos.
    pub photo_edit: PhotoEdit,
    pub ffprobe: Option<PathBuf>,
    /// Do not query online databases.
    pub offline: bool,
    pub no_media_info: bool,
    pub separator: Option<char>,
    pub kind: Kind,
    /// Folder for answers of online databases (see [`cache_dir`]); `None`: nothing is kept.
    pub cache_dir: Option<PathBuf>,
    /// Conflict handling instead of `rename.conflict` from the settings.
    pub conflict: Option<String>,
    /// Target drive for `{drive}` instead of the first of `drives.paths`.
    pub drive: Option<String>,
}

impl Overrides {
    /// These overrides for one watched folder: its kind, and its formats where these
    /// overrides have none (empty formats of the folder = from the settings).
    /// A format preset of the folder applies to every kind it has no own format for.
    pub fn for_watch_folder(
        mut self,
        folder: &WatchFolder,
        settings: &Settings,
    ) -> Result<Self, String> {
        self.kind = folder.kind.parse()?;
        let preset = match folder.preset.trim() {
            "" => None,
            name => Some(
                settings
                    .preset(name)
                    .ok_or_else(|| format!("there is no format preset '{name}'"))?
                    .format
                    .clone(),
            ),
        };
        let pick = |f: &String| (!f.trim().is_empty()).then(|| f.clone()).or(preset.clone());
        self.series_format = self.series_format.or_else(|| pick(&folder.series_format));
        self.movie_format = self.movie_format.or_else(|| pick(&folder.movie_format));
        self.music_format = self.music_format.or_else(|| pick(&folder.music_format));
        self.photo_format = self.photo_format.or_else(|| pick(&folder.photo_format));
        if self.photo_edit.is_empty() {
            self.photo_edit = PhotoEdit {
                remove_location: folder.remove_location,
                remove_private: folder.remove_private,
                tags: split_tags(&folder.photo_tags),
            };
        }
        let pick = |f: &String| (!f.trim().is_empty()).then(|| f.clone());
        self.drive = self.drive.or_else(|| pick(&folder.drive));
        Ok(self)
    }
}

/// `Urlaub, Familie` → `["Urlaub", "Familie"]`
pub fn split_tags(tags: &str) -> Vec<String> {
    let mut list: Vec<String> = Vec::new();
    for tag in tags
        .split([',', ';'])
        .map(str::trim)
        .filter(|t| !t.is_empty())
    {
        if !list.iter().any(|t| t.eq_ignore_ascii_case(tag)) {
            list.push(tag.to_string());
        }
    }
    list
}

/// A format that does not parse; `kind` is "series", "movie", "music" or "photo".
#[derive(Debug, Clone, PartialEq)]
pub struct FormatError {
    pub kind: &'static str,
    pub format: String,
    pub error: ParseError,
}

impl fmt::Display for FormatError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} format: {}", self.kind, self.error)
    }
}

impl std::error::Error for FormatError {}

/// Everything needed to plan and execute renames.
pub struct Setup {
    pub service: RenameService,
    pub formats: Formats,
    pub options: RenderOptions,
    /// Steps after renaming (playlists, user scripts …), per category.
    pub post: PostProcessor,
    /// The lookups the service uses (also for listing other matches).
    pub episodes: Arc<dyn EpisodeResolver>,
    pub movies: Arc<dyn MovieResolver>,
    /// Set when running offline without being asked to (no API key).
    pub note: Option<&'static str>,
    /// The file system the service uses (archives as folders, when enabled); watchers list and
    /// check files with it.
    pub fs: Arc<dyn FileSystem>,
    /// The archives as folders, when enabled (also unpacks archives inside archives).
    pub archives: Option<Arc<ArchiveFileSystem>>,
    /// Photo mode: what is changed in the renamed photos (kept with a preview for applying it).
    pub photo_edit: PhotoEdit,
}

/// `post` changing the metadata of renamed photos (tags, location, private data); what is
/// replaced is kept in `originals` for undo.
pub fn with_photo_edit(
    post: PostProcessor,
    edit: PhotoEdit,
    originals: Option<PathBuf>,
) -> PostProcessor {
    post.with_photo_edit(Arc::new(ExifEditor::new(originals)), edit)
}

/// Lets the post-processor write tags the user changed; what is replaced is kept next to the
/// settings file (`music-originals`) for undo.
pub fn with_tag_writer(post: PostProcessor, config_path: &std::path::Path) -> PostProcessor {
    let originals = config_path
        .parent()
        .unwrap_or(std::path::Path::new("."))
        .join("music-originals");
    post.with_tag_writer(Arc::new(LoftyTagWriter::new(Some(originals))))
}

/// Where the original metadata of changed photos is kept: `photo-originals` next to the
/// settings file.
pub fn photo_originals_dir(config_path: &std::path::Path) -> PathBuf {
    config_path
        .parent()
        .unwrap_or(std::path::Path::new("."))
        .join("photo-originals")
}

fn parse(kind: &'static str, format: String) -> Result<Format, FormatError> {
    Format::parse(&format).map_err(|error| FormatError {
        kind,
        format,
        error,
    })
}

/// The rename history, stored as `history.jsonl` next to the settings file.
pub fn history(config_path: &std::path::Path) -> HistoryService {
    HistoryService::new(
        Arc::new(JsonlHistoryStore::next_to(config_path)),
        Arc::new(LocalFileSystem),
        Arc::new(SystemClock),
    )
    .with_photo_editor(Arc::new(ExifEditor::default()))
}

/// Where answers of online databases are kept: `cache` next to the settings file.
pub fn cache_dir(config_path: &std::path::Path) -> PathBuf {
    config_path
        .parent()
        .unwrap_or(std::path::Path::new("."))
        .join("cache")
}

/// MusicBrainz answers rarely change; a month keeps repeated previews fast.
const MUSICBRAINZ_CACHE_AGE: std::time::Duration = std::time::Duration::from_secs(30 * 24 * 3600);

/// True if a TMDb lookup will be used.
pub fn online(settings: &Settings, overrides: &Overrides) -> bool {
    !overrides.offline && settings.has_tmdb_key()
}

pub fn compose(settings: &Settings, overrides: &Overrides) -> Result<Setup, FormatError> {
    let series = overrides
        .series_format
        .clone()
        .unwrap_or_else(|| settings.formats.series.clone());
    let movie = overrides
        .movie_format
        .clone()
        .unwrap_or_else(|| settings.formats.movie.clone());
    let music = overrides
        .music_format
        .clone()
        .unwrap_or_else(|| settings.formats.music.clone());
    let (series, movie, music) = (
        parse("series", series)?,
        parse("movie", movie)?,
        parse("music", music)?,
    );
    let photo = overrides
        .photo_format
        .clone()
        .unwrap_or_else(|| settings.formats.photo.clone());
    let formats = match overrides.kind {
        Kind::Auto => Formats::new(Some(series), Some(movie)).with_music(Some(music)),
        Kind::Series => Formats::new(Some(series), None),
        Kind::Movie => Formats::new(None, Some(movie)),
        Kind::Music => Formats::new(None, None).with_music(Some(music)),
        Kind::Photo => Formats::photos(parse("photo", photo)?),
    };

    let mut metadata: Option<Arc<dyn MetadataProvider>> = None;
    let (episodes, movies, note): (Arc<dyn EpisodeResolver>, Arc<dyn MovieResolver>, _) =
        if online(settings, overrides) {
            let client = TmdbClient::new(
                Arc::new(UreqHttpClient::new()),
                settings.tmdb.api_key.clone(),
            );
            let tmdb: Arc<dyn MetadataProvider> =
                Arc::new(TmdbMetadata::new(client.clone(), settings.language()));
            let omdb_key = settings.omdb.api_key.trim();
            metadata = Some(if omdb_key.is_empty() {
                tmdb
            } else {
                Arc::new(OmdbRatings::new(
                    tmdb,
                    Arc::new(UreqHttpClient::new()),
                    omdb_key,
                ))
            });
            (
                Arc::new(TmdbEpisodeResolver::new(
                    client.clone(),
                    settings.language(),
                    settings.localize(),
                )),
                Arc::new(TmdbMovieResolver::new(
                    client,
                    settings.language(),
                    settings.localize(),
                )),
                None,
            )
        } else {
            (
                Arc::new(ParsedNameResolver),
                Arc::new(ParsedNameResolver),
                (!overrides.offline).then_some(OFFLINE_NOTE),
            )
        };
    let tvdb_key = settings.tvdb.api_key.trim();
    let episodes: Arc<dyn EpisodeResolver> = if tvdb_key.is_empty() || overrides.offline {
        episodes
    } else {
        let tvdb: Arc<dyn EpisodeResolver> = Arc::new(TvdbEpisodeResolver::new(
            TvdbClient::new(
                Arc::new(UreqHttpClient::new()),
                tvdb_key,
                &settings.tvdb.pin,
            ),
            settings.language(),
            settings.localize(),
        ));
        if online(settings, overrides) {
            Arc::new(Fallback::new(episodes, tvdb))
        } else {
            tvdb
        }
    };
    let episodes: Arc<dyn EpisodeResolver> = if settings.anime.uses_anilist() && !overrides.offline
    {
        let title = if settings.anime.title.eq_ignore_ascii_case("english") {
            TitleLanguage::English
        } else {
            TitleLanguage::Romaji
        };
        let anilist = AniListResolver::new(Arc::new(UreqHttpClient::new()), title);
        Arc::new(AnimeFirst::new(Arc::new(anilist), episodes))
    } else {
        episodes
    };
    let local: Arc<dyn FileSystem> = Arc::new(LocalFileSystem);
    let archives = settings.archives.enabled.then(|| {
        Arc::new(ArchiveFileSystem::new(
            local.clone(),
            Arc::new(LocalArchiveReader),
            std::env::temp_dir().join("mediasort"),
        ))
    });
    let fs: Arc<dyn FileSystem> = match &archives {
        Some(archives) => archives.clone(),
        None => local,
    };
    let archive_fs = archives.clone();
    // Tags, fingerprints and media info of files inside archives come from a temporary copy.
    let tags: Arc<dyn TagReader> = Arc::new(LoftyTagReader);
    let tags: Arc<dyn TagReader> = match &archives {
        Some(a) => Arc::new(Unpacking::new(a.clone(), tags)),
        None => tags,
    };
    let mut service = RenameService::new(fs.clone(), Arc::new(ReleaseNameParser), episodes.clone())
        .with_movie_resolver(movies.clone())
        .with_tag_reader(tags)
        .with_photo_reader(Arc::new(ExifPhotos), &settings.general.language)
        .with_event_gap(settings.photos.event_gap_hours)
        .with_conflict(
            overrides
                .conflict
                .as_deref()
                .unwrap_or(&settings.rename.conflict)
                .parse()
                .unwrap_or_default(),
        )
        .with_drives(
            overrides
                .drive
                .clone()
                .filter(|d| !d.trim().is_empty())
                .or_else(|| settings.drives.default_drive()),
            settings.drives.fallbacks().0,
            settings.drives.fallbacks().1,
        );
    if settings.musicbrainz.enabled && !overrides.offline {
        let mut musicbrainz = MusicBrainzResolver::new(Arc::new(UreqHttpClient::new()));
        if let Some(dir) = &overrides.cache_dir {
            musicbrainz = musicbrainz.with_cache(Arc::new(FileResponseCache::new(
                dir.join("musicbrainz"),
                MUSICBRAINZ_CACHE_AGE,
            )));
        }
        service = service.with_track_resolver(Arc::new(musicbrainz));
    }
    let acoustid_key = settings.acoustid.api_key.trim();
    if !acoustid_key.is_empty() && !overrides.offline {
        service = service.with_audio_identifier(Arc::new(AcoustIdIdentifier::new(
            Arc::new(UreqHttpClient::new()),
            match &archives {
                Some(a) => Arc::new(Unpacking::new(
                    a.clone(),
                    Arc::new(ChromaprintFingerprinter) as Arc<dyn Fingerprinter>,
                )),
                None => Arc::new(ChromaprintFingerprinter),
            },
            acoustid_key,
        )));
    }
    if !overrides.no_media_info {
        let ffprobe = overrides
            .ffprobe
            .clone()
            .unwrap_or_else(|| PathBuf::from(&settings.ffprobe.path));
        let ffprobe: Arc<dyn MediaInspector> = Arc::new(FfprobeInspector::new(ffprobe));
        service = service.with_inspector(match &archives {
            Some(a) => Arc::new(Unpacking::new(a.clone(), ffprobe)),
            None => ffprobe,
        });
    }
    let options = RenderOptions {
        separator: overrides.separator.unwrap_or(MAIN_SEPARATOR),
    };
    let mut post = PostProcessor::new(Arc::new(LocalFileSystem), settings.postprocess.to_config())
        .with_runner(Arc::new(ShellScriptRunner))
        .with_archive_deletion(settings.archives.enabled && settings.archives.delete)
        .with_servers(media_servers(&settings.refresh))
        .with_file_mode(
            settings
                .chmod
                .bits()
                .unwrap_or(mediasort_application::postprocess::DEFAULT_FILE_MODE),
        );
    if let Some(metadata) = metadata {
        post = post.with_metadata(metadata);
    }
    let photo_edit = if overrides.kind == Kind::Photo {
        overrides.photo_edit.clone()
    } else {
        PhotoEdit::default()
    };
    // The cache is next to the settings file, too.
    let originals = overrides.cache_dir.as_deref().map(photo_originals_dir);
    post = with_photo_edit(post, photo_edit.clone(), originals);
    let subs = &settings.subtitles;
    if !subs.api_key.trim().is_empty() {
        let provider = mediasort_providers::opensubtitles::OpenSubtitles::new(
            Arc::new(UreqHttpClient::new()),
            &subs.api_key,
            Some((subs.username.clone(), subs.password.clone())),
        );
        post = post.with_subtitles(
            Arc::new(provider),
            subs.languages.clone(),
            subs.hearing_impaired,
        );
    }
    Ok(Setup {
        service,
        formats,
        options,
        post,
        episodes,
        movies,
        note,
        fs,
        archives: archive_fs,
        photo_edit,
    })
}

/// The media servers that have a URL in the settings.
pub fn media_servers(refresh: &Refresh) -> Vec<Arc<dyn MediaServer>> {
    let http: Arc<dyn HttpClient> = Arc::new(UreqHttpClient::new());
    let mut servers: Vec<Arc<dyn MediaServer>> = Vec::new();
    if !refresh.jellyfin_url.trim().is_empty() {
        servers.push(Arc::new(Jellyfin::new(
            http.clone(),
            &refresh.jellyfin_url,
            &refresh.jellyfin_key,
        )));
    }
    if !refresh.plex_url.trim().is_empty() {
        servers.push(Arc::new(Plex::new(
            http.clone(),
            &refresh.plex_url,
            &refresh.plex_token,
        )));
    }
    if !refresh.kodi_url.trim().is_empty() {
        servers.push(Arc::new(Kodi::new(
            http,
            &refresh.kodi_url,
            &refresh.kodi_user,
            &refresh.kodi_password,
        )));
    }
    servers
}

#[cfg(test)]
mod tests {
    #[test]
    fn media_servers_come_from_the_urls() {
        let mut refresh = super::Refresh::default();
        assert!(super::media_servers(&refresh).is_empty());
        refresh.plex_url = "http://plex:32400".into();
        refresh.kodi_url = "kodi:8080".into();
        let names: Vec<String> = super::media_servers(&refresh)
            .iter()
            .map(|s| s.name())
            .collect();
        assert_eq!(names, vec!["Plex", "Kodi"]);
    }

    use super::*;
    use std::fs;

    #[test]
    fn watch_folder_sets_kind_and_missing_formats() {
        let folder = WatchFolder {
            kind: "series".into(),
            series_format: "{n}".into(),
            movie_format: "{n} ({y})".into(),
            ..WatchFolder::new("D:/in")
        };
        let o = Overrides {
            movie_format: Some("given".into()),
            ..Default::default()
        }
        .for_watch_folder(&folder, &Settings::default())
        .unwrap();
        assert_eq!(o.kind, Kind::Series);
        assert_eq!(o.series_format.as_deref(), Some("{n}"));
        assert_eq!(o.movie_format.as_deref(), Some("given"));
        assert_eq!(o.music_format, None);
        let bad = WatchFolder {
            kind: "anime".into(),
            ..WatchFolder::new("D:/in")
        };
        assert!(
            Overrides::default()
                .for_watch_folder(&bad, &Settings::default())
                .is_err()
        );
        let mut settings = Settings::default();
        settings.presets.push(mediasort_infra::settings::Preset {
            name: "Kids".into(),
            format: "/kids/{n}".into(),
        });
        let with_preset = WatchFolder {
            preset: "kids".into(),
            movie_format: "/own/{n}".into(),
            ..WatchFolder::new("D:/in")
        };
        let o = Overrides::default()
            .for_watch_folder(&with_preset, &settings)
            .unwrap();
        assert_eq!(o.series_format.as_deref(), Some("/kids/{n}"));
        assert_eq!(
            o.movie_format.as_deref(),
            Some("/own/{n}"),
            "own formats win"
        );
        assert_eq!(o.music_format.as_deref(), Some("/kids/{n}"));
        let missing = WatchFolder {
            preset: "Gone".into(),
            ..WatchFolder::new("D:/in")
        };
        let error = Overrides::default()
            .for_watch_folder(&missing, &settings)
            .unwrap_err();
        assert!(error.contains("Gone"), "{error}");
    }

    #[test]
    fn composes_from_settings_and_overrides() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("Dark.S01E02.mkv"), b"x").unwrap();
        let settings = Settings::default();
        let overrides = Overrides {
            series_format: Some("{n} {s00e00}".into()),
            no_media_info: true,
            separator: Some('/'),
            ..Default::default()
        };
        let setup = compose(&settings, &overrides).unwrap();
        assert_eq!(setup.note, Some(OFFLINE_NOTE));
        let plan = setup
            .service
            .plan(&[dir.path().to_path_buf()], &setup.formats, &setup.options);
        assert_eq!(plan.len(), 1);
        assert!(format!("{:?}", plan[0].outcome).contains("Dark S01E02.mkv"));
        assert_eq!(
            plan[0].category,
            Some(mediasort_application::rename::Category::Series)
        );
        assert!(setup.post.config().series.is_empty());
    }

    #[test]
    fn offline_and_online() {
        let mut settings = Settings::default();
        let offline = Overrides {
            offline: true,
            ..Default::default()
        };
        assert_eq!(compose(&settings, &offline).unwrap().note, None);
        assert!(!online(&settings, &Overrides::default()));
        settings.tmdb.api_key = "k".into();
        assert!(online(&settings, &Overrides::default()));
        assert!(!online(&settings, &offline));
        assert_eq!(
            compose(&settings, &Overrides::default()).unwrap().note,
            None
        );
    }

    #[test]
    fn kind_restricts_formats() {
        assert_eq!("TV".parse::<Kind>(), Ok(Kind::Series));
        assert_eq!("film".parse::<Kind>(), Ok(Kind::Movie));
        assert_eq!("auto".parse::<Kind>(), Ok(Kind::Auto));
        assert_eq!("Music".parse::<Kind>(), Ok(Kind::Music));
        assert!("books".parse::<Kind>().is_err());
        let settings = Settings::default();
        let series = compose(
            &settings,
            &Overrides {
                kind: Kind::Series,
                ..Default::default()
            },
        )
        .unwrap();
        assert!(series.formats.series.is_some() && series.formats.movie.is_none());
        let movie = compose(
            &settings,
            &Overrides {
                kind: Kind::Movie,
                ..Default::default()
            },
        )
        .unwrap();
        assert!(movie.formats.series.is_none() && movie.formats.movie.is_some());
        assert!(movie.formats.music.is_none());
        let music = compose(
            &settings,
            &Overrides {
                kind: Kind::Music,
                ..Default::default()
            },
        )
        .unwrap();
        assert!(music.formats.series.is_none() && music.formats.movie.is_none());
        assert!(music.formats.music.is_some());
        let auto = compose(&settings, &Overrides::default()).unwrap();
        assert!(auto.formats.music.is_some());
        let err = compose(
            &settings,
            &Overrides {
                music_format: Some("{t".into()),
                ..Default::default()
            },
        )
        .err()
        .unwrap();
        assert_eq!(err.kind, "music");
    }

    #[test]
    fn invalid_formats_name_their_kind() {
        let settings = Settings::default();
        let err = compose(
            &settings,
            &Overrides {
                movie_format: Some("{n".into()),
                ..Default::default()
            },
        )
        .err()
        .unwrap();
        assert_eq!(err.kind, "movie");
        assert_eq!(err.format, "{n");
        assert!(err.to_string().starts_with("movie format: "));
        let err = compose(
            &settings,
            &Overrides {
                series_format: Some("{".into()),
                ..Default::default()
            },
        )
        .err()
        .unwrap();
        assert_eq!(err.kind, "series");
    }
}
