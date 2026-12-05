//! Which files are media files, and how subtitles relate to their video.

use std::path::{Path, PathBuf};

use mediasort_domain::Language;

use crate::ports::FileSystem;

pub const VIDEO_EXTENSIONS: &[&str] = &[
    "mkv", "mp4", "m4v", "avi", "mov", "wmv", "ts", "m2ts", "webm", "mpg", "mpeg",
];
const SUBTITLE_EXTENSIONS: &[&str] = &["srt", "ass", "ssa", "sub", "idx", "vtt"];
/// Audio files whose tags can be read (no WMA).
pub const AUDIO_EXTENSIONS: &[&str] = &[
    "mp3", "flac", "m4a", "aac", "ogg", "oga", "opus", "wav", "aif", "aiff", "ape", "mpc", "wv",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MediaKind {
    Video,
    Subtitle,
    Audio,
}

/// Lower-case extension without dot.
pub fn extension(path: &Path) -> Option<String> {
    path.extension().map(|e| e.to_string_lossy().to_lowercase())
}

pub fn media_kind(path: &Path) -> Option<MediaKind> {
    let ext = extension(path)?;
    if VIDEO_EXTENSIONS.contains(&ext.as_str()) {
        Some(MediaKind::Video)
    } else if SUBTITLE_EXTENSIONS.contains(&ext.as_str()) {
        Some(MediaKind::Subtitle)
    } else if AUDIO_EXTENSIONS.contains(&ext.as_str()) {
        Some(MediaKind::Audio)
    } else {
        None
    }
}

fn stem(path: &Path) -> String {
    path.file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default()
}

/// Language suffix of a subtitle: `Show.S01E01.de.srt` → German.
pub fn subtitle_language(path: &Path) -> Option<Language> {
    let stem = stem(path);
    let (_, suffix) = stem.rsplit_once('.')?;
    if suffix.len() < 2 {
        return None;
    }
    Language::find(suffix)
}

/// The video a subtitle belongs to: same folder, same name without the language suffix.
pub fn companion_video(fs: &dyn FileSystem, subtitle: &Path) -> Option<PathBuf> {
    let dir = subtitle.parent()?;
    let mut base = stem(subtitle);
    if subtitle_language(subtitle).is_some() {
        if let Some((name, _)) = base.rsplit_once('.') {
            base = name.to_string();
        }
    }
    fs.list_files(dir, false)
        .ok()?
        .into_iter()
        .find(|f| media_kind(f) == Some(MediaKind::Video) && stem(f) == base)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::InMemoryFileSystem;

    #[test]
    fn classifies_by_extension() {
        assert_eq!(media_kind(Path::new("a/b.MKV")), Some(MediaKind::Video));
        assert_eq!(media_kind(Path::new("b.srt")), Some(MediaKind::Subtitle));
        assert_eq!(
            media_kind(Path::new("01 Song.FLAC")),
            Some(MediaKind::Audio)
        );
        assert_eq!(media_kind(Path::new("a.mp3")), Some(MediaKind::Audio));
        assert_eq!(media_kind(Path::new("b.wma")), None, "no tag support");
        assert_eq!(media_kind(Path::new("b.nfo")), None);
        assert_eq!(media_kind(Path::new("noext")), None);
        assert_eq!(extension(Path::new("x.MkV")).unwrap(), "mkv");
    }

    #[test]
    fn subtitle_language_suffix() {
        assert_eq!(
            subtitle_language(Path::new("Show.S01E01.de.srt"))
                .unwrap()
                .iso2(),
            "de"
        );
        assert_eq!(
            subtitle_language(Path::new("Show.S01E01.German.srt"))
                .unwrap()
                .iso2(),
            "de"
        );
        assert_eq!(subtitle_language(Path::new("Show.S01E01.srt")), None);
        assert_eq!(subtitle_language(Path::new("Show.S01E01.x.srt")), None);
        assert_eq!(subtitle_language(Path::new("Show.srt")), None);
    }

    #[test]
    fn finds_companion_video() {
        let fs = InMemoryFileSystem::with_files(&[
            "/in/Show.S01E01.mkv",
            "/in/Show.S01E01.de.srt",
            "/in/Other.srt",
        ]);
        assert_eq!(
            companion_video(&fs, Path::new("/in/Show.S01E01.de.srt")),
            Some(PathBuf::from("/in/Show.S01E01.mkv"))
        );
        assert_eq!(companion_video(&fs, Path::new("/in/Other.srt")), None);
    }

    #[test]
    fn companion_without_language_suffix() {
        let fs = InMemoryFileSystem::with_files(&["/in/Show.S01E01.mkv", "/in/Show.S01E01.srt"]);
        assert_eq!(
            companion_video(&fs, Path::new("/in/Show.S01E01.srt")),
            Some(PathBuf::from("/in/Show.S01E01.mkv"))
        );
    }
}
