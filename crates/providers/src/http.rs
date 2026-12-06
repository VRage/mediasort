//! HTTP port and its `ureq` adapter.

use std::time::Duration;

use thiserror::Error;

#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum HttpError {
    /// The server answered with a non-success status code (body attached).
    #[error("HTTP {0}: {1}")]
    Status(u16, String),
    /// No answer: DNS, connection, TLS, timeout …
    #[error("{0}")]
    Transport(String),
}

/// Minimal blocking HTTP client (only what the providers need).
pub trait HttpClient: Send + Sync {
    /// GET `url` with the query parameters (URL-encoded by the client) and headers; returns the body.
    fn get(
        &self,
        url: &str,
        query: &[(&str, &str)],
        headers: &[(&str, &str)],
    ) -> Result<String, HttpError>;

    /// GET `url` and return the raw body (pictures).
    fn get_bytes(&self, url: &str) -> Result<Vec<u8>, HttpError>;

    /// POST a JSON body (GraphQL); returns the body of the answer.
    fn post_json(&self, url: &str, body: &str) -> Result<String, HttpError>;

    /// Any request (media servers): `method`, headers and an optional body (sent as JSON).
    fn send(
        &self,
        method: &str,
        url: &str,
        headers: &[(&str, &str)],
        body: Option<&str>,
    ) -> Result<String, HttpError> {
        let _ = (method, url, headers, body);
        Err(HttpError::Transport("not supported by this client".into()))
    }
}

/// Downloads larger than this are refused (artwork is a few MB at most).
const MAX_DOWNLOAD: u64 = 40 * 1024 * 1024;

/// [`HttpClient`] backed by `ureq` (rustls, no OpenSSL – builds everywhere incl. Docker/QNAP).
pub struct UreqHttpClient {
    agent: ureq::Agent,
}

impl UreqHttpClient {
    pub fn new() -> Self {
        Self::with_timeout(Duration::from_secs(20))
    }

    pub fn with_timeout(timeout: Duration) -> Self {
        let agent = ureq::AgentBuilder::new()
            .timeout(timeout)
            .user_agent(concat!("mediasort/", env!("CARGO_PKG_VERSION")))
            .build();
        Self { agent }
    }
}

impl Default for UreqHttpClient {
    fn default() -> Self {
        Self::new()
    }
}

impl HttpClient for UreqHttpClient {
    fn get(
        &self,
        url: &str,
        query: &[(&str, &str)],
        headers: &[(&str, &str)],
    ) -> Result<String, HttpError> {
        let mut request = self.agent.get(url);
        for (key, value) in query {
            request = request.query(key, value);
        }
        for (name, value) in headers {
            request = request.set(name, value);
        }
        match request.call() {
            Ok(response) => response
                .into_string()
                .map_err(|e| HttpError::Transport(e.to_string())),
            Err(ureq::Error::Status(code, response)) => Err(HttpError::Status(
                code,
                response.into_string().unwrap_or_default(),
            )),
            Err(ureq::Error::Transport(t)) => Err(HttpError::Transport(t.to_string())),
        }
    }

    fn post_json(&self, url: &str, body: &str) -> Result<String, HttpError> {
        let request = self
            .agent
            .post(url)
            .set("Content-Type", "application/json")
            .set("Accept", "application/json");
        match request.send_string(body) {
            Ok(response) => response
                .into_string()
                .map_err(|e| HttpError::Transport(e.to_string())),
            Err(ureq::Error::Status(code, response)) => Err(HttpError::Status(
                code,
                response.into_string().unwrap_or_default(),
            )),
            Err(ureq::Error::Transport(t)) => Err(HttpError::Transport(t.to_string())),
        }
    }

    fn send(
        &self,
        method: &str,
        url: &str,
        headers: &[(&str, &str)],
        body: Option<&str>,
    ) -> Result<String, HttpError> {
        let mut request = self.agent.request(method, url);
        for (name, value) in headers {
            request = request.set(name, value);
        }
        let answer = match body {
            Some(body) => request
                .set("Content-Type", "application/json")
                .send_string(body),
            None => request.call(),
        };
        match answer {
            Ok(response) => response
                .into_string()
                .map_err(|e| HttpError::Transport(e.to_string())),
            Err(ureq::Error::Status(code, response)) => Err(HttpError::Status(
                code,
                response.into_string().unwrap_or_default(),
            )),
            Err(ureq::Error::Transport(t)) => Err(HttpError::Transport(t.to_string())),
        }
    }

