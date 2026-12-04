//! Parsers for compact command line values such as `1920x1080` or `de:EAC3:6`.

use mediasort_domain::{AudioCodec, AudioStream, HdrFormat, Language};

/// Text in a specific language: `de=Avatar – Der Herr der Elemente`.
#[derive(Debug, Clone, PartialEq)]
pub struct LangText {
    pub language: Language,
    pub text: String,
}

pub fn language(code: &str) -> Result<Language, String> {
    Language::find(code).ok_or_else(|| format!("unknown language '{}'", code.trim()))
}

/// `WIDTHxHEIGHT`, e.g. `1920x1080`.
pub fn resolution(value: &str) -> Result<(u32, u32), String> {
    let (w, h) = value
        .trim()
        .split_once(['x', 'X'])
        .ok_or_else(|| format!("expected WIDTHxHEIGHT, got '{value}'"))?;
    let number = |s: &str| {
        s.trim()
            .parse::<u32>()
            .map_err(|_| format!("invalid number '{s}' in '{value}'"))
    };
    Ok((number(w)?, number(h)?))
}

/// `LANG:CODEC[:CHANNELS]`, e.g. `de:EAC3:6`.
pub fn audio(value: &str) -> Result<AudioStream, String> {
    let parts: Vec<&str> = value.split(':').collect();
    if !(2..=3).contains(&parts.len()) {
        return Err(format!("expected LANG:CODEC[:CHANNELS], got '{value}'"));
    }
    let codec: AudioCodec = parts[1].parse().unwrap_or_else(|never| match never {});
    let mut stream = AudioStream::new(codec).with_language(language(parts[0])?);
    if let Some(channels) = parts.get(2) {
        let channels = channels
            .trim()
            .parse()
            .map_err(|_| format!("invalid channel count '{channels}'"))?;
        stream = stream.with_channels(channels);
    }
    Ok(stream)
}

pub fn hdr(value: &str) -> Result<HdrFormat, String> {
    value.parse()
}

/// `LANG=TEXT`.
pub fn lang_text(value: &str) -> Result<LangText, String> {
    let (code, text) = value
        .split_once('=')
        .ok_or_else(|| format!("expected LANG=TEXT, got '{value}'"))?;
    Ok(LangText {
        language: language(code)?,
        text: text.trim().to_string(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn language_codes() {
        assert_eq!(language("de").unwrap().iso3(), "deu");
        assert_eq!(language("xx").unwrap_err(), "unknown language 'xx'");
    }

    #[test]
    fn resolutions() {
        assert_eq!(resolution("1920x1080").unwrap(), (1920, 1080));
        assert_eq!(resolution(" 3840X2160 ").unwrap(), (3840, 2160));
        assert!(resolution("1920").unwrap_err().contains("WIDTHxHEIGHT"));
        assert!(resolution("axb").unwrap_err().contains("invalid number"));
    }

    #[test]
    fn audio_streams() {
        let a = audio("de:EAC3:6").unwrap();
        assert_eq!(a.codec, AudioCodec::Eac3);
        assert_eq!(a.language.unwrap().iso2(), "de");
        assert_eq!(a.channels, Some(6));
        assert_eq!(audio("en:aac").unwrap().channels, None);
        assert!(audio("de").unwrap_err().contains("LANG:CODEC"));
        assert!(audio("de:a:b:c").is_err());
        assert!(audio("xx:aac").unwrap_err().contains("unknown language"));
        assert!(audio("de:aac:x").unwrap_err().contains("channel"));
    }

    #[test]
    fn hdr_formats() {
        assert_eq!(hdr("DV").unwrap(), HdrFormat::DolbyVision);
        assert!(hdr("SDR").is_err());
    }

    #[test]
    fn lang_texts() {
        let t = lang_text("de= Der Junge im Eisberg").unwrap();
        assert_eq!(t.language.iso2(), "de");
        assert_eq!(t.text, "Der Junge im Eisberg");
        assert!(lang_text("de").unwrap_err().contains("LANG=TEXT"));
        assert!(lang_text("xx=a").is_err());
    }
}
