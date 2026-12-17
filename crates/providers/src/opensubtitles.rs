//! OpenSubtitles (opensubtitles.com, REST API v1): subtitles for renamed videos. Needs an API key
//! from <https://www.opensubtitles.com/en/consumers>; without an account a few downloads a day,
//! with username and password the account's quota.

use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom};
use std::path::Path;
use std::sync::{Arc, Mutex};

use mediasort_application::ports::{PortError, SubtitleCandidate, SubtitleProvider, SubtitleQuery};
use serde::Deserialize;
use serde_json::json;

use crate::http::{HttpClient, HttpError};

pub const API_URL: &str = "https://api.opensubtitles.com/api/v1";
/// OpenSubtitles wants `<app name> v<version>`.
const USER_AGENT: &str = concat!("mediasort v", env!("CARGO_PKG_VERSION"));

#[derive(Deserialize)]
struct SearchAnswer {
    #[serde(default)]
    data: Vec<Found>,
}

#[derive(Deserialize)]
struct Found {
    attributes: Attributes,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct Attributes {
    release: Option<String>,
    download_count: Option<u64>,
    hearing_impaired: Option<bool>,
    ai_translated: Option<bool>,
    machine_translated: Option<bool>,
    moviehash_match: Option<bool>,
    files: Vec<FoundFile>,
}

#[derive(Deserialize)]
struct FoundFile {
    file_id: u64,
}

#[derive(Deserialize)]
struct DownloadAnswer {
    link: Option<String>,
    message: Option<String>,
}

#[derive(Deserialize)]
struct LoginAnswer {
    token: String,
}

#[derive(Deserialize)]
struct ErrorAnswer {
    message: Option<String>,
    errors: Option<Vec<String>>,
}

/// [`SubtitleProvider`] on the OpenSubtitles REST API.
pub struct OpenSubtitles {
    http: Arc<dyn HttpClient>,
    key: String,
    login: Option<(String, String)>,
    /// Token of the login, once logged in.
    token: Mutex<Option<String>>,
}

impl OpenSubtitles {
    /// `login`: username and password, for the account's download quota.
    pub fn new(http: Arc<dyn HttpClient>, key: &str, login: Option<(String, String)>) -> Self {
        Self {
            http,
            key: key.trim().to_string(),
            login: login.filter(|(user, password)| !user.trim().is_empty() && !password.is_empty()),
            token: Mutex::new(None),
        }
    }

    fn headers(&self) -> Vec<(&'static str, String)> {
        let mut headers = vec![
            ("Api-Key", self.key.clone()),
            ("User-Agent", USER_AGENT.to_string()),
            ("Accept", "application/json".to_string()),
        ];
        if let Some(token) = self.token.lock().expect("token lock").as_ref() {
            headers.push(("Authorization", format!("Bearer {token}")));
        }
        headers
    }

    fn send(&self, method: &str, path: &str, body: Option<&str>) -> Result<String, PortError> {
        let headers = self.headers();
        let headers: Vec<(&str, &str)> = headers.iter().map(|(k, v)| (*k, v.as_str())).collect();
        self.http
            .send(method, &format!("{API_URL}{path}"), &headers, body)
            .map_err(describe)
    }

