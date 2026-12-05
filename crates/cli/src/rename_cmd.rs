//! `mediasort rename`: composes the real adapters and runs the rename use case.

use std::io::Write;
use std::path::{MAIN_SEPARATOR, PathBuf};
use std::sync::Arc;

use anyhow::{Result, anyhow};
use clap::Args;
use mediasort_application::ports::{EpisodeResolver, MovieResolver};
use mediasort_application::rename::{
    ExecResult, Formats, PlanItem, PlanOutcome, RenameAction, RenameService,
};
use mediasort_application::resolver::ParsedNameResolver;
use mediasort_format::{Format, RenderOptions};
use mediasort_infra::settings::Settings;
use mediasort_infra::{FfprobeInspector, LocalFileSystem, ReleaseNameParser};
use mediasort_providers::http::UreqHttpClient;
use mediasort_providers::tmdb::{TmdbClient, TmdbEpisodeResolver};
use mediasort_providers::tmdb_movie::TmdbMovieResolver;

use crate::commands::{FormatSource, describe, read_format};

#[derive(Args, Debug)]
pub struct RenameArgs {
    /// Files or folders (folders are searched recursively)
    #[arg(required = true)]
    pub inputs: Vec<PathBuf>,

    #[command(flatten)]
    pub source: FormatSource,

    /// Movie format expression (default: formats.movie from the settings)
    #[arg(short = 'm', long, conflicts_with = "movie_format_file")]
    pub movie_format: Option<String>,

    /// Read the movie format from a file
    #[arg(short = 'M', long, value_name = "FILE")]
    pub movie_format_file: Option<PathBuf>,

    /// test (only show), move, copy or hardlink
    #[arg(long, default_value = "test", value_parser = parse_action)]
    pub action: RenameAction,

    /// ffprobe executable used to read media info (default: ffprobe.path from the settings)
    #[arg(long)]
    pub ffprobe: Option<PathBuf>,

    /// Do not query online databases; trust the file name only
    #[arg(long)]
    pub offline: bool,

    /// Do not read media info (vf, ac, audio languages … stay empty)
    #[arg(long)]
    pub no_media_info: bool,

    /// Also list format blocks that stayed empty
    #[arg(long)]
    pub explain: bool,

    /// Path separator of rendered names (default: the platform's)
    #[arg(long)]
    pub separator: Option<char>,
}

fn parse_action(value: &str) -> Result<RenameAction, String> {
    value.parse()
}

fn label(action: RenameAction) -> &'static str {
    match action {
        RenameAction::Test => "TEST",
        RenameAction::Move => "MOVE",
        RenameAction::Copy => "COPY",
        RenameAction::HardLink => "LINK",
    }
}

struct Resolvers {
    episodes: Arc<dyn EpisodeResolver>,
    movies: Arc<dyn MovieResolver>,
    note: Option<&'static str>,
}

/// TMDb when an API key is configured (and not `--offline`), else the file name only.
fn resolvers(args: &RenameArgs, settings: &Settings) -> Resolvers {
    if !args.offline && settings.has_tmdb_key() {
        let client = TmdbClient::new(
            Arc::new(UreqHttpClient::new()),
            settings.tmdb.api_key.clone(),
        );
        return Resolvers {
            episodes: Arc::new(TmdbEpisodeResolver::new(
                client.clone(),
                settings.language(),
                settings.localize(),
            )),
            movies: Arc::new(TmdbMovieResolver::new(
                client,
                settings.language(),
                settings.localize(),
            )),
            note: None,
        };
    }
    Resolvers {
        episodes: Arc::new(ParsedNameResolver),
        movies: Arc::new(ParsedNameResolver),
        note: (!args.offline).then_some(OFFLINE_NOTE),
    }
}

fn parse_format(source: &str) -> Result<Format> {
    Format::parse(source).map_err(|e| anyhow!(describe(source, &e)))
}

