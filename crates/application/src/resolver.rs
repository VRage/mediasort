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

/// Asks a second database (TVDB) when the first one (TMDb) does not know the series or has no
/// episode under these numbers – common for specials and anime numbered differently.
pub struct Fallback {
    first: Arc<dyn EpisodeResolver>,
    second: Arc<dyn EpisodeResolver>,
}

impl Fallback {
    pub fn new(first: Arc<dyn EpisodeResolver>, second: Arc<dyn EpisodeResolver>) -> Self {
        Self { first, second }
    }
}

impl EpisodeResolver for Fallback {
    fn resolve(&self, release: &ReleaseInfo) -> Result<Option<Episode>, PortError> {
        let first = self.first.resolve(release);
        if let Ok(Some(episode)) = &first
            && episode.title.is_some()
        {
            return first;
        }
        match self.second.resolve(release) {
            Ok(Some(mut found)) if found.title.is_some() => {
                // Ids the first database knew stay (picking a match uses its ids).
                if let Ok(Some(known)) = &first {
                    let ids = &mut found.series.ids;
                    ids.tmdb = ids.tmdb.or(known.series.ids.tmdb);
                    ids.imdb = ids.imdb.clone().or(known.series.ids.imdb.clone());
                }
                Ok(Some(found))
            }
            // Neither has the episode: the first answer (series without title) is still better.
            Ok(other) => match first {
                Ok(Some(episode)) => Ok(Some(episode)),
                Ok(None) => Ok(other),
                Err(e) => Err(e),
            },
            Err(e) => match first {
                Ok(Some(episode)) => Ok(Some(episode)),
                Ok(None) => Err(e),
                Err(first) => Err(first),
            },
        }
    }

    /// Picked matches are ids of the first database.
    fn resolve_series(&self, id: u64, release: &ReleaseInfo) -> Result<Option<Episode>, PortError> {
        self.first.resolve_series(id, release)
    }

    fn series_candidates(
        &self,
        query: &str,
        year: Option<i32>,
    ) -> Result<Vec<Candidate>, PortError> {
        self.first.series_candidates(query, year)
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

    /// Answers from a table: title → (episode title, tmdb id); "down" fails.
    struct Db(&'static [(&'static str, Option<&'static str>, Option<u64>)]);

    impl EpisodeResolver for Db {
        fn resolve(&self, release: &ReleaseInfo) -> Result<Option<Episode>, PortError> {
            if release.title == "down" || self.0.iter().any(|(t, ..)| *t == "*down*") {
                return Err(PortError("timeout".into()));
            }
            let Some((_, title, tmdb)) = self.0.iter().find(|(t, ..)| *t == release.title) else {
                return Ok(None);
            };
            let mut episode = ParsedNameResolver.resolve(release)?.unwrap();
            episode.title = title.map(String::from);
            episode.series.ids.tmdb = *tmdb;
            Ok(Some(episode))
        }
    }

    /// Episode title and TMDb id.
    type Answer = (Option<String>, Option<u64>);

    fn ask(first: Db, second: Db, title: &str) -> Result<Option<Answer>, PortError> {
        let release = ReleaseInfo {
            title: title.into(),
            season: Some(0),
            episodes: vec![3],
            ..Default::default()
        };
        Fallback::new(Arc::new(first), Arc::new(second))
            .resolve(&release)
            .map(|e| e.map(|e| (e.title, e.series.ids.tmdb)))
    }

    #[test]
    fn the_second_database_fills_in_missing_series_and_episodes() {
        let tmdb = || Db(&[("Dark", Some("Lies"), Some(1)), ("Special", None, Some(2))]);
        let tvdb = || {
            Db(&[
                ("Special", Some("Making of"), None),
                ("Only Tvdb", Some("Pilot"), None),
            ])
        };
        // Known to the first: the second is not asked for a different answer.
        assert_eq!(
            ask(tmdb(), tvdb(), "Dark").unwrap(),
            Some((Some("Lies".into()), Some(1)))
        );
        // Episode missing in the first: title from the second, TMDb id kept.
        assert_eq!(
            ask(tmdb(), tvdb(), "Special").unwrap(),
            Some((Some("Making of".into()), Some(2)))
        );
        assert_eq!(
            ask(tmdb(), tvdb(), "Only Tvdb").unwrap(),
            Some((Some("Pilot".into()), None))
        );
        assert_eq!(ask(tmdb(), tvdb(), "Nobody").unwrap(), None);
    }

    #[test]
    fn failures_fall_back_to_what_is_known() {
        let tmdb = || Db(&[("Special", None, Some(2))]);
        // The second fails: the series without episode title from the first.
        assert_eq!(
            ask(tmdb(), Db(&[("*down*", None, None)]), "Special").unwrap(),
            Some((None, Some(2)))
        );
        // The first fails, the second knows it.
        assert_eq!(
            ask(
                Db(&[("*down*", None, None)]),
                Db(&[("Special", Some("X"), None)]),
                "Special"
            )
            .unwrap(),
            Some((Some("X".into()), None))
        );
        // Both fail: the first error.
        assert!(ask(Db(&[]), Db(&[]), "down").is_err());
    }
}
