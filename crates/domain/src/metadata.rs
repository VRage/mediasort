//! Descriptive metadata from online databases (series, episodes, movies).

use std::collections::BTreeMap;

use crate::Language;

/// IDs of an entry in the supported metadata databases.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ExternalIds {
    pub tmdb: Option<u64>,
    pub tvdb: Option<u64>,
    pub imdb: Option<String>,
    pub anidb: Option<u64>,
    pub anilist: Option<u64>,
    /// MyAnimeList.
    pub mal: Option<u64>,
}

/// A TV series (or anime).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct SeriesInfo {
    pub name: String,
    pub year: Option<i32>,
    pub ids: ExternalIds,
    pub anime: bool,
    localized_names: BTreeMap<Language, String>,
}

impl SeriesInfo {
    pub fn new(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            ..Default::default()
        }
    }

    pub fn with_year(mut self, year: i32) -> Self {
        self.year = Some(year);
        self
    }

    pub fn with_localized_name(mut self, language: Language, name: impl Into<String>) -> Self {
        self.localized_names.insert(language, name.into());
        self
    }

    /// Replaces the name in a language; `None` falls back to the original name.
    pub fn set_localized_name(&mut self, language: Language, name: Option<String>) {
        set_localized(&mut self.localized_names, language, name);
    }

    /// Name in the given language, falling back to the original name.
    pub fn localized_name(&self, language: Language) -> &str {
        self.localized_names
            .get(&language)
            .map_or(&self.name, String::as_str)
    }

    /// `Name (Year)` or just `Name` (FileBot `{ny}`).
    pub fn name_year(&self) -> String {
        name_year(&self.name, self.year)
    }
}

/// A single episode of a series.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Episode {
    pub series: SeriesInfo,
    pub season: Option<u32>,
    pub episode: Option<u32>,
    pub title: Option<String>,
    pub absolute: Option<u32>,
    /// First air date, `YYYY-MM-DD`.
    pub airdate: Option<String>,
    localized_titles: BTreeMap<Language, String>,
}

impl Episode {
    pub fn new(series: SeriesInfo, season: u32, episode: u32) -> Self {
        Self {
            series,
            season: Some(season),
            episode: Some(episode),
            ..Default::default()
        }
    }

    pub fn with_title(mut self, title: impl Into<String>) -> Self {
        self.title = Some(title.into());
        self
    }

    pub fn with_airdate(mut self, airdate: impl Into<String>) -> Self {
        self.airdate = Some(airdate.into());
        self
    }

    pub fn with_absolute(mut self, absolute: u32) -> Self {
        self.absolute = Some(absolute);
        self
    }

    pub fn with_localized_title(mut self, language: Language, title: impl Into<String>) -> Self {
        self.localized_titles.insert(language, title.into());
        self
    }

    /// Replaces the title in a language; `None` falls back to the original title.
    pub fn set_localized_title(&mut self, language: Language, title: Option<String>) {
        set_localized(&mut self.localized_titles, language, title);
    }

    /// Title in the given language, falling back to the original title.
    pub fn localized_title(&self, language: Language) -> Option<&str> {
        self.localized_titles
            .get(&language)
            .or(self.title.as_ref())
            .map(String::as_str)
    }

    /// Season 0 holds specials.
    pub fn is_special(&self) -> bool {
        self.season == Some(0)
    }

    /// e.g. `1x02` (FileBot `{sxe}`).
    pub fn sxe(&self) -> Option<String> {
        Some(format!("{}x{:02}", self.season?, self.episode?))
    }

    /// e.g. `S01E02` (FileBot `{s00e00}`).
    pub fn s00e00(&self) -> Option<String> {
        Some(format!("S{:02}E{:02}", self.season?, self.episode?))
    }
}

