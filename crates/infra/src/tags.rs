//! Music tags with [lofty](https://docs.rs/lofty): ID3v1/v2 (mp3), Vorbis comments (flac, ogg,
//! opus), MP4 atoms (m4a), APE, RIFF INFO (wav) …

use std::path::Path;

use lofty::config::ParseOptions;
use lofty::file::{TaggedFile, TaggedFileExt};
use lofty::prelude::{Accessor, ItemKey};
use lofty::probe::Probe;
use lofty::tag::Tag;
use mediasort_application::ports::{PortError, TagReader};
use mediasort_domain::Track;

/// Reads music tags from audio files.
#[derive(Debug, Clone, Copy, Default)]
pub struct LoftyTagReader;

impl TagReader for LoftyTagReader {
    fn read_tags(&self, path: &Path) -> Result<Option<Track>, PortError> {
        // Only the tags: no audio properties, no embedded pictures (several MB each over a
        // network share).
        let options = ParseOptions::new()
            .read_properties(false)
            .read_cover_art(false);
        let file = Probe::open(path)
            .and_then(|probe| probe.options(options).read())
            .map_err(|e| PortError(e.to_string()))?;
        Ok(track_of(&file))
    }
}

/// What the tags of a file say together; `None` without any.
pub(crate) fn track_of(file: &TaggedFile) -> Option<Track> {
    // The primary tag first (ID3v2 for mp3); others (e.g. ID3v1) only fill gaps.
    let mut tags: Vec<&Tag> = file.tags().iter().collect();
    if let Some(primary) = file.primary_tag() {
        tags.retain(|t| !std::ptr::eq(*t, primary));
        tags.insert(0, primary);
    }
    let mut track = Track::default();
    for tag in tags {
        merge(&mut track, tag);
    }
    (track != Track::default()).then_some(track)
}

fn merge(track: &mut Track, tag: &Tag) {
    let text = |v: Option<std::borrow::Cow<'_, str>>| {
        v.map(|s| s.trim().to_string()).filter(|s| !s.is_empty())
    };
    fill(&mut track.artist, text(tag.artist()));
    fill(
        &mut track.album_artist,
        text(tag.get_string(ItemKey::AlbumArtist).map(Into::into)),
    );
    fill(&mut track.album, text(tag.album()));
    fill(&mut track.title, text(tag.title()));
    fill(&mut track.genre, text(tag.genre()));
    fill(&mut track.track, tag.track().filter(|n| *n > 0));
    fill(&mut track.track_total, tag.track_total().filter(|n| *n > 0));
    fill(&mut track.disc, tag.disk().filter(|n| *n > 0));
    fill(&mut track.disc_total, tag.disk_total().filter(|n| *n > 0));
    let year = tag
        .date()
        .map(|d| i32::from(d.year))
        .or_else(|| {
            [
                ItemKey::Year,
                ItemKey::RecordingDate,
                ItemKey::ReleaseDate,
                ItemKey::OriginalReleaseDate,
            ]
            .into_iter()
            .find_map(|key| tag.get_string(key).and_then(parse_year))
        })
        .filter(|y| *y > 0);
    fill(&mut track.year, year);
}

fn fill<T>(slot: &mut Option<T>, value: Option<T>) {
    if slot.is_none() {
        *slot = value;
    }
}

