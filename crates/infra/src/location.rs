//! Finds and overwrites the location outside EXIF: XMP and IPTC in pictures, sidecars, and the
//! metadata of MP4/MOV videos. Everything is overwritten in place with the same length, so
//! offsets and sizes in the file stay valid.

use std::ops::Range;

/// What was found while cleaning.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Scrubbed {
    pub changed: bool,
    /// A video has a track with positions (GoPro, dash cams); it is part of the recording and
    /// stays.
    pub telemetry: bool,
}

// ---------- XMP ----------

/// XMP properties with a place, by their local name.
const PLACES: &[&str] = &[
    "city",
    "state",
    "country",
    "countrycode",
    "location",
    "locationcreated",
    "locationshown",
];
/// Prefixes of the schemas that have [`PLACES`] (others use e.g. `Location` for other things).
const PLACE_SCHEMAS: &[&str] = &["photoshop", "iptc4xmpcore", "iptc4xmpext"];
/// Serial numbers and owners, removed with the private data.
const PRIVATE: &[&str] = &[
    "serialnumber",
    "lensserialnumber",
    "bodyserialnumber",
    "cameraownername",
    "ownername",
];

fn unwanted(name: &[u8], private: bool) -> bool {
    let name = String::from_utf8_lossy(name).to_lowercase();
    let Some((schema, local)) = name.split_once(':') else {
        return false;
    };
    local.starts_with("gps")
        || (PLACE_SCHEMAS.contains(&schema) && PLACES.contains(&local))
        || (private && PRIVATE.contains(&local))
}

fn find(data: &[u8], needle: &[u8], from: usize) -> Option<usize> {
    data.get(from..)?
        .windows(needle.len())
        .position(|w| w == needle)
        .map(|i| i + from)
}

fn is_name(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || matches!(byte, b':' | b'_' | b'-' | b'.')
}

/// Blanks unwanted properties in every XMP packet inside `data`.
pub fn scrub_xmp(data: &mut [u8], private: bool) -> bool {
    const OPEN: &[u8] = b"<rdf:RDF";
    const CLOSE: &[u8] = b"</rdf:RDF>";
    let (mut from, mut changed) = (0, false);
    while let Some(start) = find(data, OPEN, from) {
        let Some(end) = find(data, CLOSE, start) else {
            break;
        };
        changed |= scrub_packet(&mut data[start..end], private);
        from = end + CLOSE.len();
    }
    changed
}

fn scrub_packet(xml: &mut [u8], private: bool) -> bool {
    let (mut i, mut changed) = (0, false);
    while let Some(open) = find(xml, b"<", i) {
        let after = open + 1;
        // Comments may contain anything; closing tags and instructions have no properties.
        if xml[after..].starts_with(b"!--") {
            i = find(xml, b"-->", after).unwrap_or(xml.len());
            continue;
        }
        if matches!(xml.get(after), Some(b'/' | b'?' | b'!') | None) {
            i = after;
            continue;
        }
        let name_end = token_end(xml, after);
        let name = xml[after..name_end].to_vec();
        let (attributes, tag_end) = attributes(xml, name_end);
        if unwanted(&name, private) {
            let end = if xml[..tag_end].ends_with(b"/>") {
                tag_end
            } else {
                let close = [b"</", name.as_slice()].concat();
                find(xml, &close, tag_end)
                    .and_then(|c| find(xml, b">", c))
                    .map_or(tag_end, |e| e + 1)
            };
            xml[open..end].fill(b' ');
            changed = true;
            i = end;
            continue;
        }
        for (name, whole) in attributes {
            if unwanted(&xml[name], private) {
                xml[whole].fill(b' ');
                changed = true;
            }
        }
        i = tag_end;
    }
    changed
}

fn token_end(xml: &[u8], from: usize) -> usize {
    from + xml[from..].iter().take_while(|&&b| is_name(b)).count()
}

/// Where the name and the whole `name="value"` are.
type Attribute = (Range<usize>, Range<usize>);

