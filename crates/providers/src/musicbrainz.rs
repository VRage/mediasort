//! MusicBrainz (<https://musicbrainz.org>): free, no key. Completes music tags – album, year,
//! track number – from a recording search. MusicBrainz allows one request per second.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use mediasort_application::ports::{PortError, TrackResolver};
use mediasort_domain::Track;
use serde::Deserialize;
use serde::de::DeserializeOwned;

use crate::cache::ResponseCache;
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
    #[serde(default)]
    title: String,
    #[serde(default, rename = "primary-type")]
    primary_type: Option<String>,
    #[serde(default, rename = "secondary-types")]
    secondary_types: Vec<String>,
}

/// `/release?query=…`: releases of an album.
#[derive(Debug, Deserialize)]
struct ReleasePage {
    #[serde(default)]
    releases: Vec<FoundRelease>,
}

#[derive(Debug, Deserialize)]
struct FoundRelease {
    id: String,
    #[serde(default)]
    score: u32,
    #[serde(default)]
    title: String,
    #[serde(default)]
    status: Option<String>,
    #[serde(default, rename = "track-count")]
    track_count: Option<u32>,
    #[serde(default, rename = "release-group")]
    group: Option<ReleaseGroup>,
}

/// `/release/{id}?inc=recordings`: the track list, disc by disc.
#[derive(Debug, Deserialize)]
struct TrackList {
    #[serde(default)]
    title: String,
    #[serde(default)]
    date: Option<String>,
    #[serde(default)]
    media: Vec<ListedMedium>,
}

#[derive(Debug, Deserialize)]
struct ListedMedium {
    #[serde(default)]
    position: Option<u32>,
    #[serde(default)]
    tracks: Vec<ListedTrack>,
}

#[derive(Debug, Deserialize)]
struct ListedTrack {
    #[serde(default)]
    number: String,
    #[serde(default)]
    position: Option<u32>,
    #[serde(default)]
    title: String,
}

/// An album's discs: (disc, [(track number, normalized title)]).
#[derive(Debug)]
struct AlbumDiscs {
    title: String,
    year: Option<i32>,
    discs: Vec<(u32, Vec<(u32, String)>)>,
    /// Title words per (disc, track number).
    words: HashMap<(u32, u32), Vec<String>>,
}

impl AlbumDiscs {
    /// The disc with track `number` titled `title`; by title when several discs have the number.
    fn disc_of(&self, number: u32, title: &str) -> Option<u32> {
        let wanted = normalize(title);
        let with_number: Vec<(u32, &str)> = self
            .discs
            .iter()
            .filter_map(|(disc, tracks)| {
                tracks
                    .iter()
                    .find(|(n, _)| *n == number)
                    .map(|(_, t)| (*disc, t.as_str()))
            })
            .collect();
        let only = |list: Vec<u32>| (list.len() == 1).then(|| list[0]);
        // Last resort: the disc whose title is (almost) all in ours ("(feat. X)" added in tags).
        let by_words = || {
            let ours = words(title);
            let mut scored: Vec<(f32, u32)> = with_number
                .iter()
                .filter_map(|(disc, _)| {
                    let theirs = self.words.get(&(*disc, number))?;
                    let common = theirs.iter().filter(|w| ours.contains(w)).count();
                    Some((common as f32 / theirs.len().max(1) as f32, *disc))
                })
                .collect();
            scored.sort_by(|a, b| b.0.total_cmp(&a.0));
            match scored.as_slice() {
                [(best, disc), rest @ ..]
                    if *best >= 0.75 && rest.first().is_none_or(|r| r.0 < *best) =>
                {
                    Some(*disc)
                }
                _ => None,
            }
        };
        only(
            with_number
                .iter()
                .filter(|(_, t)| *t == wanted)
                .map(|(d, _)| *d)
                .collect(),
        )
        .or_else(|| {
            only(
                with_number
                    .iter()
                    .filter(|(_, t)| !t.is_empty() && (t.contains(&wanted) || wanted.contains(*t)))
                    .map(|(d, _)| *d)
                    .collect(),
            )
        })
        .or_else(by_words)
    }

