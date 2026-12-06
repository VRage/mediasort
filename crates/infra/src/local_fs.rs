use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use mediasort_application::ports::{Clock, FileStat, FileSystem, ProgressFn};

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
        self.move_file_with_progress(from, to, &mut |_, _| {})
    }

    fn copy_file(&self, from: &Path, to: &Path) -> io::Result<()> {
        self.copy_file_with_progress(from, to, &mut |_, _| {})
    }

    fn move_file_with_progress(
        &self,
        from: &Path,
        to: &Path,
        progress: ProgressFn<'_>,
    ) -> io::Result<()> {
        copy::move_file(from, to, progress)
    }

    fn copy_file_with_progress(
        &self,
        from: &Path,
        to: &Path,
        progress: ProgressFn<'_>,
    ) -> io::Result<()> {
        copy::copy_file(from, to, progress)
    }

    fn hard_link(&self, from: &Path, to: &Path) -> io::Result<()> {
        fs::hard_link(from, to)
    }

    fn write_file(&self, path: &Path, contents: &[u8]) -> io::Result<()> {
        fs::write(path, contents)
    }

    fn remove_file(&self, path: &Path) -> io::Result<()> {
        fs::remove_file(path)
    }

    fn remove_dir(&self, path: &Path) -> io::Result<()> {
        fs::remove_dir(path)
    }

    fn touch(&self, path: &Path) -> io::Result<()> {
        self.set_modified(path, std::time::SystemTime::now())
    }

    fn set_modified(&self, path: &Path, time: std::time::SystemTime) -> io::Result<()> {
        fs::File::options()
            .write(true)
            .open(path)?
            .set_modified(time)
    }

    #[cfg(unix)]
    fn set_mode(&self, path: &Path, mode: u32) -> io::Result<()> {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(mode))
    }

    #[cfg(not(unix))]
    fn set_mode(&self, _path: &Path, _mode: u32) -> io::Result<()> {
        Ok(())
    }
}

/// Copying with progress. Windows: `CopyFileExW` / `MoveFileWithProgressW` (as fast as Explorer,
/// server-side copies on SMB shares); elsewhere a buffered copy that keeps the modification time.
/// Never overwrites an existing target.
#[cfg(windows)]
mod copy {
    use std::ffi::c_void;
    use std::io;
    use std::os::windows::ffi::OsStrExt;
    use std::path::Path;

    use mediasort_application::ports::ProgressFn;
    use windows_sys::Win32::Foundation::HANDLE;
    use windows_sys::Win32::Storage::FileSystem::{
        COPY_FILE_FAIL_IF_EXISTS, CopyFileExW, LPPROGRESS_ROUTINE_CALLBACK_REASON,
        MOVEFILE_COPY_ALLOWED, MoveFileWithProgressW, PROGRESS_CANCEL, PROGRESS_CONTINUE,
    };

    /// Wide, NUL-terminated path; long paths get the `\\?\` prefix.
    /// Wide, NUL-terminated path; long absolute paths get the `\\?\` prefix (verbatim paths
    /// need backslashes).
    fn wide(path: &Path) -> Vec<u16> {
        let text = path.as_os_str().to_string_lossy();
        let verbatim =
            (text.len() > 240 && path.is_absolute() && !text.starts_with(r"\\?\")).then(|| {
                let back = text.replace('/', r"\");
                match back.strip_prefix(r"\\") {
                    Some(unc) => format!(r"\\?\UNC\{unc}"),
                    None => format!(r"\\?\{back}"),
                }
            });
        match verbatim {
            Some(v) => std::ffi::OsStr::new(&v).encode_wide().chain([0]).collect(),
            None => path.as_os_str().encode_wide().chain([0]).collect(),
        }
    }

    unsafe extern "system" fn report(
        total: i64,
        done: i64,
        _stream_size: i64,
        _stream_done: i64,
        _stream: u32,
        _reason: LPPROGRESS_ROUTINE_CALLBACK_REASON,
        _source: HANDLE,
        _target: HANDLE,
        data: *const c_void,
    ) -> u32 {
        // SAFETY: `data` is the `&mut ProgressFn` passed by `with_progress` below; it outlives the call.
        let progress = unsafe { &mut *(data as *mut ProgressFn<'_>) };
        let call = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            progress(done.max(0) as u64, total.max(0) as u64)
        }));
        if call.is_ok() {
            PROGRESS_CONTINUE
        } else {
            PROGRESS_CANCEL
        }
    }

    fn check(ok: i32) -> io::Result<()> {
        if ok != 0 {
            Ok(())
        } else {
            Err(io::Error::last_os_error())
        }
    }

