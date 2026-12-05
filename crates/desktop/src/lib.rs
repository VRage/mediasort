//! Platform-independent parts of the desktop app `mediasortw`: command line, talking to an
//! already running instance, and the tray icon picture. The window and tray live in `app.rs`
//! (Windows only).

use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr};
use std::path::PathBuf;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use base64::Engine;
use clap::{Parser, Subcommand};
use mediasort_web::OpenRequest;
use serde_json::{Value, json};

/// mediasort desktop app: tray icon, app window and Explorer integration.
#[derive(Parser, Debug)]
#[command(name = "mediasortw", version)]
pub struct Args {
    /// Settings file (default: %APPDATA%\mediasort\config.toml or $MEDIASORT_CONFIG)
    #[arg(long, global = true, value_name = "FILE")]
    pub config: Option<PathBuf>,

    #[command(subcommand)]
    pub command: Option<Command>,
}

#[derive(Subcommand, Debug, Clone, PartialEq, Eq)]
pub enum Command {
    /// Open the window (Rename tab with these files or folders)
    Open { paths: Vec<PathBuf> },
    /// Add a folder to the watcher and start it
    WatchAdd { folder: PathBuf },
}

/// What the running instance should show for a command; `None` = start in the tray only.
pub fn request_for(command: Option<&Command>) -> Option<OpenRequest> {
    match command? {
        Command::Open { paths } => Some(OpenRequest {
            paths: paths.iter().map(|p| absolute(p)).collect(),
            tab: Some("rename".into()),
        }),
        Command::WatchAdd { .. } => Some(OpenRequest {
            paths: vec![],
            tab: Some("watch".into()),
        }),
    }
}

/// Absolute path as text (Explorer passes absolute paths; the command line may not).
pub fn absolute(path: &std::path::Path) -> String {
    // Explorer passes a drive root as `"D:\"`, which arrives as `D:"`.
    let text = path.to_string_lossy();
    let repaired = match text.strip_suffix('"') {
        Some(rest) => PathBuf::from(format!("{rest}\\")),
        None => path.to_path_buf(),
    };
    let path = repaired.as_path();
    std::path::absolute(path)
        .unwrap_or_else(|_| path.to_path_buf())
        .display()
        .to_string()
}

/// Address to connect to for a listen address (`0.0.0.0` → `127.0.0.1`).
pub fn connect_addr(listen: SocketAddr) -> SocketAddr {
    match listen {
        SocketAddr::V4(a) if a.ip().is_unspecified() => (Ipv4Addr::LOCALHOST, a.port()).into(),
        SocketAddr::V6(a) if a.ip().is_unspecified() => (Ipv6Addr::LOCALHOST, a.port()).into(),
        other => other,
    }
}

/// Base URL of the UI for a listen address.
pub fn base_url(listen: SocketAddr) -> String {
    format!("http://{}", connect_addr(listen))
}

/// HTTP client for a mediasort instance that is already running.
pub struct Instance {
    base: String,
    auth: Option<String>,
    agent: ureq::Agent,
}

impl Instance {
    pub fn new(listen: SocketAddr, password: &str) -> Self {
        let auth = (!password.is_empty()).then(|| {
            let token =
                base64::engine::general_purpose::STANDARD.encode(format!("mediasort:{password}"));
            format!("Basic {token}")
        });
        Self {
            base: base_url(listen),
            auth,
            agent: ureq::AgentBuilder::new()
                .timeout(Duration::from_secs(5))
                .build(),
        }
    }

    pub fn base(&self) -> &str {
        &self.base
    }

    fn request(&self, method: &str, path: &str) -> ureq::Request {
        let request = self.agent.request(method, &format!("{}{path}", self.base));
        match &self.auth {
            Some(auth) => request.set("Authorization", auth),
            None => request,
        }
    }

