//! Command definitions and their execution.

use std::io::Write;
use std::path::{MAIN_SEPARATOR, PathBuf};

use anyhow::{Context, Result, anyhow};
use clap::{Args, Parser, Subcommand};
use mediasort_application::bindings::FileContext;
use mediasort_application::preview::{check_format, preview_episode};
use mediasort_domain::{
    AudioCodec, AudioStream, Episode, HdrFormat, Language, MediaInfo, SeriesInfo, VideoStream,
};
use mediasort_format::{ParseError, RenderOptions};

use crate::parse::{self, LangText};

#[derive(Parser, Debug)]
#[command(
    name = "mediasort",
    version,
    about = "Classify, rename and move media files"
)]
pub struct Cli {
    /// Settings file (default: $MEDIASORT_CONFIG or the user's config folder)
    #[arg(long, global = true, value_name = "FILE")]
    pub config: Option<PathBuf>,

    #[command(subcommand)]
    pub command: Command,
}

impl Cli {
    pub fn config_path(&self) -> PathBuf {
        self.config
            .clone()
            .unwrap_or_else(mediasort_infra::settings::default_config_path)
    }
}

#[derive(Subcommand, Debug)]
// Parsed once at start-up; the size difference between variants is irrelevant here.
#[allow(clippy::large_enum_variant)]
pub enum Command {
    /// Render a format for an episode described on the command line (no files are touched)
    Preview(PreviewArgs),
    /// Check a format for syntax errors
    Check(FormatSource),
    /// Rename media files (test mode by default: nothing is changed)
    Rename(crate::rename_cmd::RenameArgs),
    /// Watch folders and rename new files once they are complete (runs until stopped)
    Watch(crate::watch_cmd::WatchArgs),
    /// Start the web UI (and optionally the watcher) – open the shown address in a browser
    Serve(crate::serve_cmd::ServeArgs),
    /// Show or edit the settings (API keys, languages, default format, ffprobe path)
    #[command(subcommand)]
    Config(crate::config_cmd::ConfigCommand),
    /// List what was renamed (newest first)
    History(crate::history_cmd::HistoryArgs),
    /// Undo a rename run from the history (default: the latest one)
    Undo(crate::history_cmd::UndoArgs),
    /// Add or remove the "mediasort" entry in the Explorer context menu (Windows)
    #[command(subcommand)]
    Shell(crate::shell_cmd::ShellCommand),
}

#[derive(Args, Debug)]
pub struct FormatSource {
    /// Format expression, e.g. "{n} - {s00e00} - {t}"
    #[arg(short, long, conflicts_with = "format_file")]
    pub format: Option<String>,

    /// Read the format from a file (avoids shell quoting problems)
    #[arg(short = 'F', long, value_name = "FILE")]
    pub format_file: Option<PathBuf>,
}

impl FormatSource {
    pub(crate) fn load(&self) -> Result<String> {
        read_format(self.format.as_ref(), self.format_file.as_ref())?
            .ok_or_else(|| anyhow!("no format given, use --format or --format-file"))
    }
}

/// Format from an inline expression or a file (BOM and trailing newlines removed); `None` if neither.
pub(crate) fn read_format(
    inline: Option<&String>,
    file: Option<&PathBuf>,
) -> Result<Option<String>> {
    match (inline, file) {
        (Some(format), _) => Ok(Some(format.clone())),
        (None, Some(path)) => {
            let text = std::fs::read_to_string(path)
                .with_context(|| format!("cannot read format file '{}'", path.display()))?;
            Ok(Some(
                text.trim_start_matches('\u{feff}')
                    .trim_end_matches(['\r', '\n'])
                    .to_string(),
            ))
        }
        (None, None) => Ok(None),
    }
}

#[derive(Args, Debug)]
pub struct PreviewArgs {
    #[command(flatten)]
    pub source: FormatSource,

    /// Fill in a sample episode (Avatar: The Last Airbender S01E01, 1080p, German + English audio)
    #[arg(long)]
    pub demo: bool,

    /// Series name
    #[arg(long)]
    pub name: Option<String>,

    /// Series year
    #[arg(long)]
    pub year: Option<i32>,

    /// Season number
    #[arg(short, long)]
    pub season: Option<u32>,

    /// Episode number
    #[arg(short, long)]
    pub episode: Option<u32>,

    /// Episode title
    #[arg(short, long)]
    pub title: Option<String>,

