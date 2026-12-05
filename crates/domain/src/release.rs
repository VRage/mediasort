//! What a file name tells about its content (before any database lookup).

use crate::{HdrFormat, Language};

/// Information parsed from a release / file name such as `Show.S01E02.1080p.WEB.x264-GRP.mkv`.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct ReleaseInfo {
    /// Cleaned title (series or movie name).
    pub title: String,
    pub year: Option<i32>,
    pub season: Option<u32>,
    /// One or more episode numbers (multi-episode files: `S01E01E02`).
    pub episodes: Vec<u32>,
    /// Absolute episode number (anime: `Show - 12`).
    pub absolute: Option<u32>,
    /// Part index (`CD1`, `Part 2`).
    pub part: Option<u32>,
    /// e.g. `1080p`
    pub video_format: Option<String>,
    /// e.g. `BluRay`, `WEB-DL`
    pub source: Option<String>,
    /// e.g. `x265`, `H.264`
    pub video_codec: Option<String>,
    /// e.g. `EAC3`
    pub audio_codec: Option<String>,
    pub hdr: Option<HdrFormat>,
    /// Release group.
    pub group: Option<String>,
    /// Languages named in the release (`German`, `English`).
    pub languages: Vec<Language>,
}

impl ReleaseInfo {
    /// True if the name identifies an episode (season + episode, or absolute number).
    pub fn is_episode(&self) -> bool {
        (self.season.is_some() && !self.episodes.is_empty()) || self.absolute.is_some()
    }

    /// True if the name looks like a movie: no episode marker, a title, and a year or a release tag
    /// (resolution, source). Plain names like `holiday.mp4` are not movies.
    pub fn is_movie(&self) -> bool {
        !self.is_episode()
            && !self.title.trim().is_empty()
            && (self.year.is_some() || self.video_format.is_some() || self.source.is_some())
    }

    /// The first episode number.
    pub fn episode(&self) -> Option<u32> {
        self.episodes.first().copied()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn episode_detection() {
        let mut r = ReleaseInfo::default();
        assert!(!r.is_episode());
        r.season = Some(1);
        assert!(!r.is_episode());
        r.episodes = vec![2, 3];
        assert!(r.is_episode());
        assert_eq!(r.episode(), Some(2));

        let anime = ReleaseInfo {
            absolute: Some(12),
            ..Default::default()
        };
        assert!(anime.is_episode());
        assert_eq!(anime.episode(), None);
    }

    #[test]
    fn movie_detection() {
        let plain = ReleaseInfo {
            title: "holiday".into(),
            ..Default::default()
        };
        assert!(!plain.is_movie());
        let with_year = ReleaseInfo {
            title: "Inception".into(),
            year: Some(2010),
            ..Default::default()
        };
        assert!(with_year.is_movie());
        let with_tag = ReleaseInfo {
            title: "Inception".into(),
            video_format: Some("1080p".into()),
            ..Default::default()
        };
        assert!(with_tag.is_movie());
        let with_source = ReleaseInfo {
            title: "Inception".into(),
            source: Some("BluRay".into()),
            ..Default::default()
        };
        assert!(with_source.is_movie());
        let no_title = ReleaseInfo {
            year: Some(2010),
            ..Default::default()
        };
        assert!(!no_title.is_movie());
        let episode = ReleaseInfo {
            title: "Dark".into(),
            year: Some(2017),
            season: Some(1),
            episodes: vec![1],
            ..Default::default()
        };
        assert!(!episode.is_movie());
    }
}
