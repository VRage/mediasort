//! AniList (<https://anilist.co>): free GraphQL API, no key. Identifies anime from fansub-style
//! names (`[Group] Show - 12`): title in romaji or English, year, AniList and MyAnimeList ids.
//! AniList has no episode titles, so `{t}` stays empty for these files.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use mediasort_application::ports::{Candidate, EpisodeResolver, PortError};
use mediasort_domain::{Episode, ExternalIds, Language, ReleaseInfo, SeriesInfo};
use serde::Deserialize;
use serde_json::json;

use crate::http::{HttpClient, HttpError};

pub const API_URL: &str = "https://graphql.anilist.co";

const SEARCH: &str = "query ($search: String, $year: Int) { Page(perPage: 10) { \
    media(search: $search, type: ANIME, seasonYear: $year, sort: SEARCH_MATCH) { \
    id idMal episodes format description(asHtml: false) \
    title { romaji english native } synonyms startDate { year } } } }";

/// Which title is used for `{n}`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TitleLanguage {
    #[default]
    Romaji,
    English,
}

#[derive(Debug, Deserialize)]
struct Answer {
    data: Option<Data>,
}

#[derive(Debug, Deserialize)]
struct Data {
    #[serde(rename = "Page")]
    page: Page,
}

#[derive(Debug, Deserialize)]
struct Page {
    #[serde(default)]
    media: Vec<Media>,
}

#[derive(Debug, Clone, Deserialize)]
struct Media {
    id: u64,
    #[serde(default, rename = "idMal")]
    id_mal: Option<u64>,
    #[serde(default)]
    episodes: Option<u32>,
    #[serde(default)]
    format: Option<String>,
    #[serde(default)]
    description: Option<String>,
    title: Titles,
    #[serde(default)]
    synonyms: Vec<String>,
    #[serde(default, rename = "startDate")]
    start: Option<StartDate>,
}

#[derive(Debug, Clone, Deserialize)]
struct Titles {
    romaji: Option<String>,
    english: Option<String>,
    native: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
struct StartDate {
    year: Option<i32>,
}

impl Media {
    fn year(&self) -> Option<i32> {
        self.start.as_ref().and_then(|s| s.year)
    }

    fn names(&self) -> impl Iterator<Item = &str> {
        [&self.title.romaji, &self.title.english, &self.title.native]
            .into_iter()
            .flatten()
            .map(String::as_str)
            .chain(self.synonyms.iter().map(String::as_str))
    }