    fn post(&self, path: &str, body: Value) -> Result<Value> {
        match self.request("POST", path).send_json(body) {
            Ok(response) => Ok(response.into_json()?),
            Err(ureq::Error::Status(code, response)) => {
                let body: Value = response.into_json().unwrap_or(Value::Null);
                let message = body["error"]
                    .as_str()
                    .unwrap_or("request failed")
                    .to_string();
                bail!("{message} (HTTP {code})")
            }
            Err(e) => Err(e).context("mediasort is not reachable"),
        }
    }

    /// Whether a mediasort UI answers at this address.
    pub fn is_running(&self) -> bool {
        match self.request("GET", "/api/status").call() {
            Ok(response) => response
                .into_json::<Value>()
                .is_ok_and(|v| v.get("version").is_some() && v.get("watcher").is_some()),
            // Password protected, but it is a mediasort UI.
            Err(ureq::Error::Status(401, r)) => r
                .header("WWW-Authenticate")
                .is_some_and(|h| h.contains("mediasort")),
            Err(_) => false,
        }
    }

    /// Asks the running window to show something; `false` when no window is attached
    /// (plain `mediasort serve`).
    pub fn open(&self, request: &OpenRequest) -> Result<bool> {
        let answer = self.post("/api/open", serde_json::to_value(request)?)?;
        Ok(answer["opened"].as_bool().unwrap_or(false))
    }

    /// Adds a watch folder; `false` when it was already watched.
    pub fn add_folder(&self, folder: &str) -> Result<bool> {
        let answer = self.post("/api/watch/folders", json!({ "path": folder }))?;
        Ok(answer["added"].as_bool().unwrap_or(false))
    }

    /// Starts the watcher; already running is fine.
    pub fn start_watcher(&self) -> Result<()> {
        match self.post("/api/watch/start", json!({})) {
            Err(e) if e.to_string().contains("already running") => Ok(()),
            other => other.map(|_| ()),
        }
    }
}