    /// Logs in once (when a username is set) so downloads count against the account.
    fn ensure_login(&self) -> Result<(), PortError> {
        let Some((user, password)) = &self.login else {
            return Ok(());
        };
        if self.token.lock().expect("token lock").is_some() {
            return Ok(());
        }
        let body = json!({ "username": user.trim(), "password": password }).to_string();
        let answer = self.send("POST", "/login", Some(&body))?;
        let login: LoginAnswer = serde_json::from_str(&answer)
            .map_err(|e| PortError(format!("OpenSubtitles: unexpected login answer: {e}")))?;
        *self.token.lock().expect("token lock") = Some(login.token);
        Ok(())
    }
}

/// An error answer in words (`HTTP 406: You have downloaded your allowed 5 subtitles …`).
fn describe(error: HttpError) -> PortError {
    match error {
        HttpError::Status(code, body) => {
            let detail = serde_json::from_str::<ErrorAnswer>(&body)
                .ok()
                .and_then(|a| a.message.or_else(|| a.errors.map(|e| e.join(", "))))
                .unwrap_or_else(|| body.chars().take(200).collect());
            let hint = match code {
                401 | 403 => " (check the API key, username and password in Settings → Subtitles)",
                _ => "",
            };
            PortError(format!("OpenSubtitles: HTTP {code}: {detail}{hint}"))
        }
        HttpError::Transport(e) => PortError(format!("OpenSubtitles: {e}")),
    }
}

/// The OpenSubtitles hash: file size plus the 64-bit little-endian words of the first and the
/// last 64 KiB, wrapping. `None` for files under 128 KiB.
pub fn movie_hash(path: &Path) -> io::Result<Option<String>> {
    const CHUNK: u64 = 64 * 1024;
    let mut file = File::open(path)?;
    let size = file.metadata()?.len();
    if size < 2 * CHUNK {
        return Ok(None);
    }
    let mut hash = size;
    let mut buf = vec![0u8; CHUNK as usize];
    for offset in [0, size - CHUNK] {
        file.seek(SeekFrom::Start(offset))?;
        file.read_exact(&mut buf)?;
        for word in buf.chunks_exact(8) {
            hash = hash.wrapping_add(u64::from_le_bytes(word.try_into().expect("8 bytes")));
        }
    }
    Ok(Some(format!("{hash:016x}")))
}

impl SubtitleProvider for OpenSubtitles {
    fn search(&self, query: &SubtitleQuery) -> Result<Vec<SubtitleCandidate>, PortError> {
        // Hashing a video on a share reads 128 KiB; a file that cannot be read has no hash.
        let hash = movie_hash(&query.video).ok().flatten();
        // Parameters in alphabetical order and lower case: anything else is redirected.
        let mut params: Vec<(&str, String)> = Vec::new();
        match (query.tmdb_id, query.episode) {
            (Some(id), Some((season, episode))) => {
                params.push(("episode_number", episode.to_string()));
                params.push(("parent_tmdb_id", id.to_string()));
                params.push(("season_number", season.to_string()));
            }
            (Some(id), None) => params.push(("tmdb_id", id.to_string())),
            (None, _) => {}
        }
        if hash.is_none() && params.is_empty() {
            return Ok(Vec::new());
        }
        let language: String = query
            .language
            .trim()
            .to_lowercase()
            .chars()
            .filter(|c| c.is_ascii_alphanumeric() || *c == '-')
            .collect();
        params.push(("languages", language));
        if let Some(hash) = hash {
            params.push(("moviehash", hash));
        }
        params.sort();
        let query_string: Vec<String> = params.iter().map(|(k, v)| format!("{k}={v}")).collect();
        let answer = self.send(
            "GET",
            &format!("/subtitles?{}", query_string.join("&")),
            None,
        )?;
        let found: SearchAnswer = serde_json::from_str(&answer)
            .map_err(|e| PortError(format!("OpenSubtitles: unexpected answer: {e}")))?;
        Ok(found
            .data
            .into_iter()
            .filter_map(|f| {
                let a = f.attributes;
                let file_id = a.files.first()?.file_id;
                Some(SubtitleCandidate {
                    file_id,
                    release: a.release.unwrap_or_default(),
                    hash_match: a.moviehash_match.unwrap_or(false),
                    downloads: a.download_count.unwrap_or(0),
                    hearing_impaired: a.hearing_impaired.unwrap_or(false),
                    machine_translated: a.ai_translated.unwrap_or(false)
                        || a.machine_translated.unwrap_or(false),
                })
            })
            .collect())
    }

