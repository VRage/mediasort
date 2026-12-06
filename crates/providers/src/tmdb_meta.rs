//! [`MetadataProvider`] on TMDb: plot, genres, rating, ids and pictures for NFO files and artwork.

use mediasort_application::ports::{MediaDetails, MetadataProvider, PortError};
use mediasort_domain::{ExternalIds, Language};

use crate::tmdb::{TmdbClient, year_of};

/// Pictures are fetched in full size from the TMDb image server.
pub const IMAGE_URL: &str = "https://image.tmdb.org/t/p/original";

pub struct TmdbMetadata {
    client: TmdbClient,
    language: Language,
}

impl TmdbMetadata {
    pub fn new(client: TmdbClient, language: Language) -> Self {
        Self { client, language }
    }

    /// English, used when a plot has no translation in the chosen language.
    fn english(&self) -> Option<Language> {
        Language::find("en").filter(|en| *en != self.language)
    }
}

fn image(path: Option<String>) -> Option<String> {
    path.filter(|p| !p.trim().is_empty())
        .map(|p| format!("{IMAGE_URL}{p}"))
}

fn names(genres: Vec<crate::tmdb::Genre>) -> Vec<String> {
    genres
        .into_iter()
        .map(|g| g.name)
        .filter(|n| !n.trim().is_empty())
        .collect()
}

impl MetadataProvider for TmdbMetadata {
    fn series_details(&self, id: u64) -> Result<Option<MediaDetails>, PortError> {
        let Some(tv) = self.client.tv_details(id, self.language)? else {
            return Ok(None);
        };
        let mut plot = tv.overview.trim().to_string();
        if let (true, Some(en)) = (plot.is_empty(), self.english()) {
            if let Some(english) = self.client.tv_details(id, en)? {
                plot = english.overview.trim().to_string();
            }
        }
        let ext = tv.external_ids.unwrap_or_default();
        Ok(Some(MediaDetails {
            title: tv.name,
            original_title: tv.original_name,
            year: year_of(tv.first_air_date.as_deref()),
            premiered: tv.first_air_date.filter(|d| !d.is_empty()),
            plot,
            genres: names(tv.genres),
            rating: tv.vote_average.filter(|r| *r > 0.0),
            ids: ExternalIds {
                tmdb: Some(tv.id),
                tvdb: ext.tvdb_id,
                imdb: ext.imdb_id.filter(|i| !i.is_empty()),
                anidb: None,
                ..Default::default()
            },
            poster: image(tv.poster_path),
            fanart: image(tv.backdrop_path),
            ..Default::default()
        }))
    }

    fn movie_details(&self, id: u64) -> Result<Option<MediaDetails>, PortError> {
        let Some(movie) = self.client.movie_details(id, self.language)? else {
            return Ok(None);
        };
        let mut plot = movie.overview.trim().to_string();
        if let (true, Some(en)) = (plot.is_empty(), self.english()) {
            if let Some(english) = self.client.movie_details(id, en)? {
                plot = english.overview.trim().to_string();
            }
        }
        Ok(Some(MediaDetails {
            title: movie.title,
            original_title: movie.original_title,
            year: year_of(movie.release_date.as_deref()),
            premiered: movie.release_date.filter(|d| !d.is_empty()),
            plot,
            genres: names(movie.genres),
            rating: movie.vote_average.filter(|r| *r > 0.0),
            ids: ExternalIds {
                tmdb: Some(movie.id),
                imdb: movie.imdb_id.filter(|i| !i.is_empty()),
                ..Default::default()
            },
            poster: image(movie.poster_path),
            fanart: image(movie.backdrop_path),
            ..Default::default()
        }))
    }

    fn download(&self, url: &str) -> Result<Vec<u8>, PortError> {
        self.client.download(url)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::FakeHttp;
    use std::sync::Arc;

    fn meta(http: Arc<FakeHttp>) -> TmdbMetadata {
        TmdbMetadata::new(TmdbClient::new(http, "k"), Language::find("de").unwrap())
    }

    #[test]
    fn series_details_with_english_plot_fallback_and_pictures() {
        let http = Arc::new(
            FakeHttp::default()
                .with(
                    "/tv/70523?language=de-DE&append_to_response=external_ids",
                    r#"{"id":70523,"name":"Dark","original_name":"Dark","overview":"",
                        "first_air_date":"2017-12-01","vote_average":8.4,
                        "genres":[{"id":18,"name":"Drama"}],"poster_path":"/p.jpg","backdrop_path":null,
                        "external_ids":{"imdb_id":"tt5753856","tvdb_id":334824}}"#,
                )
                .with(
                    "/tv/70523?language=en-US&append_to_response=external_ids",
                    r#"{"id":70523,"name":"Dark","overview":"A missing child."}"#,
                )
                .with_file("https://image.tmdb.org/t/p/original/p.jpg", b"JPEG"),
        );
        let m = meta(http.clone());
        let d = m.series_details(70523).unwrap().unwrap();
        assert_eq!(d.title, "Dark");
        assert_eq!(d.year, Some(2017));
        assert_eq!(d.premiered.as_deref(), Some("2017-12-01"));
        assert_eq!(d.plot, "A missing child.");
        assert_eq!(d.genres, vec!["Drama".to_string()]);
        assert_eq!(d.rating, Some(8.4));
        assert_eq!(d.ids.tvdb, Some(334824));
        assert_eq!(
            d.poster.as_deref(),
            Some("https://image.tmdb.org/t/p/original/p.jpg")
        );
        assert_eq!(d.fanart, None);
        assert_eq!(m.download(d.poster.as_deref().unwrap()).unwrap(), b"JPEG");
        assert!(
            m.download("https://image.tmdb.org/t/p/original/x.jpg")
                .is_err()
        );
        assert_eq!(m.series_details(1).unwrap(), None);
    }

    #[test]
    fn movie_details() {
        let http = Arc::new(FakeHttp::default().with(
            "/movie/603?language=de-DE",
            r#"{"id":603,"title":"Matrix","original_title":"The Matrix","overview":"Neo.",
                "release_date":"1999-03-30","imdb_id":"tt0133093","vote_average":0,
                "genres":[{"id":28,"name":"Action"}],"backdrop_path":"/b.jpg"}"#,
        ));
        let d = meta(http.clone()).movie_details(603).unwrap().unwrap();
        assert_eq!(
            (d.title.as_str(), d.original_title.as_str()),
            ("Matrix", "The Matrix")
        );
        assert_eq!(d.plot, "Neo.");
        assert_eq!(d.rating, None, "0 means no votes");
        assert_eq!(d.ids.imdb.as_deref(), Some("tt0133093"));
        assert_eq!(
            d.fanart.as_deref(),
            Some("https://image.tmdb.org/t/p/original/b.jpg")
        );
        assert_eq!(http.requests().len(), 1, "plot present: no English request");
    }
}