    fn title(&self, language: TitleLanguage) -> String {
        let (first, second) = match language {
            TitleLanguage::Romaji => (&self.title.romaji, &self.title.english),
            TitleLanguage::English => (&self.title.english, &self.title.romaji),
        };
        first
            .iter()
            .chain(second)
            .chain(&self.title.native)
            .find(|t| !t.trim().is_empty())
            .cloned()
            .unwrap_or_default()
    }
}

/// Letters and digits only, lower case.
fn normalize(text: &str) -> String {
    text.chars()
        .filter(|c| c.is_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect()
}

/// Search results per (normalized title, year).
type SearchCache = HashMap<(String, Option<i32>), Vec<Media>>;

pub struct AniListResolver {
    http: Arc<dyn HttpClient>,
    url: String,
    title: TitleLanguage,
    interval: Duration,
    last: Mutex<Option<Instant>>,
    cache: Mutex<SearchCache>,
    /// One lookup at a time, so parallel files of one title share it.
    fetching: Mutex<()>,
}

impl AniListResolver {
    pub fn new(http: Arc<dyn HttpClient>, title: TitleLanguage) -> Self {
        Self {
            http,
            url: API_URL.to_string(),
            title,
            // AniList allows 30–90 requests a minute; one search per series is cached.
            interval: Duration::from_millis(1000),
            last: Mutex::new(None),
            cache: Mutex::new(HashMap::new()),
            fetching: Mutex::new(()),
        }
    }

    pub fn with_interval(mut self, interval: Duration) -> Self {
        self.interval = interval;
        self
    }

    fn throttle(&self) {
        let mut last = self.last.lock().expect("throttle lock");
        if let Some(previous) = *last {
            let wait = self.interval.saturating_sub(previous.elapsed());
            if !wait.is_zero() {
                std::thread::sleep(wait);
            }
        }
        *last = Some(Instant::now());
    }

    fn search(&self, title: &str, year: Option<i32>) -> Result<Vec<Media>, PortError> {
        let key = (normalize(title), year);
        if let Some(hit) = self.cache.lock().expect("cache lock").get(&key) {
            return Ok(hit.clone());
        }
        let _fetching = self.fetching.lock().expect("fetch lock");
        if let Some(hit) = self.cache.lock().expect("cache lock").get(&key) {
            return Ok(hit.clone());
        }
        let body = json!({ "query": SEARCH, "variables": { "search": title, "year": year } });
        self.throttle();
        let found = match self.http.post_json(&self.url, &body.to_string()) {
            Ok(text) => serde_json::from_str::<Answer>(&text)
                .map_err(|e| PortError(format!("unexpected AniList answer: {e}")))?
                .data
                .map(|d| d.page.media)
                .unwrap_or_default(),
            Err(HttpError::Status(429, _)) => {
                return Err(PortError(
                    "AniList is busy (rate limit), try again in a minute".into(),
                ));
            }
            Err(HttpError::Status(code, _)) => {
                return Err(PortError(format!("AniList request failed (HTTP {code})")));
            }
            Err(HttpError::Transport(e)) => {
                return Err(PortError(format!("AniList not reachable: {e}")));
            }
        };
        self.cache
            .lock()
            .expect("cache lock")
            .insert(key, found.clone());
        Ok(found)
    }

    /// The entry whose name is exactly the title (a series with enough episodes first),
    /// else the best search hit.
    fn pick<'m>(&self, found: &'m [Media], title: &str, number: u32) -> Option<&'m Media> {
        let wanted = normalize(title);
        let exact = |m: &&Media| m.names().any(|n| normalize(n) == wanted);
        let series = |m: &&Media| m.format.as_deref() != Some("MOVIE");
        let fits = |m: &&Media| m.episodes.is_none_or(|count| number <= count);
        found
            .iter()
            .find(|m| exact(m) && series(m) && fits(m))
            .or_else(|| found.iter().find(|m| exact(m) && series(m)))
            .or_else(|| found.iter().find(exact))
            .or_else(|| found.iter().find(series))
    }

    fn series(&self, media: &Media) -> SeriesInfo {
        let mut info = SeriesInfo::new(media.title(self.title));
        info.year = media.year();
        info.anime = true;
        info.ids = ExternalIds {
            anilist: Some(media.id),
            mal: media.id_mal,
            ..Default::default()
        };
        if let (Some(english), Some(en)) = (&media.title.english, Language::find("en")) {
            info = info.with_localized_name(en, english.clone());
        }
        if let (Some(native), Some(ja)) = (&media.title.native, Language::find("ja")) {
            info = info.with_localized_name(ja, native.clone());
        }
        info
    }
}

impl EpisodeResolver for AniListResolver {
    fn resolve(&self, release: &ReleaseInfo) -> Result<Option<Episode>, PortError> {
        let title = release.title.trim();
        let Some(number) = release.absolute.or(release.episode()) else {
            return Ok(None);
        };
        if title.is_empty() {
            return Ok(None);
        }
        let found = self.search(title, release.year)?;
        let Some(media) = self.pick(&found, title, number) else {
            return Ok(None);
        };
        let mut episode = Episode::default();
        episode.series = self.series(media);
        episode.season = Some(release.season.unwrap_or(1));
        episode.episode = Some(number);
        episode.absolute = release.absolute.or(Some(number));
        Ok(Some(episode))
    }

