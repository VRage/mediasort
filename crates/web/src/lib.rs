//! Web UI of mediasort: a JSON API over the use cases plus an embedded single-page front end.
//!
//! Started with `mediasort serve`. Works the same on Windows (browser on localhost) and on a NAS /
//! in Docker (browser on another machine; set `web.password` then).

mod api;
mod watcher;

use std::collections::HashMap;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::atomic::AtomicU64;
use std::sync::{Arc, Mutex};

use axum::Router;
use axum::extract::{Request, State};
use axum::http::{HeaderValue, StatusCode, header};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use base64::Engine;
use mediasort_application::rename::PlanItem;

pub use watcher::{LogEntry, Watcher, WatcherStatus};

/// Shared state of all requests.
pub struct AppState {
    pub config_path: PathBuf,
    pub watcher: Watcher,
    plans: Mutex<HashMap<u64, Vec<PlanItem>>>,
    next_plan: AtomicU64,
}

impl AppState {
    pub fn new(config_path: PathBuf) -> Arc<Self> {
        Arc::new(Self {
            config_path,
            watcher: Watcher::default(),
            plans: Mutex::new(HashMap::new()),
            next_plan: AtomicU64::new(0),
        })
    }
}

const INDEX_HTML: &str = include_str!("../assets/index.html");
const APP_JS: &str = include_str!("../assets/app.js");
const STYLE_CSS: &str = include_str!("../assets/style.css");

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
        .route("/api/status", get(api::status))
        .route(
            "/api/settings",
            get(api::get_settings).put(api::put_settings),
        )
        .route("/api/format/check", post(api::check))
        .route("/api/format/preview", post(api::preview))
        .route("/api/plan", post(api::plan))
        .route("/api/apply", post(api::apply))
        .route("/api/watch", get(api::watch_status))
        .route("/api/watch/start", post(api::watch_start))
        .route("/api/watch/stop", post(api::watch_stop))
        .route("/api/watch/log", get(api::watch_log))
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
        HeaderValue::from_static("Basic realm=\"mediasort\""),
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
    let text = String::from_utf8(decoded).ok()?;
    text.split_once(':').map(|(_, p)| p.to_string())
}

/// Runs the server until Ctrl+C / SIGTERM; optionally starts the watcher right away.
pub async fn serve(
    addr: SocketAddr,
    config_path: PathBuf,
    start_watcher: bool,
) -> std::io::Result<()> {
    let state = AppState::new(config_path);
    if start_watcher {
        let settings = api::load_settings(&state)
            .map_err(|_| std::io::Error::other("cannot read the settings"))?;
        if let Err(e) = state.watcher.start(&settings) {
            state
                .watcher
                .log
                .push("fail", None, None, format!("watcher not started: {e}"));
        }
    }
    let listener = tokio::net::TcpListener::bind(addr).await?;
    axum::serve(listener, router(state.clone()))
        .with_graceful_shutdown(shutdown_signal())
        .await?;
    let s = state.clone();
    let _ = tokio::task::spawn_blocking(move || s.watcher.stop()).await;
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
    }

    #[tokio::test]
    async fn status_and_settings() {
        let f = fixture();
        let (_, status) = call(&f.app, Method::GET, "/api/status", None).await;
        assert_eq!(status["config_exists"], false);
        assert_eq!(status["online"], false);
        assert_eq!(status["watcher"]["running"], false);

        let changes = json!({ "tmdb.api_key": "secretkey1234", "general.localize": "de,fr", "watch.folders": "D:/a, E:/b", "watch.settle": "5" });
        let (code, s) = call(&f.app, Method::PUT, "/api/settings", Some(changes)).await;
        assert_eq!(code, StatusCode::OK, "{s}");
        assert_eq!(s["tmdb_key"], "****1234");
        assert_eq!(s["has_tmdb_key"], true);
        assert!(!s.to_string().contains("secretkey"), "key never sent back");
        assert_eq!(s["localize"], json!(["de", "fr"]));
        assert_eq!(s["watch_folders"], json!(["D:/a", "E:/b"]));
        assert_eq!(s["watch_settle"], 5);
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

        let id = plan["id"].as_u64().unwrap();
        let (code, results) = call(
            &f.app,
            Method::POST,
            "/api/apply",
            Some(json!({ "id": id, "action": "move" })),
        )
        .await;
        assert_eq!(code, StatusCode::OK, "{results}");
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
    async fn watcher_start_stop_and_log() {
        let f = fixture();
        let (code, err) = call(&f.app, Method::POST, "/api/watch/start", None).await;
        assert_eq!(code, StatusCode::BAD_REQUEST);
        assert!(err["error"].as_str().unwrap().contains("no folders"));

        let input = f.dir.path().join("in");
        fs::create_dir_all(&input).unwrap();
        let changes = json!({ "watch.folders": input.display().to_string(), "watch.action": "test", "watch.interval": "1" });
        call(&f.app, Method::PUT, "/api/settings", Some(changes)).await;
        let (code, status) = call(&f.app, Method::POST, "/api/watch/start", None).await;
        assert_eq!(code, StatusCode::OK, "{status}");
        assert_eq!(status["running"], true);
        assert_eq!(
            call(&f.app, Method::GET, "/api/watch", None).await.1["running"],
            true
        );
        let (_, stopped) = call(&f.app, Method::POST, "/api/watch/stop", None).await;
        assert_eq!(stopped["running"], false);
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
        assert_eq!(messages.last(), Some(&"Watcher stopped"));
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
