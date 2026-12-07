//! AcoustID: recognizes a recording by its fingerprint (artist, title and, when clear, the
//! album). MusicBrainz then fills in the rest. Needs a free application key from
//! <https://acoustid.org/new-application>; AcoustID allows three requests per second.

use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use mediasort_application::ports::{AudioIdentifier, Fingerprinter, PortError};
use mediasort_domain::Track;
use serde::Deserialize;

use crate::http::{HttpClient, HttpError};

pub const API_URL: &str = "https://api.acoustid.org/v2";

/// Results below this score are guesses, not matches.
const MIN_SCORE: f64 = 0.5;

#[derive(Debug, Deserialize)]
struct Answer {
    status: String,
    #[serde(default)]
    error: Option<ApiError>,
    #[serde(default)]
    results: Vec<Result>,
}

#[derive(Debug, Deserialize)]
struct ApiError {
    #[serde(default)]
    message: String,
}

#[derive(Debug, Deserialize)]
struct Result {
    #[serde(default)]
    score: f64,
    #[serde(default)]
    recordings: Vec<Recording>,
}

#[derive(Debug, Deserialize)]
struct Recording {
    #[serde(default)]
    title: Option<String>,
    /// Length in seconds.
    #[serde(default)]
    duration: Option<f64>,
    #[serde(default)]
    artists: Vec<Artist>,
    #[serde(default)]
    releasegroups: Vec<ReleaseGroup>,
}

#[derive(Debug, Deserialize)]
struct Artist {
    name: String,
    #[serde(default)]
    joinphrase: Option<String>,
}

#[derive(Debug, Deserialize)]
struct ReleaseGroup {
    #[serde(default)]
    title: String,
    #[serde(rename = "type", default)]
    kind: Option<String>,
    #[serde(default)]
    secondarytypes: Vec<String>,
}

impl Recording {
    /// `Queen & David Bowie`, as MusicBrainz credits it.
    fn artist(&self) -> Option<String> {
        let mut out = String::new();
        for (i, artist) in self.artists.iter().enumerate() {
            out.push_str(&artist.name);
            if i + 1 < self.artists.len() {
                out.push_str(artist.joinphrase.as_deref().unwrap_or(" & "));
            }
        }
        let out = out.trim().to_string();
        (!out.is_empty()).then_some(out)
    }

    /// The album, when exactly one studio album (no compilation, live …) has this recording –
    /// or, without a studio album, when it is on one album only (a live album).
    fn album(&self) -> Option<String> {
        let only = |groups: Vec<&ReleaseGroup>| {
            let first = groups.first()?;
            groups
                .iter()
                .all(|g| g.title.eq_ignore_ascii_case(&first.title))
                .then(|| first.title.clone())
        };
        let albums: Vec<&ReleaseGroup> = self
            .releasegroups
            .iter()
            .filter(|g| g.kind.as_deref() == Some("Album") && !g.title.is_empty())
            .collect();
        let studio: Vec<&ReleaseGroup> = albums
            .iter()
            .copied()
            .filter(|g| g.secondarytypes.is_empty())
            .collect();
        if studio.is_empty() {
            only(albums)
        } else {
            only(studio)
        }
    }
}

pub struct AcoustIdIdentifier {
    http: Arc<dyn HttpClient>,
    fingerprinter: Arc<dyn Fingerprinter>,
    key: String,
    interval: Duration,
    last: Mutex<Option<Instant>>,
}

impl AcoustIdIdentifier {
    pub fn new(
        http: Arc<dyn HttpClient>,
        fingerprinter: Arc<dyn Fingerprinter>,
        key: &str,
    ) -> Self {
        Self {
            http,
            fingerprinter,
            key: key.trim().to_string(),
            interval: Duration::from_millis(350),
            last: Mutex::new(None),
        }
    }

    /// Waits until the next request is allowed (three per second).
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
}

impl AudioIdentifier for AcoustIdIdentifier {
    fn identify(&self, path: &Path) -> std::result::Result<Option<Track>, PortError> {
        let print = self.fingerprinter.fingerprint(path)?;
        let duration = print.duration.to_string();
        self.throttle();
        let body = self
            .http
            .get(
                &format!("{API_URL}/lookup"),
                &[
                    ("meta", "recordings releasegroups compress"),
                    ("duration", &duration),
                    ("fingerprint", &print.value),
                    ("client", &self.key),
                ],
                &[],
            )
            .map_err(|e| match e {
                // AcoustID answers errors (bad key …) with 400 and a JSON message.
                HttpError::Status(_, body) => PortError(api_message(&body).unwrap_or(body)),
                other => PortError(other.to_string()),
            })?;
        let answer: Answer = serde_json::from_str(&body)
            .map_err(|e| PortError(format!("unexpected AcoustID answer: {e}")))?;
        if answer.status != "ok" {
            return Err(PortError(
                answer
                    .error
                    .map(|e| e.message)
                    .unwrap_or_else(|| answer.status.clone()),
            ));
        }
        // One fingerprint often stands for several recordings (album version, radio edit,
        // extended mix): the one as long as the file wins, then the best score.
        let length = f64::from(print.duration);
        let found = answer
            .results
            .iter()
            .filter(|r| r.score >= MIN_SCORE)
            .flat_map(|r| r.recordings.iter().map(move |rec| (r.score, rec)))
            .filter_map(|(score, recording)| {
                let title = recording.title.clone().filter(|t| !t.trim().is_empty())?;
                let off = recording.duration.map_or(f64::MAX, |d| (d - length).abs());
                let track = Track {
                    artist: Some(recording.artist()?),
                    title: Some(title),
                    album: recording.album(),
                    ..Default::default()
                };
                Some((off.round(), score, track))
            })
            .min_by(|(off_a, score_a, _), (off_b, score_b, _)| {
                off_a.total_cmp(off_b).then(score_b.total_cmp(score_a))
            })
            .map(|(_, _, track)| track);
        Ok(found)
    }
}

