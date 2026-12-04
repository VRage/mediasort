//! Release-name parser: extracts title, year, season/episode, quality tags and group from file names.
//!
//! The name is normalized (`.` and `_` become spaces, byte offsets stay the same), then markers
//! are located. The title is everything before the earliest of: episode marker, year, quality tag.

use std::sync::LazyLock;

use mediasort_domain::{HdrFormat, Language, ReleaseInfo};
use regex::{Match, Regex};

fn re(pattern: &str) -> Regex {
    Regex::new(pattern).expect("built-in regex is valid")
}

static EXTENSION: LazyLock<Regex> = LazyLock::new(|| {
    re(r"(?i)\.(?:mkv|mp4|m4v|avi|mov|wmv|ts|m2ts|webm|mpe?g|srt|ass|ssa|sub|idx|vtt|nfo)$")
});
static LEADING_GROUP: LazyLock<Regex> = LazyLock::new(|| re(r"^\[([^\]]+)\]\s*"));
static CRC: LazyLock<Regex> = LazyLock::new(|| re(r"\s*[\[(][0-9A-Fa-f]{8}[\])]"));
static SXXEYY: LazyLock<Regex> =
    LazyLock::new(|| re(r"(?i)\bS(\d{1,2}) ?E(\d{1,3})((?:-?E\d{1,3}|-\d{1,3}\b)*)"));
static WORDS: LazyLock<Regex> =
    LazyLock::new(|| re(r"(?i)\b(?:Season|Staffel) ?(\d{1,2}) ?(?:Episode|Folge|Ep) ?(\d{1,3})\b"));
static NXM: LazyLock<Regex> = LazyLock::new(|| re(r"(?i)\b(\d{1,2})x(\d{2,3})\b"));
static ABSOLUTE: LazyLock<Regex> = LazyLock::new(|| re(r" - (\d{1,4})(?:v\d)?(?: |\(|\[|$)"));
static DIGITS: LazyLock<Regex> = LazyLock::new(|| re(r"\d+"));
static YEAR: LazyLock<Regex> = LazyLock::new(|| re(r"\b((?:19|20)\d{2})\b"));
static RESOLUTION: LazyLock<Regex> =
    LazyLock::new(|| re(r"(?i)\b(4320|2160|1440|1080|720|576|540|480|360)([pi])\b|\b(?:4K|UHD)\b"));
static SOURCE: LazyLock<Regex> = LazyLock::new(|| {
    re(r"(?i)\b(?:Blu-?Ray|BDRip|BRRip|WEB-?DL|WEB-?Rip|WEB|HDTV|PDTV|DVDRip|DVD|Remux|HDRip)\b")
});
static VIDEO_CODEC: LazyLock<Regex> =
    LazyLock::new(|| re(r"(?i)\b(?:x264|x265|H ?264|H ?265|HEVC|AVC|XviD|DivX|AV1|VP9)\b"));
static AUDIO_CODEC: LazyLock<Regex> = LazyLock::new(|| {
    re(
        r"(?i)\b(?:TrueHD|DTS-?HD(?: ?MA)?|DTS-?X|DTS|DDP(?:\d ?\d)?|DD(?:\d ?\d)?|E-?AC-?3|AC3|AAC(?:\d ?\d)?|FLAC|MP3|Opus|Atmos)\b",
    )
});
static HDR: LazyLock<Regex> =
    LazyLock::new(|| re(r"(?i)\b(?:HDR10Plus|HDR10|HDR|DV|DoVi|Dolby ?Vision|HLG)\b"));
static OTHER_TAGS: LazyLock<Regex> = LazyLock::new(|| {
    re(
        r"(?i)\b(?:German|Deutsch|English|Multi|DL|Dubbed|Subbed|Proper|Repack|Internal|Extended|Uncut|Unrated|Remastered|Complete|10bit|8bit|AMZN|NF|DSNP|ATVP|HMAX)\b",
    )
});
static LANGUAGE_NAMES: LazyLock<Regex> =
    LazyLock::new(|| re(r"(?i)\b(?:German|Deutsch|English|French|Spanish|Italian|Japanese)\b"));
/// Part markers that also end the title.
static PART_TAG: LazyLock<Regex> = LazyLock::new(|| re(r"(?i)\b(?:CD|Disc|Disk|Pt) ?\d{1,2}\b"));
static PART: LazyLock<Regex> = LazyLock::new(|| re(r"(?i)\b(?:CD|Disc|Disk|Pt|Part) ?(\d{1,2})\b"));
static GROUP: LazyLock<Regex> = LazyLock::new(|| re(r"-([A-Za-z0-9]+)\s*$"));
static BRACKETS: LazyLock<Regex> = LazyLock::new(|| re(r"\[[^\]]*\]|\(\s*\)"));

