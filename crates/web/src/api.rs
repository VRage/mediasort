//! JSON API: thin handlers that translate HTTP to the use cases (the "view model" layer).

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{MAIN_SEPARATOR, Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};

use axum::Json;
use axum::extract::{Path as AxumPath, Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use mediasort_application::history::{HistoryService, UndoStatus};
use mediasort_application::media_files::media_kind;
use mediasort_application::naming::Edit;
use mediasort_application::ports::PhotoEdit;
use mediasort_application::postprocess::{BUILTINS, PostReport, kept_folders};
use mediasort_application::preview::{
    check_format, preview_episode, preview_movie, preview_photo, preview_track,
};
use mediasort_application::rename::{
    Category, ExecProgress, ExecResult, Match, PlanItem, PlanOutcome, PlanProgress, RenameAction,
    match_key,
};
use mediasort_application::samples::{
    SampleOptions, sample_episode, sample_movie, sample_photo, sample_track,
};
use mediasort_bootstrap::{Kind, Overrides, compose, online, split_tags};
use mediasort_domain::Language;
use mediasort_format::{ParseError, RenderOptions, Rendered};
use mediasort_infra::settings::{self, PostProcess, Script, Settings, WatchFolder};
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::watcher::{LogEntry, WatcherStatus};
use crate::{AppState, MAX_PLANS, StoredPlan};

pub struct ApiError(StatusCode, String);

impl ApiError {
    fn bad_request(message: impl Into<String>) -> Self {
        Self(StatusCode::BAD_REQUEST, message.into())
    }

    fn internal(message: impl Into<String>) -> Self {
        Self(StatusCode::INTERNAL_SERVER_ERROR, message.into())
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        (self.0, Json(json!({ "error": self.1 }))).into_response()
    }
}

type ApiResult<T> = Result<Json<T>, ApiError>;

pub(crate) fn load_settings(state: &AppState) -> Result<Settings, ApiError> {
    settings::load(&state.config_path).map_err(|e| ApiError::internal(e.to_string()))
}

/// Runs blocking work (file system, ffprobe, TMDb) off the async executor.
async fn blocking<T: Send + 'static>(
    f: impl FnOnce() -> T + Send + 'static,
) -> Result<T, ApiError> {
    tokio::task::spawn_blocking(f)
        .await
        .map_err(|e| ApiError::internal(e.to_string()))
}

// ---- status ----

#[derive(Serialize)]
pub struct StatusView {
    version: &'static str,
    config_path: String,
    config_exists: bool,
    online: bool,
    watcher: WatcherStatus,
}

pub async fn status(State(state): State<Arc<AppState>>) -> ApiResult<StatusView> {
    let settings = load_settings(&state)?;
    Ok(Json(StatusView {
        version: env!("CARGO_PKG_VERSION"),
        config_path: state.config_path.display().to_string(),
        config_exists: state.config_path.exists(),
        online: online(&settings, &Overrides::default()),
        watcher: state.watcher.status(&settings),
    }))
}

// ---- settings ----

#[derive(Serialize)]
pub struct SettingsView {
    config_path: String,
    exists: bool,
    language: String,
    localize: Vec<String>,
    series_format: String,
    movie_format: String,
    music_format: String,
    photo_format: String,
    /// Masked (`****1234`); the key itself never leaves the server.
    tmdb_key: String,
    has_tmdb_key: bool,
    musicbrainz: bool,
    archives: bool,
    delete_archives: bool,
    has_acoustid_key: bool,
    has_tvdb_key: bool,
    has_tvdb_pin: bool,
    has_omdb_key: bool,
    has_subtitles_key: bool,
    subtitles_user: String,
    has_subtitles_password: bool,
    subtitles_languages: Vec<String>,
    subtitles_hearing_impaired: bool,
    conflict: String,
    anime_source: String,
    anime_title: String,
    ffprobe: String,
    listen: String,
    has_password: bool,
    jellyfin_url: String,
    has_jellyfin_key: bool,
    plex_url: String,
    has_plex_token: bool,
    kodi_url: String,
    kodi_user: String,
    has_kodi_password: bool,
    chmod: String,
    /// Target drives for `{drive}`; the first is the default.
    drives: Vec<String>,
    drives_fallback: bool,
    drives_min_free_gb: u64,
    /// Photos: hours without a photo that end an event.
    event_gap_hours: u32,
    presets: Vec<settings::Preset>,
}

fn settings_view(state: &AppState, s: &Settings) -> SettingsView {
    SettingsView {
        config_path: state.config_path.display().to_string(),
        exists: state.config_path.exists(),
        language: s.general.language.clone(),
        localize: s.general.localize.clone(),
        series_format: s.formats.series.clone(),
        movie_format: s.formats.movie.clone(),
        music_format: s.formats.music.clone(),
        photo_format: s.formats.photo.clone(),
        tmdb_key: s.masked().tmdb.api_key,
        has_tmdb_key: s.has_tmdb_key(),
        musicbrainz: s.musicbrainz.enabled,
        archives: s.archives.enabled,
        delete_archives: s.archives.delete,
        has_acoustid_key: !s.acoustid.api_key.trim().is_empty(),
        has_tvdb_key: !s.tvdb.api_key.trim().is_empty(),
        has_tvdb_pin: !s.tvdb.pin.trim().is_empty(),
        has_omdb_key: !s.omdb.api_key.trim().is_empty(),
        has_subtitles_key: !s.subtitles.api_key.trim().is_empty(),
        subtitles_user: s.subtitles.username.clone(),
        has_subtitles_password: !s.subtitles.password.is_empty(),
        subtitles_languages: s.subtitles.languages.clone(),
        subtitles_hearing_impaired: s.subtitles.hearing_impaired,
        conflict: s.rename.conflict.clone(),
        anime_source: s.anime.source.clone(),
        anime_title: s.anime.title.clone(),
        ffprobe: s.ffprobe.path.clone(),
        listen: s.web.listen.clone(),
        has_password: !s.web.password.is_empty(),
        jellyfin_url: s.refresh.jellyfin_url.clone(),
        has_jellyfin_key: !s.refresh.jellyfin_key.trim().is_empty(),
        plex_url: s.refresh.plex_url.clone(),
        has_plex_token: !s.refresh.plex_token.trim().is_empty(),
        kodi_url: s.refresh.kodi_url.clone(),
        kodi_user: s.refresh.kodi_user.clone(),
        has_kodi_password: !s.refresh.kodi_password.is_empty(),
        chmod: s.chmod.mode.clone(),
        drives: s.drives.paths.clone(),
        drives_fallback: s.drives.fallback,
        drives_min_free_gb: s.drives.min_free_gb,
        event_gap_hours: s.photos.event_gap_hours,
        presets: s.presets.clone(),
    }
}

#[derive(Deserialize)]
pub struct PresetRequest {
    name: String,
    #[serde(default)]
    format: String,
}

/// Saves a format preset (a preset with the same name is replaced); answers all presets.
pub async fn save_preset(
    State(state): State<Arc<AppState>>,
    Json(req): Json<PresetRequest>,
) -> ApiResult<Vec<settings::Preset>> {
    check_format(&req.format).map_err(|e| ApiError::bad_request(e.to_string()))?;
    settings::save_preset(&state.config_path, &req.name, &req.format)
        .map_err(|e| ApiError::bad_request(e.to_string()))?;
    Ok(Json(load_settings(&state)?.presets))
}

