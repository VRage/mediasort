//! `mediasort shell install|uninstall`: the "mediasort" submenu in the Explorer context menu
//! (Windows, current user only: `HKEY_CURRENT_USER\Software\Classes`, no admin rights needed).

use std::io::Write;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use clap::Subcommand;
use mediasort_application::archive::ARCHIVE_EXTENSIONS;
use mediasort_application::media_files::{AUDIO_EXTENSIONS, VIDEO_EXTENSIONS};

#[derive(Subcommand, Debug)]
pub enum ShellCommand {
    /// Add the "mediasort" submenu to the context menu of folders and video files
    Install {
        /// Only print the registry entries
        #[arg(long)]
        dry_run: bool,
    },
    /// Remove the submenu again
    Uninstall,
}

/// Registry keys below `HKEY_CURRENT_USER\Software\Classes` that hold the menus.
pub const ROOTS: &[&str] = &[
    r"Directory\shell\mediasort",
    r"Directory\Background\shell\mediasort",
    r"*\shell\mediasort",
    r"*\shell\mediasort.music",
    r"*\shell\mediasort.archive",
];

/// One registry key with its string values (`""` is the default value).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RegKey {
    pub path: String,
    pub values: Vec<(&'static str, String)>,
}

/// Which entries a menu has.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Target {
    Folder,
    Video,
    Audio,
    /// RAR, ZIP, 7z: like a folder, it may hold any kind of media.
    Archive,
}

fn applies_to(extensions: &[&str]) -> String {
    extensions
        .iter()
        .map(|e| format!("System.FileExtension:=.{e}"))
        .collect::<Vec<_>>()
        .join(" OR ")
}

/// All keys of the menus. `cli`/`gui` are the full paths of `mediasort.exe` and `mediasortw.exe`;
/// `config` is passed on when it is not the default settings file.
pub fn menu_keys(cli: &Path, gui: &Path, config: Option<&Path>) -> Vec<RegKey> {
    let config_arg = config
        .map(|c| format!(" --config \"{}\"", c.display()))
        .unwrap_or_default();
    let icon = format!("\"{}\",0", gui.display());
    let cli = format!("\"{}\"{config_arg}", cli.display());
    let gui = format!("\"{}\"{config_arg}", gui.display());
    let sort = |kind: &str, target: &str| {
        format!("{cli} rename \"{target}\" --as {kind} --action move --confirm --pause")
    };

    let menus = [
        (ROOTS[0], Target::Folder),
        (ROOTS[1], Target::Folder),
        (ROOTS[2], Target::Video),
        (ROOTS[3], Target::Audio),
        (ROOTS[4], Target::Archive),
    ];
    let mut keys = Vec::new();
    for (root, menu) in menus {
        let target = if menu == Target::Folder { "%V" } else { "%1" };
        let mut values = vec![
            ("MUIVerb", "mediasort".to_string()),
            ("SubCommands", String::new()),
            ("Icon", icon.clone()),
        ];
        match menu {
            Target::Video => values.push(("AppliesTo", applies_to(VIDEO_EXTENSIONS))),
            Target::Audio => values.push(("AppliesTo", applies_to(AUDIO_EXTENSIONS))),
            Target::Archive => values.push(("AppliesTo", applies_to(ARCHIVE_EXTENSIONS))),
            Target::Folder => {}
        }
        keys.push(RegKey {
            path: root.to_string(),
            values,
        });
        let video = menu != Target::Audio;
        let audio = menu != Target::Video;
        let mut entries = Vec::new();
        if video {
            entries.push(("1series", "Sort as series", sort("series", target)));
            entries.push(("2movie", "Sort as movie", sort("movie", target)));
        }
        if audio {
            entries.push(("3music", "Sort as music", sort("music", target)));
        }
        if matches!(menu, Target::Folder | Target::Archive) {
            entries.push(("4auto", "Sort automatically", sort("auto", target)));
        }
        entries.push((
            "5open",
            "Open in mediasort",
            format!("{gui} open \"{target}\""),
        ));
        if menu == Target::Folder {
            entries.push((
                "6watch",
                "Add to watcher",
                format!("{gui} watch-add \"{target}\""),
            ));
        }
        for (id, label, command) in entries {
            let entry = format!(r"{root}\shell\{id}");
            keys.push(RegKey {
                path: entry.clone(),
                values: vec![("MUIVerb", label.to_string())],
            });
            keys.push(RegKey {
                path: format!(r"{entry}\command"),
                values: vec![("", command)],
            });
        }
    }
    keys
}