/// Parses a file name (a path is allowed; only the last component is used).
pub fn parse_release(file_name: &str) -> ReleaseInfo {
    let mut info = ReleaseInfo::default();
    let base = file_name.rsplit(['/', '\\']).next().unwrap_or("").trim();
    let mut name = EXTENSION.replace(base, "").into_owned();
    if let Some(c) = LEADING_GROUP.captures(&name) {
        info.group = Some(c[1].trim().to_string());
        let end = c.get(0).map_or(0, |m| m.end());
        name = name[end..].to_string();
    }
    let name = CRC.replace_all(&name, "");
    let norm: String = name
        .chars()
        .map(|c| if c == '.' || c == '_' { ' ' } else { c })
        .collect();

    let marker = find_episode(&norm, &mut info);
    let tags = detect_tags(&norm, &mut info);
    // With an episode marker the title ends there; tags before it are part of the title.
    let mut cut = marker.or(tags);

    let limit = cut.unwrap_or(norm.len());
    let year = YEAR
        .captures_iter(&norm)
        .filter_map(|c| c.get(1))
        .filter(|m| m.start() > 0 && m.start() < limit)
        .last();
    if let Some(y) = year {
        info.year = y.as_str().parse().ok();
        cut = Some(y.start());
    }

    let after_cut = cut.unwrap_or(0);
    info.part = PART
        .captures_iter(&norm)
        .filter(|c| c.get(0).is_some_and(|m| m.start() >= after_cut))
        .find_map(|c| c[1].parse().ok());

    if info.group.is_none() {
        if let (Some(c), Some(cut)) = (GROUP.captures(&norm), cut) {
            let group = c.get(1).expect("group 1 exists");
            if group.start() > cut && !is_tag(group.as_str()) {
                info.group = Some(group.as_str().to_string());
            }
        }
    }

    info.title = clean_title(&norm[..cut.unwrap_or(norm.len())]);
    info
}

fn find_episode(norm: &str, info: &mut ReleaseInfo) -> Option<usize> {
    if let Some(c) = SXXEYY.captures(norm) {
        info.season = c[1].parse().ok();
        info.episodes = std::iter::once(&c[2])
            .chain(DIGITS.find_iter(&c[3]).map(|m| m.as_str()))
            .filter_map(|d| d.parse().ok())
            .collect();
        return c.get(0).map(|m| m.start());
    }
    for pattern in [&*WORDS, &*NXM] {
        if let Some(c) = pattern.captures(norm) {
            info.season = c[1].parse().ok();
            info.episodes = c[2].parse().ok().into_iter().collect();
            return c.get(0).map(|m| m.start());
        }
    }
    if let Some(c) = ABSOLUTE.captures(norm) {
        let number = &c[1];
        if !YEAR.is_match(number) {
            info.absolute = number.parse().ok();
            return c.get(0).map(|m| m.start());
        }
    }
    None
}

/// Fills the quality fields and returns where the first tag starts.
fn detect_tags(norm: &str, info: &mut ReleaseInfo) -> Option<usize> {
    let mut starts = Vec::new();
    if let Some(c) = RESOLUTION.captures(norm) {
        starts.push(c.get(0).map_or(0, |m| m.start()));
        info.video_format = Some(match (c.get(1), c.get(2)) {
            (Some(height), Some(scan)) => {
                format!("{}{}", height.as_str(), scan.as_str().to_ascii_lowercase())
            }
            _ => "2160p".to_string(),
        });
    }
    if let Some(m) = SOURCE.find(norm) {
        starts.push(m.start());
        info.source = canonical_source(m.as_str());
    }
    if let Some(m) = VIDEO_CODEC.find(norm) {
        starts.push(m.start());
        info.video_codec = canonical_video_codec(m.as_str());
    }
    if let Some(m) = AUDIO_CODEC.find(norm) {
        starts.push(m.start());
        info.audio_codec = canonical_audio_codec(m.as_str(), followed_by_plus(norm, &m));
    }
    let hdr: Vec<Match> = HDR.find_iter(norm).collect();
    if let Some(first) = hdr.first() {
        starts.push(first.start());
        info.hdr = best_hdr(norm, &hdr);
    }
    for pattern in [&*OTHER_TAGS, &*PART_TAG] {
        if let Some(m) = pattern.find(norm) {
            starts.push(m.start());
        }
    }
    for m in LANGUAGE_NAMES.find_iter(norm) {
        let name = if m.as_str().eq_ignore_ascii_case("deutsch") {
            "German"
        } else {
            m.as_str()
        };
        if let Some(language) = Language::find(name) {
            if !info.languages.contains(&language) {
                info.languages.push(language);
            }
        }
    }
    starts.into_iter().min()
}