/// Removes a format preset unless a watched folder uses it.
pub async fn remove_preset(
    State(state): State<Arc<AppState>>,
    Json(req): Json<PresetRequest>,
) -> ApiResult<Vec<settings::Preset>> {
    let s = load_settings(&state)?;
    if let Some(w) = s
        .watch_folders()
        .iter()
        .find(|w| w.preset.trim().eq_ignore_ascii_case(req.name.trim()))
    {
        return Err(ApiError::bad_request(format!(
            "{} uses the preset '{}': choose another format there first",
            w.folder,
            req.name.trim()
        )));
    }
    if !settings::remove_preset(&state.config_path, &req.name)
        .map_err(|e| ApiError::bad_request(e.to_string()))?
    {
        return Err(ApiError::bad_request(format!(
            "there is no preset '{}'",
            req.name.trim()
        )));
    }
    Ok(Json(load_settings(&state)?.presets))
}

pub async fn get_settings(State(state): State<Arc<AppState>>) -> ApiResult<SettingsView> {
    let s = load_settings(&state)?;
    Ok(Json(settings_view(&state, &s)))
}

/// Changes settings: `{ "tmdb.api_key": "...", "web.listen": "0.0.0.0:8080", ... }`.
pub async fn put_settings(
    State(state): State<Arc<AppState>>,
    Json(changes): Json<HashMap<String, String>>,
) -> ApiResult<SettingsView> {
    let mut keys: Vec<_> = changes.keys().cloned().collect();
    keys.sort();
    for key in keys {
        settings::set(&state.config_path, &key, &changes[&key])
            .map_err(|e| ApiError::bad_request(e.to_string()))?;
    }
    get_settings(State(state)).await
}

// ---- formats ----

#[derive(Deserialize)]
pub struct FormatRequest {
    format: String,
}

#[derive(Serialize, Default)]
pub struct CheckView {
    ok: bool,
    error: Option<String>,
    /// Character column of the error.
    column: Option<usize>,
}

fn check_view(format: &str, error: &ParseError) -> CheckView {
    CheckView {
        ok: false,
        error: Some(error.to_string()),
        column: error
            .position()
            .map(|p| format[..p.min(format.len())].chars().count()),
    }
}

pub async fn check(Json(req): Json<FormatRequest>) -> Json<CheckView> {
    Json(match check_format(&req.format) {
        Ok(()) => CheckView {
            ok: true,
            ..Default::default()
        },
        Err(e) => check_view(&req.format, &e),
    })
}

#[derive(Deserialize)]
pub struct PreviewRequest {
    format: String,
    /// "episode", "movie" or "music"
    kind: String,
    #[serde(default)]
    german_audio: bool,
    #[serde(default)]
    part: Option<u32>,
    #[serde(default)]
    subtitle: Option<String>,
    /// Target drive for `{drive}`.
    #[serde(default)]
    drive: Option<String>,
    /// Month names of `{monthName}`.
    #[serde(default)]
    language: Option<String>,
}

#[derive(Clone, Serialize)]
pub struct BlockView {
    block: String,
    error: String,
}

#[derive(Serialize)]
pub struct PreviewView {
    check: CheckView,
    path: Option<String>,
    empty_blocks: Vec<BlockView>,
    /// Set when the file name part renders empty (files would be skipped).
    warning: Option<String>,
}

fn blocks(rendered: &Rendered) -> Vec<BlockView> {
    rendered
        .failures
        .iter()
        .map(|f| BlockView {
            block: format!("{{{}}}", f.source),
            error: f.error.to_string(),
        })
        .collect()
}

pub async fn preview(
    State(state): State<Arc<AppState>>,
    Json(req): Json<PreviewRequest>,
) -> ApiResult<PreviewView> {
    let subtitle = match req.subtitle.as_deref().filter(|s| !s.is_empty()) {
        Some(code) => Some(
            Language::find(code)
                .ok_or_else(|| ApiError::bad_request(format!("unknown language '{code}'")))?,
        ),
        None => None,
    };
    let options = SampleOptions {
        german_audio: req.german_audio,
        part: req.part,
        subtitle,
    };
    let render = RenderOptions {
        separator: MAIN_SEPARATOR,
    };
    let rendered = match req.kind.as_str() {
        "episode" => {
            let (e, m, mut f) = sample_episode(options);
            f.drive = req.drive.clone();
            preview_episode(&req.format, e, Some(m), f, &render)
        }
        "movie" => {
            let (mv, m, mut f) = sample_movie(options);
            f.drive = req.drive.clone();
            preview_movie(&req.format, mv, Some(m), f, &render)
        }
        "music" => {
            let (t, m, mut f) = sample_track(options);
            f.drive = req.drive.clone();
            preview_track(&req.format, t, Some(m), f, &render)
        }
        "photo" => {
            let (p, mut f) = sample_photo();
            f.drive = req.drive.clone();
            // Month names in the metadata language of the settings.
            let language = match req.language.clone() {
                Some(l) => l,
                None => load_settings(&state)?.general.language,
            };
            preview_photo(&req.format, p, &language, f, &render)
        }
        other => {
            return Err(ApiError::bad_request(format!(
                "unknown kind '{other}' (episode, movie, music or photo)"
            )));
        }
    };
    let extension = match (req.kind.as_str(), subtitle.is_some()) {
        ("music", _) => "flac",
        ("photo", _) => "heic",
        (_, true) => "srt",
        _ => "mkv",
    };
    Ok(Json(match rendered {
        Ok(r) => PreviewView {
            check: CheckView {
                ok: true,
                ..Default::default()
            },
            path: Some(match &r.path {
                p if p.is_empty() => String::new(),
                p => format!("{p}.{extension}"),
            }),
            empty_blocks: blocks(&r),
            warning: r.missing_file_name.then(|| {
                "No file name: the part after the last / or \\ is empty, files are skipped. \
                 Music titles are {t}, the original name is {fn}."
                    .to_string()
            }),
        },
        Err(e) => PreviewView {
            check: check_view(&req.format, &e),
            path: None,
            empty_blocks: vec![],
            warning: None,
        },
    }))
}

// ---- rename: plan, then apply ----

#[derive(Deserialize)]
pub struct PlanRequest {
    inputs: Vec<String>,
    #[serde(default)]
    series_format: Option<String>,
    #[serde(default)]
    movie_format: Option<String>,
    #[serde(default)]
    offline: bool,
    /// auto (default), series or movie
    #[serde(default)]
    kind: Option<String>,
    /// Matches the user picked instead of the search result.
    #[serde(default)]
    matches: Vec<MatchPick>,
    /// Target drive for `{drive}` (empty: the first of the Formats tab).
    #[serde(default)]
    drive: Option<String>,
    /// One format for every file of this run instead of the saved ones ("Custom format").
    #[serde(default)]
    custom_format: Option<String>,
    /// Changes made in an earlier preview of the same files.
    #[serde(default)]
    edits: Vec<SourceEdit>,
    /// Photo mode: keywords added to every photo (comma-separated).
    #[serde(default)]
    photo_tags: Option<String>,
    /// Photo mode: remove the GPS position.
    #[serde(default)]
    remove_location: bool,
    /// Photo mode: remove serial numbers, owner, maker notes …
    #[serde(default)]
    remove_private: bool,
}

#[derive(Deserialize)]
pub struct TryRequest {
    #[serde(flatten)]
    plan: PlanRequest,
    /// The file to name; without it the first media file of the inputs.
    #[serde(default)]
    source: Option<String>,
}

