//! Technical properties of a media file (streams, codecs, resolution …).

use std::convert::Infallible;
use std::str::FromStr;

use crate::Language;

/// Progressive or interlaced video.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ScanType {
    #[default]
    Progressive,
    Interlaced,
}

/// High dynamic range format.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HdrFormat {
    Hdr10,
    Hdr10Plus,
    DolbyVision,
    Hlg,
}

impl HdrFormat {
    /// Label as used in file names (FileBot `{hdr}`).
    pub fn label(self) -> &'static str {
        match self {
            HdrFormat::Hdr10 => "HDR10",
            HdrFormat::Hdr10Plus => "HDR10+",
            HdrFormat::DolbyVision => "Dolby Vision",
            HdrFormat::Hlg => "HLG",
        }
    }
}

/// Lower-case, keeping only letters, digits and `+` (so `E-AC-3` → `eac3`, `Dolby Vision` → `dolbyvision`).
fn normalize_key(text: &str) -> String {
    text.chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '+')
        .map(|c| c.to_ascii_lowercase())
        .collect()
}

impl FromStr for HdrFormat {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match normalize_key(s).as_str() {
            "hdr10" => Ok(HdrFormat::Hdr10),
            "hdr10+" | "hdr10plus" => Ok(HdrFormat::Hdr10Plus),
            "dv" | "dovi" | "dolbyvision" => Ok(HdrFormat::DolbyVision),
            "hlg" => Ok(HdrFormat::Hlg),
            _ => Err(format!("unknown HDR format '{}'", s.trim())),
        }
    }
}

/// Standard video heights, descending (FileBot `{vf}` classes).
const STANDARD_HEIGHTS: [u32; 11] = [4320, 2160, 1440, 1080, 720, 576, 540, 480, 360, 240, 120];

/// A video stream.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct VideoStream {
    pub width: u32,
    pub height: u32,
    /// Codec library / name, e.g. `x265`, `HEVC`.
    pub codec: Option<String>,
    pub scan_type: ScanType,
    pub hdr: Option<HdrFormat>,
    pub bit_depth: Option<u8>,
    pub frame_rate: Option<f64>,
}

impl VideoStream {
    pub fn new(width: u32, height: u32) -> Self {
        Self {
            width,
            height,
            ..Default::default()
        }
    }

    pub fn with_hdr(mut self, hdr: HdrFormat) -> Self {
        self.hdr = Some(hdr);
        self
    }

    pub fn with_scan_type(mut self, scan_type: ScanType) -> Self {
        self.scan_type = scan_type;
        self
    }

    /// The closest standard height. Wide-screen crops (e.g. 1920x800) are classified by width.
    pub fn standard_height(&self) -> Option<u32> {
        if self.width == 0 && self.height == 0 {
            return None;
        }
        let from_width = (u64::from(self.width) * 9 / 16) as u32;
        let effective = self.height.max(from_width);
        let mut best = STANDARD_HEIGHTS[0];
        for &h in &STANDARD_HEIGHTS[1..] {
            if effective.abs_diff(h) < effective.abs_diff(best) {
                best = h;
            }
        }
        Some(best)
    }

    /// Standard video format, e.g. `1080p` (FileBot `{vf}`).
    pub fn video_format(&self) -> Option<String> {
        let suffix = match self.scan_type {
            ScanType::Progressive => 'p',
            ScanType::Interlaced => 'i',
        };
        self.standard_height().map(|h| format!("{h}{suffix}"))
    }

    /// Exact resolution, e.g. `1920x1080` (FileBot `{resolution}`).
    pub fn resolution(&self) -> String {
        format!("{}x{}", self.width, self.height)
    }
}

/// Audio codec.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AudioCodec {
    Aac,
    Ac3,
    Eac3,
    Dts,
    DtsHd,
    TrueHd,
    Flac,
    Mp3,
    Opus,
    Vorbis,
    Pcm,
    Other(String),
}