fn key(text: &str) -> String {
    text.chars()
        .filter(char::is_ascii_alphanumeric)
        .collect::<String>()
        .to_ascii_lowercase()
}

fn followed_by_plus(norm: &str, m: &Match) -> bool {
    norm[m.end()..].starts_with('+')
}

fn is_tag(token: &str) -> bool {
    [
        &*RESOLUTION,
        &*SOURCE,
        &*VIDEO_CODEC,
        &*AUDIO_CODEC,
        &*HDR,
        &*OTHER_TAGS,
    ]
    .iter()
    .any(|r| {
        r.find(token)
            .is_some_and(|m| m.as_str().len() == token.len())
    })
}

fn canonical_source(text: &str) -> Option<String> {
    let label = match key(text).as_str() {
        "bluray" => "BluRay",
        "bdrip" => "BDRip",
        "brrip" => "BRRip",
        "webdl" => "WEB-DL",
        "webrip" => "WEBRip",
        "web" => "WEB",
        "hdtv" => "HDTV",
        "pdtv" => "PDTV",
        "dvdrip" => "DVDRip",
        "dvd" => "DVD",
        "remux" => "Remux",
        "hdrip" => "HDRip",
        _ => return None,
    };
    Some(label.to_string())
}

fn canonical_video_codec(text: &str) -> Option<String> {
    let label = match key(text).as_str() {
        "x264" => "x264",
        "x265" => "x265",
        "h264" => "H.264",
        "h265" => "H.265",
        "hevc" => "HEVC",
        "avc" => "AVC",
        "xvid" => "XviD",
        "divx" => "DivX",
        "av1" => "AV1",
        "vp9" => "VP9",
        _ => return None,
    };
    Some(label.to_string())
}

fn canonical_audio_codec(text: &str, plus: bool) -> Option<String> {
    let k = key(text);
    let label = if k.starts_with("truehd") {
        "TrueHD"
    } else if k.starts_with("dtshd") {
        "DTS-HD"
    } else if k.starts_with("dtsx") {
        "DTS-X"
    } else if k.starts_with("dts") {
        "DTS"
    } else if k.starts_with("ddp") || k.starts_with("eac3") || (k.starts_with("dd") && plus) {
        "EAC3"
    } else if k.starts_with("dd") || k.starts_with("ac3") {
        "AC3"
    } else if k.starts_with("aac") {
        "AAC"
    } else if k.starts_with("flac") {
        "FLAC"
    } else if k.starts_with("mp3") {
        "MP3"
    } else if k.starts_with("opus") {
        "Opus"
    } else {
        return None;
    };
    Some(label.to_string())
}

/// Dolby Vision wins over HDR10+, which wins over HDR10 and HLG.
fn best_hdr(norm: &str, matches: &[Match]) -> Option<HdrFormat> {
    let formats: Vec<HdrFormat> = matches
        .iter()
        .filter_map(|m| match key(m.as_str()).as_str() {
            "dv" | "dovi" | "dolbyvision" => Some(HdrFormat::DolbyVision),
            "hdr10plus" => Some(HdrFormat::Hdr10Plus),
            "hdr10" if followed_by_plus(norm, m) => Some(HdrFormat::Hdr10Plus),
            "hdr10" | "hdr" => Some(HdrFormat::Hdr10),
            "hlg" => Some(HdrFormat::Hlg),
            _ => None,
        })
        .collect();
    [
        HdrFormat::DolbyVision,
        HdrFormat::Hdr10Plus,
        HdrFormat::Hdr10,
        HdrFormat::Hlg,
    ]
    .into_iter()
    .find(|f| formats.contains(f))
}

