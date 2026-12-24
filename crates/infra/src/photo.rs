//! Metadata of photos and phone videos. EXIF is read with kamadak-exif (also RAW) and changed
//! with little_exif; see [`crate::location`] for XMP, IPTC and videos.

use std::fs::File;
use std::io::{self, BufReader, Cursor, Read, Seek, SeekFrom, Write};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::sync::Once;
use std::time::{Duration, SystemTime};

use chrono::{Datelike, Local, Timelike};
use exif::{Context, In, Tag, Value};
use little_exif::exif_tag::ExifTag;
use little_exif::filetype::FileExtension;
use little_exif::ifd::ExifTagGroup;
use little_exif::metadata::Metadata;
use mediasort_application::ports::{PhotoEdit, PhotoEdited, PhotoEditor, PhotoReader, PortError};
use mediasort_domain::{Photo, Taken};

use crate::location::{VideoInfo, box_size, scrub_boxes, scrub_image, scrub_xmp, video_info};
use crate::originals::{self, Change};

/// Windows "Tags" (UTF-16 LE, `;`-separated).
const XP_KEYWORDS: u16 = 0x9c9e;

/// File types little_exif can write.
const EDITABLE: &[&str] = &[
    "jpg", "jpeg", "jpe", "png", "webp", "tif", "tiff", "heic", "heif", "hif", "avif", "jxl",
];

/// Videos in the MP4/MOV format.
const MP4: &[&str] = &["mp4", "m4v", "mov", "3gp", "3g2", "qt"];

fn extension(path: &Path) -> String {
    path.extension()
        .map(|e| e.to_string_lossy().to_lowercase())
        .unwrap_or_default()
}

/// The metadata boxes of an MP4/MOV file with their offsets; the recording itself is skipped.
fn metadata_boxes(file: &mut File) -> io::Result<Vec<(u64, Vec<u8>)>> {
    const WANTED: [&[u8]; 4] = [b"moov", b"udta", b"meta", b"uuid"];
    const MAX_SIZE: u64 = 512 * 1024 * 1024;
    let end = file.metadata()?.len();
    let (mut list, mut at) = (Vec::new(), 0);
    while at + 8 <= end {
        file.seek(SeekFrom::Start(at))?;
        let mut head = Vec::new();
        Read::by_ref(file).take(16).read_to_end(&mut head)?;
        let Some((size, _)) = box_size(&head, end - at) else {
            break;
        };
        if WANTED.contains(&&head[4..8]) && size <= MAX_SIZE {
            let mut data = vec![0; size as usize];
            file.seek(SeekFrom::Start(at))?;
            file.read_exact(&mut data)?;
            list.push((at, data));
        }
        at += size;
    }
    Ok(list)
}

fn read_video(path: &Path) -> io::Result<VideoInfo> {
    if !MP4.contains(&extension(path).as_str()) {
        return Ok(VideoInfo::default());
    }
    Ok(metadata_boxes(&mut File::open(path)?)?
        .iter()
        .find(|(_, data)| &data[4..8] == b"moov")
        .map(|(_, data)| video_info(data))
        .unwrap_or_default())
}

fn is_video(path: &Path) -> bool {
    mediasort_application::media_files::photo_file(path)
        == Some(mediasort_application::media_files::PhotoFile::Video)
}

/// Reads EXIF data and file times.
#[derive(Debug, Clone, Copy, Default)]
pub struct ExifPhotos;

