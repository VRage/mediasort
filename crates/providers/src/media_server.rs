//! Media servers that are told to scan their libraries after a rename: Jellyfin / Emby, Plex, Kodi.

use std::sync::Arc;

use base64::Engine;
use mediasort_application::ports::{MediaServer, PortError};
use mediasort_application::rename::Category;

use crate::http::HttpClient;

/// Base URL without a trailing slash; `http://` is added when no scheme is given.
fn base(url: &str) -> String {
    let url = url.trim().trim_end_matches('/');
    if url.contains("://") {
        url.to_string()
    } else {
        format!("http://{url}")
    }
}

/// Jellyfin or Emby (same API): `POST /Library/Refresh` with an API key.
pub struct Jellyfin {
    http: Arc<dyn HttpClient>,
    url: String,
    key: String,
}

impl Jellyfin {
    pub fn new(http: Arc<dyn HttpClient>, url: &str, key: &str) -> Self {
        Self {
            http,
            url: base(url),
            key: key.trim().to_string(),
        }
    }
}

impl MediaServer for Jellyfin {
    fn name(&self) -> String {
        "Jellyfin/Emby".into()
    }

    fn refresh(&self, _category: Category) -> Result<(), PortError> {
        self.http
            .send(
                "POST",
                &format!("{}/Library/Refresh", self.url),
                &[("X-Emby-Token", &self.key)],
                None,
            )
            .map(|_| ())
            .map_err(|e| PortError(e.to_string()))
    }
}

/// Plex: refreshes all library sections with a Plex token.
pub struct Plex {
    http: Arc<dyn HttpClient>,
    url: String,
    token: String,
}

impl Plex {
    pub fn new(http: Arc<dyn HttpClient>, url: &str, token: &str) -> Self {
        Self {
            http,
            url: base(url),
            token: token.trim().to_string(),
        }
    }
}

impl MediaServer for Plex {
    fn name(&self) -> String {
        "Plex".into()
    }

    fn refresh(&self, _category: Category) -> Result<(), PortError> {
        self.http
            .send(
                "GET",
                &format!("{}/library/sections/all/refresh", self.url),
                &[("X-Plex-Token", &self.token)],
                None,
            )
            .map(|_| ())
            .map_err(|e| PortError(e.to_string()))
    }
}

/// Kodi: JSON-RPC `VideoLibrary.Scan` (series, movies) or `AudioLibrary.Scan` (music), with
/// HTTP Basic login when a user is set.
pub struct Kodi {
    http: Arc<dyn HttpClient>,
    url: String,
    login: Option<String>,
}

impl Kodi {
    pub fn new(http: Arc<dyn HttpClient>, url: &str, user: &str, password: &str) -> Self {
        let mut url = base(url);
        if !url.ends_with("/jsonrpc") {
            url.push_str("/jsonrpc");
        }
        let login = (!user.trim().is_empty()).then(|| {
            let pair = format!("{}:{password}", user.trim());
            format!(
                "Basic {}",
                base64::engine::general_purpose::STANDARD.encode(pair)
            )
        });
        Self { http, url, login }
    }
}

impl MediaServer for Kodi {
    fn name(&self) -> String {
        "Kodi".into()
    }