fn clean_title(raw: &str) -> String {
    let without_brackets = BRACKETS.replace_all(raw, "");
    let collapsed = without_brackets
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    collapsed
        .trim_matches(|c: char| c.is_whitespace() || "-([{".contains(c))
        .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use mediasort_domain::{HdrFormat, Language};

    fn p(name: &str) -> ReleaseInfo {
        parse_release(name)
    }

    #[test]
    fn scene_episode() {
        let r = p("The.Mandalorian.S02E05.1080p.WEB.H264-GLHF.mkv");
        assert_eq!(r.title, "The Mandalorian");
        assert_eq!((r.season, r.episodes.clone()), (Some(2), vec![5]));
        assert_eq!(r.video_format.as_deref(), Some("1080p"));
        assert_eq!(r.source.as_deref(), Some("WEB"));
        assert_eq!(r.video_codec.as_deref(), Some("H.264"));
        assert_eq!(r.group.as_deref(), Some("GLHF"));
        assert!(r.is_episode());
    }

    #[test]
    fn episode_with_title_in_name() {
        let r = p("Breaking.Bad.S05E14.Ozymandias.720p.BluRay.x264-DEMAND.mkv");
        assert_eq!(r.title, "Breaking Bad");
        assert_eq!((r.season, r.episode()), (Some(5), Some(14)));
        assert_eq!(r.video_format.as_deref(), Some("720p"));
        assert_eq!(r.source.as_deref(), Some("BluRay"));
        assert_eq!(r.video_codec.as_deref(), Some("x264"));
        assert_eq!(r.group.as_deref(), Some("DEMAND"));
    }

    #[test]
    fn year_before_episode_marker() {
        let r = p("Doctor.Who.2005.S01E01.Rose.DVDRip.XviD.avi");
        assert_eq!(r.title, "Doctor Who");
        assert_eq!(r.year, Some(2005));
        assert_eq!((r.season, r.episode()), (Some(1), Some(1)));
        assert_eq!(r.source.as_deref(), Some("DVDRip"));
        assert_eq!(r.video_codec.as_deref(), Some("XviD"));
        assert_eq!(r.group, None);
    }

    #[test]
    fn year_as_title() {
        let r = p("1883.S01E02.mkv");
        assert_eq!(r.title, "1883");
        assert_eq!(r.year, None);
    }

    #[test]
    fn nxm_notation_with_underscores() {
        let r = p("show_name_1x02_title.mp4");
        assert_eq!(r.title, "show name");
        assert_eq!((r.season, r.episode()), (Some(1), Some(2)));
    }

    #[test]
    fn resolution_is_not_nxm() {
        let r = p("Movie.1920x1080.mkv");
        assert_eq!(r.season, None);
    }

    #[test]
    fn multi_episode_variants() {
        for name in [
            "Friends.S01E01E02.mkv",
            "Friends.S01E01-E02.mkv",
            "Friends.S01E01-02.mkv",
        ] {
            let r = p(name);
            assert_eq!(r.title, "Friends", "{name}");
            assert_eq!(r.episodes, vec![1, 2], "{name}");
        }
    }

    #[test]
    fn german_words() {
        let r = p("Die.Serie.Staffel.2.Folge.3.mkv");
        assert_eq!(r.title, "Die Serie");
        assert_eq!((r.season, r.episode()), (Some(2), Some(3)));
        let r = p("Show Season 1 Episode 10.mkv");
        assert_eq!((r.season, r.episode()), (Some(1), Some(10)));
    }

    #[test]
    fn german_uhd_release() {
        let r = p("Dark.S01E01.German.DL.2160p.UHD.BluRay.HDR10.x265-GROUP.mkv");
        assert_eq!(r.title, "Dark");
        assert_eq!(r.languages, vec![Language::find("de").unwrap()]);
        assert_eq!(r.video_format.as_deref(), Some("2160p"));
        assert_eq!(r.hdr, Some(HdrFormat::Hdr10));
        assert_eq!(r.video_codec.as_deref(), Some("x265"));
        assert_eq!(r.group.as_deref(), Some("GROUP"));
    }

    #[test]
    fn web_dl_with_dolby_vision_and_ddp() {
        let r = p("Show.S03E04.DV.HDR.2160p.WEB-DL.DDP5.1.Atmos.H.265-FLUX.mkv");
        assert_eq!(r.hdr, Some(HdrFormat::DolbyVision));
        assert_eq!(r.audio_codec.as_deref(), Some("EAC3"));
        assert_eq!(r.video_codec.as_deref(), Some("H.265"));
        assert_eq!(r.source.as_deref(), Some("WEB-DL"));
        assert_eq!(r.group.as_deref(), Some("FLUX"));
    }

    #[test]
    fn hdr10_plus_and_hlg() {
        assert_eq!(
            p("Show.S01E01.HDR10+.2160p.mkv").hdr,
            Some(HdrFormat::Hdr10Plus)
        );
        assert_eq!(
            p("Show.S01E01.HDR10Plus.2160p.mkv").hdr,
            Some(HdrFormat::Hdr10Plus)
        );
        assert_eq!(p("Show.S01E01.HLG.2160p.mkv").hdr, Some(HdrFormat::Hlg));
        assert_eq!(
            p("Show.S01E01.Dolby.Vision.mkv").hdr,
            Some(HdrFormat::DolbyVision)
        );
    }

    #[test]
    fn audio_codecs() {
        let cases = [
            ("A.S01E01.DD+.mkv", "EAC3"),
            ("A.S01E01.DD5.1.mkv", "AC3"),
            ("A.S01E01.AC3.mkv", "AC3"),
            ("A.S01E01.AAC2.0.mkv", "AAC"),
            ("A.S01E01.DTS-HD.MA.mkv", "DTS-HD"),
            ("A.S01E01.DTS.mkv", "DTS"),
            ("A.S01E01.TrueHD.7.1.Atmos.mkv", "TrueHD"),
            ("A.S01E01.FLAC.mkv", "FLAC"),
        ];
        for (name, codec) in cases {
            assert_eq!(p(name).audio_codec.as_deref(), Some(codec), "{name}");
        }
    }

    #[test]
    fn anime_fansub() {
        let r = p("[SubsPlease] Frieren - 12 (1080p) [ABCD1234].mkv");
        assert_eq!(r.group.as_deref(), Some("SubsPlease"));
        assert_eq!(r.title, "Frieren");
        assert_eq!(r.absolute, Some(12));
        assert_eq!(r.video_format.as_deref(), Some("1080p"));
        assert!(r.is_episode());
    }

    #[test]
    fn anime_dash_year_is_not_absolute() {
        let r = p("Movie - 2009.mkv");
        assert_eq!(r.absolute, None);
        assert_eq!(r.year, Some(2009));
    }

    #[test]
    fn movie_with_many_tags() {
        let r = p("Avatar.2009.EXTENDED.2160p.UHD.BluRay.x265.10bit.HDR.TrueHD.7.1.Atmos-GRP.mkv");
        assert_eq!(r.title, "Avatar");
        assert_eq!(r.year, Some(2009));
        assert_eq!(r.video_format.as_deref(), Some("2160p"));
        assert_eq!(r.hdr, Some(HdrFormat::Hdr10));
        assert_eq!(r.audio_codec.as_deref(), Some("TrueHD"));
        assert_eq!(r.group.as_deref(), Some("GRP"));
        assert!(!r.is_episode());
    }

    #[test]
    fn movie_titles_containing_years() {
        let r = p("2001.A.Space.Odyssey.1968.1080p.BluRay.x264.mkv");
        assert_eq!(r.title, "2001 A Space Odyssey");
        assert_eq!(r.year, Some(1968));
        let r = p("Blade.Runner.2049.2017.1080p.WEB.mkv");
        assert_eq!(r.title, "Blade Runner 2049");
        assert_eq!(r.year, Some(2017));
    }

    #[test]
    fn movie_with_year_in_parentheses() {
        let r = p("The Matrix (1999) [1080p].mkv");
        assert_eq!(r.title, "The Matrix");
        assert_eq!(r.year, Some(1999));
        assert_eq!(r.video_format.as_deref(), Some("1080p"));
    }

    #[test]
    fn hyphenated_title_without_tags_has_no_group() {
        let r = p("Spider-Man.mkv");
        assert_eq!(r.title, "Spider-Man");
        assert_eq!(r.group, None);
    }

    #[test]
    fn part_index() {
        let r = p("Movie.Name.2010.CD2.avi");
        assert_eq!(r.title, "Movie Name");
        assert_eq!(r.part, Some(2));
        assert_eq!(p("Kill.Bill.Part.1.2003.mkv").title, "Kill Bill Part 1");
    }

    #[test]
    fn path_and_subtitle_suffix() {
        let r = p(r"C:\TV\Show\Show.S01E01.mkv");
        assert_eq!(r.title, "Show");
        let r = p("/tv/Show.Name.S01E03.de.srt");
        assert_eq!(r.title, "Show Name");
        assert_eq!(r.episode(), Some(3));
    }

    #[test]
    fn four_k_alias() {
        assert_eq!(
            p("Movie.2020.4K.mkv").video_format.as_deref(),
            Some("2160p")
        );
    }

    #[test]
    fn country_suffix_stays_in_title() {
        assert_eq!(p("The.Office.US.S01E01.mkv").title, "The Office US");
    }

    #[test]
    fn empty_and_unknown_names() {
        assert_eq!(p(""), ReleaseInfo::default());
        let r = p("holiday video.mp4");
        assert_eq!(r.title, "holiday video");
        assert!(!r.is_episode());
    }
}
