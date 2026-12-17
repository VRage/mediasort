//! `mediasort rename`: composes the real adapters and runs the rename use case.
//! The composition (formats, resolvers, inspector) is shared with `mediasort watch`.

use std::io::{BufRead, Write};
use std::path::{Path, PathBuf};

use anyhow::{Result, anyhow};
use clap::Args;
use mediasort_application::history::HistoryService;
use mediasort_application::ports::PhotoEdit;
use mediasort_application::postprocess::{PostReport, kept_folders};
use mediasort_application::rename::{ExecResult, PlanItem, PlanOutcome, RenameAction};
use mediasort_bootstrap::{Kind, Overrides, Setup};
use mediasort_infra::LocalFileSystem;
use mediasort_infra::settings::Settings;

use crate::commands::{FormatSource, describe, read_format};

/// Options shared by `rename` and `watch`.
#[derive(Args, Debug)]
pub struct ProcessArgs {
    #[command(flatten)]
    pub source: FormatSource,

    /// Movie format expression (default: formats.movie from the settings)
    #[arg(short = 'm', long, conflicts_with = "movie_format_file")]
    pub movie_format: Option<String>,

    /// Read the movie format from a file
    #[arg(short = 'M', long, value_name = "FILE")]
    pub movie_format_file: Option<PathBuf>,

    /// Music format expression (default: formats.music from the settings)
    #[arg(long, conflicts_with = "music_format_file")]
    pub music_format: Option<String>,

    /// Read the music format from a file
    #[arg(long, value_name = "FILE")]
    pub music_format_file: Option<PathBuf>,

    /// Photo format expression, used with `--as photo` (default: formats.photo from the settings)
    #[arg(long)]
    pub photo_format: Option<String>,

    /// Photo mode: keywords added to every renamed photo, comma-separated
    #[arg(long, value_name = "TAGS")]
    pub photo_tags: Option<String>,

    /// Photo mode: remove the GPS position from renamed photos
    #[arg(long)]
    pub remove_location: bool,

    /// Photo mode: remove serial numbers, owner, maker notes … (date and camera stay)
    #[arg(long)]
    pub remove_private: bool,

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
    /// When the target exists: skip, better (replace it when the new file is better) or replace
    /// (default: rename.conflict from the settings)
    #[arg(long, value_parser = ["skip", "better", "replace"])]
    pub conflict: Option<String>,
    /// Target drive for {drive} in the formats (default: the first of drives.paths)
    #[arg(long)]
    pub drive: Option<String>,
    /// Set from the settings file's folder, not on the command line.
    #[arg(skip)]
    pub cache_dir: Option<PathBuf>,
}

#[derive(Args, Debug)]
pub struct RenameArgs {
    /// Files or folders (folders are searched recursively)
    #[arg(required = true)]
    pub inputs: Vec<PathBuf>,

    #[command(flatten)]
    pub process: ProcessArgs,

    /// test (only show), move, copy or hardlink
    #[arg(long, default_value = "test", value_parser = parse_action)]
    pub action: RenameAction,

    /// Which files: auto (episodes, movies, music), series, movie, music or photo (photos and
    /// videos by the time they were taken)
    #[arg(long = "as", value_name = "KIND", default_value = "auto", value_parser = parse_kind)]
    pub kind: Kind,

    /// Show the plan first and ask before applying the action
    #[arg(long)]
    pub confirm: bool,

    /// Wait for Enter at the end (for windows opened from the Explorer context menu)
    #[arg(long)]
    pub pause: bool,
}

fn parse_kind(value: &str) -> Result<Kind, String> {
    value.parse()
}