#[derive(Serialize)]
pub struct TryView {
    /// Media files to choose from (the first [`MAX_TRY_FILES`]); only without `source`.
    files: Vec<String>,
    /// The result; `null` when the inputs have no media file.
    item: Option<ItemView>,
}

const MAX_TRY_FILES: usize = 200;

#[derive(Deserialize)]
pub struct MatchPick {
    /// series or movie
    kind: String,
    /// The title from the file name (`matched.query` of the item).
    query: String,
    /// TMDb id.
    id: u64,
}

#[derive(Clone, Serialize)]
pub struct MatchView {
    kind: &'static str,
    title: String,
    year: Option<i32>,
    id: Option<u64>,
    query: String,
    query_year: Option<i32>,
}

impl From<&Match> for MatchView {
    fn from(m: &Match) -> Self {
        Self {
            kind: m.category.as_str(),
            title: m.title.clone(),
            year: m.year,
            id: m.id,
            query: m.query.clone(),
            query_year: m.query_year,
        }
    }
}

/// Changes to the name of a file (see [`Edit`]).
#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct EditBody {
    bindings: BTreeMap<String, String>,
    name: Option<String>,
    folder: Option<String>,
    tags: bool,
}

impl From<&Edit> for EditBody {
    fn from(e: &Edit) -> Self {
        Self {
            bindings: e.bindings.clone(),
            name: e.name.clone(),
            folder: e.folder.clone(),
            tags: e.tags,
        }
    }
}

impl From<EditBody> for Edit {
    fn from(e: EditBody) -> Self {
        Self {
            bindings: e.bindings,
            name: e.name,
            folder: e.folder,
            tags: e.tags,
        }
    }
}

#[derive(Deserialize)]
pub struct SourceEdit {
    source: String,
    edit: EditBody,
}

#[derive(Clone, Serialize)]
pub struct ItemView {
    source: String,
    target: Option<String>,
    /// rename or skip
    status: &'static str,
    reason: Option<String>,
    warnings: Vec<String>,
    empty_blocks: Vec<BlockView>,
    /// Other file (cover, nfo …): not ticked by default.
    extra: bool,
    /// The series or movie the file was matched with.
    matched: Option<MatchView>,
    /// The target exists and is replaced: why.
    replaces: Option<String>,
    /// Changes of the user to this file.
    edit: Option<EditBody>,
    /// Changed values are written into the tags of the file.
    writes_tags: bool,
}

#[derive(Clone, Serialize)]
pub struct PlanView {
    id: u64,
    note: Option<&'static str>,
    items: Vec<ItemView>,
    /// Archives holding archives (a split RAR in a tar): unpack them with
    /// `POST /api/archives/unpack` to rename what is inside.
    nested: Vec<String>,
}

/// Archives with archives inside, from the files of a plan.
fn nested_archives(items: &[PlanItem]) -> Vec<String> {
    let outer: std::collections::BTreeSet<PathBuf> = items
        .iter()
        .filter_map(|i| mediasort_application::archive::archive_of(&i.source))
        .filter(|(_, inside)| mediasort_application::archive::is_archive_file(inside))
        .map(|(archive, _)| archive)
        .collect();
    outer.iter().map(|a| a.display().to_string()).collect()
}

#[derive(Deserialize)]
pub struct UnpackRequest {
    archives: Vec<String>,
}

/// Unpacks the archives inside archives next to them; answers with the folders.
pub async fn unpack_nested(
    State(state): State<Arc<AppState>>,
    Json(req): Json<UnpackRequest>,
) -> ApiResult<serde_json::Value> {
    let settings = load_settings(&state)?;
    blocking(move || {
        let setup = compose(&settings, &Overrides::default())
            .map_err(|e| ApiError::bad_request(e.to_string()))?;
        let archives = setup.archives.ok_or_else(|| {
            ApiError::bad_request("archives are switched off (Settings → Archives)")
        })?;
        let mut folders = Vec::new();
        for archive in &req.archives {
            let folder = archives
                .unpack_nested(Path::new(archive), &mut |_, _| {})
                .map_err(|e| ApiError::bad_request(e.to_string()))?;
            folders.push(json!({ "archive": archive, "folder": folder.display().to_string() }));
        }
        Ok(Json(json!({ "unpacked": folders })))
    })
    .await?
}

/// Checks a plan request and composes the service for it.
fn prepare_plan(
    state: &AppState,
    req: PlanRequest,
) -> Result<(Vec<PathBuf>, mediasort_bootstrap::Setup), ApiError> {
    let inputs: Vec<PathBuf> = req
        .inputs
        .iter()
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .collect();
    if inputs.is_empty() {
        return Err(ApiError::bad_request("no folder or file given"));
    }
    if let Some(missing) = inputs.iter().find(|p| !p.exists()) {
        return Err(ApiError::bad_request(format!(
            "{} does not exist",
            missing.display()
        )));
    }
    let kind: Kind = match req.kind.as_deref().map(str::trim) {
        None | Some("") => Kind::Auto,
        Some(k) => k.parse().map_err(ApiError::bad_request)?,
    };
    let custom = req.custom_format;
    if custom.as_deref().is_some_and(|f| f.trim().is_empty()) {
        return Err(ApiError::bad_request("the custom format is empty"));
    }
    let pick = |format: Option<String>| {
        custom
            .clone()
            .or_else(|| format.filter(|f| !f.trim().is_empty()))
    };
    let settings = load_settings(state)?;
    let overrides = Overrides {
        series_format: pick(req.series_format),
        movie_format: pick(req.movie_format),
        music_format: pick(None),
        photo_format: pick(None),
        photo_edit: PhotoEdit {
            remove_location: req.remove_location,
            remove_private: req.remove_private,
            tags: split_tags(req.photo_tags.as_deref().unwrap_or_default()),
        },
        offline: req.offline,
        kind,
        cache_dir: Some(mediasort_bootstrap::cache_dir(&state.config_path)),
        drive: req.drive.filter(|d| !d.trim().is_empty()),
        ..Default::default()
    };
    let mut matches = HashMap::new();
    for pick in &req.matches {
        let category: Category = pick.kind.parse().map_err(ApiError::bad_request)?;
        matches.insert((category, match_key(&pick.query)), pick.id);
    }
    let mut setup =
        compose(&settings, &overrides).map_err(|e| ApiError::bad_request(e.to_string()))?;
    setup.service = setup.service.with_matches(matches);
    Ok((inputs, setup))
}

