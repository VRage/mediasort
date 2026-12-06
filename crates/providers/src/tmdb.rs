//! The Movie Database (TMDb, <https://www.themoviedb.org>): free API, key via settings (`tmdb.api_key`).

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use mediasort_application::ports::{Candidate, EpisodeResolver, PortError};
use mediasort_domain::{Episode, ExternalIds, Language, ReleaseInfo, SeriesInfo};
use serde::Deserialize;
use serde::de::DeserializeOwned;

use crate::http::{HttpClient, HttpError};

pub const API_URL: &str = "https://api.themoviedb.org/3";

const ANIMATION_GENRE: u32 = 16;

#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct TvSearchResult {
    pub id: u64,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub original_name: String,
    #[serde(default)]
    pub first_air_date: Option<String>,
    #[serde(default)]
    pub overview: String,
}

#[derive(Debug, Deserialize)]
struct SearchPage {
    #[serde(default)]
    results: Vec<TvSearchResult>,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct Genre {
    pub id: u32,
    #[serde(default)]
    pub name: String,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct SeasonSummary {
    pub season_number: u32,
    #[serde(default)]
    pub episode_count: u32,
}

#[derive(Debug, Clone, PartialEq, Default, Deserialize)]
pub struct TvExternalIds {
    #[serde(default)]
    pub imdb_id: Option<String>,
    #[serde(default)]
    pub tvdb_id: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct TvDetails {
    pub id: u64,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub original_name: String,
    #[serde(default)]
    pub overview: String,
    #[serde(default)]
    pub poster_path: Option<String>,
    #[serde(default)]
    pub backdrop_path: Option<String>,
    #[serde(default)]
    pub vote_average: Option<f32>,
    #[serde(default)]
    pub first_air_date: Option<String>,
    #[serde(default)]
    pub genres: Vec<Genre>,
    #[serde(default)]
    pub origin_country: Vec<String>,
    #[serde(default)]
    pub seasons: Vec<SeasonSummary>,
    #[serde(default)]
    pub external_ids: Option<TvExternalIds>,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct TvEpisode {
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub air_date: Option<String>,
    pub season_number: u32,
    pub episode_number: u32,
}

/// Year of a TMDb date (`2017-12-01` → 2017).
pub(crate) fn year_of(date: Option<&str>) -> Option<i32> {
    date.and_then(|d| d.get(..4)).and_then(|y| y.parse().ok())
}

/// TMDb language tag (`de` → `de-DE`); languages without a regional default stay ISO 639-1.
pub fn language_tag(language: Language) -> String {
    let region = match language.iso2() {
        "en" => "US",
        "de" => "DE",
        "fr" => "FR",
        "es" => "ES",
        "it" => "IT",
        "pt" => "PT",
        "nl" => "NL",
        "ja" => "JP",
        "ko" => "KR",
        "zh" => "CN",
        "ru" => "RU",
        "pl" => "PL",
        "sv" => "SE",
        "da" => "DK",
        "cs" => "CZ",
        "tr" => "TR",
        other => return other.to_string(),
    };
    format!("{}-{region}", language.iso2())
}

/// Thin typed wrapper around the TMDb v3 REST API.
#[derive(Clone)]
pub struct TmdbClient {
    http: Arc<dyn HttpClient>,
    api_key: String,
    base_url: String,
}

impl TmdbClient {
    pub fn new(http: Arc<dyn HttpClient>, api_key: impl Into<String>) -> Self {
        Self {
            http,
            api_key: api_key.into().trim().to_string(),
            base_url: API_URL.to_string(),
        }
    }

    pub fn with_base_url(mut self, base_url: impl Into<String>) -> Self {
        self.base_url = base_url.into().trim_end_matches('/').to_string();
        self
    }

    /// v4 read access tokens (JWT, start with `eyJ`) go into a Bearer header, v3 keys into `api_key`.
    fn uses_bearer(&self) -> bool {
        self.api_key.starts_with("eyJ")
    }

    /// GET returning `None` for 404.
    pub(crate) fn get<T: DeserializeOwned>(
        &self,
        path: &str,
        params: &[(&str, &str)],
    ) -> Result<Option<T>, PortError> {
        let mut query: Vec<(&str, &str)> = params.to_vec();
        let bearer = format!("Bearer {}", self.api_key);
        let mut headers = vec![("Accept", "application/json")];
        if self.uses_bearer() {
            headers.push(("Authorization", bearer.as_str()));
        } else {
            query.push(("api_key", self.api_key.as_str()));
        }
        let url = format!("{}{path}", self.base_url);
        match self.http.get(&url, &query, &headers) {
            Ok(body) => serde_json::from_str(&body)
                .map(Some)
                .map_err(|e| PortError(format!("unexpected TMDb answer for {path}: {e}"))),
            Err(HttpError::Status(404, _)) => Ok(None),
            Err(HttpError::Status(401, _)) => Err(PortError(
                "TMDb rejected the API key (check tmdb.api_key in the settings)".into(),
            )),
            Err(HttpError::Status(code, body)) => Err(PortError(format!(
                "TMDb request failed (HTTP {code}): {}",
                status_message(&body)
            ))),
            Err(HttpError::Transport(e)) => Err(PortError(format!("TMDb not reachable: {e}"))),
        }
    }

    pub fn search_tv(
        &self,
        query: &str,
        year: Option<i32>,
        language: Language,
    ) -> Result<Vec<TvSearchResult>, PortError> {
        let tag = language_tag(language);
        let year = year.map(|y| y.to_string());
        let mut params = vec![("query", query), ("language", tag.as_str())];
        if let Some(y) = &year {
            params.push(("first_air_date_year", y.as_str()));
        }
        Ok(self
            .get::<SearchPage>("/search/tv", &params)?
            .map(|p| p.results)
            .unwrap_or_default())
    }

    /// Series details incl. seasons and external ids.
    /// Downloads a file (a picture from the image server).
    pub fn download(&self, url: &str) -> Result<Vec<u8>, PortError> {
        self.http
            .get_bytes(url)
            .map_err(|e| PortError(format!("{url}: {e}")))
    }

    pub fn tv_details(&self, id: u64, language: Language) -> Result<Option<TvDetails>, PortError> {
        let tag = language_tag(language);
        self.get(
            &format!("/tv/{id}"),
            &[
                ("language", tag.as_str()),
                ("append_to_response", "external_ids"),
            ],
        )
    }

    pub fn episode(
        &self,
        id: u64,
        season: u32,
        episode: u32,
        language: Language,
    ) -> Result<Option<TvEpisode>, PortError> {
        let tag = language_tag(language);
        self.get(
            &format!("/tv/{id}/season/{season}/episode/{episode}"),
            &[("language", tag.as_str())],
        )
    }
}

/// `status_message` of a TMDb error body, else the (shortened) body.
fn status_message(body: &str) -> String {
    #[derive(Deserialize)]
    struct ErrorBody {
        status_message: String,
    }
    serde_json::from_str::<ErrorBody>(body)
        .map(|b| b.status_message)
        .unwrap_or_else(|_| body.chars().take(200).collect())
}

/// TMDb fills missing translations with "Episode 12" – treat those as "no title".
fn is_placeholder_title(title: &str) -> bool {
    const WORDS: &[&str] = &[
        "episode",
        "folge",
        "épisode",
        "episodio",
        "episódio",
        "aflevering",
        "avsnitt",
        "odcinek",
        "серия",
    ];
    let mut parts = title.split_whitespace();
    match (parts.next(), parts.next(), parts.next()) {
        (Some(word), Some(number), None) => {
            WORDS.contains(&word.to_lowercase().as_str())
                && number.chars().all(|c| c.is_ascii_digit())
        }
        _ => false,
    }
}

fn real_title(episode: Option<TvEpisode>) -> Option<String> {
    episode
        .map(|e| e.name.trim().to_string())
        .filter(|t| !t.is_empty() && !is_placeholder_title(t))
}

/// A series found on TMDb, cached per (title, year).
#[derive(Debug, Clone)]
struct Series {
    tmdb_id: u64,
    info: SeriesInfo,
    /// Regular seasons (no specials) in order: (season, episode count).
    seasons: Vec<(u32, u32)>,
}

impl Series {
    /// Absolute episode number → (season, episode).
    fn to_season_episode(&self, absolute: u32) -> Option<(u32, u32)> {
        let mut remaining = absolute;
        for &(season, count) in &self.seasons {
            if remaining == 0 {
                return None;
            }
            if remaining <= count {
                return Some((season, remaining));
            }
            remaining -= count;
        }
        None
    }

    /// (season, episode) → absolute episode number.
    fn to_absolute(&self, season: u32, episode: u32) -> Option<u32> {
        if season == 0 || !self.seasons.iter().any(|&(s, _)| s == season) {
            return None;
        }
        let before: u32 = self
            .seasons
            .iter()
            .filter(|&&(s, _)| s < season)
            .map(|&(_, c)| c)
            .sum();
        Some(before + episode)
    }
}

type SeriesCache = HashMap<(String, Option<i32>), Option<Arc<Series>>>;

/// [`EpisodeResolver`] that looks episodes up on TMDb: series name and year, episode titles,
/// translations for `{localize.<lang>.*}`, external ids and absolute numbering.
pub struct TmdbEpisodeResolver {
    client: TmdbClient,
    language: Language,
    localize: Vec<Language>,
    cache: Mutex<SeriesCache>,
    by_id: Mutex<HashMap<u64, Option<Arc<Series>>>>,
    /// One lookup at a time, so parallel files of one title share it.
    fetching: Mutex<()>,
}

impl TmdbEpisodeResolver {
    pub fn new(client: TmdbClient, language: Language, localize: Vec<Language>) -> Self {
        let localize = localize.into_iter().filter(|l| *l != language).collect();
        Self {
            client,
            language,
            localize,
            cache: Mutex::new(HashMap::new()),
            by_id: Mutex::new(HashMap::new()),
            fetching: Mutex::new(()),
        }
    }

    fn series_by_id(&self, id: u64) -> Result<Option<Arc<Series>>, PortError> {
        if let Some(hit) = self.by_id.lock().expect("cache lock").get(&id) {
            return Ok(hit.clone());
        }
        let _fetching = self.fetching.lock().expect("fetch lock");
        if let Some(hit) = self.by_id.lock().expect("cache lock").get(&id) {
            return Ok(hit.clone());
        }
        let found = self.load_series(id, None)?.map(Arc::new);
        self.by_id
            .lock()
            .expect("cache lock")
            .insert(id, found.clone());
        Ok(found)
    }

    fn search(&self, title: &str, year: Option<i32>) -> Result<Vec<TvSearchResult>, PortError> {
        let results = self.client.search_tv(title, year, self.language)?;
        if results.is_empty() && year.is_some() {
            return self.client.search_tv(title, None, self.language);
        }
        Ok(results)
    }

    fn series(&self, title: &str, year: Option<i32>) -> Result<Option<Arc<Series>>, PortError> {
        let key = (title.to_lowercase(), year);
        if let Some(hit) = self.cache.lock().expect("cache lock").get(&key) {
            return Ok(hit.clone());
        }
        let _fetching = self.fetching.lock().expect("fetch lock");
        if let Some(hit) = self.cache.lock().expect("cache lock").get(&key) {
            return Ok(hit.clone());
        }
        let found = self.lookup_series(title, year)?.map(Arc::new);
        self.cache
            .lock()
            .expect("cache lock")
            .insert(key, found.clone());
        Ok(found)
    }

    fn lookup_series(&self, title: &str, year: Option<i32>) -> Result<Option<Series>, PortError> {
        let results = self.search(title, year)?;
        let wanted = title.to_lowercase();
        let Some(best) = results
            .iter()
            .find(|r| r.name.to_lowercase() == wanted || r.original_name.to_lowercase() == wanted)
            .or(results.first())
        else {
            return Ok(None);
        };
        self.load_series(best.id, Some(best))
    }

    /// Loads the series with this id; `hint` is its search result, if any.
    fn load_series(
        &self,
        id: u64,
        hint: Option<&TvSearchResult>,
    ) -> Result<Option<Series>, PortError> {
        let Some(details) = self.client.tv_details(id, self.language)? else {
            return Ok(None);
        };

        let name = if details.name.trim().is_empty() {
            hint.map(|h| h.name.clone()).unwrap_or_default()
        } else {
            details.name.clone()
        };
        let mut info = SeriesInfo::new(name);
        info.year = year_of(details.first_air_date.as_deref())
            .or(hint.and_then(|h| year_of(h.first_air_date.as_deref())));
        let ext = details.external_ids.clone().unwrap_or_default();
        info.ids = ExternalIds {
            tmdb: Some(details.id),
            tvdb: ext.tvdb_id,
            imdb: ext.imdb_id.filter(|i| !i.is_empty()),
            anidb: None,
            ..Default::default()
        };
        info.anime = details.genres.iter().any(|g| g.id == ANIMATION_GENRE)
            && details.origin_country.iter().any(|c| c == "JP");
        for &language in &self.localize {
            if let Some(localized) = self.client.tv_details(details.id, language)? {
                let name = localized.name.trim();
                if !name.is_empty() {
                    info = info.with_localized_name(language, name);
                }
            }
        }
        let mut seasons: Vec<(u32, u32)> = details
            .seasons
            .iter()
            .filter(|s| s.season_number > 0)
            .map(|s| (s.season_number, s.episode_count))
            .collect();
        seasons.sort_unstable();
        Ok(Some(Series {
            tmdb_id: details.id,
            info,
            seasons,
        }))
    }
}

impl EpisodeResolver for TmdbEpisodeResolver {
    fn resolve(&self, release: &ReleaseInfo) -> Result<Option<Episode>, PortError> {
        if !release.is_episode() || release.title.trim().is_empty() {
            return Ok(None);
        }
        let Some(series) = self.series(release.title.trim(), release.year)? else {
            return Ok(None);
        };
        self.episode_in(&series, release)
    }

    fn resolve_series(&self, id: u64, release: &ReleaseInfo) -> Result<Option<Episode>, PortError> {
        if !release.is_episode() {
            return Ok(None);
        }
        let Some(series) = self.series_by_id(id)? else {
            return Ok(None);
        };
        self.episode_in(&series, release)
    }

    fn series_candidates(
        &self,
        query: &str,
        year: Option<i32>,
    ) -> Result<Vec<Candidate>, PortError> {
        Ok(self
            .search(query.trim(), year)?
            .into_iter()
            .map(|r| Candidate {
                id: r.id,
                year: year_of(r.first_air_date.as_deref()),
                title: r.name,
                original_title: r.original_name,
                overview: r.overview,
            })
            .collect())
    }
}

impl TmdbEpisodeResolver {
    fn episode_in(
        &self,
        series: &Series,
        release: &ReleaseInfo,
    ) -> Result<Option<Episode>, PortError> {
        let mut episode = Episode::default();
        episode.series = series.info.clone();
        episode.absolute = release.absolute;
        let numbers = match (release.season, release.episode()) {
            (Some(season), Some(number)) => Some((season, number)),
            _ => release
                .absolute
                .or(release.episode())
                .and_then(|a| series.to_season_episode(a)),
        };
        let Some((season, number)) = numbers else {
            // Unknown numbering on TMDb: keep what the file name says.
            episode.season = release.season;
            episode.episode = release.episode().or(release.absolute);
            return Ok(Some(episode));
        };
        episode.season = Some(season);
        episode.episode = Some(number);
        if episode.absolute.is_none() {
            episode.absolute = series.to_absolute(season, number);
        }
        let main = self
            .client
            .episode(series.tmdb_id, season, number, self.language)?;
        episode.airdate = main
            .as_ref()
            .and_then(|e| e.air_date.clone())
            .filter(|d| !d.trim().is_empty());
        episode.title = real_title(main);
        for &language in &self.localize {
            if let Some(title) =
                real_title(
                    self.client
                        .episode(series.tmdb_id, season, number, language)?,
                )
            {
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

    const SEARCH_DARK: &str = r#"{"results":[{"id":99,"name":"Dark Matter","original_name":"Dark Matter","first_air_date":"2015-06-12"},{"id":70523,"name":"Dark","original_name":"Dark","first_air_date":"2017-12-01"}]}"#;
    const DARK_EN: &str = r#"{"id":70523,"name":"Dark","first_air_date":"2017-12-01","genres":[{"id":18}],"origin_country":["DE"],
        "seasons":[{"season_number":0,"episode_count":2},{"season_number":1,"episode_count":10},{"season_number":2,"episode_count":8},{"season_number":3,"episode_count":8}],
        "external_ids":{"imdb_id":"tt5753856","tvdb_id":334824}}"#;
    const DARK_DE: &str = r#"{"id":70523,"name":"Dark (DE)","first_air_date":"2017-12-01"}"#;

    fn dark_http() -> FakeHttp {
        FakeHttp::default()
            .with(
                "/search/tv?query=Dark&language=en-US&first_air_date_year=2017",
                SEARCH_DARK,
            )
            .with(
                "/tv/70523?language=en-US&append_to_response=external_ids",
                DARK_EN,
            )
            .with(
                "/tv/70523?language=de-DE&append_to_response=external_ids",
                DARK_DE,
            )
            .with(
                "/tv/70523/season/1/episode/2?language=en-US",
                r#"{"name":"Lies","air_date":"2017-12-01","season_number":1,"episode_number":2}"#,
            )
            .with(
                "/tv/70523/season/1/episode/2?language=de-DE",
                r#"{"name":"Lügen","season_number":1,"episode_number":2}"#,
            )
    }

    fn resolver(http: Arc<FakeHttp>, key: &str) -> TmdbEpisodeResolver {
        TmdbEpisodeResolver::new(
            TmdbClient::new(http, key),
            lang("en"),
            vec![lang("de"), lang("en")],
        )
    }

    fn release(
        title: &str,
        year: Option<i32>,
        season: Option<u32>,
        episode: Option<u32>,
    ) -> ReleaseInfo {
        ReleaseInfo {
            title: title.into(),
            year,
            season,
            episodes: episode.into_iter().collect(),
            ..Default::default()
        }
    }

    #[test]
    fn language_tags() {
        assert_eq!(language_tag(lang("de")), "de-DE");
        assert_eq!(language_tag(lang("en")), "en-US");
        assert_eq!(language_tag(lang("ja")), "ja-JP");
        assert_eq!(language_tag(lang("fi")), "fi");
    }

    #[test]
    fn helpers() {
        assert_eq!(year_of(Some("2017-12-01")), Some(2017));
        assert_eq!(year_of(Some("")), None);
        assert_eq!(year_of(None), None);
        assert!(is_placeholder_title("Episode 12"));
        assert!(is_placeholder_title("Folge 3"));
        assert!(!is_placeholder_title("Episode 12 Returns"));
        assert!(!is_placeholder_title("The Episode"));
        assert_eq!(
            status_message(r#"{"status_message":"Bad","status_code":7}"#),
            "Bad"
        );
        assert_eq!(status_message("plain"), "plain");
    }

    #[test]
    fn a_picked_series_is_loaded_by_id_and_candidates_are_listed() {
        let http = Arc::new(dark_http().with("/search/tv?query=Dark&language=en-US", SEARCH_DARK));
        let r = resolver(http.clone(), "k");
        // The file says "Something Else", the user picked TMDb 70523.
        let e = r
            .resolve_series(70523, &release("Something Else", None, Some(1), Some(2)))
            .unwrap()
            .unwrap();
        assert_eq!(e.series.name, "Dark");
        assert_eq!(e.series.ids.tmdb, Some(70523));
        assert_eq!(e.title.as_deref(), Some("Lies"));
        assert!(!http.requests().iter().any(|q| q.starts_with("/search")));
        // The series is cached by id (episode titles are fetched per episode).
        let details = |h: &FakeHttp| {
            h.requests()
                .iter()
                .filter(|q| q.contains("append_to_response"))
                .count()
        };
        let before = details(&http);
        r.resolve_series(70523, &release("x", None, Some(1), Some(2)))
            .unwrap();
        assert_eq!(details(&http), before);

        let found = r.series_candidates(" Dark ", None).unwrap();
        assert_eq!(found.len(), 2);
        assert_eq!(found[1].id, 70523);
        assert_eq!(found[1].title, "Dark");
        assert_eq!(found[1].year, Some(2017));
    }

    #[test]
    fn resolves_episode_with_translations_and_ids() {
        let http = Arc::new(dark_http());
        let e = resolver(http.clone(), "v3key")
            .resolve(&release("Dark", Some(2017), Some(1), Some(2)))
            .unwrap()
            .unwrap();
        assert_eq!(e.series.name, "Dark");
        assert_eq!(e.series.year, Some(2017));
        assert_eq!(e.series.localized_name(lang("de")), "Dark (DE)");
        assert_eq!(e.series.ids.tmdb, Some(70523));
        assert_eq!(e.series.ids.tvdb, Some(334824));
        assert_eq!(e.series.ids.imdb.as_deref(), Some("tt5753856"));
        assert!(!e.series.anime);
        assert_eq!(e.s00e00().unwrap(), "S01E02");
        assert_eq!(e.title.as_deref(), Some("Lies"));
        assert_eq!(e.airdate.as_deref(), Some("2017-12-01"));
        assert_eq!(e.localized_title(lang("de")), Some("Lügen"));
        assert_eq!(e.absolute, Some(2));
        assert!(
            http.headers
                .lock()
                .unwrap()
                .contains(&"api_key=v3key".to_string())
        );
    }

    #[test]
    fn exact_name_match_beats_first_result_and_series_is_cached() {
        let http = Arc::new(dark_http());
        let r = resolver(http.clone(), "k");
        r.resolve(&release("Dark", Some(2017), Some(1), Some(2)))
            .unwrap();
        r.resolve(&release("dark", Some(2017), Some(1), Some(2)))
            .unwrap();
        let searches = http
            .requests()
            .iter()
            .filter(|q| q.starts_with("/search"))
            .count();
        assert_eq!(searches, 1);
        assert!(!http.requests().iter().any(|q| q.starts_with("/tv/99")));
    }

    #[test]
    fn bearer_token_goes_into_header() {
        let http = Arc::new(dark_http());
        resolver(http.clone(), "eyJhbGciOi.token")
            .resolve(&release("Dark", Some(2017), Some(1), Some(2)))
            .unwrap();
        let headers = http.headers.lock().unwrap();
        assert!(headers.contains(&"Authorization: Bearer eyJhbGciOi.token".to_string()));
        assert!(!headers.iter().any(|h| h.starts_with("api_key")));
    }

    #[test]
    fn retries_search_without_year() {
        let http = Arc::new(dark_http().with("/search/tv?query=Dark&language=en-US", SEARCH_DARK));
        let e = resolver(http.clone(), "k")
            .resolve(&release("Dark", Some(2019), Some(1), Some(2)))
            .unwrap()
            .unwrap();
        assert_eq!(e.series.year, Some(2017));
        assert!(
            http.requests()
                .contains(&"/search/tv?query=Dark&language=en-US".to_string())
        );
    }

    #[test]
    fn unknown_series_and_non_episodes_give_none() {
        let http = Arc::new(
            FakeHttp::default().with("/search/tv?query=Nope&language=en-US", r#"{"results":[]}"#),
        );
        let r = resolver(http.clone(), "k");
        assert_eq!(
            r.resolve(&release("Nope", None, Some(1), Some(1))).unwrap(),
            None
        );
        assert_eq!(
            r.resolve(&release("Movie", Some(2010), None, None))
                .unwrap(),
            None
        );
        assert_eq!(
            r.resolve(&release(" ", None, Some(1), Some(1))).unwrap(),
            None
        );
        assert_eq!(http.requests().len(), 1);
    }

    #[test]
    fn missing_episode_and_placeholder_titles_stay_empty() {
        let http = Arc::new(
            dark_http()
                .with(
                    "/tv/70523/season/2/episode/1?language=en-US",
                    r#"{"name":"Beginnings and Endings","season_number":2,"episode_number":1}"#,
                )
                .with(
                    "/tv/70523/season/2/episode/1?language=de-DE",
                    r#"{"name":"Episode 1","season_number":2,"episode_number":1}"#,
                ),
        );
        let r = resolver(http, "k");
        let e = r
            .resolve(&release("Dark", Some(2017), Some(2), Some(1)))
            .unwrap()
            .unwrap();
        assert_eq!(
            e.localized_title(lang("de")),
            Some("Beginnings and Endings"),
            "falls back to primary title"
        );
        assert_eq!(e.absolute, Some(11));
        let missing = r
            .resolve(&release("Dark", Some(2017), Some(9), Some(9)))
            .unwrap()
            .unwrap();
        assert_eq!(missing.title, None);
        assert_eq!(missing.s00e00().unwrap(), "S09E09");
        assert_eq!(missing.absolute, None);
    }

    const SEARCH_FRIEREN: &str = r#"{"results":[{"id":209867,"name":"Frieren: Beyond Journey's End","original_name":"葬送のフリーレン","first_air_date":"2023-09-29"}]}"#;
    const FRIEREN: &str = r#"{"id":209867,"name":"Frieren: Beyond Journey's End","first_air_date":"2023-09-29","genres":[{"id":16},{"id":10759}],"origin_country":["JP"],
        "seasons":[{"season_number":1,"episode_count":28},{"season_number":2,"episode_count":10}]}"#;

    #[test]
    fn maps_absolute_numbers_for_anime() {
        let http = Arc::new(
            FakeHttp::default()
                .with("/search/tv?query=Frieren&language=en-US", SEARCH_FRIEREN)
                .with(
                    "/tv/209867?language=en-US&append_to_response=external_ids",
                    FRIEREN,
                )
                .with(
                    "/tv/209867/season/2/episode/2?language=en-US",
                    r#"{"name":"Second","season_number":2,"episode_number":2}"#,
                ),
        );
        let r = resolver(http, "k");
        let rel = ReleaseInfo {
            title: "Frieren".into(),
            absolute: Some(30),
            ..Default::default()
        };
        let e = r.resolve(&rel).unwrap().unwrap();
        assert!(e.series.anime);
        assert_eq!(
            e.series.localized_name(lang("de")),
            "Frieren: Beyond Journey's End"
        );
        assert_eq!(e.s00e00().unwrap(), "S02E02");
        assert_eq!(e.absolute, Some(30));
        assert_eq!(e.title.as_deref(), Some("Second"));

        let beyond = ReleaseInfo {
            title: "Frieren".into(),
            absolute: Some(99),
            ..Default::default()
        };
        let e = r.resolve(&beyond).unwrap().unwrap();
        assert_eq!(
            (e.season, e.episode, e.absolute),
            (None, Some(99), Some(99))
        );
    }

    #[test]
    fn errors_are_mapped() {
        let key = "/search/tv?query=Dark&language=en-US";
        let cases = [
            (
                HttpError::Status(401, String::new()),
                "rejected the API key",
            ),
            (
                HttpError::Status(500, r#"{"status_message":"Internal error"}"#.into()),
                "HTTP 500): Internal error",
            ),
            (
                HttpError::Transport("dns failed".into()),
                "not reachable: dns failed",
            ),
        ];
        for (error, expected) in cases {
            let http = Arc::new(FakeHttp::default().with_error(key, error));
            let err = resolver(http, "k")
                .resolve(&release("Dark", None, Some(1), Some(1)))
                .unwrap_err();
            assert!(err.0.contains(expected), "{err}");
        }
        let http = Arc::new(FakeHttp::default().with(key, "not json"));
        let err = resolver(http, "k")
            .resolve(&release("Dark", None, Some(1), Some(1)))
            .unwrap_err();
        assert!(err.0.contains("unexpected TMDb answer"), "{err}");
    }

    #[test]
    fn base_url_is_configurable() {
        let client = TmdbClient::new(Arc::new(FakeHttp::default()), " k ")
            .with_base_url("http://localhost:1/3/");
        assert_eq!(client.base_url, "http://localhost:1/3");
        assert_eq!(client.api_key, "k");
    }
}