/// The attributes of a tag, and where the tag ends (after `>`).
fn attributes(xml: &[u8], mut i: usize) -> (Vec<Attribute>, usize) {
    let mut list = Vec::new();
    while i < xml.len() {
        match xml[i] {
            b'>' => return (list, i + 1),
            b if is_name(b) => {
                let start = i;
                let name_end = token_end(xml, i);
                i = name_end;
                while i < xml.len() && (xml[i].is_ascii_whitespace() || xml[i] == b'=') {
                    i += 1;
                }
                if let Some(quote @ (b'"' | b'\'')) = xml.get(i).copied() {
                    let end = find(xml, &[quote], i + 1).map_or(xml.len(), |e| e + 1);
                    list.push((start..name_end, start..end));
                    i = end;
                }
            }
            _ => i += 1,
        }
    }
    (list, xml.len())
}

// ---------- pictures ----------

/// Cleans everything outside EXIF in a picture of any type, also in a video appended to it
/// (motion photos).
pub fn scrub_image(data: &mut Vec<u8>, private: bool) -> bool {
    let mut changed = if data.starts_with(b"\x89PNG\r\n\x1a\n") {
        scrub_png(data, private)
    } else if data.starts_with(&[0xff, 0xd8]) {
        scrub_jpeg(data, private)
    } else {
        scrub_xmp(data, private)
    };
    let mut from = 4;
    while let Some(ftyp) = find(data, b"ftyp", from) {
        let end = data.len();
        for b in boxes(data, ftyp - 4, end) {
            if &b.kind == b"moov" {
                changed |= scrub_boxes(data, b.content(), private).changed;
            }
        }
        from = ftyp + 4;
    }
    changed
}

fn scrub_jpeg(data: &mut [u8], private: bool) -> bool {
    const EXTENDED: &[u8] = b"http://ns.adobe.com/xmp/extension/\0";
    // GUID, full length and offset follow.
    const EXTENDED_HEADER: usize = EXTENDED.len() + 40;
    let (mut i, mut changed) = (2, false);
    let mut extended: Vec<Range<usize>> = Vec::new();
    while i + 4 <= data.len() && data[i] == 0xff {
        let marker = data[i + 1];
        // Start of scan: the picture itself.
        if marker == 0xda {
            break;
        }
        if marker == 0xff {
            i += 1;
            continue;
        }
        let len = u16::from_be_bytes([data[i + 2], data[i + 3]]) as usize;
        let segment = i + 4..(i + 2 + len.max(2)).min(data.len());
        if segment.start > segment.end {
            break;
        }
        i = segment.end;
        if marker == 0xe1 && data[segment.clone()].starts_with(EXTENDED) {
            if segment.len() > EXTENDED_HEADER {
                extended.push(segment.start + EXTENDED_HEADER..segment.end);
            }
        } else if marker == 0xe1 {
            changed |= scrub_xmp(&mut data[segment], private);
        } else if marker == 0xed {
            changed |= scrub_iptc(&mut data[segment]);
        }
    }
    // Large XMP is split over several segments: a property may cross them.
    let mut whole: Vec<u8> = extended
        .iter()
        .flat_map(|r| data[r.clone()].to_vec())
        .collect();
    if scrub_xmp(&mut whole, private) {
        let mut at = 0;
        for range in extended {
            let len = range.len();
            data[range].copy_from_slice(&whole[at..at + len]);
            at += len;
        }
        changed = true;
    }
    // Pictures after the first one (gain maps, depth) have their own XMP.
    changed | scrub_xmp(&mut data[i..], private)
}

/// IPTC-IIM in a Photoshop segment: city, sublocation, state, country code and name.
fn scrub_iptc(segment: &mut [u8]) -> bool {
    const PLACES: &[u8] = &[90, 92, 95, 100, 101];
    if !segment.starts_with(b"Photoshop 3.0\0") {
        return false;
    }
    let (mut from, mut changed) = (0, false);
    // Resource 0x0404 holds the records.
    while let Some(at) = find(segment, b"8BIM\x04\x04", from) {
        let name = segment.get(at + 6).copied().unwrap_or(0) as usize + 1;
        let size_at = at + 6 + name + name % 2;
        let Some(size) = segment.get(size_at..size_at + 4) else {
            break;
        };
        let size = u32::from_be_bytes([size[0], size[1], size[2], size[3]]) as usize;
        let end = (size_at + 4).saturating_add(size).min(segment.len());
        let mut i = size_at + 4;
        while i + 5 <= end && segment[i] == 0x1c {
            let len = u16::from_be_bytes([segment[i + 3], segment[i + 4]]) as usize;
            // Extended lengths are only used for pictures.
            if len & 0x8000 != 0 {
                break;
            }
            let value = i + 5..(i + 5 + len).min(end);
            if segment[i + 1] == 2
                && PLACES.contains(&segment[i + 2])
                && segment[value.clone()].iter().any(|b| *b != b' ')
            {
                segment[value.clone()].fill(b' ');
                changed = true;
            }
            i = value.end;
        }
        from = end.max(at + 6);
    }
    changed
}