    /// Localized series name, LANG=NAME (repeatable)
    #[arg(long, value_name = "LANG=NAME", value_parser = parse::lang_text)]
    pub name_in: Vec<LangText>,

    /// Localized episode title, LANG=TITLE (repeatable)
    #[arg(long, value_name = "LANG=TITLE", value_parser = parse::lang_text)]
    pub title_in: Vec<LangText>,

    /// Video resolution, e.g. 1920x1080
    #[arg(long, value_name = "WxH", value_parser = parse::resolution)]
    pub video: Option<(u32, u32)>,

    /// HDR format: HDR10, HDR10+, DV, HLG
    #[arg(long, value_parser = parse::hdr)]
    pub hdr: Option<HdrFormat>,

    /// Audio stream LANG:CODEC[:CHANNELS], e.g. de:EAC3:6 (repeatable, first is primary)
    #[arg(long, value_name = "LANG:CODEC[:CH]", value_parser = parse::audio)]
    pub audio: Vec<AudioStream>,

    /// Part index of multi-part files (CD1, CD2 …)
    #[arg(long)]
    pub part: Option<u32>,

    /// Language of a subtitle file
    #[arg(long, value_name = "LANG", value_parser = parse::language)]
    pub subtitle_lang: Option<Language>,

    /// Path separator of the output (default: the platform's)
    #[arg(long)]
    pub separator: Option<char>,
}

const DEMO_NAME: &str = "Avatar: The Last Airbender";
const DEMO_TITLE: &str = "The Boy in the Iceberg";

fn german() -> Language {
    Language::find("de").expect("German is a known language")
}

fn english() -> Language {
    Language::find("en").expect("English is a known language")
}

impl PreviewArgs {
    /// Builds the episode, media info and file context from the arguments (and `--demo` defaults).
    fn build(&self) -> Result<(Episode, Option<MediaInfo>, FileContext)> {
        let demo = self.demo;
        let name = self
            .name
            .clone()
            .or_else(|| demo.then(|| DEMO_NAME.to_string()));
        let name = name.context("--name is required (or use --demo)")?;
        let season = self
            .season
            .or(demo.then_some(1))
            .context("--season is required (or use --demo)")?;
        let number = self
            .episode
            .or(demo.then_some(1))
            .context("--episode is required (or use --demo)")?;

        let mut series = SeriesInfo::new(name);
        if let Some(year) = self.year.or(demo.then_some(2005)) {
            series = series.with_year(year);
        }
        let mut names = self.name_in.clone();
        if demo && self.name.is_none() && names.is_empty() {
            names.push(LangText {
                language: german(),
                text: "Avatar – Der Herr der Elemente".into(),
            });
        }
        for n in names {
            series = series.with_localized_name(n.language, n.text);
        }

        let mut episode = Episode::new(series, season, number);
        if let Some(title) = self
            .title
            .clone()
            .or_else(|| demo.then(|| DEMO_TITLE.to_string()))
        {
            episode = episode.with_title(title);
        }
        let mut titles = self.title_in.clone();
        if demo && self.title.is_none() && titles.is_empty() {
            titles.push(LangText {
                language: german(),
                text: "Der Junge im Eisberg".into(),
            });
        }
        for t in titles {
            episode = episode.with_localized_title(t.language, t.text);
        }

        Ok((episode, self.media(), self.file()))
    }

    fn media(&self) -> Option<MediaInfo> {
        let demo = self.demo;
        let mut video: Vec<VideoStream> = self
            .video
            .or(demo.then_some((1920, 1080)))
            .map(|(w, h)| VideoStream::new(w, h))
            .into_iter()
            .collect();
        if let (Some(hdr), Some(v)) = (self.hdr, video.first_mut()) {
            v.hdr = Some(hdr);
        }
        let mut audio = self.audio.clone();
        if demo && audio.is_empty() {
            audio = vec![
                AudioStream::new(AudioCodec::Eac3)
                    .with_language(german())
                    .with_channels(6),
                AudioStream::new(AudioCodec::Ac3)
                    .with_language(english())
                    .with_channels(6),
            ];
        }
        if video.is_empty() && audio.is_empty() {
            return None;
        }
        Some(MediaInfo {
            video,
            audio,
            ..Default::default()
        })
    }

    fn file(&self) -> FileContext {
        FileContext {
            part_index: self.part,
            subtitle_language: self.subtitle_lang,
            ..Default::default()
        }
    }
}

