//! [`MediaInspector`] backed by `ffprobe` (part of FFmpeg).

use std::collections::HashMap;
use std::ffi::OsString;
use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;

use mediasort_application::ports::{MediaInspector, PortError};
use mediasort_domain::{
    AudioCodec, AudioStream, HdrFormat, Language, MediaInfo, ScanType, TextStream, VideoStream,
};
use serde::Deserialize;

/// Result of running an external program.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommandOutput {
    pub success: bool,
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
}

/// Runs external programs. Abstracted so the inspector can be tested without ffprobe.
pub trait CommandRunner: Send + Sync {
    fn run(&self, program: &Path, args: &[OsString]) -> io::Result<CommandOutput>;
}

#[derive(Debug, Clone, Copy, Default)]
pub struct SystemCommandRunner;

impl CommandRunner for SystemCommandRunner {
    fn run(&self, program: &Path, args: &[OsString]) -> io::Result<CommandOutput> {
        let mut command = Command::new(program);
        command.args(args);
        // Without this, every ffprobe run from the desktop app (no console of its own) flashes
        // up a console window.
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            command.creation_flags(CREATE_NO_WINDOW);
        }
        let output = command.output()?;
        Ok(CommandOutput {
            success: output.status.success(),
            stdout: output.stdout,
            stderr: output.stderr,
        })
    }
}

pub struct FfprobeInspector<R: CommandRunner = SystemCommandRunner> {
    program: PathBuf,
    runner: R,
}

impl FfprobeInspector<SystemCommandRunner> {
    /// `program` is `ffprobe` (found via PATH) or a full path.
    pub fn new(program: impl Into<PathBuf>) -> Self {
        Self {
            program: program.into(),
            runner: SystemCommandRunner,
        }
    }
}

impl<R: CommandRunner> FfprobeInspector<R> {
    pub fn with_runner(program: impl Into<PathBuf>, runner: R) -> Self {
        Self {
            program: program.into(),
            runner,
        }
    }
}

impl<R: CommandRunner> MediaInspector for FfprobeInspector<R> {
    fn inspect(&self, path: &Path) -> Result<MediaInfo, PortError> {
        let args: Vec<OsString> = [
            "-v",
            "error",
            "-print_format",
            "json",
            "-show_format",
            "-show_streams",
        ]
        .iter()
        .map(OsString::from)
        .chain(std::iter::once(path.as_os_str().to_os_string()))
        .collect();
        let output = self
            .runner
            .run(&self.program, &args)
            .map_err(|e| PortError(format!("cannot run {}: {e}", self.program.display())))?;
        if !output.success {
            let stderr = String::from_utf8_lossy(&output.stderr);
            return Err(PortError(format!("ffprobe failed: {}", stderr.trim())));
        }
        let mut info = parse_ffprobe_json(&output.stdout)?;
        if let Some(ext) = path.extension() {
            info.container = Some(ext.to_string_lossy().to_lowercase());
        }
        Ok(info)
    }
}

#[derive(Debug, Deserialize)]
struct Probe {
    #[serde(default)]
    streams: Vec<Stream>,
    format: Option<ProbeFormat>,
}