impl PhotoReader for ExifPhotos {
    fn read_photo(&self, path: &Path) -> Result<Photo, PortError> {
        if is_video(path) {
            let video = read_video(path).map_err(|e| PortError(e.to_string()))?;
            return Ok(Photo {
                taken: video.recorded.as_deref().and_then(Taken::from_exif),
                make: video.make,
                model: video.model,
                location: video.location,
                video: true,
                ..Photo::default()
            });
        }
        let file = File::open(path).map_err(|e| PortError(e.to_string()))?;
        let exif = match exif::Reader::new().read_from_container(&mut BufReader::new(file)) {
            Ok(exif) => exif,
            Err(exif::Error::Io(e)) => return Err(PortError(e.to_string())),
            // No EXIF, or a file type without it.
            Err(_) => return Ok(Photo::default()),
        };
        let field = |tag: Tag| {
            exif.get_field(tag, In::PRIMARY)
                .or_else(|| exif.fields().find(|f| f.tag == tag))
        };
        let text = |tag: Tag| match &field(tag)?.value {
            Value::Ascii(parts) => parts
                .first()
                .map(|p| {
                    String::from_utf8_lossy(p)
                        .trim_matches(['\0', ' '])
                        .to_string()
                })
                .filter(|t| !t.is_empty()),
            _ => None,
        };
        let number = |tag: Tag| field(tag).and_then(|f| f.value.get_uint(0));
        let rationals = |tag: Tag| match &field(tag)?.value {
            Value::Rational(values) => Some(values.iter().map(|r| r.to_f64()).collect::<Vec<_>>()),
            _ => None,
        };
        let taken = [Tag::DateTimeOriginal, Tag::DateTimeDigitized]
            .into_iter()
            .find_map(|tag| text(tag).and_then(|t| Taken::from_exif(&t)));
        let coordinate = |value: Tag, reference: Tag, negative: &str| {
            let parts = rationals(value)?;
            let degrees = parts.first()?
                + parts.get(1).unwrap_or(&0.0) / 60.0
                + parts.get(2).unwrap_or(&0.0) / 3600.0;
            let sign = match text(reference) {
                Some(r) if r.eq_ignore_ascii_case(negative) => -1.0,
                _ => 1.0,
            };
            degrees.is_finite().then_some(sign * degrees)
        };
        let location = coordinate(Tag::GPSLatitude, Tag::GPSLatitudeRef, "S").zip(coordinate(
            Tag::GPSLongitude,
            Tag::GPSLongitudeRef,
            "W",
        ));
        let keywords = exif
            .get_field(Tag(Context::Tiff, XP_KEYWORDS), In::PRIMARY)
            .and_then(|f| match &f.value {
                Value::Byte(bytes) | Value::Undefined(bytes, _) => Some(split_keywords(bytes)),
                _ => None,
            })
            .unwrap_or_default();
        Ok(Photo {
            taken,
            make: text(Tag::Make),
            model: text(Tag::Model),
            lens: text(Tag::LensModel),
            width: number(Tag::PixelXDimension).or_else(|| number(Tag::ImageWidth)),
            height: number(Tag::PixelYDimension).or_else(|| number(Tag::ImageLength)),
            iso: number(Tag::PhotographicSensitivity),
            focal_length: rationals(Tag::FocalLength).and_then(|r| r.first().copied()),
            location,
            keywords,
            ..Photo::default()
        })
    }

    fn recorded(&self, path: &Path) -> Option<Taken> {
        let seconds = read_video(path).ok()?.created?;
        local(SystemTime::UNIX_EPOCH + Duration::from_secs(seconds.try_into().ok()?))
    }

    fn modified(&self, path: &Path) -> Option<Taken> {
        let modified = std::fs::metadata(path).and_then(|m| m.modified()).ok()?;
        local(modified)
    }
}

fn local(time: SystemTime) -> Option<Taken> {
    let t: chrono::DateTime<Local> = time.into();
    Taken::new(
        t.year(),
        t.month(),
        t.day(),
        t.hour(),
        t.minute(),
        t.second(),
    )
}

/// `Urlaub;Familie` in UTF-16 LE → `["Urlaub", "Familie"]`
fn split_keywords(bytes: &[u8]) -> Vec<String> {
    let units: Vec<u16> = bytes
        .chunks_exact(2)
        .map(|c| u16::from_le_bytes([c[0], c[1]]))
        .take_while(|&u| u != 0)
        .collect();
    String::from_utf16_lossy(&units)
        .split(';')
        .map(str::trim)
        .filter(|k| !k.is_empty())
        .map(str::to_string)
        .collect()
}

fn join_keywords(keywords: &[String]) -> Vec<u8> {
    keywords
        .join(";")
        .encode_utf16()
        .chain([0])
        .flat_map(u16::to_le_bytes)
        .collect()
}

