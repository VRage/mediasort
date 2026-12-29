//! What a photo, video or song looked like before its metadata was changed: only the bytes that differ
//! are kept (a few KB per file), so undo can put them back.

use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const MAGIC: &[u8; 8] = b"MSORIG01";
const EXTENSION: &str = "orig";
/// Originals are deleted after this time.
const MAX_AGE: Duration = Duration::from_secs(90 * 24 * 3600);

/// A part of a file that was changed: `old` was at `offset` where `new` is now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Change {
    pub offset: u64,
    pub old: Vec<u8>,
    pub new: Vec<u8>,
}

impl Change {
    /// The part between the common start and the common end; `None` when both are the same.
    pub fn between(old: &[u8], new: &[u8], offset: u64) -> Option<Self> {
        if old == new {
            return None;
        }
        let start = old.iter().zip(new).take_while(|(a, b)| a == b).count();
        let end = old[start..]
            .iter()
            .rev()
            .zip(new[start..].iter().rev())
            .take_while(|(a, b)| a == b)
            .count();
        Some(Self {
            offset: offset + start as u64,
            old: old[start..old.len() - end].to_vec(),
            new: new[start..new.len() - end].to_vec(),
        })
    }
}

/// Parts that differ, for files whose changes are far apart (tags at both ends of a song, or in
/// every page of it): long parts in between that are the same are left out.
pub fn differences(old: &[u8], new: &[u8]) -> Vec<Change> {
    let mut changes = Vec::new();
    collect(old, new, 0, &mut changes);
    changes
}

fn collect(old: &[u8], new: &[u8], offset: u64, changes: &mut Vec<Change>) {
    /// Smaller parts are kept as they are.
    const SMALL: usize = 1024;
    const ANCHOR: usize = 48;
    let Some(change) = Change::between(old, new, offset) else {
        return;
    };
    let (a, b) = (&change.old[..], &change.new[..]);
    if a.len() > SMALL && b.len() > SMALL {
        // A piece of the old data that is in the new data too splits the work in two.
        for at in [a.len() / 2, a.len() / 4, a.len() / 4 * 3, a.len() - ANCHOR] {
            let at = at.min(a.len() - ANCHOR);
            let anchor = &a[at..at + ANCHOR];
            if anchor.iter().all(|x| *x == anchor[0]) {
                continue;
            }
            if let Some(found) = b.windows(ANCHOR).position(|w| w == anchor) {
                collect(&a[..at], &b[..found], change.offset, changes);
                let after = change.offset + (found + ANCHOR) as u64;
                collect(&a[at + ANCHOR..], &b[found + ANCHOR..], after, changes);
                return;
            }
        }
    }
    changes.push(change);
}

/// Replaces the content of a file; it is never half written.
pub fn replace(path: &Path, data: &[u8]) -> io::Result<()> {
    let mut name = std::ffi::OsString::from(".");
    name.push(path.file_name().unwrap_or_default());
    name.push(".mediasort-tmp");
    let temp = path.with_file_name(name);
    let write = || {
        let mut file = File::create(&temp)?;
        file.write_all(data)?;
        file.sync_all()?;
        drop(file);
        if let Ok(meta) = fs::metadata(path) {
            let _ = fs::set_permissions(&temp, meta.permissions());
        }
        fs::rename(&temp, path)
    };
    write().inspect_err(|_| {
        let _ = fs::remove_file(&temp);
    })
}

/// Keeps `changes` of a file that has `len` bytes afterwards in `dir`; returns the file made.
pub fn keep(dir: &Path, len: u64, changes: &[Change]) -> io::Result<PathBuf> {
    static NUMBER: AtomicU64 = AtomicU64::new(0);
    fs::create_dir_all(dir)?;
    let millis = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis());
    let mut data = MAGIC.to_vec();
    data.extend(len.to_le_bytes());
    for c in changes {
        data.extend(c.offset.to_le_bytes());
        for part in [&c.old, &c.new] {
            data.extend((part.len() as u64).to_le_bytes());
            data.extend_from_slice(part);
        }
    }
    loop {
        let number = NUMBER.fetch_add(1, Ordering::Relaxed);
        let path = dir.join(format!("{millis}-{number}.{EXTENSION}"));
        match OpenOptions::new().write(true).create_new(true).open(&path) {
            Ok(mut file) => {
                file.write_all(&data)?;
                file.sync_all()?;
                return Ok(path);
            }
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        }
    }
}

fn read(path: &Path) -> io::Result<(u64, Vec<Change>)> {
    let data = fs::read(path)?;
    let damaged = || io::Error::other("the kept original data is damaged");
    let mut rest = data.strip_prefix(MAGIC).ok_or_else(damaged)?;
    fn take<'a>(rest: &mut &'a [u8], len: u64) -> Option<&'a [u8]> {
        let (part, after) = rest.split_at_checked(usize::try_from(len).ok()?)?;
        *rest = after;
        Some(part)
    }
    fn number(rest: &mut &[u8]) -> Option<u64> {
        Some(u64::from_le_bytes(take(rest, 8)?.try_into().ok()?))
    }
    let mut parse = || {
        let len = number(&mut rest)?;
        let mut changes = Vec::new();
        while !rest.is_empty() {
            let offset = number(&mut rest)?;
            let old = number(&mut rest)?;
            let old = take(&mut rest, old)?.to_vec();
            let new = number(&mut rest)?;
            let new = take(&mut rest, new)?.to_vec();
            changes.push(Change { offset, old, new });
        }
        Some((len, changes))
    };
    parse().ok_or_else(damaged)
}