/// `1975`, `1975-11-21` → 1975.
fn parse_year(text: &str) -> Option<i32> {
    let digits: String = text
        .trim()
        .chars()
        .take_while(char::is_ascii_digit)
        .collect();
    (digits.len() == 4).then(|| digits.parse().ok()).flatten()
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use lofty::config::WriteOptions;
    use lofty::file::AudioFile;
    use lofty::tag::TagType;
    use std::fs;

    /// A valid, silent 16-bit mono WAV file.
    pub(crate) fn wav(path: &Path) {
        let data = vec![0u8; 800];
        let mut bytes = Vec::new();
        bytes.extend_from_slice(b"RIFF");
        bytes.extend_from_slice(&(36 + data.len() as u32).to_le_bytes());
        bytes.extend_from_slice(b"WAVEfmt ");
        bytes.extend_from_slice(&16u32.to_le_bytes());
        bytes.extend_from_slice(&1u16.to_le_bytes()); // PCM
        bytes.extend_from_slice(&1u16.to_le_bytes()); // mono
        bytes.extend_from_slice(&8000u32.to_le_bytes());
        bytes.extend_from_slice(&16000u32.to_le_bytes());
        bytes.extend_from_slice(&2u16.to_le_bytes());
        bytes.extend_from_slice(&16u16.to_le_bytes());
        bytes.extend_from_slice(b"data");
        bytes.extend_from_slice(&(data.len() as u32).to_le_bytes());
        bytes.extend_from_slice(&data);
        fs::write(path, bytes).unwrap();
    }

    fn tag(path: &Path, tag_type: TagType, fill: impl FnOnce(&mut Tag)) {
        let mut file = lofty::read_from_path(path).unwrap();
        let mut tag = Tag::new(tag_type);
        fill(&mut tag);
        file.insert_tag(tag);
        file.save_to_path(path, WriteOptions::default()).unwrap();
    }

    #[test]
    fn reads_tags_of_a_real_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("01.wav");
        wav(&path);
        tag(&path, TagType::Id3v2, |t| {
            t.set_artist("Queen".into());
            t.set_title(" Bohemian Rhapsody ".into());
            t.set_album("A Night at the Opera".into());
            t.set_genre("Rock".into());
            t.set_track(11);
            t.set_track_total(12);
            t.set_disk(1);
            t.insert_text(ItemKey::AlbumArtist, "Queen".into());
            t.insert_text(ItemKey::RecordingDate, "1975-11-21".into());
        });
        let track = LoftyTagReader.read_tags(&path).unwrap().unwrap();
        assert_eq!(
            track,
            Track {
                artist: Some("Queen".into()),
                album_artist: Some("Queen".into()),
                album: Some("A Night at the Opera".into()),
                title: Some("Bohemian Rhapsody".into()),
                track: Some(11),
                track_total: Some(12),
                disc: Some(1),
                disc_total: None,
                year: Some(1975),
                genre: Some("Rock".into()),
            }
        );
    }

    #[test]
    fn second_tag_only_fills_gaps() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("02.wav");
        wav(&path);
        tag(&path, TagType::RiffInfo, |t| {
            t.set_artist("Old Artist".into());
            t.set_album("Album".into());
        });
        tag(&path, TagType::Id3v2, |t| {
            t.set_artist("Artist".into());
            t.set_title("Title".into());
        });
        let track = LoftyTagReader.read_tags(&path).unwrap().unwrap();
        assert_eq!(track.title.as_deref(), Some("Title"));
        assert_eq!(track.album.as_deref(), Some("Album"));
        assert_eq!(
            track.artist.as_deref().map(|a| a.contains("Artist")),
            Some(true)
        );
    }

    #[test]
    fn untagged_and_broken_files() {
        let dir = tempfile::tempdir().unwrap();
        let plain = dir.path().join("plain.wav");
        wav(&plain);
        assert_eq!(LoftyTagReader.read_tags(&plain).unwrap(), None);
        let fake = dir.path().join("fake.mp3");
        fs::write(&fake, b"this is not audio").unwrap();
        assert!(LoftyTagReader.read_tags(&fake).is_err());
        assert!(
            LoftyTagReader
                .read_tags(&dir.path().join("missing.flac"))
                .is_err()
        );
    }

    #[test]
    fn year_from_text() {
        assert_eq!(parse_year("1975"), Some(1975));
        assert_eq!(parse_year(" 1975-11-21"), Some(1975));
        assert_eq!(parse_year("75"), None);
        assert_eq!(parse_year(""), None);
    }
}
