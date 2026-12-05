use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use mediasort_application::ports::{Clock, FileStat, FileSystem};

/// [`FileSystem`] port on the local disk (also network shares / UNC paths).
#[derive(Debug, Clone, Copy, Default)]
pub struct LocalFileSystem;

fn walk(dir: &Path, recursive: bool, out: &mut Vec<PathBuf>) -> io::Result<()> {
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let path = entry.path();
        let file_type = entry.file_type()?;
        if file_type.is_dir() {
            if recursive {
                walk(&path, recursive, out)?;
            }
        } else {
            out.push(path);
        }
    }
    Ok(())
}

impl FileSystem for LocalFileSystem {
    fn is_dir(&self, path: &Path) -> bool {
        path.is_dir()
    }

    fn exists(&self, path: &Path) -> bool {
        path.try_exists().unwrap_or(false)
    }

    fn stat(&self, path: &Path) -> io::Result<FileStat> {
        let meta = fs::metadata(path)?;
        Ok(FileStat {
            size: meta.len(),
            modified: meta.modified().ok(),
        })
    }

    fn list_files(&self, dir: &Path, recursive: bool) -> io::Result<Vec<PathBuf>> {
        let mut files = Vec::new();
        walk(dir, recursive, &mut files)?;
        files.sort();
        Ok(files)
    }

    fn create_dir_all(&self, path: &Path) -> io::Result<()> {
        fs::create_dir_all(path)
    }

    /// Renames; across drives / to a NAS it falls back to copy + delete.
    fn move_file(&self, from: &Path, to: &Path) -> io::Result<()> {
        match fs::rename(from, to) {
            Ok(()) => Ok(()),
            Err(rename_error) => {
                if !from.exists() {
                    return Err(rename_error);
                }
                fs::copy(from, to)?;
                fs::remove_file(from)
            }
        }
    }

    fn copy_file(&self, from: &Path, to: &Path) -> io::Result<()> {
        fs::copy(from, to).map(|_| ())
    }

    fn hard_link(&self, from: &Path, to: &Path) -> io::Result<()> {
        fs::hard_link(from, to)
    }

    fn write_file(&self, path: &Path, contents: &[u8]) -> io::Result<()> {
        fs::write(path, contents)
    }

    fn touch(&self, path: &Path) -> io::Result<()> {
        fs::File::options()
            .write(true)
            .open(path)?
            .set_modified(std::time::SystemTime::now())
    }
}

/// [`Clock`] port on the system time.
#[derive(Debug, Clone, Copy, Default)]
pub struct SystemClock;

impl Clock for SystemClock {
    fn now(&self) -> std::time::SystemTime {
        std::time::SystemTime::now()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stat_and_clock() {
        let dir = setup();
        let stat = LocalFileSystem.stat(&dir.path().join("a.mkv")).unwrap();
        assert_eq!(stat.size, 1);
        assert!(stat.modified.is_some());
        assert!(LocalFileSystem.stat(&dir.path().join("none")).is_err());
        assert!(SystemClock.now() > std::time::UNIX_EPOCH);
    }

    fn setup() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir_all(dir.path().join("sub")).unwrap();
        fs::write(dir.path().join("b.mkv"), b"b").unwrap();
        fs::write(dir.path().join("a.mkv"), b"a").unwrap();
        fs::write(dir.path().join("sub").join("c.mkv"), b"c").unwrap();
        dir
    }

    #[test]
    fn list_files_flat_and_recursive() {
        let dir = setup();
        let fs = LocalFileSystem;
        let flat = fs.list_files(dir.path(), false).unwrap();
        assert_eq!(
            flat,
            vec![dir.path().join("a.mkv"), dir.path().join("b.mkv")]
        );
        let all = fs.list_files(dir.path(), true).unwrap();
        assert_eq!(all.len(), 3);
        assert!(all.contains(&dir.path().join("sub").join("c.mkv")));
        assert!(fs.list_files(&dir.path().join("missing"), false).is_err());
    }

    #[test]
    fn is_dir_and_exists() {
        let dir = setup();
        let fs = LocalFileSystem;
        assert!(fs.is_dir(dir.path()));
        assert!(!fs.is_dir(&dir.path().join("a.mkv")));
        assert!(fs.exists(&dir.path().join("a.mkv")));
        assert!(!fs.exists(&dir.path().join("x.mkv")));
    }

    #[test]
    fn move_copy_link_and_create_dirs() {
        let dir = setup();
        let fs = LocalFileSystem;
        let target_dir = dir.path().join("out").join("deep");
        fs.create_dir_all(&target_dir).unwrap();

        fs.move_file(&dir.path().join("a.mkv"), &target_dir.join("a2.mkv"))
            .unwrap();
        assert!(!dir.path().join("a.mkv").exists());
        assert_eq!(std::fs::read(target_dir.join("a2.mkv")).unwrap(), b"a");

        fs.copy_file(&dir.path().join("b.mkv"), &target_dir.join("b2.mkv"))
            .unwrap();
        assert!(dir.path().join("b.mkv").exists());
        assert_eq!(std::fs::read(target_dir.join("b2.mkv")).unwrap(), b"b");

        fs.hard_link(&dir.path().join("b.mkv"), &target_dir.join("b3.mkv"))
            .unwrap();
        assert_eq!(std::fs::read(target_dir.join("b3.mkv")).unwrap(), b"b");
    }

    #[test]
    fn move_missing_file_fails() {
        let dir = setup();
        let result =
            LocalFileSystem.move_file(&dir.path().join("missing.mkv"), &dir.path().join("x.mkv"));
        assert!(result.is_err());
    }
}
