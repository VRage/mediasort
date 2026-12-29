//! Writes music tags with [lofty](https://docs.rs/lofty), in the format the file already has.
//! Everything else in the tags (covers, ReplayGain, own fields …) and the audio stay as they are.

use std::borrow::Cow;
use std::io::{self, Cursor, Seek};
use std::path::{Path, PathBuf};
use std::sync::Once;

use lofty::TextEncoding;
use lofty::aac::AacFile;
use lofty::ape::{ApeFile, ApeItem, ApeTag};
use lofty::config::{ParseOptions, WriteOptions};
use lofty::error::LoftyError;
use lofty::file::{AudioFile, FileType};
use lofty::flac::FlacFile;
use lofty::id3::v1::Id3v1Tag;
use lofty::id3::v2::{
    Frame, FrameId, Id3v2Tag, Id3v2Version, TextInformationFrame, TimestampFrame,
};
use lofty::iff::aiff::AiffFile;
use lofty::iff::wav::WavFile;
use lofty::mp4::{Atom, AtomData, AtomIdent, Ilst, Mp4File};
use lofty::mpeg::MpegFile;
use lofty::musepack::MpcFile;
use lofty::ogg::{OpusFile, SpeexFile, VorbisComments, VorbisFile};
use lofty::prelude::Accessor;
use lofty::probe::Probe;
use lofty::tag::ItemValue;
use lofty::tag::items::Timestamp;
use lofty::wavpack::WavPackFile;
use mediasort_application::ports::{PortError, TagEdit, TagField, TagWriter};
use mediasort_domain::Track;

use crate::originals;
use crate::tags::track_of;

/// Writes tags into audio files; what is replaced is kept in `originals` for undo.
#[derive(Default)]
pub struct LoftyTagWriter {
    originals: Option<PathBuf>,
    cleaned: Once,
}

impl LoftyTagWriter {
    pub fn new(originals: Option<PathBuf>) -> Self {
        Self {
            originals,
            cleaned: Once::new(),
        }
    }
}

impl TagWriter for LoftyTagWriter {
    fn write_tags(
        &self,
        path: &Path,
        edit: &TagEdit,
        undoable: bool,
    ) -> Result<Option<PathBuf>, PortError> {
        let fail = |e: io::Error| PortError(e.to_string());
        let old = std::fs::read(path).map_err(fail)?;
        let file_type = Probe::open(path)
            .and_then(|p| Ok(p.guess_file_type()?.file_type()))
            .map_err(|e| PortError(e.to_string()))?;
        let before = tags_in(&old, file_type)
            .map_err(|e| PortError(e.to_string()))?
            .unwrap_or_default();
        if same(&before, &edit.values, edit) {
            return Ok(None);
        }
        let new = with_tags(old.clone(), file_type, edit).map_err(|e| PortError(e.to_string()))?;
        // Read again before anything is written: not every kind of tag has all fields.
        let after = tags_in(&new, file_type)
            .map_err(|e| PortError(e.to_string()))?
            .unwrap_or_default();
        if !same(&after, &edit.values, edit) {
            return Err(PortError(
                "not every value can be stored in this kind of file".into(),
            ));
        }
        let changes = originals::differences(&old, &new);
        let kept = match self.originals.as_ref().filter(|_| undoable) {
            Some(dir) => {
                self.cleaned.call_once(|| originals::forget_old(dir));
                let kept = originals::keep(dir, new.len() as u64, &changes)
                    .map_err(|e| PortError(format!("the original tags cannot be kept: {e}")))?;
                Some(kept)
            }
            None => None,
        };
        let written = if old.len() == new.len() {
            // Fits into the space of the old tags: only a few KB have to be written.
            std::fs::OpenOptions::new()
                .write(true)
                .open(path)
                .and_then(|mut file| {
                    originals::write_in_place(
                        &mut file,
                        changes.iter().map(|c| (c.offset, &c.new[..])),
                    )
                })
        } else {
            originals::replace(path, &new)
        };
        if let Err(e) = written {
            // After a half done write in place the kept data is still needed.
            if let Some(kept) = kept.filter(|_| old.len() != new.len()) {
                let _ = std::fs::remove_file(kept);
            }
            return Err(fail(e));
        }
        Ok(kept)
    }
}