/// Writes tags and removes the location or private data; the file keeps its time stamp.
#[derive(Debug, Default)]
pub struct ExifEditor {
    /// Where the replaced data is kept for undo.
    originals: Option<PathBuf>,
    cleaned: Once,
}

impl ExifEditor {
    pub fn new(originals: Option<PathBuf>) -> Self {
        Self {
            originals,
            cleaned: Once::new(),
        }
    }

    fn keep(&self, undoable: bool, len: u64, changes: &[Change]) -> io::Result<Option<PathBuf>> {
        let Some(dir) = self.originals.as_ref().filter(|_| undoable) else {
            return Ok(None);
        };
        self.cleaned.call_once(|| originals::forget_old(dir));
        originals::keep(dir, len, changes)
            .map(Some)
            .map_err(|e| io::Error::other(format!("the original data cannot be kept: {e}")))
    }

    /// Pictures and sidecars: changed in memory, then written.
    fn edit_picture(
        &self,
        path: &Path,
        undoable: bool,
        change: impl FnOnce(&mut Vec<u8>) -> io::Result<()>,
    ) -> io::Result<PhotoEdited> {
        let old = std::fs::read(path)?;
        let mut new = old.clone();
        // little_exif panics on some damaged files; the photo then stays as it was.
        catch_unwind(AssertUnwindSafe(|| change(&mut new)))
            .unwrap_or_else(|_| Err(io::Error::other("the EXIF data could not be read")))?;
        let mut edited = PhotoEdited {
            supported: true,
            ..PhotoEdited::default()
        };
        let Some(changed) = Change::between(&old, &new, 0) else {
            return Ok(edited);
        };
        edited.original = self.keep(undoable, new.len() as u64, &[changed])?;
        let mut file = File::options().write(true).open(path)?;
        let modified = file.metadata()?.modified().ok();
        let mut write = |data: &[u8]| {
            file.seek(SeekFrom::Start(0))?;
            file.write_all(data)?;
            file.set_len(data.len() as u64)
        };
        if let Err(e) = write(&new) {
            let _ = write(&old);
            return Err(e);
        }
        if let Some(modified) = modified {
            let _ = file.set_modified(modified);
        }
        Ok(edited)
    }

    /// Videos can be large: only their metadata is read and overwritten.
    fn edit_video(&self, path: &Path, private: bool, undoable: bool) -> io::Result<PhotoEdited> {
        let mut file = File::options().read(true).write(true).open(path)?;
        let modified = file.metadata()?.modified().ok();
        let mut changes = Vec::new();
        let mut telemetry = false;
        for (offset, old) in metadata_boxes(&mut file)? {
            let mut new = old.clone();
            let len = new.len();
            telemetry |= scrub_boxes(&mut new, 0..len, private).telemetry;
            changes.extend(Change::between(&old, &new, offset));
        }
        let mut edited = PhotoEdited {
            supported: true,
            original: None,
            note: telemetry.then(|| {
                "the video has a track with its positions, which cannot be removed".into()
            }),
        };
        if !changes.is_empty() {
            edited.original = self.keep(undoable, file.metadata()?.len(), &changes)?;
            originals::write_in_place(&mut file, changes.iter().map(|c| (c.offset, &c.new[..])))?;
            if let Some(modified) = modified {
                let _ = file.set_modified(modified);
            }
        }
        Ok(edited)
    }
}

impl PhotoEditor for ExifEditor {
    fn edit(
        &self,
        path: &Path,
        edit: &PhotoEdit,
        undoable: bool,
    ) -> Result<PhotoEdited, PortError> {
        let ext = extension(path);
        let ext = ext.as_str();
        let remove = edit.remove_location || edit.remove_private;
        let result = if remove && MP4.contains(&ext) {
            self.edit_video(path, edit.remove_private, undoable)
        } else if remove && ext == "xmp" {
            self.edit_picture(path, undoable, |data| {
                scrub_xmp(data, edit.remove_private);
                Ok(())
            })
        } else if !edit.is_empty() && EDITABLE.contains(&ext) {
            self.edit_picture(path, undoable, |data| {
                edit_exif(data, ext, edit)?;
                if remove {
                    scrub_image(data, edit.remove_private);
                }
                Ok(())
            })
        } else {
            Ok(PhotoEdited::default())
        };
        result.map_err(|e| PortError(e.to_string()))
    }

