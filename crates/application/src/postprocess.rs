//! Use case: steps that run after files were renamed – built-in ones (playlists, time stamps)
//! and user scripts. Each category (series, movie, music) has its own list of steps.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use crate::media_files::{MediaKind, media_kind};
use crate::ports::{FileSystem, ScriptRunner};
use crate::rename::{Category, ExecResult, PlanItem, RenameAction};

/// A step that comes with mediasort.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Builtin {
    pub id: &'static str,
    pub label: &'static str,
    pub description: &'static str,
}

pub const BUILTINS: &[Builtin] = &[
    Builtin {
        id: "playlist",
        label: "Create playlist",
        description: "Writes <folder>.m3u into every target folder, listing all its audio files \
                      (video files for series and movies), also those of earlier runs.",
    },
    Builtin {
        id: "touch",
        label: "Update time stamp",
        description: "Sets the modification time of the new files to now, \
                      so media servers list them as new.",
    },
];

/// A script written by the user; it runs on the system shell (PowerShell on Windows, sh elsewhere).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct UserScript {
    pub name: String,
    pub command: String,
}

/// Which steps run for which category, and the user scripts they can refer to by name.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct PostConfig {
    pub series: Vec<String>,
    pub movie: Vec<String>,
    pub music: Vec<String>,
    pub scripts: Vec<UserScript>,
}

impl PostConfig {
    /// Step ids (built-in id or script name) of a category, in order.
    pub fn steps(&self, category: Category) -> &[String] {
        match category {
            Category::Series => &self.series,
            Category::Movie => &self.movie,
            Category::Music => &self.music,
        }
    }

    pub fn script(&self, name: &str) -> Option<&UserScript> {
        self.scripts.iter().find(|s| s.name == name)
    }

    /// Script names must be unique, non-empty and differ from the built-in ids;
    /// every selected step must exist.
    pub fn validate(&self) -> Result<(), String> {
        let mut names = BTreeSet::new();
        for script in &self.scripts {
            let name = script.name.trim();
            if name.is_empty() {
                return Err("a script needs a name".into());
            }
            if name != script.name {
                return Err(format!(
                    "script name '{}' starts or ends with spaces",
                    script.name
                ));
            }
            if BUILTINS.iter().any(|b| b.id.eq_ignore_ascii_case(name)) {
                return Err(format!("'{name}' is the name of a built-in step"));
            }
            if !names.insert(name.to_lowercase()) {
                return Err(format!("there are two scripts named '{name}'"));
            }
            if script.command.trim().is_empty() {
                return Err(format!("script '{name}' is empty"));
            }
        }
        for category in Category::ALL {
            for step in self.steps(category) {
                if !is_builtin(step) && self.script(step).is_none() {
                    return Err(format!("{category} post-processing: unknown step '{step}'"));
                }
            }
        }
        Ok(())
    }
}

fn is_builtin(id: &str) -> bool {
    BUILTINS.iter().any(|b| b.id == id)
}

/// What one step did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PostReport {
    pub category: Category,
    /// Built-in id or script name.
    pub step: String,
    pub ok: bool,
    pub message: String,
    /// Files the step created (not those it replaced); undo deletes them again.
    pub created: Vec<PathBuf>,
}

/// All files the steps created.
pub fn created_files(reports: &[PostReport]) -> Vec<PathBuf> {
    reports.iter().flat_map(|r| r.created.clone()).collect()
}

/// Runs the configured steps for the files a rename produced.
pub struct PostProcessor {
    fs: Arc<dyn FileSystem>,
    runner: Option<Arc<dyn ScriptRunner>>,
    config: PostConfig,
}

/// Script output shown in reports is cut after this many characters.
const MAX_OUTPUT: usize = 2000;

impl PostProcessor {
    pub fn new(fs: Arc<dyn FileSystem>, config: PostConfig) -> Self {
        Self {
            fs,
            runner: None,
            config,
        }
    }

    /// Enables user scripts.
    pub fn with_runner(mut self, runner: Arc<dyn ScriptRunner>) -> Self {
        self.runner = Some(runner);
        self
    }

    pub fn config(&self) -> &PostConfig {
        &self.config
    }