    pub fn copy_file(from: &Path, to: &Path, mut progress: ProgressFn<'_>) -> io::Result<()> {
        let (from, to) = (wide(from), wide(to));
        let data = &mut progress as *mut ProgressFn<'_> as *const c_void;
        // SAFETY: valid NUL-terminated paths; `data` points to `progress`, alive for the whole call.
        check(unsafe {
            CopyFileExW(
                from.as_ptr(),
                to.as_ptr(),
                Some(report),
                data,
                std::ptr::null_mut(),
                COPY_FILE_FAIL_IF_EXISTS,
            )
        })
    }

    pub fn move_file(from: &Path, to: &Path, mut progress: ProgressFn<'_>) -> io::Result<()> {
        let (from, to) = (wide(from), wide(to));
        let data = &mut progress as *mut ProgressFn<'_> as *const c_void;
        // SAFETY: as in `copy_file`.
        check(unsafe {
            MoveFileWithProgressW(
                from.as_ptr(),
                to.as_ptr(),
                Some(report),
                data,
                MOVEFILE_COPY_ALLOWED,
            )
        })
    }
}

#[cfg(not(windows))]
mod copy {
    use std::fs;
    use std::io::{self, Read, Write};
    use std::path::Path;

    use mediasort_application::ports::ProgressFn;

    const CHUNK: usize = 4 * 1024 * 1024;

    pub fn copy_file(from: &Path, to: &Path, progress: ProgressFn<'_>) -> io::Result<()> {
        let mut source = fs::File::open(from)?;
        let meta = source.metadata()?;
        let total = meta.len();
        let mut target = fs::File::options().write(true).create_new(true).open(to)?;
        let result = (|| {
            let mut buf = vec![0u8; CHUNK];
            let mut done = 0u64;
            progress(0, total);
            loop {
                let n = source.read(&mut buf)?;
                if n == 0 {
                    break;
                }
                target.write_all(&buf[..n])?;
                done += n as u64;
                progress(done, total);
            }
            target.flush()?;
            target.set_permissions(meta.permissions())?;
            if let Ok(modified) = meta.modified() {
                target.set_modified(modified)?;
            }
            Ok(())
        })();
        if result.is_err() {
            drop(target);
            let _ = fs::remove_file(to);
        }
        result
    }

    pub fn move_file(from: &Path, to: &Path, progress: ProgressFn<'_>) -> io::Result<()> {
        if to.exists() {
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                format!("{} already exists", to.display()),
            ));
        }
        match fs::rename(from, to) {
            Ok(()) => Ok(()),
            Err(rename_error) => {
                if !from.exists() {
                    return Err(rename_error);
                }
                copy_file(from, to, progress)?;
                fs::remove_file(from)
            }
        }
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
    fn copy_reports_progress_and_never_overwrites() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("big.mkv");
        let data: Vec<u8> = (0..5_000_000u32).map(|i| (i % 251) as u8).collect();
        fs::write(&source, &data).unwrap();
        let target = dir.path().join("copy.mkv");
        let mut calls = Vec::new();
        LocalFileSystem
            .copy_file_with_progress(&source, &target, &mut |done, total| {
                calls.push((done, total))
            })
            .unwrap();
        assert_eq!(fs::read(&target).unwrap(), data);
        assert_eq!(calls.last(), Some(&(5_000_000, 5_000_000)), "{calls:?}");
        assert!(calls.windows(2).all(|w| w[0].0 <= w[1].0), "monotonic");

        fs::write(dir.path().join("taken.mkv"), b"keep").unwrap();
        assert!(
            LocalFileSystem
                .copy_file(&source, &dir.path().join("taken.mkv"))
                .is_err()
        );
        assert_eq!(fs::read(dir.path().join("taken.mkv")).unwrap(), b"keep");
        assert!(
            LocalFileSystem
                .move_file(&source, &dir.path().join("taken.mkv"))
                .is_err()
        );
        assert!(source.exists(), "a failed move keeps the source");
    }

    #[test]
    fn move_renames_into_new_folders() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("a.mkv");
        fs::write(&source, b"abc").unwrap();
        let target = dir.path().join("sub").join("b.mkv");
        fs::create_dir_all(target.parent().unwrap()).unwrap();
        LocalFileSystem
            .move_file_with_progress(&source, &target, &mut |_, _| {})
            .unwrap();
        assert!(!source.exists());
        assert_eq!(fs::read(&target).unwrap(), b"abc");
    }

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

    #[test]
    fn modification_time_and_mode() {
        let dir = setup();
        let file = dir.path().join("a.mkv");
        let time = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_512_129_600);
        LocalFileSystem.set_modified(&file, time).unwrap();
        assert_eq!(LocalFileSystem.stat(&file).unwrap().modified, Some(time));
        LocalFileSystem.set_mode(&file, 0o640).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&file).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o640);
        }
    }
}
