//! Web UI of mediasort: a JSON API over the use cases plus an embedded single-page front end.
//!
//! Started with `mediasort serve`. Works the same on Windows (browser on localhost) and on a NAS /
//! in Docker (browser on another machine; set `web.password` then).

mod api;
mod watcher;

use std::collections::{BTreeMap, HashMap};
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use axum::Router;
use axum::extract::{Request, State};
use axum::http::{HeaderValue, StatusCode, header};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use base64::Engine;
use mediasort_application::history::HistoryService;
use mediasort_application::naming::Edit;
use mediasort_application::rename::PlanItem;

pub use watcher::{FolderStatus, LogEntry, Watcher, WatcherStatus};

/// What another process asks the desktop window to show (`POST /api/open`).
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct OpenRequest {
    /// Files or folders for the Rename tab.
    #[serde(default)]
    pub paths: Vec<String>,
    /// Tab to show when there are no paths (watch, rename, formats, settings).
    #[serde(default)]
    pub tab: Option<String>,
}

impl OpenRequest {
    /// URL fragment the front end understands, e.g. `rename?path=D%3A%5Cin` or `watch`.
    pub fn hash(&self) -> String {
        if self.paths.is_empty() {
            return self.tab.clone().unwrap_or_else(|| "watch".into());
        }
        let query: Vec<String> = self
            .paths
            .iter()
            .map(|p| format!("path={}", encode_component(p)))
            .collect();
        format!("rename?{}", query.join("&"))
    }
}

/// Percent-encodes like JavaScript's `encodeURIComponent`.
pub fn encode_component(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for byte in text.bytes() {
        match byte {
            b'A'..=b'Z'
            | b'a'..=b'z'
            | b'0'..=b'9'
            | b'-'
            | b'_'
            | b'.'
            | b'!'
            | b'~'
            | b'*'
            | b'\''
            | b'('
            | b')' => out.push(byte as char),
            _ => out.push_str(&format!("%{byte:02X}")),
        }
    }
    out
}

/// Called with what another process asked to open (the desktop window shows it).
pub type Opener = Arc<dyn Fn(OpenRequest) + Send + Sync>;

/// Shared state of all requests.
/// A preview kept for changing and applying it.
#[derive(Clone)]
pub(crate) struct StoredPlan {
    /// The plan as it was made.
    original: Arc<Vec<PlanItem>>,
    /// Changes of the user, by source.
    edits: BTreeMap<PathBuf, Edit>,
    /// The plan with the changes: this is applied.
    items: Vec<PlanItem>,
    /// Folders `prune` / `clean` keep.
    kept: Vec<PathBuf>,
    setup: Arc<mediasort_bootstrap::Setup>,
}

/// Previews kept at the same time (one per browser tab is in use).
const MAX_PLANS: usize = 20;

pub struct AppState {
    pub config_path: PathBuf,
    pub watcher: Watcher,
    pub history: Arc<HistoryService>,
    /// Stored previews.
    plans: Mutex<HashMap<u64, StoredPlan>>,
    next_plan: AtomicU64,
    /// Running and recently finished apply runs (see `api::apply_start`).
    jobs: Mutex<HashMap<u64, Arc<Mutex<api::ApplyView>>>>,
    /// Running and recently finished previews (see `api::plan_start`).
    plan_jobs: Mutex<HashMap<u64, Arc<Mutex<api::PlanJob>>>>,
    next_job: AtomicU64,
    opener: Mutex<Option<Opener>>,
}

impl AppState {
    pub fn new(config_path: PathBuf) -> Arc<Self> {
        Arc::new(Self {
            history: Arc::new(mediasort_bootstrap::history(&config_path)),
            config_path,
            watcher: Watcher::default(),
            plans: Mutex::new(HashMap::new()),
            next_plan: AtomicU64::new(0),
            jobs: Mutex::new(HashMap::new()),
            plan_jobs: Mutex::new(HashMap::new()),
            next_job: AtomicU64::new(0),
            opener: Mutex::new(None),
        })
    }

    /// Lets `POST /api/open` hand paths to a window (set by the desktop app).
    pub fn set_opener(&self, opener: Opener) {
        *self.opener.lock().expect("opener lock") = Some(opener);
    }

    /// Registers a new apply job; only the latest few finished jobs are kept.
    fn new_job(&self) -> (u64, Arc<Mutex<api::ApplyView>>) {
        let id = self.next_job.fetch_add(1, Ordering::SeqCst) + 1;
        let job = Arc::new(Mutex::new(api::ApplyView::default()));
        let mut jobs = self.jobs.lock().expect("jobs lock");
        jobs.retain(|old, j| *old + KEPT_JOBS > id || !j.lock().expect("job lock").is_finished());
        jobs.insert(id, job.clone());
        (id, job)
    }

    fn job(&self, id: u64) -> Option<Arc<Mutex<api::ApplyView>>> {
        self.jobs.lock().expect("jobs lock").get(&id).cloned()
    }

    /// Registers a new preview; only the latest few finished ones are kept.
    fn new_plan_job(&self) -> (u64, Arc<Mutex<api::PlanJob>>) {
        let id = self.next_job.fetch_add(1, Ordering::SeqCst) + 1;
        let job = Arc::new(Mutex::new(api::PlanJob::default()));
        let mut jobs = self.plan_jobs.lock().expect("plan jobs lock");
        jobs.retain(|old, j| *old + KEPT_JOBS > id || !j.lock().expect("job lock").is_finished());
        jobs.insert(id, job.clone());
        (id, job)
    }

    fn plan_job(&self, id: u64) -> Option<Arc<Mutex<api::PlanJob>>> {
        self.plan_jobs
            .lock()
            .expect("plan jobs lock")
            .get(&id)
            .cloned()
    }

    fn opener(&self) -> Option<Opener> {
        self.opener.lock().expect("opener lock").clone()
    }
}

/// Finished apply jobs that stay available for polling.
const KEPT_JOBS: u64 = 10;

const INDEX_HTML: &str = include_str!("../assets/index.html");
const APP_JS: &str = include_str!("../assets/app.js");
const STYLE_CSS: &str = include_str!("../assets/style.css");
/// The logo (a black hole); also the favicon.
const LOGO_SVG: &str = include_str!("../assets/logo.svg");

fn asset(content_type: &'static str, body: &'static str) -> Response {
    (
        [
            (header::CONTENT_TYPE, content_type),
            (header::CACHE_CONTROL, "no-cache"),
        ],
        body,
    )
        .into_response()
}