pub(crate) fn parse_action(value: &str) -> Result<RenameAction, String> {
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

/// Composition root: command line options over settings.
pub(crate) fn compose(args: &ProcessArgs, kind: Kind, settings: &Settings) -> Result<Setup> {
    compose_with(settings, &overrides(args, kind)?)
}

/// Composes with ready overrides; format errors point at the faulty part.
pub(crate) fn compose_with(settings: &Settings, overrides: &Overrides) -> Result<Setup> {
    mediasort_bootstrap::compose(settings, overrides)
        .map_err(|e| anyhow!("{} format: {}", e.kind, describe(&e.format, &e.error)))
}

/// The command line options as overrides of the settings.
pub(crate) fn overrides(args: &ProcessArgs, kind: Kind) -> Result<Overrides> {
    Ok(Overrides {
        series_format: read_format(
            args.source.format.as_ref(),
            args.source.format_file.as_ref(),
        )?,
        movie_format: read_format(args.movie_format.as_ref(), args.movie_format_file.as_ref())?,
        music_format: read_format(args.music_format.as_ref(), args.music_format_file.as_ref())?,
        photo_format: args.photo_format.clone(),
        photo_edit: PhotoEdit {
            remove_location: args.remove_location,
            remove_private: args.remove_private,
            tags: mediasort_bootstrap::split_tags(args.photo_tags.as_deref().unwrap_or_default()),
        },
        ffprobe: args.ffprobe.clone(),
        offline: args.offline,
        no_media_info: args.no_media_info,
        separator: args.separator,
        kind,
        cache_dir: args.cache_dir.clone(),
        conflict: args.conflict.clone(),
        drive: args.drive.clone(),
    })
}

pub fn run(
    args: &RenameArgs,
    settings: &Settings,
    history: Option<&HistoryService>,
    input: &mut dyn BufRead,
    out: &mut dyn Write,
) -> Result<()> {
    let result = run_inner(args, settings, history, input, out);
    if args.pause {
        if let Err(e) = &result {
            writeln!(out, "error: {e:#}")?;
        }
        write!(
            out,
            "
Press Enter to close."
        )?;
        out.flush()?;
        let mut line = String::new();
        input.read_line(&mut line)?;
    }
    result
}

fn run_inner(
    args: &RenameArgs,
    settings: &Settings,
    history: Option<&HistoryService>,
    input: &mut dyn BufRead,
    out: &mut dyn Write,
) -> Result<()> {
    let setup = compose(&args.process, args.kind, settings)?;
    let inputs: Vec<PathBuf> = args.inputs.iter().map(|p| repair_quoted(p)).collect();
    let plan = setup.service.plan(&inputs, &setup.formats, &setup.options);
    let kept = kept_folders(&LocalFileSystem, &inputs);
    if plan.is_empty() {
        writeln!(out, "No media files found.")?;
        return Ok(());
    }
    if let Some(note) = setup.note {
        writeln!(out, "{note}")?;
    }
    let confirm = args.confirm && args.action != RenameAction::Test;
    let first = if confirm {
        RenameAction::Test
    } else {
        args.action
    };
    let created = history.map(|h| h.missing_dirs(&plan)).unwrap_or_default();
    let results = setup.service.execute(&plan, first);
    let recorded = if confirm {
        None
    } else {
        record(history, first, &results, created.clone(), out)?
    };
    let mut counts = Counts::default();
    for (item, result) in plan.iter().zip(&results) {
        write_item(
            out,
            "",
            item,
            result,
            first,
            args.process.explain,
            &mut counts,
        )?;
    }
    let reports = setup.post.run(plan.iter().zip(&results), first, &kept);
    remember_generated(history, recorded, &reports);
    write_post(out, "", &reports)?;
    writeln!(out)?;
    if confirm {
        writeln!(
            out,
            "{} to rename, {} skipped",
            counts.renamed, counts.skipped
        )?;
        if counts.renamed == 0 {
            return Ok(());
        }
        write!(
            out,
            "{} {} file(s)? [y/N] ",
            verb(args.action),
            counts.renamed
        )?;
        out.flush()?;
        let mut answer = String::new();
        input.read_line(&mut answer)?;
        if !matches!(
            answer.trim().to_ascii_lowercase().as_str(),
            "y" | "yes" | "j" | "ja"
        ) {
            writeln!(out, "Cancelled, nothing was changed.")?;
            return Ok(());
        }
        let results = setup.service.execute(&plan, args.action);
        let recorded = record(history, args.action, &results, created, out)?;
        let mut done = Counts::default();
        for (item, result) in plan.iter().zip(&results) {
            match result {
                ExecResult::Done { .. } => done.renamed += 1,
                ExecResult::Planned { .. } | ExecResult::Skipped { .. } => {
                    if let (PlanOutcome::Rename { .. }, ExecResult::Skipped { source, reason }) =
                        (&item.outcome, result)
                    {
                        done.skipped += 1;
                        writeln!(out, "[SKIP] {}: {reason}", source.display())?;
                    }
                }
                ExecResult::Failed {
                    source,
                    target,
                    error,
                } => {
                    done.failed += 1;
                    writeln!(
                        out,
                        "[FAIL] {} -> {}: {error}",
                        source.display(),
                        target.display()
                    )?;
                }
            }
        }
        let reports = setup
            .post
            .run(plan.iter().zip(&results), args.action, &kept);
        remember_generated(history, recorded, &reports);
        write_post(out, "", &reports)?;
        writeln!(
            out,
            "{} renamed, {} skipped, {} failed",
            done.renamed, done.skipped, done.failed
        )?;
        return Ok(());
    }
    let verb = if args.action == RenameAction::Test {
        "to rename"
    } else {
        "renamed"
    };
    writeln!(
        out,
        "{} {verb}, {} skipped, {} failed",
        counts.renamed, counts.skipped, counts.failed
    )?;
    if args.action == RenameAction::Test && counts.renamed > 0 {
        writeln!(
            out,
            "Test mode: nothing was changed. Use --action move|copy|hardlink to apply."
        )?;
    }
    Ok(())
}

/// Stores the run in the history and tells how to undo it.
fn record(
    history: Option<&HistoryService>,
    action: RenameAction,
    results: &[ExecResult],
    created: Vec<PathBuf>,
    out: &mut dyn Write,
) -> Result<Option<u64>> {
    let Some(history) = history else {
        return Ok(None);
    };
    match history.record(action, "cli", results, created) {
        Ok(Some(id)) => {
            writeln!(out, "Saved in the history; undo with: mediasort undo {id}")?;
            Ok(Some(id))
        }
        Ok(None) => Ok(None),
        Err(e) => {
            writeln!(out, "! could not record this run in the history: {e}")?;
            Ok(None)
        }
    }
}

/// Lets undo delete what post-processing created (playlists …).
fn remember_generated(history: Option<&HistoryService>, run: Option<u64>, reports: &[PostReport]) {
    if let (Some(history), Some(run)) = (history, run) {
        let _ = history.add_generated(
            run,
            mediasort_application::postprocess::created_files(reports),
        );
    }
}

/// Prints what the post-processing steps did.
pub(crate) fn write_post(out: &mut dyn Write, prefix: &str, reports: &[PostReport]) -> Result<()> {
    for r in reports {
        let tag = if r.ok { "[POST]" } else { "[POST FAILED]" };
        writeln!(
            out,
            "{prefix}{tag} {} {}: {}",
            r.category, r.step, r.message
        )?;
    }
    Ok(())
}

fn verb(action: RenameAction) -> &'static str {
    match action {
        RenameAction::Move => "Move",
        RenameAction::Copy => "Copy",
        RenameAction::HardLink => "Hard-link",
        RenameAction::Test => "Test",
    }
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Counts {
    pub renamed: usize,
    pub skipped: usize,
    pub failed: usize,
}

/// Prints one planned/executed file; `prefix` goes before the first line (e.g. a time stamp).
pub(crate) fn write_item(
    out: &mut dyn Write,
    prefix: &str,
    item: &PlanItem,
    result: &ExecResult,
    action: RenameAction,
    explain: bool,
    counts: &mut Counts,
) -> Result<()> {
    match result {
        ExecResult::Planned { source, target } | ExecResult::Done { source, target, .. } => {
            counts.renamed += 1;
            writeln!(out, "{prefix}[{}] {}", label(action), source.display())?;
            writeln!(out, "    -> {}", target.display())?;
            if let PlanOutcome::Rename {
                replaces: Some(why),
                ..
            } = &item.outcome
            {
                writeln!(out, "    ! {why}")?;
            }
            if let ExecResult::Done {
                replaced: Some(aside),
                ..
            } = result
            {
                writeln!(out, "    ! the old file is kept in {}", aside.display())?;
            }
        }
        ExecResult::Skipped { source, reason } => {
            counts.skipped += 1;
            writeln!(out, "{prefix}[SKIP] {}: {reason}", source.display())?;
        }
        ExecResult::Failed {
            source,
            target,
            error,
        } => {
            counts.failed += 1;
            writeln!(
                out,
                "{prefix}[FAIL] {} -> {}: {error}",
                source.display(),
                target.display()
            )?;
        }
    }
    for warning in &item.warnings {
        writeln!(out, "    ! {warning}")?;
    }
    if explain {
        if let PlanOutcome::Rename { failures, .. } = &item.outcome {
            for failure in failures {
                writeln!(out, "    empty {{{}}}: {}", failure.source, failure.error)?;
            }
        }
    }
    Ok(())
}

/// Explorer passes a drive root as `"D:\"`; the backslash escapes the closing quote and the
/// program receives `D:"`. Turns that back into `D:\`.
pub fn repair_quoted(path: &Path) -> PathBuf {
    let text = path.to_string_lossy();
    match text.strip_suffix('"') {
        Some(rest) => PathBuf::from(format!("{rest}\\")),
        None => path.to_path_buf(),
    }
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

    fn run_input(input: &str, args: &[&str]) -> anyhow::Result<String> {
        let none = std::env::temp_dir()
            .join("mediasort-no-such-dir-7f3a")
            .join("config.toml");
        let cli = Cli::try_parse_from(
            ["mediasort", "--config", none.to_str().unwrap()]
                .into_iter()
                .chain(args.iter().copied()),
        )?;
        let mut out = Vec::new();
        let result = crate::commands::run_io(
            cli,
            &mut std::io::Cursor::new(input.as_bytes().to_vec()),
            &mut out,
        );
        let text = String::from_utf8(out)?;
        result.map(|()| text)
    }

    #[test]
    fn confirm_asks_before_moving() {
        let dir = library();
        let input = dir.path().join("in").join("Dark.S01E02.mkv");
        let lib = dir.path().join("lib");
        let format = format!("{}/{{n}} {{s00e00}}", s(&lib).replace('\\', "/"));
        let args = [
            "rename",
            s(&input),
            "--no-media-info",
            "--offline",
            "--action",
            "move",
            "--confirm",
            "-f",
            &format,
        ];
        let out = run_input("n\n", &args).unwrap();
        assert!(
            out.contains("[TEST] ") && out.contains("Move 1 file(s)? [y/N]"),
            "{out}"
        );
        assert!(out.contains("Cancelled"), "{out}");
        assert!(input.exists());

        let out = run_input("j\n", &args).unwrap();
        assert!(out.contains("1 renamed, 0 skipped, 0 failed"), "{out}");
        assert!(lib.join("Dark S01E02.mkv").exists());
    }

    #[test]
    fn repairs_drive_root_from_explorer() {
        assert_eq!(
            super::repair_quoted(Path::new(r#"D:""#)),
            std::path::PathBuf::from(r"D:\")
        );
        assert_eq!(
            super::repair_quoted(Path::new("D:/a")),
            std::path::PathBuf::from("D:/a")
        );
    }

    #[test]
    fn kind_filters_files() {
        let dir = library();
        let input = dir.path().join("in");
        fs::write(input.join("Inception.2010.1080p.mkv"), b"x").unwrap();
        let out = run_args(&[
            "rename",
            s(&input),
            "--no-media-info",
            "--as",
            "movie",
            "-m",
            "{ny}",
        ])
        .unwrap();
        assert!(out.contains("Inception (2010).mkv"), "{out}");
        assert_eq!(out.matches("-> ").count(), 1, "{out}");
        assert!(out.contains("1 to rename, 3 skipped"), "{out}");
        let out = run_args(&[
            "rename",
            s(&input),
            "--no-media-info",
            "--as",
            "series",
            "-f",
            "{n} {s00e00}",
        ])
        .unwrap();
        assert!(out.contains("2 to rename, 2 skipped"), "{out}");
        assert!(run_args(&["rename", s(&input), "--as", "books"]).is_err());
    }

    #[test]
    fn pause_waits_and_shows_errors() {
        let dir = tempfile::tempdir().unwrap();
        let out = run_input("\n", &["rename", s(dir.path()), "--pause", "-f", "{n}"]).unwrap();
        assert!(
            out.contains("No media files found.") && out.contains("Press Enter to close."),
            "{out}"
        );
        let dir2 = library();
        let err = run_input(
            "\n",
            &["rename", s(&dir2.path().join("in")), "--pause", "-f", "{n"],
        );
        assert!(err.is_err());
    }
}