/// The plan of `inputs`, then the other files of their folders; `progress` as in
/// [`mediasort_application::rename::RenameService::plan_with_progress`].
fn make_plan(
    inputs: &[PathBuf],
    setup: &mediasort_bootstrap::Setup,
    progress: &(dyn Fn(PlanProgress<'_>) + Sync),
    cancelled: &(dyn Fn() -> bool + Sync),
) -> Vec<PlanItem> {
    let mut items =
        setup
            .service
            .plan_cancellable(inputs, &setup.formats, &setup.options, progress, cancelled);
    let extras = setup.service.plan_extras(inputs, &items);
    items.extend(extras);
    items
}

fn item_view(item: &PlanItem) -> ItemView {
    let (status, target, reason, empty_blocks) = match &item.outcome {
        PlanOutcome::Rename {
            target, failures, ..
        } => (
            "rename",
            Some(target.display().to_string()),
            None,
            failures
                .iter()
                .map(|f| BlockView {
                    block: format!("{{{}}}", f.source),
                    error: f.error.to_string(),
                })
                .collect(),
        ),
        PlanOutcome::Skip(reason) => ("skip", None, Some(reason.to_string()), vec![]),
    };
    ItemView {
        source: item.source.display().to_string(),
        target,
        status,
        reason,
        warnings: item.warnings.clone(),
        empty_blocks,
        extra: item.extra,
        matched: item.matched.as_ref().map(MatchView::from),
        replaces: match &item.outcome {
            PlanOutcome::Rename { replaces, .. } => replaces.clone(),
            PlanOutcome::Skip(_) => None,
        },
        edit: None,
        writes_tags: item.tags.is_some(),
    }
}

fn plan_view(id: u64, plan: &StoredPlan) -> PlanView {
    let view = |item: &PlanItem| ItemView {
        edit: plan.edits.get(&item.source).map(EditBody::from),
        ..item_view(item)
    };
    PlanView {
        id,
        note: plan.setup.note,
        items: plan.items.iter().map(view).collect(),
        nested: nested_archives(&plan.items),
    }
}

/// Keeps the plan, with the changes of the user, for applying it and answers with its view.
fn store_plan(
    state: &AppState,
    original: Vec<PlanItem>,
    edits: BTreeMap<PathBuf, Edit>,
    inputs: &[PathBuf],
    setup: mediasort_bootstrap::Setup,
) -> PlanView {
    let items = if edits.is_empty() {
        original.clone()
    } else {
        setup.service.edit_plan(&original, &edits)
    };
    let plan = StoredPlan {
        original: Arc::new(original),
        edits,
        items,
        kept: kept_folders(&mediasort_infra::LocalFileSystem, inputs),
        setup: Arc::new(setup),
    };
    let id = state.next_plan.fetch_add(1, Ordering::SeqCst) + 1;
    let view = plan_view(id, &plan);
    let mut plans = state.plans.lock().expect("plans lock");
    plans.insert(id, plan);
    while plans.len() > MAX_PLANS {
        let oldest = plans.keys().min().copied().expect("not empty");
        plans.remove(&oldest);
    }
    view
}

/// Takes the changes out of a plan request.
fn take_edits(req: &mut PlanRequest) -> BTreeMap<PathBuf, Edit> {
    std::mem::take(&mut req.edits)
        .into_iter()
        .map(|e| (PathBuf::from(e.source), Edit::from(e.edit)))
        .filter(|(_, e)| !e.is_empty())
        .collect()
}

pub async fn plan(
    State(state): State<Arc<AppState>>,
    Json(mut req): Json<PlanRequest>,
) -> ApiResult<PlanView> {
    let edits = take_edits(&mut req);
    let (inputs, setup) = prepare_plan(&state, req)?;
    let view = blocking(move || {
        let items = make_plan(&inputs, &setup, &|_| {}, &|| false);
        store_plan(&state, items, edits, &inputs, setup)
    })
    .await?;
    Ok(Json(view))
}

fn stored_plan(state: &AppState, id: u64) -> Result<StoredPlan, ApiError> {
    let plans = state.plans.lock().expect("plans lock");
    plans.get(&id).cloned().ok_or_else(|| {
        ApiError::bad_request("this preview is no longer available, create a new one")
    })
}

#[derive(Deserialize)]
pub struct FieldsRequest {
    sources: Vec<String>,
}

#[derive(Serialize)]
pub struct FieldView {
    name: String,
    /// `null` when undefined, or when the files differ (`mixed`).
    value: Option<String>,
    mixed: bool,
    /// Changed by the user (for at least one of the files).
    edited: bool,
    /// The format uses it.
    used: bool,
}

#[derive(Serialize)]
pub struct FieldsView {
    fields: Vec<FieldView>,
    /// File name without extension; only for a single file.
    name: Option<String>,
    name_edited: bool,
    extension: String,
    /// `null` when the files go to different folders.
    folder: Option<String>,
    folder_edited: bool,
    /// There is music among the files: `tags` can be chosen.
    music: bool,
    /// Changed values go into the tags; `null` before the first change.
    tags: Option<bool>,
}

fn same<T: PartialEq + Clone>(values: &[T]) -> Option<T> {
    let first = values.first()?;
    values.iter().all(|v| v == first).then(|| first.clone())
}

/// What can be changed for some files of a preview, with the current values.
pub async fn plan_fields(
    State(state): State<Arc<AppState>>,
    AxumPath(id): AxumPath<u64>,
    Json(req): Json<FieldsRequest>,
) -> ApiResult<FieldsView> {
    let plan = stored_plan(&state, id)?;
    let sources: HashSet<PathBuf> = req.sources.iter().map(PathBuf::from).collect();
    let items: Vec<&PlanItem> = plan
        .items
        .iter()
        .filter(|i| sources.contains(&i.source))
        .collect();
    if items.is_empty() {
        return Err(ApiError::bad_request("no file of this preview is selected"));
    }
    let edit_of = |item: &PlanItem| plan.edits.get(&item.source).cloned().unwrap_or_default();
    // Name → values, edited, used; in the order of the first file.
    let mut fields: Vec<(String, Vec<Option<String>>, bool, bool)> = Vec::new();
    for item in &items {
        let Some(naming) = item.origin.as_ref().and_then(|o| o.naming.as_ref()) else {
            continue;
        };
        let edit = edit_of(item);
        for field in naming.fields() {
            let edited = edit.bindings.contains_key(&field.name);
            match fields.iter_mut().find(|f| f.0 == field.name) {
                Some(known) => {
                    known.1.push(field.value);
                    known.2 |= edited;
                    known.3 |= field.used;
                }
                None => fields.push((field.name, vec![field.value], edited, field.used)),
            }
        }
    }
    let is_music = |item: &PlanItem| {
        let naming = item.origin.as_ref().and_then(|o| o.naming.as_ref());
        naming.is_some_and(|n| n.category() == Category::Music)
    };
    let target = |item: &PlanItem| item.outcome.target().unwrap_or(&item.source).clone();
    let targets: Vec<PathBuf> = items.iter().map(|i| target(i)).collect();
    let text = |s: Option<&std::ffi::OsStr>| s.unwrap_or_default().to_string_lossy().into_owned();
    let folders: Vec<_> = targets
        .iter()
        .map(|t| text(t.parent().map(Path::as_os_str)))
        .collect();
    let single = targets.len() == 1;
    Ok(Json(FieldsView {
        fields: fields
            .into_iter()
            .map(|(name, values, edited, used)| {
                let value = same(&values);
                FieldView {
                    name,
                    mixed: value.is_none(),
                    value: value.flatten(),
                    edited,
                    used,
                }
            })
            .collect(),
        name: single.then(|| text(targets[0].file_stem())),
        name_edited: single && edit_of(items[0]).name.is_some(),
        extension: match same(
            &targets
                .iter()
                .map(|t| text(t.extension()))
                .collect::<Vec<_>>(),
        ) {
            Some(e) if !e.is_empty() => format!(".{e}"),
            _ => String::new(),
        },
        folder: same(&folders),
        folder_edited: items.iter().any(|i| edit_of(i).folder.is_some()),
        music: items.iter().any(|i| is_music(i)),
        tags: {
            let mut edits = items.iter().filter(|i| is_music(i)).map(|i| edit_of(i));
            let first = edits.find(|e| !e.bindings.is_empty());
            first.map(|first| first.tags || edits.any(|e| e.tags))
        },
    }))
}

#[derive(Deserialize)]
pub struct PlanEditRequest {
    sources: Vec<String>,
    /// Drops all earlier changes of these files first.
    #[serde(default)]
    reset: bool,
    /// New values; empty: undefined; `null`: as it was found.
    #[serde(default)]
    bindings: BTreeMap<String, Option<String>>,
    /// File name without extension (one file only); empty: from the format.
    #[serde(default)]
    name: Option<String>,
    /// Target folder; empty: from the format.
    #[serde(default)]
    folder: Option<String>,
    /// Writes changed values into the tags of music files too; missing: as before.
    #[serde(default)]
    tags: Option<bool>,
    /// Only shows the result for these files, without keeping it.
    #[serde(default)]
    dry: bool,
}

/// Files whose result is shown while typing.
const MAX_DRY: usize = 5;

/// Changes the names of some files of a preview. Nothing is looked up again.
pub async fn plan_edit(
    State(state): State<Arc<AppState>>,
    AxumPath(id): AxumPath<u64>,
    Json(req): Json<PlanEditRequest>,
) -> ApiResult<PlanView> {
    let mut plan = stored_plan(&state, id)?;
    if req.name.as_deref().is_some_and(|n| !n.trim().is_empty()) && req.sources.len() != 1 {
        return Err(ApiError::bad_request(
            "a file name can only be given to a single file",
        ));
    }
    let sources: HashSet<PathBuf> = req.sources.iter().map(PathBuf::from).collect();
    for item in plan.original.iter().filter(|i| sources.contains(&i.source)) {
        let mut edit = match plan.edits.remove(&item.source) {
            Some(edit) if !req.reset => edit,
            _ => Edit::default(),
        };
        let naming = item.origin.as_ref().and_then(|o| o.naming.as_ref());
        // Files of different kinds: only what each of them has. Other files have no bindings.
        let fields = naming.map(|n| n.fields()).unwrap_or_default();
        for (name, value) in &req.bindings {
            match value {
                Some(value) if fields.iter().any(|f| f.name == *name) => {
                    edit.bindings.insert(name.clone(), value.clone());
                }
                Some(_) => {}
                None => {
                    edit.bindings.remove(name);
                }
            }
        }
        let text = |new: &Option<String>, old: Option<String>| match new {
            Some(new) => Some(new.trim().to_string()).filter(|n| !n.is_empty()),
            None => old,
        };
        edit.name = text(&req.name, edit.name);
        edit.folder = text(&req.folder, edit.folder);
        edit.tags = req.tags.unwrap_or(edit.tags);
        if let Some(naming) = naming {
            naming
                .edited(&edit.bindings)
                .map_err(ApiError::bad_request)?;
        }
        if !edit.is_empty() {
            plan.edits.insert(item.source.clone(), edit);
        }
    }
    let view = blocking(move || {
        if req.dry {
            let wanted = |i: &&PlanItem| sources.contains(&i.source);
            let shown = |items: &[PlanItem]| -> Vec<PlanItem> {
                items.iter().filter(wanted).take(MAX_DRY).cloned().collect()
            };
            let some = shown(&plan.original);
            // The rest of the plan matters only for other files: they follow the media files.
            plan.items = if some.iter().any(|i| i.extra) {
                shown(&plan.setup.service.edit_plan(&plan.original, &plan.edits))
            } else {
                plan.setup.service.edit_plan(&some, &plan.edits)
            };
            return plan_view(id, &plan);
        }
        plan.items = plan.setup.service.edit_plan(&plan.original, &plan.edits);
        let view = plan_view(id, &plan);
        // Not when it was applied meanwhile.
        if let Some(stored) = state.plans.lock().expect("plans lock").get_mut(&id) {
            *stored = plan;
        }
        view
    })
    .await?;
    Ok(Json(view))
}

/// Names a single file with the formats of the request, without keeping a plan: the live result
/// below a custom format.
pub async fn plan_try(
    State(state): State<Arc<AppState>>,
    Json(req): Json<TryRequest>,
) -> ApiResult<TryView> {
    let (inputs, setup) = prepare_plan(&state, req.plan)?;
    let source = req.source.filter(|s| !s.is_empty()).map(PathBuf::from);
    let view = blocking(move || {
        let (file, files) = match source {
            Some(file) => (Some(file), Vec::new()),
            None => {
                let files = setup.service.collect(&inputs);
                let names = files.iter().take(MAX_TRY_FILES);
                let names = names.map(|f| f.display().to_string()).collect();
                (files.into_iter().next(), names)
            }
        };
        let item = file.and_then(|file| {
            let items = setup.service.plan(&[file], &setup.formats, &setup.options);
            items.first().map(item_view)
        });
        TryView { files, item }
    })
    .await?;
    Ok(Json(view))
}

/// A preview being made: the items arrive one by one, the whole plan at the end.
#[derive(Default)]
pub struct PlanJob {
    /// The media files found, in plan order.
    files: Option<Vec<String>>,
    /// (position in the plan, item) in the order they were ready.
    arrived: Vec<(usize, ItemView)>,
    plan: Option<PlanView>,
    error: Option<String>,
    /// Set by `POST /api/plan/{job}/cancel`: files not looked up yet are skipped.
    cancelled: bool,
}

impl PlanJob {
    pub fn is_finished(&self) -> bool {
        self.plan.is_some() || self.error.is_some()
    }
}

#[derive(Serialize)]
pub struct ArrivedView {
    index: usize,
    #[serde(flatten)]
    item: ItemView,
}

#[derive(Serialize)]
pub struct PlanJobView {
    /// Media files found (`null` while they are still being listed).
    total: Option<usize>,
    /// Their paths in plan order, so the list can be shown before anything is looked up; only
    /// in answers to `since=0`.
    files: Option<Vec<String>>,
    /// Items ready so far: all with index ≥ `since` of the request, in arrival order.
    items: Vec<ArrivedView>,
    /// How many items are ready; the next request's `since`.
    ready: usize,
    finished: bool,
    error: Option<String>,
    /// The whole plan (with the other files and duplicates marked) once finished.
    plan: Option<PlanView>,
}

/// Starts a preview in the background; poll `GET /api/plan/{job}?since=n` for its items.
pub async fn plan_start(
    State(state): State<Arc<AppState>>,
    Json(mut req): Json<PlanRequest>,
) -> ApiResult<JobView> {
    let edits = take_edits(&mut req);
    let (inputs, setup) = prepare_plan(&state, req)?;
    let (id, job) = state.new_plan_job();
    let shared = state.clone();
    std::thread::spawn(move || {
        let lock = || job.lock().expect("plan job lock");
        let progress = |p: PlanProgress<'_>| match p {
            PlanProgress::Files(files) => {
                lock().files = Some(files.iter().map(|f| f.display().to_string()).collect());
            }
            PlanProgress::Item(index, item) => lock().arrived.push((index, item_view(item))),
        };
        let cancelled = || lock().cancelled;
        let made = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            make_plan(&inputs, &setup, &progress, &cancelled)
        }));
        match made {
            Ok(items) => {
                let stored = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    store_plan(&shared, items, edits, &inputs, setup)
                }));
                match stored {
                    Ok(view) => lock().plan = Some(view),
                    Err(_) => lock().error = Some("the preview failed unexpectedly".into()),
                }
            }
            Err(_) => lock().error = Some("the preview failed unexpectedly".into()),
        }
    });
    Ok(Json(JobView { job: id }))
}