pub fn router(state: Arc<AppState>) -> Router {
    Router::new()
        .route(
            "/",
            get(|| async { asset("text/html; charset=utf-8", INDEX_HTML) }),
        )
        .route(
            "/app.js",
            get(|| async { asset("text/javascript; charset=utf-8", APP_JS) }),
        )
        .route(
            "/style.css",
            get(|| async { asset("text/css; charset=utf-8", STYLE_CSS) }),
        )
        .route(
            "/logo.svg",
            get(|| async { asset("image/svg+xml", LOGO_SVG) }),
        )
        .route("/api/status", get(api::status))
        .route(
            "/api/settings",
            get(api::get_settings).put(api::put_settings),
        )
        .route("/api/format/check", post(api::check))
        .route("/api/format/preview", post(api::preview))
        .route("/api/plan", post(api::plan))
        .route("/api/plan/start", post(api::plan_start))
        .route("/api/plan/try", post(api::plan_try))
        .route("/api/plans/{id}/fields", post(api::plan_fields))
        .route("/api/plans/{id}/edit", post(api::plan_edit))
        .route("/api/presets", post(api::save_preset))
        .route("/api/presets/remove", post(api::remove_preset))
        .route("/api/plan/{job}", get(api::plan_progress))
        .route("/api/plan/{job}/cancel", post(api::plan_cancel))
        .route("/api/candidates", get(api::candidates))
        .route("/api/archives/unpack", post(api::unpack_nested))
        .route("/api/apply", post(api::apply))
        .route("/api/apply/start", post(api::apply_start))
        .route("/api/apply/{job}", get(api::apply_progress))
        .route("/api/history", get(api::history_list))
        .route("/api/history/{id}/undo", post(api::history_undo))
        .route(
            "/api/postprocess",
            get(api::get_postprocess).put(api::put_postprocess),
        )
        .route("/api/watch", get(api::watch_status))
        .route("/api/watch/start", post(api::watch_start))
        .route("/api/watch/stop", post(api::watch_stop))
        .route("/api/watch/log", get(api::watch_log))
        .route(
            "/api/watch/folders",
            post(api::watch_add_folder).put(api::watch_update_folder),
        )
        .route("/api/watch/folders/remove", post(api::watch_remove_folder))
        .route("/api/open", post(api::open))
        .route("/api/browse", get(api::browse))
        .layer(middleware::from_fn_with_state(
            state.clone(),
            require_password,
        ))
        .with_state(state)
}

/// HTTP Basic authentication when `web.password` is set (any user name).
async fn require_password(
    State(state): State<Arc<AppState>>,
    request: Request,
    next: Next,
) -> Response {
    let password = match api::load_settings(&state) {
        Ok(s) => s.web.password,
        Err(e) => return e.into_response(),
    };
    if password.is_empty() || basic_password(&request).is_some_and(|p| p == password) {
        return next.run(request).await;
    }
    let mut response = (StatusCode::UNAUTHORIZED, "password required").into_response();
    response.headers_mut().insert(
        header::WWW_AUTHENTICATE,
        HeaderValue::from_static("Basic realm=\"mediasort\", charset=\"UTF-8\""),
    );
    response
}

fn basic_password(request: &Request) -> Option<String> {
    let value = request
        .headers()
        .get(header::AUTHORIZATION)?
        .to_str()
        .ok()?;
    let encoded = value.strip_prefix("Basic ")?;
    let decoded = base64::engine::general_purpose::STANDARD
        .decode(encoded.trim())
        .ok()?;
    // Browsers that ignore `charset="UTF-8"` send umlauts as Latin-1.
    let text = String::from_utf8(decoded.clone())
        .unwrap_or_else(|_| decoded.iter().map(|&b| char::from(b)).collect());
    text.split_once(':').map(|(_, p)| p.to_string())
}

/// Runs the server until Ctrl+C / SIGTERM; optionally starts the enabled watched folders.
pub async fn serve(
    addr: SocketAddr,
    config_path: PathBuf,
    start_watcher: bool,
) -> std::io::Result<()> {
    let listener = tokio::net::TcpListener::bind(addr).await?;
    serve_on(
        listener,
        AppState::new(config_path),
        start_watcher,
        shutdown_signal(),
    )
    .await
}

/// Runs the server on a bound listener until `shutdown` completes, then stops the watcher.
pub async fn serve_on(
    listener: tokio::net::TcpListener,
    state: Arc<AppState>,
    start_watcher: bool,
    shutdown: impl std::future::Future<Output = ()> + Send + 'static,
) -> std::io::Result<()> {
    if start_watcher {
        let settings = api::load_settings(&state)
            .map_err(|_| std::io::Error::other("cannot read the settings"))?;
        if let Err(e) = state.watcher.start_all(&settings, Some(&state.config_path)) {
            let kind = if settings.watch_folders().iter().any(|w| w.enabled) {
                "fail"
            } else {
                "info"
            };
            state
                .watcher
                .log
                .push(kind, None, None, format!("watcher not started: {e}"));
        }
    }
    axum::serve(listener, router(state.clone()))
        .with_graceful_shutdown(shutdown)
        .await?;
    let s = state.clone();
    let _ = tokio::task::spawn_blocking(move || s.watcher.stop_all()).await;
    Ok(())
}