/// XMP in text chunks; the checksum is written again. Compressed XMP is taken out.
fn scrub_png(data: &mut Vec<u8>, private: bool) -> bool {
    const XMP: &[u8] = b"XML:com.adobe.xmp\0";
    let (mut i, mut changed) = (8, false);
    while i + 12 <= data.len() {
        let len = u32::from_be_bytes([data[i], data[i + 1], data[i + 2], data[i + 3]]) as usize;
        let Some(end) = (i + 12).checked_add(len).filter(|e| *e <= data.len()) else {
            break;
        };
        let content = i + 8..end - 4;
        if &data[i + 4..i + 8] == b"iTXt" && data[content.clone()].starts_with(XMP) {
            if data[content.start + XMP.len()] == 1 {
                data.drain(i..end);
                changed = true;
                continue;
            }
            if scrub_xmp(&mut data[content], private) {
                let mut crc = flate2::Crc::new();
                crc.update(&data[i + 4..end - 4]);
                data[end - 4..end].copy_from_slice(&crc.sum().to_be_bytes());
                changed = true;
            }
        }
        i = end;
    }
    changed
}

// ---------- MP4 / MOV ----------

/// A box of an MP4/MOV file.
#[derive(Debug, Clone, Copy)]
pub struct Mp4Box {
    pub kind: [u8; 4],
    pub start: usize,
    header: usize,
    pub end: usize,
}

impl Mp4Box {
    pub fn content(&self) -> Range<usize> {
        self.start + self.header..self.end
    }
}

/// Size and header length of the box starting with `head`; `None` when it is not a box.
/// A size of 0 (to the end of the file) is returned as `rest`.
pub fn box_size(head: &[u8], rest: u64) -> Option<(u64, u64)> {
    let size = u32::from_be_bytes(head.get(..4)?.try_into().ok()?) as u64;
    let (size, header) = match size {
        0 => (rest, 8),
        1 => (u64::from_be_bytes(head.get(8..16)?.try_into().ok()?), 16),
        size => (size, 8),
    };
    (size >= header && size <= rest).then_some((size, header))
}

/// The boxes in `data[start..end]`, up to the first that is none.
fn boxes(data: &[u8], start: usize, end: usize) -> Vec<Mp4Box> {
    let (mut list, mut i) = (Vec::new(), start);
    while i + 8 <= end {
        let Some((size, header)) = box_size(&data[i..end], (end - i) as u64) else {
            break;
        };
        list.push(Mp4Box {
            kind: data[i + 4..i + 8].try_into().expect("4 bytes"),
            start: i,
            header: header as usize,
            end: i + size as usize,
        });
        i += size as usize;
    }
    list
}

/// `meta` has a version in MP4 files but not in QuickTime files.
fn meta_children(data: &[u8], content: Range<usize>) -> Vec<Mp4Box> {
    let quicktime = data[content.clone()].get(4..8) == Some(b"hdlr");
    let start = content.start + if quicktime { 0 } else { 4 };
    if start > content.end {
        return Vec::new();
    }
    boxes(data, start, content.end)
}

/// The names of a `keys` box, in order (the first has the index 1).
fn key_names(data: &[u8], content: Range<usize>) -> Vec<String> {
    let (mut names, mut i) = (Vec::new(), content.start + 8);
    while i + 8 <= content.end {
        let size = u32::from_be_bytes(data[i..i + 4].try_into().expect("4 bytes")) as usize;
        if size < 8 || i + size > content.end {
            break;
        }
        names.push(String::from_utf8_lossy(&data[i + 8..i + size]).into_owned());
        i += size;
    }
    names
}

fn is_place_key(name: &str) -> bool {
    let name = name.to_lowercase();
    name.contains("location") || name.contains("gps")
}