    /// Disc and number of the track titled `title` (when the tags have no track number).
    fn find_title(&self, title: &str) -> Option<(u32, u32)> {
        let wanted = normalize(title);
        let exact: Vec<(u32, u32)> = self
            .discs
            .iter()
            .flat_map(|(disc, tracks)| {
                tracks
                    .iter()
                    .filter(|(_, t)| *t == wanted)
                    .map(move |(n, _)| (*disc, *n))
            })
            .collect();
        if exact.len() == 1 {
            return Some(exact[0]);
        }
        if !exact.is_empty() {
            return None;
        }
        let ours = words(title);
        let mut scored: Vec<(f32, (u32, u32))> = self
            .words
            .iter()
            .map(|(place, theirs)| {
                let common = theirs.iter().filter(|w| ours.contains(w)).count();
                (common as f32 / theirs.len().max(1) as f32, *place)
            })
            .collect();
        scored.sort_by(|a, b| b.0.total_cmp(&a.0));
        match scored.as_slice() {
            [(best, place), rest @ ..]
                if *best >= 0.75 && rest.first().is_none_or(|r| r.0 < *best) =>
            {
                Some(*place)
            }
            _ => None,
        }
    }
}

/// Lower-case words (letters and digits).
fn words(text: &str) -> Vec<String> {
    text.split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .map(str::to_lowercase)
        .collect()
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
type Rank = (bool, bool, bool, bool, bool, bool, bool, bool, String);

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
    /// Discs per album (artist|album|track total).
    albums: Mutex<HashMap<String, Option<Arc<AlbumDiscs>>>>,
    /// One lookup at a time, so parallel files of one title share it.
    fetching: Mutex<()>,
    /// Answers kept from earlier runs.
    stored: Option<Arc<dyn ResponseCache>>,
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
            albums: Mutex::new(HashMap::new()),
            fetching: Mutex::new(()),
            stored: None,
        }
    }

    /// Keeps answers in `cache`, so a second preview of the same files asks nothing.
    pub fn with_cache(mut self, cache: Arc<dyn ResponseCache>) -> Self {
        self.stored = Some(cache);
        self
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

    /// One request (throttled); "busy" answers are retried three times, waiting longer each time
    /// (2, 4 and 8 intervals). `None` for 404.
    fn get<T: DeserializeOwned>(
        &self,
        path: &str,
        params: &[(&str, &str)],
    ) -> Result<Option<T>, PortError> {
        let url = format!("{}{path}", self.base_url);
        let key = std::iter::once(path.to_string())
            .chain(params.iter().map(|(k, v)| format!("{k}={v}")))
            .collect::<Vec<_>>()
            .join("&");
        if let Some(body) = self.stored.as_ref().and_then(|c| c.load(&key)) {
            if let Ok(value) = serde_json::from_str(&body) {
                return Ok(Some(value));
            }
        }
        let mut answer = Err(HttpError::Status(503, String::new()));
        for attempt in 0..4u32 {
            if attempt > 0 {
                std::thread::sleep(self.interval * (1 << attempt));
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
            Ok(body) => {
                let value = serde_json::from_str(&body)
                    .map_err(|e| PortError(format!("unexpected MusicBrainz answer: {e}")))?;
                if let Some(cache) = &self.stored {
                    cache.store(&key, &body);
                }
                Ok(Some(value))
            }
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

    /// The discs of the album the tags name: the release with that title (and track count),
    /// then its track list. Two requests per album.
    fn album_discs(&self, wanted: &Track) -> Result<Option<Arc<AlbumDiscs>>, PortError> {
        let artist = wanted.main_artist().unwrap_or_default().trim();
        let album = wanted.album.as_deref().unwrap_or_default().trim();
        let key = format!(
            "{}|{}|{:?}",
            normalize(artist),
            normalize(album),
            wanted.track_total
        );
        if let Some(hit) = self.albums.lock().expect("cache lock").get(&key) {
            return Ok(hit.clone());
        }
        let query = format!("release:{} AND artist:{}", quoted(album), quoted(artist));
        let params = [("query", query.as_str()), ("fmt", "json"), ("limit", "25")];
        let releases = self
            .get::<ReleasePage>("/release", &params)?
            .map(|p| p.releases)
            .unwrap_or_default();
        let want_album = normalize(album);
        // Same title; then the same number of tracks as the tags say, then official.
        let best = releases
            .iter()
            .filter(|r| r.score >= MIN_SCORE && normalize(&r.title) == want_album)
            .min_by_key(|r| {
                (
                    wanted.track_total.is_some() && r.track_count != wanted.track_total,
                    r.status.as_deref() != Some("Official"),
                )
            });
        let found = match best {
            Some(release) => {
                // The year the album first came out, not that of this edition.
                let original = release
                    .group
                    .as_ref()
                    .map(|g| g.id.as_str())
                    .filter(|g| !g.is_empty())
                    .and_then(|g| self.first_year(g));
                self.get::<TrackList>(
                    &format!("/release/{}", release.id),
                    &[("inc", "recordings"), ("fmt", "json")],
                )?
                .map(|list| {
                    let mut title_words = HashMap::new();
                    for (i, m) in list.media.iter().enumerate() {
                        let disc = m.position.unwrap_or(i as u32 + 1);
                        for t in &m.tracks {
                            if let Some(n) = t.number.trim().parse().ok().or(t.position) {
                                title_words.insert((disc, n), words(&t.title));
                            }
                        }
                    }
                    Arc::new(AlbumDiscs {
                        words: title_words,
                        title: list.title,
                        year: original.or(year_of(list.date.as_deref())),
                        discs: list
                            .media
                            .iter()
                            .enumerate()
                            .map(|(i, m)| {
                                let disc = m.position.unwrap_or(i as u32 + 1);
                                let tracks = m
                                    .tracks
                                    .iter()
                                    .filter_map(|t| {
                                        let n = t.number.trim().parse().ok().or(t.position)?;
                                        Some((n, normalize(&t.title)))
                                    })
                                    .collect();
                                (disc, tracks)
                            })
                            .collect(),
                    })
                })
            }
            None => None,
        };
        self.albums
            .lock()
            .expect("cache lock")
            .insert(key, found.clone());
        Ok(found)
    }

    fn lookup(&self, wanted: &Track) -> Result<Option<Track>, PortError> {
        // A known album: its track list says disc, number and year – two or three requests
        // per album instead of several per track.
        if wanted.album.is_some() {
            if let Some(album) = self.album_discs(wanted)? {
                let title = wanted.title.as_deref().unwrap_or_default();
                let place = match wanted.track {
                    Some(number) => album.disc_of(number, title).map(|disc| (disc, number)),
                    None => album.find_title(title),
                };
                if let Some((disc, number)) = place {
                    return Ok(Some(Track {
                        album: Some(album.title.clone()),
                        track: Some(number),
                        disc: Some(disc),
                        disc_total: Some(album.discs.len() as u32),
                        year: album.year,
                        ..Default::default()
                    }));
                }
            }
        }
        let artist = wanted.main_artist().unwrap_or_default().trim();
        let title = wanted.title.as_deref().unwrap_or_default().trim();
        let mut best = self.best(&self.search(artist, title, true)?, wanted, None);
        // Nothing on a studio album, or not on the album the tags name: look everywhere.
        if best.as_ref().is_none_or(|(rank, _, _)| rank.0) {
            best = self.best(&self.search(artist, title, false)?, wanted, best);
        }
        Ok(best.map(|(rank, mut track, group)| {
            // A disc number of another release than the tags name would be wrong.
            if rank.0 && wanted.album.is_some() {
                track.disc = None;
                track.disc_total = None;
            }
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
                let track = medium.track.first();
                let number = track.and_then(|t| t.number.trim().parse::<u32>().ok().or(t.position));
                // Lower is better: the album from the tags, by the artist, official, an album,
                // no compilation or live, a real track number (not the vinyl side "A3"), named
                // like the album (not "Untitled" or a deluxe title), a known date, the earliest.
                let rank = (
                    want_album
                        .as_ref()
                        .is_some_and(|a| *a != normalize(&release.title)),
                    !release_artist.is_empty()
                        && !normalize(&release_artist).contains(&want_artist),
                    release.status.as_deref() != Some("Official"),
                    group.and_then(|g| g.primary_type.as_deref()) != Some("Album"),
                    group.is_some_and(|g| !g.secondary_types.is_empty()),
                    number.is_none(),
                    group.is_some_and(|g| {
                        !g.title.is_empty() && normalize(&g.title) != normalize(&release.title)
                    }),
                    date.is_none(),
                    date.clone().unwrap_or_default(),
                );
                if best.as_ref().is_some_and(|(r, _, _)| *r <= rank) {
                    continue;
                }
                let found = Track {
                    artist: Some(credited.clone()),
                    album_artist: Some(if release_artist.is_empty() {
                        credited.clone()
                    } else {
                        release_artist
                    }),
                    album: Some(release.title.clone()).filter(|t| !t.trim().is_empty()),
                    title: Some(recording.title.clone()),
                    track: number,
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
            "{}|{}|{}|{:?}|{:?}",
            normalize(track.main_artist().unwrap_or_default()),
            normalize(track.title.as_deref().unwrap_or_default()),
            normalize(track.album.as_deref().unwrap_or_default()),
            track.track,
            track.disc
        );
        if let Some(hit) = self.cache.lock().expect("cache lock").get(&key) {
            return Ok(hit.clone());
        }
        let _fetching = self.fetching.lock().expect("fetch lock");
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
    fn prefers_real_track_numbers_and_the_album_title_over_vinyl_and_untitled_releases() {
        let answer = r#"{"recordings":[
            {"score":100,"title":"Zeig dich","artist-credit":[{"name":"Rammstein","joinphrase":""}],
             "releases":[
               {"title":"Untitled","status":"Official","date":"2019-05-17",
                "release-group":{"id":"g","title":"[Rammstein]","primary-type":"Album"},
                "media":[{"position":1,"track-count":11,"track":[{"number":"A3"}]}]},
               {"title":"Rammstein","status":"Official","date":"2019-05-17",
                "release-group":{"id":"g","title":"[Rammstein]","primary-type":"Album"},
                "media":[{"position":1,"track-count":11,"track":[{"number":"3","position":3}]}]}
             ]}]}"#;
        let http = Arc::new(
            FakeHttp::default()
                .with(&query("Zeig dich", "Rammstein", true), answer)
                .with(
                    "/release-group/g?fmt=json",
                    r#"{"first-release-date":"2019-05-17"}"#,
                ),
        );
        let t = resolver(http)
            .resolve_track(&Track {
                artist: Some("Rammstein".into()),
                title: Some("Zeig dich".into()),
                ..Default::default()
            })
            .unwrap()
            .unwrap();
        assert_eq!((t.album.as_deref(), t.track), (Some("Rammstein"), Some(3)));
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
        assert_eq!(
            http.requests().len(),
            4,
            "the album search found nothing, the recording search did; then cached"
        );
    }

    #[derive(Default)]
    struct MemoryCache(Mutex<HashMap<String, String>>);

    impl ResponseCache for MemoryCache {
        fn load(&self, key: &str) -> Option<String> {
            self.0.lock().unwrap().get(key).cloned()
        }
        fn store(&self, key: &str, body: &str) {
            self.0.lock().unwrap().insert(key.into(), body.into());
        }
    }

    #[test]
    fn answers_are_kept_for_the_next_run() {
        let http = Arc::new(
            FakeHttp::default()
                .with(&query("Bohemian Rhapsody", "Queen", true), ANSWER)
                .with(
                    "/release-group/g-opera?fmt=json",
                    r#"{"first-release-date":"1975-11-21"}"#,
                ),
        );
        let cache = Arc::new(MemoryCache::default());
        let first = resolver(http.clone()).with_cache(cache.clone());
        let found = first.resolve_track(&song(None)).unwrap();
        assert_eq!(http.requests().len(), 2);
        // A new resolver (the next preview) with the same cache: same answer, no request.
        let second = resolver(http.clone()).with_cache(cache.clone());
        assert_eq!(second.resolve_track(&song(None)).unwrap(), found);
        assert_eq!(http.requests().len(), 2, "answered from the cache");
        assert!(cache.load("/release-group/g-opera&fmt=json").is_some());
    }

    #[test]
    fn other_artists_or_titles_are_no_match_and_errors_are_reported() {
        let http = Arc::new(FakeHttp::default().with_error(
            &query("x \"y\"", "Queen", true),
            HttpError::Status(503, String::new()),
        ));
        let r = resolver(http.clone());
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
        assert_eq!(http.requests().len(), 4, "busy: asked again three times");
        assert_eq!(r.resolve_track(&Track::default()).unwrap(), None);
    }

    #[test]
    fn missing_disc_numbers_come_from_the_album_track_list() {
        let releases = r#"{"releases":[
            {"id":"vinyl","score":100,"title":"Meteora (20th anniversary edition)","status":"Official","track-count":176},
            {"id":"digital","score":100,"title":"Meteora (20th Anniversary Edition)","status":"Official","track-count":89},
            {"id":"other","score":100,"title":"Meteora","status":"Official","track-count":13}]}"#;
        let tracks = r#"{"title":"Meteora (20th Anniversary Edition)","date":"2023-04-07","media":[
            {"position":1,"tracks":[{"number":"1","title":"Foreword"},{"number":"2","title":"Don’t Stay"}]},
            {"position":2,"tracks":[{"number":"1","title":"Don’t Stay (live in Texas)"},{"number":"2","title":"Foreword"}]},
            {"position":3,"tracks":[{"number":"1","title":"Lost"},{"number":"2","title":"One Step Closer (live Projekt Revolution 2004)"}]}]}"#;
        let http = Arc::new(
            FakeHttp::default()
                .with(
                    r#"/release?query=release:"Meteora 20th Anniversary Edition" AND artist:"Linkin Park"&fmt=json&limit=25"#,
                    releases,
                )
                .with("/release/digital?inc=recordings&fmt=json", tracks),
        );
        let r = resolver(http.clone());
        let disc = |n: u32, title: &str| {
            let track = Track {
                artist: Some("Linkin Park".into()),
                album: Some("Meteora 20th Anniversary Edition".into()),
                title: Some(title.into()),
                track: Some(n),
                track_total: Some(89),
                ..Default::default()
            };
            r.resolve_track(&track)
                .unwrap()
                .map(|t| (t.disc, t.disc_total))
        };
        assert_eq!(disc(1, "Foreword"), Some((Some(1), Some(3))));
        assert_eq!(
            disc(1, "Don't Stay  (Live In Texas)"),
            Some((Some(2), Some(3)))
        );
        assert_eq!(disc(1, "Lost"), Some((Some(3), Some(3))));
        assert_eq!(
            disc(2, "Foreword"),
            Some((Some(2), Some(3))),
            "number and title"
        );
        let no_number = Track {
            artist: Some("Linkin Park".into()),
            album: Some("Meteora 20th Anniversary Edition".into()),
            title: Some("Lost".into()),
            track_total: Some(89),
            ..Default::default()
        };
        let found = r.resolve_track(&no_number).unwrap().unwrap();
        assert_eq!(
            (found.disc, found.track, found.year),
            (Some(3), Some(1), Some(2023))
        );
        assert_eq!(
            disc(
                2,
                "One Step Closer (feat. Jonathan Davis) (Live Projekt Revolution 2004)"
            ),
            Some((Some(3), Some(3))),
            "the words of the listed title"
        );
        assert_eq!(
            http.requests()
                .iter()
                .filter(|q| q.starts_with("/release"))
                .count(),
            2,
            "one search and one track list per album"
        );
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