    fn download(&self, file_id: u64) -> Result<Vec<u8>, PortError> {
        self.ensure_login()?;
        let body = json!({ "file_id": file_id }).to_string();
        let answer = self.send("POST", "/download", Some(&body))?;
        let answer: DownloadAnswer = serde_json::from_str(&answer)
            .map_err(|e| PortError(format!("OpenSubtitles: unexpected answer: {e}")))?;
        let link = answer.link.ok_or_else(|| {
            PortError(format!(
                "OpenSubtitles: no download link ({})",
                answer.message.unwrap_or_default()
            ))
        })?;
        self.http.get_bytes(&link).map_err(describe)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    /// Answers by method and path; records requests with their headers.
    #[derive(Default)]
    struct Fake {
        answers: Vec<(String, Result<String, HttpError>)>,
        sent: Mutex<Vec<String>>,
    }

    impl HttpClient for Fake {
        fn get(
            &self,
            _: &str,
            _: &[(&str, &str)],
            _: &[(&str, &str)],
        ) -> Result<String, HttpError> {
            unreachable!("send is used")
        }
        fn get_bytes(&self, url: &str) -> Result<Vec<u8>, HttpError> {
            self.sent.lock().unwrap().push(format!("GET {url}"));
            Ok(b"1\n00:00:01,000 --> 00:00:02,000\nHallo\n".to_vec())
        }
        fn post_json(&self, _: &str, _: &str) -> Result<String, HttpError> {
            unreachable!("send is used")
        }
        fn send(
            &self,
            method: &str,
            url: &str,
            headers: &[(&str, &str)],
            body: Option<&str>,
        ) -> Result<String, HttpError> {
            let path = url.strip_prefix(API_URL).expect("API url");
            let auth = headers
                .iter()
                .any(|(k, v)| *k == "Authorization" && v.starts_with("Bearer "));
            assert!(headers.contains(&("Api-Key", "KEY")));
            assert!(
                headers
                    .iter()
                    .any(|(k, v)| *k == "User-Agent" && v.starts_with("mediasort v"))
            );
            let line = format!(
                "{method} {path}{}{}",
                body.map(|b| format!(" {b}")).unwrap_or_default(),
                if auth { " [auth]" } else { "" }
            );
            self.sent.lock().unwrap().push(line.clone());
            self.answers
                .iter()
                .find(|(key, _)| line.starts_with(key.as_str()))
                .map(|(_, answer)| match answer {
                    Ok(body) => Ok(body.clone()),
                    Err(HttpError::Status(code, body)) => {
                        Err(HttpError::Status(*code, body.clone()))
                    }
                    Err(HttpError::Transport(t)) => Err(HttpError::Transport(t.clone())),
                })
                .unwrap_or_else(|| panic!("unexpected request {line}"))
        }
    }

    const FOUND: &str = r#"{"total_count":2,"data":[
        {"id":"1","type":"subtitle","attributes":{"language":"de","release":"Dark.S01E01.WEB",
         "download_count":120,"hearing_impaired":false,"ai_translated":false,
         "machine_translated":false,"moviehash_match":true,"files":[{"file_id":4711,"file_name":"x.srt"}]}},
        {"id":"2","type":"subtitle","attributes":{"language":"de","release":"Other",
         "download_count":9,"ai_translated":true,"files":[{"file_id":815}]}},
        {"id":"3","type":"subtitle","attributes":{"language":"de","files":[]}}]}"#;

    fn video(dir: &Path, size: usize) -> std::path::PathBuf {
        let path = dir.join("Dark S01E01.mkv");
        let mut file = File::create(&path).unwrap();
        let data: Vec<u8> = (0..size).map(|i| (i % 253) as u8).collect();
        file.write_all(&data).unwrap();
        path
    }