/// Formats from the command line, falling back to the settings.
fn formats(args: &RenameArgs, settings: &Settings) -> Result<Formats> {
    let series = read_format(
        args.source.format.as_ref(),
        args.source.format_file.as_ref(),
    )?
    .unwrap_or_else(|| settings.formats.series.clone());
    let movie = read_format(args.movie_format.as_ref(), args.movie_format_file.as_ref())?
        .unwrap_or_else(|| settings.formats.movie.clone());
    Ok(Formats::new(
        Some(parse_format(&series)?),
        Some(parse_format(&movie)?),
    ))
}

const OFFLINE_NOTE: &str = "Offline: no TMDb API key set, titles and translations stay empty (mediasort config set tmdb.api_key <KEY>).";

pub fn run(args: &RenameArgs, settings: &Settings, out: &mut dyn Write) -> Result<()> {
    let formats = formats(args, settings)?;
    let Resolvers {
        episodes,
        movies,
        note,
    } = resolvers(args, settings);
    let mut service = RenameService::new(
        Arc::new(LocalFileSystem),
        Arc::new(ReleaseNameParser),
        episodes,
    )
    .with_movie_resolver(movies);
    if !args.no_media_info {
        let ffprobe = args
            .ffprobe
            .clone()
            .unwrap_or_else(|| PathBuf::from(&settings.ffprobe.path));
        service = service.with_inspector(Arc::new(FfprobeInspector::new(ffprobe)));
    }
    let options = RenderOptions {
        separator: args.separator.unwrap_or(MAIN_SEPARATOR),
    };
    let plan = service.plan(&args.inputs, &formats, &options);
    if plan.is_empty() {
        writeln!(out, "No media files found.")?;
        return Ok(());
    }
    if let Some(note) = note {
        writeln!(out, "{note}")?;
    }
    let results = service.execute(&plan, args.action);
    report(out, &plan, &results, args)
}

