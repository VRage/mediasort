//! OMDb: adds the IMDb rating to series and movie details (for NFO files). Free key from
//! <https://www.omdbapi.com/apikey.aspx>, 1000 requests a day.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use mediasort_application::ports::{MediaDetails, MetadataProvider, PortError};
use serde::Deserialize;

use crate::http::{HttpClient, HttpError};

pub const API_URL: &str = "https://www.omdbapi.com";

#[derive(Debug, Deserialize)]
struct Answer {
    #[serde(rename = "Response", default)]
    response: String,
    #[serde(rename = "Error", default)]
    error: Option<String>,
    #[serde(rename = "imdbRating", default)]
    rating: Option<String>,
    #[serde(rename = "imdbVotes", default)]
    votes: Option<String>,
}

type Rating = Option<(f32, Option<u64>)>;

/// [`MetadataProvider`] that asks `inner` (TMDb) and adds the IMDb rating from OMDb.
pub struct OmdbRatings {
    inner: Arc<dyn MetadataProvider>,
    http: Arc<dyn HttpClient>,
    key: String,
    ratings: Mutex<HashMap<String, Rating>>,
}

impl OmdbRatings {
    pub fn new(inner: Arc<dyn MetadataProvider>, http: Arc<dyn HttpClient>, key: &str) -> Self {
        Self {
            inner,
            http,
            key: key.trim().to_string(),
            ratings: Mutex::new(HashMap::new()),
        }
    }

    /// Rating and votes of an IMDb id. A wrong key is an error; a used-up daily limit or a
    /// network problem only means no rating.
    fn rating(&self, imdb: &str) -> Result<Rating, PortError> {
        if let Some(hit) = self.ratings.lock().expect("cache lock").get(imdb) {
            return Ok(*hit);
        }
        let body = match self.http.get(
            &format!("{API_URL}/"),
            &[("i", imdb), ("apikey", &self.key)],
            &[],
        ) {
            Ok(body) => body,
            Err(HttpError::Status(401, body)) => {
                let message = serde_json::from_str::<Answer>(&body)
                    .ok()
                    .and_then(|a| a.error)
                    .unwrap_or_else(|| "Invalid API key!".into());
                return Err(PortError(format!("OMDb: {message}")));
            }
            Err(_) => return Ok(None),
        };
        let answer: Answer = serde_json::from_str(&body)
            .map_err(|e| PortError(format!("OMDb: unexpected answer: {e}")))?;
        if answer.response != "True" {
            let error = answer.error.unwrap_or_default();
            if error.to_lowercase().contains("api key") {
                return Err(PortError(format!("OMDb: {error}")));
            }
            return Ok(None);
        }
        let rating = answer
            .rating
            .and_then(|r| r.parse::<f32>().ok())
            .filter(|r| *r > 0.0)
            .map(|r| {
                let votes = answer
                    .votes
                    .and_then(|v| v.replace(',', "").parse::<u64>().ok());
                (r, votes)
            });
        self.ratings
            .lock()
            .expect("cache lock")
            .insert(imdb.to_string(), rating);
        Ok(rating)
    }

    fn rated(&self, details: Option<MediaDetails>) -> Result<Option<MediaDetails>, PortError> {
        let Some(mut details) = details else {
            return Ok(None);
        };
        if let Some(imdb) = details.ids.imdb.clone().filter(|i| i.starts_with("tt")) {
            if let Some((rating, votes)) = self.rating(&imdb)? {
                details.imdb_rating = Some(rating);
                details.imdb_votes = votes;
            }
        }
        Ok(Some(details))
    }
}

impl MetadataProvider for OmdbRatings {
    fn series_details(&self, id: u64) -> Result<Option<MediaDetails>, PortError> {
        let details = self.inner.series_details(id)?;
        self.rated(details)
    }

    fn movie_details(&self, id: u64) -> Result<Option<MediaDetails>, PortError> {
        let details = self.inner.movie_details(id)?;
        self.rated(details)
    }

    fn download(&self, url: &str) -> Result<Vec<u8>, PortError> {
        self.inner.download(url)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::FakeHttp;
    use mediasort_domain::ExternalIds;

    /// TMDb stand-in: movie 603 has an IMDb id, 1 has none.
    struct Tmdb;

    impl MetadataProvider for Tmdb {
        fn series_details(&self, _: u64) -> Result<Option<MediaDetails>, PortError> {
            Ok(None)
        }
        fn movie_details(&self, id: u64) -> Result<Option<MediaDetails>, PortError> {
            Ok(Some(MediaDetails {
                title: format!("Movie {id}"),
                rating: Some(8.2),
                ids: ExternalIds {
                    tmdb: Some(id),
                    imdb: (id == 603).then(|| "tt0133093".into()),
                    ..Default::default()
                },
                ..Default::default()
            }))
        }
        fn download(&self, url: &str) -> Result<Vec<u8>, PortError> {
            Ok(url.as_bytes().to_vec())
        }
    }

    const MATRIX: &str = "/?i=tt0133093&apikey=k";

    fn omdb(http: FakeHttp) -> (OmdbRatings, Arc<FakeHttp>) {
        let http = Arc::new(http);
        (OmdbRatings::new(Arc::new(Tmdb), http.clone(), " k "), http)
    }

    #[test]
    fn adds_the_imdb_rating_once_per_title() {
        let (omdb, http) = omdb(FakeHttp::default().with(
            MATRIX,
            r#"{"Title":"The Matrix","imdbRating":"8.7","imdbVotes":"2,123,456","Response":"True"}"#,
        ));
        let d = omdb.movie_details(603).unwrap().unwrap();
        assert_eq!(d.imdb_rating, Some(8.7));
        assert_eq!(d.imdb_votes, Some(2_123_456));
        assert_eq!(d.rating, Some(8.2), "TMDb rating stays");
        omdb.movie_details(603).unwrap();
        assert_eq!(http.requests(), vec![MATRIX.to_string()], "cached");
        // Without an IMDb id OMDb is not asked.
        assert_eq!(omdb.movie_details(1).unwrap().unwrap().imdb_rating, None);
        assert_eq!(omdb.download("x").unwrap(), b"x");
    }

    #[test]
    fn missing_ratings_and_limits_give_no_rating_but_a_wrong_key_is_an_error() {
        let (na, _) = omdb(FakeHttp::default().with(
            MATRIX,
            r#"{"imdbRating":"N/A","imdbVotes":"N/A","Response":"True"}"#,
        ));
        assert_eq!(na.movie_details(603).unwrap().unwrap().imdb_rating, None);

        let (limit, _) = omdb(FakeHttp::default().with(
            MATRIX,
            r#"{"Response":"False","Error":"Request limit reached!"}"#,
        ));
        assert_eq!(limit.movie_details(603).unwrap().unwrap().imdb_rating, None);

        let (down, _) =
            omdb(FakeHttp::default().with_error(MATRIX, HttpError::Transport("dns".into())));
        assert_eq!(down.movie_details(603).unwrap().unwrap().imdb_rating, None);

        let (wrong, _) = omdb(FakeHttp::default().with_error(
            MATRIX,
            HttpError::Status(
                401,
                r#"{"Response":"False","Error":"Invalid API key!"}"#.into(),
            ),
        ));
        assert_eq!(
            wrong.movie_details(603).unwrap_err().0,
            "OMDb: Invalid API key!"
        );
    }
}