/// `mediasort.exe` and `mediasortw.exe` (next to it).
fn executables() -> Result<(PathBuf, PathBuf)> {
    let cli = std::env::current_exe().context("cannot find mediasort.exe")?;
    let gui = cli.with_file_name(if cfg!(windows) {
        "mediasortw.exe"
    } else {
        "mediasortw"
    });
    Ok((cli, gui))
}

pub fn run(command: &ShellCommand, config: Option<&Path>, out: &mut dyn Write) -> Result<()> {
    match command {
        ShellCommand::Install { dry_run } => {
            let (cli, gui) = executables()?;
            let keys = menu_keys(&cli, &gui, config);
            if *dry_run {
                for key in &keys {
                    writeln!(out, r"[HKEY_CURRENT_USER\Software\Classes\{}]", key.path)?;
                    for (name, value) in &key.values {
                        let name = if name.is_empty() { "@" } else { name };
                        writeln!(out, "  {name} = {value}")?;
                    }
                }
                return Ok(());
            }
            registry::install(&keys)?;
            writeln!(
                out,
                "Installed the \"mediasort\" context menu for folders and video files."
            )?;
            if !gui.exists() {
                writeln!(
                    out,
                    "  ! {} is missing: \"Open in mediasort\" and \"Add to watcher\" need it next to mediasort.exe.",
                    gui.display()
                )?;
            }
            writeln!(
                out,
                "  On Windows 11 it is under \"Show more options\". Remove it with: mediasort shell uninstall"
            )?;
        }
        ShellCommand::Uninstall => {
            registry::uninstall()?;
            writeln!(out, "Removed the \"mediasort\" context menu.")?;
        }
    }
    Ok(())
}

#[cfg(windows)]
mod registry {
    use super::{ROOTS, RegKey};
    use anyhow::{Context, Result};
    use winreg::RegKey as Key;
    use winreg::enums::HKEY_CURRENT_USER;

    fn classes() -> Result<Key> {
        Key::predef(HKEY_CURRENT_USER)
            .open_subkey_with_flags(r"Software\Classes", winreg::enums::KEY_ALL_ACCESS)
            .context(r"cannot open HKEY_CURRENT_USER\Software\Classes")
    }

    pub fn install(keys: &[RegKey]) -> Result<()> {
        uninstall()?;
        let classes = classes()?;
        for key in keys {
            let (k, _) = classes
                .create_subkey(&key.path)
                .with_context(|| format!("cannot create {}", key.path))?;
            for (name, value) in &key.values {
                k.set_value(name, value)
                    .with_context(|| format!("cannot write {}\\{name}", key.path))?;
            }
        }
        Ok(())
    }

    pub fn uninstall() -> Result<()> {
        let classes = classes()?;
        for root in ROOTS {
            match classes.delete_subkey_all(root) {
                Ok(()) => {}
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => return Err(e).with_context(|| format!("cannot remove {root}")),
            }
        }
        Ok(())
    }
}

#[cfg(not(windows))]
mod registry {
    use super::*;

    pub fn install(_: &[RegKey]) -> Result<()> {
        anyhow::bail!("the context menu is only available on Windows")
    }