fn report(
    out: &mut dyn Write,
    plan: &[PlanItem],
    results: &[ExecResult],
    args: &RenameArgs,
) -> Result<()> {
    let (mut renamed, mut skipped, mut failed) = (0, 0, 0);
    for (item, result) in plan.iter().zip(results) {
        match result {
            ExecResult::Planned { source, target } | ExecResult::Done { source, target } => {
                renamed += 1;
                writeln!(out, "[{}] {}", label(args.action), source.display())?;
                writeln!(out, "    -> {}", target.display())?;
            }
            ExecResult::Skipped { source, reason } => {
                skipped += 1;
                writeln!(out, "[SKIP] {}: {reason}", source.display())?;
            }
            ExecResult::Failed {
                source,
                target,
                error,
            } => {
                failed += 1;
                writeln!(
                    out,
                    "[FAIL] {} -> {}: {error}",
                    source.display(),
                    target.display()
                )?;
            }
        }
        for warning in &item.warnings {
            writeln!(out, "    ! {warning}")?;
        }
        if args.explain {
            if let PlanOutcome::Rename { failures, .. } = &item.outcome {
                for failure in failures {
                    writeln!(out, "    empty {{{}}}: {}", failure.source, failure.error)?;
                }
            }
        }
    }
    let verb = if args.action == RenameAction::Test {
        "to rename"
    } else {
        "renamed"
    };
    writeln!(out)?;
    writeln!(out, "{renamed} {verb}, {skipped} skipped, {failed} failed")?;
    if args.action == RenameAction::Test && renamed > 0 {
        writeln!(
            out,
            "Test mode: nothing was changed. Use --action move|copy|hardlink to apply."
        )?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use crate::commands::{Cli, run};
    use clap::Parser;
    use std::fs;
    use std::path::Path;

    /// Runs with a settings file that does not exist (defaults, no API key → no network).
    fn run_args(args: &[&str]) -> anyhow::Result<String> {
        let none = std::env::temp_dir()
            .join("mediasort-no-such-dir-7f3a")
            .join("config.toml");
        run_with_config(&none, args)
    }

    fn run_with_config(config: &Path, args: &[&str]) -> anyhow::Result<String> {
        let cli = Cli::try_parse_from(
            ["mediasort", "--config", config.to_str().unwrap()]
                .into_iter()
                .chain(args.iter().copied()),
        )?;
        let mut out = Vec::new();
        run(cli, &mut out)?;
        Ok(String::from_utf8(out)?)
    }

    fn library() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        let input = dir.path().join("in");
        fs::create_dir_all(&input).unwrap();
        for name in [
            "Dark.S01E01.1080p.WEB.x264-GRP.mkv",
            "Dark.S01E02.mkv",
            "holiday.mp4",
            "notes.txt",
        ] {
            fs::write(input.join(name), b"x").unwrap();
        }
        dir
    }

    fn s(p: &Path) -> &str {
        p.to_str().unwrap()
    }

    #[test]
    fn test_mode_shows_plan_and_changes_nothing() {
        let dir = library();
        let input = dir.path().join("in");
        let out = run_args(&[
            "rename",
            s(&input),
            "--no-media-info",
            "-f",
            "{n} - {s00e00}",
        ])
        .unwrap();
        assert!(out.contains("[TEST] "), "{out}");
        assert!(out.contains("Dark - S01E01.mkv"), "{out}");
        assert!(out.contains("Dark - S01E02.mkv"), "{out}");
        assert!(
            out.contains("[SKIP] ") && out.contains("not recognized as an episode"),
            "{out}"
        );
        assert!(out.contains("2 to rename, 1 skipped, 0 failed"), "{out}");
        assert!(out.contains("Test mode: nothing was changed"), "{out}");
        assert!(input.join("Dark.S01E02.mkv").exists());
        assert!(!out.contains("notes.txt"));
    }

    #[test]
    fn move_into_library() {
        let dir = library();
        let input = dir.path().join("in");
        let lib = dir.path().join("lib");
        let format = format!(
            "{}/{{n}}/Season {{s.pad(2)}}/{{n}} {{s00e00}}",
            s(&lib).replace('\\', "/")
        );
        let out = run_args(&[
            "rename",
            s(&input),
            "--no-media-info",
            "--action",
            "move",
            "-f",
            &format,
        ])
        .unwrap();
        assert!(out.contains("[MOVE] "), "{out}");
        assert!(out.contains("2 renamed, 1 skipped, 0 failed"), "{out}");
        assert!(
            lib.join("Dark")
                .join("Season 01")
                .join("Dark S01E01.mkv")
                .exists()
        );
        assert!(!input.join("Dark.S01E02.mkv").exists());
    }

    #[test]
    fn existing_target_is_skipped() {
        let dir = library();
        let input = dir.path().join("in");
        fs::write(input.join("Dark S01E02.mkv"), b"y").unwrap();
        let out = run_args(&[
            "rename",
            s(&input.join("Dark.S01E02.mkv")),
            "--no-media-info",
            "--action",
            "copy",
            "-f",
            "{n} {s00e00}",
        ])
        .unwrap();
        assert!(out.contains("already exists"), "{out}");
        assert!(out.contains("0 renamed, 1 skipped"), "{out}");
    }

    #[test]
    fn explain_lists_empty_blocks_and_media_warnings() {
        let dir = library();
        let input = dir.path().join("in").join("Dark.S01E02.mkv");
        let out = run_args(&[
            "rename",
            s(&input),
            "--ffprobe",
            "definitely-not-a-program-xyz",
            "--explain",
            "-f",
            "{n}{'_'+vf}",
        ])
        .unwrap();
        assert!(
            out.contains("! media info unavailable: cannot run"),
            "{out}"
        );
        assert!(
            out.contains("empty {'_'+vf}: binding 'vf' is not defined"),
            "{out}"
        );
    }

    #[test]
    fn no_media_files() {
        let dir = tempfile::tempdir().unwrap();
        let out = run_args(&["rename", s(dir.path()), "-f", "{n}"]).unwrap();
        assert_eq!(out, "No media files found.\n");
    }

    #[test]
    fn invalid_format_and_action() {
        let dir = tempfile::tempdir().unwrap();
        assert!(
            run_args(&["rename", s(dir.path()), "-f", "{n"])
                .unwrap_err()
                .to_string()
                .contains("unclosed")
        );
        assert!(run_args(&["rename", s(dir.path()), "-f", "{n}", "--action", "delete"]).is_err());
        assert!(
            run_args(&["rename", "-f", "{n}"]).is_err(),
            "inputs are required"
        );
    }

    #[test]
    fn labels() {
        use super::label;
        use mediasort_application::rename::RenameAction;
        assert_eq!(label(RenameAction::Test), "TEST");
        assert_eq!(label(RenameAction::Move), "MOVE");
        assert_eq!(label(RenameAction::Copy), "COPY");
        assert_eq!(label(RenameAction::HardLink), "LINK");
    }

    #[test]
    fn hardlink_failure_is_reported() {
        let dir = library();
        let input = dir.path().join("in").join("Dark.S01E02.mkv");
        // A target inside a file (not a folder) cannot be created.
        let blocker = dir.path().join("blocker");
        fs::write(&blocker, b"file").unwrap();
        let format = format!("{}/{{n}}", s(&blocker).replace('\\', "/"));
        let out = run_args(&[
            "rename",
            s(&input),
            "--no-media-info",
            "--action",
            "hardlink",
            "-f",
            &format,
        ])
        .unwrap();
        assert!(out.contains("[FAIL] "), "{out}");
        assert!(out.contains("0 renamed, 0 skipped, 1 failed"), "{out}");
    }

    #[test]
    fn format_and_ffprobe_come_from_settings() {
        let dir = library();
        let input = dir.path().join("in").join("Dark.S01E02.mkv");
        let config = dir.path().join("config.toml");
        fs::write(
            &config,
            "[formats]
series = '{n} [{s00e00}]{\"_\"+vf}'
[ffprobe]
path = 'no-such-ffprobe-xyz'
",
        )
        .unwrap();
        let out = run_with_config(&config, &["rename", s(&input)]).unwrap();
        assert!(out.contains("Dark [S01E02].mkv"), "{out}");
        assert!(
            out.contains("no-such-ffprobe-xyz"),
            "ffprobe path from settings: {out}"
        );
        assert!(out.contains("Offline: no TMDb API key set"), "{out}");
    }

    #[test]
    fn offline_flag_skips_tmdb_and_note() {
        let dir = library();
        let input = dir.path().join("in").join("Dark.S01E02.mkv");
        let config = dir.path().join("config.toml");
        fs::write(
            &config,
            "[tmdb]
api_key = 'some-key'
",
        )
        .unwrap();
        let out = run_with_config(
            &config,
            &["rename", s(&input), "--offline", "--no-media-info"],
        )
        .unwrap();
        assert!(
            out.contains("Dark - S01E02 - .mkv") || out.contains("1 to rename"),
            "{out}"
        );
        assert!(!out.contains("Offline:"), "{out}");
    }

    #[test]
    fn invalid_settings_file_is_an_error() {
        let dir = tempfile::tempdir().unwrap();
        let config = dir.path().join("config.toml");
        fs::write(&config, "[broken").unwrap();
        let err = run_with_config(&config, &["rename", s(dir.path())]).unwrap_err();
        assert!(err.to_string().contains("invalid settings"), "{err}");
    }

    #[test]
    fn movies_use_movie_format() {
        let dir = library();
        let input = dir.path().join("in");
        fs::write(input.join("Inception.2010.1080p.BluRay.x264-GRP.mkv"), b"x").unwrap();
        let out = run_args(&[
            "rename",
            s(&input),
            "--no-media-info",
            "-f",
            "{n} {s00e00}",
            "-m",
            "{ny}",
        ])
        .unwrap();
        assert!(out.contains("Inception (2010).mkv"), "{out}");
        assert!(out.contains("Dark S01E01.mkv"), "{out}");
        assert!(out.contains("3 to rename, 1 skipped"), "{out}");
    }

    #[test]
    fn movie_format_defaults_to_settings() {
        let dir = library();
        let input = dir.path().join("in").join("Movie.Name.2010.CD2.avi");
        fs::write(&input, b"x").unwrap();
        let out = run_args(&["rename", s(&input), "--no-media-info", "--separator", "/"]).unwrap();
        assert!(
            out.contains("Movie Name (2010)/Movie Name (2010) CD2.avi"),
            "{out}"
        );
        let err = run_args(&["rename", s(&input), "-m", "{n"]).unwrap_err();
        assert!(err.to_string().contains("unclosed"), "{err}");
    }
}
