use mediasort_domain::{AudioStream, HdrFormat, Language, MediaInfo, TextStream, VideoStream};
use mediasort_format::{Bindings, Record, Value};

use super::LanguageObject;

/// Technical media properties: `vf resolution width height hdr dovi bitdepth vc ac af channels cf
/// audio video text audioLanguages textLanguages`.
#[derive(Debug, Clone)]
pub struct MediaSource {
    media: MediaInfo,
}

impl MediaSource {
    pub fn new(media: MediaInfo) -> Self {
        Self { media }
    }
}

fn languages(list: Vec<Language>) -> Option<Value> {
    if list.is_empty() {
        return None;
    }
    Some(Value::List(
        list.into_iter().map(LanguageObject::value).collect(),
    ))
}

fn video_record(v: &VideoStream) -> Value {
    Value::object(
        Record::new()
            .with("width", v.width)
            .with("height", v.height)
            .with_opt("codec", v.codec.clone())
            .with_opt("hdr", v.hdr.map(HdrFormat::label))
            .with_opt("bitDepth", v.bit_depth),
    )
}

/// Keys follow FileBot's media info maps; lookup is case-insensitive (`audio.language`).
fn audio_record(a: &AudioStream) -> Value {
    Value::object(
        Record::new()
            .with_opt("language", a.language.map(|l| l.iso2()))
            .with("format", a.codec.label())
            .with_opt("channels", a.channels),
    )
}

fn text_record(t: &TextStream) -> Value {
    Value::object(
        Record::new()
            .with_opt("language", t.language.map(|l| l.iso2()))
            .with_opt("format", t.codec.clone())
            .with("forced", t.forced),
    )
}

/// Every binding [`MediaSource`] answers – keep in step with its `get`.
pub const MEDIA_NAMES: &[&str] = &[
    "vf",
    "resolution",
    "width",
    "height",
    "hdr",
    "dovi",
    "bitdepth",
    "vc",
    "ac",
    "af",
    "channels",
    "cf",
    "video",
    "audio",
    "text",
    "audioLanguages",
    "textLanguages",
];

/// True when the format needs media info (ffprobe); otherwise it need not run.
pub fn uses_media(format: &mediasort_format::Format) -> bool {
    format
        .binding_names()
        .iter()
        .any(|name| MEDIA_NAMES.contains(&name.as_str()))
}