/// Turns a box into free space.
fn free(data: &mut [u8], b: &Mp4Box) {
    data[b.start + 4..b.start + 8].copy_from_slice(b"free");
    data[b.content()].fill(0);
}

/// Removes places from the boxes in `data[range]` (the content of `moov`, or whole boxes).
pub fn scrub_boxes(data: &mut [u8], range: Range<usize>, private: bool) -> Scrubbed {
    let mut result = Scrubbed::default();
    let children = boxes(data, range.start, range.end);
    scrub_list(data, children, private, &mut result);
    result
}

fn scrub_list(data: &mut [u8], list: Vec<Mp4Box>, private: bool, result: &mut Scrubbed) {
    let names = list
        .iter()
        .find(|b| &b.kind == b"keys")
        .map(|b| key_names(data, b.content()))
        .unwrap_or_default();
    for b in list {
        match &b.kind {
            b"moov" | b"udta" | b"trak" | b"mdia" | b"minf" | b"stbl" => {
                let children = boxes(data, b.content().start, b.end);
                scrub_list(data, children, private, result);
            }
            b"meta" => {
                let children = meta_children(data, b.content());
                scrub_list(data, children, private, result);
            }
            b"ilst" => {
                for item in boxes(data, b.content().start, b.end) {
                    let index = u32::from_be_bytes(item.kind) as usize;
                    let name = index.checked_sub(1).and_then(|i| names.get(i));
                    if &item.kind == b"\xa9xyz" {
                        free(data, &item);
                        result.changed = true;
                    } else if name.is_some_and(|n| is_place_key(n)) {
                        for value in boxes(data, item.content().start, item.end) {
                            let content = value.content();
                            if &value.kind == b"data" && content.len() > 8 {
                                // Type 1 is text.
                                let text = data[content.start..content.start + 4] == [0, 0, 0, 1];
                                data[content.start + 8..content.end].fill(if text {
                                    b' '
                                } else {
                                    0
                                });
                                result.changed = true;
                            }
                        }
                    }
                }
            }
            b"\xa9xyz" | b"loci" => {
                free(data, &b);
                result.changed = true;
            }
            b"gps " => result.telemetry = true,
            b"stsd" => {
                let start = b.content().start + 8;
                for entry in boxes(data, start.min(b.end), b.end) {
                    let content = String::from_utf8_lossy(&data[entry.content()]).to_lowercase();
                    result.telemetry |= matches!(&entry.kind, b"gpmd" | b"camm")
                        || (&entry.kind == b"mebx" && content.contains("location"));
                }
            }
            b"XMP_" | b"uuid" => result.changed |= scrub_xmp(&mut data[b.content()], private),
            _ => {}
        }
    }
}

/// What the `moov` box of a video says about the recording.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct VideoInfo {
    /// Local time with offset, as written by the phone (`2024-05-17T14:03:22+0200`).
    pub recorded: Option<String>,
    /// Seconds since 1970, UTC.
    pub created: Option<i64>,
    pub make: Option<String>,
    pub model: Option<String>,
    pub location: Option<(f64, f64)>,
}

/// Seconds between 1904 (MP4) and 1970 (Unix).
const MP4_EPOCH: i64 = 2_082_844_800;

pub fn video_info(moov: &[u8]) -> VideoInfo {
    let mut info = VideoInfo::default();
    collect_info(moov, boxes(moov, 0, moov.len()), &mut info);
    info
}

