//! MusicBrainz (<https://musicbrainz.org>): free, no key. Completes music tags – album, year,
//! track number – from a recording search. MusicBrainz allows one request per second.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use mediasort_application::ports::{PortError, TrackResolver};
use mediasort_domain::Track;
use serde::Deserialize;
use serde::de::DeserializeOwned;

use crate::http::{HttpClient, HttpError};

pub const API_URL: &str = "https://musicbrainz.org/ws/2";

/// Recordings below this search score are ignored.
const MIN_SCORE: u32 = 80;

#[derive(Debug, Deserialize)]
struct SearchPage {
    #[serde(default)]
    recordings: Vec<Recording>,
}

#[derive(Debug, Deserialize)]
struct Recording {
    #[serde(default)]
    score: u32,
    #[serde(default)]
    title: String,
    #[serde(default, rename = "artist-credit")]
    artist_credit: Vec<Credit>,
    #[serde(default)]
    releases: Vec<Release>,
}

#[derive(Debug, Deserialize)]
struct Credit {
    #[serde(default)]
    name: String,
    #[serde(default)]
    joinphrase: String,
}

#[derive(Debug, Deserialize)]
struct Release {
    #[serde(default)]
    title: String,
    #[serde(default)]
    status: Option<String>,
    #[serde(default)]
    date: Option<String>,
    #[serde(default, rename = "artist-credit")]
    artist_credit: Vec<Credit>,
    #[serde(default, rename = "release-group")]
    group: Option<ReleaseGroup>,
    #[serde(default)]
    media: Vec<Medium>,
}

#[derive(Debug, Deserialize)]
struct ReleaseGroup {
    #[serde(default)]
    id: String,
    #[serde(default, rename = "primary-type")]
    primary_type: Option<String>,
    #[serde(default, rename = "secondary-types")]
    secondary_types: Vec<String>,
}

/// `/release-group/{id}`: when the album first came out.
#[derive(Debug, Deserialize)]
struct GroupInfo {
    #[serde(default, rename = "first-release-date")]
    first_release_date: Option<String>,
}

#[derive(Debug, Deserialize)]
struct Medium {
    #[serde(default)]
    position: Option<u32>,
    #[serde(default, rename = "track-count")]
    track_count: Option<u32>,
    #[serde(default)]
    track: Vec<MediumTrack>,
}

#[derive(Debug, Deserialize)]
struct MediumTrack {
    #[serde(default)]
    number: String,
    #[serde(default)]
    position: Option<u32>,
}

/// How well a release fits (lower is better), see [`MusicBrainzResolver::lookup`].
type Rank = (bool, bool, bool, bool, bool, bool, String);

/// A release candidate: rank, the track on it, its release group id.
type Found = (Rank, Track, String);

fn credit(credits: &[Credit]) -> String {
    credits
        .iter()
        .map(|c| format!("{}{}", c.name, c.joinphrase))
        .collect::<String>()
        .trim()
        .to_string()
}

