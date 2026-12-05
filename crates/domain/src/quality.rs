//! Which of two versions of a media file is better (for replacing an existing file).

use std::cmp::Ordering;
use std::fmt;

use crate::{AudioCodec, HdrFormat, MediaInfo};

/// Comparable quality of a media file. Compared in this order: resolution, HDR, video codec,
/// bit depth, audio codec, audio channels, then file size.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Quality {
    height: u32,
    hdr: Option<HdrFormat>,
    video_codec: Option<String>,
    bit_depth: u8,
    audio_codec: Option<AudioCodec>,
    channels: u32,
    size: u64,
}

impl Quality {
    /// From the media info (`None` when it could not be read: only the size counts then).
    pub fn of(info: Option<&MediaInfo>, size: u64) -> Self {
        let video = info.and_then(MediaInfo::primary_video);
        let best_audio = info.and_then(|i| i.audio.iter().max_by_key(|a| audio_rank(&a.codec)));
        Self {
            height: video.and_then(|v| v.standard_height()).unwrap_or_default(),
            hdr: video.and_then(|v| v.hdr),
            video_codec: video.and_then(|v| v.codec.clone()),
            bit_depth: video.and_then(|v| v.bit_depth).unwrap_or_default(),
            audio_codec: best_audio.map(|a| a.codec.clone()),
            channels: info
                .map(|i| i.audio.iter().filter_map(|a| a.channels).max().unwrap_or(0))
                .unwrap_or(0),
            size,
        }
    }

    fn key(&self) -> (u32, u8, u8, u8, u8, u32, u64) {
        (
            self.height,
            self.hdr.map_or(0, hdr_rank),
            self.video_codec.as_deref().map_or(0, video_rank),
            self.bit_depth,
            self.audio_codec.as_ref().map_or(0, audio_rank),
            self.channels,
            self.size,
        )
    }
}

impl PartialOrd for Quality {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for Quality {
    fn cmp(&self, other: &Self) -> Ordering {
        self.key().cmp(&other.key())
    }
}

impl fmt::Display for Quality {
    /// E.g. `2160p HEVC Dolby Vision 10bit, TrueHD 7.1, 45.2 GB`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut parts = Vec::new();
        let mut video = Vec::new();
        if self.height > 0 {
            video.push(format!("{}p", self.height));
        }
        if let Some(codec) = &self.video_codec {
            video.push(codec.to_uppercase());
        }
        if let Some(hdr) = self.hdr {
            video.push(hdr.label().to_string());
        }
        if self.bit_depth > 8 {
            video.push(format!("{}bit", self.bit_depth));
        }
        if !video.is_empty() {
            parts.push(video.join(" "));
        }
        if let Some(codec) = &self.audio_codec {
            let channels = match self.channels {
                0 => String::new(),
                1 => " 1.0".into(),
                2 => " 2.0".into(),
                6 => " 5.1".into(),
                8 => " 7.1".into(),
                n => format!(" {n}ch"),
            };
            parts.push(format!("{}{channels}", codec.label()));
        }
        parts.push(size_text(self.size));
        f.write_str(&parts.join(", "))
    }
}

fn hdr_rank(hdr: HdrFormat) -> u8 {
    match hdr {
        HdrFormat::DolbyVision => 4,
        HdrFormat::Hdr10Plus => 3,
        HdrFormat::Hdr10 => 2,
        HdrFormat::Hlg => 1,
    }
}

/// Newer codecs keep more quality at the same size.
fn video_rank(codec: &str) -> u8 {
    match codec.to_ascii_lowercase().replace(['.', '-'], "").as_str() {
        "av1" => 4,
        "hevc" | "h265" | "x265" => 3,
        "vp9" => 2,
        "h264" | "avc" | "avc1" | "x264" => 1,
        _ => 0,
    }
}