/// Renders a parse error with a caret under the offending position.
pub(crate) fn describe(format: &str, error: &ParseError) -> String {
    match error.position() {
        Some(pos) => {
            let column = format[..pos.min(format.len())].chars().count();
            format!("{error}\n  {format}\n  {}^", " ".repeat(column))
        }
        None => format!("{error}\n  {format}"),
    }
}

pub fn run(cli: Cli, out: &mut dyn Write) -> Result<()> {
    run_io(cli, &mut std::io::stdin().lock(), out)
}

/// Like [`run`] with an explicit input (answers to questions, Enter for `--pause`).
pub fn run_io(cli: Cli, input: &mut dyn std::io::BufRead, out: &mut dyn Write) -> Result<()> {
    let config_path = cli.config_path();
    let explicit_config = cli
        .config
        .as_ref()
        .map(|c| std::path::absolute(c).unwrap_or(c.clone()));
    match cli.command {
        Command::Shell(command) => {
            crate::shell_cmd::run(&command, explicit_config.as_deref(), out)?
        }
        Command::Config(command) => crate::config_cmd::run(&command, &config_path, out)?,
        Command::Rename(mut args) => {
            args.process.cache_dir = Some(mediasort_bootstrap::cache_dir(&config_path));
            let settings = mediasort_infra::settings::load(&config_path)?;
            let history = mediasort_bootstrap::history(&config_path);
            crate::rename_cmd::run(&args, &settings, Some(&history), input, out)?
        }
        Command::Serve(args) => crate::serve_cmd::run(&args, config_path, out)?,
        Command::Watch(mut args) => {
            args.process.cache_dir = Some(mediasort_bootstrap::cache_dir(&config_path));
            crate::watch_cmd::require_settings(&args, &config_path)?;
            let settings = mediasort_infra::settings::load(&config_path)?;
            let history = std::sync::Arc::new(mediasort_bootstrap::history(&config_path));
            crate::watch_cmd::run(&args, &settings, Some(history), out)?
        }
        Command::History(args) => {
            crate::history_cmd::list(&mediasort_bootstrap::history(&config_path), &args, out)?
        }
        Command::Undo(args) => crate::history_cmd::undo(
            &mediasort_bootstrap::history(&config_path),
            &args,
            input,
            out,
        )?,
        Command::Check(source) => {
            let format = source.load()?;
            check_format(&format).map_err(|e| anyhow!(describe(&format, &e)))?;
            writeln!(out, "Format OK")?;
        }
        Command::Preview(args) => {
            let format = args.source.load()?;
            let (episode, media, file) = args.build()?;
            let options = RenderOptions {
                separator: args.separator.unwrap_or(MAIN_SEPARATOR),
            };
            let rendered = preview_episode(&format, episode, media, file, &options)
                .map_err(|e| anyhow!(describe(&format, &e)))?;
            writeln!(out, "{}", rendered.path)?;
            if !rendered.failures.is_empty() {
                writeln!(out)?;
                writeln!(out, "Empty blocks (value not available):")?;
                for failure in &rendered.failures {
                    writeln!(out, "  {{{}}}  ->  {}", failure.source, failure.error)?;
                }
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run_args(args: &[&str]) -> Result<String> {
        let cli = Cli::try_parse_from(std::iter::once("mediasort").chain(args.iter().copied()))?;
        let mut out = Vec::new();
        run(cli, &mut out)?;
        Ok(String::from_utf8(out)?)
    }

    #[test]
    fn check_valid_format() {
        assert_eq!(
            run_args(&["check", "-f", "{n} - {s00e00}"]).unwrap(),
            "Format OK\n"
        );
    }

    #[test]
    fn check_invalid_format_points_at_error() {
        let err = run_args(&["check", "-f", "{n} {a b}"])
            .unwrap_err()
            .to_string();
        assert!(err.contains("unexpected"), "{err}");
        assert!(err.ends_with("\n  {n} {a b}\n         ^"), "{err:?}");
    }

    #[test]
    fn check_error_without_position() {
        let err = run_args(&["check", "-f", "{n.}"]).unwrap_err().to_string();
        assert!(err.ends_with("\n  {n.}"), "{err:?}");
    }

    #[test]
    fn format_is_required() {
        assert!(run_args(&["check"]).is_err());
        assert!(run_args(&["check", "-f", "x", "-F", "y"]).is_err());
    }

    #[test]
    fn format_from_file() {
        let path =
            std::env::temp_dir().join(format!("mediasort-test-{}.format", std::process::id()));
        std::fs::write(&path, "\u{feff}{n} {s00e00}\r\n").unwrap();
        let out = run_args(&[
            "preview",
            "--demo",
            "--separator",
            "/",
            "-F",
            path.to_str().unwrap(),
        ])
        .unwrap();
        std::fs::remove_file(&path).unwrap();
        assert_eq!(out, "Avatar - The Last Airbender S01E01\n");
    }

    #[test]
    fn missing_format_file() {
        let err = run_args(&["check", "-F", "does-not-exist.format"]).unwrap_err();
        assert!(format!("{err:#}").contains("cannot read format file"));
    }

    #[test]
    fn load_without_any_source_fails() {
        let source = FormatSource {
            format: None,
            format_file: None,
        };
        assert!(source.load().is_err());
    }

    #[test]
    fn preview_demo_with_german_audio() {
        let out = run_args(&[
            "preview",
            "--demo",
            "--separator",
            "/",
            "-f",
            "{audio.language =~ /de/ ? localize.de.n : n} {s00e00}-{audio.language =~ /de/ ? localize.de.t : t}_{vf}_{ac}",
        ])
        .unwrap();
        assert_eq!(
            out,
            "Avatar – Der Herr der Elemente S01E01-Der Junge im Eisberg_1080p_EAC3\n"
        );
    }

    #[test]
    fn preview_lists_empty_blocks() {
        let out = run_args(&["preview", "--demo", "-f", "{n}{' CD'+pi}"]).unwrap();
        assert_eq!(
            out,
            "Avatar - The Last Airbender\n\nEmpty blocks (value not available):\n  {' CD'+pi}  ->  binding 'pi' is not defined\n"
        );
    }

    #[test]
    fn preview_with_explicit_values() {
        let out = run_args(&[
            "preview", "--name", "Firefly", "--year", "2002", "-s", "1", "-e", "2", "-t", "The Train Job",
            "--name-in", "de=Firefly DE", "--title-in", "de=Der Zug", "--video", "3840x2160", "--hdr", "DV",
            "--audio", "en:truehd:8", "--audio", "de:ac3", "--part", "1", "--subtitle-lang", "de",
            "--separator", "/", "-f",
            "{n} ({y}) {s00e00} {t} {localize.de.n} {localize.de.t} {vf} {hdr} {ac} {audioLanguages.ISO3} {pi} {lang}",
        ])
        .unwrap();
        assert_eq!(
            out,
            "Firefly (2002) S01E02 The Train Job Firefly DE Der Zug 2160p Dolby Vision TrueHD [eng, deu] 1 ger\n"
        );
    }

    #[test]
    fn preview_without_media_info() {
        let out = run_args(&[
            "preview",
            "--name",
            "X",
            "-s",
            "1",
            "-e",
            "1",
            "-f",
            "{n} {s00e00}",
        ])
        .unwrap();
        assert_eq!(out, "X S01E01\n");
    }

    #[test]
    fn preview_requires_episode_data_without_demo() {
        for (args, missing) in [
            (vec!["preview", "-f", "{n}"], "--name"),
            (vec!["preview", "-f", "{n}", "--name", "X"], "--season"),
            (
                vec!["preview", "-f", "{n}", "--name", "X", "-s", "1"],
                "--episode",
            ),
        ] {
            let err = run_args(&args).unwrap_err().to_string();
            assert!(err.contains(missing), "{err}");
        }
    }

    #[test]
    fn preview_rejects_invalid_format() {
        let err = run_args(&["preview", "--demo", "-f", "{n"])
            .unwrap_err()
            .to_string();
        assert!(err.contains("unclosed expression block"));
    }

    #[test]
    fn preview_rejects_invalid_values() {
        assert!(run_args(&["preview", "--demo", "-f", "{n}", "--video", "big"]).is_err());
        assert!(run_args(&["preview", "--demo", "-f", "{n}", "--audio", "zz:aac"]).is_err());
    }

    #[test]
    fn demo_name_override_drops_demo_translation() {
        let out = run_args(&[
            "preview",
            "--demo",
            "--name",
            "Other",
            "-f",
            "{localize.de.n}",
        ])
        .unwrap();
        assert_eq!(out, "Other\n");
    }

    #[test]
    fn audio_without_video_still_has_media() {
        let out = run_args(&[
            "preview", "--name", "X", "-s", "1", "-e", "1", "--audio", "de:aac", "-f", "{ac}{vf}",
        ])
        .unwrap();
        assert!(out.starts_with("AAC\n"), "{out}");
    }
}