#[derive(Debug, Deserialize)]
struct ProbeFormat {
    format_name: Option<String>,
    duration: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct Stream {
    codec_type: Option<String>,
    codec_name: Option<String>,
    profile: Option<String>,
    width: Option<u32>,
    height: Option<u32>,
    field_order: Option<String>,
    color_transfer: Option<String>,
    pix_fmt: Option<String>,
    bits_per_raw_sample: Option<String>,
    r_frame_rate: Option<String>,
    channels: Option<u32>,
    tags: HashMap<String, String>,
    disposition: HashMap<String, i64>,
    side_data_list: Vec<SideData>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct SideData {
    side_data_type: Option<String>,
}

impl Stream {
    fn tag(&self, name: &str) -> Option<&str> {
        self.tags
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }

    fn flag(&self, name: &str) -> bool {
        self.disposition.get(name).copied().unwrap_or(0) != 0
    }

    fn language(&self) -> Option<Language> {
        self.tag("language").and_then(Language::find)
    }
}

/// Parses `ffprobe -print_format json -show_format -show_streams` output.
pub fn parse_ffprobe_json(json: &[u8]) -> Result<MediaInfo, PortError> {
    let probe: Probe = serde_json::from_slice(json)
        .map_err(|e| PortError(format!("invalid ffprobe output: {e}")))?;
    let mut info = MediaInfo::default();
    for stream in &probe.streams {
        match stream.codec_type.as_deref() {
            Some("video") if !stream.flag("attached_pic") => info.video.push(video_stream(stream)),
            Some("audio") => info.audio.push(audio_stream(stream)),
            Some("subtitle") => info.text.push(TextStream {
                language: stream.language(),
                codec: stream.codec_name.clone(),
                forced: stream.flag("forced"),
            }),
            _ => {}
        }
    }
    if let Some(format) = probe.format {
        info.container = format.format_name.as_deref().map(container_name);
        info.duration_secs = format.duration.and_then(|d| d.parse().ok());
    }
    Ok(info)
}

fn video_stream(s: &Stream) -> VideoStream {
    let mut v = VideoStream::new(s.width.unwrap_or(0), s.height.unwrap_or(0));
    v.codec = s.codec_name.as_deref().map(video_codec_name);
    if matches!(s.field_order.as_deref(), Some("tt" | "bb" | "tb" | "bt")) {
        v.scan_type = ScanType::Interlaced;
    }
    let dovi = s.side_data_list.iter().any(|d| {
        d.side_data_type
            .as_deref()
            .is_some_and(|t| t.contains("DOVI"))
    });
    v.hdr = if dovi {
        Some(HdrFormat::DolbyVision)
    } else {
        match s.color_transfer.as_deref() {
            Some("smpte2084") => Some(HdrFormat::Hdr10),
            Some("arib-std-b67") => Some(HdrFormat::Hlg),
            _ => None,
        }
    };
    v.bit_depth = s
        .bits_per_raw_sample
        .as_deref()
        .and_then(|b| b.parse().ok())
        .or_else(|| s.pix_fmt.as_deref().map(bit_depth_from_pix_fmt));
    v.frame_rate = s.r_frame_rate.as_deref().and_then(frame_rate);
    v
}

fn audio_stream(s: &Stream) -> AudioStream {
    let name = s.codec_name.as_deref().unwrap_or_default();
    let codec = if name == "dts" && s.profile.as_deref().is_some_and(|p| p.contains("DTS-HD")) {
        AudioCodec::DtsHd
    } else if name.starts_with("pcm") {
        AudioCodec::Pcm
    } else {
        name.parse().unwrap_or_else(|never| match never {})
    };
    AudioStream {
        codec,
        language: s.language(),
        channels: s.channels,
    }
}

/// ffprobe reports the format, not the encoder library; map to FileBot-like `{vc}` names.
fn video_codec_name(codec: &str) -> String {
    match codec {
        "h264" => "x264".to_string(),
        "hevc" => "x265".to_string(),
        "av1" => "AV1".to_string(),
        "mpeg4" => "XviD".to_string(),
        "vp9" => "VP9".to_string(),
        "mpeg2video" => "MPEG-2".to_string(),
        other => other.to_uppercase(),
    }
}

fn bit_depth_from_pix_fmt(pix_fmt: &str) -> u8 {
    if pix_fmt.contains("12") {
        12
    } else if pix_fmt.contains("10") {
        10
    } else {
        8
    }
}

fn frame_rate(rate: &str) -> Option<f64> {
    let (num, den) = rate.split_once('/')?;
    let (num, den): (f64, f64) = (num.parse().ok()?, den.parse().ok()?);
    if den == 0.0 || num == 0.0 {
        None
    } else {
        Some(num / den)
    }
}

fn container_name(format_name: &str) -> String {
    match format_name.split(',').next().unwrap_or(format_name) {
        "matroska" => "mkv".to_string(),
        "mov" => "mp4".to_string(),
        "mpegts" => "ts".to_string(),
        other => other.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    const SAMPLE: &str = r#"{
      "streams": [
        {"codec_type": "video", "codec_name": "hevc", "width": 3840, "height": 1608,
         "field_order": "progressive", "color_transfer": "smpte2084", "pix_fmt": "yuv420p10le",
         "r_frame_rate": "24000/1001", "side_data_list": [{"side_data_type": "DOVI configuration record"}]},
        {"codec_type": "audio", "codec_name": "eac3", "channels": 6, "tags": {"language": "ger"}},
        {"codec_type": "audio", "codec_name": "dts", "profile": "DTS-HD MA", "channels": 8, "tags": {"LANGUAGE": "eng"}},
        {"codec_type": "audio", "codec_name": "pcm_s16le", "channels": 2},
        {"codec_type": "subtitle", "codec_name": "subrip", "tags": {"language": "ger"}, "disposition": {"forced": 1}},
        {"codec_type": "video", "codec_name": "mjpeg", "disposition": {"attached_pic": 1}},
        {"codec_type": "data"}
      ],
      "format": {"format_name": "matroska,webm", "duration": "1389.974000"}
    }"#;

    #[test]
    fn parses_streams_and_format() {
        let info = parse_ffprobe_json(SAMPLE.as_bytes()).unwrap();
        assert_eq!(info.video.len(), 1, "cover art is ignored");
        let v = &info.video[0];
        assert_eq!((v.width, v.height), (3840, 1608));
        assert_eq!(v.codec.as_deref(), Some("x265"));
        assert_eq!(v.scan_type, ScanType::Progressive);
        assert_eq!(v.hdr, Some(HdrFormat::DolbyVision));
        assert_eq!(v.bit_depth, Some(10));
        assert!((v.frame_rate.unwrap() - 23.976).abs() < 0.001);

        assert_eq!(info.audio.len(), 3);
        assert_eq!(info.audio[0].codec, AudioCodec::Eac3);
        assert_eq!(info.audio[0].language.unwrap().iso2(), "de");
        assert_eq!(info.audio[0].channels, Some(6));
        assert_eq!(info.audio[1].codec, AudioCodec::DtsHd);
        assert_eq!(info.audio[1].language.unwrap().iso2(), "en");
        assert_eq!(info.audio[2].codec, AudioCodec::Pcm);
        assert_eq!(info.audio[2].language, None);

        assert_eq!(info.text.len(), 1);
        assert!(info.text[0].forced);
        assert_eq!(info.text[0].codec.as_deref(), Some("subrip"));

        assert_eq!(info.container.as_deref(), Some("mkv"));
        assert_eq!(info.duration_secs, Some(1389.974));
    }

    #[test]
    fn hdr_and_scan_variants() {
        let json = r#"{"streams": [
            {"codec_type": "video", "codec_name": "h264", "width": 1920, "height": 1080, "field_order": "tt", "bits_per_raw_sample": "8"},
            {"codec_type": "video", "codec_name": "vp9", "color_transfer": "arib-std-b67", "pix_fmt": "yuv420p12le"},
            {"codec_type": "video", "codec_name": "prores", "pix_fmt": "yuv422p", "r_frame_rate": "0/0"}
        ]}"#;
        let info = parse_ffprobe_json(json.as_bytes()).unwrap();
        assert_eq!(info.video[0].scan_type, ScanType::Interlaced);
        assert_eq!(info.video[0].codec.as_deref(), Some("x264"));
        assert_eq!(info.video[0].hdr, None);
        assert_eq!(info.video[0].bit_depth, Some(8));
        assert_eq!(info.video[1].hdr, Some(HdrFormat::Hlg));
        assert_eq!(info.video[1].bit_depth, Some(12));
        assert_eq!(info.video[2].codec.as_deref(), Some("PRORES"));
        assert_eq!(info.video[2].bit_depth, Some(8));
        assert_eq!(info.video[2].frame_rate, None);
        assert_eq!(info.container, None);
    }