    /// Runs the steps of every category that has renamed files. Nothing runs in test mode.
    pub fn run<'a>(
        &self,
        executed: impl IntoIterator<Item = (&'a PlanItem, &'a ExecResult)>,
        action: RenameAction,
    ) -> Vec<PostReport> {
        if action == RenameAction::Test {
            return Vec::new();
        }
        let mut done: BTreeMap<Category, Vec<PathBuf>> = BTreeMap::new();
        for (item, result) in executed {
            if let (Some(category), ExecResult::Done { target, .. }) = (item.category, result) {
                done.entry(category).or_default().push(target.clone());
            }
        }
        let mut reports = Vec::new();
        for (category, files) in done {
            for step in self.config.steps(category) {
                let mut created = Vec::new();
                let outcome = match step.as_str() {
                    "playlist" => self.playlists(category, &files, &mut created),
                    "touch" => self.touch(&files),
                    name => self.script(name, category, action, &files),
                };
                let (ok, message) = match outcome {
                    Ok(message) => (true, message),
                    Err(message) => (false, message),
                };
                reports.push(PostReport {
                    category,
                    step: step.clone(),
                    ok,
                    message,
                    created,
                });
            }
        }
        reports
    }

    /// One `<folder>.m3u` per target folder with all audio (music) or video files in it.
    fn playlists(
        &self,
        category: Category,
        files: &[PathBuf],
        created: &mut Vec<PathBuf>,
    ) -> Result<String, String> {
        let wanted = if category == Category::Music {
            MediaKind::Audio
        } else {
            MediaKind::Video
        };
        let mut written = Vec::new();
        let mut errors = Vec::new();
        for dir in folders(files) {
            let Some(name) = dir.file_name().map(|n| n.to_string_lossy().into_owned()) else {
                continue;
            };
            let mut entries: Vec<String> = match self.fs.list_files(&dir, false) {
                Ok(list) => list
                    .iter()
                    .filter(|f| media_kind(f) == Some(wanted))
                    .filter_map(|f| f.file_name().map(|n| n.to_string_lossy().into_owned()))
                    .collect(),
                Err(e) => {
                    errors.push(format!("{}: {e}", dir.display()));
                    continue;
                }
            };
            entries.sort_by_key(|e| e.to_lowercase());
            let playlist = dir.join(format!("{name}.m3u"));
            let mut text = String::from("#EXTM3U\n");
            for entry in &entries {
                text.push_str(entry);
                text.push('\n');
            }
            let existed = self.fs.exists(&playlist);
            match self.fs.write_file(&playlist, text.as_bytes()) {
                Ok(()) if !existed => {
                    created.push(playlist.clone());
                    written.push(format!("{} ({} titles)", playlist.display(), entries.len()));
                }
                Ok(()) => {
                    written.push(format!("{} ({} titles)", playlist.display(), entries.len()))
                }
                Err(e) => errors.push(format!("{}: {e}", playlist.display())),
            }
        }
        if errors.is_empty() {
            Ok(written.join("; "))
        } else {
            Err(errors.join("; "))
        }
    }

    fn touch(&self, files: &[PathBuf]) -> Result<String, String> {
        let errors: Vec<String> = files
            .iter()
            .filter_map(|f| {
                self.fs
                    .touch(f)
                    .err()
                    .map(|e| format!("{}: {e}", f.display()))
            })
            .collect();
        if errors.is_empty() {
            Ok(format!("{} file(s) updated", files.len()))
        } else {
            Err(errors.join("; "))
        }
    }

    fn script(
        &self,
        name: &str,
        category: Category,
        action: RenameAction,
        files: &[PathBuf],
    ) -> Result<String, String> {
        let script = self
            .config
            .script(name)
            .ok_or_else(|| format!("unknown step '{name}'"))?;
        let runner = self
            .runner
            .as_ref()
            .ok_or("user scripts are not available here")?;
        let join = |paths: &mut dyn Iterator<Item = &Path>| {
            paths
                .map(|p| p.display().to_string())
                .collect::<Vec<_>>()
                .join("\n")
        };
        let env = [
            ("MEDIASORT_KIND", category.as_str().to_string()),
            ("MEDIASORT_ACTION", action.as_str().to_string()),
            (
                "MEDIASORT_FILES",
                join(&mut files.iter().map(PathBuf::as_path)),
            ),
            (
                "MEDIASORT_FOLDERS",
                join(&mut folders(files).iter().map(PathBuf::as_path)),
            ),
        ];
        runner
            .run(&script.command, &env)
            .map(|out| shorten(out.trim()))
            .map_err(|e| shorten(e.0.trim()))
    }
}