fn tags_in(data: &[u8], file_type: Option<FileType>) -> Result<Option<Track>, LoftyError> {
    let options = ParseOptions::new()
        .read_properties(false)
        .read_cover_art(false);
    let mut probe = Probe::new(Cursor::new(data)).options(options);
    if let Some(file_type) = file_type {
        probe = probe.set_file_type(file_type);
    }
    Ok(track_of(&probe.read()?))
}

/// The edited fields have the wanted values.
fn same(track: &Track, wanted: &Track, edit: &TagEdit) -> bool {
    edit.fields.iter().all(|field| match field {
        TagField::Artist => track.artist == wanted.artist,
        TagField::AlbumArtist => track.album_artist == wanted.album_artist,
        TagField::Album => track.album == wanted.album,
        TagField::Title => track.title == wanted.title,
        TagField::Genre => track.genre == wanted.genre,
        TagField::Year => track.year == wanted.year,
        TagField::Track => track.track == wanted.track,
        TagField::TrackTotal => track.track_total == wanted.track_total,
        TagField::Disc => track.disc == wanted.disc,
        TagField::DiscTotal => track.disc_total == wanted.disc_total,
    })
}

/// The file with the new values. The generic tags of lofty would lose fields it does not know,
/// so each kind of file is changed in its own format.
fn with_tags(
    data: Vec<u8>,
    file_type: Option<FileType>,
    edit: &TagEdit,
) -> Result<Vec<u8>, String> {
    let mut data = Cursor::new(data);
    let parse = ParseOptions::new().read_properties(false);
    let mut write = WriteOptions::default();
    let error = |e: LoftyError| e.to_string();

    /// Reads the file, changes the main tag (made when missing) and, when there, others.
    macro_rules! change {
        ($file:ty, $main:ident, $main_mut:ident, $set:ident $(, $other:ident)*) => {{
            let mut file = <$file>::read_from(&mut data, parse).map_err(error)?;
            if file.$main().is_none() {
                file.$set(Default::default());
            }
            if let Some(tag) = file.$main_mut() {
                tag.adjust(&mut write);
                apply(tag, edit);
            }
            $(if let Some(tag) = file.$other() {
                apply(tag, edit);
            })*
            data.rewind().map_err(|e| e.to_string())?;
            file.save_to(&mut data, write).map_err(error)?;
        }};
    }
    macro_rules! change_ogg {
        ($file:ty) => {{
            let mut file = <$file>::read_from(&mut data, parse).map_err(error)?;
            apply(file.vorbis_comments_mut(), edit);
            data.rewind().map_err(|e| e.to_string())?;
            file.save_to(&mut data, write).map_err(error)?;
        }};
    }
    match file_type {
        Some(FileType::Mpeg) => {
            change!(MpegFile, id3v2, id3v2_mut, set_id3v2, ape_mut, id3v1_mut)
        }
        Some(FileType::Aac) => change!(AacFile, id3v2, id3v2_mut, set_id3v2, id3v1_mut),
        Some(FileType::Wav) => change!(WavFile, id3v2, id3v2_mut, set_id3v2),
        Some(FileType::Aiff) => change!(AiffFile, id3v2, id3v2_mut, set_id3v2),
        Some(FileType::Flac) => change!(
            FlacFile,
            vorbis_comments,
            vorbis_comments_mut,
            set_vorbis_comments
        ),
        Some(FileType::Mp4) => change!(Mp4File, ilst, ilst_mut, set_ilst),
        Some(FileType::Ape) => change!(ApeFile, ape, ape_mut, set_ape, id3v1_mut),
        Some(FileType::WavPack) => change!(WavPackFile, ape, ape_mut, set_ape, id3v1_mut),
        Some(FileType::Mpc) => change!(MpcFile, ape, ape_mut, set_ape, id3v1_mut),
        Some(FileType::Vorbis) => change_ogg!(VorbisFile),
        Some(FileType::Opus) => change_ogg!(OpusFile),
        Some(FileType::Speex) => change_ogg!(SpeexFile),
        _ => return Err("tags of this kind of file cannot be written".into()),
    }
    Ok(data.into_inner())
}