    pub fn uninstall() -> Result<()> {
        anyhow::bail!("the context menu is only available on Windows")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn keys() -> Vec<RegKey> {
        menu_keys(
            Path::new(r"C:\Tools\mediasort.exe"),
            Path::new(r"C:\Tools\mediasortw.exe"),
            None,
        )
    }

    fn command(keys: &[RegKey], path: &str) -> String {
        keys.iter()
            .find(|k| k.path == path)
            .unwrap_or_else(|| panic!("{path} missing"))
            .values[0]
            .1
            .clone()
    }

    #[test]
    fn folder_menu() {
        let keys = keys();
        let root = &keys[0];
        assert_eq!(root.path, r"Directory\shell\mediasort");
        assert!(root.values.contains(&("SubCommands", String::new())));
        assert!(
            root.values
                .contains(&("Icon", r#""C:\Tools\mediasortw.exe",0"#.to_string()))
        );
        assert_eq!(
            command(&keys, r"Directory\shell\mediasort\shell\1series\command"),
            r#""C:\Tools\mediasort.exe" rename "%V" --as series --action move --confirm --pause"#
        );
        assert_eq!(
            command(&keys, r"Directory\shell\mediasort\shell\5open\command"),
            r#""C:\Tools\mediasortw.exe" open "%V""#
        );
        assert_eq!(
            command(
                &keys,
                r"Directory\Background\shell\mediasort\shell\6watch\command"
            ),
            r#""C:\Tools\mediasortw.exe" watch-add "%V""#
        );
        assert_eq!(
            command(&keys, r"Directory\shell\mediasort\shell\2movie"),
            "Sort as movie"
        );
    }

    #[test]
    fn archive_menu_sorts_like_a_folder() {
        let keys = keys();
        let root = keys
            .iter()
            .find(|k| k.path == r"*\shell\mediasort.archive")
            .unwrap();
        let applies = &root
            .values
            .iter()
            .find(|(n, _)| *n == "AppliesTo")
            .unwrap()
            .1;
        assert!(
            applies.starts_with(
                "System.FileExtension:=.rar OR System.FileExtension:=.zip OR System.FileExtension:=.7z OR "
            ),
            "{applies}"
        );
        assert!(applies.ends_with("System.FileExtension:=.zst"), "{applies}");
        assert_eq!(
            command(&keys, r"*\shell\mediasort.archive\shell\4auto\command"),
            r#""C:\Tools\mediasort.exe" rename "%1" --as auto --action move --confirm --pause"#
        );
        for id in ["1series", "2movie", "3music", "5open"] {
            let path = format!(r"*\shell\mediasort.archive\shell\{id}");
            assert!(keys.iter().any(|k| k.path == path), "{id}");
        }
        assert!(
            !keys
                .iter()
                .any(|k| k.path == r"*\shell\mediasort.archive\shell\6watch")
        );
    }

    #[test]
    fn video_file_menu() {
        let keys = keys();
        let root = keys
            .iter()
            .find(|k| k.path == r"*\shell\mediasort")
            .unwrap();
        let applies = &root
            .values
            .iter()
            .find(|(n, _)| *n == "AppliesTo")
            .unwrap()
            .1;
        assert!(
            applies.contains("System.FileExtension:=.mkv OR "),
            "{applies}"
        );
        assert_eq!(
            command(&keys, r"*\shell\mediasort\shell\1series\command"),
            r#""C:\Tools\mediasort.exe" rename "%1" --as series --action move --confirm --pause"#
        );
        assert!(
            !keys
                .iter()
                .any(|k| k.path == r"*\shell\mediasort\shell\6watch"),
            "files cannot be watched"
        );
        assert!(
            !keys
                .iter()
                .any(|k| k.path == r"*\shell\mediasort\shell\3music"),
            "no music entry for videos"
        );
    }

    #[test]
    fn audio_file_and_folder_music_entries() {
        let keys = keys();
        let root = keys
            .iter()
            .find(|k| k.path == r"*\shell\mediasort.music")
            .unwrap();
        let applies = &root
            .values
            .iter()
            .find(|(n, _)| *n == "AppliesTo")
            .unwrap()
            .1;
        assert!(applies.contains("System.FileExtension:=.flac"), "{applies}");
        assert!(!applies.contains(".mkv"), "{applies}");
        assert_eq!(
            command(&keys, r"*\shell\mediasort.music\shell\3music\command"),
            r#""C:\Tools\mediasort.exe" rename "%1" --as music --action move --confirm --pause"#
        );
        assert!(
            !keys
                .iter()
                .any(|k| k.path.starts_with(r"*\shell\mediasort.music\shell\1series")),
            "no series entry for audio files"
        );
        assert_eq!(
            command(&keys, r"Directory\shell\mediasort\shell\3music\command"),
            r#""C:\Tools\mediasort.exe" rename "%V" --as music --action move --confirm --pause"#
        );
    }

    #[test]
    fn custom_config_is_passed_on() {
        let keys = menu_keys(
            Path::new(r"C:\m.exe"),
            Path::new(r"C:\mw.exe"),
            Some(Path::new(r"D:\my config.toml")),
        );
        assert_eq!(
            command(&keys, r"Directory\shell\mediasort\shell\5open\command"),
            r#""C:\mw.exe" --config "D:\my config.toml" open "%V""#
        );
        assert!(
            keys[0]
                .values
                .contains(&("Icon", r#""C:\mw.exe",0"#.to_string()))
        );
    }

    #[test]
    fn dry_run_prints_entries() {
        let mut out = Vec::new();
        run(&ShellCommand::Install { dry_run: true }, None, &mut out).unwrap();
        let out = String::from_utf8(out).unwrap();
        assert!(out.contains(r"[HKEY_CURRENT_USER\Software\Classes\Directory\shell\mediasort]"));
        assert!(out.contains("@ = "));
    }
}