/// Distinct parent folders, sorted.
fn folders(files: &[PathBuf]) -> Vec<PathBuf> {
    files
        .iter()
        .filter_map(|f| f.parent().map(Path::to_path_buf))
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect()
}

fn shorten(text: &str) -> String {
    if text.chars().count() <= MAX_OUTPUT {
        return text.to_string();
    }
    let cut: String = text.chars().take(MAX_OUTPUT).collect();
    format!("{cut} …")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rename::PlanOutcome;
    use crate::testing::{InMemoryFileSystem, RecordingRunner};

    fn item(source: &str, target: &str, category: Option<Category>) -> (PlanItem, ExecResult) {
        (
            PlanItem {
                source: source.into(),
                outcome: PlanOutcome::Rename {
                    target: target.into(),
                    failures: vec![],
                },
                warnings: vec![],
                extra: category.is_none(),
                category,
                matched: None,
            },
            ExecResult::Done {
                source: source.into(),
                target: target.into(),
            },
        )
    }

    fn config(music: &[&str], movie: &[&str], scripts: &[(&str, &str)]) -> PostConfig {
        PostConfig {
            series: vec![],
            movie: movie.iter().map(|s| s.to_string()).collect(),
            music: music.iter().map(|s| s.to_string()).collect(),
            scripts: scripts
                .iter()
                .map(|(name, command)| UserScript {
                    name: name.to_string(),
                    command: command.to_string(),
                })
                .collect(),
        }
    }

    fn run(
        fs: &Arc<InMemoryFileSystem>,
        config: PostConfig,
        items: &[(PlanItem, ExecResult)],
        action: RenameAction,
    ) -> (Vec<PostReport>, Arc<RecordingRunner>) {
        let runner = Arc::new(RecordingRunner::default());
        let post = PostProcessor::new(fs.clone(), config).with_runner(runner.clone());
        let reports = post.run(items.iter().map(|(i, r)| (i, r)), action);
        (reports, runner)
    }

    #[test]
    fn playlist_lists_all_audio_files_of_each_target_folder() {
        let fs = Arc::new(InMemoryFileSystem::with_files(&[
            "/music/Queen/Opera/02 - b.flac",
            "/music/Queen/Opera/01 - A.mp3",
            "/music/Queen/Opera/10 - older run.mp3",
            "/music/Queen/Opera/cover.jpg",
            "/music/Queen/Opera/sub/x.mp3",
        ]));
        let items = [
            item(
                "/in/a.mp3",
                "/music/Queen/Opera/01 - A.mp3",
                Some(Category::Music),
            ),
            item(
                "/in/b.flac",
                "/music/Queen/Opera/02 - b.flac",
                Some(Category::Music),
            ),
            item("/in/cover.jpg", "/music/Queen/Opera/cover.jpg", None),
        ];
        let (reports, _) = run(
            &fs,
            config(&["playlist"], &[], &[]),
            &items,
            RenameAction::Copy,
        );
        assert_eq!(reports.len(), 1, "{reports:?}");
        assert!(reports[0].ok, "{reports:?}");
        assert_eq!(reports[0].category, Category::Music);
        assert!(
            reports[0].message.contains("Opera.m3u (3 titles)"),
            "{reports:?}"
        );
        assert_eq!(
            created_files(&reports),
            vec![PathBuf::from("/music/Queen/Opera/Opera.m3u")]
        );
        let (again, _) = run(
            &fs,
            config(&["playlist"], &[], &[]),
            &items,
            RenameAction::Copy,
        );
        assert!(
            again[0].created.is_empty(),
            "a replaced playlist is not new"
        );
        let contents = fs.contents.lock().unwrap();
        let text =
            String::from_utf8(contents[&PathBuf::from("/music/Queen/Opera/Opera.m3u")].clone())
                .unwrap();
        assert_eq!(
            text,
            "#EXTM3U\n01 - A.mp3\n02 - b.flac\n10 - older run.mp3\n"
        );
    }

    #[test]
    fn steps_follow_the_category_and_never_run_in_test_mode() {
        let fs = Arc::new(InMemoryFileSystem::with_files(&[
            "/movies/Dune (2024)/Dune (2024).mkv",
        ]));
        let items = [item(
            "/in/dune.mkv",
            "/movies/Dune (2024)/Dune (2024).mkv",
            Some(Category::Movie),
        )];
        let cfg = config(&["playlist"], &["touch", "playlist"], &[]);
        let (reports, _) = run(&fs, cfg.clone(), &items, RenameAction::Test);
        assert!(reports.is_empty());
        let (reports, _) = run(&fs, cfg, &items, RenameAction::Move);
        let steps: Vec<_> = reports.iter().map(|r| r.step.as_str()).collect();
        assert_eq!(steps, ["touch", "playlist"]);
        assert!(reports.iter().all(|r| r.ok), "{reports:?}");
        assert_eq!(
            *fs.touched.lock().unwrap(),
            vec![PathBuf::from("/movies/Dune (2024)/Dune (2024).mkv")]
        );
        let contents = fs.contents.lock().unwrap();
        assert_eq!(
            contents[&PathBuf::from("/movies/Dune (2024)/Dune (2024).m3u")],
            b"#EXTM3U\nDune (2024).mkv\n"
        );
    }

    #[test]
    fn scripts_get_the_files_in_the_environment() {
        let fs = Arc::new(InMemoryFileSystem::default());
        let items = [
            item("/in/a.mp3", "/m/A/1.mp3", Some(Category::Music)),
            item("/in/b.mp3", "/m/B/2.mp3", Some(Category::Music)),
            (
                PlanItem {
                    source: "/in/c.mp3".into(),
                    outcome: PlanOutcome::Skip(crate::rename::SkipReason::NoTags),
                    warnings: vec![],
                    extra: false,
                    category: None,
                    matched: None,
                },
                ExecResult::Skipped {
                    source: "/in/c.mp3".into(),
                    reason: "no tags".into(),
                },
            ),
        ];
        let cfg = config(
            &["Refresh", "Broken"],
            &[],
            &[("Refresh", "echo refresh"), ("Broken", "fail now")],
        );
        let (reports, runner) = run(&fs, cfg, &items, RenameAction::Copy);
        assert_eq!(reports.len(), 2);
        assert!(reports[0].ok);
        assert_eq!(reports[0].message, "ran");
        assert!(!reports[1].ok);
        assert_eq!(reports[1].message, "exit code 1: boom");
        let runs = runner.runs.lock().unwrap();
        assert_eq!(runs[0].0, "echo refresh");
        let env: BTreeMap<_, _> = runs[0].1.iter().cloned().collect();
        assert_eq!(env["MEDIASORT_KIND"], "music");
        assert_eq!(env["MEDIASORT_ACTION"], "copy");

        assert_eq!(env["MEDIASORT_FILES"].lines().count(), 2);
        assert_eq!(env["MEDIASORT_FOLDERS"].lines().count(), 2);
        assert!(env["MEDIASORT_FILES"].contains("1.mp3"));
    }

    #[test]
    fn scripts_need_a_runner_and_must_exist() {
        let fs = Arc::new(InMemoryFileSystem::default());
        let items = [item("/in/a.mp3", "/m/A/1.mp3", Some(Category::Music))];
        let post = PostProcessor::new(
            fs.clone(),
            config(&["Mine", "Gone"], &[], &[("Mine", "echo")]),
        );
        let reports = post.run(items.iter().map(|(i, r)| (i, r)), RenameAction::Move);
        assert_eq!(reports[0].message, "user scripts are not available here");
        assert_eq!(reports[1].message, "unknown step 'Gone'");
        assert!(reports.iter().all(|r| !r.ok));
    }

    #[test]
    fn validate_checks_names_and_steps() {
        assert!(
            config(&["playlist", "A"], &["touch"], &[("A", "x")])
                .validate()
                .is_ok()
        );
        let err = |c: PostConfig| c.validate().unwrap_err();
        assert_eq!(err(config(&[], &[], &[("", "x")])), "a script needs a name");
        assert!(err(config(&[], &[], &[(" A", "x")])).contains("spaces"));
        assert!(err(config(&[], &[], &[("Playlist", "x")])).contains("built-in"));
        assert!(err(config(&[], &[], &[("A", "x"), ("a", "y")])).contains("two scripts"));
        assert!(err(config(&[], &[], &[("A", " ")])).contains("empty"));
        assert_eq!(
            err(config(&[], &["B"], &[])),
            "movie post-processing: unknown step 'B'"
        );
    }

    #[test]
    fn long_output_is_shortened() {
        let long = "x".repeat(MAX_OUTPUT + 10);
        assert!(shorten(&long).ends_with(" …"));
        assert_eq!(shorten("short"), "short");
    }
}