/// A movie.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Movie {
    pub name: String,
    pub year: Option<i32>,
    pub ids: ExternalIds,
    /// Collection / franchise (`The Matrix Collection`).
    pub collection: Option<String>,
    /// Release date, `YYYY-MM-DD`.
    pub released: Option<String>,
    localized_names: BTreeMap<Language, String>,
}

impl Movie {
    pub fn new(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            ..Default::default()
        }
    }

    pub fn with_year(mut self, year: i32) -> Self {
        self.year = Some(year);
        self
    }

    pub fn with_localized_name(mut self, language: Language, name: impl Into<String>) -> Self {
        self.localized_names.insert(language, name.into());
        self
    }

    /// Replaces the name in a language; `None` falls back to the original name.
    pub fn set_localized_name(&mut self, language: Language, name: Option<String>) {
        set_localized(&mut self.localized_names, language, name);
    }

    /// Name in the given language, falling back to the original name.
    pub fn localized_name(&self, language: Language) -> &str {
        self.localized_names
            .get(&language)
            .map_or(&self.name, String::as_str)
    }

    /// `Name (Year)` or just `Name` (FileBot `{ny}`).
    pub fn name_year(&self) -> String {
        name_year(&self.name, self.year)
    }
}

fn set_localized(names: &mut BTreeMap<Language, String>, language: Language, name: Option<String>) {
    match name {
        Some(name) => names.insert(language, name),
        None => names.remove(&language),
    };
}

fn name_year(name: &str, year: Option<i32>) -> String {
    match year {
        Some(y) => format!("{name} ({y})"),
        None => name.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn de() -> Language {
        Language::find("de").unwrap()
    }

    fn series() -> SeriesInfo {
        SeriesInfo::new("Dark Angel")
            .with_year(2000)
            .with_localized_name(de(), "Dark Angel DE")
    }

    #[test]
    fn series_localized_name_and_fallback() {
        let s = series();
        assert_eq!(s.localized_name(de()), "Dark Angel DE");
        assert_eq!(
            s.localized_name(Language::find("fr").unwrap()),
            "Dark Angel"
        );
    }

    #[test]
    fn series_name_year() {
        assert_eq!(series().name_year(), "Dark Angel (2000)");
        assert_eq!(SeriesInfo::new("X").name_year(), "X");
    }

    #[test]
    fn episode_numbering() {
        let e = Episode::new(series(), 3, 1);
        assert_eq!(e.sxe().unwrap(), "3x01");
        assert_eq!(e.s00e00().unwrap(), "S03E01");
    }

    #[test]
    fn episode_numbering_without_season_is_none() {
        let e = Episode {
            series: series(),
            episode: Some(12),
            ..Default::default()
        };
        assert_eq!(e.sxe(), None);
        assert_eq!(e.s00e00(), None);
    }

    #[test]
    fn episode_titles() {
        let e = Episode::new(series(), 1, 1)
            .with_title("Pilot")
            .with_localized_title(de(), "Pilotfilm");
        assert_eq!(e.localized_title(de()).unwrap(), "Pilotfilm");
        assert_eq!(
            e.localized_title(Language::find("fr").unwrap()).unwrap(),
            "Pilot"
        );
        assert_eq!(Episode::new(series(), 1, 1).localized_title(de()), None);
    }

    #[test]
    fn episode_absolute_and_special() {
        let e = Episode::new(series(), 0, 2).with_absolute(42);
        assert_eq!(e.absolute, Some(42));
        assert!(e.is_special());
        assert!(!Episode::new(series(), 1, 2).is_special());
    }

    #[test]
    fn movie_names() {
        let m = Movie::new("Avatar")
            .with_year(2009)
            .with_localized_name(de(), "Avatar – Aufbruch nach Pandora");
        assert_eq!(m.name_year(), "Avatar (2009)");
        assert_eq!(m.localized_name(de()), "Avatar – Aufbruch nach Pandora");
        assert_eq!(m.localized_name(Language::find("en").unwrap()), "Avatar");
        assert_eq!(Movie::new("Up").name_year(), "Up");
    }
}
