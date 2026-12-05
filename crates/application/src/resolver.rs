//! Offline resolver: trusts the parsed file name (no episode titles, no translations, no ids).

use std::sync::Arc;

use mediasort_domain::{Episode, Movie, ReleaseInfo, SeriesInfo};

use crate::ports::{Candidate, EpisodeResolver, MovieResolver, PortError};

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

/// Looks anime-style names (`[Group] Show - 12`: an absolute number, no season) up in an anime
/// database first, everything else – and anime it does not know – in the general one.
pub struct AnimeFirst {
    anime: Arc<dyn EpisodeResolver>,
    general: Arc<dyn EpisodeResolver>,
}

impl AnimeFirst {
    pub fn new(anime: Arc<dyn EpisodeResolver>, general: Arc<dyn EpisodeResolver>) -> Self {
        Self { anime, general }
    }

    pub fn is_anime_name(release: &ReleaseInfo) -> bool {
        release.season.is_none() && release.absolute.is_some()
    }
}

impl EpisodeResolver for AnimeFirst {
    fn resolve(&self, release: &ReleaseInfo) -> Result<Option<Episode>, PortError> {
        if !Self::is_anime_name(release) {
            return self.general.resolve(release);
        }
        match self.anime.resolve(release) {
            Ok(Some(episode)) => Ok(Some(episode)),
            Ok(None) => self.general.resolve(release),
            // The anime database failed: the general one may still know it.
            Err(e) => match self.general.resolve(release) {
                Ok(Some(episode)) => Ok(Some(episode)),
                _ => Err(e),
            },
        }
    }

    /// Picked matches are ids of the general database.
    fn resolve_series(&self, id: u64, release: &ReleaseInfo) -> Result<Option<Episode>, PortError> {
        self.general.resolve_series(id, release)
    }

    fn series_candidates(
        &self,
        query: &str,
        year: Option<i32>,
    ) -> Result<Vec<Candidate>, PortError> {
        self.general.series_candidates(query, year)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Answers with a fixed series name, or fails.
    struct Named(&'static str, bool);

    impl EpisodeResolver for Named {
        fn resolve(&self, release: &ReleaseInfo) -> Result<Option<Episode>, PortError> {
            if self.1 {
                return Err(PortError(format!("{} down", self.0)));
            }
            let mut episode = ParsedNameResolver.resolve(release)?;
            if let Some(e) = &mut episode {
                e.series.name = self.0.into();
            }
            Ok(episode.filter(|_| release.title != "unknown"))
        }
    }

    #[test]
    fn anime_names_go_to_the_anime_database_first() {
        let anime = |release: ReleaseInfo, anilist: Named, tmdb: Named| {
            AnimeFirst::new(Arc::new(anilist), Arc::new(tmdb))
                .resolve(&release)
                .map(|e| e.map(|e| e.series.name))
        };
        let fansub = ReleaseInfo {
            title: "Frieren".into(),
            absolute: Some(12),
            ..Default::default()
        };
        let regular = ReleaseInfo {
            title: "Dark".into(),
            season: Some(1),
            episodes: vec![2],
            ..Default::default()
        };
        let unknown = ReleaseInfo {
            title: "unknown".into(),
            ..fansub.clone()
        };
        let al = || Named("AniList", false);
        let tmdb = || Named("TMDb", false);
        assert_eq!(
            anime(fansub.clone(), al(), tmdb()).unwrap().as_deref(),
            Some("AniList")
        );
        assert_eq!(
            anime(regular, al(), tmdb()).unwrap().as_deref(),
            Some("TMDb")
        );
        assert_eq!(
            anime(fansub.clone(), Named("AniList", true), tmdb())
                .unwrap()
                .as_deref(),
            Some("TMDb"),
            "AniList down: TMDb"
        );
        assert_eq!(anime(unknown.clone(), al(), tmdb()).unwrap(), None);
        assert_eq!(
            anime(unknown, Named("AniList", true), tmdb())
                .unwrap_err()
                .0,
            "AniList down"
        );
    }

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
