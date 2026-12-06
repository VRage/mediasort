//! TMDb movie lookup: `/search/movie` and `/movie/{id}`.

use std::collections::HashMap;
use std::sync::Mutex;

use mediasort_application::ports::{Candidate, MovieResolver, PortError};
use mediasort_domain::{ExternalIds, Language, Movie, ReleaseInfo};
use serde::Deserialize;

use crate::tmdb::{TmdbClient, language_tag, year_of};

#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct MovieSearchResult {
    pub id: u64,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub original_title: String,
    #[serde(default)]
    pub release_date: Option<String>,
    #[serde(default)]
    pub overview: String,
}

#[derive(Debug, Deserialize)]
struct SearchPage {
    #[serde(default)]
    results: Vec<MovieSearchResult>,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct Collection {
    #[serde(default)]
    pub name: String,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct MovieDetails {
    pub id: u64,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub original_title: String,
    #[serde(default)]
    pub overview: String,
    #[serde(default)]
    pub poster_path: Option<String>,
    #[serde(default)]
    pub backdrop_path: Option<String>,
    #[serde(default)]
    pub vote_average: Option<f32>,
    #[serde(default)]
    pub genres: Vec<crate::tmdb::Genre>,
    #[serde(default)]
    pub release_date: Option<String>,
    #[serde(default)]
    pub imdb_id: Option<String>,
    #[serde(default)]
    pub belongs_to_collection: Option<Collection>,
}

impl TmdbClient {
    pub fn search_movie(
        &self,
        query: &str,
        year: Option<i32>,
        language: Language,
    ) -> Result<Vec<MovieSearchResult>, PortError> {
        let tag = language_tag(language);
        let year = year.map(|y| y.to_string());
        let mut params = vec![("query", query), ("language", tag.as_str())];
        if let Some(y) = &year {
            params.push(("year", y.as_str()));
        }
        Ok(self
            .get::<SearchPage>("/search/movie", &params)?
            .map(|p| p.results)
            .unwrap_or_default())
    }

    pub fn movie_details(
        &self,
        id: u64,
        language: Language,
    ) -> Result<Option<MovieDetails>, PortError> {
        let tag = language_tag(language);
        self.get(&format!("/movie/{id}"), &[("language", tag.as_str())])
    }
}

type MovieCache = HashMap<(String, Option<i32>), Option<Movie>>;

/// [`MovieResolver`] backed by TMDb: name, year, ids, collection and translations
/// for `{localize.<lang>.n}`. Results are cached per (title, year) – CD1/CD2 and subtitles
/// of the same movie need one lookup.
pub struct TmdbMovieResolver {
    client: TmdbClient,
    language: Language,
    localize: Vec<Language>,
    cache: Mutex<MovieCache>,
    by_id: Mutex<HashMap<u64, Option<Movie>>>,
    /// One lookup at a time, so parallel files of one title share it.
    fetching: Mutex<()>,
}

impl TmdbMovieResolver {
    pub fn new(client: TmdbClient, language: Language, localize: Vec<Language>) -> Self {
        let localize = localize.into_iter().filter(|l| *l != language).collect();
        Self {
            client,
            language,
            localize,
            cache: Mutex::new(HashMap::new()),
            by_id: Mutex::new(HashMap::new()),
            fetching: Mutex::new(()),
        }
    }

    fn search(&self, title: &str, year: Option<i32>) -> Result<Vec<MovieSearchResult>, PortError> {
        let results = self.client.search_movie(title, year, self.language)?;
        if results.is_empty() && year.is_some() {
            // Release years in file names are sometimes off by one; try without.
            return self.client.search_movie(title, None, self.language);
        }
        Ok(results)
    }

    fn lookup(&self, title: &str, year: Option<i32>) -> Result<Option<Movie>, PortError> {
        let results = self.search(title, year)?;
        let wanted = title.to_lowercase();
        let year_matches =
            |r: &&MovieSearchResult| year.is_none() || year_of(r.release_date.as_deref()) == year;
        let name_matches = |r: &&MovieSearchResult| {
            r.title.to_lowercase() == wanted || r.original_title.to_lowercase() == wanted
        };
        let Some(best) = results
            .iter()
            .find(|r| name_matches(r) && year_matches(r))
            .or_else(|| results.iter().find(year_matches))
            .or(results.first())
        else {
            return Ok(None);
        };
        self.load(best.id, Some(best))
    }

    /// Loads the movie with this id; `hint` is its search result, if any.
    fn load(&self, id: u64, hint: Option<&MovieSearchResult>) -> Result<Option<Movie>, PortError> {
        let Some(details) = self.client.movie_details(id, self.language)? else {
            return Ok(None);
        };

        let name = if details.title.trim().is_empty() {
            hint.map(|h| h.title.trim()).unwrap_or_default()
        } else {
            details.title.trim()
        };
        let mut movie = Movie::new(name);
        movie.year = year_of(details.release_date.as_deref())
            .or(hint.and_then(|h| year_of(h.release_date.as_deref())));
        movie.released = details
            .release_date
            .clone()
            .or(hint.and_then(|h| h.release_date.clone()))
            .filter(|d| !d.trim().is_empty());
        movie.ids = ExternalIds {
            tmdb: Some(details.id),
            imdb: details.imdb_id.filter(|i| !i.is_empty()),
            ..Default::default()
        };
        movie.collection = details
            .belongs_to_collection
            .map(|c| c.name)
            .filter(|n| !n.trim().is_empty());
        for &language in &self.localize {
            if let Some(localized) = self.client.movie_details(details.id, language)? {
                let title = localized.title.trim();
                if !title.is_empty() {
                    movie = movie.with_localized_name(language, title);
                }
            }
        }
        Ok(Some(movie))
    }
}

impl MovieResolver for TmdbMovieResolver {
    fn resolve_movie(&self, release: &ReleaseInfo) -> Result<Option<Movie>, PortError> {
        if !release.is_movie() {
            return Ok(None);
        }
        let title = release.title.trim();
        let key = (title.to_lowercase(), release.year);
        if let Some(hit) = self.cache.lock().expect("cache lock").get(&key) {
            return Ok(hit.clone());
        }
        let _fetching = self.fetching.lock().expect("fetch lock");
        if let Some(hit) = self.cache.lock().expect("cache lock").get(&key) {
            return Ok(hit.clone());
        }
        let found = self.lookup(title, release.year)?;
        self.cache
            .lock()
            .expect("cache lock")
            .insert(key, found.clone());
        Ok(found)
    }

    fn resolve_movie_id(
        &self,
        id: u64,
        _release: &ReleaseInfo,
    ) -> Result<Option<Movie>, PortError> {
        if let Some(hit) = self.by_id.lock().expect("cache lock").get(&id) {
            return Ok(hit.clone());
        }
        let _fetching = self.fetching.lock().expect("fetch lock");
        if let Some(hit) = self.by_id.lock().expect("cache lock").get(&id) {
            return Ok(hit.clone());
        }
        let found = self.load(id, None)?;
        self.by_id
            .lock()
            .expect("cache lock")
            .insert(id, found.clone());
        Ok(found)
    }

    fn movie_candidates(
        &self,
        query: &str,
        year: Option<i32>,
    ) -> Result<Vec<Candidate>, PortError> {
        Ok(self
            .search(query.trim(), year)?
            .into_iter()
            .map(|r| Candidate {
                id: r.id,
                year: year_of(r.release_date.as_deref()),
                title: r.title,
                original_title: r.original_title,
                overview: r.overview,
            })
            .collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::http::HttpError;
    use crate::testing::FakeHttp;
    use std::sync::Arc;

    fn lang(code: &str) -> Language {
        Language::find(code).unwrap()
    }

    const SEARCH_MATRIX: &str = r#"{"results":[
        {"id":604,"title":"The Matrix Reloaded","original_title":"The Matrix Reloaded","release_date":"2003-05-15"},
        {"id":603,"title":"The Matrix","original_title":"The Matrix","release_date":"1999-03-30"}]}"#;
    const MATRIX_EN: &str = r#"{"id":603,"title":"The Matrix","release_date":"1999-03-30","imdb_id":"tt0133093",
        "belongs_to_collection":{"id":2344,"name":"The Matrix Collection"}}"#;
    const MATRIX_DE: &str =
        r#"{"id":603,"title":"Matrix","release_date":"1999-03-30","imdb_id":"tt0133093"}"#;

    fn matrix_http() -> FakeHttp {
        FakeHttp::default()
            .with(
                "/search/movie?query=The Matrix&language=en-US&year=1999",
                SEARCH_MATRIX,
            )
            .with("/movie/603?language=en-US", MATRIX_EN)
            .with("/movie/603?language=de-DE", MATRIX_DE)
    }

    fn resolver(http: Arc<FakeHttp>) -> TmdbMovieResolver {
        TmdbMovieResolver::new(TmdbClient::new(http, "k"), lang("en"), vec![lang("de")])
    }

    fn release(title: &str, year: Option<i32>) -> ReleaseInfo {
        ReleaseInfo {
            title: title.into(),
            year,
            video_format: Some("1080p".into()),
            ..Default::default()
        }
    }

    #[test]
    fn a_picked_movie_is_loaded_by_id_and_candidates_are_listed() {
        let http = Arc::new(matrix_http());
        let r = resolver(http.clone());
        let m = r
            .resolve_movie_id(603, &release("Matrix Wrong Name", Some(2020)))
            .unwrap()
            .unwrap();
        assert_eq!(m.name_year(), "The Matrix (1999)");
        assert_eq!(m.collection.as_deref(), Some("The Matrix Collection"));
        assert_eq!(m.released.as_deref(), Some("1999-03-30"));
        assert!(!http.requests().iter().any(|q| q.starts_with("/search")));

        let found = r.movie_candidates("The Matrix", Some(1999)).unwrap();
        assert_eq!(
            found.iter().map(|c| (c.id, c.year)).collect::<Vec<_>>(),
            vec![(604, Some(2003)), (603, Some(1999))]
        );
    }

    #[test]
    fn resolves_movie_with_ids_collection_and_translation() {
        let http = Arc::new(matrix_http());
        let r = resolver(http.clone());
        let m = r
            .resolve_movie(&release("The Matrix", Some(1999)))
            .unwrap()
            .unwrap();
        assert_eq!(m.name_year(), "The Matrix (1999)");
        assert_eq!(m.localized_name(lang("de")), "Matrix");
        assert_eq!(m.ids.tmdb, Some(603));
        assert_eq!(m.ids.imdb.as_deref(), Some("tt0133093"));
        assert_eq!(m.collection.as_deref(), Some("The Matrix Collection"));

        // Cached: the second file of the same movie needs no requests.
        let before = http.requests().len();
        r.resolve_movie(&release("the matrix", Some(1999))).unwrap();
        assert_eq!(http.requests().len(), before);
        assert!(!http.requests().iter().any(|q| q.starts_with("/movie/604")));
    }

    #[test]
    fn retries_without_year_and_prefers_matching_year() {
        let search = r#"{"results":[
            {"id":1,"title":"Dune","original_title":"Dune","release_date":"1984-12-14"},
            {"id":2,"title":"Dune","original_title":"Dune","release_date":"2021-09-15"}]}"#;
        let http = Arc::new(
            FakeHttp::default()
                .with("/search/movie?query=Dune&language=en-US&year=2021", search)
                .with(
                    "/movie/2?language=en-US",
                    r#"{"id":2,"title":"Dune","release_date":"2021-09-15"}"#,
                )
                .with("/search/movie?query=Dune&language=en-US", search)
                .with(
                    "/movie/1?language=en-US",
                    r#"{"id":1,"title":"Dune","release_date":"1984-12-14"}"#,
                ),
        );
        let r = resolver(http.clone());
        assert_eq!(
            r.resolve_movie(&release("Dune", Some(2021)))
                .unwrap()
                .unwrap()
                .year,
            Some(2021)
        );
        // 2020 finds nothing with year → retry without, first result wins.
        let m = r
            .resolve_movie(&release("Dune", Some(2020)))
            .unwrap()
            .unwrap();
        assert_eq!(m.ids.tmdb, Some(1));
        assert!(m.collection.is_none());
        assert_eq!(
            m.localized_name(lang("de")),
            "Dune",
            "no translation → original name"
        );
    }

    #[test]
    fn unknown_or_non_movies_give_none() {
        let http = Arc::new(FakeHttp::default().with(
            "/search/movie?query=Nope&language=en-US",
            r#"{"results":[]}"#,
        ));
        let r = resolver(http.clone());
        assert_eq!(r.resolve_movie(&release("Nope", None)).unwrap(), None);
        let plain = ReleaseInfo {
            title: "holiday".into(),
            ..Default::default()
        };
        assert_eq!(r.resolve_movie(&plain).unwrap(), None);
        assert_eq!(http.requests().len(), 1);
    }

    #[test]
    fn errors_are_reported() {
        let http = Arc::new(FakeHttp::default().with_error(
            "/search/movie?query=The Matrix&language=en-US&year=1999",
            HttpError::Status(401, String::new()),
        ));
        let err = resolver(http)
            .resolve_movie(&release("The Matrix", Some(1999)))
            .unwrap_err();
        assert!(err.0.contains("rejected the API key"), "{err}");
    }
}