impl AudioCodec {
    /// Label as used in file names (FileBot `{ac}`).
    pub fn label(&self) -> &str {
        match self {
            AudioCodec::Aac => "AAC",
            AudioCodec::Ac3 => "AC3",
            AudioCodec::Eac3 => "EAC3",
            AudioCodec::Dts => "DTS",
            AudioCodec::DtsHd => "DTS-HD",
            AudioCodec::TrueHd => "TrueHD",
            AudioCodec::Flac => "FLAC",
            AudioCodec::Mp3 => "MP3",
            AudioCodec::Opus => "Opus",
            AudioCodec::Vorbis => "Vorbis",
            AudioCodec::Pcm => "PCM",
            AudioCodec::Other(name) => name,
        }
    }
}

impl FromStr for AudioCodec {
    type Err = Infallible;

    /// Accepts FileBot labels and ffmpeg codec names; anything else becomes [`AudioCodec::Other`].
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Ok(match normalize_key(s).as_str() {
            "aac" => AudioCodec::Aac,
            "ac3" | "dd" => AudioCodec::Ac3,
            "eac3" | "dd+" | "ddp" => AudioCodec::Eac3,
            "dts" => AudioCodec::Dts,
            "dtshd" | "dtshdma" => AudioCodec::DtsHd,
            "truehd" => AudioCodec::TrueHd,
            "flac" => AudioCodec::Flac,
            "mp3" => AudioCodec::Mp3,
            "opus" => AudioCodec::Opus,
            "vorbis" => AudioCodec::Vorbis,
            "pcm" => AudioCodec::Pcm,
            _ => AudioCodec::Other(s.trim().to_string()),
        })
    }
}

/// An audio stream.
#[derive(Debug, Clone, PartialEq)]
pub struct AudioStream {
    pub codec: AudioCodec,
    pub language: Option<Language>,
    pub channels: Option<u32>,
}

impl AudioStream {
    pub fn new(codec: AudioCodec) -> Self {
        Self {
            codec,
            language: None,
            channels: None,
        }
    }

    pub fn with_language(mut self, language: Language) -> Self {
        self.language = Some(language);
        self
    }

    pub fn with_channels(mut self, channels: u32) -> Self {
        self.channels = Some(channels);
        self
    }

    /// Channel layout, e.g. `5.1` (FileBot `{channels}`).
    pub fn channel_layout(&self) -> Option<String> {
        self.channels.map(|c| match c {
            1 => "1.0".to_string(),
            2 => "2.0".to_string(),
            3 => "2.1".to_string(),
            6 => "5.1".to_string(),
            8 => "7.1".to_string(),
            n => format!("{n}ch"),
        })
    }
}

/// A subtitle stream.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct TextStream {
    pub language: Option<Language>,
    pub codec: Option<String>,
    pub forced: bool,
}

/// All technical properties of a media file.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct MediaInfo {
    pub video: Vec<VideoStream>,
    pub audio: Vec<AudioStream>,
    pub text: Vec<TextStream>,
    /// Container format, e.g. `mkv`.
    pub container: Option<String>,
    pub duration_secs: Option<f64>,
}

impl MediaInfo {
    pub fn primary_video(&self) -> Option<&VideoStream> {
        self.video.first()
    }

    pub fn primary_audio(&self) -> Option<&AudioStream> {
        self.audio.first()
    }

    /// Distinct audio languages in stream order.
    pub fn audio_languages(&self) -> Vec<Language> {
        distinct(self.audio.iter().filter_map(|a| a.language))
    }

    /// Distinct subtitle languages in stream order.
    pub fn text_languages(&self) -> Vec<Language> {
        distinct(self.text.iter().filter_map(|t| t.language))
    }
}