    fn refresh(&self, category: Category) -> Result<(), PortError> {
        let method = if category == Category::Music {
            "AudioLibrary.Scan"
        } else {
            "VideoLibrary.Scan"
        };
        let body = serde_json::json!({"jsonrpc": "2.0", "method": method, "id": 1}).to_string();
        let mut headers = Vec::new();
        if let Some(login) = &self.login {
            headers.push(("Authorization", login.as_str()));
        }
        let answer = self
            .http
            .send("POST", &self.url, &headers, Some(&body))
            .map_err(|e| PortError(e.to_string()))?;
        let json: serde_json::Value = serde_json::from_str(&answer)
            .map_err(|_| PortError(format!("unexpected answer: {answer}")))?;
        match json.get("error") {
            Some(error) => Err(PortError(
                error
                    .get("message")
                    .and_then(|m| m.as_str())
                    .unwrap_or("error")
                    .to_string(),
            )),
            None => Ok(()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::http::HttpError;
    use std::sync::Mutex;

    /// Records every request; answers with `answer`.
    struct Recorder {
        answer: Result<String, HttpError>,
        requests: Mutex<Vec<String>>,
    }

    impl Recorder {
        fn answering(answer: Result<&str, HttpError>) -> Arc<Self> {
            Arc::new(Self {
                answer: answer.map(str::to_string),
                requests: Mutex::new(Vec::new()),
            })
        }

        fn requests(&self) -> Vec<String> {
            self.requests.lock().unwrap().clone()
        }
    }

    impl HttpClient for Recorder {
        fn get(
            &self,
            _: &str,
            _: &[(&str, &str)],
            _: &[(&str, &str)],
        ) -> Result<String, HttpError> {
            unreachable!()
        }

        fn get_bytes(&self, _: &str) -> Result<Vec<u8>, HttpError> {
            unreachable!()
        }

        fn post_json(&self, _: &str, _: &str) -> Result<String, HttpError> {
            unreachable!()
        }

        fn send(
            &self,
            method: &str,
            url: &str,
            headers: &[(&str, &str)],
            body: Option<&str>,
        ) -> Result<String, HttpError> {
            let headers: Vec<String> = headers.iter().map(|(k, v)| format!("{k}: {v}")).collect();
            self.requests.lock().unwrap().push(format!(
                "{method} {url} [{}] {}",
                headers.join(", "),
                body.unwrap_or("")
            ));
            self.answer.clone()
        }
    }

    #[test]
    fn jellyfin_posts_library_refresh_with_the_key() {
        let http = Recorder::answering(Ok(""));
        let server = Jellyfin::new(http.clone(), "nas:8096/", " key ");
        server.refresh(Category::Movie).unwrap();
        assert_eq!(
            http.requests(),
            vec!["POST http://nas:8096/Library/Refresh [X-Emby-Token: key] "]
        );
    }

    #[test]
    fn plex_refreshes_all_sections() {
        let http = Recorder::answering(Ok(""));
        Plex::new(http.clone(), "https://plex.local:32400", "tok")
            .refresh(Category::Series)
            .unwrap();
        assert_eq!(
            http.requests(),
            vec!["GET https://plex.local:32400/library/sections/all/refresh [X-Plex-Token: tok] "]
        );
    }

    #[test]
    fn kodi_scans_video_or_audio_and_logs_in() {
        let http = Recorder::answering(Ok(r#"{"id":1,"jsonrpc":"2.0","result":"OK"}"#));
        let kodi = Kodi::new(http.clone(), "http://kodi:8080", "kodi", "secret");
        kodi.refresh(Category::Series).unwrap();
        kodi.refresh(Category::Music).unwrap();
        let requests = http.requests();
        assert_eq!(
            requests[0],
            "POST http://kodi:8080/jsonrpc [Authorization: Basic a29kaTpzZWNyZXQ=] \
             {\"id\":1,\"jsonrpc\":\"2.0\",\"method\":\"VideoLibrary.Scan\"}"
        );
        assert!(requests[1].contains("AudioLibrary.Scan"));

        let anonymous = Recorder::answering(Ok(r#"{"result":"OK"}"#));
        Kodi::new(anonymous.clone(), "kodi:8080/jsonrpc", "", "")
            .refresh(Category::Movie)
            .unwrap();
        assert!(anonymous.requests()[0].starts_with("POST http://kodi:8080/jsonrpc [] "));
    }

    #[test]
    fn errors_are_reported() {
        let http = Recorder::answering(Ok(
            r#"{"error":{"code":-32601,"message":"Method not found."}}"#,
        ));
        let err = Kodi::new(http, "kodi", "", "")
            .refresh(Category::Movie)
            .unwrap_err();
        assert_eq!(err.0, "Method not found.");

        let http = Recorder::answering(Err(HttpError::Status(401, "".into())));
        let err = Jellyfin::new(http, "http://jf", "bad")
            .refresh(Category::Movie)
            .unwrap_err();
        assert_eq!(err.0, "HTTP 401: ");
    }
}
