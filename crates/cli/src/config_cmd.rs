//! `mediasort config`: show and edit the settings file.

use std::io::Write;
use std::path::Path;

use anyhow::Result;
use clap::Subcommand;
use mediasort_infra::settings;

#[derive(Subcommand, Debug)]
pub enum ConfigCommand {
    /// Print the location of the settings file
    Path,
    /// Create a commented settings file with the defaults
    Init {
        /// Overwrite an existing file
        #[arg(long)]
        force: bool,
    },
    /// Print the effective settings (API keys masked)
    Show,
    /// Change one setting, e.g. `config set tmdb.api_key <KEY>`
    Set {
        /// general.language, general.localize, formats.series, formats.movie, tmdb.api_key,
        /// ffprobe.path, web.listen, web.password … (`mediasort config show` lists them)
        key: String,
        /// New value (general.localize: comma-separated, e.g. "de,fr")
        value: String,
    },
    /// Add a watched folder with the default options (Watcher tab; `mediasort serve` starts it
    /// at its next start, the Watcher tab right away)
    AddFolder { folder: std::path::PathBuf },
}

pub fn run(command: &ConfigCommand, path: &Path, out: &mut dyn Write) -> Result<()> {
    match command {
        ConfigCommand::Path => writeln!(out, "{}", path.display())?,
        ConfigCommand::Init { force } => {
            settings::init(path, *force)?;
            writeln!(out, "Created {}", path.display())?;
        }
        ConfigCommand::Show => {
            let current = settings::load(path)?;
            if path.exists() {
                writeln!(out, "# {}", path.display())?;
            } else {
                writeln!(out, "# {} does not exist, showing defaults", path.display())?;
            }
            write!(out, "{}", current.to_masked_toml())?;
        }
        ConfigCommand::Set { key, value } => {
            settings::set(path, key, value)?;
            // Never echo secrets.
            writeln!(out, "Set {key} in {}", path.display())?;
        }
        ConfigCommand::AddFolder { folder } => {
            let folder = std::path::absolute(folder)?;
            let shown = folder.display().to_string();
            if settings::add_watch_folder(path, &shown)? {
                writeln!(out, "Watching {shown}")?;
            } else {
                writeln!(out, "{shown} is already watched")?;
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use crate::commands::{Cli, run};
    use clap::Parser;
    use std::path::Path;

    fn run_with(config: &Path, args: &[&str]) -> anyhow::Result<String> {
        let cli = Cli::try_parse_from(
            ["mediasort", "--config", config.to_str().unwrap()]
                .into_iter()
                .chain(args.iter().copied()),
        )?;
        let mut out = Vec::new();
        run(cli, &mut out)?;
        Ok(String::from_utf8(out)?)
    }

    #[test]
    fn path_init_show_set() {
        let dir = tempfile::tempdir().unwrap();
        let config = dir.path().join("mediasort").join("config.toml");

        assert_eq!(
            run_with(&config, &["config", "path"]).unwrap().trim(),
            config.display().to_string()
        );
        assert!(
            run_with(&config, &["config", "show"])
                .unwrap()
                .contains("does not exist, showing defaults")
        );

        assert!(
            run_with(&config, &["config", "init"])
                .unwrap()
                .starts_with("Created ")
        );
        assert!(
            run_with(&config, &["config", "init"])
                .unwrap_err()
                .to_string()
                .contains("already exists")
        );
        assert!(run_with(&config, &["config", "init", "--force"]).is_ok());

        let out = run_with(&config, &["config", "set", "tmdb.api_key", "abcdefgh1234"]).unwrap();
        assert!(out.starts_with("Set tmdb.api_key in "), "{out}");
        assert!(!out.contains("abcdefgh"), "key is not echoed");

        let shown = run_with(&config, &["config", "show"]).unwrap();
        assert!(shown.contains("****1234"), "{shown}");
        assert!(!shown.contains("abcdefgh"), "{shown}");
        assert!(shown.contains("language = \"en\""), "{shown}");

        assert!(
            run_with(&config, &["config", "set", "nope", "x"])
                .unwrap_err()
                .to_string()
                .contains("unknown key")
        );
    }

    #[test]
    fn add_folder() {
        let dir = tempfile::tempdir().unwrap();
        let config = dir.path().join("c.toml");
        let folder = dir.path().join("in");
        let f = folder.to_str().unwrap();
        let out = run_with(&config, &["config", "add-folder", f]).unwrap();
        assert!(out.starts_with("Watching "), "{out}");
        let out = run_with(&config, &["config", "add-folder", f]).unwrap();
        assert!(out.contains("already watched"), "{out}");
        let watchers = mediasort_infra::settings::load(&config).unwrap().watchers;
        assert_eq!(watchers.len(), 1);
        assert_eq!(watchers[0].folder, f);
    }

    #[test]
    fn config_option_is_global() {
        let dir = tempfile::tempdir().unwrap();
        let config = dir.path().join("c.toml");
        let cli = Cli::try_parse_from([
            "mediasort",
            "config",
            "path",
            "--config",
            config.to_str().unwrap(),
        ])
        .unwrap();
        let mut out = Vec::new();
        run(cli, &mut out).unwrap();
        assert_eq!(
            String::from_utf8(out).unwrap().trim(),
            config.display().to_string()
        );
    }
}
