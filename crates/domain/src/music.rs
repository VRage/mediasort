//! Music: one audio track with the metadata of its tags (ID3, Vorbis comments, MP4 atoms …).

/// An audio track.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Track {
    pub artist: Option<String>,
    pub album_artist: Option<String>,
    pub album: Option<String>,
    pub title: Option<String>,
    /// Track number on the disc.
    pub track: Option<u32>,
    /// Number of tracks on the disc.
    pub track_total: Option<u32>,
    /// Disc (medium) number.
    pub disc: Option<u32>,
    pub disc_total: Option<u32>,
    pub year: Option<i32>,
    pub genre: Option<String>,
}

impl Track {
    /// The album artist, falling back to the track artist (FileBot `{n}` for music).
    pub fn main_artist(&self) -> Option<&str> {
        self.album_artist
            .as_deref()
            .or(self.artist.as_deref())
            .filter(|a| !a.trim().is_empty())
    }

    /// Enough to name the file: a title and an artist.
    pub fn is_identified(&self) -> bool {
        self.main_artist().is_some() && self.title.as_deref().is_some_and(|t| !t.trim().is_empty())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn main_artist_prefers_album_artist() {
        let mut t = Track {
            artist: Some("Queen feat. X".into()),
            album_artist: Some("Queen".into()),
            ..Default::default()
        };
        assert_eq!(t.main_artist(), Some("Queen"));
        t.album_artist = Some(" ".into());
        assert_eq!(t.main_artist(), None, "blank album artist is not used");
        t.album_artist = None;
        assert_eq!(t.main_artist(), Some("Queen feat. X"));
    }

    #[test]
    fn identified_needs_artist_and_title() {
        let mut t = Track {
            artist: Some("Queen".into()),
            ..Default::default()
        };
        assert!(!t.is_identified());
        t.title = Some("Bohemian Rhapsody".into());
        assert!(t.is_identified());
        t.artist = None;
        assert!(!t.is_identified());
    }
}
