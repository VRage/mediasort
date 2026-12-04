use mediasort_domain::Language;
use mediasort_format::{Object, Value};

/// Exposes a [`Language`] to format expressions: `{lang.ISO3}`, `{lang.ISO2}`, `{lang.name}` …
/// Renders as the ISO 639-2/B code (`ger`), like FileBot's `{lang}`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LanguageObject(pub Language);

impl LanguageObject {
    pub fn value(language: Language) -> Value {
        Value::object(LanguageObject(language))
    }
}

impl Object for LanguageObject {
    fn property(&self, name: &str) -> Option<Value> {
        let l = self.0;
        let v = match name {
            "ISO2" | "iso2" | "code" => l.iso2(),
            "ISO3" | "iso3" => l.iso3(),
            "ISO3B" | "iso3b" => l.iso3b(),
            "name" | "englishName" => l.name(),
            _ => return None,
        };
        Some(Value::from(v))
    }

    fn display(&self) -> String {
        self.0.iso3b().to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn de() -> LanguageObject {
        LanguageObject(Language::find("de").unwrap())
    }

    #[test]
    fn properties() {
        assert_eq!(de().property("ISO2").unwrap(), Value::from("de"));
        assert_eq!(de().property("iso2").unwrap(), Value::from("de"));
        assert_eq!(de().property("code").unwrap(), Value::from("de"));
        assert_eq!(de().property("ISO3").unwrap(), Value::from("deu"));
        assert_eq!(de().property("iso3").unwrap(), Value::from("deu"));
        assert_eq!(de().property("ISO3B").unwrap(), Value::from("ger"));
        assert_eq!(de().property("iso3b").unwrap(), Value::from("ger"));
        assert_eq!(de().property("name").unwrap(), Value::from("German"));
        assert_eq!(de().property("englishName").unwrap(), Value::from("German"));
        assert_eq!(de().property("x"), None);
    }

    #[test]
    fn display_and_value() {
        assert_eq!(de().display(), "ger");
        assert_eq!(LanguageObject::value(de().0).to_string(), "ger");
    }
}