/// Stops looking up the files of a preview; the plan then holds what was looked up so far.
pub async fn plan_cancel(
    State(state): State<Arc<AppState>>,
    AxumPath(id): AxumPath<u64>,
) -> ApiResult<serde_json::Value> {
    let job = state
        .plan_job(id)
        .ok_or_else(|| ApiError::bad_request(format!("unknown preview {id}")))?;
    job.lock().expect("plan job lock").cancelled = true;
    Ok(Json(json!({ "cancelled": true })))
}

#[derive(Deserialize)]
pub struct SinceQuery {
    #[serde(default)]
    since: usize,
}

pub async fn plan_progress(
    State(state): State<Arc<AppState>>,
    AxumPath(id): AxumPath<u64>,
    Query(query): Query<SinceQuery>,
) -> ApiResult<PlanJobView> {
    let job = state
        .plan_job(id)
        .ok_or_else(|| ApiError::bad_request(format!("unknown preview {id}")))?;
    let job = job.lock().expect("plan job lock");
    Ok(Json(PlanJobView {
        total: job.files.as_ref().map(Vec::len),
        files: if query.since == 0 {
            job.files.clone()
        } else {
            None
        },
        items: job
            .arrived
            .iter()
            .skip(query.since)
            .map(|(index, item)| ArrivedView {
                index: *index,
                item: item.clone(),
            })
            .collect(),
        ready: job.arrived.len(),
        finished: job.is_finished(),
        error: job.error.clone(),
        plan: job.plan.clone(),
    }))
}

