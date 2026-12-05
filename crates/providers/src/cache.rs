//! Answers of online databases kept on disk, so repeated previews need no new requests.

use std::path::PathBuf;
use std::time::{Duration, SystemTime};

/// Stores answers by request (URL and query).
pub trait ResponseCache: Send + Sync {
    /// The stored answer, if there is one that is not too old.
    fn load(&self, key: &str) -> Option<String>;
    /// Keeps an answer; failures are ignored (the cache is only a shortcut).
    fn store(&self, key: &str, body: &str);
}

/// One file per answer in `dir`: the key on the first line, then the body.
pub struct FileResponseCache {
    dir: PathBuf,
    max_age: Duration,
}

impl FileResponseCache {
    pub fn new(dir: impl Into<PathBuf>, max_age: Duration) -> Self {
        Self {
            dir: dir.into(),
            max_age,
        }
    }

    fn path(&self, key: &str) -> PathBuf {
        self.dir.join(format!("{:016x}.txt", fnv1a(key)))
    }
}

impl ResponseCache for FileResponseCache {
    fn load(&self, key: &str) -> Option<String> {
        let path = self.path(key);
        let age = std::fs::metadata(&path)
            .and_then(|m| m.modified())
            .ok()
            .and_then(|modified| SystemTime::now().duration_since(modified).ok())?;
        if age > self.max_age {
            return None;
        }
        let text = std::fs::read_to_string(path).ok()?;
        let (stored, body) = text.split_once('\n')?;
        (stored == key).then(|| body.to_string())
    }

    fn store(&self, key: &str, body: &str) {
        if key.contains('\n') || std::fs::create_dir_all(&self.dir).is_err() {
            return;
        }
        let path = self.path(key);
        let partial = path.with_extension("part");
        if std::fs::write(&partial, format!("{key}\n{body}")).is_ok() {
            let _ = std::fs::rename(&partial, &path);
        }
    }
}

/// Stable 64-bit FNV-1a hash (file names must not change between versions).
fn fnv1a(text: &str) -> u64 {
    text.bytes().fold(0xcbf2_9ce4_8422_2325, |hash, byte| {
        (hash ^ u64::from(byte)).wrapping_mul(0x0100_0000_01b3)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_answers_until_they_are_too_old() {
        let dir = tempfile::tempdir().unwrap();
        let cache = FileResponseCache::new(dir.path().join("mb"), Duration::from_secs(3600));
        assert_eq!(cache.load("/release?q=a"), None);
        cache.store("/release?q=a", "{\"a\":1}\nsecond line");
        cache.store("/release?q=b", "b");
        assert_eq!(
            cache.load("/release?q=a").as_deref(),
            Some("{\"a\":1}\nsecond line")
        );
        assert_eq!(cache.load("/release?q=b").as_deref(), Some("b"));

        let stale = FileResponseCache::new(dir.path().join("mb"), Duration::ZERO);
        std::thread::sleep(Duration::from_millis(20));
        assert_eq!(stale.load("/release?q=a"), None, "too old");
    }

    #[test]
    fn a_file_of_another_key_is_no_answer() {
        let dir = tempfile::tempdir().unwrap();
        let cache = FileResponseCache::new(dir.path(), Duration::from_secs(3600));
        cache.store("a", "x");
        std::fs::rename(cache.path("a"), cache.path("b")).unwrap();
        assert_eq!(cache.load("b"), None);
    }
}