/// Tray / window icon: rounded square with three lines (the logo of the web UI).
/// Blue while the watcher runs, grey when it is off. RGBA, `size`×`size`.
pub fn icon_rgba(size: u32, active: bool) -> Vec<u8> {
    let (r, g, b) = if active {
        (0x2f, 0x6f, 0xde)
    } else {
        (0x6a, 0x72, 0x80)
    };
    let s = size as f32;
    let radius = s * 0.22;
    let mut rgba = Vec::with_capacity((size * size * 4) as usize);
    // Lines like the logo: full, 2/3 and 1/3 width.
    let lines = [(0.28, 0.80), (0.50, 0.62), (0.72, 0.44)];
    let thickness = (s * 0.11).max(1.0);
    for y in 0..size {
        for x in 0..size {
            let (fx, fy) = (x as f32 + 0.5, y as f32 + 0.5);
            // Distance outside the rounded rectangle (≤ 0 inside).
            let dx = (radius - fx).max(fx - (s - radius)).max(0.0);
            let dy = (radius - fy).max(fy - (s - radius)).max(0.0);
            let outside = (dx * dx + dy * dy).sqrt() - radius;
            let alpha = (0.5 - outside).clamp(0.0, 1.0);
            let on_line = lines.iter().any(|(cy, right)| {
                (fy - s * cy).abs() <= thickness / 2.0 && fx >= s * 0.2 && fx <= s * right
            });
            let (pr, pg, pb) = if on_line { (255, 255, 255) } else { (r, g, b) };
            rgba.extend_from_slice(&[pr, pg, pb, (alpha * 255.0) as u8]);
        }
    }
    rgba
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader, Read, Write};
    use std::net::TcpListener;
    use std::sync::mpsc;

    #[test]
    fn parses_commands() {
        let args = Args::try_parse_from(["mediasortw"]).unwrap();
        assert_eq!(args.command, None);
        assert_eq!(request_for(None), None);

        let args = Args::try_parse_from(["mediasortw", "open", "D:/a", "D:/b"]).unwrap();
        let request = request_for(args.command.as_ref()).unwrap();
        assert_eq!(request.paths.len(), 2);
        assert!(request.paths[0].ends_with('a'));
        assert!(request.hash().starts_with("rename?path="));

        let args = Args::try_parse_from(["mediasortw", "--config", "c.toml", "watch-add", "D:/in"])
            .unwrap();
        assert_eq!(args.config, Some(PathBuf::from("c.toml")));
        assert_eq!(request_for(args.command.as_ref()).unwrap().hash(), "watch");
    }

    #[test]
    fn repairs_drive_root_from_explorer() {
        assert_eq!(absolute(std::path::Path::new("D:\"")), "D:\\");
    }

    #[test]
    fn addresses() {
        assert_eq!(
            base_url("0.0.0.0:8080".parse().unwrap()),
            "http://127.0.0.1:8080"
        );
        assert_eq!(
            base_url("127.0.0.1:9000".parse().unwrap()),
            "http://127.0.0.1:9000"
        );
        assert_eq!(base_url("[::]:8080".parse().unwrap()), "http://[::1]:8080");
    }

    #[test]
    fn icon_has_the_right_size_and_transparent_corners() {
        let icon = icon_rgba(32, true);
        assert_eq!(icon.len(), 32 * 32 * 4);
        assert_eq!(icon[3], 0, "corner is transparent");
        let center = ((16 * 32 + 4) * 4) as usize;
        assert_eq!(icon[center + 3], 255);
        assert_ne!(icon_rgba(32, false), icon);
    }

    /// One-request HTTP server answering `body` with `status`; returns what it received.
    fn serve_once(status: &str, body: &str) -> (SocketAddr, mpsc::Receiver<String>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let (tx, rx) = mpsc::channel();
        let response = format!(
            "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nWWW-Authenticate: Basic realm=\"mediasort\"\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
        std::thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            let mut reader = BufReader::new(stream);
            let mut head = String::new();
            let mut length = 0;
            loop {
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                if let Some(v) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                    length = v.trim().parse().unwrap();
                }
                head.push_str(&line);
                if line == "\r\n" {
                    break;
                }
            }
            let mut body = vec![0; length];
            reader.read_exact(&mut body).unwrap();
            head.push_str(&String::from_utf8_lossy(&body));
            reader.get_mut().write_all(response.as_bytes()).unwrap();
            tx.send(head).unwrap();
        });
        (addr, rx)
    }

    #[test]
    fn talks_to_a_running_instance() {
        let (addr, rx) = serve_once("200 OK", r#"{"version":"0.1.0","watcher":{}}"#);
        assert!(Instance::new(addr, "").is_running());
        assert!(rx.recv().unwrap().starts_with("GET /api/status"));

        let (addr, rx) = serve_once("401 Unauthorized", "password required");
        assert!(Instance::new(addr, "").is_running(), "protected instance");
        rx.recv().unwrap();

        let (addr, rx) = serve_once("200 OK", r#"{"opened":true}"#);
        let request = OpenRequest {
            paths: vec!["D:/a".into()],
            tab: None,
        };
        assert!(Instance::new(addr, "secret").open(&request).unwrap());
        let sent = rx.recv().unwrap();
        assert!(sent.starts_with("POST /api/open"), "{sent}");
        let token = base64::engine::general_purpose::STANDARD.encode("mediasort:secret");
        assert!(sent.contains(&format!("Basic {token}")), "{sent}");
        assert!(sent.contains(r#""paths":["D:/a"]"#), "{sent}");

        let (addr, _rx) = serve_once("200 OK", r#"{"added":false,"folders":[]}"#);
        assert!(!Instance::new(addr, "").add_folder("D:/in").unwrap());

        let (addr, _rx) = serve_once(
            "400 Bad Request",
            r#"{"error":"the watcher is already running"}"#,
        );
        Instance::new(addr, "").start_watcher().unwrap();
        let (addr, _rx) = serve_once("400 Bad Request", r#"{"error":"no folders to watch"}"#);
        let err = Instance::new(addr, "").start_watcher().unwrap_err();
        assert!(err.to_string().contains("no folders"), "{err}");
    }

    #[test]
    fn nothing_running() {
        let free = TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap();
        let instance = Instance::new(free, "");
        assert!(!instance.is_running());
        assert!(instance.open(&OpenRequest::default()).is_err());
    }
}