/// Lower case letters and digits only: "Don't Stop Me Now!" → "dontstopmenow".
fn normalize(text: &str) -> String {
    text.chars()
        .filter(|c| c.is_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect()
}

fn quoted(text: &str) -> String {
    format!("\"{}\"", text.replace('\\', "\\\\").replace('"', "\\\""))
}

fn year_of(date: Option<&str>) -> Option<i32> {
    date.and_then(|d| d.get(..4)).and_then(|y| y.parse().ok())
}

pub struct MusicBrainzResolver {
    http: Arc<dyn HttpClient>,
    base_url: String,
    interval: Duration,
    last: Mutex<Option<Instant>>,
    cache: Mutex<HashMap<String, Option<Track>>>,
    /// First release year per release group (album).
    years: Mutex<HashMap<String, Option<i32>>>,
}

impl MusicBrainzResolver {
    pub fn new(http: Arc<dyn HttpClient>) -> Self {
        Self {
            http,
            base_url: API_URL.to_string(),
            interval: Duration::from_millis(1100),
            last: Mutex::new(None),
            cache: Mutex::new(HashMap::new()),
            years: Mutex::new(HashMap::new()),
        }
    }

    /// Time between two requests (MusicBrainz allows one per second).
    pub fn with_interval(mut self, interval: Duration) -> Self {
        self.interval = interval;
        self
    }

    /// Waits until the next request is allowed.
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

    /// Recordings of `title` by `artist`; `albums_only`: on official studio albums
    /// (no compilations, live albums or soundtracks).
    fn search(
        &self,
        artist: &str,
        title: &str,
        albums_only: bool,
    ) -> Result<Vec<Recording>, PortError> {
        let mut query = format!("recording:{} AND artist:{}", quoted(title), quoted(artist));
        if albums_only {
            query.push_str(" AND status:official AND primarytype:album AND NOT secondarytype:*");
        }
        let params = [("query", query.as_str()), ("fmt", "json"), ("limit", "100")];
        Ok(self
            .get::<SearchPage>("/recording", &params)?
            .map(|p| p.recordings)
            .unwrap_or_default())
    }

    /// One request (throttled); "busy" answers are retried once. `None` for 404.
    fn get<T: DeserializeOwned>(
        &self,
        path: &str,
        params: &[(&str, &str)],
    ) -> Result<Option<T>, PortError> {
        let url = format!("{}{path}", self.base_url);
        let mut answer = Err(HttpError::Status(503, String::new()));
        for attempt in 0..2 {
            if attempt > 0 {
                std::thread::sleep(self.interval * 2);
            }
            self.throttle();
            answer = self
                .http
                .get(&url, params, &[("Accept", "application/json")]);
            if !matches!(answer, Err(HttpError::Status(503, _))) {
                break;
            }
        }
        match answer {
            Ok(body) => serde_json::from_str(&body)
                .map(Some)
                .map_err(|e| PortError(format!("unexpected MusicBrainz answer: {e}"))),
            Err(HttpError::Status(404, _)) => Ok(None),
            Err(HttpError::Status(503, _)) => Err(PortError(
                "MusicBrainz is busy (rate limit), try again later".into(),
            )),
            Err(HttpError::Status(code, _)) => Err(PortError(format!(
                "MusicBrainz request failed (HTTP {code})"
            ))),
            Err(HttpError::Transport(e)) => {
                Err(PortError(format!("MusicBrainz not reachable: {e}")))
            }
        }
    }

    /// The year an album first came out (a remaster's release date is not it).
    fn first_year(&self, group: &str) -> Option<i32> {
        if let Some(hit) = self.years.lock().expect("cache lock").get(group) {
            return *hit;
        }
        let year = self
            .get::<GroupInfo>(&format!("/release-group/{group}"), &[("fmt", "json")])
            .ok()
            .flatten()
            .and_then(|g| year_of(g.first_release_date.as_deref()));
        self.years
            .lock()
            .expect("cache lock")
            .insert(group.to_string(), year);
        year
    }

    fn lookup(&self, wanted: &Track) -> Result<Option<Track>, PortError> {
        let artist = wanted.main_artist().unwrap_or_default().trim();
        let title = wanted.title.as_deref().unwrap_or_default().trim();
        let mut best = self.best(&self.search(artist, title, true)?, wanted, None);
        // Nothing on a studio album, or not on the album the tags name: look everywhere.
        if best.as_ref().is_none_or(|(rank, _, _)| rank.0) {
            best = self.best(&self.search(artist, title, false)?, wanted, best);
        }
        Ok(best.map(|(_, mut track, group)| {
            if let Some(year) = Some(group)
                .filter(|g| !g.is_empty())
                .and_then(|g| self.first_year(&g))
            {
                track.year = Some(year);
            }
            track
        }))
    }

    /// The best fitting release among `recordings` (or `best`, if that fits better).
    fn best(
        &self,
        recordings: &[Recording],
        wanted: &Track,
        mut best: Option<Found>,
    ) -> Option<Found> {
        let want_artist = normalize(wanted.main_artist().unwrap_or_default());
        let want_title = normalize(wanted.title.as_deref().unwrap_or_default());
        let want_album = wanted.album.as_deref().map(normalize);
        for recording in recordings {
            let credited = credit(&recording.artist_credit);
            if recording.score < MIN_SCORE
                || normalize(&recording.title) != want_title
                || !normalize(&credited).contains(&want_artist)
            {
                continue;
            }
            for release in &recording.releases {
                let Some(medium) = release.media.first() else {
                    continue;
                };
                let group = release.group.as_ref();
                let date = release.date.clone().filter(|d| !d.is_empty());
                let release_artist = credit(&release.artist_credit);
                // Lower is better: the album from the tags, by the artist, official, an album,
                // no compilation or live, a known date, the earliest.
                let rank = (
                    want_album
                        .as_ref()
                        .is_some_and(|a| *a != normalize(&release.title)),
                    !release_artist.is_empty()
                        && !normalize(&release_artist).contains(&want_artist),
                    release.status.as_deref() != Some("Official"),
                    group.and_then(|g| g.primary_type.as_deref()) != Some("Album"),
                    group.is_some_and(|g| !g.secondary_types.is_empty()),
                    date.is_none(),
                    date.clone().unwrap_or_default(),
                );
                if best.as_ref().is_some_and(|(r, _, _)| *r <= rank) {
                    continue;
                }
                let track = medium.track.first();
                let found = Track {
                    artist: Some(credited.clone()),
                    album_artist: Some(if release_artist.is_empty() {
                        credited.clone()
                    } else {
                        release_artist
                    }),
                    album: Some(release.title.clone()).filter(|t| !t.trim().is_empty()),
                    title: Some(recording.title.clone()),
                    track: track.and_then(|t| t.number.trim().parse().ok().or(t.position)),
                    track_total: medium.track_count,
                    disc: medium.position,
                    disc_total: None,
                    year: year_of(date.as_deref()),
                    genre: None,
                };
                let group_id = group.map(|g| g.id.clone()).unwrap_or_default();
                best = Some((rank, found, group_id));
            }
        }
        best
    }
}

impl TrackResolver for MusicBrainzResolver {
    fn resolve_track(&self, track: &Track) -> Result<Option<Track>, PortError> {
        if !track.is_identified() {
            return Ok(None);
        }
        let key = format!(
            "{}|{}|{}",
            normalize(track.main_artist().unwrap_or_default()),
            normalize(track.title.as_deref().unwrap_or_default()),
            normalize(track.album.as_deref().unwrap_or_default())
        );
        if let Some(hit) = self.cache.lock().expect("cache lock").get(&key) {
            return Ok(hit.clone());
        }
        let found = self.lookup(track)?;
        self.cache
            .lock()
            .expect("cache lock")
            .insert(key, found.clone());
        Ok(found)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::FakeHttp;

    const ALBUMS: &str = " AND status:official AND primarytype:album AND NOT secondarytype:*";

    fn query(title: &str, artist: &str, albums_only: bool) -> String {
        let filter = if albums_only { ALBUMS } else { "" };
        format!(
            "/recording?query=recording:{title:?} AND artist:{artist:?}{filter}&fmt=json&limit=100"
        )
    }
    const ANSWER: &str = r#"{"recordings":[
        {"score":100,"title":"Bohemian Rhapsody","artist-credit":[{"name":"Queen","joinphrase":""}],
         "releases":[
           {"title":"Hits of the 70s","status":"Official","date":"1970",
            "artist-credit":[{"name":"Various Artists","joinphrase":""}],
            "release-group":{"primary-type":"Album"},
            "media":[{"position":2,"track-count":20,"track":[{"number":"7","position":7}]}]},
           {"title":"Greatest Hits","status":"Official","date":"1981-10-26",
            "release-group":{"primary-type":"Album","secondary-types":["Compilation"]},
            "media":[{"position":1,"track-count":17,"track":[{"number":"1","position":1}]}]},
           {"title":"A Night at the Opera","status":"Official","date":"2011-03-14",
            "release-group":{"id":"g-opera","primary-type":"Album"},
            "media":[{"position":1,"track-count":12,"track":[{"number":"11","position":11}]}]},
           {"title":"A Night at the Opera","status":"Bootleg","date":"1974",
            "release-group":{"primary-type":"Album"},
            "media":[{"position":1,"track-count":12,"track":[{"number":"11","position":11}]}]}
         ]},
        {"score":95,"title":"Bohemian Rhapsody","artist-credit":[{"name":"Pentatonix","joinphrase":""}],
         "releases":[{"title":"PTX","status":"Official","date":"1970","release-group":{"primary-type":"Album"},
            "media":[{"position":1,"track-count":5,"track":[{"number":"1"}]}]}]}
    ]}"#;

    fn resolver(http: Arc<FakeHttp>) -> MusicBrainzResolver {
        MusicBrainzResolver::new(http).with_interval(Duration::ZERO)
    }

    fn song(album: Option<&str>) -> Track {
        Track {
            artist: Some("Queen".into()),
            title: Some("Bohemian Rhapsody".into()),
            album: album.map(Into::into),
            ..Default::default()
        }
    }

    #[test]
    fn picks_the_original_official_album_of_the_artist() {
        let http = Arc::new(
            FakeHttp::default()
                .with(&query("Bohemian Rhapsody", "Queen", true), ANSWER)
                .with(&query("Bohemian Rhapsody", "Queen", false), ANSWER)
                .with(
                    "/release-group/g-opera?fmt=json",
                    r#"{"first-release-date":"1975-11-21"}"#,
                ),
        );
        let r = resolver(http.clone());
        let t = r.resolve_track(&song(None)).unwrap().unwrap();
        assert_eq!(t.album.as_deref(), Some("A Night at the Opera"));
        assert_eq!(t.year, Some(1975));
        assert_eq!(
            (t.track, t.track_total, t.disc),
            (Some(11), Some(12), Some(1))
        );
        assert_eq!(t.album_artist.as_deref(), Some("Queen"));
        assert_eq!(
            http.requests().len(),
            2,
            "found on a studio album; the year comes from its release group"
        );

        // The album from the tags wins over the original album; repeated questions are cached.
        let t = r
            .resolve_track(&song(Some("greatest hits")))
            .unwrap()
            .unwrap();
        assert_eq!(
            (t.album.as_deref(), t.track),
            (Some("Greatest Hits"), Some(1))
        );
        r.resolve_track(&song(Some("Greatest Hits!"))).unwrap();
        assert_eq!(t.year, Some(1981), "no release group id: the release date");
        assert_eq!(http.requests().len(), 3, "the answer had it; then cached");
    }

    #[test]
    fn other_artists_or_titles_are_no_match_and_errors_are_reported() {
        let http = Arc::new(FakeHttp::default().with_error(
            &query("x \"y\"", "Queen", true),
            HttpError::Status(503, String::new()),
        ));
        let r = resolver(http);
        let mut other = song(None);
        other.artist = Some("ABBA".into());
        other.title = Some("Bohemian Rhapsody".into());
        let http2 = Arc::new(
            FakeHttp::default()
                .with(&query("Bohemian Rhapsody", "ABBA", true), ANSWER)
                .with(&query("Bohemian Rhapsody", "ABBA", false), ANSWER),
        );
        assert_eq!(resolver(http2).resolve_track(&other).unwrap(), None);
        let mut quoted = song(None);
        quoted.title = Some("x \"y\"".into());
        let err = r.resolve_track(&quoted).unwrap_err();
        assert!(err.0.contains("busy"), "{err}");
        assert_eq!(r.resolve_track(&Track::default()).unwrap(), None);
    }

    /// Talks to the real MusicBrainz: `cargo test -p mediasort-providers -- --ignored`.
    #[test]
    #[ignore]
    fn live_lookup() {
        let r = MusicBrainzResolver::new(Arc::new(crate::http::UreqHttpClient::new()));
        let t = r.resolve_track(&song(None)).unwrap().expect("found");
        assert_eq!(t.album_artist.as_deref(), Some("Queen"));
        assert_eq!(t.album.as_deref(), Some("A Night at the Opera"), "{t:?}");
        assert_eq!(t.year, Some(1975), "{t:?}");
        assert_eq!(t.track, Some(11), "{t:?}");
    }

    #[test]
    fn requests_are_spaced() {
        let http = Arc::new(FakeHttp::default());
        let r = MusicBrainzResolver::new(http).with_interval(Duration::from_millis(150));
        let start = Instant::now();
        for title in ["a", "b", "c"] {
            let mut t = song(None);
            t.title = Some(title.into());
            let _ = r.resolve_track(&t);
        }
        assert!(start.elapsed() >= Duration::from_millis(300));
    }
}