/// Whose name a field has.
#[derive(Clone, Copy, PartialEq)]
enum Who {
    Artist,
    AlbumArtist,
}

/// What [`Accessor`] does not have.
trait MusicTag: Accessor {
    fn set_album_artist(&mut self, name: Option<String>);
    /// Removes the list and the sort name that belong to an artist: they still have the old
    /// name, and some players prefer them.
    fn forget_variants(&mut self, who: Who);
    fn adjust(&self, _: &mut WriteOptions) {}
    fn set_year(&mut self, date: Option<Timestamp>) {
        match date {
            Some(date) => self.set_date(date),
            None => self.remove_date(),
        }
    }
}

fn apply<T: MusicTag>(tag: &mut T, edit: &TagEdit) {
    macro_rules! set {
        ($value:expr, $set:ident, $remove:ident) => {
            match $value {
                Some(value) => tag.$set(value),
                None => tag.$remove(),
            }
        };
    }
    let new = edit.values.clone();
    for field in &edit.fields {
        match field {
            TagField::Artist => {
                set!(new.artist.clone(), set_artist, remove_artist);
                tag.forget_variants(Who::Artist);
            }
            TagField::AlbumArtist => {
                tag.set_album_artist(new.album_artist.clone());
                tag.forget_variants(Who::AlbumArtist);
            }
            TagField::Album => set!(new.album.clone(), set_album, remove_album),
            TagField::Title => set!(new.title.clone(), set_title, remove_title),
            TagField::Genre => set!(new.genre.clone(), set_genre, remove_genre),
            TagField::Year => {
                let date = new.year.and_then(|y| u16::try_from(y).ok());
                let date = date.map(|year| Timestamp {
                    year,
                    ..Timestamp::default()
                });
                tag.set_year(date);
            }
            TagField::Track => set!(new.track, set_track, remove_track),
            TagField::TrackTotal => set!(new.track_total, set_track_total, remove_track_total),
            TagField::Disc => set!(new.disc, set_disk, remove_disk),
            TagField::DiscTotal => set!(new.disc_total, set_disk_total, remove_disk_total),
        }
    }
}

impl MusicTag for Id3v2Tag {
    fn set_album_artist(&mut self, name: Option<String>) {
        let id = FrameId::Valid(Cow::Borrowed("TPE2"));
        let _ = self.remove(&id).count();
        for other in ["ALBUMARTIST", "ALBUM ARTIST"] {
            let _ = self.remove_user_text(other);
        }
        if let Some(name) = name {
            self.insert(Frame::Text(TextInformationFrame::new(
                id,
                TextEncoding::UTF8,
                name,
            )));
        }
    }

    fn forget_variants(&mut self, who: Who) {
        let (sort, lists) = match who {
            Who::Artist => ("TSOP", &["ARTISTS"][..]),
            Who::AlbumArtist => ("TSO2", &["ALBUMARTISTS", "ALBUM ARTISTS"][..]),
        };
        let _ = self.remove(&FrameId::Valid(Cow::Borrowed(sort))).count();
        for list in lists {
            let _ = self.remove_user_text(list);
        }
    }