#[derive(Deserialize)]
pub struct CandidatesQuery {
    /// series or movie
    kind: String,
    query: String,
    #[serde(default)]
    year: Option<i32>,
}

#[derive(Serialize)]
pub struct CandidateView {
    id: u64,
    title: String,
    original_title: String,
    year: Option<i32>,
    overview: String,
}

/// Series or movies on TMDb that could be meant by `query` – for picking another match.
pub async fn candidates(
    State(state): State<Arc<AppState>>,
    Query(q): Query<CandidatesQuery>,
) -> ApiResult<Vec<CandidateView>> {
    let category: Category = q.kind.parse().map_err(ApiError::bad_request)?;
    if q.query.trim().is_empty() {
        return Err(ApiError::bad_request("enter a title to search for"));
    }
    let settings = load_settings(&state)?;
    if !online(&settings, &Overrides::default()) {
        return Err(ApiError::bad_request(
            "picking a match needs a TMDb API key (Settings)",
        ));
    }
    let setup = compose(&settings, &Overrides::default())
        .map_err(|e| ApiError::bad_request(e.to_string()))?;
    let found = blocking(move || match category {
        Category::Series => setup.episodes.series_candidates(&q.query, q.year),
        Category::Movie => setup.movies.movie_candidates(&q.query, q.year),
        Category::Music | Category::Photo => Ok(Vec::new()),
    })
    .await?
    .map_err(|e| ApiError::internal(e.to_string()))?;
    Ok(Json(
        found
            .into_iter()
            .map(|c| CandidateView {
                id: c.id,
                title: c.title,
                original_title: c.original_title,
                year: c.year,
                overview: c.overview,
            })
            .collect(),
    ))
}

#[derive(Deserialize)]
pub struct ApplyRequest {
    id: u64,
    action: String,
    /// Sources to execute (the ticked rows). Without it: all media files, no other files.
    #[serde(default)]
    selected: Option<Vec<String>>,
}

#[derive(Serialize, Clone)]
pub struct ResultView {
    source: String,
    target: Option<String>,
    /// waiting, running, done, planned, skipped or failed
    status: &'static str,
    message: Option<String>,
    /// Bytes copied so far and the file size (0 when unknown).
    done: u64,
    total: u64,
}

#[derive(Serialize, Clone)]
pub struct PostView {
    kind: &'static str,
    step: String,
    /// Built-in label ("Create playlist") or the script name.
    label: String,
    ok: bool,
    message: String,
}

impl From<PostReport> for PostView {
    fn from(r: PostReport) -> Self {
        let label = BUILTINS
            .iter()
            .find(|b| b.id == r.step)
            .map_or_else(|| r.step.clone(), |b| b.label.to_string());
        Self {
            kind: r.category.as_str(),
            step: r.step,
            label,
            ok: r.ok,
            message: r.message,
        }
    }
}

/// State of an apply run: one entry per executed file, then the post-processing reports.
#[derive(Serialize, Clone, Default)]
pub struct ApplyView {
    /// True once all files and the post-processing steps are done.
    finished: bool,
    results: Vec<ResultView>,
    /// What the post-processing steps did.
    post: Vec<PostView>,
    /// History entry of this run (to undo it); none in test mode or when nothing was done.
    history: Option<u64>,
}

impl ApplyView {
    pub fn is_finished(&self) -> bool {
        self.finished
    }
}

/// Takes the stored plan (once) and keeps the ticked rows.
fn prepare_apply(
    state: &AppState,
    req: ApplyRequest,
) -> Result<
    (
        Vec<PlanItem>,
        Vec<PathBuf>,
        RenameAction,
        mediasort_bootstrap::Setup,
    ),
    ApiError,
> {
    let action: RenameAction = req.action.parse().map_err(ApiError::bad_request)?;
    let StoredPlan {
        items,
        kept,
        setup: planned,
        ..
    } = state
        .plans
        .lock()
        .expect("plans lock")
        .remove(&req.id)
        .ok_or_else(|| {
            ApiError::bad_request("this preview is no longer available, create a new one")
        })?;
    let selected: Option<std::collections::HashSet<String>> =
        req.selected.map(|s| s.into_iter().collect());
    let items: Vec<_> = items
        .into_iter()
        .filter(|item| match &selected {
            Some(set) => set.contains(&item.source.display().to_string()),
            None => !item.extra,
        })
        .collect();
    let settings = load_settings(state)?;
    let overrides = Overrides {
        offline: true,
        no_media_info: true,
        ..Default::default()
    };
    let mut setup =
        compose(&settings, &overrides).map_err(|e| ApiError::bad_request(e.to_string()))?;
    setup.post = mediasort_bootstrap::with_photo_edit(
        setup.post,
        planned.photo_edit.clone(),
        Some(mediasort_bootstrap::photo_originals_dir(&state.config_path)),
    );
    setup.post = mediasort_bootstrap::with_tag_writer(setup.post, &state.config_path);
    Ok((items, kept, action, setup))
}

fn waiting(item: &PlanItem) -> ResultView {
    ResultView {
        source: item.source.display().to_string(),
        target: match &item.outcome {
            PlanOutcome::Rename { target, .. } => Some(target.display().to_string()),
            PlanOutcome::Skip(_) => None,
        },
        status: "waiting",
        message: None,
        done: 0,
        total: std::fs::metadata(&item.source).map_or(0, |m| m.len()),
    }
}

/// Puts a finished result into its row; a finished copy counts as fully copied.
fn finish(view: &mut ResultView, result: &ExecResult) {
    let (status, target, message) = match result {
        ExecResult::Done { target, .. } => ("done", Some(target), None),
        ExecResult::Planned { target, .. } => ("planned", Some(target), None),
        ExecResult::Skipped { reason, .. } => ("skipped", None, Some(reason.clone())),
        ExecResult::Failed { target, error, .. } => ("failed", Some(target), Some(error.clone())),
    };
    view.status = status;
    view.target = target.map(|t| t.display().to_string());
    view.message = message;
    if status == "done" {
        view.done = view.total;
    }
}

