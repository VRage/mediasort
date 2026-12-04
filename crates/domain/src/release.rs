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
}