    fn series_candidates(
        &self,
        query: &str,
        year: Option<i32>,
    ) -> Result<Vec<Candidate>, PortError> {
        Ok(self
            .search(query.trim(), year)?
            .iter()
            .map(|m| Candidate {
                id: m.id,
                title: m.title(self.title),
                original_title: m.title.native.clone().unwrap_or_default(),
                year: m.year(),
                overview: m.description.clone().unwrap_or_default(),
            })
            .collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::FakeHttp;

    const FRIEREN: &str = r#"{"data":{"Page":{"media":[
        {"id":170068,"idMal":56885,"episodes":28,"format":"MOVIE","title":{"romaji":"Sousou no Frieren Movie","english":null,"native":null},"synonyms":[],"startDate":{"year":2025}},
        {"id":154587,"idMal":52991,"episodes":28,"format":"TV","description":"An elf mage.",
         "title":{"romaji":"Sousou no Frieren","english":"Frieren: Beyond Journey's End","native":"葬送のフリーレン"},
         "synonyms":["Frieren"],"startDate":{"year":2023}}]}}}"#;

    fn release(title: &str, absolute: Option<u32>) -> ReleaseInfo {
        ReleaseInfo {
            title: title.into(),
            absolute,
            group: Some("SubsPlease".into()),
            ..Default::default()
        }
    }

    fn resolver(http: Arc<FakeHttp>, title: TitleLanguage) -> AniListResolver {
        AniListResolver::new(http, title).with_interval(Duration::ZERO)
    }

    #[test]
    fn finds_the_series_by_a_synonym_with_ids_and_titles() {
        let http =
            Arc::new(FakeHttp::default().with_post(r#"{"search":"Frieren","year":null}"#, FRIEREN));
        let r = resolver(http.clone(), TitleLanguage::Romaji);
        let e = r.resolve(&release("Frieren", Some(12))).unwrap().unwrap();
        assert_eq!(e.series.name, "Sousou no Frieren");
        assert_eq!(e.series.year, Some(2023));
        assert!(e.series.anime);
        assert_eq!(
            (e.series.ids.anilist, e.series.ids.mal),
            (Some(154587), Some(52991))
        );
        assert_eq!(
            (e.season, e.episode, e.absolute),
            (Some(1), Some(12), Some(12))
        );
        assert_eq!(e.title, None);
        assert_eq!(
            e.series.localized_name(Language::find("en").unwrap()),
            "Frieren: Beyond Journey's End"
        );

        // Episode 30 does not fit the 28 of season 1: the entry that has it wins.
        let seasons = r#"{"data":{"Page":{"media":[
            {"id":10,"episodes":28,"format":"TV","title":{"romaji":"Frieren"},"synonyms":[]},
            {"id":20,"episodes":40,"format":"TV","title":{"romaji":"Frieren"},"synonyms":[]}]}}}"#;
        let http2 =
            Arc::new(FakeHttp::default().with_post(r#"{"search":"Frieren","year":null}"#, seasons));
        let two = resolver(http2, TitleLanguage::Romaji);
        let id = |n| {
            two.resolve(&release("Frieren", Some(n)))
                .unwrap()
                .unwrap()
                .series
                .ids
                .anilist
        };
        assert_eq!((id(12), id(30)), (Some(10), Some(20)));

        let english = resolver(http.clone(), TitleLanguage::English);
        let e = english
            .resolve(&release("Frieren", Some(1)))
            .unwrap()
            .unwrap();
        assert_eq!(e.series.name, "Frieren: Beyond Journey's End");

        let found = r.series_candidates("Frieren", None).unwrap();
        assert_eq!(found.len(), 2);
        assert_eq!(found[1].overview, "An elf mage.");
        assert_eq!(
            http.requests().len(),
            2,
            "one search per title and resolver; candidates come from the cache"
        );
    }

    /// Talks to the real AniList: `cargo test -p mediasort-providers -- --ignored`.
    #[test]
    #[ignore]
    fn live_lookup() {
        let r = AniListResolver::new(
            Arc::new(crate::http::UreqHttpClient::new()),
            TitleLanguage::Romaji,
        );
        let e = r
            .resolve(&release("Frieren", Some(12)))
            .unwrap()
            .expect("found");
        assert_eq!(e.series.name, "Sousou no Frieren", "{e:?}");
        assert_eq!(e.series.ids.anilist, Some(154587), "{e:?}");
        assert_eq!(e.series.year, Some(2023));
    }

    #[test]
    fn no_number_no_hit_and_errors() {
        let http = Arc::new(
            FakeHttp::default()
                .with_post(
                    r#"{"search":"Nothing","year":null}"#,
                    r#"{"data":{"Page":{"media":[]}}}"#,
                )
                .with_post_error(
                    r#"{"search":"Busy","year":2020}"#,
                    HttpError::Status(429, String::new()),
                ),
        );
        let r = resolver(http, TitleLanguage::Romaji);
        assert_eq!(r.resolve(&release("Frieren", None)).unwrap(), None);
        assert_eq!(r.resolve(&release("Nothing", Some(3))).unwrap(), None);
        let mut busy = release("Busy", Some(1));
        busy.year = Some(2020);
        assert!(r.resolve(&busy).unwrap_err().0.contains("busy"));
    }
}