/// Puts the original bytes back into `path`; refuses when the file was changed since.
pub fn restore(path: &Path, original: &Path) -> io::Result<()> {
    let (len, changes) = read(original)?;
    let mut file = OpenOptions::new().read(true).write(true).open(path)?;
    let modified = file.metadata()?.modified().ok();
    let mut unchanged = file.metadata()?.len() == len;
    for c in &changes {
        if !unchanged {
            break;
        }
        let mut now = vec![0; c.new.len()];
        file.seek(SeekFrom::Start(c.offset))?;
        unchanged = file.read_exact(&mut now).is_ok() && now == c.new;
    }
    if !unchanged {
        return Err(io::Error::other("the file was changed since"));
    }
    if changes.iter().all(|c| c.old.len() == c.new.len()) {
        write_in_place(&mut file, changes.iter().map(|c| (c.offset, &c.old[..])))?;
    } else {
        let mut data = Vec::new();
        file.seek(SeekFrom::Start(0))?;
        file.read_to_end(&mut data)?;
        for c in changes.iter().rev() {
            let start = c.offset as usize;
            data.splice(start..start + c.new.len(), c.old.iter().copied());
        }
        file.seek(SeekFrom::Start(0))?;
        file.write_all(&data)?;
        file.set_len(data.len() as u64)?;
    }
    if let Some(modified) = modified {
        let _ = file.set_modified(modified);
    }
    drop(file);
    let _ = fs::remove_file(original);
    Ok(())
}

pub fn write_in_place<'a>(
    file: &mut File,
    parts: impl Iterator<Item = (u64, &'a [u8])>,
) -> io::Result<()> {
    for (offset, bytes) in parts {
        file.seek(SeekFrom::Start(offset))?;
        file.write_all(bytes)?;
    }
    file.flush()
}

/// Deletes originals nobody asked for in three months.
pub fn forget_old(dir: &Path) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let old = entry
            .metadata()
            .and_then(|m| m.modified())
            .is_ok_and(|m| m.elapsed().is_ok_and(|age| age > MAX_AGE));
        if old && path.extension().is_some_and(|e| e == EXTENSION) {
            let _ = fs::remove_file(path);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_changed_file_gets_its_bytes_back() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.jpg");
        for (old, new) in [
            ("head GPS tail", "head tail"),
            ("head tail", "head tags tail"),
            ("abcabc", "abc"),
            ("same len", "sXme len"),
        ] {
            let change = Change::between(old.as_bytes(), new.as_bytes(), 0).unwrap();
            assert!(change.old.len() + change.new.len() < old.len() + new.len());
            let kept = keep(&dir.path().join("k"), new.len() as u64, &[change]).unwrap();
            fs::write(&path, new).unwrap();
            restore(&path, &kept).unwrap();
            assert_eq!(fs::read_to_string(&path).unwrap(), old);
            assert!(!kept.exists());
        }
        assert_eq!(Change::between(b"x", b"x", 0), None);
    }

    #[test]
    fn changes_far_apart_are_kept_apart() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.mp3");
        let mut seed = 1u32;
        let mut random = || {
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            seed as u8
        };
        let audio: Vec<u8> = (0..60_000).map(|_| random()).collect();
        let song = |head: &str, middle: &str, tail: &str| {
            let (a, b) = audio.split_at(20_000);
            [head.as_bytes(), a, middle.as_bytes(), b, tail.as_bytes()].concat()
        };
        let old = song("tags", "page 1", "TAG old");
        let new = song("many more tags", "page 2", "TAG new one");
        let changes = differences(&old, &new);
        let size: usize = changes.iter().map(|c| c.old.len() + c.new.len()).sum();
        assert!(size < 6000, "{size}");
        let kept = keep(dir.path(), new.len() as u64, &changes).unwrap();
        replace(&path, &new).unwrap();
        restore(&path, &kept).unwrap();
        assert!(fs::read(&path).unwrap() == old);
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1, "no temp file");
        assert!(differences(&old, &old).is_empty());
        // Silence: nothing to hold on to, but still right.
        let (old, new) = (vec![0; 9000], vec![0; 9500]);
        assert_eq!(differences(&old, &new).len(), 1);
    }

    #[test]
    fn a_file_changed_since_is_left_alone() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.jpg");
        let change = Change::between(b"head GPS tail", b"head tail", 0).unwrap();
        let kept = keep(dir.path(), 9, &[change]).unwrap();
        fs::write(&path, "edited by somebody").unwrap();
        assert!(restore(&path, &kept).is_err());
        assert_eq!(fs::read_to_string(&path).unwrap(), "edited by somebody");
        assert!(kept.exists());
        fs::write(&kept, "MSORIG01xx").unwrap();
        assert!(restore(&path, &kept).is_err());
    }

    #[test]
    fn old_originals_are_deleted() {
        let dir = tempfile::tempdir().unwrap();
        let old = keep(dir.path(), 0, &[]).unwrap();
        let new = keep(dir.path(), 0, &[]).unwrap();
        let time = SystemTime::now() - MAX_AGE - Duration::from_secs(60);
        let file = OpenOptions::new().write(true).open(&old).unwrap();
        file.set_modified(time).unwrap();
        drop(file);
        forget_old(dir.path());
        assert!(!old.exists() && new.exists());
    }
}