fn api_message(body: &str) -> Option<String> {
    let answer: Answer = serde_json::from_str(body).ok()?;
    answer.error.map(|e| format!("AcoustID: {}", e.message))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::FakeHttp;
    use mediasort_application::ports::Fingerprint;

    struct StubPrinter(std::result::Result<Fingerprint, PortError>);

    impl Fingerprinter for StubPrinter {
        fn fingerprint(&self, _: &Path) -> std::result::Result<Fingerprint, PortError> {
            self.0.clone()
        }
    }

    fn printer() -> Arc<StubPrinter> {
        Arc::new(StubPrinter(Ok(Fingerprint {
            duration: 355,
            value: "AQAAfp".into(),
        })))
    }

    const KEY: &str =
        "/lookup?meta=recordings releasegroups compress&duration=355&fingerprint=AQAAfp&client=k";

    fn identify(answer: &str) -> std::result::Result<Option<Track>, PortError> {
        let http = Arc::new(FakeHttp::default().with(KEY, answer));
        AcoustIdIdentifier::new(http, printer(), " k ").identify(Path::new("/in/track01.mp3"))
    }

    #[test]
    fn the_best_recording_gives_artist_title_and_the_studio_album() {
        let track = identify(
            r#"{"status":"ok","results":[
              {"id":"low","score":0.3,"recordings":[{"title":"Wrong","artists":[{"name":"X"}]}]},
              {"id":"a","score":0.97,"recordings":[
                {"id":"r1","title":"Under Pressure","artists":[
                  {"name":"Queen","joinphrase":" & "},{"name":"David Bowie"}],
                 "releasegroups":[
                  {"title":"Hot Space","type":"Album"},
                  {"title":"Greatest Hits II","type":"Album","secondarytypes":["Compilation"]},
                  {"title":"Under Pressure","type":"Single"}]}]}]}"#,
        )
        .unwrap()
        .unwrap();
        assert_eq!(track.artist.as_deref(), Some("Queen & David Bowie"));
        assert_eq!(track.title.as_deref(), Some("Under Pressure"));
        assert_eq!(track.album.as_deref(), Some("Hot Space"));
        assert!(track.is_identified());
    }

    #[test]
    fn the_recording_as_long_as_the_file_wins() {
        let track = identify(
            r#"{"status":"ok","results":[{"score":0.95,"recordings":[
                {"title":"Burning in the Skies (radio edit)","duration":241.16,"artists":[{"name":"Linkin Park"}]},
                {"title":"Burning in the Skies","duration":354.6,"artists":[{"name":"Linkin Park"}]},
                {"title":"No length","artists":[{"name":"Linkin Park"}]}]}]}"#,
        )
        .unwrap()
        .unwrap();
        assert_eq!(track.title.as_deref(), Some("Burning in the Skies"));
    }

    #[test]
    fn no_album_when_several_studio_albums_have_it_and_nothing_below_the_score() {
        let track = identify(
            r#"{"status":"ok","results":[{"score":0.9,"recordings":[
                {"title":"Song","artists":[{"name":"Band"}],"releasegroups":[
                  {"title":"First","type":"Album"},{"title":"Second","type":"Album"}]}]}]}"#,
        )
        .unwrap()
        .unwrap();
        assert_eq!(track.album, None);

        let live = identify(
            r#"{"status":"ok","results":[{"score":1.0,"recordings":[
                {"title":"Zeig dich","duration":355,"artists":[{"name":"Rammstein"}],"releasegroups":[
                  {"title":"Live in Mexico City","type":"Album","secondarytypes":["Live"]}]}]}]}"#,
        )
        .unwrap()
        .unwrap();
        assert_eq!(live.album.as_deref(), Some("Live in Mexico City"));

        let none = identify(
            r#"{"status":"ok","results":[{"score":0.2,"recordings":[{"title":"S","artists":[{"name":"B"}]}]}]}"#,
        )
        .unwrap();
        assert_eq!(none, None);
        // Results without recordings (fingerprint known, no MusicBrainz link).
        assert_eq!(
            identify(r#"{"status":"ok","results":[{"score":0.99}]}"#).unwrap(),
            None
        );
    }

    #[test]
    fn errors_are_reported() {
        let err = identify(r#"{"status":"error","error":{"code":4,"message":"invalid API key"}}"#)
            .unwrap_err();
        assert_eq!(err.0, "invalid API key");

        let http = Arc::new(FakeHttp::default().with_error(
            KEY,
            HttpError::Status(
                400,
                r#"{"status":"error","error":{"message":"invalid API key"}}"#.into(),
            ),
        ));
        let err = AcoustIdIdentifier::new(http, printer(), "k")
            .identify(Path::new("/in/a.mp3"))
            .unwrap_err();
        assert_eq!(err.0, "AcoustID: invalid API key");

        let broken = AcoustIdIdentifier::new(
            Arc::new(FakeHttp::default()),
            Arc::new(StubPrinter(Err(PortError("unsupported audio".into())))),
            "k",
        );
        assert_eq!(
            broken.identify(Path::new("/in/a.mp3")).unwrap_err().0,
            "unsupported audio"
        );
    }
}