    fn get_bytes(&self, url: &str) -> Result<Vec<u8>, HttpError> {
        use std::io::Read;
        match self.agent.get(url).call() {
            Ok(response) => {
                let mut bytes = Vec::new();
                response
                    .into_reader()
                    .take(MAX_DOWNLOAD + 1)
                    .read_to_end(&mut bytes)
                    .map_err(|e| HttpError::Transport(e.to_string()))?;
                if bytes.len() as u64 > MAX_DOWNLOAD {
                    return Err(HttpError::Transport(format!(
                        "{url} is larger than {} MB",
                        MAX_DOWNLOAD / 1024 / 1024
                    )));
                }
                Ok(bytes)
            }
            Err(ureq::Error::Status(code, response)) => Err(HttpError::Status(
                code,
                response.into_string().unwrap_or_default(),
            )),
            Err(ureq::Error::Transport(t)) => Err(HttpError::Transport(t.to_string())),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::thread::{self, JoinHandle};

    /// Serves exactly one request on a local port; returns the base URL and the raw request.
    fn serve_once(response: &'static str) -> (String, JoinHandle<String>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let handle = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut request = Vec::new();
            let mut buf = [0u8; 4096];
            // Headers, then the whole body: closing with unread data resets the connection.
            loop {
                let n = stream.read(&mut buf).unwrap();
                request.extend_from_slice(&buf[..n]);
                let text = String::from_utf8_lossy(&request).to_lowercase();
                let complete = text.find("\r\n\r\n").is_some_and(|end| {
                    let length = text
                        .lines()
                        .find_map(|l| l.strip_prefix("content-length:"))
                        .and_then(|v| v.trim().parse::<usize>().ok())
                        .unwrap_or(0);
                    request.len() >= end + 4 + length
                });
                if n == 0 || complete {
                    break;
                }
            }
            stream.write_all(response.as_bytes()).unwrap();
            String::from_utf8_lossy(&request).into_owned()
        });
        (format!("http://{addr}"), handle)
    }

    #[test]
    fn get_sends_query_and_headers() {
        let (base, server) = serve_once(
            "HTTP/1.1 200 OK\r\nContent-Length: 7\r\nConnection: close\r\n\r\n{\"a\":1}",
        );
        let body = UreqHttpClient::new()
            .get(
                &format!("{base}/search/tv"),
                &[("query", "Dark Matter"), ("language", "de-DE")],
                &[("Authorization", "Bearer x")],
            )
            .unwrap();
        assert_eq!(body, "{\"a\":1}");
        let request = server.join().unwrap();
        assert!(
            request.starts_with("GET /search/tv?query=Dark+Matter&language=de-DE ")
                || request.starts_with("GET /search/tv?query=Dark%20Matter&language=de-DE "),
            "{request}"
        );
        assert!(
            request
                .to_ascii_lowercase()
                .contains("authorization: bearer x")
        );
        assert!(request.contains("mediasort/"));
    }

    #[test]
    fn post_json_sends_the_body() {
        let (base, server) =
            serve_once("HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}");
        let body = UreqHttpClient::new()
            .post_json(&base, r#"{"query":"q"}"#)
            .unwrap();
        assert_eq!(body, "{}");
        let request = server.join().unwrap();
        assert!(request.starts_with("POST / "), "{request}");
        assert!(
            request
                .to_ascii_lowercase()
                .contains("content-type: application/json")
        );
    }

    #[test]
    fn send_uses_method_headers_and_body() {
        let (base, server) =
            serve_once("HTTP/1.1 204 No Content\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
        let body = UreqHttpClient::new()
            .send(
                "POST",
                &format!("{base}/Library/Refresh"),
                &[("X-Emby-Token", "k")],
                None,
            )
            .unwrap();
        assert_eq!(body, "");
        let request = server.join().unwrap();
        assert!(request.starts_with("POST /Library/Refresh "), "{request}");
        assert!(request.to_ascii_lowercase().contains("x-emby-token: k"));

        let (base, server) =
            serve_once("HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}");
        UreqHttpClient::new()
            .send("POST", &base, &[], Some(r#"{"id":1}"#))
            .unwrap();
        let request = server.join().unwrap();
        assert!(request.ends_with(r#"{"id":1}"#), "{request}");
    }

    #[test]
    fn get_bytes_returns_the_raw_body() {
        let (base, server) = serve_once(
            "HTTP/1.1 200 OK\r\nContent-Length: 4\r\nConnection: close\r\n\r\n\u{1}\u{2}\u{3}\u{4}",
        );
        let body = UreqHttpClient::new()
            .get_bytes(&format!("{base}/t/p/original/a.jpg"))
            .unwrap();
        assert_eq!(body, vec![1, 2, 3, 4]);
        assert!(
            server
                .join()
                .unwrap()
                .starts_with("GET /t/p/original/a.jpg ")
        );
    }

    #[test]
    fn status_errors_carry_code_and_body() {
        let (base, server) = serve_once(
            "HTTP/1.1 404 Not Found\r\nContent-Length: 4\r\nConnection: close\r\n\r\nnope",
        );
        let err = UreqHttpClient::new()
            .get(&format!("{base}/x"), &[], &[])
            .unwrap_err();
        assert_eq!(err, HttpError::Status(404, "nope".into()));
        assert_eq!(err.to_string(), "HTTP 404: nope");
        server.join().unwrap();
    }

    #[test]
    fn connection_refused_is_transport_error() {
        let port = TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        let err = UreqHttpClient::with_timeout(Duration::from_secs(2))
            .get(&format!("http://127.0.0.1:{port}/"), &[], &[])
            .unwrap_err();
        assert!(matches!(err, HttpError::Transport(_)), "{err:?}");
    }
}