/// Executes the files one by one, then the post-processing; `job` always shows the current state.
fn run_apply(
    (items, kept): (Vec<PlanItem>, Vec<PathBuf>),
    action: RenameAction,
    setup: mediasort_bootstrap::Setup,
    history: &HistoryService,
    job: &Mutex<ApplyView>,
) {
    let lock = || job.lock().expect("job lock");
    lock().results = items.iter().map(waiting).collect();
    let created = history.missing_dirs(&items);
    let results = setup
        .service
        .execute_with_progress(&items, action, &mut |index, progress| {
            let mut view = lock();
            let row = &mut view.results[index];
            match progress {
                ExecProgress::Started => row.status = "running",
                ExecProgress::Bytes { done, total } => {
                    row.done = done;
                    if total > 0 {
                        row.total = total;
                    }
                }
                ExecProgress::Finished(result) => finish(row, result),
            }
        });
    let recorded = history.record(action, "rename", &results, created);
    let post = setup.post.run(items.iter().zip(&results), action, &kept);
    if let Ok(Some(id)) = recorded {
        let _ = history.add_post(id, &post);
    }
    let mut view = lock();
    view.post = post.into_iter().map(PostView::from).collect();
    match recorded {
        Ok(id) => view.history = id,
        Err(e) => view.post.push(PostView {
            kind: "history",
            step: "history".into(),
            label: "History".into(),
            ok: false,
            message: format!("could not record this run: {e}"),
        }),
    }
    view.finished = true;
}

/// Executes a stored plan exactly as it was shown, then the post-processing steps; answers when
/// everything is done. The UI uses [`apply_start`] + [`apply_progress`] instead.
pub async fn apply(
    State(state): State<Arc<AppState>>,
    Json(req): Json<ApplyRequest>,
) -> ApiResult<ApplyView> {
    let (items, kept, action, setup) = prepare_apply(&state, req)?;
    let job = Arc::new(Mutex::new(ApplyView::default()));
    let shared = job.clone();
    let history = state.history.clone();
    blocking(move || run_apply((items, kept), action, setup, &history, &shared)).await?;
    let view = job.lock().expect("job lock").clone();
    Ok(Json(view))
}

#[derive(Serialize)]
pub struct JobView {
    job: u64,
}

/// Starts executing a stored plan in the background; poll `GET /api/apply/{job}` for progress.
pub async fn apply_start(
    State(state): State<Arc<AppState>>,
    Json(req): Json<ApplyRequest>,
) -> ApiResult<JobView> {
    let (items, kept, action, setup) = prepare_apply(&state, req)?;
    let (id, job) = state.new_job();
    job.lock().expect("job lock").results = items.iter().map(waiting).collect();
    let history = state.history.clone();
    std::thread::spawn(move || run_apply((items, kept), action, setup, &history, &job));
    Ok(Json(JobView { job: id }))
}

pub async fn apply_progress(
    State(state): State<Arc<AppState>>,
    AxumPath(id): AxumPath<u64>,
) -> ApiResult<ApplyView> {
    let job = state
        .job(id)
        .ok_or_else(|| ApiError::bad_request(format!("unknown apply job {id}")))?;
    let view = job.lock().expect("job lock").clone();
    Ok(Json(view))
}

// ---- history ----

#[derive(Serialize)]
pub struct HistoryFileView {
    from: String,
    to: String,
}

#[derive(Serialize)]
pub struct HistoryRunView {
    id: u64,
    /// Seconds since 1970.
    time: u64,
    action: &'static str,
    origin: String,
    files: Vec<HistoryFileView>,
    undone: Option<u64>,
}

#[derive(Deserialize)]
pub struct HistoryQuery {
    #[serde(default)]
    limit: Option<usize>,
}

/// Rename runs, newest first (default: the latest 200).
pub async fn history_list(
    State(state): State<Arc<AppState>>,
    Query(q): Query<HistoryQuery>,
) -> ApiResult<Vec<HistoryRunView>> {
    let history = state.history.clone();
    let runs = blocking(move || history.list())
        .await?
        .map_err(|e| ApiError::bad_request(e.to_string()))?;
    Ok(Json(
        runs.into_iter()
            .take(q.limit.unwrap_or(200))
            .map(|r| HistoryRunView {
                id: r.id,
                time: r.time,
                action: r.action.as_str(),
                origin: r.origin,
                files: r
                    .files
                    .iter()
                    .map(|f| HistoryFileView {
                        from: f.from.display().to_string(),
                        to: f.to.display().to_string(),
                    })
                    .collect(),
                undone: r.undone,
            })
            .collect(),
    ))
}

#[derive(Serialize)]
pub struct UndoView {
    from: String,
    to: String,
    /// restored, removed, skipped or failed
    status: &'static str,
    message: Option<String>,
}

/// Undoes one run: moved files go back, copies and links are deleted.
pub async fn history_undo(
    State(state): State<Arc<AppState>>,
    AxumPath(id): AxumPath<u64>,
) -> ApiResult<Vec<UndoView>> {
    let history = state.history.clone();
    let results = blocking(move || history.undo(id))
        .await?
        .map_err(ApiError::bad_request)?;
    Ok(Json(
        results
            .into_iter()
            .map(|r| {
                let (status, message) = match r.status {
                    UndoStatus::Restored => ("restored", None),
                    UndoStatus::Removed => ("removed", None),
                    UndoStatus::Skipped(m) => ("skipped", Some(m)),
                    UndoStatus::Failed(m) => ("failed", Some(m)),
                };
                UndoView {
                    from: r.file.from.display().to_string(),
                    to: r.file.to.display().to_string(),
                    status,
                    message,
                }
            })
            .collect(),
    ))
}

// ---- post-processing ----

#[derive(Serialize)]
pub struct BuiltinView {
    id: &'static str,
    label: &'static str,
    description: &'static str,
}

#[derive(Serialize, Deserialize)]
pub struct ScriptView {
    name: String,
    command: String,
}

#[derive(Serialize)]
pub struct PostProcessView {
    builtins: Vec<BuiltinView>,
    series: Vec<String>,
    movie: Vec<String>,
    music: Vec<String>,
    photo: Vec<String>,
    scripts: Vec<ScriptView>,
    /// The shell user scripts run on.
    shell: &'static str,
}

#[derive(Deserialize)]
pub struct PostProcessRequest {
    #[serde(default)]
    series: Vec<String>,
    #[serde(default)]
    movie: Vec<String>,
    #[serde(default)]
    music: Vec<String>,
    #[serde(default)]
    photo: Vec<String>,
    #[serde(default)]
    scripts: Vec<ScriptView>,
}

fn post_view(p: PostProcess) -> PostProcessView {
    PostProcessView {
        builtins: BUILTINS
            .iter()
            .map(|b| BuiltinView {
                id: b.id,
                label: b.label,
                description: b.description,
            })
            .collect(),
        series: p.series,
        movie: p.movie,
        music: p.music,
        photo: p.photo,
        scripts: p
            .scripts
            .into_iter()
            .map(|s| ScriptView {
                name: s.name,
                command: s.command,
            })
            .collect(),
        shell: if cfg!(windows) { "PowerShell" } else { "sh" },
    }
}

pub async fn get_postprocess(State(state): State<Arc<AppState>>) -> ApiResult<PostProcessView> {
    Ok(Json(post_view(load_settings(&state)?.postprocess)))
}

