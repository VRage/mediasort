//! Offline resolver: trusts the parsed file name (no episode titles, no translations, no ids).

use mediasort_domain::{Episode, Movie, ReleaseInfo, SeriesInfo};

use crate::ports::{EpisodeResolver, MovieResolver, PortError};

#[derive(Debug, Clone, Copy, Default)]
pub struct ParsedNameResolver;

impl EpisodeResolver for ParsedNameResolver {
    fn resolve(&self, release: &ReleaseInfo) -> Result<Option<Episode>, PortError> {
        if !release.is_episode() || release.title.is_empty() {
            return Ok(None);
        }
        let mut series = SeriesInfo::new(release.title.clone());
        series.year = release.year;
        let mut episode = Episode::default();
        episode.series = series;
        episode.season = release.season;
        episode.episode = release.episode().or(release.absolute);
        episode.absolute = release.absolute;
        Ok(Some(episode))
    }
}

impl MovieResolver for ParsedNameResolver {
    fn resolve_movie(&self, release: &ReleaseInfo) -> Result<Option<Movie>, PortError> {
        if !release.is_movie() {
            return Ok(None);
        }
        let mut movie = Movie::new(release.title.trim());
        movie.year = release.year;
        Ok(Some(movie))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_movies_from_title_and_year() {
        let release = ReleaseInfo {
            title: "Inception".into(),
            year: Some(2010),
            ..Default::default()
        };
        let m = ParsedNameResolver.resolve_movie(&release).unwrap().unwrap();
        assert_eq!(m.name_year(), "Inception (2010)");
        let plain = ReleaseInfo {
            title: "holiday".into(),
            ..Default::default()
        };
        assert_eq!(ParsedNameResolver.resolve_movie(&plain).unwrap(), None);
    }

    #[test]
    fn resolves_season_episode() {
        let release = ReleaseInfo {
            title: "Dark".into(),
            year: Some(2017),
            season: Some(1),
            episodes: vec![2],
            ..Default::default()
        };
        let e = ParsedNameResolver.resolve(&release).unwrap().unwrap();
        assert_eq!(e.series.name, "Dark");
        assert_eq!(e.series.year, Some(2017));
        assert_eq!(e.s00e00().unwrap(), "S01E02");
        assert_eq!(e.title, None);
    }

    #[test]
    fn resolves_absolute_numbering() {
        let release = ReleaseInfo {
            title: "Frieren".into(),
            absolute: Some(12),
            ..Default::default()
        };
        let e = ParsedNameResolver.resolve(&release).unwrap().unwrap();
        assert_eq!(
            (e.season, e.episode, e.absolute),
            (None, Some(12), Some(12))
        );
    }

    #[test]
    fn no_episode_or_title_gives_none() {
        assert_eq!(
            ParsedNameResolver.resolve(&ReleaseInfo::default()).unwrap(),
            None
        );
        let untitled = ReleaseInfo {
            season: Some(1),
            episodes: vec![1],
            ..Default::default()
        };
        assert_eq!(ParsedNameResolver.resolve(&untitled).unwrap(), None);
    }
}