/// Lossless first, then by bit rate class.
fn audio_rank(codec: &AudioCodec) -> u8 {
    match codec {
        AudioCodec::TrueHd => 9,
        AudioCodec::DtsHd => 8,
        AudioCodec::Flac | AudioCodec::Pcm => 7,
        AudioCodec::Eac3 => 6,
        AudioCodec::Dts => 5,
        AudioCodec::Ac3 => 4,
        AudioCodec::Opus => 3,
        AudioCodec::Aac | AudioCodec::Vorbis => 2,
        AudioCodec::Mp3 => 1,
        AudioCodec::Other(_) => 0,
    }
}

fn size_text(bytes: u64) -> String {
    const UNITS: [&str; 4] = ["KB", "MB", "GB", "TB"];
    let mut value = bytes as f64 / 1024.0;
    let mut unit = 0;
    while value >= 1024.0 && unit < UNITS.len() - 1 {
        value /= 1024.0;
        unit += 1;
    }
    format!("{value:.1} {}", UNITS[unit])
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{AudioStream, VideoStream};

    fn video(width: u32, height: u32, codec: &str) -> MediaInfo {
        let mut stream = VideoStream::new(width, height);
        stream.codec = Some(codec.into());
        MediaInfo {
            video: vec![stream],
            audio: vec![AudioStream::new(AudioCodec::Ac3).with_channels(6)],
            ..Default::default()
        }
    }

    const GB: u64 = 1024 * 1024 * 1024;

    #[test]
    fn resolution_counts_before_codec_and_size() {
        let hd = Quality::of(Some(&video(1920, 1080, "h264")), 8 * GB);
        let uhd = Quality::of(Some(&video(3840, 2160, "h264")), 4 * GB);
        let hd_hevc = Quality::of(Some(&video(1920, 1080, "hevc")), 2 * GB);
        assert!(uhd > hd);
        assert!(hd_hevc > hd, "newer codec at the same resolution");
        assert!(uhd > hd_hevc);
        let cropped = Quality::of(Some(&video(1920, 800, "h264")), 8 * GB);
        assert_eq!(
            cropped.cmp(&hd),
            Ordering::Equal,
            "a wide-screen crop is still 1080p"
        );
    }

    #[test]
    fn hdr_bit_depth_audio_and_size_decide_ties() {
        let base = video(3840, 2160, "hevc");
        let mut hdr = base.clone();
        hdr.video[0].hdr = Some(HdrFormat::Hdr10);
        let mut dovi = base.clone();
        dovi.video[0].hdr = Some(HdrFormat::DolbyVision);
        assert!(Quality::of(Some(&dovi), GB) > Quality::of(Some(&hdr), GB));
        assert!(Quality::of(Some(&hdr), GB) > Quality::of(Some(&base), 9 * GB));

        let mut truehd = base.clone();
        truehd.audio = vec![
            AudioStream::new(AudioCodec::Aac).with_channels(2),
            AudioStream::new(AudioCodec::TrueHd).with_channels(8),
        ];
        assert!(
            Quality::of(Some(&truehd), GB) > Quality::of(Some(&base), GB),
            "best stream"
        );
        assert!(Quality::of(Some(&base), 2 * GB) > Quality::of(Some(&base), GB));
    }

    #[test]
    fn music_lossless_wins_and_unknown_info_compares_by_size() {
        let song = |codec| MediaInfo {
            audio: vec![AudioStream::new(codec).with_channels(2)],
            ..Default::default()
        };
        let flac = Quality::of(Some(&song(AudioCodec::Flac)), 30 << 20);
        let mp3 = Quality::of(Some(&song(AudioCodec::Mp3)), 90 << 20);
        assert!(flac > mp3);
        assert!(Quality::of(None, 2) > Quality::of(None, 1));
    }

    #[test]
    fn describes_itself_for_the_user() {
        let mut info = video(3840, 2160, "hevc");
        info.video[0].hdr = Some(HdrFormat::DolbyVision);
        info.video[0].bit_depth = Some(10);
        let q = Quality::of(Some(&info), 45 * GB + GB / 5);
        assert_eq!(
            q.to_string(),
            "2160p HEVC Dolby Vision 10bit, AC3 5.1, 45.2 GB"
        );
        assert_eq!(Quality::of(None, 3 << 20).to_string(), "3.0 MB");
    }
}