    fn restore(&self, path: &Path, original: &Path) -> Result<(), PortError> {
        originals::restore(path, original).map_err(|e| PortError(e.to_string()))
    }
}

/// Tags that stay when private data is removed (besides the image structure).
const KEPT: &[(ExifTagGroup, u16)] = &[
    // IFD0: structure, orientation, camera, date, copyright, keywords, links to sub-IFDs.
    (ExifTagGroup::GENERIC, 0x0100),
    (ExifTagGroup::GENERIC, 0x0101),
    (ExifTagGroup::GENERIC, 0x0102),
    (ExifTagGroup::GENERIC, 0x0103),
    (ExifTagGroup::GENERIC, 0x0106),
    (ExifTagGroup::GENERIC, 0x010f),
    (ExifTagGroup::GENERIC, 0x0110),
    (ExifTagGroup::GENERIC, 0x0111),
    (ExifTagGroup::GENERIC, 0x0112),
    (ExifTagGroup::GENERIC, 0x0115),
    (ExifTagGroup::GENERIC, 0x0116),
    (ExifTagGroup::GENERIC, 0x0117),
    (ExifTagGroup::GENERIC, 0x011a),
    (ExifTagGroup::GENERIC, 0x011b),
    (ExifTagGroup::GENERIC, 0x011c),
    (ExifTagGroup::GENERIC, 0x0128),
    (ExifTagGroup::GENERIC, 0x0132),
    (ExifTagGroup::GENERIC, 0x0201),
    (ExifTagGroup::GENERIC, 0x0202),
    (ExifTagGroup::GENERIC, 0x0211),
    (ExifTagGroup::GENERIC, 0x0212),
    (ExifTagGroup::GENERIC, 0x0213),
    (ExifTagGroup::GENERIC, 0x8298),
    (ExifTagGroup::GENERIC, 0x8769),
    (ExifTagGroup::GENERIC, 0x8825),
    (ExifTagGroup::GENERIC, XP_KEYWORDS),
    // Exif: exposure, dates, size, color, lens model.
    (ExifTagGroup::EXIF, 0x829a),
    (ExifTagGroup::EXIF, 0x829d),
    (ExifTagGroup::EXIF, 0x8822),
    (ExifTagGroup::EXIF, 0x8827),
    (ExifTagGroup::EXIF, 0x9000),
    (ExifTagGroup::EXIF, 0x9003),
    (ExifTagGroup::EXIF, 0x9004),
    (ExifTagGroup::EXIF, 0x9010),
    (ExifTagGroup::EXIF, 0x9011),
    (ExifTagGroup::EXIF, 0x9012),
    (ExifTagGroup::EXIF, 0x9101),
    (ExifTagGroup::EXIF, 0x9204),
    (ExifTagGroup::EXIF, 0x9207),
    (ExifTagGroup::EXIF, 0x9209),
    (ExifTagGroup::EXIF, 0x920a),
    (ExifTagGroup::EXIF, 0x9290),
    (ExifTagGroup::EXIF, 0x9291),
    (ExifTagGroup::EXIF, 0x9292),
    (ExifTagGroup::EXIF, 0xa000),
    (ExifTagGroup::EXIF, 0xa001),
    (ExifTagGroup::EXIF, 0xa002),
    (ExifTagGroup::EXIF, 0xa003),
    (ExifTagGroup::EXIF, 0xa005),
    (ExifTagGroup::EXIF, 0xa402),
    (ExifTagGroup::EXIF, 0xa403),
    (ExifTagGroup::EXIF, 0xa405),
    (ExifTagGroup::EXIF, 0xa433),
    (ExifTagGroup::EXIF, 0xa434),
];