    /// Lofty makes a text frame of the date, which is lost when version 2.3 is written.
    fn set_year(&mut self, date: Option<Timestamp>) {
        self.remove_date();
        for old in ["TYER", "TDAT", "TIME"] {
            let _ = self.remove(&FrameId::Valid(Cow::Borrowed(old))).count();
        }
        if let Some(date) = date {
            self.insert(Frame::Timestamp(TimestampFrame::new(
                FrameId::Valid(Cow::Borrowed("TDRC")),
                TextEncoding::UTF8,
                date,
            )));
        }
    }

    /// Old players only read version 2.3: such files keep it.
    fn adjust(&self, options: &mut WriteOptions) {
        if self.original_version() == Id3v2Version::V3 {
            *options = options.use_id3v23(true);
        }
    }
}

impl MusicTag for Id3v1Tag {
    fn set_album_artist(&mut self, _: Option<String>) {}
    fn forget_variants(&mut self, _: Who) {}
}

const VARIANTS: [(Who, &str); 5] = [
    (Who::Artist, "ARTISTS"),
    (Who::Artist, "ARTISTSORT"),
    (Who::AlbumArtist, "ALBUMARTISTS"),
    (Who::AlbumArtist, "ALBUM ARTISTS"),
    (Who::AlbumArtist, "ALBUMARTISTSORT"),
];

impl MusicTag for VorbisComments {
    fn set_album_artist(&mut self, name: Option<String>) {
        for key in ["ALBUMARTIST", "ALBUM ARTIST"] {
            let _ = self.remove(key).count();
        }
        if let Some(name) = name {
            self.insert("ALBUMARTIST".into(), name);
        }
    }

    fn forget_variants(&mut self, who: Who) {
        for (_, key) in VARIANTS.iter().filter(|(w, _)| *w == who) {
            let _ = self.remove(key).count();
        }
    }
}

impl MusicTag for ApeTag {
    fn set_album_artist(&mut self, name: Option<String>) {
        for key in ["Album Artist", "ALBUMARTIST"] {
            self.remove(key);
        }
        let item = name.map(|n| ApeItem::new("Album Artist".into(), ItemValue::Text(n)));
        if let Some(Ok(item)) = item {
            self.insert(item);
        }
    }

    fn forget_variants(&mut self, who: Who) {
        for (_, key) in VARIANTS.iter().filter(|(w, _)| *w == who) {
            self.remove(key);
        }
    }
}

impl MusicTag for Ilst {
    fn set_album_artist(&mut self, name: Option<String>) {
        let id = AtomIdent::Fourcc(*b"aART");
        let _ = self.remove(&id).count();
        if let Some(name) = name {
            self.insert(Atom::new(id, AtomData::UTF8(name)));
        }
    }