impl Bindings for MediaSource {
    fn get(&self, name: &str) -> Option<Value> {
        let m = &self.media;
        let video = m.primary_video();
        let audio = m.primary_audio();
        match name {
            "vf" => video.and_then(VideoStream::video_format).map(Value::from),
            "resolution" => video.map(|v| Value::from(v.resolution())),
            "width" => video.map(|v| Value::from(v.width)),
            "height" => video.map(|v| Value::from(v.height)),
            "hdr" => video.and_then(|v| v.hdr).map(|h| Value::from(h.label())),
            "dovi" => video
                .and_then(|v| v.hdr)
                .filter(|h| *h == HdrFormat::DolbyVision)
                .map(|h| Value::from(h.label())),
            "bitdepth" => video.and_then(|v| v.bit_depth).map(Value::from),
            "vc" => video.and_then(|v| v.codec.clone()).map(Value::from),
            "ac" => audio.map(|a| Value::from(a.codec.label())),
            "af" => audio
                .and_then(|a| a.channels)
                .map(|c| Value::from(format!("{c}ch"))),
            "channels" => audio.and_then(AudioStream::channel_layout).map(Value::from),
            "cf" => m.container.clone().map(Value::from),
            "video" => Some(Value::List(m.video.iter().map(video_record).collect())),
            "audio" => Some(Value::List(m.audio.iter().map(audio_record).collect())),
            "text" => Some(Value::List(m.text.iter().map(text_record).collect())),
            "audioLanguages" => languages(m.audio_languages()),
            "textLanguages" => languages(m.text_languages()),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mediasort_domain::AudioCodec;
    use mediasort_format::Format;

    #[test]
    fn formats_say_whether_they_need_media_info() {
        let uses = |f: &str| uses_media(&Format::parse(f).unwrap());
        assert!(!uses(
            "{n}/{album} ({y}){mediumCount > 1 ? '/CD' + medium : ''}/{pi.pad(2)} - {t}"
        ));
        assert!(uses("{n} {s00e00}{'_'+vf}"));
        assert!(uses("{ audio.language =~ /de/ ? localize.de.n : n }"));
        assert!(uses("{n}{\" [\"+ac+\"]\"}"));
        assert!(uses("{any{hdr}{''}}"));
        assert!(!uses("{n.upper()} {t.replace('a', 'b')}"));
    }

    fn lang(code: &str) -> Language {
        Language::find(code).unwrap()
    }

    fn source() -> MediaSource {
        let mut video = VideoStream::new(3840, 1608).with_hdr(HdrFormat::DolbyVision);
        video.codec = Some("x265".into());
        video.bit_depth = Some(10);
        MediaSource::new(MediaInfo {
            video: vec![video],
            audio: vec![
                AudioStream::new(AudioCodec::TrueHd)
                    .with_language(lang("en"))
                    .with_channels(8),
                AudioStream::new(AudioCodec::Ac3)
                    .with_language(lang("de"))
                    .with_channels(6),
            ],
            text: vec![TextStream {
                language: Some(lang("de")),
                codec: Some("SRT".into()),
                forced: true,
            }],
            container: Some("mkv".into()),
            duration_secs: None,
        })
    }

    fn get(name: &str) -> Value {
        source().get(name).unwrap()
    }

    #[test]
    fn video_bindings() {
        assert_eq!(get("vf"), Value::from("2160p"));
        assert_eq!(get("resolution"), Value::from("3840x1608"));
        assert_eq!(get("width"), Value::Int(3840));
        assert_eq!(get("height"), Value::Int(1608));
        assert_eq!(get("hdr"), Value::from("Dolby Vision"));
        assert_eq!(get("dovi"), Value::from("Dolby Vision"));
        assert_eq!(get("bitdepth"), Value::Int(10));
        assert_eq!(get("vc"), Value::from("x265"));
    }

    #[test]
    fn dovi_only_for_dolby_vision() {
        let s = MediaSource::new(MediaInfo {
            video: vec![VideoStream::new(1920, 1080).with_hdr(HdrFormat::Hdr10)],
            ..Default::default()
        });
        assert_eq!(s.get("dovi"), None);
        assert_eq!(s.get("hdr").unwrap(), Value::from("HDR10"));
    }

    #[test]
    fn audio_bindings_use_primary_stream() {
        assert_eq!(get("ac"), Value::from("TrueHD"));
        assert_eq!(get("af"), Value::from("8ch"));
        assert_eq!(get("channels"), Value::from("7.1"));
        assert_eq!(get("cf"), Value::from("mkv"));
    }

    #[test]
    fn stream_lists() {
        let Value::List(audio) = get("audio") else {
            panic!()
        };
        let Value::Object(first) = &audio[0] else {
            panic!()
        };
        assert_eq!(first.property("Language").unwrap(), Value::from("en"));
        assert_eq!(first.property("format").unwrap(), Value::from("TrueHD"));
        assert_eq!(first.property("channels").unwrap(), Value::Int(8));

        let Value::List(video) = get("video") else {
            panic!()
        };
        let Value::Object(v) = &video[0] else {
            panic!()
        };
        assert_eq!(v.property("hdr").unwrap(), Value::from("Dolby Vision"));
        assert_eq!(v.property("bitDepth").unwrap(), Value::Int(10));

        let Value::List(text) = get("text") else {
            panic!()
        };
        let Value::Object(t) = &text[0] else { panic!() };
        assert_eq!(t.property("language").unwrap(), Value::from("de"));
        assert_eq!(t.property("forced").unwrap(), Value::Bool(true));
    }

    #[test]
    fn language_lists() {
        assert_eq!(get("audioLanguages").to_string(), "[eng, ger]");
        assert_eq!(get("textLanguages").to_string(), "[ger]");
    }

    #[test]
    fn missing_values_are_undefined() {
        let empty = MediaSource::new(MediaInfo::default());
        for name in [
            "vf",
            "resolution",
            "width",
            "height",
            "hdr",
            "dovi",
            "bitdepth",
            "vc",
            "ac",
            "af",
            "channels",
            "cf",
            "audioLanguages",
            "textLanguages",
            "nope",
        ] {
            assert_eq!(empty.get(name), None, "{name}");
        }
        assert_eq!(empty.get("audio").unwrap(), Value::List(vec![]));
        let full = source();
        for name in MEDIA_NAMES {
            assert!(
                full.get(name).is_some(),
                "{name} is listed but not answered"
            );
        }
    }
}
