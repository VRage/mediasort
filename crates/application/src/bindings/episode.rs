use mediasort_domain::{Episode, Language};
use mediasort_format::{Bindings, Object, Record, Value};

use super::text_value;

/// Episode and series metadata: `n y s s00 e sxe s00e00 t ny absolute airdate d special regular anime type
/// id tmdbid tvdbid imdbid primaryTitle localize`.
#[derive(Debug, Clone)]
pub struct EpisodeSource {
    episode: Episode,
}

impl EpisodeSource {
    pub fn new(episode: Episode) -> Self {
        Self { episode }
    }
}

impl Bindings for EpisodeSource {
    fn get(&self, name: &str) -> Option<Value> {
        let e = &self.episode;
        let series = &e.series;
        match name {
            "n" | "primaryTitle" => Some(text_value(&series.name)),
            "y" => series.year.map(Value::from),
            "ny" => Some(text_value(&series.name_year())),
            "s" => e.season.map(Value::from),
            "s00" => e.season.map(|s| Value::from(format!("{s:02}"))),
            "e" => e.episode.map(Value::from),
            "sxe" => e.sxe().map(Value::from),
            "s00e00" => e.s00e00().map(Value::from),
            "t" => e.title.as_deref().map(text_value),
            "absolute" => e.absolute.map(Value::from),
            "airdate" | "d" => e.airdate.clone().map(Value::from),
            "special" => e.episode.filter(|_| e.is_special()).map(Value::from),
            "regular" => Some(Value::Bool(!e.is_special())),
            "anime" => Some(Value::Bool(series.anime)),
            "type" => Some(Value::from("Episode")),
            "id" => series
                .ids
                .tmdb
                .or(series.ids.tvdb)
                .or(series.ids.anilist)
                .map(Value::from),
            "tmdbid" => series.ids.tmdb.map(Value::from),
            "tvdbid" => series.ids.tvdb.map(Value::from),
            "imdbid" => series.ids.imdb.clone().map(Value::from),
            "anilistid" => series.ids.anilist.map(Value::from),
            "malid" => series.ids.mal.map(Value::from),
            "localize" => Some(Value::object(Localize { episode: e.clone() })),
            _ => None,
        }
    }
}

/// `localize.<language>.<n|t|y>` – names and titles in another language.
#[derive(Debug, Clone)]
struct Localize {
    episode: Episode,
}

impl Object for Localize {
    fn property(&self, name: &str) -> Option<Value> {
        let language = Language::find(name)?;
        let e = &self.episode;
        let record = Record::new()
            .with("n", text_value(e.series.localized_name(language)))
            .with_opt("t", e.localized_title(language).map(text_value))
            .with_opt("y", e.series.year);
        Some(Value::object(record))
    }

    fn display(&self) -> String {
        "localize".to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mediasort_domain::{ExternalIds, SeriesInfo};

    fn de() -> Language {
        Language::find("de").unwrap()
    }

    fn source(season: u32) -> EpisodeSource {
        let mut series = SeriesInfo::new("Face/Off Show")
            .with_year(2001)
            .with_localized_name(de(), "Gesicht");
        series.ids = ExternalIds {
            tmdb: Some(1),
            tvdb: Some(2),
            imdb: Some("tt3".into()),
            anidb: None,
            ..Default::default()
        };
        EpisodeSource::new(
            Episode::new(series, season, 4)
                .with_title("Pilot")
                .with_localized_title(de(), "Anfang")
                .with_absolute(10)
                .with_airdate("2001-09-12"),
        )
    }

    fn get(name: &str) -> Option<Value> {
        source(1).get(name)
    }

    #[test]
    fn names_and_numbers() {
        assert_eq!(get("n").unwrap(), Value::from("Face-Off Show"));
        assert_eq!(get("primaryTitle").unwrap(), Value::from("Face-Off Show"));
        assert_eq!(get("y").unwrap(), Value::Int(2001));
        assert_eq!(get("ny").unwrap(), Value::from("Face-Off Show (2001)"));
        assert_eq!(get("s").unwrap(), Value::Int(1));
        assert_eq!(get("s00").unwrap(), Value::from("01"));
        assert_eq!(get("e").unwrap(), Value::Int(4));
        assert_eq!(get("sxe").unwrap(), Value::from("1x04"));
        assert_eq!(get("s00e00").unwrap(), Value::from("S01E04"));
        assert_eq!(get("t").unwrap(), Value::from("Pilot"));
        assert_eq!(get("absolute").unwrap(), Value::Int(10));
        assert_eq!(get("airdate").unwrap(), Value::from("2001-09-12"));
        assert_eq!(get("d").unwrap(), Value::from("2001-09-12"));
    }

    #[test]
    fn classification() {
        assert_eq!(get("special"), None);
        assert_eq!(source(0).get("special").unwrap(), Value::Int(4));
        assert_eq!(get("regular").unwrap(), Value::Bool(true));
        assert_eq!(source(0).get("regular").unwrap(), Value::Bool(false));
        assert_eq!(get("anime").unwrap(), Value::Bool(false));
        assert_eq!(get("type").unwrap(), Value::from("Episode"));
    }

    #[test]
    fn ids() {
        assert_eq!(get("id").unwrap(), Value::Int(1));
        assert_eq!(get("tmdbid").unwrap(), Value::Int(1));
        assert_eq!(get("tvdbid").unwrap(), Value::Int(2));
        assert_eq!(get("imdbid").unwrap(), Value::from("tt3"));
        assert!(get("anilistid").is_none());
    }

    #[test]
    fn unknown_binding() {
        assert_eq!(get("nope"), None);
    }

    #[test]
    fn localize_by_any_language_code() {
        let Value::Object(localize) = get("localize").unwrap() else {
            panic!()
        };
        assert_eq!(localize.display(), "localize");
        for code in ["de", "deu", "ger", "German"] {
            let Value::Object(de) = localize.property(code).unwrap() else {
                panic!()
            };
            assert_eq!(de.property("n").unwrap(), Value::from("Gesicht"));
            assert_eq!(de.property("t").unwrap(), Value::from("Anfang"));
            assert_eq!(de.property("y").unwrap(), Value::Int(2001));
        }
    }

    #[test]
    fn localize_falls_back_to_original() {
        let Value::Object(localize) = get("localize").unwrap() else {
            panic!()
        };
        let Value::Object(fr) = localize.property("fr").unwrap() else {
            panic!()
        };
        assert_eq!(fr.property("n").unwrap(), Value::from("Face-Off Show"));
        assert_eq!(fr.property("t").unwrap(), Value::from("Pilot"));
        assert!(localize.property("xx").is_none());
    }
}
