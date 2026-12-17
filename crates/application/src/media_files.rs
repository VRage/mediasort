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

/// Photos (only media in photo mode: elsewhere a `cover.jpg` is an extra).
pub const IMAGE_EXTENSIONS: &[&str] = &[
    "jpg", "jpeg", "jpe", "heic", "heif", "hif", "avif", "png", "webp", "tif", "tiff", "gif",
    "bmp", "jxl", "dng", "cr2", "cr3", "nef", "nrw", "arw", "srf", "sr2", "orf", "rw2", "raf",
    "pef", "srw", "rwl", "3fr", "erf", "kdc", "mrw", "x3f",
];
/// Files a photo program writes next to a photo; they follow it.
pub const SIDECAR_EXTENSIONS: &[&str] = &["xmp", "aae"];

/// What a file is in photo mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PhotoFile {
    Image,
    Video,
    /// `.xmp` / `.aae` next to a photo.
    Sidecar,
}

pub fn photo_file(path: &Path) -> Option<PhotoFile> {
    let ext = extension(path)?;
    let ext = ext.as_str();
    if IMAGE_EXTENSIONS.contains(&ext) {
        Some(PhotoFile::Image)
    } else if VIDEO_EXTENSIONS.contains(&ext) || matches!(ext, "3gp" | "mts") {
        Some(PhotoFile::Video)
    } else if SIDECAR_EXTENSIONS.contains(&ext) {
        Some(PhotoFile::Sidecar)
    } else {
        None
    }
}

/// The name a photo and its companions share, lower case: `IMG_1234.JPG`, `IMG_1234.MOV`,
/// `IMG_1234.xmp` and `IMG_1234.JPG.xmp` → `img_1234`.
pub fn photo_stem(path: &Path) -> String {
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().to_lowercase())
        .unwrap_or_default();
    let mut stem = name.rsplit_once('.').map_or(name.as_str(), |(s, _)| s);
    if photo_file(path) == Some(PhotoFile::Sidecar) {
        if let Some((inner, ext)) = stem.rsplit_once('.') {
            if IMAGE_EXTENSIONS.contains(&ext) || VIDEO_EXTENSIONS.contains(&ext) {
                stem = inner;
            }
        }
    }
    stem.to_string()
}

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
    fn photos_and_their_companions_share_a_stem() {
        assert_eq!(photo_file(Path::new("IMG_1.HEIC")), Some(PhotoFile::Image));
        assert_eq!(photo_file(Path::new("IMG_1.MOV")), Some(PhotoFile::Video));
        assert_eq!(photo_file(Path::new("IMG_1.AAE")), Some(PhotoFile::Sidecar));
        assert_eq!(photo_file(Path::new("notes.txt")), None);
        assert_eq!(
            media_kind(Path::new("cover.jpg")),
            None,
            "no media outside photo mode"
        );
        for name in [
            "IMG_1234.JPG",
            "IMG_1234.MOV",
            "IMG_1234.xmp",
            "IMG_1234.JPG.xmp",
        ] {
            assert_eq!(photo_stem(Path::new(name)), "img_1234", "{name}");
        }
        assert_eq!(
            photo_stem(Path::new("2024-05-17 14.03.22.jpg")),
            "2024-05-17 14.03.22"
        );
    }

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
