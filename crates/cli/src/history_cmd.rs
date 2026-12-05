//! `mediasort history` and `mediasort undo`.

use std::io::{BufRead, Write};

use anyhow::{Result, anyhow};
use clap::Args;
use mediasort_application::history::{HistoryRun, HistoryService, UndoStatus};

#[derive(Args, Debug)]
pub struct HistoryArgs {
    /// Show at most this many runs
    #[arg(short = 'n', long, default_value_t = 20)]
    pub limit: usize,
    /// List every file of each run
    #[arg(short, long)]
    pub files: bool,
}

#[derive(Args, Debug)]
pub struct UndoArgs {
    /// History entry to undo (default: the latest run that was not undone)
    pub id: Option<u64>,
    /// Do not ask before undoing
    #[arg(short, long)]
    pub yes: bool,
}

/// Local time of a history entry, e.g. `2026-12-05 11:20`.
fn when(seconds: u64) -> String {
    chrono::DateTime::from_timestamp(seconds as i64, 0)
        .map(|t| {
            t.with_timezone(&chrono::Local)
                .format("%Y-%m-%d %H:%M")
                .to_string()
        })
        .unwrap_or_default()
}

fn headline(run: &HistoryRun) -> String {
    format!(
        "{}  {}  {} {} file(s) via {}{}",
        run.id,
        when(run.time),
        run.action.as_str(),
        run.files.len(),
        run.origin,
        if run.undone.is_some() {
            "  [undone]"
        } else {
            ""
        }
    )
}

pub fn list(history: &HistoryService, args: &HistoryArgs, out: &mut dyn Write) -> Result<()> {
    let runs = history.list().map_err(|e| anyhow!("{e}"))?;
    if runs.is_empty() {
        writeln!(out, "The history is empty.")?;
    }
    for run in runs.iter().take(args.limit) {
        writeln!(out, "{}", headline(run))?;
        if args.files {
            for f in &run.files {
                writeln!(out, "    {} -> {}", f.from.display(), f.to.display())?;
            }
        }
    }
    Ok(())
}

pub fn undo(
    history: &HistoryService,
    args: &UndoArgs,
    input: &mut dyn BufRead,
    out: &mut dyn Write,
) -> Result<()> {
    let runs = history.list().map_err(|e| anyhow!("{e}"))?;
    let run = match args.id {
        Some(id) => runs
            .iter()
            .find(|r| r.id == id)
            .ok_or_else(|| anyhow!("there is no history entry {id}"))?,
        None => runs
            .iter()
            .find(|r| r.undone.is_none())
            .ok_or_else(|| anyhow!("nothing to undo"))?,
    };
    writeln!(out, "{}", headline(run))?;
    for f in &run.files {
        writeln!(out, "    {} -> {}", f.from.display(), f.to.display())?;
    }
    if !args.yes {
        write!(out, "Undo this run? [y/N] ")?;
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
    }
    let results = history.undo(run.id).map_err(|e| anyhow!(e))?;
    let mut reverted = 0;
    for r in &results {
        match &r.status {
            UndoStatus::Restored | UndoStatus::Removed => reverted += 1,
            UndoStatus::Skipped(m) => writeln!(out, "[SKIP] {}: {m}", r.file.to.display())?,
            UndoStatus::Failed(m) => writeln!(out, "[FAIL] {}: {m}", r.file.to.display())?,
        }
    }
    writeln!(out, "{reverted} of {} file(s) undone.", results.len())?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use crate::commands::Cli;
    use clap::Parser;
    use std::fs;
    use std::path::Path;

    fn run(config: &Path, input: &str, args: &[&str]) -> anyhow::Result<String> {
        let cli = Cli::try_parse_from(
            ["mediasort", "--config", config.to_str().unwrap()]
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
    fn rename_is_recorded_and_can_be_undone() {
        let dir = tempfile::tempdir().unwrap();
        let config = dir.path().join("config.toml");
        let input = dir.path().join("in");
        fs::create_dir_all(&input).unwrap();
        fs::write(input.join("Dark.S01E02.mkv"), b"x").unwrap();
        let lib = dir.path().join("lib");
        let format = format!(
            "{}/{{n}}/{{n}} {{s00e00}}",
            lib.display().to_string().replace('\\', "/")
        );
        let args = [
            "rename",
            input.to_str().unwrap(),
            "--no-media-info",
            "--offline",
            "--action",
            "move",
            "-f",
            &format,
        ];
        let out = run(&config, "", &args).unwrap();
        assert!(out.contains("undo with: mediasort undo"), "{out}");
        assert!(lib.join("Dark").join("Dark S01E02.mkv").exists());

        let out = run(&config, "", &["history", "--files"]).unwrap();
        assert!(out.contains("move 1 file(s) via cli"), "{out}");
        assert!(out.contains("Dark S01E02.mkv"), "{out}");

        let out = run(&config, "n\n", &["undo"]).unwrap();
        assert!(out.contains("Cancelled"), "{out}");
        assert!(lib.join("Dark").join("Dark S01E02.mkv").exists());

        let out = run(&config, "", &["undo", "--yes"]).unwrap();
        assert!(out.contains("1 of 1 file(s) undone."), "{out}");
        assert!(input.join("Dark.S01E02.mkv").exists());
        assert!(!lib.exists(), "created folders are removed again");

        let out = run(&config, "", &["history"]).unwrap();
        assert!(out.contains("[undone]"), "{out}");
        assert!(
            run(&config, "", &["undo", "--yes"]).is_err(),
            "nothing left"
        );
    }
}