    #[test]
    fn the_hash_sums_size_and_both_ends() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(
            movie_hash(&video(dir.path(), 1000)).unwrap(),
            None,
            "too small"
        );
        let path = video(dir.path(), 200_000);
        let data = std::fs::read(&path).unwrap();
        let mut expected = data.len() as u64;
        for range in [0..65536, data.len() - 65536..data.len()] {
            for word in data[range].chunks_exact(8) {
                expected = expected.wrapping_add(u64::from_le_bytes(word.try_into().unwrap()));
            }
        }
        assert_eq!(movie_hash(&path).unwrap(), Some(format!("{expected:016x}")));
        assert_eq!(movie_hash(&path).unwrap().unwrap().len(), 16);
    }

    #[test]
    fn episodes_are_searched_by_series_season_episode_and_hash() {
        let dir = tempfile::tempdir().unwrap();
        let path = video(dir.path(), 200_000);
        let hash = movie_hash(&path).unwrap().unwrap();
        let fake = Arc::new(Fake {
            answers: vec![("GET /subtitles?".into(), Ok(FOUND.into()))],
            ..Default::default()
        });
        let os = OpenSubtitles::new(fake.clone(), "KEY", None);
        let found = os
            .search(&SubtitleQuery {
                video: path,
                tmdb_id: Some(70523),
                episode: Some((1, 2)),
                language: "DE".into(),
            })
            .unwrap();
        assert_eq!(
            fake.sent.lock().unwrap()[0],
            format!(
                "GET /subtitles?episode_number=2&languages=de&moviehash={hash}&parent_tmdb_id=70523&season_number=1"
            )
        );
        assert_eq!(found.len(), 2, "one without files is left out");
        assert_eq!(found[0].file_id, 4711);
        assert!(found[0].hash_match && !found[0].machine_translated);
        assert_eq!(found[0].release, "Dark.S01E01.WEB");
        assert!(found[1].machine_translated && !found[1].hash_match);
    }

    #[test]
    fn movies_without_hash_by_tmdb_id_and_nothing_without_either() {
        let fake = Arc::new(Fake {
            answers: vec![("GET /subtitles?".into(), Ok(r#"{"data":[]}"#.into()))],
            ..Default::default()
        });
        let os = OpenSubtitles::new(fake.clone(), "KEY", None);
        let query = |id| SubtitleQuery {
            video: "/missing/Film.mkv".into(),
            tmdb_id: id,
            episode: None,
            language: "en".into(),
        };
        assert!(os.search(&query(Some(603))).unwrap().is_empty());
        assert!(os.search(&query(None)).unwrap().is_empty());
        assert_eq!(
            *fake.sent.lock().unwrap(),
            ["GET /subtitles?languages=en&tmdb_id=603"]
        );
    }

    #[test]
    fn downloads_log_in_once_and_follow_the_link() {
        let fake = Arc::new(Fake {
            answers: vec![
                (
                    "POST /login".into(),
                    Ok(r#"{"token":"T","user":{"allowed_downloads":20}}"#.into()),
                ),
                (
                    "POST /download".into(),
                    Ok(r#"{"link":"https://dl.example/x.srt","remaining":19}"#.into()),
                ),
            ],
            ..Default::default()
        });
        let os = OpenSubtitles::new(fake.clone(), "KEY", Some(("me".into(), "pw".into())));
        assert!(os.download(4711).unwrap().starts_with(b"1\n"));
        os.download(4712).unwrap();
        assert_eq!(
            *fake.sent.lock().unwrap(),
            [
                r#"POST /login {"password":"pw","username":"me"}"#,
                r#"POST /download {"file_id":4711} [auth]"#,
                "GET https://dl.example/x.srt",
                r#"POST /download {"file_id":4712} [auth]"#,
                "GET https://dl.example/x.srt",
            ]
        );
    }

    #[test]
    fn a_used_up_quota_is_explained() {
        let fake = Arc::new(Fake {
            answers: vec![(
                "POST /download".into(),
                Err(HttpError::Status(
                    406,
                    r#"{"message":"You have downloaded your allowed 5 subtitles for 24h"}"#.into(),
                )),
            )],
            ..Default::default()
        });
        let os = OpenSubtitles::new(fake, "KEY", Some((" ".into(), "pw".into())));
        let error = os.download(1).unwrap_err().0;
        assert!(
            error.contains("HTTP 406") && error.contains("allowed 5 subtitles"),
            "{error}"
        );
    }
}
