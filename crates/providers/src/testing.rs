//! Test doubles (only compiled for tests).

use std::collections::HashMap;
use std::sync::Mutex;

use crate::http::{HttpClient, HttpError};
use crate::tmdb::API_URL;

/// Fake HTTP: answers keyed by `path?params` (without `api_key`), records every request.
#[derive(Default)]
pub struct FakeHttp {
    pub answers: HashMap<String, Result<String, HttpError>>,
    pub requests: Mutex<Vec<String>>,
    pub headers: Mutex<Vec<String>>,
    /// Bodies for `get_bytes`, keyed by the full URL.
    pub files: HashMap<String, Vec<u8>>,
    /// Answers to `post_json`, keyed by the `variables` of the GraphQL body (compact JSON).
    pub posts: HashMap<String, Result<String, HttpError>>,
}

impl FakeHttp {
    pub fn with(mut self, key: &str, body: &str) -> Self {
        self.answers.insert(key.into(), Ok(body.into()));
        self
    }

    pub fn with_error(mut self, key: &str, error: HttpError) -> Self {
        self.answers.insert(key.into(), Err(error));
        self
    }

    pub fn with_post(mut self, variables: &str, body: &str) -> Self {
        self.posts.insert(variables.into(), Ok(body.into()));
        self
    }

    pub fn with_post_error(mut self, variables: &str, error: HttpError) -> Self {
        self.posts.insert(variables.into(), Err(error));
        self
    }

    pub fn with_file(mut self, url: &str, body: &[u8]) -> Self {
        self.files.insert(url.into(), body.to_vec());
        self
    }

    pub fn requests(&self) -> Vec<String> {
        self.requests.lock().unwrap().clone()
    }
}

impl HttpClient for FakeHttp {
    fn get(
        &self,
        url: &str,
        query: &[(&str, &str)],
        headers: &[(&str, &str)],
    ) -> Result<String, HttpError> {
        let path = url
            .strip_prefix(API_URL)
            .or(url.strip_prefix(crate::musicbrainz::API_URL))
            .or(url.strip_prefix(crate::acoustid::API_URL))
            .or(url.strip_prefix(crate::tvdb::API_URL))
            .or(url.strip_prefix(crate::omdb::API_URL))
            .expect("known base url");
        let params: Vec<String> = query
            .iter()
            .filter(|(k, _)| *k != "api_key")
            .map(|(k, v)| format!("{k}={v}"))
            .collect();
        let key = if params.is_empty() {
            path.to_string()
        } else {
            format!("{path}?{}", params.join("&"))
        };
        self.requests.lock().unwrap().push(key.clone());
        let mut h: Vec<String> = headers.iter().map(|(k, v)| format!("{k}: {v}")).collect();
        h.extend(
            query
                .iter()
                .filter(|(k, _)| *k == "api_key")
                .map(|(k, v)| format!("{k}={v}")),
        );
        self.headers.lock().unwrap().extend(h);
        self.answers
            .get(&key)
            .cloned()
            .unwrap_or(Err(HttpError::Status(404, String::new())))
    }

    fn post_json(&self, _url: &str, body: &str) -> Result<String, HttpError> {
        let body: serde_json::Value = serde_json::from_str(body).expect("JSON body");
        let key = body["variables"].to_string();
        self.requests.lock().unwrap().push(format!("POST {key}"));
        self.posts
            .get(&key)
            .cloned()
            .unwrap_or(Err(HttpError::Status(404, String::new())))
    }

    fn get_bytes(&self, url: &str) -> Result<Vec<u8>, HttpError> {
        self.requests.lock().unwrap().push(url.to_string());
        self.files
            .get(url)
            .cloned()
            .ok_or(HttpError::Status(404, String::new()))
    }
}
