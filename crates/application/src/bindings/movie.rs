use mediasort_domain::{Language, Movie};
use mediasort_format::{Bindings, Object, Record, Value};

use super::text_value;

/// Movie metadata: `n y ny type id tmdbid imdbid primaryTitle collection localize`.
#[derive(Debug, Clone)]
pub struct MovieSource {
    movie: Movie,
}

impl MovieSource {
    pub fn new(movie: Movie) -> Self {
        Self { movie }
    }
}

impl Bindings for MovieSource {
    fn get(&self, name: &str) -> Option<Value> {
        let m = &self.movie;
        match name {
            "n" | "primaryTitle" => Some(text_value(&m.name)),
            "y" => m.year.map(Value::from),
            "ny" => Some(text_value(&m.name_year())),
            "type" => Some(Value::from("Movie")),
            "id" => m
                .ids
                .tmdb
                .map(Value::from)
                .or_else(|| m.ids.imdb.clone().map(Value::from)),
            "tmdbid" => m.ids.tmdb.map(Value::from),
            "imdbid" => m.ids.imdb.clone().map(Value::from),
            "collection" => m.collection.as_deref().map(text_value),
            "d" | "released" => m.released.clone().map(Value::from),
            "localize" => Some(Value::object(Localize { movie: m.clone() })),
            _ => None,
        }
    }
}

/// `localize.<language>.<n|y>` – movie name in another language.
#[derive(Debug, Clone)]
struct Localize {
    movie: Movie,
}

impl Object for Localize {
    fn property(&self, name: &str) -> Option<Value> {
        let language = Language::find(name)?;
        let record = Record::new()
            .with("n", text_value(self.movie.localized_name(language)))
            .with_opt("y", self.movie.year);
        Some(Value::object(record))
    }

    fn display(&self) -> String {
        "localize".to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mediasort_domain::ExternalIds;
    use mediasort_format::{Format, MethodRegistry, RenderOptions};

    fn de() -> Language {
        Language::find("de").unwrap()
    }

    fn movie() -> Movie {
        let mut m = Movie::new("The Matrix")
            .with_year(1999)
            .with_localized_name(de(), "Matrix");
        m.ids = ExternalIds {
            tmdb: Some(603),
            imdb: Some("tt0133093".into()),
            ..Default::default()
        };
        m.collection = Some("The Matrix Collection".into());
        m.released = Some("1999-03-30".into());
        m
    }

    #[test]
    fn bindings() {
        let s = MovieSource::new(movie());
        assert_eq!(s.get("n").unwrap(), Value::from("The Matrix"));
        assert_eq!(s.get("primaryTitle").unwrap(), Value::from("The Matrix"));
        assert_eq!(s.get("y").unwrap(), Value::Int(1999));
        assert_eq!(s.get("ny").unwrap(), Value::from("The Matrix (1999)"));
        assert_eq!(s.get("type").unwrap(), Value::from("Movie"));
        assert_eq!(s.get("id").unwrap(), Value::Int(603));
        assert_eq!(s.get("tmdbid").unwrap(), Value::Int(603));
        assert_eq!(s.get("imdbid").unwrap(), Value::from("tt0133093"));
        assert_eq!(
            s.get("collection").unwrap(),
            Value::from("The Matrix Collection")
        );
        assert_eq!(s.get("d").unwrap(), Value::from("1999-03-30"));
        assert_eq!(s.get("released").unwrap(), Value::from("1999-03-30"));
        assert_eq!(s.get("s00e00"), None);
        assert_eq!(s.get("t"), None);
    }

    #[test]
    fn id_falls_back_to_imdb_and_missing_values_are_none() {
        let mut m = Movie::new("Face/Off");
        m.ids.imdb = Some("tt0119094".into());
        let s = MovieSource::new(m);
        assert_eq!(s.get("id").unwrap(), Value::from("tt0119094"));
        assert_eq!(s.get("n").unwrap(), Value::from("Face-Off"));
        assert_eq!(s.get("y"), None);
        assert_eq!(s.get("collection"), None);
        assert_eq!(s.get("tmdbid"), None);
    }

    #[test]
    fn localize_renders_in_format() {
        let s = MovieSource::new(movie());
        let format =
            Format::parse("{localize.de.n} ({localize.de.y}) / {localize.fr.n} / {localize.xx.n}")
                .unwrap();
        let out = format.render_with(
            &s,
            MethodRegistry::shared(),
            &RenderOptions { separator: '/' },
        );
        assert_eq!(out.path, "Matrix (1999)/The Matrix");
        assert_eq!(out.failures.len(), 1);
        assert_eq!(Localize { movie: movie() }.display(), "localize");
    }
}