fn collect_info(data: &[u8], list: Vec<Mp4Box>, info: &mut VideoInfo) {
    let names = list
        .iter()
        .find(|b| &b.kind == b"keys")
        .map(|b| key_names(data, b.content()))
        .unwrap_or_default();
    for b in list {
        let content = &data[b.content()];
        match &b.kind {
            b"moov" | b"udta" => {
                collect_info(data, boxes(data, b.content().start, b.end), info);
            }
            b"meta" => collect_info(data, meta_children(data, b.content()), info),
            b"mvhd" => {
                let seconds = match content.first() {
                    Some(0) => content
                        .get(4..8)
                        .map(|t| u32::from_be_bytes(t.try_into().expect("4 bytes")) as i64),
                    Some(1) => content
                        .get(4..12)
                        .map(|t| i64::from_be_bytes(t.try_into().expect("8 bytes"))),
                    _ => None,
                };
                // Cameras without a clock write 0 or a date before digital videos.
                const YEAR_1990: i64 = 631_152_000;
                info.created = seconds
                    .and_then(|s| s.checked_sub(MP4_EPOCH))
                    .filter(|s| *s >= YEAR_1990);
            }
            b"ilst" => {
                for item in boxes(data, b.content().start, b.end) {
                    let index = u32::from_be_bytes(item.kind) as usize;
                    let name = index
                        .checked_sub(1)
                        .and_then(|i| names.get(i).cloned())
                        .unwrap_or_else(|| item.kind.iter().map(|&c| c as char).collect());
                    let value = boxes(data, item.content().start, item.end)
                        .into_iter()
                        .find(|v| &v.kind == b"data")
                        .and_then(|v| data[v.content()].get(8..));
                    if let Some(value) = value {
                        set_info(info, &name, value);
                    }
                }
            }
            [0xa9, ..] => {
                // Length, language, text.
                let len = content
                    .get(..2)
                    .map_or(0, |l| u16::from_be_bytes([l[0], l[1]]) as usize);
                if let Some(value) = content.get(4..4 + len) {
                    let name: String = b.kind.iter().map(|&c| c as char).collect();
                    set_info(info, &name, value);
                }
            }
            _ => {}
        }
    }
}

fn set_info(info: &mut VideoInfo, name: &str, value: &[u8]) {
    let text = String::from_utf8_lossy(value)
        .trim_matches(['\0', ' '])
        .to_string();
    if text.is_empty() {
        return;
    }
    let slot = match name {
        "com.apple.quicktime.creationdate" | "\u{a9}day" => &mut info.recorded,
        "com.apple.quicktime.make" | "com.android.manufacturer" | "\u{a9}mak" => &mut info.make,
        "com.apple.quicktime.model" | "com.android.model" | "\u{a9}mod" => &mut info.model,
        "com.apple.quicktime.location.ISO6709" | "\u{a9}xyz" => {
            info.location = info.location.or_else(|| iso6709(&text));
            return;
        }
        _ => return,
    };
    // The phone's own key wins over the older `©` boxes.
    if slot.is_none() || name.starts_with("com.") {
        *slot = Some(text);
    }
}