    fn forget_variants(&mut self, who: Who) {
        let (sort, list) = match who {
            Who::Artist => (*b"soar", "ARTISTS"),
            Who::AlbumArtist => (*b"soaa", "ALBUMARTISTS"),
        };
        let _ = self.remove(&AtomIdent::Fourcc(sort)).count();
        let list = AtomIdent::Freeform {
            mean: Cow::Borrowed("com.apple.iTunes"),
            name: Cow::Borrowed(list),
        };
        let _ = self.remove(&list).count();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{ExifEditor, LoftyTagReader};
    use mediasort_application::ports::{PhotoEditor, TagReader};

    /// AC/DC – Thunder, album artist "Various", 3/9, 1990-05-01, MYFIELD "keep me" (a comment in
    /// the m4a).
    const SONGS: [(&str, &[u8]); 5] = [
        ("a.mp3", include_bytes!("../testdata/tiny.mp3")),
        ("a.flac", include_bytes!("../testdata/tiny.flac")),
        ("a.ogg", include_bytes!("../testdata/tiny.ogg")),
        ("a.opus", include_bytes!("../testdata/tiny.opus")),
        ("a.m4a", include_bytes!("../testdata/tiny.m4a")),
    ];

    fn contains(data: &[u8], text: &[u8]) -> bool {
        data.windows(text.len()).any(|w| w == text)
    }

    fn edit(fields: &[TagField], values: Track) -> TagEdit {
        TagEdit {
            fields: fields.iter().copied().collect(),
            values,
        }
    }

    #[test]
    fn values_are_written_and_everything_else_stays() {
        let dir = tempfile::tempdir().unwrap();
        let writer = LoftyTagWriter::new(Some(dir.path().join("kept")));
        let long = "Die Sammlung ".repeat(300);
        for (name, data) in SONGS {
            let path = dir.path().join(name);
            for album in ["Neu – ä", long.trim()] {
                std::fs::write(&path, data).unwrap();
                let before = LoftyTagReader.read_tags(&path).unwrap().unwrap();
                let wanted = Track {
                    album_artist: Some("AC/DC".into()),
                    album: Some(album.into()),
                    year: Some(1995),
                    track: Some(4),
                    disc: Some(2),
                    ..Default::default()
                };
                let fields = [
                    TagField::AlbumArtist,
                    TagField::Album,
                    TagField::Year,
                    TagField::Track,
                    TagField::Disc,
                    TagField::Genre,
                ];
                let kept = writer
                    .write_tags(&path, &edit(&fields, wanted.clone()), true)
                    .unwrap_or_else(|e| panic!("{name}: {e}"));
                let expected = Track {
                    genre: None,
                    album_artist: wanted.album_artist.clone(),
                    album: wanted.album.clone(),
                    year: wanted.year,
                    track: wanted.track,
                    disc: wanted.disc,
                    ..before
                };
                let after = LoftyTagReader.read_tags(&path).unwrap().unwrap();
                assert_eq!(after, expected, "{name}");
                assert_eq!(after.track_total, Some(9), "{name}");
                let now = std::fs::read(&path).unwrap();
                let utf16: Vec<u8> = "keep me"
                    .encode_utf16()
                    .flat_map(u16::to_le_bytes)
                    .collect();
                assert!(
                    contains(&now, b"keep me") || contains(&now, &utf16),
                    "{name}: other field"
                );
                if ["a.mp3", "a.flac"].contains(&name) {
                    assert!(contains(&now, b"JFIF"), "{name}: cover");
                }
                // The same again changes nothing.
                let again = writer.write_tags(&path, &edit(&fields, wanted), true);
                assert_eq!(again.unwrap(), None, "{name}");
                ExifEditor::default()
                    .restore(&path, &kept.unwrap())
                    .unwrap();
                assert!(std::fs::read(&path).unwrap() == data, "{name}: undo");
            }
        }
    }

    #[test]
    fn an_mp3_keeps_the_version_of_its_tags() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.mp3");
        std::fs::write(&path, SONGS[0].1).unwrap();
        assert_eq!(SONGS[0].1[3], 3, "ID3v2.3");
        let title = Track {
            title: Some("Neu".into()),
            ..Default::default()
        };
        let kept = LoftyTagWriter::default()
            .write_tags(&path, &edit(&[TagField::Title], title), true)
            .unwrap();
        assert_eq!(kept, None, "nowhere to keep it");
        assert_eq!(std::fs::read(&path).unwrap()[3], 3);
    }

    #[test]
    fn a_wav_file_without_tags_gets_some() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.wav");
        crate::tags::tests::wav(&path);
        let title = Track {
            title: Some("Neu".into()),
            ..Default::default()
        };
        LoftyTagWriter::default()
            .write_tags(&path, &edit(&[TagField::Title], title.clone()), false)
            .unwrap();
        assert_eq!(LoftyTagReader.read_tags(&path).unwrap(), Some(title));
    }

    #[test]
    fn files_that_are_no_songs_are_left_alone() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.mp3");
        std::fs::write(&path, "no song").unwrap();
        let title = edit(&[TagField::Title], Track::default());
        let writer = LoftyTagWriter::default();
        assert!(writer.write_tags(&path, &title, false).is_err());
        assert_eq!(std::fs::read(&path).unwrap(), b"no song");
    }
}