fn distinct(languages: impl Iterator<Item = Language>) -> Vec<Language> {
    let mut out = Vec::new();
    for l in languages {
        if !out.contains(&l) {
            out.push(l);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lang(code: &str) -> Language {
        Language::find(code).unwrap()
    }

    #[test]
    fn hdr_labels() {
        assert_eq!(HdrFormat::Hdr10.label(), "HDR10");
        assert_eq!(HdrFormat::Hdr10Plus.label(), "HDR10+");
        assert_eq!(HdrFormat::DolbyVision.label(), "Dolby Vision");
        assert_eq!(HdrFormat::Hlg.label(), "HLG");
    }

    #[test]
    fn hdr_from_str_accepts_common_spellings() {
        assert_eq!("HDR10".parse::<HdrFormat>().unwrap(), HdrFormat::Hdr10);
        assert_eq!("hdr10+".parse::<HdrFormat>().unwrap(), HdrFormat::Hdr10Plus);
        assert_eq!(
            "HDR10Plus".parse::<HdrFormat>().unwrap(),
            HdrFormat::Hdr10Plus
        );
        assert_eq!("DV".parse::<HdrFormat>().unwrap(), HdrFormat::DolbyVision);
        assert_eq!(
            "Dolby Vision".parse::<HdrFormat>().unwrap(),
            HdrFormat::DolbyVision
        );
        assert_eq!("dovi".parse::<HdrFormat>().unwrap(), HdrFormat::DolbyVision);
        assert_eq!(" hlg ".parse::<HdrFormat>().unwrap(), HdrFormat::Hlg);
        assert_eq!(
            "SDR".parse::<HdrFormat>().unwrap_err(),
            "unknown HDR format 'SDR'"
        );
    }

    #[test]
    fn audio_codec_from_str_accepts_labels_and_ffmpeg_names() {
        let cases = [
            ("aac", AudioCodec::Aac),
            ("AC3", AudioCodec::Ac3),
            ("ac-3", AudioCodec::Ac3),
            ("E-AC-3", AudioCodec::Eac3),
            ("eac3", AudioCodec::Eac3),
            ("DD+", AudioCodec::Eac3),
            ("dts", AudioCodec::Dts),
            ("DTS-HD MA", AudioCodec::DtsHd),
            ("truehd", AudioCodec::TrueHd),
            ("flac", AudioCodec::Flac),
            ("mp3", AudioCodec::Mp3),
            ("opus", AudioCodec::Opus),
            ("vorbis", AudioCodec::Vorbis),
            ("pcm", AudioCodec::Pcm),
            (" WMA ", AudioCodec::Other("WMA".into())),
        ];
        for (text, codec) in cases {
            assert_eq!(text.parse::<AudioCodec>().unwrap(), codec, "{text}");
        }
    }

    #[test]
    fn video_format_for_standard_resolutions() {
        assert_eq!(
            VideoStream::new(3840, 2160).video_format().unwrap(),
            "2160p"
        );
        assert_eq!(
            VideoStream::new(1920, 1080).video_format().unwrap(),
            "1080p"
        );
        assert_eq!(VideoStream::new(1280, 720).video_format().unwrap(), "720p");
        assert_eq!(VideoStream::new(720, 576).video_format().unwrap(), "576p");
        assert_eq!(VideoStream::new(704, 480).video_format().unwrap(), "480p");
    }

    #[test]
    fn video_format_classifies_cinemascope_crops_by_width() {
        assert_eq!(VideoStream::new(1920, 800).video_format().unwrap(), "1080p");
        assert_eq!(
            VideoStream::new(3840, 1608).video_format().unwrap(),
            "2160p"
        );
        assert_eq!(VideoStream::new(1280, 536).video_format().unwrap(), "720p");
    }

    #[test]
    fn video_format_classifies_4_by_3_by_height() {
        assert_eq!(
            VideoStream::new(1440, 1080).video_format().unwrap(),
            "1080p"
        );
    }

    #[test]
    fn video_format_tie_prefers_higher_class() {
        assert_eq!(VideoStream::new(1600, 900).video_format().unwrap(), "1080p");
    }

    #[test]
    fn video_format_interlaced() {
        let v = VideoStream::new(1920, 1080).with_scan_type(ScanType::Interlaced);
        assert_eq!(v.video_format().unwrap(), "1080i");
    }

    #[test]
    fn video_format_unknown_dimensions() {
        assert_eq!(VideoStream::new(0, 0).video_format(), None);
        assert_eq!(VideoStream::new(0, 0).standard_height(), None);
    }

    #[test]
    fn resolution_string() {
        assert_eq!(VideoStream::new(1920, 800).resolution(), "1920x800");
    }

    #[test]
    fn with_hdr_sets_format() {
        assert_eq!(
            VideoStream::new(1, 1).with_hdr(HdrFormat::Hlg).hdr,
            Some(HdrFormat::Hlg)
        );
    }

    #[test]
    fn audio_codec_labels() {
        let cases = [
            (AudioCodec::Aac, "AAC"),
            (AudioCodec::Ac3, "AC3"),
            (AudioCodec::Eac3, "EAC3"),
            (AudioCodec::Dts, "DTS"),
            (AudioCodec::DtsHd, "DTS-HD"),
            (AudioCodec::TrueHd, "TrueHD"),
            (AudioCodec::Flac, "FLAC"),
            (AudioCodec::Mp3, "MP3"),
            (AudioCodec::Opus, "Opus"),
            (AudioCodec::Vorbis, "Vorbis"),
            (AudioCodec::Pcm, "PCM"),
            (AudioCodec::Other("WMA".into()), "WMA"),
        ];
        for (codec, label) in cases {
            assert_eq!(codec.label(), label);
        }
    }

    #[test]
    fn audio_stream_builder_and_channel_layout() {
        let a = AudioStream::new(AudioCodec::Ac3)
            .with_language(lang("de"))
            .with_channels(6);
        assert_eq!(a.language, Some(lang("de")));
        assert_eq!(a.channel_layout().unwrap(), "5.1");
        assert_eq!(
            AudioStream::new(AudioCodec::Aac)
                .with_channels(2)
                .channel_layout()
                .unwrap(),
            "2.0"
        );
        assert_eq!(
            AudioStream::new(AudioCodec::Aac)
                .with_channels(1)
                .channel_layout()
                .unwrap(),
            "1.0"
        );
        assert_eq!(
            AudioStream::new(AudioCodec::Aac)
                .with_channels(3)
                .channel_layout()
                .unwrap(),
            "2.1"
        );
        assert_eq!(
            AudioStream::new(AudioCodec::Aac)
                .with_channels(8)
                .channel_layout()
                .unwrap(),
            "7.1"
        );
        assert_eq!(
            AudioStream::new(AudioCodec::Aac)
                .with_channels(4)
                .channel_layout()
                .unwrap(),
            "4ch"
        );
        assert_eq!(AudioStream::new(AudioCodec::Aac).channel_layout(), None);
    }

    #[test]
    fn primary_streams_are_the_first_ones() {
        let info = MediaInfo {
            video: vec![VideoStream::new(1920, 1080), VideoStream::new(640, 480)],
            audio: vec![
                AudioStream::new(AudioCodec::Eac3),
                AudioStream::new(AudioCodec::Aac),
            ],
            ..Default::default()
        };
        assert_eq!(info.primary_video().unwrap().width, 1920);
        assert_eq!(info.primary_audio().unwrap().codec, AudioCodec::Eac3);
        assert_eq!(MediaInfo::default().primary_video(), None);
        assert_eq!(MediaInfo::default().primary_audio(), None);
    }

    #[test]
    fn audio_languages_are_distinct_and_ordered() {
        let info = MediaInfo {
            audio: vec![
                AudioStream::new(AudioCodec::Eac3).with_language(lang("de")),
                AudioStream::new(AudioCodec::Ac3).with_language(lang("en")),
                AudioStream::new(AudioCodec::Aac).with_language(lang("de")),
                AudioStream::new(AudioCodec::Aac),
            ],
            ..Default::default()
        };
        assert_eq!(info.audio_languages(), vec![lang("de"), lang("en")]);
    }

    #[test]
    fn text_languages_are_distinct_and_ordered() {
        let sub = |l: &str| TextStream {
            language: Some(lang(l)),
            ..Default::default()
        };
        let info = MediaInfo {
            text: vec![sub("en"), sub("de"), sub("en")],
            ..Default::default()
        };
        assert_eq!(info.text_languages(), vec![lang("en"), lang("de")]);
    }
}