/// `+48.1371+011.5754+519.000/` → degrees.
fn iso6709(text: &str) -> Option<(f64, f64)> {
    let second = text.get(1..)?.find(['+', '-'])? + 1;
    let end = text[second + 1..]
        .find(['+', '-', '/'])
        .map_or(text.len(), |i| i + second + 1);
    let lat: f64 = text[..second].parse().ok()?;
    let lon: f64 = text[second..end].parse().ok()?;
    (lat.abs() <= 90.0 && lon.abs() <= 180.0).then_some((lat, lon))
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    pub fn mp4_box(kind: &[u8; 4], content: &[u8]) -> Vec<u8> {
        let mut b = ((content.len() + 8) as u32).to_be_bytes().to_vec();
        b.extend_from_slice(kind);
        b.extend_from_slice(content);
        b
    }

    /// 2024-05-17 12:03:22 UTC
    pub const CREATED: i64 = 1_715_947_402;

    pub fn mvhd() -> Vec<u8> {
        let mut content = vec![0; 100];
        content[4..8].copy_from_slice(&((CREATED + MP4_EPOCH) as u32).to_be_bytes());
        mp4_box(b"mvhd", &content)
    }

    fn text_box(kind: &[u8; 4], text: &str) -> Vec<u8> {
        let mut content = (text.len() as u16).to_be_bytes().to_vec();
        content.extend_from_slice(&[0x15, 0xc7]);
        content.extend_from_slice(text.as_bytes());
        mp4_box(kind, &content)
    }

    /// `moov` of an Android phone.
    pub fn android_moov() -> Vec<u8> {
        let udta = mp4_box(b"udta", &text_box(b"\xa9xyz", "+48.1371+011.5754/"));
        mp4_box(b"moov", &[mvhd(), udta].concat())
    }

    /// `moov` of an iPhone: named keys and their values.
    pub fn iphone_moov() -> Vec<u8> {
        let entries = [
            (
                "com.apple.quicktime.location.ISO6709",
                "+48.1371+011.5754+519.0/",
            ),
            ("com.apple.quicktime.make", "Apple"),
            ("com.apple.quicktime.model", "iPhone 15 Pro"),
            (
                "com.apple.quicktime.creationdate",
                "2024-05-17T14:03:22+0200",
            ),
        ];
        let mut keys = [0u32.to_be_bytes(), (entries.len() as u32).to_be_bytes()].concat();
        let mut ilst = Vec::new();
        for (i, (name, value)) in entries.iter().enumerate() {
            keys.extend(mp4_box(b"mdta", name.as_bytes()));
            let data = [&[0, 0, 0, 1, 0, 0, 0, 0], value.as_bytes()].concat();
            ilst.extend(mp4_box(
                &(i as u32 + 1).to_be_bytes(),
                &mp4_box(b"data", &data),
            ));
        }
        let meta = [
            mp4_box(b"hdlr", &[0; 24]),
            mp4_box(b"keys", &keys),
            mp4_box(b"ilst", &ilst),
        ]
        .concat();
        mp4_box(b"moov", &[mvhd(), mp4_box(b"meta", &meta)].concat())
    }

    fn contains(data: &[u8], text: &str) -> bool {
        find(data, text.as_bytes(), 0).is_some()
    }

    pub const XMP: &str = r#"<x:xmpmeta><rdf:RDF><rdf:Description rdf:about="" xmp:Rating="5"
 exif:GPSLatitude="48,8.229N" photoshop:City='München' aux:SerialNumber="C39X" crs:Location="x>y">
 <exif:GPSLongitude>11,34.567E</exif:GPSLongitude><Iptc4xmpExt:LocationShown><rdf:Bag><rdf:li>
 Marienplatz</rdf:li></rdf:Bag></Iptc4xmpExt:LocationShown><!-- <a:b --><dc:title>City</dc:title>
 </rdf:Description></rdf:RDF></x:xmpmeta>"#;

    #[test]
    fn xmp_loses_the_place_and_nothing_else() {
        let mut data = XMP.as_bytes().to_vec();
        assert!(scrub_xmp(&mut data, false));
        assert_eq!(data.len(), XMP.len());
        for gone in ["48,8", "11,34", "München", "Marienplatz", "GPS"] {
            assert!(!contains(&data, gone), "{gone}");
        }
        for kept in [
            r#"xmp:Rating="5""#,
            "C39X",
            r#"crs:Location="x>y""#,
            "<dc:title>City</dc:title>",
        ] {
            assert!(contains(&data, kept), "{kept}");
        }
        assert!(!scrub_xmp(&mut data, false), "nothing left");
        assert!(scrub_xmp(&mut data, true));
        assert!(!contains(&data, "C39X"));
    }

    fn segment(marker: u8, content: &[u8]) -> Vec<u8> {
        let mut s = vec![0xff, marker];
        s.extend(((content.len() + 2) as u16).to_be_bytes());
        s.extend_from_slice(content);
        s
    }

    #[test]
    fn jpeg_with_xmp_iptc_split_xmp_and_a_motion_video() {
        let header = |offset: u32| {
            let mut h = b"http://ns.adobe.com/xmp/extension/\0".to_vec();
            h.extend([b'A'; 32]);
            h.extend((XMP.len() as u32).to_be_bytes());
            h.extend(offset.to_be_bytes());
            h
        };
        // Split inside the latitude.
        let cut = XMP.find("8.229").unwrap();
        let mut iptc = b"Photoshop 3.0\08BIM\x04\x04\0\0".to_vec();
        let records = b"\x1c\x02\x5a\0\x06Munich\x1c\x02\x78\0\x04Text";
        iptc.extend((records.len() as u32).to_be_bytes());
        iptc.extend_from_slice(records);
        let mut jpeg = [
            vec![0xff, 0xd8],
            segment(
                0xe1,
                &[b"http://ns.adobe.com/xap/1.0/\0", XMP.as_bytes()].concat(),
            ),
            segment(0xe1, &[header(0), XMP.as_bytes()[..cut].to_vec()].concat()),
            segment(
                0xe1,
                &[header(cut as u32), XMP.as_bytes()[cut..].to_vec()].concat(),
            ),
            segment(0xed, &iptc),
            segment(0xda, &[0; 4]),
            b"pixels\xff\xd9".to_vec(),
            mp4_box(b"ftyp", b"mp42"),
            android_moov(),
        ]
        .concat();
        let len = jpeg.len();
        assert!(scrub_image(&mut jpeg, false));
        assert_eq!(jpeg.len(), len);
        for gone in ["48,", "8.229", "München", "Munich", "+48.1371"] {
            assert!(!contains(&jpeg, gone), "{gone}");
        }
        assert!(contains(&jpeg, "Text"));
        assert!(contains(&jpeg, "pixels"));
        assert!(!scrub_image(&mut jpeg, false));
    }

    #[test]
    fn png_checksums_stay_valid() {
        let chunk = |kind: &[u8], content: &[u8]| {
            let mut c = (content.len() as u32).to_be_bytes().to_vec();
            c.extend_from_slice(kind);
            c.extend_from_slice(content);
            let mut crc = flate2::Crc::new();
            crc.update(&c[4..]);
            c.extend(crc.sum().to_be_bytes());
            c
        };
        let plain = [b"XML:com.adobe.xmp\0\0\0\0\0", XMP.as_bytes()].concat();
        let packed = b"XML:com.adobe.xmp\0\x01\0\0\0zzz";
        let end = chunk(b"IEND", b"");
        let mut png = [
            b"\x89PNG\r\n\x1a\n".to_vec(),
            chunk(b"iTXt", &plain),
            chunk(b"iTXt", packed),
            end.clone(),
        ]
        .concat();
        assert!(scrub_image(&mut png, false));
        assert!(!contains(&png, "GPS"));
        assert!(!contains(&png, "zzz"));
        let mut cleaned = plain;
        scrub_xmp(&mut cleaned, false);
        assert!(png.ends_with(&[chunk(b"iTXt", &cleaned), end].concat()));
    }

    #[test]
    fn videos_lose_the_place_but_not_date_and_camera() {
        for mut moov in [android_moov(), iphone_moov()] {
            let before = video_info(&moov);
            assert_eq!(before.location, Some((48.1371, 11.5754)));
            assert_eq!(before.created, Some(CREATED));
            let len = moov.len();
            assert!(scrub_boxes(&mut moov, 0..len, false).changed);
            assert_eq!(moov.len(), len);
            assert!(!contains(&moov, "48.13"));
            let after = video_info(&moov);
            assert_eq!(
                after,
                VideoInfo {
                    location: None,
                    ..before
                }
            );
            assert!(!scrub_boxes(&mut moov, 0..len, false).telemetry);
        }
        let iphone = video_info(&iphone_moov());
        assert_eq!(iphone.model.as_deref(), Some("iPhone 15 Pro"));
        assert_eq!(iphone.recorded.as_deref(), Some("2024-05-17T14:03:22+0200"));
    }

    #[test]
    fn a_position_track_is_reported() {
        let entry = mp4_box(b"gpmd", &[0; 8]);
        let stsd = mp4_box(b"stsd", &[vec![0; 8], entry].concat());
        let mut moov = stsd;
        for kind in [b"stbl", b"minf", b"mdia", b"trak", b"moov"] {
            moov = mp4_box(kind, &moov);
        }
        let len = moov.len();
        let found = scrub_boxes(&mut moov, 0..len, false);
        assert_eq!(
            found,
            Scrubbed {
                changed: false,
                telemetry: true
            }
        );
    }

    #[test]
    fn damaged_data_does_not_panic() {
        let mut state = 7u32;
        for source in [iphone_moov(), android_moov(), XMP.as_bytes().to_vec()] {
            for _ in 0..3000 {
                let mut data = source.clone();
                for _ in 0..4 {
                    state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                    let at = state as usize % data.len();
                    data[at] = (state >> 24) as u8;
                }
                data.truncate(state as usize % source.len() + 1);
                video_info(&data);
                let len = data.len();
                scrub_boxes(&mut data, 0..len, true);
                scrub_image(&mut data, true);
                let mut jpeg = [&[0xff, 0xd8, 0xff, 0xed][..], &data].concat();
                scrub_image(&mut jpeg, true);
            }
        }
    }

    #[test]
    fn iso_6709() {
        assert_eq!(iso6709("-33.8688+151.2093/"), Some((-33.8688, 151.2093)));
        assert_eq!(iso6709("+00.0"), None);
        assert_eq!(iso6709("nowhere"), None);
    }
}