    #[test]
    fn helper_mappings() {
        assert_eq!(video_codec_name("av1"), "AV1");
        assert_eq!(video_codec_name("mpeg4"), "XviD");
        assert_eq!(video_codec_name("mpeg2video"), "MPEG-2");
        assert_eq!(container_name("mov,mp4,m4a"), "mp4");
        assert_eq!(container_name("mpegts"), "ts");
        assert_eq!(container_name("avi"), "avi");
        assert_eq!(frame_rate("25/1"), Some(25.0));
        assert_eq!(frame_rate("x"), None);
        assert_eq!(frame_rate("1/0"), None);
    }

    #[test]
    fn invalid_json() {
        assert!(
            parse_ffprobe_json(b"not json")
                .unwrap_err()
                .0
                .contains("invalid ffprobe output")
        );
    }

    struct FakeRunner {
        output: io::Result<CommandOutput>,
        calls: Mutex<Vec<Vec<OsString>>>,
    }

    impl CommandRunner for FakeRunner {
        fn run(&self, _: &Path, args: &[OsString]) -> io::Result<CommandOutput> {
            self.calls.lock().unwrap().push(args.to_vec());
            match &self.output {
                Ok(o) => Ok(o.clone()),
                Err(e) => Err(io::Error::new(e.kind(), e.to_string())),
            }
        }
    }

    fn fake(output: io::Result<CommandOutput>) -> FfprobeInspector<FakeRunner> {
        FfprobeInspector::with_runner(
            "ffprobe",
            FakeRunner {
                output,
                calls: Mutex::new(Vec::new()),
            },
        )
    }

    #[test]
    fn inspect_runs_ffprobe_with_json_output() {
        let inspector = fake(Ok(CommandOutput {
            success: true,
            stdout: SAMPLE.as_bytes().to_vec(),
            stderr: vec![],
        }));
        let info = inspector.inspect(Path::new("movie.MP4")).unwrap();
        assert_eq!(
            info.container.as_deref(),
            Some("mp4"),
            "extension wins over format name"
        );
        let calls = inspector.runner.calls.lock().unwrap();
        assert_eq!(calls[0].last().unwrap(), "movie.MP4");
        assert!(calls[0].contains(&OsString::from("json")));
    }

    #[test]
    fn inspect_reports_ffprobe_errors() {
        let inspector = fake(Ok(CommandOutput {
            success: false,
            stdout: vec![],
            stderr: b"Invalid data\n".to_vec(),
        }));
        assert_eq!(
            inspector.inspect(Path::new("x.mkv")).unwrap_err().0,
            "ffprobe failed: Invalid data"
        );
    }

    #[test]
    fn inspect_reports_missing_program() {
        let inspector = fake(Err(io::Error::new(io::ErrorKind::NotFound, "not found")));
        assert!(
            inspector
                .inspect(Path::new("x.mkv"))
                .unwrap_err()
                .0
                .starts_with("cannot run ffprobe")
        );
    }

    #[test]
    fn system_runner_reports_missing_program() {
        let missing = SystemCommandRunner.run(Path::new("definitely-not-a-program-xyz"), &[]);
        assert!(missing.is_err());
        let inspector = FfprobeInspector::new("definitely-not-a-program-xyz");
        assert!(inspector.inspect(Path::new("x.mkv")).is_err());
    }
}
