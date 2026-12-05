use mediasort_domain::Track;
use mediasort_format::{Bindings, Value};

use super::text_value;

/// Music tags: `n artist albumArtist album t pi pn medium y genre type`.
///
/// `n` is the album artist (falling back to the track artist), so all tracks of a compilation
/// land in one folder; `artist` is the artist of the track itself.
#[derive(Debug, Clone)]
pub struct MusicSource {
    track: Track,
}

impl MusicSource {
    pub fn new(track: Track) -> Self {
        Self { track }
    }
}

impl Bindings for MusicSource {
    fn get(&self, name: &str) -> Option<Value> {
        let t = &self.track;
        let text = |v: &Option<String>| {
            v.as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(text_value)
        };
        match name {
            "n" => t.main_artist().map(|a| text_value(a.trim())),
            "artist" => text(&t.artist).or_else(|| text(&t.album_artist)),
            "albumArtist" => t.main_artist().map(|a| text_value(a.trim())),
            "album" => text(&t.album),
            "t" | "title" => text(&t.title),
            "pi" | "track" => t.track.map(Value::from),
            "pn" | "trackCount" => t.track_total.map(Value::from),
            "medium" | "disc" => t.disc.map(Value::from),
            "mediumCount" | "discCount" => t.disc_total.map(Value::from),
            "y" => t.year.map(Value::from),
            "genre" => text(&t.genre),
            "type" => Some(Value::from("Music")),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mediasort_format::{Format, MethodRegistry, RenderOptions};

    fn track() -> Track {
        Track {
            artist: Some("Freddie Mercury & Montserrat Caballé".into()),
            album_artist: Some("Queen".into()),
            album: Some("Greatest Hits III".into()),
            title: Some("Barcelona".into()),
            track: Some(7),
            track_total: Some(17),
            disc: Some(1),
            disc_total: Some(2),
            year: Some(1999),
            genre: Some("Rock".into()),
        }
    }

    #[test]
    fn bindings() {
        let s = MusicSource::new(track());
        assert_eq!(s.get("n").unwrap(), Value::from("Queen"));
        assert_eq!(s.get("albumArtist").unwrap(), Value::from("Queen"));
        assert_eq!(
            s.get("artist").unwrap(),
            Value::from("Freddie Mercury & Montserrat Caballé")
        );
        assert_eq!(s.get("album").unwrap(), Value::from("Greatest Hits III"));
        assert_eq!(s.get("t").unwrap(), Value::from("Barcelona"));
        assert_eq!(s.get("pi").unwrap(), Value::Int(7));
        assert_eq!(s.get("pn").unwrap(), Value::Int(17));
        assert_eq!(s.get("medium").unwrap(), Value::Int(1));
        assert_eq!(s.get("mediumCount").unwrap(), Value::Int(2));
        assert_eq!(s.get("y").unwrap(), Value::Int(1999));
        assert_eq!(s.get("genre").unwrap(), Value::from("Rock"));
        assert_eq!(s.get("type").unwrap(), Value::from("Music"));
        assert_eq!(s.get("s00e00"), None);
    }

    #[test]
    fn missing_and_blank_tags_are_none() {
        let s = MusicSource::new(Track {
            artist: Some("AC/DC".into()),
            album: Some("  ".into()),
            ..Default::default()
        });
        assert_eq!(s.get("n").unwrap(), Value::from("AC-DC"));
        assert_eq!(s.get("albumArtist").unwrap(), Value::from("AC-DC"));
        assert_eq!(s.get("album"), None);
        assert_eq!(s.get("t"), None);
        assert_eq!(s.get("pi"), None);
        assert_eq!(s.get("y"), None);
    }

    #[test]
    fn renders_a_music_format() {
        let format =
            Format::parse("/music/{n}/{album}{' ('+y+')'}/{pi.pad(2)+' - '}{artist} - {t}")
                .unwrap();
        let render = |track: Track| {
            format
                .render_with(
                    &MusicSource::new(track),
                    MethodRegistry::shared(),
                    &RenderOptions { separator: '/' },
                )
                .path
        };
        assert_eq!(
            render(track()),
            "/music/Queen/Greatest Hits III (1999)/07 - Freddie Mercury & Montserrat Caballé - Barcelona"
        );
        let mut bare = track();
        bare.track = None;
        bare.year = None;
        assert_eq!(
            render(bare),
            "/music/Queen/Greatest Hits III/Freddie Mercury & Montserrat Caballé - Barcelona"
        );
    }
}