fn edit_exif(data: &mut Vec<u8>, ext: &str, edit: &PhotoEdit) -> io::Result<()> {
    // Files are often not what their extension says (a HEIC sent as .jpg).
    let kind = match FileExtension::auto_detect(&mut Cursor::new(&data[..])) {
        Some(kind) => kind,
        None => ext.parse()?,
    };
    let mut changed = false;
    let mut metadata = match Metadata::new_from_vec(data, kind) {
        Ok(metadata) => metadata,
        // Nothing there to remove.
        Err(_) if edit.tags.is_empty() => return Ok(()),
        Err(_) => Metadata::new(),
    };
    let tags: Vec<(ExifTagGroup, u16)> = (&metadata)
        .into_iter()
        .map(|t| (t.get_group(), t.as_u16()))
        .collect();
    for (group, hex) in &tags {
        let remove = match group {
            ExifTagGroup::GPS => edit.remove_location || edit.remove_private,
            ExifTagGroup::GENERIC | ExifTagGroup::EXIF => {
                edit.remove_private && !KEPT.contains(&(*group, *hex))
            }
            ExifTagGroup::INTEROP => false,
        };
        if remove {
            metadata.remove_tag_by_hex_group(*hex, *group);
            changed = true;
        }
    }
    if !edit.tags.is_empty() {
        let endian = metadata.get_endian();
        let mut keywords: Vec<String> = (&metadata)
            .into_iter()
            .find(|t| t.as_u16() == XP_KEYWORDS && t.get_group() == ExifTagGroup::GENERIC)
            .map(|t| split_keywords(&t.value_as_u8_vec(&endian)))
            .unwrap_or_default();
        for tag in &edit.tags {
            let tag = tag.trim();
            if !tag.is_empty() && !keywords.iter().any(|k| k.eq_ignore_ascii_case(tag)) {
                keywords.push(tag.to_string());
            }
        }
        metadata.set_tag(ExifTag::UnknownINT8U(
            join_keywords(&keywords),
            XP_KEYWORDS,
            ExifTagGroup::GENERIC,
        ));
        changed = true;
    }
    if changed {
        metadata.write_to_vec(data, kind)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use little_exif::rational::uR64;

    const JPEG: &[u8] = include_bytes!("../testdata/tiny.jpg");
    const PNG: &[u8] = include_bytes!("../testdata/tiny.png");
    /// The same container as HEIC.
    const AVIF: &[u8] = include_bytes!("../testdata/tiny.avif");

    fn rational(n: u32, d: u32) -> uR64 {
        uR64 {
            nominator: n,
            denominator: d,
        }
    }

    /// A photo from a phone: date, camera, position, serial number.
    fn phone_photo(dir: &Path, name: &str, image: &[u8]) -> std::path::PathBuf {
        let path = dir.join(name);
        std::fs::write(&path, image).unwrap();
        let mut m = Metadata::new();
        m.set_tag(ExifTag::Make("Apple".into()));
        m.set_tag(ExifTag::Model("iPhone 15 Pro".into()));
        m.set_tag(ExifTag::DateTimeOriginal("2024:05:17 14:03:22".into()));
        m.set_tag(ExifTag::ISO(vec![64]));
        m.set_tag(ExifTag::FocalLength(vec![rational(686, 100)]));
        m.set_tag(ExifTag::SerialNumber("C39XK123".into()));
        m.set_tag(ExifTag::GPSLatitudeRef("N".into()));
        m.set_tag(ExifTag::GPSLatitude(vec![
            rational(48, 1),
            rational(8, 1),
            rational(1374, 100),
        ]));
        m.set_tag(ExifTag::GPSLongitudeRef("E".into()));
        m.set_tag(ExifTag::GPSLongitude(vec![
            rational(11, 1),
            rational(34, 1),
            rational(3404, 100),
        ]));
        m.write_to_file(&path).unwrap();
        path
    }

    fn edit(path: &Path, edit: &PhotoEdit) -> bool {
        ExifEditor::default()
            .edit(path, edit, false)
            .unwrap()
            .supported
    }

    fn has_serial(path: &Path) -> bool {
        let file = File::open(path).unwrap();
        exif::Reader::new()
            .read_from_container(&mut BufReader::new(file))
            .unwrap()
            .get_field(Tag::BodySerialNumber, In::PRIMARY)
            .is_some()
    }

    #[test]
    fn reads_date_camera_and_position() {
        let dir = tempfile::tempdir().unwrap();
        let path = phone_photo(dir.path(), "IMG_1.jpg", JPEG);
        let photo = ExifPhotos.read_photo(&path).unwrap();
        assert_eq!(photo.taken, Taken::new(2024, 5, 17, 14, 3, 22));
        assert_eq!(photo.camera().as_deref(), Some("Apple iPhone 15 Pro"));
        assert_eq!(photo.iso, Some(64));
        assert_eq!(photo.focal_length, Some(6.86));
        let (lat, lon) = photo.location.unwrap();
        assert!((lat - 48.13715).abs() < 1e-4 && (lon - 11.57612).abs() < 1e-4);
        // A picture without EXIF is no error.
        let plain = dir.path().join("plain.jpg");
        std::fs::write(&plain, JPEG).unwrap();
        assert_eq!(ExifPhotos.read_photo(&plain).unwrap(), Photo::default());
        assert!(ExifPhotos.modified(&plain).is_some());
    }

    #[test]
    fn edits_tags_location_and_private_data_and_keeps_the_time_stamp() {
        let dir = tempfile::tempdir().unwrap();
        let path = phone_photo(dir.path(), "IMG_1.jpg", JPEG);
        let old = SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_600_000_000);
        File::options()
            .write(true)
            .open(&path)
            .unwrap()
            .set_modified(old)
            .unwrap();

        let tag = |tags: &[&str]| PhotoEdit {
            tags: tags.iter().map(|t| t.to_string()).collect(),
            ..Default::default()
        };
        assert!(edit(&path, &tag(&["Urlaub", "Familie"])));
        assert!(edit(&path, &tag(&["urlaub", "Italien"])));
        let photo = ExifPhotos.read_photo(&path).unwrap();
        assert_eq!(photo.keywords, ["Urlaub", "Familie", "Italien"]);
        assert!(photo.location.is_some());

        let location = PhotoEdit {
            remove_location: true,
            ..Default::default()
        };
        assert!(edit(&path, &location));
        let photo = ExifPhotos.read_photo(&path).unwrap();
        assert_eq!(photo.location, None);
        assert_eq!(photo.taken, Taken::new(2024, 5, 17, 14, 3, 22));
        assert!(has_serial(&path));

        let private = PhotoEdit {
            remove_private: true,
            ..Default::default()
        };
        assert!(edit(&path, &private));
        assert!(!has_serial(&path));
        let photo = ExifPhotos.read_photo(&path).unwrap();
        assert_eq!(photo.taken, Taken::new(2024, 5, 17, 14, 3, 22));
        assert_eq!(photo.model.as_deref(), Some("iPhone 15 Pro"));
        assert_eq!(photo.keywords.len(), 3);
        assert_eq!(std::fs::metadata(&path).unwrap().modified().unwrap(), old);

        // PNG works too; RAW files are left alone.
        let png = phone_photo(dir.path(), "shot.png", PNG);
        assert!(edit(&png, &location));
        assert_eq!(ExifPhotos.read_photo(&png).unwrap().location, None);
        let raw = dir.path().join("IMG_2.cr2");
        std::fs::write(&raw, b"raw").unwrap();
        assert!(!edit(&raw, &location));
    }

    fn location() -> PhotoEdit {
        PhotoEdit {
            remove_location: true,
            ..Default::default()
        }
    }

    #[test]
    fn no_bytes_of_the_position_are_left_in_the_file() {
        let dir = tempfile::tempdir().unwrap();
        // 48/1, 8/1, 1374/100 as in `phone_photo`.
        let latitude =
            |to_bytes: fn(u32) -> [u8; 4]| [48, 1, 8, 1, 1374, 100].map(to_bytes).concat();
        for (name, image) in [("a.jpg", JPEG), ("a.avif", AVIF)] {
            let path = phone_photo(dir.path(), name, image);
            let has_position = || {
                let data = std::fs::read(&path).unwrap();
                [latitude(u32::to_le_bytes), latitude(u32::to_be_bytes)]
                    .iter()
                    .any(|l| data.windows(l.len()).any(|w| w == l))
            };
            assert!(has_position(), "{name}");
            assert!(edit(&path, &location()));
            assert!(!has_position(), "{name}");
            let photo = ExifPhotos.read_photo(&path).unwrap();
            assert_eq!(photo.taken, Taken::new(2024, 5, 17, 14, 3, 22), "{name}");
        }
    }

    #[test]
    fn edited_files_can_be_restored_byte_for_byte() {
        let dir = tempfile::tempdir().unwrap();
        let editor = ExifEditor::new(Some(dir.path().join("originals")));
        let jpg = phone_photo(dir.path(), "IMG_1.jpg", JPEG);
        let png = phone_photo(dir.path(), "IMG_2.png", PNG);
        let xmp = dir.path().join("IMG_1.xmp");
        std::fs::write(&xmp, crate::location::tests::XMP).unwrap();
        let mov = video(
            dir.path(),
            "IMG_1.mov",
            crate::location::tests::iphone_moov(),
        );
        let edit = PhotoEdit {
            tags: vec!["Urlaub".into()],
            remove_private: true,
            remove_location: true,
        };
        let avif = phone_photo(dir.path(), "IMG_3.avif", AVIF);
        for path in [jpg, png, avif, xmp, mov] {
            let before = std::fs::read(&path).unwrap();
            let time = std::fs::metadata(&path).unwrap().modified().unwrap();
            let edited = editor.edit(&path, &edit, true).unwrap();
            let after = std::fs::read(&path).unwrap();
            assert!(edited.supported && before != after, "{}", path.display());
            assert!(ExifPhotos.read_photo(&path).unwrap().location.is_none());
            let original = edited.original.unwrap();
            editor.restore(&path, &original).unwrap();
            assert_eq!(std::fs::read(&path).unwrap(), before);
            assert_eq!(std::fs::metadata(&path).unwrap().modified().unwrap(), time);
        }
    }

    fn video(dir: &Path, name: &str, moov: Vec<u8>) -> PathBuf {
        use crate::location::tests::mp4_box;
        let path = dir.join(name);
        let ftyp = mp4_box(b"ftyp", b"qt  ");
        std::fs::write(&path, [ftyp, mp4_box(b"mdat", &[7; 5000]), moov].concat()).unwrap();
        path
    }

    #[test]
    fn videos_know_when_they_were_recorded() {
        use crate::location::tests::{CREATED, android_moov, iphone_moov};
        let dir = tempfile::tempdir().unwrap();
        let iphone = video(dir.path(), "a.MOV", iphone_moov());
        let photo = ExifPhotos.read_photo(&iphone).unwrap();
        assert_eq!(photo.taken, Taken::new(2024, 5, 17, 14, 3, 22));
        assert_eq!(photo.camera().as_deref(), Some("Apple iPhone 15 Pro"));
        assert_eq!(photo.location, Some((48.1371, 11.5754)));
        // Android only writes UTC.
        let android = video(dir.path(), "b.mp4", android_moov());
        assert_eq!(ExifPhotos.read_photo(&android).unwrap().taken, None);
        let utc = SystemTime::UNIX_EPOCH + Duration::from_secs(CREATED as u64);
        assert_eq!(ExifPhotos.recorded(&android), local(utc));
        assert!(edit(&android, &location()));
        assert_eq!(ExifPhotos.read_photo(&android).unwrap().location, None);
        assert_eq!(ExifPhotos.recorded(&android), local(utc));
        // Not a video at all, or another format.
        let text = dir.path().join("c.mp4");
        std::fs::write(&text, b"no video").unwrap();
        assert_eq!(ExifPhotos.recorded(&text), None);
        let mkv = dir.path().join("d.mkv");
        std::fs::write(&mkv, b"mkv").unwrap();
        assert!(!edit(&mkv, &location()));
    }
}