/// Replaces the post-processing steps and scripts (validated: unknown steps, duplicate names …).
pub async fn put_postprocess(
    State(state): State<Arc<AppState>>,
    Json(req): Json<PostProcessRequest>,
) -> ApiResult<PostProcessView> {
    let post = PostProcess {
        series: req.series,
        movie: req.movie,
        music: req.music,
        photo: req.photo,
        scripts: req
            .scripts
            .into_iter()
            .map(|s| Script {
                name: s.name.trim().to_string(),
                command: s.command,
            })
            .collect(),
    };
    settings::set_postprocess(&state.config_path, &post)
        .map_err(|e| ApiError::bad_request(e.to_string()))?;
    get_postprocess(State(state)).await
}

// ---- watcher ----

fn watch_view(state: &AppState) -> ApiResult<WatcherStatus> {
    Ok(Json(state.watcher.status(&load_settings(state)?)))
}

pub async fn watch_status(State(state): State<Arc<AppState>>) -> ApiResult<WatcherStatus> {
    watch_view(&state)
}

/// Starts every enabled folder.
pub async fn watch_start(State(state): State<Arc<AppState>>) -> ApiResult<WatcherStatus> {
    let s = state.clone();
    blocking(move || {
        let settings = load_settings(&s)?;
        s.watcher
            .start_all(&settings, Some(&s.config_path))
            .map_err(ApiError::bad_request)?;
        watch_view(&s)
    })
    .await?
}

/// Stops every folder until the next start (the settings are not changed).
pub async fn watch_stop(State(state): State<Arc<AppState>>) -> ApiResult<WatcherStatus> {
    let s = state.clone();
    blocking(move || {
        s.watcher.stop_all();
        watch_view(&s)
    })
    .await?
}

#[derive(Deserialize)]
pub struct FolderRequest {
    path: String,
}

/// Starts or stops `folder` as the settings say now.
fn apply_folder(state: &AppState, folder: &str) -> Result<(), ApiError> {
    let settings = load_settings(state)?;
    state
        .watcher
        .apply(&settings, folder, Some(&state.config_path))
        .map_err(ApiError::bad_request)
}

/// Adds a watched folder with the default options and starts watching it.
pub async fn watch_add_folder(
    State(state): State<Arc<AppState>>,
    Json(req): Json<FolderRequest>,
) -> ApiResult<serde_json::Value> {
    let s = state.clone();
    blocking(move || {
        let added = settings::add_watch_folder(&s.config_path, &req.path)
            .map_err(|e| ApiError::bad_request(e.to_string()))?;
        apply_folder(&s, &req.path)?;
        let status = watch_view(&s)?.0;
        Ok(Json(json!({ "added": added, "watcher": status })))
    })
    .await?
}

/// Changes the options of a watched folder (`enabled: false` stops it).
pub async fn watch_update_folder(
    State(state): State<Arc<AppState>>,
    Json(folder): Json<WatchFolder>,
) -> ApiResult<WatcherStatus> {
    for (kind, format) in [
        ("series", &folder.series_format),
        ("movie", &folder.movie_format),
        ("music", &folder.music_format),
        ("photo", &folder.photo_format),
    ] {
        if !format.trim().is_empty() {
            check_format(format)
                .map_err(|e| ApiError::bad_request(format!("{kind} format: {e}")))?;
        }
    }
    let preset = folder.preset.trim();
    if !preset.is_empty() && load_settings(&state)?.preset(preset).is_none() {
        return Err(ApiError::bad_request(format!(
            "there is no format preset '{preset}'"
        )));
    }
    let s = state.clone();
    blocking(move || {
        settings::update_watch_folder(&s.config_path, &folder)
            .map_err(|e| ApiError::bad_request(e.to_string()))?;
        apply_folder(&s, &folder.folder)?;
        watch_view(&s)
    })
    .await?
}

/// Stops watching a folder and removes it from the list.
pub async fn watch_remove_folder(
    State(state): State<Arc<AppState>>,
    Json(req): Json<FolderRequest>,
) -> ApiResult<WatcherStatus> {
    let s = state.clone();
    blocking(move || {
        s.watcher.stop_folder(&req.path);
        if !settings::remove_watch_folder(&s.config_path, &req.path)
            .map_err(|e| ApiError::bad_request(e.to_string()))?
        {
            return Err(ApiError::bad_request(format!(
                "{} is not watched",
                req.path
            )));
        }
        watch_view(&s)
    })
    .await?
}

/// Shows paths in the desktop window (Explorer "Open in mediasort").
/// `opened: false` when no window is attached (plain `mediasort serve`).
pub async fn open(
    State(state): State<Arc<AppState>>,
    Json(req): Json<crate::OpenRequest>,
) -> Json<serde_json::Value> {
    let opened = match state.opener() {
        Some(opener) => {
            opener(req);
            true
        }
        None => false,
    };
    Json(json!({ "opened": opened }))
}

#[derive(Deserialize)]
pub struct LogQuery {
    #[serde(default)]
    after: u64,
}

pub async fn watch_log(
    State(state): State<Arc<AppState>>,
    Query(q): Query<LogQuery>,
) -> Json<Vec<LogEntry>> {
    Json(state.watcher.log.since(q.after))
}

// ---- folder browser ----

#[derive(Deserialize)]
pub struct BrowseQuery {
    #[serde(default)]
    path: Option<String>,
}

#[derive(Serialize)]
pub struct DirView {
    name: String,
    path: String,
}

#[derive(Serialize)]
pub struct BrowseView {
    path: Option<String>,
    parent: Option<String>,
    dirs: Vec<DirView>,
    media_files: usize,
}

fn roots() -> Vec<DirView> {
    if cfg!(windows) {
        (b'A'..=b'Z')
            .map(|d| format!("{}:\\", d as char))
            .filter(|p| Path::new(p).is_dir())
            .map(|p| DirView {
                name: p.clone(),
                path: p,
            })
            .collect()
    } else {
        vec![DirView {
            name: "/".into(),
            path: "/".into(),
        }]
    }
}

/// Subfolders of `path` (drives / root without path) and how many media files it contains.
pub async fn browse(Query(q): Query<BrowseQuery>) -> ApiResult<BrowseView> {
    let Some(path) = q.path.filter(|p| !p.trim().is_empty()) else {
        return Ok(Json(BrowseView {
            path: None,
            parent: None,
            dirs: roots(),
            media_files: 0,
        }));
    };
    blocking(move || {
        let dir = PathBuf::from(&path);
        let entries = std::fs::read_dir(&dir)
            .map_err(|e| ApiError::bad_request(format!("cannot open {path}: {e}")))?;
        let (mut dirs, mut media_files) = (Vec::new(), 0);
        for entry in entries.flatten() {
            let p = entry.path();
            if p.is_dir() {
                let name = entry.file_name().to_string_lossy().into_owned();
                if !name.starts_with('.') {
                    dirs.push(DirView {
                        name,
                        path: p.display().to_string(),
                    });
                }
            } else if media_kind(&p).is_some() {
                media_files += 1;
            }
        }
        dirs.sort_by_key(|d| d.name.to_lowercase());
        let parent = dir
            .parent()
            .map(|p| p.display().to_string())
            .filter(|p| !p.is_empty());
        Ok(Json(BrowseView {
            path: Some(dir.display().to_string()),
            parent,
            dirs,
            media_files,
        }))
    })
    .await?
}
