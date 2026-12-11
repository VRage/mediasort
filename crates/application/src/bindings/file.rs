use mediasort_domain::Language;
use mediasort_format::{Bindings, Value};

use super::LanguageObject;

/// Facts about the file being renamed that are not media metadata.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct FileContext {
    /// Part number of multi-part files (`CD1`, `CD2`).
    pub part_index: Option<u32>,
    /// Language of a subtitle file.
    pub subtitle_language: Option<Language>,
    /// Original file name without extension.
    pub original_name: Option<String>,
    /// File extension without dot.
    pub extension: Option<String>,
    /// The chosen target drive (`{drive}`), e.g. `\\NAS\Movies` – switchable per watched folder
    /// and in the Rename tab.
    pub drive: Option<String>,
}

/// File bindings: `pi lang fn original ext drive`.
#[derive(Debug, Clone)]
pub struct FileSource {
    file: FileContext,
}

impl FileSource {
    pub fn new(file: FileContext) -> Self {
        Self { file }
    }
}

impl Bindings for FileSource {
    fn get(&self, name: &str) -> Option<Value> {
        let f = &self.file;
        match name {
            "pi" => f.part_index.map(Value::from),
            "lang" => f.subtitle_language.map(LanguageObject::value),
            "fn" | "original" => f.original_name.clone().map(Value::from),
            "ext" => f.extension.clone().map(Value::from),
            "drive" => f.drive.clone().map(Value::from),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn all_bindings() {
        let s = FileSource::new(FileContext {
            part_index: Some(1),
            subtitle_language: Language::find("en"),
            original_name: Some("Show.S01E01".into()),
            extension: Some("mkv".into()),
            drive: Some("D:/Media".into()),
        });
        assert_eq!(s.get("pi").unwrap(), Value::Int(1));
        assert_eq!(s.get("lang").unwrap().to_string(), "eng");
        assert_eq!(s.get("fn").unwrap(), Value::from("Show.S01E01"));
        assert_eq!(s.get("original").unwrap(), Value::from("Show.S01E01"));
        assert_eq!(s.get("ext").unwrap(), Value::from("mkv"));
        assert_eq!(s.get("drive").unwrap(), Value::from("D:/Media"));
        assert_eq!(s.get("nope"), None);
    }

    #[test]
    fn empty_context_defines_nothing() {
        let s = FileSource::new(FileContext::default());
        for name in ["pi", "lang", "fn", "original", "ext", "drive"] {
            assert_eq!(s.get(name), None);
        }
    }
}
