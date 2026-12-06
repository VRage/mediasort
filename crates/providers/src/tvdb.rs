//! TheTVDB (API v4) as a second source for series: names, episode titles in several languages, air
//! dates and ids. Needs a project API key and, for user-supported keys, the subscriber PIN.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use mediasort_application::ports::{EpisodeResolver, PortError};
use mediasort_domain::{Episode, ExternalIds, Language, ReleaseInfo, SeriesInfo};
use serde::Deserialize;
use serde::de::DeserializeOwned;

use crate::http::{HttpClient, HttpError};

pub const API_URL: &str = "https://api4.thetvdb.com/v4";

#[derive(Debug, Deserialize)]
struct Envelope<T> {
    data: Option<T>,
}

#[derive(Debug, Deserialize)]
struct Login {
    token: String,
}

#[derive(Debug, Clone, Deserialize)]
struct SearchResult {
    #[serde(default)]
    tvdb_id: String,
    #[serde(default)]
    name: String,
    #[serde(default)]
    year: Option<String>,
    #[serde(default)]
    translations: HashMap<String, String>,
    #[serde(default)]
    aliases: Vec<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SeriesRecord {
    id: u64,
    #[serde(default)]
    name: String,
    #[serde(default)]
    year: Option<String>,
    #[serde(default)]
    first_aired: Option<String>,
    #[serde(default)]
    remote_ids: Vec<RemoteId>,
    #[serde(default)]
    translations: Option<Translations>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RemoteId {
    #[serde(default)]
    id: String,
    #[serde(default)]
    source_name: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Translations {
    #[serde(default)]
    name_translations: Vec<Translation>,
}

#[derive(Debug, Deserialize)]
struct Translation {
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    language: String,
}

#[derive(Debug, Deserialize)]
struct EpisodePage {
    #[serde(default)]
    episodes: Vec<EpisodeRecord>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct EpisodeRecord {
    id: u64,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    aired: Option<String>,
    #[serde(default)]
    season_number: Option<u32>,
    #[serde(default)]
    number: Option<u32>,
    #[serde(default)]
    absolute_number: Option<u32>,
}

/// Logs in once and keeps the token (valid for a month); logs in again when it expires.
pub struct TvdbClient {
    http: Arc<dyn HttpClient>,
    key: String,
    pin: String,
    token: Mutex<Option<String>>,
}

impl TvdbClient {
    pub fn new(http: Arc<dyn HttpClient>, key: &str, pin: &str) -> Self {
        Self {
            http,
            key: key.trim().to_string(),
            pin: pin.trim().to_string(),
            token: Mutex::new(None),
        }
    }

    fn login(&self) -> Result<String, PortError> {
        let mut body = serde_json::json!({ "apikey": self.key });
        if !self.pin.is_empty() {
            body["pin"] = self.pin.clone().into();
        }
        let answer = self
            .http
            .post_json(&format!("{API_URL}/login"), &body.to_string())
            .map_err(|e| PortError(format!("TVDB login failed: {}", short(&e))))?;
        let login: Envelope<Login> = serde_json::from_str(&answer)
            .map_err(|e| PortError(format!("TVDB login: unexpected answer: {e}")))?;
        login
            .data
            .map(|d| d.token)
            .ok_or_else(|| PortError("TVDB login: no token".into()))
    }

    fn token(&self, renew: bool) -> Result<String, PortError> {
        let mut token = self.token.lock().expect("token lock");
        if renew || token.is_none() {
            *token = Some(self.login()?);
        }
        Ok(token.clone().unwrap_or_default())
    }

    /// GET `path`; `None` for 404.
    fn get<T: DeserializeOwned>(
        &self,
        path: &str,
        query: &[(&str, &str)],
    ) -> Result<Option<T>, PortError> {
        let url = format!("{API_URL}{path}");
        let mut renew = false;
        loop {
            let bearer = format!("Bearer {}", self.token(renew)?);
            match self
                .http
                .get(&url, query, &[("Authorization", bearer.as_str())])
            {
                Ok(body) => {
                    let envelope: Envelope<T> = serde_json::from_str(&body)
                        .map_err(|e| PortError(format!("TVDB {path}: unexpected answer: {e}")))?;
                    return Ok(envelope.data);
                }
                Err(HttpError::Status(404, _)) => return Ok(None),
                Err(HttpError::Status(401, _)) if !renew => renew = true,
                Err(e) => return Err(PortError(format!("TVDB: {}", short(&e)))),
            }
        }
    }
}

fn short(e: &HttpError) -> String {
    match e {
        HttpError::Status(code, body) => {
            let message = serde_json::from_str::<serde_json::Value>(body)
                .ok()
                .and_then(|v| v["message"].as_str().map(str::to_string))
                .unwrap_or_default();
            format!("HTTP {code} {message}").trim().to_string()
        }
        other => other.to_string(),
    }
}

/// Title (lower case) and year searched for.
type SeriesKey = (String, Option<i32>);

struct Series {
    id: u64,
    info: SeriesInfo,
}

pub struct TvdbEpisodeResolver {
    client: TvdbClient,
    language: Language,
    localize: Vec<Language>,
    series: Mutex<HashMap<SeriesKey, Option<Arc<Series>>>>,
    /// All episodes in aired order per series (for absolute numbers).
    episodes: Mutex<HashMap<u64, Arc<Vec<EpisodeRecord>>>>,
    /// One lookup at a time, so parallel files of one title share it.
    fetching: Mutex<()>,
}

impl TvdbEpisodeResolver {
    pub fn new(client: TvdbClient, language: Language, localize: Vec<Language>) -> Self {
        let localize = localize.into_iter().filter(|l| *l != language).collect();
        Self {
            client,
            language,
            localize,
            series: Mutex::new(HashMap::new()),
            episodes: Mutex::new(HashMap::new()),
            fetching: Mutex::new(()),
        }
    }

    fn find_series(
        &self,
        title: &str,
        year: Option<i32>,
    ) -> Result<Option<Arc<Series>>, PortError> {
        let key = (title.to_lowercase(), year);
        if let Some(hit) = self.series.lock().expect("cache lock").get(&key) {
            return Ok(hit.clone());
        }
        let _fetching = self.fetching.lock().expect("fetch lock");
        if let Some(hit) = self.series.lock().expect("cache lock").get(&key) {
            return Ok(hit.clone());
        }
        let found = self.lookup(title, year)?.map(Arc::new);
        self.series
            .lock()
            .expect("cache lock")
            .insert(key, found.clone());
        Ok(found)
    }

    fn search(&self, title: &str, year: Option<i32>) -> Result<Vec<SearchResult>, PortError> {
        let mut query = vec![("query", title.to_string()), ("type", "series".to_string())];
        if let Some(year) = year {
            query.push(("year", year.to_string()));
        }
        let params: Vec<(&str, &str)> = query.iter().map(|(k, v)| (*k, v.as_str())).collect();
        let results: Vec<SearchResult> = self.client.get("/search", &params)?.unwrap_or_default();
        if results.is_empty() && year.is_some() {
            return self.search(title, None);
        }
        Ok(results)
    }

    fn lookup(&self, title: &str, year: Option<i32>) -> Result<Option<Series>, PortError> {
        let results = self.search(title, year)?;
        let wanted = title.to_lowercase();
        let named = |r: &SearchResult| {
            r.name.to_lowercase() == wanted
                || r.translations.values().any(|t| t.to_lowercase() == wanted)
                || r.aliases.iter().any(|a| a.to_lowercase() == wanted)
        };
        let fits_year = |r: &SearchResult| {
            year.is_none() || r.year.as_deref().and_then(|y| y.parse().ok()) == year
        };
        let Some(best) = results
            .iter()
            .find(|r| named(r) && fits_year(r))
            .or(results.iter().find(|r| named(r)))
            .or(results.first())
        else {
            return Ok(None);
        };
        let Ok(id) = best.tvdb_id.parse::<u64>() else {
            return Ok(None);
        };
        let Some(record) = self.client.get::<SeriesRecord>(
            &format!("/series/{id}/extended"),
            &[("meta", "translations"), ("short", "true")],
        )?
        else {
            return Ok(None);
        };
        let translated = |language: Language| {
            record
                .translations
                .as_ref()
                .and_then(|t| {
                    t.name_translations
                        .iter()
                        .find(|n| n.language == language.iso3())
                })
                .and_then(|n| n.name.clone())
                .filter(|n| !n.trim().is_empty())
        };
        let name = translated(self.language).unwrap_or_else(|| {
            if record.name.trim().is_empty() {
                best.name.clone()
            } else {
                record.name.clone()
            }
        });
        let mut info = SeriesInfo::new(name);
        info.year = record
            .year
            .as_deref()
            .or(record.first_aired.as_deref())
            .and_then(|y| y.get(..4))
            .and_then(|y| y.parse().ok());
        let remote = |source: &str| {
            record
                .remote_ids
                .iter()
                .find(|r| r.source_name.eq_ignore_ascii_case(source))
                .map(|r| r.id.clone())
                .filter(|id| !id.is_empty())
        };
        info.ids = ExternalIds {
            tvdb: Some(record.id),
            tmdb: remote("TheMovieDB.com").and_then(|i| i.parse().ok()),
            imdb: remote("IMDB"),
            ..Default::default()
        };
        for &language in &self.localize {
            if let Some(name) = translated(language) {
                info = info.with_localized_name(language, name);
            }
        }
        Ok(Some(Series {
            id: record.id,
            info,
        }))
    }

    /// The episode with this season and number, or with this absolute number.
    fn episode_record(
        &self,
        series: &Series,
        release: &ReleaseInfo,
    ) -> Result<Option<EpisodeRecord>, PortError> {
        if let (Some(season), Some(number)) = (release.season, release.episode()) {
            let page: Option<EpisodePage> = self.client.get(
                &format!("/series/{}/episodes/default", series.id),
                &[
                    ("page", "0"),
                    ("season", &season.to_string()),
                    ("episodeNumber", &number.to_string()),
                ],
            )?;
            return Ok(page.and_then(|p| {
                p.episodes
                    .into_iter()
                    .find(|e| e.season_number == Some(season) && e.number == Some(number))
            }));
        }
        let Some(absolute) = release.absolute.or(release.episode()) else {
            return Ok(None);
        };
        let all = self.all_episodes(series.id)?;
        Ok(all
            .iter()
            .find(|e| e.absolute_number == Some(absolute) && e.season_number != Some(0))
            .cloned())
    }

    fn all_episodes(&self, id: u64) -> Result<Arc<Vec<EpisodeRecord>>, PortError> {
        if let Some(hit) = self.episodes.lock().expect("cache lock").get(&id) {
            return Ok(hit.clone());
        }
        let page: Option<EpisodePage> = self
            .client
            .get(&format!("/series/{id}/episodes/default"), &[("page", "0")])?;
        let all = Arc::new(page.map(|p| p.episodes).unwrap_or_default());
        self.episodes
            .lock()
            .expect("cache lock")
            .insert(id, all.clone());
        Ok(all)
    }

    fn episode_title(&self, id: u64, language: Language) -> Result<Option<String>, PortError> {
        let found: Option<Translation> = self.client.get(
            &format!("/episodes/{id}/translations/{}", language.iso3()),
            &[],
        )?;
        Ok(found.and_then(|t| t.name).filter(|n| !n.trim().is_empty()))
    }
}

impl EpisodeResolver for TvdbEpisodeResolver {
    fn resolve(&self, release: &ReleaseInfo) -> Result<Option<Episode>, PortError> {
        if !release.is_episode() || release.title.trim().is_empty() {
            return Ok(None);
        }
        let Some(series) = self.find_series(release.title.trim(), release.year)? else {
            return Ok(None);
        };
        let mut episode = Episode::default();
        episode.series = series.info.clone();
        episode.season = release.season;
        episode.episode = release.episode().or(release.absolute);
        episode.absolute = release.absolute;
        let Some(record) = self.episode_record(&series, release)? else {
            return Ok(Some(episode));
        };
        episode.season = record.season_number.or(episode.season);
        episode.episode = record.number.or(episode.episode);
        episode.absolute = episode.absolute.or(record.absolute_number);
        episode.airdate = record.aired.clone().filter(|d| !d.trim().is_empty());
        episode.title = self
            .episode_title(record.id, self.language)?
            .or(record.name.clone().filter(|n| !n.trim().is_empty()));
        for &language in &self.localize {
            if let Some(title) = self.episode_title(record.id, language)? {
                episode = episode.with_localized_title(language, title);
            }
        }
        Ok(Some(episode))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::FakeHttp;

    fn lang(code: &str) -> Language {
        Language::find(code).unwrap()
    }

    const LOGIN: &str = r#"{"status":"success","data":{"token":"tok"}}"#;
    const SEARCH: &str = r#"{"status":"success","data":[
        {"tvdb_id":"1","name":"Dark Matter","year":"2015"},
        {"tvdb_id":"334824","name":"Dark","year":"2017","translations":{"deu":"Dark"}}]}"#;
    const SERIES: &str = r#"{"status":"success","data":{"id":334824,"name":"Dark","year":"2017",
        "remoteIds":[{"id":"tt5753856","type":2,"sourceName":"IMDB"},{"id":"70523","type":12,"sourceName":"TheMovieDB.com"}],
        "translations":{"nameTranslations":[{"name":"Dark","language":"eng"},{"name":"Dark (DE)","language":"deu"}]}}}"#;
    const SPECIAL: &str = r#"{"status":"success","data":{"episodes":[
        {"id":777,"name":"Dark: Hinter der Geschichte","aired":"2018-01-05","seasonNumber":0,"number":3,"absoluteNumber":null}]}}"#;

    fn http() -> FakeHttp {
        FakeHttp::default()
            .with_post("null", LOGIN)
            .with("/search?query=Dark&type=series&year=2017", SEARCH)
            .with(
                "/series/334824/extended?meta=translations&short=true",
                SERIES,
            )
            .with(
                "/series/334824/episodes/default?page=0&season=0&episodeNumber=3",
                SPECIAL,
            )
            .with(
                "/episodes/777/translations/eng",
                r#"{"data":{"name":"Dark: Behind the Story","language":"eng"}}"#,
            )
            .with(
                "/episodes/777/translations/deu",
                r#"{"data":{"name":"Dark: Hinter der Geschichte","language":"deu"}}"#,
            )
    }

    fn release(season: Option<u32>, episode: Option<u32>, absolute: Option<u32>) -> ReleaseInfo {
        ReleaseInfo {
            title: "Dark".into(),
            year: Some(2017),
            season,
            episodes: episode.into_iter().collect(),
            absolute,
            ..Default::default()
        }
    }

    fn resolver(http: Arc<FakeHttp>) -> TvdbEpisodeResolver {
        TvdbEpisodeResolver::new(
            TvdbClient::new(http, " key ", "1234"),
            lang("en"),
            vec![lang("de")],
        )
    }

    #[test]
    fn specials_with_titles_translations_air_date_and_ids() {
        let http = Arc::new(http());
        let e = resolver(http.clone())
            .resolve(&release(Some(0), Some(3), None))
            .unwrap()
            .unwrap();
        assert_eq!(e.series.name, "Dark");
        assert_eq!(e.series.year, Some(2017));
        assert_eq!(e.series.localized_name(lang("de")), "Dark (DE)");
        assert_eq!(e.series.ids.tvdb, Some(334824));
        assert_eq!(e.series.ids.tmdb, Some(70523));
        assert_eq!(e.series.ids.imdb.as_deref(), Some("tt5753856"));
        assert_eq!(e.s00e00().unwrap(), "S00E03");
        assert_eq!(e.title.as_deref(), Some("Dark: Behind the Story"));
        assert_eq!(
            e.localized_title(lang("de")),
            Some("Dark: Hinter der Geschichte")
        );
        assert_eq!(e.airdate.as_deref(), Some("2018-01-05"));
        let headers = http.headers.lock().unwrap().clone();
        assert!(
            headers
                .iter()
                .all(|h| h.contains("Authorization: Bearer tok")),
            "{headers:?}"
        );
        assert_eq!(
            http.requests()
                .iter()
                .filter(|r| r.starts_with("POST"))
                .count(),
            1,
            "one login"
        );
    }

    #[test]
    fn absolute_numbers_and_unknown_episodes() {
        let http = Arc::new(http().with(
            "/series/334824/episodes/default?page=0",
            r#"{"data":{"episodes":[
                {"id":1,"name":"Secrets","seasonNumber":1,"number":1,"absoluteNumber":1},
                {"id":12,"name":"Lost and Found","seasonNumber":2,"number":2,"absoluteNumber":12}]}}"#,
        ));
        let r = resolver(http.clone());
        let e = r.resolve(&release(None, None, Some(12))).unwrap().unwrap();
        assert_eq!(
            (e.season, e.episode, e.absolute),
            (Some(2), Some(2), Some(12))
        );
        assert_eq!(
            e.title.as_deref(),
            Some("Lost and Found"),
            "untranslated name"
        );
        // Not on TVDB: series known, no title.
        let missing = r.resolve(&release(None, None, Some(99))).unwrap().unwrap();
        assert_eq!(missing.title, None);
        assert_eq!(missing.series.name, "Dark");
        // Episodes are fetched once per series.
        let pages = http
            .requests()
            .iter()
            .filter(|q| q.as_str() == "/series/334824/episodes/default?page=0")
            .count();
        assert_eq!(pages, 1);
    }

    #[test]
    fn expired_tokens_are_renewed_and_errors_reported() {
        let http = Arc::new(FakeHttp::default().with_post("null", LOGIN).with_error(
            "/search?query=Dark&type=series&year=2017",
            HttpError::Status(
                401,
                r#"{"status":"failure","message":"Unauthorized"}"#.into(),
            ),
        ));
        let err = resolver(http.clone())
            .resolve(&release(Some(1), Some(1), None))
            .unwrap_err();
        assert_eq!(err.0, "TVDB: HTTP 401 Unauthorized");
        assert_eq!(
            http.requests()
                .iter()
                .filter(|r| r.starts_with("POST"))
                .count(),
            2,
            "logged in again once"
        );

        let bad_key = Arc::new(FakeHttp::default().with_post_error(
            "null",
            HttpError::Status(
                401,
                r#"{"status":"failure","message":"InvalidAPIKey"}"#.into(),
            ),
        ));
        let err = resolver(bad_key)
            .resolve(&release(Some(1), Some(1), None))
            .unwrap_err();
        assert_eq!(err.0, "TVDB login failed: HTTP 401 InvalidAPIKey");
    }
}