async fn shutdown_signal() {
    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
    };
    #[cfg(unix)]
    let terminate = async {
        if let Ok(mut s) = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
        {
            s.recv().await;
        }
    };
    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();
    tokio::select! {
        () = ctrl_c => {},
        () = terminate => {},
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Body;
    use axum::http::Method;
    use http_body_util::BodyExt;
    use serde_json::{Value, json};
    use std::fs;
    use tower::ServiceExt;

    struct Fixture {
        dir: tempfile::TempDir,
        app: Router,
    }

    fn fixture() -> Fixture {
        let dir = tempfile::tempdir().unwrap();
        let state = AppState::new(dir.path().join("config.toml"));
        Fixture {
            app: router(state),
            dir,
        }
    }

    async fn call(
        app: &Router,
        method: Method,
        uri: &str,
        body: Option<Value>,
    ) -> (StatusCode, Value) {
        let mut request = axum::http::Request::builder().method(method).uri(uri);
        let body = match body {
            Some(b) => {
                request = request.header(header::CONTENT_TYPE, "application/json");
                Body::from(b.to_string())
            }
            None => Body::empty(),
        };
        let response = app
            .clone()
            .oneshot(request.body(body).unwrap())
            .await
            .unwrap();
        let status = response.status();
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        (
            status,
            serde_json::from_slice(&bytes)
                .unwrap_or(Value::String(String::from_utf8_lossy(&bytes).into())),
        )
    }

    #[tokio::test]
    async fn serves_front_end() {
        let f = fixture();
        let (status, body) = call(&f.app, Method::GET, "/", None).await;
        assert_eq!(status, StatusCode::OK);
        assert!(body.as_str().unwrap().contains("<title>mediasort</title>"));
        assert_eq!(
            call(&f.app, Method::GET, "/app.js", None).await.0,
            StatusCode::OK
        );
        assert_eq!(
            call(&f.app, Method::GET, "/style.css", None).await.0,
            StatusCode::OK
        );
        assert_eq!(
            call(&f.app, Method::GET, "/logo.svg", None).await.0,
            StatusCode::OK
        );
    }

    #[tokio::test]
    async fn status_and_settings() {
        let f = fixture();
        let (_, status) = call(&f.app, Method::GET, "/api/status", None).await;
        assert_eq!(status["config_exists"], false);
        assert_eq!(status["online"], false);
        assert_eq!(status["watcher"]["running"], false);

        let changes = json!({ "tmdb.api_key": "secretkey1234", "general.localize": "de,fr" });
        let (code, s) = call(&f.app, Method::PUT, "/api/settings", Some(changes)).await;
        assert_eq!(code, StatusCode::OK, "{s}");
        assert_eq!(s["tmdb_key"], "****1234");
        assert_eq!(s["has_tmdb_key"], true);
        assert!(!s.to_string().contains("secretkey"), "key never sent back");
        assert_eq!(s["localize"], json!(["de", "fr"]));
        assert!(s["music_format"].as_str().unwrap().contains("{album}"));
        assert_eq!(s["exists"], true);
        assert_eq!(
            call(&f.app, Method::GET, "/api/status", None).await.1["online"],
            true
        );

        let (code, err) = call(
            &f.app,
            Method::PUT,
            "/api/settings",
            Some(json!({ "general.language": "xx" })),
        )
        .await;
        assert_eq!(code, StatusCode::BAD_REQUEST);
        assert!(err["error"].as_str().unwrap().contains("unknown language"));
    }

    #[tokio::test]
    async fn format_check_and_preview() {
        let f = fixture();
        let (_, ok) = call(
            &f.app,
            Method::POST,
            "/api/format/check",
            Some(json!({ "format": "{n} {s00e00}" })),
        )
        .await;
        assert_eq!(ok["ok"], true);
        let (_, bad) = call(
            &f.app,
            Method::POST,
            "/api/format/check",
            Some(json!({ "format": "ab{n" })),
        )
        .await;
        assert_eq!(bad["ok"], false);
        assert!(bad["column"].as_u64().is_some());

        let format = "{ audio.language =~ /de/ ? localize.de.n : n } {s00e00}{' CD'+pi}{'.'+lang}";
        let req =
            json!({ "format": format, "kind": "episode", "german_audio": true, "subtitle": "de" });
        let (_, p) = call(&f.app, Method::POST, "/api/format/preview", Some(req)).await;
        assert_eq!(p["path"], "Avatar – Der Herr der Elemente S01E01.ger.srt");
        assert_eq!(p["empty_blocks"][0]["block"], "{' CD'+pi}");

        let req = json!({ "format": "{ny}{'_'+vf}", "kind": "movie" });
        let (_, p) = call(&f.app, Method::POST, "/api/format/preview", Some(req)).await;
        assert_eq!(p["path"], "Dune - Part Two (2024)_2160p.mkv");

        let req = json!({ "format": "{monthName} {date} {time} {camera}", "kind": "photo", "language": "de" });
        let (_, p) = call(&f.app, Method::POST, "/api/format/preview", Some(req)).await;
        assert_eq!(
            p["path"],
            "Mai 2024-05-17 14-03-22 Apple iPhone 15 Pro.heic"
        );

        let req = json!({ "format": "{n}/{album}/{pi.pad(2)} - {t}", "kind": "music" });
        let (_, p) = call(&f.app, Method::POST, "/api/format/preview", Some(req)).await;
        let sep = std::path::MAIN_SEPARATOR;
        assert_eq!(
            p["path"],
            format!("Queen{sep}A Night at the Opera{sep}11 - Bohemian Rhapsody.flac")
        );

        let (_, p) = call(
            &f.app,
            Method::POST,
            "/api/format/preview",
            Some(json!({ "format": "{n", "kind": "movie" })),
        )
        .await;
        assert_eq!(p["check"]["ok"], false);
        let (code, _) = call(
            &f.app,
            Method::POST,
            "/api/format/preview",
            Some(json!({ "format": "{n}", "kind": "song" })),
        )
        .await;
        assert_eq!(code, StatusCode::BAD_REQUEST);
        let req = json!({ "format": "{n}", "kind": "movie", "subtitle": "zz" });
        assert_eq!(
            call(&f.app, Method::POST, "/api/format/preview", Some(req))
                .await
                .0,
            StatusCode::BAD_REQUEST
        );
    }

    #[tokio::test]
    async fn a_started_preview_hands_out_its_items_as_they_are_ready() {
        let f = fixture();
        let input = f.dir.path().join("in");
        fs::create_dir_all(&input).unwrap();
        fs::write(input.join("Dark.S01E01.mkv"), b"x").unwrap();
        fs::write(input.join("Dark.S01E02.mkv"), b"x").unwrap();
        fs::write(input.join("cover.jpg"), b"x").unwrap();
        let req = json!({ "inputs": [input.display().to_string()], "series_format": "/tv/{n} {s00e00}", "offline": true });
        let (code, started) = call(&f.app, Method::POST, "/api/plan/start", Some(req)).await;
        assert_eq!(code, StatusCode::OK, "{started}");
        let job = started["job"].as_u64().unwrap();
        let mut seen = Vec::new();
        let mut listed = None;
        let plan = loop {
            let url = format!("/api/plan/{job}?since={}", seen.len());
            let (code, view) = call(&f.app, Method::GET, &url, None).await;
            assert_eq!(code, StatusCode::OK, "{view}");
            if seen.is_empty() && view["files"].is_array() {
                listed = Some(view["files"].as_array().unwrap().len());
            } else if !seen.is_empty() {
                assert!(
                    view["files"].is_null(),
                    "the paths are only sent once: {view}"
                );
            }
            for item in view["items"].as_array().unwrap() {
                seen.push(item["index"].as_u64().unwrap());
                assert_eq!(item["status"], "rename", "{item}");
            }
            assert_eq!(view["ready"].as_u64().unwrap() as usize, seen.len());
            if view["finished"] == true {
                assert_eq!(view["total"], 2, "media files");
                break view["plan"].clone();
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        };
        seen.sort_unstable();
        assert_eq!(seen, vec![0, 1], "each media file once");
        assert_eq!(listed, Some(2), "the paths came before or with the items");
        let items = plan["items"].as_array().unwrap();
        assert_eq!(
            items.len(),
            3,
            "the whole plan has the other files too: {plan}"
        );
        assert!(plan["id"].as_u64().is_some());
        assert_eq!(plan["nested"], json!([]), "no archives inside archives");
        let (code, _) = call(&f.app, Method::GET, "/api/plan/999", None).await;
        assert_eq!(code, StatusCode::BAD_REQUEST);
    }

    #[tokio::test]
    async fn a_custom_format_names_every_kind_of_file() {
        let f = fixture();
        let input = f.dir.path().join("in");
        fs::create_dir_all(&input).unwrap();
        fs::write(input.join("Arrival.2016.mkv"), b"x").unwrap();
        fs::write(input.join("Dark.S01E01.mkv"), b"x").unwrap();
        let req = |format: &str, kind: &str, source: Option<String>| {
            json!({ "inputs": [input.display().to_string()], "custom_format": format,
                "kind": kind, "offline": true, "source": source })
        };
        let target = |item: &Value| item["target"].as_str().unwrap().replace('\\', "/");

        let body = Some(req("/own/{n}", "auto", None));
        let (code, plan) = call(&f.app, Method::POST, "/api/plan", body).await;
        assert_eq!(code, StatusCode::OK, "{plan}");
        assert!(target(&plan["items"][0]).ends_with("/own/Arrival.mkv"));
        assert!(target(&plan["items"][1]).ends_with("/own/Dark.mkv"));

        // Live result: the first file, with the files to choose from.
        let body = Some(req("/own/{n}", "auto", None));
        let (code, tried) = call(&f.app, Method::POST, "/api/plan/try", body).await;
        assert_eq!(code, StatusCode::OK, "{tried}");
        assert_eq!(tried["files"].as_array().unwrap().len(), 2);
        assert!(target(&tried["item"]).ends_with("/own/Arrival.mkv"));

        let dark = tried["files"][1].as_str().unwrap().to_string();
        let body = Some(req("/own/{n} {s00e00}", "auto", Some(dark.clone())));
        let (_, tried) = call(&f.app, Method::POST, "/api/plan/try", body).await;
        assert!(target(&tried["item"]).ends_with("/own/Dark S01E01.mkv"));
        let body = Some(req("/own/{n}", "movie", Some(dark)));
        let (_, tried) = call(&f.app, Method::POST, "/api/plan/try", body).await;
        assert_eq!(tried["item"]["status"], "skip", "the type still counts");

        for bad in [" ", "{n"] {
            let body = Some(req(bad, "auto", None));
            let (code, _) = call(&f.app, Method::POST, "/api/plan/try", body).await;
            assert_eq!(code, StatusCode::BAD_REQUEST, "{bad}");
        }
    }

    #[tokio::test]
    async fn presets_are_saved_used_by_watched_folders_and_removed() {
        let f = fixture();
        let save = |name: &str, format: &str| Some(json!({ "name": name, "format": format }));
        let (code, list) = call(
            &f.app,
            Method::POST,
            "/api/presets",
            save("Kids", "/kids/{n}"),
        )
        .await;
        assert_eq!(code, StatusCode::OK, "{list}");
        assert_eq!(list, json!([{ "name": "Kids", "format": "/kids/{n}" }]));
        let (code, _) = call(&f.app, Method::POST, "/api/presets", save("Bad", "{n")).await;
        assert_eq!(code, StatusCode::BAD_REQUEST);
        let (_, s) = call(&f.app, Method::GET, "/api/settings", None).await;
        assert_eq!(s["presets"][0]["name"], "Kids");
        assert_eq!(s["drives_fallback"], true);

        let folder = f.dir.path().join("in").display().to_string();
        let body = Some(json!({ "path": folder }));
        call(&f.app, Method::POST, "/api/watch/folders", body).await;
        let options = |preset: &str| {
            Some(
                json!({ "folder": folder, "enabled": false, "action": "test", "interval": 30,
                "settle": 0, "kind": "auto", "series_format": "", "movie_format": "",
                "music_format": "", "drive": "", "preset": preset }),
            )
        };
        let (code, _) = call(&f.app, Method::PUT, "/api/watch/folders", options("Nope")).await;
        assert_eq!(code, StatusCode::BAD_REQUEST, "unknown preset");
        let (code, _) = call(&f.app, Method::PUT, "/api/watch/folders", options("Kids")).await;
        assert_eq!(code, StatusCode::OK);
        let remove = Some(json!({ "name": "kids" }));
        let (code, error) = call(&f.app, Method::POST, "/api/presets/remove", remove.clone()).await;
        assert_eq!(code, StatusCode::BAD_REQUEST, "in use: {error}");
        call(&f.app, Method::PUT, "/api/watch/folders", options("")).await;
        let (code, list) = call(&f.app, Method::POST, "/api/presets/remove", remove.clone()).await;
        assert_eq!(code, StatusCode::OK);
        assert_eq!(list, json!([]));
        let (code, _) = call(&f.app, Method::POST, "/api/presets/remove", remove).await;
        assert_eq!(code, StatusCode::BAD_REQUEST);
    }

    #[tokio::test]
    async fn names_and_bindings_of_a_preview_can_be_changed() {
        let f = fixture();
        let input = f.dir.path().join("in");
        fs::create_dir_all(&input).unwrap();
        for name in [
            "Dark.S01E01.mkv",
            "Dark.S01E02.mkv",
            "Dark.S01E02.de.srt",
            "cover.jpg",
        ] {
            fs::write(input.join(name), b"x").unwrap();
        }
        let lib = f.dir.path().join("lib").display().to_string();
        let source = |name: &str| input.join(name).display().to_string();
        let mut req = json!({ "inputs": [input.display().to_string()], "offline": true,
            "series_format": format!("{lib}/{{n}}/{{n}} {{s00e00}}{{'.'+lang}}") });
        let (_, plan) = call(&f.app, Method::POST, "/api/plan", Some(req.clone())).await;
        let id = plan["id"].as_u64().unwrap();
        let fields_url = format!("/api/plans/{id}/fields");
        let edit_url = format!("/api/plans/{id}/edit");
        let both = json!([source("Dark.S01E01.mkv"), source("Dark.S01E02.mkv")]);

        let body = Some(json!({ "sources": both }));
        let (code, view) = call(&f.app, Method::POST, &fields_url, body).await;
        assert_eq!(code, StatusCode::OK, "{view}");
        let field = |view: &Value, name: &str| {
            let list = view["fields"].as_array().unwrap();
            list.iter().find(|f| f["name"] == name).unwrap().clone()
        };
        assert_eq!(field(&view, "n")["value"], "Dark");
        assert_eq!(field(&view, "e")["mixed"], true);
        assert_eq!(field(&view, "e")["used"], true);
        assert_eq!(view["name"], Value::Null, "several files");
        assert!(view["folder"].as_str().unwrap().ends_with("Dark"));

        // Trying changes nothing.
        let target = |plan: &Value, name: &str| {
            let items = plan["items"].as_array().unwrap();
            let item = items.iter().find(|i| i["source"] == source(name)).unwrap();
            let target = item["target"].as_str().unwrap().replace('\\', "/");
            target.rsplit_once("lib/").unwrap().1.to_string()
        };
        let change = json!({ "sources": both, "bindings": { "n": "1899" }, "dry": true });
        let (_, tried) = call(&f.app, Method::POST, &edit_url, Some(change.clone())).await;
        assert_eq!(tried["items"].as_array().unwrap().len(), 2);
        assert_eq!(target(&tried, "Dark.S01E01.mkv"), "1899/1899 S01E01.mkv");
        let (_, view) = call(
            &f.app,
            Method::POST,
            &fields_url,
            Some(json!({ "sources": both })),
        )
        .await;
        assert_eq!(field(&view, "n")["value"], "Dark");

        let cover = json!({ "sources": [source("cover.jpg")], "name": "folder", "dry": true });
        let (_, tried) = call(&f.app, Method::POST, &edit_url, Some(cover)).await;
        assert_eq!(tried["items"].as_array().unwrap().len(), 1);
        assert_eq!(target(&tried, "cover.jpg"), "Dark/folder.jpg");

        let mut change = change;
        change["dry"] = json!(false);
        call(&f.app, Method::POST, &edit_url, Some(change)).await;
        let name = json!({ "sources": [source("Dark.S01E02.mkv")], "name": "Zwei" });
        let (code, plan) = call(&f.app, Method::POST, &edit_url, Some(name)).await;
        assert_eq!(code, StatusCode::OK, "{plan}");
        assert_eq!(target(&plan, "Dark.S01E01.mkv"), "1899/1899 S01E01.mkv");
        assert_eq!(target(&plan, "Dark.S01E02.mkv"), "1899/Zwei.mkv");
        assert_eq!(target(&plan, "Dark.S01E02.de.srt"), "1899/Zwei.de.srt");

        for wrong in [
            json!({ "sources": both, "name": "x" }),
            json!({ "sources": both, "bindings": { "s": "one" } }),
        ] {
            let (code, _) = call(&f.app, Method::POST, &edit_url, Some(wrong)).await;
            assert_eq!(code, StatusCode::BAD_REQUEST);
        }

        // Files of different kinds share a selection: what a file does not have is left out.
        let music = json!({ "sources": both, "bindings": { "albumArtist": "X" }, "dry": true });
        let (_, tried) = call(&f.app, Method::POST, &edit_url, Some(music)).await;
        assert_eq!(
            tried["items"][0]["edit"]["bindings"],
            json!({ "n": "1899" })
        );

        // Another preview of the files keeps the changes when it is given them.
        let edits: Vec<Value> = plan["items"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|i| !i["edit"].is_null())
            .map(|i| json!({ "source": i["source"], "edit": i["edit"] }))
            .collect();
        assert_eq!(edits.len(), 2);
        req["edits"] = json!(edits);
        let (_, again) = call(&f.app, Method::POST, "/api/plan", Some(req)).await;
        assert_eq!(target(&again, "Dark.S01E02.de.srt"), "1899/Zwei.de.srt");

        // Back to the format for one file, then apply.
        let reset = json!({ "sources": [source("Dark.S01E01.mkv")], "reset": true });
        let (_, plan) = call(&f.app, Method::POST, &edit_url, Some(reset)).await;
        assert_eq!(target(&plan, "Dark.S01E01.mkv"), "Dark/Dark S01E01.mkv");
        let apply = json!({ "id": id, "action": "move" });
        let (code, _) = call(&f.app, Method::POST, "/api/apply", Some(apply)).await;
        assert_eq!(code, StatusCode::OK);
        for file in ["Dark/Dark S01E01.mkv", "1899/Zwei.mkv", "1899/Zwei.de.srt"] {
            assert!(f.dir.path().join("lib").join(file).exists(), "{file}");
        }
        let (code, _) = call(
            &f.app,
            Method::POST,
            &fields_url,
            Some(json!({ "sources": both })),
        )
        .await;
        assert_eq!(code, StatusCode::BAD_REQUEST, "applied");
    }

    #[tokio::test]
    async fn changed_values_are_written_into_music_tags_and_undone() {
        use mediasort_application::ports::TagReader;
        let f = fixture();
        let input = f.dir.path().join("in");
        fs::create_dir_all(&input).unwrap();
        let song = input.join("song.mp3");
        let data = include_bytes!("../../infra/testdata/tiny.mp3");
        fs::write(&song, data).unwrap();
        let source = song.display().to_string();
        let req = json!({ "inputs": [input.display().to_string()], "offline": true });
        let (_, plan) = call(&f.app, Method::POST, "/api/plan", Some(req)).await;
        let id = &plan["id"];
        let fields = json!({ "sources": [source] });
        let url = format!("/api/plans/{id}/fields");
        let (_, view) = call(&f.app, Method::POST, &url, Some(fields.clone())).await;
        assert_eq!(view["music"], true);
        assert_eq!(view["tags"], Value::Null, "nothing changed yet");
        let edit = json!({ "sources": [source], "tags": true,
            "bindings": { "albumArtist": "AC/DC", "genre": "Hard Rock" } });
        let edit_url = format!("/api/plans/{id}/edit");
        let (_, plan) = call(&f.app, Method::POST, &edit_url, Some(edit)).await;
        assert_eq!(plan["items"][0]["writes_tags"], true);
        let (_, view) = call(&f.app, Method::POST, &url, Some(fields)).await;
        assert_eq!(view["tags"], true);

        let apply = json!({ "id": id, "action": "move" });
        let (code, done) = call(&f.app, Method::POST, "/api/apply", Some(apply)).await;
        assert_eq!(code, StatusCode::OK, "{done}");
        let moved = input.join("AC-DC/Hits (1990)/03 - Thunder.mp3");
        let tags = mediasort_infra::LoftyTagReader
            .read_tags(&moved)
            .unwrap()
            .unwrap();
        assert_eq!(tags.album_artist.as_deref(), Some("AC/DC"));
        assert_eq!(tags.genre.as_deref(), Some("Hard Rock"));
        assert_eq!(tags.album.as_deref(), Some("Hits"));

        let undo = format!("/api/history/{}/undo", done["history"]);
        let (code, undone) = call(&f.app, Method::POST, &undo, None).await;
        assert_eq!(code, StatusCode::OK, "{undone}");
        assert!(fs::read(&song).unwrap() == data, "byte for byte");
    }

    #[tokio::test]
    async fn a_preview_can_be_stopped() {
        let f = fixture();
        let input = f.dir.path().join("in");
        fs::create_dir_all(&input).unwrap();
        for n in 1..=8 {
            fs::write(input.join(format!("Dark.S01E0{n}.mkv")), b"x").unwrap();
        }
        let req = json!({ "inputs": [input.display().to_string()], "series_format": "/tv/{n} {s00e00}", "offline": true });
        let (_, started) = call(&f.app, Method::POST, "/api/plan/start", Some(req)).await;
        let job = started["job"].as_u64().unwrap();
        let (code, body) = call(
            &f.app,
            Method::POST,
            &format!("/api/plan/{job}/cancel"),
            None,
        )
        .await;
        assert_eq!(code, StatusCode::OK, "{body}");
        let plan = loop {
            let (_, view) = call(&f.app, Method::GET, &format!("/api/plan/{job}"), None).await;
            if view["finished"] == true {
                break view["plan"].clone();
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        };
        let items = plan["items"].as_array().unwrap();
        assert_eq!(items.len(), 8, "every file is in the plan: {plan}");
        assert!(
            items.iter().all(|i| i["status"] == "rename"
                || i["reason"] == "not looked up: the preview was stopped"),
            "{plan}"
        );
        let (code, _) = call(&f.app, Method::POST, "/api/plan/999/cancel", None).await;
        assert_eq!(code, StatusCode::BAD_REQUEST);
    }

    #[tokio::test]
    async fn photos_are_tagged_when_the_preview_is_applied() {
        use mediasort_application::ports::PhotoReader;
        let f = fixture();
        let input = f.dir.path().join("in");
        fs::create_dir_all(&input).unwrap();
        let jpeg = include_bytes!("../../infra/testdata/tiny.jpg");
        fs::write(input.join("IMG_20240517_140322.jpg"), jpeg).unwrap();
        fs::write(input.join("IMG_20240517_140322.mov"), b"video").unwrap();
        let lib = f
            .dir
            .path()
            .join("fotos")
            .display()
            .to_string()
            .replace('\\', "/");
        let req = json!({ "inputs": [input.display().to_string()], "kind": "photo",
            "custom_format": format!("{lib}/{{y}}/{{date}} {{time}}"),
            "photo_tags": "Urlaub, Familie", "remove_location": true });
        let (code, plan) = call(&f.app, Method::POST, "/api/plan", Some(req)).await;
        assert_eq!(code, StatusCode::OK, "{plan}");
        let items = plan["items"].as_array().unwrap();
        assert_eq!(items.len(), 2, "{plan}");
        assert!(
            items[0]["warnings"].as_array().unwrap().is_empty(),
            "{plan}"
        );
        let id = plan["id"].as_u64().unwrap();
        let (code, results) = call(
            &f.app,
            Method::POST,
            "/api/apply",
            Some(json!({ "id": id, "action": "move" })),
        )
        .await;
        assert_eq!(code, StatusCode::OK, "{results}");
        assert_eq!(results["post"][0]["step"], "photo-metadata", "{results}");
        assert_eq!(results["post"][0]["ok"], true, "{results}");
        let photo = f.dir.path().join("fotos/2024/2024-05-17 14-03-22.jpg");
        let read = mediasort_infra::ExifPhotos.read_photo(&photo).unwrap();
        assert_eq!(read.keywords, ["Urlaub", "Familie"]);
        assert!(
            f.dir
                .path()
                .join("fotos/2024/2024-05-17 14-03-22.mov")
                .exists()
        );
    }

    #[tokio::test]
    async fn plan_then_apply_moves_files() {
        let f = fixture();
        let input = f.dir.path().join("in");
        fs::create_dir_all(&input).unwrap();
        fs::write(input.join("Dark.S01E02.mkv"), b"x").unwrap();
        fs::write(input.join("holiday.mp4"), b"x").unwrap();
        let lib = f
            .dir
            .path()
            .join("lib")
            .display()
            .to_string()
            .replace('\\', "/");
        let req = json!({ "inputs": [input.display().to_string()], "series_format": format!("{lib}/{{n}}/{{n}} {{s00e00}}"), "offline": true });
        let (code, plan) = call(&f.app, Method::POST, "/api/plan", Some(req)).await;
        assert_eq!(code, StatusCode::OK, "{plan}");
        let items = plan["items"].as_array().unwrap();
        assert_eq!(items.len(), 2);
        assert_eq!(items[0]["status"], "rename");
        assert!(
            items[0]["target"]
                .as_str()
                .unwrap()
                .ends_with("Dark S01E02.mkv")
        );
        assert_eq!(items[1]["status"], "skip");
        assert_eq!(items[0]["matched"]["kind"], "series");
        assert_eq!(items[0]["matched"]["title"], "Dark");
        assert_eq!(items[0]["matched"]["query"], "Dark");
        assert_eq!(items[0]["matched"]["id"], Value::Null, "offline: no id");
        assert_eq!(items[1]["matched"], Value::Null);
        let id = plan["id"].as_u64().unwrap();

        let movies_only =
            json!({ "inputs": [input.display().to_string()], "offline": true, "kind": "movie" });
        let (_, other) = call(&f.app, Method::POST, "/api/plan", Some(movies_only)).await;
        assert_eq!(other["items"][0]["status"], "skip", "{other}");
        let music = json!({ "inputs": [input.display().to_string()], "kind": "books" });
        let (code, _) = call(&f.app, Method::POST, "/api/plan", Some(music)).await;
        assert_eq!(code, StatusCode::BAD_REQUEST);

        let (code, results) = call(
            &f.app,
            Method::POST,
            "/api/apply",
            Some(json!({ "id": id, "action": "move" })),
        )
        .await;
        assert_eq!(code, StatusCode::OK, "{results}");
        assert_eq!(results["post"], json!([]), "no steps configured");
        let results = &results["results"];
        assert_eq!(results[0]["status"], "done");
        assert_eq!(results[1]["status"], "skipped");
        assert!(
            f.dir
                .path()
                .join("lib")
                .join("Dark")
                .join("Dark S01E02.mkv")
                .exists()
        );

        let (code, err) = call(
            &f.app,
            Method::POST,
            "/api/apply",
            Some(json!({ "id": id, "action": "move" })),
        )
        .await;
        assert_eq!(code, StatusCode::BAD_REQUEST, "a plan runs once");
        assert!(
            err["error"]
                .as_str()
                .unwrap()
                .contains("no longer available")
        );
    }

    #[tokio::test]
    async fn only_ticked_rows_are_applied() {
        let f = fixture();
        let input = f.dir.path().join("in");
        fs::create_dir_all(&input).unwrap();
        fs::write(input.join("Dark.S01E02.mkv"), b"x").unwrap();
        fs::write(input.join("Dark.nfo"), b"x").unwrap();
        let lib = f.dir.path().join("lib");
        let format = format!(
            "{}/{{n}}/{{n}} {{s00e00}}",
            lib.display().to_string().replace('\\', "/")
        );
        let plan = |f: &Fixture| {
            let req = json!({ "inputs": [input.display().to_string()], "series_format": format, "offline": true });
            let app = f.app.clone();
            async move { call(&app, Method::POST, "/api/plan", Some(req)).await.1 }
        };

        let p = plan(&f).await;
        let items = p["items"].as_array().unwrap();
        assert_eq!(items.len(), 2, "{p}");
        assert_eq!(items[0]["extra"], false);
        assert_eq!(items[1]["extra"], true);
        assert!(items[1]["target"].as_str().unwrap().ends_with("Dark.nfo"));
        let (_, results) = call(
            &f.app,
            Method::POST,
            "/api/apply",
            Some(json!({ "id": p["id"], "action": "copy" })),
        )
        .await;
        assert_eq!(
            results["results"].as_array().unwrap().len(),
            1,
            "extras left out: {results}"
        );
        assert!(!lib.join("Dark").join("Dark.nfo").exists());

        let p = plan(&f).await;
        let items = p["items"].as_array().unwrap();
        let (_, results) = call(
            &f.app,
            Method::POST,
            "/api/apply",
            Some(json!({ "id": p["id"], "action": "copy", "selected": [items[1]["source"]] })),
        )
        .await;
        assert_eq!(
            results["results"].as_array().unwrap().len(),
            1,
            "only the ticked row: {results}"
        );
        assert!(lib.join("Dark").join("Dark.nfo").exists());
    }

    #[tokio::test]
    async fn post_processing_is_configured_and_runs_after_apply() {
        let f = fixture();
        let (code, post) = call(&f.app, Method::GET, "/api/postprocess", None).await;
        assert_eq!(code, StatusCode::OK, "{post}");
        assert_eq!(post["builtins"][0]["id"], "playlist");
        assert_eq!(post["series"], json!([]));

        let bad = json!({ "series": ["Nope"] });
        let (code, err) = call(&f.app, Method::PUT, "/api/postprocess", Some(bad)).await;
        assert_eq!(code, StatusCode::BAD_REQUEST);
        assert!(
            err["error"]
                .as_str()
                .unwrap()
                .contains("unknown step 'Nope'"),
            "{err}"
        );
        let dup = json!({ "scripts": [{ "name": "A", "command": "x" }, { "name": "a", "command": "y" }] });
        assert_eq!(
            call(&f.app, Method::PUT, "/api/postprocess", Some(dup))
                .await
                .0,
            StatusCode::BAD_REQUEST
        );

        let good = json!({
            "series": ["playlist", "touch"],
            "scripts": [{ "name": " Notify ", "command": "echo hi\necho there" }]
        });
        let (code, post) = call(&f.app, Method::PUT, "/api/postprocess", Some(good)).await;
        assert_eq!(code, StatusCode::OK, "{post}");
        assert_eq!(post["series"], json!(["playlist", "touch"]));
        assert_eq!(post["scripts"][0]["name"], "Notify");
        assert_eq!(post["scripts"][0]["command"], "echo hi\necho there");
        let text = fs::read_to_string(f.dir.path().join("config.toml")).unwrap();
        assert!(text.contains("[[postprocess.scripts]]"), "{text}");

        let input = f.dir.path().join("in");
        fs::create_dir_all(&input).unwrap();
        fs::write(input.join("Dark.S01E02.mkv"), b"x").unwrap();
        let lib = f.dir.path().join("lib");
        let format = format!(
            "{}/{{n}}/{{n}} {{s00e00}}",
            lib.display().to_string().replace('\\', "/")
        );
        let req = json!({ "inputs": [input.display().to_string()], "series_format": format, "offline": true });
        let (_, p) = call(&f.app, Method::POST, "/api/plan", Some(req)).await;
        let (code, applied) = call(
            &f.app,
            Method::POST,
            "/api/apply",
            Some(json!({ "id": p["id"], "action": "copy" })),
        )
        .await;
        assert_eq!(code, StatusCode::OK, "{applied}");
        let post = applied["post"].as_array().unwrap();
        assert_eq!(post.len(), 2, "{applied}");
        assert_eq!(post[0]["kind"], "series");
        assert_eq!(post[0]["step"], "playlist");
        assert_eq!(post[0]["label"], "Create playlist");
        assert_eq!(post[0]["ok"], true, "{applied}");
        assert_eq!(post[1]["step"], "touch");
        let playlist = fs::read_to_string(lib.join("Dark").join("Dark.m3u")).unwrap();
        assert_eq!(playlist, "#EXTM3U\nDark S01E02.mkv\n");
    }

    #[tokio::test]
    async fn apply_runs_as_a_job_with_progress_per_file() {
        let f = fixture();
        let input = f.dir.path().join("in");
        fs::create_dir_all(&input).unwrap();
        fs::write(input.join("Dark.S01E02.mkv"), vec![7u8; 300_000]).unwrap();
        let lib = f.dir.path().join("lib");
        let format = format!(
            "{}/{{n}}/{{n}} {{s00e00}}",
            lib.display().to_string().replace('\\', "/")
        );
        let req = json!({ "inputs": [input.display().to_string()], "series_format": format, "offline": true });
        let (_, p) = call(&f.app, Method::POST, "/api/plan", Some(req)).await;
        let (code, started) = call(
            &f.app,
            Method::POST,
            "/api/apply/start",
            Some(json!({ "id": p["id"], "action": "copy" })),
        )
        .await;
        assert_eq!(code, StatusCode::OK, "{started}");
        let uri = format!("/api/apply/{}", started["job"]);
        let mut view = json!(null);
        for _ in 0..100 {
            view = call(&f.app, Method::GET, &uri, None).await.1;
            if view["finished"] == true {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
        assert_eq!(view["finished"], true, "{view}");
        let row = &view["results"][0];
        assert_eq!(row["status"], "done", "{view}");
        assert_eq!(row["total"], 300_000);
        assert_eq!(row["done"], 300_000);
        assert!(lib.join("Dark").join("Dark S01E02.mkv").exists());

        let history_id = view["history"].as_u64().expect("recorded");
        let (_, runs) = call(&f.app, Method::GET, "/api/history", None).await;
        assert_eq!(runs[0]["id"], history_id, "{runs}");
        assert_eq!(runs[0]["action"], "copy");
        assert_eq!(runs[0]["origin"], "rename");
        assert!(
            runs[0]["files"][0]["to"]
                .as_str()
                .unwrap()
                .ends_with("Dark S01E02.mkv")
        );
        let uri = format!("/api/history/{history_id}/undo");
        let (code, undone) = call(&f.app, Method::POST, &uri, None).await;
        assert_eq!(code, StatusCode::OK, "{undone}");
        assert_eq!(undone[0]["status"], "removed");
        assert!(
            !lib.join("Dark").exists(),
            "the copy and its new folder are gone"
        );
        assert!(input.join("Dark.S01E02.mkv").exists(), "the original stays");
        let (code, _) = call(&f.app, Method::POST, &uri, None).await;
        assert_eq!(code, StatusCode::BAD_REQUEST, "undo runs once");
        let (_, runs) = call(&f.app, Method::GET, "/api/history", None).await;
        assert!(runs[0]["undone"].is_u64());

        let (code, _) = call(&f.app, Method::GET, "/api/apply/999", None).await;
        assert_eq!(code, StatusCode::BAD_REQUEST);
        let (code, _) = call(
            &f.app,
            Method::POST,
            "/api/apply/start",
            Some(json!({ "id": p["id"], "action": "copy" })),
        )
        .await;
        assert_eq!(code, StatusCode::BAD_REQUEST, "a plan runs once");
    }

    #[tokio::test]
    async fn plan_errors() {
        let f = fixture();
        assert_eq!(
            call(
                &f.app,
                Method::POST,
                "/api/plan",
                Some(json!({ "inputs": [" "] }))
            )
            .await
            .0,
            StatusCode::BAD_REQUEST
        );
        let (code, err) = call(
            &f.app,
            Method::POST,
            "/api/plan",
            Some(json!({ "inputs": ["Z:/no/such/folder"] })),
        )
        .await;
        assert_eq!(code, StatusCode::BAD_REQUEST);
        assert!(
            err["error"].as_str().unwrap().contains("does not exist"),
            "{err}"
        );
        let req = json!({ "inputs": [f.dir.path().display().to_string()], "movie_format": "{n" });
        let (code, err) = call(&f.app, Method::POST, "/api/plan", Some(req)).await;
        assert_eq!(code, StatusCode::BAD_REQUEST);
        assert!(err["error"].as_str().unwrap().starts_with("movie format"));
        let req = json!({ "id": 1, "action": "delete" });
        assert_eq!(
            call(&f.app, Method::POST, "/api/apply", Some(req)).await.0,
            StatusCode::BAD_REQUEST
        );
    }

    #[tokio::test]
    async fn picking_matches_needs_a_key_and_a_known_kind() {
        let f = fixture();
        let req = json!({ "inputs": [f.dir.path().display().to_string()],
            "matches": [{ "kind": "books", "query": "Dark", "id": 1 }] });
        let (code, err) = call(&f.app, Method::POST, "/api/plan", Some(req)).await;
        assert_eq!(code, StatusCode::BAD_REQUEST);
        assert!(
            err["error"].as_str().unwrap().contains("unknown kind"),
            "{err}"
        );
        let req = json!({ "inputs": [f.dir.path().display().to_string()], "offline": true,
            "matches": [{ "kind": "Series", "query": "Dark", "id": 70523 }] });
        let (code, plan) = call(&f.app, Method::POST, "/api/plan", Some(req)).await;
        assert_eq!(code, StatusCode::OK, "{plan}");

        let (code, err) = call(
            &f.app,
            Method::GET,
            "/api/candidates?kind=series&query=Dark",
            None,
        )
        .await;
        assert_eq!(code, StatusCode::BAD_REQUEST);
        assert!(
            err["error"].as_str().unwrap().contains("TMDb API key"),
            "{err}"
        );
        let (code, _) = call(
            &f.app,
            Method::GET,
            "/api/candidates?kind=movie&query=%20",
            None,
        )
        .await;
        assert_eq!(code, StatusCode::BAD_REQUEST);
    }

    #[tokio::test]
    async fn watch_folders_are_added_changed_started_and_removed() {
        let f = fixture();
        let (code, err) = call(&f.app, Method::POST, "/api/watch/start", None).await;
        assert_eq!(code, StatusCode::BAD_REQUEST);
        assert!(err["error"].as_str().unwrap().contains("no folders"));

        let input = f.dir.path().join("in");
        fs::create_dir_all(&input).unwrap();
        let folder = input.display().to_string();
        let (code, body) = call(
            &f.app,
            Method::POST,
            "/api/watch/folders",
            Some(json!({ "path": folder })),
        )
        .await;
        assert_eq!(code, StatusCode::OK, "{body}");
        assert_eq!(body["added"], true);
        let watched = &body["watcher"]["folders"][0];
        assert_eq!(watched["folder"], folder.as_str());
        assert_eq!(
            watched["running"], true,
            "added folders are watched right away"
        );
        assert_eq!(watched["action"], "move");
        let (_, body) = call(
            &f.app,
            Method::POST,
            "/api/watch/folders",
            Some(json!({ "path": format!("{folder}/") })),
        )
        .await;
        assert_eq!(body["added"], false);
        let (code, _) = call(
            &f.app,
            Method::POST,
            "/api/watch/folders",
            Some(json!({ "path": " " })),
        )
        .await;
        assert_eq!(code, StatusCode::BAD_REQUEST);

        // Changing its options; a broken format is refused.
        let mut options = json!({ "folder": folder, "enabled": false, "action": "test", "interval": 1,
            "settle": 0, "kind": "movie", "series_format": "", "movie_format": "{n", "music_format": "" });
        let (code, err) = call(
            &f.app,
            Method::PUT,
            "/api/watch/folders",
            Some(options.clone()),
        )
        .await;
        assert_eq!(code, StatusCode::BAD_REQUEST);
        assert!(
            err["error"].as_str().unwrap().contains("movie format"),
            "{err}"
        );
        options["movie_format"] = json!("{n} ({y})");
        let (code, status) = call(
            &f.app,
            Method::PUT,
            "/api/watch/folders",
            Some(options.clone()),
        )
        .await;
        assert_eq!(code, StatusCode::OK, "{status}");
        assert_eq!(status["running"], false, "stopped");
        let watched = &status["folders"][0];
        assert_eq!(
            (
                &watched["kind"],
                &watched["action"],
                &watched["movie_format"]
            ),
            (&json!("movie"), &json!("test"), &json!("{n} ({y})"))
        );
        options["enabled"] = json!(true);
        let (_, status) = call(&f.app, Method::PUT, "/api/watch/folders", Some(options)).await;
        assert_eq!(status["folders"][0]["running"], true);

        let (_, stopped) = call(&f.app, Method::POST, "/api/watch/stop", None).await;
        assert_eq!(stopped["running"], false);
        assert_eq!(
            stopped["folders"][0]["enabled"], true,
            "stop keeps the settings"
        );
        let (code, started) = call(&f.app, Method::POST, "/api/watch/start", None).await;
        assert_eq!(code, StatusCode::OK, "{started}");
        assert_eq!(started["running"], true);

        let (code, removed) = call(
            &f.app,
            Method::POST,
            "/api/watch/folders/remove",
            Some(json!({ "path": folder })),
        )
        .await;
        assert_eq!(code, StatusCode::OK, "{removed}");
        assert_eq!(removed, json!({ "running": false, "folders": [] }));
        let (_, log) = call(&f.app, Method::GET, "/api/watch/log?after=0", None).await;
        let messages: Vec<&str> = log
            .as_array()
            .unwrap()
            .iter()
            .map(|e| e["message"].as_str().unwrap())
            .collect();
        assert!(
            messages.iter().any(|m| m.starts_with("Watching ")),
            "{messages:?}"
        );
        assert!(messages.last().unwrap().starts_with("Stopped watching"));
    }

    #[tokio::test]
    async fn open_in_the_window() {
        let dir = tempfile::tempdir().unwrap();
        let state = AppState::new(dir.path().join("config.toml"));
        let app = router(state.clone());
        let paths = json!({ "paths": ["D:/a", "D:/b"] });
        let (_, body) = call(&app, Method::POST, "/api/open", Some(paths.clone())).await;
        assert_eq!(body["opened"], false, "no window without an opener");
        let seen = Arc::new(Mutex::new(Vec::new()));
        let sink = seen.clone();
        state.set_opener(Arc::new(move |r: OpenRequest| sink.lock().unwrap().push(r)));
        let (_, body) = call(&app, Method::POST, "/api/open", Some(paths)).await;
        assert_eq!(body["opened"], true);
        call(
            &app,
            Method::POST,
            "/api/open",
            Some(json!({ "tab": "watch" })),
        )
        .await;
        let seen = seen.lock().unwrap();
        assert_eq!(seen[0].paths, vec!["D:/a", "D:/b"]);
        assert_eq!(seen[1].tab.as_deref(), Some("watch"));
    }

    #[test]
    fn open_request_hash() {
        assert_eq!(OpenRequest::default().hash(), "watch");
        let tab = OpenRequest {
            paths: vec![],
            tab: Some("settings".into()),
        };
        assert_eq!(tab.hash(), "settings");
        let paths = OpenRequest {
            paths: vec![r"D:\Down loads".into(), "C:/Temp;/ä&b".into()],
            tab: None,
        };
        assert_eq!(
            paths.hash(),
            "rename?path=D%3A%5CDown%20loads&path=C%3A%2FTemp%3B%2F%C3%A4%26b"
        );
    }

    #[tokio::test]
    async fn serve_on_stops_on_signal() {
        let dir = tempfile::tempdir().unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let (tx, rx) = tokio::sync::oneshot::channel::<()>();
        let server = tokio::spawn(serve_on(
            listener,
            AppState::new(dir.path().join("c.toml")),
            false,
            async {
                let _ = rx.await;
            },
        ));
        tx.send(()).unwrap();
        server.await.unwrap().unwrap();
    }

    #[tokio::test]
    async fn browse_folders() {
        let f = fixture();
        fs::create_dir_all(f.dir.path().join("Movies")).unwrap();
        fs::create_dir_all(f.dir.path().join(".hidden")).unwrap();
        fs::write(f.dir.path().join("a.mkv"), b"x").unwrap();
        let uri = format!(
            "/api/browse?path={}",
            f.dir
                .path()
                .display()
                .to_string()
                .replace('\\', "/")
                .replace(':', "%3A")
        );
        let (code, b) = call(&f.app, Method::GET, &uri, None).await;
        assert_eq!(code, StatusCode::OK, "{b}");
        assert_eq!(b["media_files"], 1);
        assert_eq!(b["dirs"].as_array().unwrap().len(), 1);
        assert_eq!(b["dirs"][0]["name"], "Movies");
        assert!(b["parent"].is_string());
        let (_, roots) = call(&f.app, Method::GET, "/api/browse", None).await;
        assert!(!roots["dirs"].as_array().unwrap().is_empty());
        assert_eq!(
            call(&f.app, Method::GET, "/api/browse?path=Z%3A/nope/nope", None)
                .await
                .0,
            StatusCode::BAD_REQUEST
        );
    }

    #[test]
    fn basic_passwords_in_utf8_and_latin1() {
        let request = |raw: &[u8]| {
            let value = format!(
                "Basic {}",
                base64::engine::general_purpose::STANDARD.encode(raw)
            );
            axum::http::Request::get("/")
                .header(header::AUTHORIZATION, value)
                .body(Body::empty())
                .unwrap()
        };
        let utf8 = "user:Grün:ß".as_bytes();
        assert_eq!(basic_password(&request(utf8)).as_deref(), Some("Grün:ß"));
        let latin1: &[u8] = &[b'u', b':', b'G', b'r', 0xfc, b'n', 0xdf];
        assert_eq!(basic_password(&request(latin1)).as_deref(), Some("Grünß"));
        assert_eq!(basic_password(&request(b":x")).as_deref(), Some("x"));
    }

    #[tokio::test]
    async fn password_protects_everything() {
        let f = fixture();
        fs::write(
            f.dir.path().join("config.toml"),
            "[web]\npassword = \"geheim\"\n",
        )
        .unwrap();
        let response = f
            .app
            .clone()
            .oneshot(
                axum::http::Request::get("/api/status")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
        assert!(response.headers().contains_key(header::WWW_AUTHENTICATE));

        let auth = |pw: &str| {
            format!(
                "Basic {}",
                base64::engine::general_purpose::STANDARD.encode(format!("user:{pw}"))
            )
        };
        let ok = axum::http::Request::get("/")
            .header(header::AUTHORIZATION, auth("geheim"))
            .body(Body::empty())
            .unwrap();
        assert_eq!(
            f.app.clone().oneshot(ok).await.unwrap().status(),
            StatusCode::OK
        );
        let wrong = axum::http::Request::get("/")
            .header(header::AUTHORIZATION, auth("nope"))
            .body(Body::empty())
            .unwrap();
        assert_eq!(
            f.app.clone().oneshot(wrong).await.unwrap().status(),
            StatusCode::UNAUTHORIZED
        );
        let (_, s) = {
            let req = axum::http::Request::get("/api/settings")
                .header(header::AUTHORIZATION, auth("geheim"))
                .body(Body::empty())
                .unwrap();
            let r = f.app.clone().oneshot(req).await.unwrap();
            let bytes = r.into_body().collect().await.unwrap().to_bytes();
            ((), serde_json::from_slice::<Value>(&bytes).unwrap())
        };
        assert_eq!(s["has_password"], true);
        assert!(!s.to_string().contains("geheim"));
    }
}
