//! ISO 639 languages.

use std::fmt;

/// A language with its ISO 639-1, ISO 639-2/T and ISO 639-2/B codes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Language {
    iso2: &'static str,
    iso3: &'static str,
    iso3b: &'static str,
    name: &'static str,
}

const fn lang(
    iso2: &'static str,
    iso3: &'static str,
    iso3b: &'static str,
    name: &'static str,
) -> Language {
    Language {
        iso2,
        iso3,
        iso3b,
        name,
    }
}

const LANGUAGES: &[Language] = &[
    lang("de", "deu", "ger", "German"),
    lang("en", "eng", "eng", "English"),
    lang("fr", "fra", "fre", "French"),
    lang("es", "spa", "spa", "Spanish"),
    lang("it", "ita", "ita", "Italian"),
    lang("ja", "jpn", "jpn", "Japanese"),
    lang("ko", "kor", "kor", "Korean"),
    lang("zh", "zho", "chi", "Chinese"),
    lang("ru", "rus", "rus", "Russian"),
    lang("pt", "por", "por", "Portuguese"),
    lang("nl", "nld", "dut", "Dutch"),
    lang("pl", "pol", "pol", "Polish"),
    lang("sv", "swe", "swe", "Swedish"),
    lang("da", "dan", "dan", "Danish"),
    lang("no", "nor", "nor", "Norwegian"),
    lang("fi", "fin", "fin", "Finnish"),
    lang("tr", "tur", "tur", "Turkish"),
    lang("cs", "ces", "cze", "Czech"),
    lang("hu", "hun", "hun", "Hungarian"),
    lang("el", "ell", "gre", "Greek"),
    lang("ar", "ara", "ara", "Arabic"),
    lang("he", "heb", "heb", "Hebrew"),
    lang("hi", "hin", "hin", "Hindi"),
    lang("th", "tha", "tha", "Thai"),
    lang("uk", "ukr", "ukr", "Ukrainian"),
    lang("ro", "ron", "rum", "Romanian"),
    lang("hr", "hrv", "hrv", "Croatian"),
    lang("sr", "srp", "srp", "Serbian"),
    lang("bg", "bul", "bul", "Bulgarian"),
    lang("sk", "slk", "slo", "Slovak"),
    lang("sl", "slv", "slv", "Slovenian"),
    lang("vi", "vie", "vie", "Vietnamese"),
    lang("id", "ind", "ind", "Indonesian"),
    lang("ms", "msa", "may", "Malay"),
    lang("fa", "fas", "per", "Persian"),
    lang("et", "est", "est", "Estonian"),
    lang("lv", "lav", "lav", "Latvian"),
    lang("lt", "lit", "lit", "Lithuanian"),
    lang("is", "isl", "ice", "Icelandic"),
    lang("ca", "cat", "cat", "Catalan"),
];

impl Language {
    /// Finds a language by ISO 639-1, ISO 639-2/T, ISO 639-2/B code or English name (case-insensitive).
    pub fn find(code: &str) -> Option<Language> {
        let code = code.trim();
        if code.is_empty() {
            return None;
        }
        LANGUAGES.iter().copied().find(|l| {
            [l.iso2, l.iso3, l.iso3b, l.name]
                .iter()
                .any(|c| c.eq_ignore_ascii_case(code))
        })
    }

    /// All known languages.
    pub fn all() -> &'static [Language] {
        LANGUAGES
    }

    /// ISO 639-1 code, e.g. `de`.
    pub fn iso2(&self) -> &'static str {
        self.iso2
    }

    /// ISO 639-2/T code, e.g. `deu`.
    pub fn iso3(&self) -> &'static str {
        self.iso3
    }

    /// ISO 639-2/B code, e.g. `ger`.
    pub fn iso3b(&self) -> &'static str {
        self.iso3b
    }

    /// English name, e.g. `German`.
    pub fn name(&self) -> &'static str {
        self.name
    }
}

impl fmt::Display for Language {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.iso3b)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    #[test]
    fn find_by_iso2() {
        assert_eq!(Language::find("de").unwrap().name(), "German");
    }

    #[test]
    fn find_by_iso3_terminology_code() {
        assert_eq!(Language::find("deu").unwrap().iso2(), "de");
    }

    #[test]
    fn find_by_iso3_bibliographic_code() {
        assert_eq!(Language::find("ger").unwrap().iso2(), "de");
    }

    #[test]
    fn find_by_name_is_case_insensitive() {
        assert_eq!(Language::find("gErMaN").unwrap().iso3(), "deu");
        assert_eq!(Language::find("ENG").unwrap().iso2(), "en");
    }

    #[test]
    fn find_trims_whitespace() {
        assert_eq!(Language::find(" en ").unwrap().iso2(), "en");
    }

    #[test]
    fn find_unknown_or_empty_returns_none() {
        assert_eq!(Language::find("xx"), None);
        assert_eq!(Language::find(""), None);
        assert_eq!(Language::find("und"), None);
    }

    #[test]
    fn accessors_return_all_codes() {
        let l = Language::find("fr").unwrap();
        assert_eq!(
            (l.iso2(), l.iso3(), l.iso3b(), l.name()),
            ("fr", "fra", "fre", "French")
        );
    }

    #[test]
    fn display_uses_bibliographic_code() {
        assert_eq!(Language::find("de").unwrap().to_string(), "ger");
    }

    #[test]
    fn all_codes_are_unique() {
        let iso2: HashSet<_> = Language::all().iter().map(|l| l.iso2()).collect();
        let iso3: HashSet<_> = Language::all().iter().map(|l| l.iso3()).collect();
        assert_eq!(iso2.len(), Language::all().len());
        assert_eq!(iso3.len(), Language::all().len());
    }
}
