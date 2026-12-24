//! [`HistoryStore`] as a JSON-lines file (`history.jsonl` next to the settings): one record per
//! line, only ever appended. Lines that cannot be read are skipped.

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

use mediasort_application::history::{HistoryFile, HistoryRecord, HistoryRun, HistoryStore};
use mediasort_application::ports::PortError;
use mediasort_application::rename::RenameAction;
use serde_json::{Value, json};

#[derive(Debug, Clone)]
pub struct JsonlHistoryStore {
    path: PathBuf,
}

impl JsonlHistoryStore {
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self { path: path.into() }
    }

    /// `history.jsonl` in the folder of the settings file.
    pub fn next_to(config_path: &Path) -> Self {
        let dir = config_path.parent().unwrap_or(Path::new("."));
        Self::new(dir.join("history.jsonl"))
    }

    pub fn path(&self) -> &Path {
        &self.path
    }
}

fn path_text(p: &Path) -> String {
    p.display().to_string()
}

fn to_json(record: &HistoryRecord) -> Value {
    match record {
        HistoryRecord::Run(run) => json!({
            "type": "run",
            "id": run.id,
            "time": run.time,
            "action": run.action.as_str(),
            "origin": run.origin,
            "files": run.files.iter()
                .map(|f| {
                    let mut file = json!({ "from": path_text(&f.from), "to": path_text(&f.to) });
                    if let Some(aside) = &f.replaced {
                        file["replaced"] = json!(path_text(aside));
                    }
                    file
                })
                .collect::<Vec<_>>(),
            "created": run.created.iter().map(|d| path_text(d)).collect::<Vec<_>>(),
        }),
        HistoryRecord::Generated { run, files } => json!({
            "type": "generated",
            "run": run,
            "files": files.iter().map(|f| path_text(f)).collect::<Vec<_>>(),
        }),
        HistoryRecord::Edited { run, files } => json!({
            "type": "edited",
            "run": run,
            "files": files.iter()
                .map(|(file, original)| {
                    json!({ "file": path_text(file), "original": path_text(original) })
                })
                .collect::<Vec<_>>(),
        }),
        HistoryRecord::Undo { run, time } => json!({ "type": "undo", "run": run, "time": time }),
    }
}

fn from_json(value: &Value) -> Option<HistoryRecord> {
    match value.get("type")?.as_str()? {
        "run" => Some(HistoryRecord::Run(HistoryRun {
            id: value.get("id")?.as_u64()?,
            time: value.get("time")?.as_u64()?,
            action: value
                .get("action")?
                .as_str()?
                .parse::<RenameAction>()
                .ok()?,
            origin: value.get("origin")?.as_str()?.to_string(),
            files: value
                .get("files")?
                .as_array()?
                .iter()
                .map(|f| {
                    Some(HistoryFile {
                        from: PathBuf::from(f.get("from")?.as_str()?),
                        to: PathBuf::from(f.get("to")?.as_str()?),
                        replaced: f.get("replaced").and_then(Value::as_str).map(PathBuf::from),
                    })
                })
                .collect::<Option<Vec<_>>>()?,
            created: value
                .get("created")
                .and_then(Value::as_array)
                .map(|dirs| {
                    dirs.iter()
                        .filter_map(Value::as_str)
                        .map(PathBuf::from)
                        .collect()
                })
                .unwrap_or_default(),
            generated: vec![],
            edited: vec![],
            undone: None,
        })),
        "generated" => Some(HistoryRecord::Generated {
            run: value.get("run")?.as_u64()?,
            files: value
                .get("files")?
                .as_array()?
                .iter()
                .filter_map(Value::as_str)
                .map(PathBuf::from)
                .collect(),
        }),
        "edited" => Some(HistoryRecord::Edited {
            run: value.get("run")?.as_u64()?,
            files: value
                .get("files")?
                .as_array()?
                .iter()
                .filter_map(|f| {
                    let path = |key| f.get(key).and_then(Value::as_str).map(PathBuf::from);
                    path("file").zip(path("original"))
                })
                .collect(),
        }),
        "undo" => Some(HistoryRecord::Undo {
            run: value.get("run")?.as_u64()?,
            time: value.get("time")?.as_u64()?,
        }),
        _ => None,
    }
}

impl HistoryStore for JsonlHistoryStore {
    fn append(&self, record: &HistoryRecord) -> Result<(), PortError> {
        let fail = |e: std::io::Error| PortError(format!("{}: {e}", self.path.display()));
        if let Some(dir) = self.path.parent().filter(|d| !d.as_os_str().is_empty()) {
            fs::create_dir_all(dir).map_err(fail)?;
        }
        let mut line = to_json(record).to_string();
        line.push('\n');
        fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.path)
            .and_then(|mut f| f.write_all(line.as_bytes()))
            .map_err(fail)
    }

    fn load(&self) -> Result<Vec<HistoryRecord>, PortError> {
        let text = match fs::read_to_string(&self.path) {
            Ok(t) => t,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(e) => return Err(PortError(format!("{}: {e}", self.path.display()))),
        };
        Ok(text
            .lines()
            .filter_map(|line| serde_json::from_str::<Value>(line).ok())
            .filter_map(|v| from_json(&v))
            .collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn records_survive_a_round_trip_and_bad_lines_are_skipped() {
        let dir = tempfile::tempdir().unwrap();
        let store = JsonlHistoryStore::next_to(&dir.path().join("sub").join("config.toml"));
        assert_eq!(store.load().unwrap(), vec![]);
        let run = HistoryRecord::Run(HistoryRun {
            id: 7,
            time: 1_700_000_000,
            action: RenameAction::HardLink,
            origin: "watcher".into(),
            files: vec![HistoryFile {
                from: r"D:\in\Dark ü.mkv".into(),
                to: r"\\NAS\tv\Dark\Dark ü.mkv".into(),
                replaced: Some(r"\\NAS\tv\Dark\.mediasort-replaced\Dark ü.mkv".into()),
            }],
            created: vec![r"\\NAS\tv\Dark".into()],
            generated: vec![],
            edited: vec![],
            undone: None,
        });
        store.append(&run).unwrap();
        let mut file = fs::OpenOptions::new()
            .append(true)
            .open(store.path())
            .unwrap();
        file.write_all(b"not json\n{\"type\":\"other\"}\n").unwrap();
        let undo = HistoryRecord::Undo { run: 7, time: 5 };
        store.append(&undo).unwrap();
        let generated = HistoryRecord::Generated {
            run: 7,
            files: vec![r"\\NAS\tv\Dark\Dark.m3u".into()],
        };
        store.append(&generated).unwrap();
        let edited = HistoryRecord::Edited {
            run: 7,
            files: vec![(
                "/fotos/ü.jpg".into(),
                "/config/photo-originals/1-0.orig".into(),
            )],
        };
        store.append(&edited).unwrap();
        assert_eq!(store.load().unwrap(), vec![run, undo, generated, edited]);
        assert!(store.path().ends_with("sub/history.jsonl"));
    }
}
