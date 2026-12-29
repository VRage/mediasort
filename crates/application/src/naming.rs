//! What the name of a file is made from, and changes the user makes to it in a preview: other
//! values for the bindings, or a name and folder of their own.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use mediasort_domain::{Episode, Language, MediaInfo, Movie, Photo, Taken, Track};
use mediasort_format::{
    Bindings, Format, MethodRegistry, RenderOptions, Value, normalize_path, sanitize_value,
};

use crate::bindings::{
    FileContext, MEDIA_NAMES, episode_bindings, movie_bindings, music_bindings, photo_bindings,
    text_value,
};
use crate::ports::{TagEdit, TagField};
use crate::rename::{Category, PlanOutcome, SkipReason};

/// What a file was identified as.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Identified {
    Episode(Episode),
    Movie(Movie),
    Track(Track),
    Photo(Photo),
}

/// Changes of the user to the name of one file.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Edit {
    /// Binding (see [`Naming::fields`]) → new value; an empty value leaves it undefined.
    pub bindings: BTreeMap<String, String>,
    /// File name without extension, instead of the one the format gives.
    pub name: Option<String>,
    /// Folder instead of the one the format gives.
    pub folder: Option<String>,
    /// Music: the values of `bindings` are written into the tags of the file too.
    pub tags: bool,
}

impl Edit {
    pub fn is_empty(&self) -> bool {
        self.bindings.is_empty() && self.name.is_none() && self.folder.is_none()
    }

    /// This edit for a file that follows the edited one; `own` changes of that file win.
    pub(crate) fn for_follower(&self, name: Option<String>, own: Option<&Edit>) -> Edit {
        let mut edit = Edit {
            name,
            ..self.clone()
        };
        if let Some(own) = own {
            edit.bindings.extend(own.bindings.clone());
            edit.name = own.name.clone().or(edit.name);
            edit.folder = own.folder.clone().or(edit.folder);
        }
        edit
    }
}

/// A binding that can be changed for a file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Field {
    /// `albumArtist`, `s`, `localize.de.n` …
    pub name: String,
    pub value: Option<String>,
    /// The format uses it (itself, or a binding made from it: `s` for `{s00e00}`).
    pub used: bool,
}

/// Everything the name of a file is made from.
#[derive(Debug, Clone, PartialEq)]
pub struct Naming {
    pub(crate) identified: Identified,
    pub(crate) media: Option<MediaInfo>,
    pub(crate) file: FileContext,
    pub(crate) format: Format,
    pub(crate) options: RenderOptions,
    /// ISO 639-1 code for `{monthName}`.
    pub(crate) language: String,
    /// Bindings with a value of the user; `None`: undefined.
    pub(crate) overrides: BTreeMap<String, Option<Value>>,
}

/// Fields and the bindings made from them.
type FieldList = &'static [(&'static str, &'static [&'static str])];

const EPISODE_FIELDS: FieldList = &[
    ("n", &["ny", "primaryTitle"]),
    ("y", &["ny"]),
    ("s", &["s00", "sxe", "s00e00"]),
    ("e", &["sxe", "s00e00"]),
    ("t", &[]),
    ("absolute", &[]),
    ("airdate", &["d"]),
];
const MOVIE_FIELDS: FieldList = &[
    ("n", &["ny", "primaryTitle"]),
    ("y", &["ny"]),
    ("collection", &[]),
    ("released", &["d"]),
];
const MUSIC_FIELDS: FieldList = &[
    ("albumArtist", &["n"]),
    ("artist", &[]),
    ("album", &[]),
    ("y", &[]),
    ("medium", &["disc"]),
    ("mediumCount", &["discCount"]),
    ("pi", &["track"]),
    ("pn", &["trackCount"]),
    ("t", &["title"]),
    ("genre", &[]),
];
const PHOTO_FIELDS: FieldList = &[
    ("date", &["y", "year", "month", "monthName", "day"]),
    ("time", &["hour", "minute", "second"]),
    ("camera", &["make", "model"]),
    ("lens", &[]),
];

/// Lists and objects: no single value to type in.
const OBJECTS: &[&str] = &[
    "audio",
    "video",
    "text",
    "audioLanguages",
    "textLanguages",
    "localize",
];
/// Bindings that are undefined for many files but can be given a value.
const OPTIONAL: &[&str] = &[
    "pi",
    "lang",
    "drive",
    "event",
    "eventEnd",
    "eventTime",
    "burst",
    "tags",
    "imdbid",
    "tmdbid",
    "tvdbid",
    "special",
];

struct Overridden<'a> {
    inner: &'a dyn Bindings,
    values: &'a BTreeMap<String, Option<Value>>,
}

impl Bindings for Overridden<'_> {
    fn get(&self, name: &str) -> Option<Value> {
        match self.values.get(name) {
            Some(value) => value.clone(),
            None => self.inner.get(name),
        }
    }
}

fn number<T: std::str::FromStr>(name: &str, value: &str) -> Result<Option<T>, String> {
    if value.is_empty() {
        return Ok(None);
    }
    value
        .parse()
        .map(Some)
        .map_err(|_| format!("{{{name}}} must be a number, not \"{value}\""))
}

impl Naming {
    pub fn category(&self) -> Category {
        match self.identified {
            Identified::Episode(_) => Category::Series,
            Identified::Movie(_) => Category::Movie,
            Identified::Track(_) => Category::Music,
            Identified::Photo(_) => Category::Photo,
        }
    }

    /// Air or release date, or the day a photo was taken.
    pub(crate) fn released(&self) -> Option<String> {
        match &self.identified {
            Identified::Episode(e) => e.airdate.clone(),
            Identified::Movie(m) => m.released.clone(),
            Identified::Track(_) => None,
            // For the `date` step: the photo's file gets the time it was taken.
            Identified::Photo(p) => p.taken.map(|t| t.date()),
        }
    }

    fn with_bindings<R>(&self, use_them: impl FnOnce(&dyn Bindings) -> R) -> R {
        let (media, file) = (self.media.clone(), self.file.clone());
        let inner = match self.identified.clone() {
            Identified::Episode(episode) => episode_bindings(episode, media, file),
            Identified::Movie(movie) => movie_bindings(movie, media, file),
            Identified::Track(track) => music_bindings(track, media, file),
            Identified::Photo(photo) => photo_bindings(photo, &self.language, file),
        };
        use_them(&Overridden {
            inner: &inner,
            values: &self.overrides,
        })
    }

    /// Text of a music tag as it is, also with characters a path cannot have.
    fn raw(&self, name: &str) -> Option<String> {
        let Identified::Track(track) = &self.identified else {
            return None;
        };
        match name {
            "albumArtist" => track.main_artist().map(str::to_string),
            "artist" => track.artist.clone(),
            "album" => track.album.clone(),
            "t" => track.title.clone(),
            "genre" => track.genre.clone(),
            _ => None,
        }
    }

    /// The bindings of this file that can be changed: the ones the format uses first.
    pub fn fields(&self) -> Vec<Field> {
        let used = self.format.binding_names();
        let list = match self.identified {
            Identified::Episode(_) => EPISODE_FIELDS,
            Identified::Movie(_) => MOVIE_FIELDS,
            Identified::Track(_) => MUSIC_FIELDS,
            Identified::Photo(_) => PHOTO_FIELDS,
        };
        self.with_bindings(|bindings| {
            let value = |name: &str| match name {
                "lang" => self.file.subtitle_language.map(|l| l.iso2().to_string()),
                // As in the tags (`AC/DC`), not as in a path.
                _ if self.raw(name).is_some() => self.raw(name),
                _ => bindings.get(name).map(|v| v.to_string()),
            };
            let mut fields: Vec<Field> = list
                .iter()
                .map(|(name, derived)| Field {
                    name: name.to_string(),
                    value: value(name),
                    used: used.contains(*name) || derived.iter().any(|d| used.contains(*d)),
                })
                .collect();
            for (name, value) in self.localized() {
                fields.push(Field {
                    name,
                    value,
                    used: true,
                });
            }
            for name in &used {
                let known = list
                    .iter()
                    .any(|(field, derived)| field == name || derived.contains(&name.as_str()));
                if known || name == "ext" || OBJECTS.contains(&name.as_str()) {
                    continue;
                }
                let value = value(name);
                // A name nobody knows (a typo, a closure parameter) is no field.
                if value.is_some()
                    || OPTIONAL.contains(&name.as_str())
                    || MEDIA_NAMES.contains(&name.as_str())
                {
                    fields.push(Field {
                        name: name.clone(),
                        value,
                        used: true,
                    });
                }
            }
            fields.sort_by_key(|f| !f.used);
            fields
        })
    }

    /// The `localize.<language>.<n|t>` the format uses, with their values.
    fn localized(&self) -> Vec<(String, Option<String>)> {
        let names: BTreeSet<&str> = self
            .format
            .source()
            .match_indices("localize.")
            .map(|(at, _)| {
                let rest = &self.format.source()[at..];
                let end = rest.find(|c: char| !c.is_ascii_alphanumeric() && c != '.');
                &rest[..end.unwrap_or(rest.len())]
            })
            .collect();
        names
            .into_iter()
            .filter_map(|name| {
                let (language, property) = localized_field(name)?;
                let value = match (&self.identified, property) {
                    (Identified::Episode(e), "n") => Some(e.series.localized_name(language)),
                    (Identified::Episode(e), "t") => e.localized_title(language),
                    (Identified::Movie(m), "n") => Some(m.localized_name(language)),
                    _ => return None,
                };
                Some((name.to_string(), value.map(str::to_string)))
            })
            .collect()
    }

    /// The bindings in `changed` as tags of a music file (call it on the [`Self::edited`] one).
    pub(crate) fn tag_edit(&self, changed: &BTreeMap<String, String>) -> Option<TagEdit> {
        let Identified::Track(track) = &self.identified else {
            return None;
        };
        let field = |name: &String| {
            Some(match name.as_str() {
                "albumArtist" | "n" => TagField::AlbumArtist,
                "artist" => TagField::Artist,
                "album" => TagField::Album,
                "t" | "title" => TagField::Title,
                "genre" => TagField::Genre,
                "y" => TagField::Year,
                "pi" | "track" => TagField::Track,
                "pn" | "trackCount" => TagField::TrackTotal,
                "medium" | "disc" => TagField::Disc,
                "mediumCount" | "discCount" => TagField::DiscTotal,
                _ => return None,
            })
        };
        let fields: BTreeSet<TagField> = changed.keys().filter_map(field).collect();
        (!fields.is_empty()).then(|| TagEdit {
            fields,
            values: track.clone(),
        })
    }

    /// With other values for some bindings; what is made from them (`{s00e00}`, `{ny}`) follows.
    pub fn edited(&self, bindings: &BTreeMap<String, String>) -> Result<Self, String> {
        let mut naming = self.clone();
        for (name, value) in bindings {
            naming.set(name, value.trim())?;
        }
        Ok(naming)
    }

    fn set(&mut self, name: &str, value: &str) -> Result<(), String> {
        let text = (!value.is_empty()).then(|| value.to_string());
        let required = || {
            text.clone()
                .ok_or_else(|| format!("{{{name}}} cannot be empty"))
        };
        match (&mut self.identified, name) {
            (Identified::Track(t), "albumArtist" | "n") => t.album_artist = text,
            (Identified::Track(t), "artist") => t.artist = text,
            (Identified::Track(t), "album") => t.album = text,
            (Identified::Track(t), "t" | "title") => t.title = text,
            (Identified::Track(t), "genre") => t.genre = text,
            (Identified::Track(t), "y") => t.year = number(name, value)?,
            (Identified::Track(t), "pi" | "track") => t.track = number(name, value)?,
            (Identified::Track(t), "pn" | "trackCount") => t.track_total = number(name, value)?,
            (Identified::Track(t), "medium" | "disc") => t.disc = number(name, value)?,
            (Identified::Track(t), "mediumCount" | "discCount") => {
                t.disc_total = number(name, value)?;
            }
            (Identified::Episode(e), "n") => e.series.name = required()?,
            (Identified::Episode(e), "y") => e.series.year = number(name, value)?,
            (Identified::Episode(e), "s") => e.season = number(name, value)?,
            (Identified::Episode(e), "e") => e.episode = number(name, value)?,
            (Identified::Episode(e), "absolute") => e.absolute = number(name, value)?,
            (Identified::Episode(e), "t") => e.title = text,
            (Identified::Episode(e), "airdate" | "d") => e.airdate = text,
            (Identified::Movie(m), "n") => m.name = required()?,
            (Identified::Movie(m), "y") => m.year = number(name, value)?,
            (Identified::Movie(m), "collection") => m.collection = text,
            (Identified::Movie(m), "released" | "d") => m.released = text,
            (Identified::Photo(p), "date") => {
                let time = p.taken.map_or((0, 0, 0), |t| (t.hour, t.minute, t.second));
                p.taken = Some(
                    parts(value)
                        .and_then(|[y, m, d]| Taken::new(y as i32, m, d, time.0, time.1, time.2))
                        .ok_or("the date must look like 2024-05-17")?,
                );
            }
            (Identified::Photo(p), "time") => {
                let day = p.taken.ok_or("enter a date first")?;
                p.taken = Some(
                    parts(value)
                        .and_then(|[h, m, s]| Taken::new(day.year, day.month, day.day, h, m, s))
                        .ok_or("the time must look like 14-03-22")?,
                );
            }
            (Identified::Photo(p), "camera") => {
                p.make = None;
                p.model = text;
            }
            (Identified::Photo(p), "lens") => p.lens = text,
            (_, "lang") => {
                self.file.subtitle_language = match value {
                    "" => None,
                    code => Some(
                        Language::find(code)
                            .ok_or_else(|| format!("unknown language \"{code}\""))?,
                    ),
                };
            }
            (Identified::Episode(_) | Identified::Movie(_), "pi") => {
                self.file.part_index = number(name, value)?;
            }
            (identified, _) if name.starts_with("localize.") => {
                let (language, property) =
                    localized_field(name).ok_or_else(|| format!("unknown binding {{{name}}}"))?;
                // An empty value falls back to the original name.
                match (identified, property) {
                    (Identified::Episode(e), "n") => e.series.set_localized_name(language, text),
                    (Identified::Episode(e), "t") => e.set_localized_title(language, text),
                    (Identified::Movie(m), "n") => m.set_localized_name(language, text),
                    // Several files of different kinds are changed at once.
                    _ => {}
                }
            }
            _ => {
                let before = self.with_bindings(|b| b.get(name));
                let is_number = matches!(before, None | Some(Value::Int(_)))
                    && (value == "0" || !value.starts_with('0'));
                let new = match value {
                    "" => None,
                    path if name == "drive" => Some(Value::from(path)),
                    text => Some(match text.parse::<i64>() {
                        Ok(n) if is_number => Value::Int(n),
                        _ => text_value(text),
                    }),
                };
                self.overrides.insert(name.to_string(), new);
            }
        }
        Ok(())
    }
}

/// `localize.de.n` → (German, "n")
fn localized_field(name: &str) -> Option<(Language, &str)> {
    let (language, property) = name.strip_prefix("localize.")?.split_once('.')?;
    let property = ["n", "t"].into_iter().find(|p| *p == property)?;
    Some((Language::find(language)?, property))
}

/// Three numbers with anything between them.
fn parts(value: &str) -> Option<[u32; 3]> {
    let numbers: Vec<u32> = value
        .split(|c: char| !c.is_ascii_digit())
        .map(|p| p.parse().ok())
        .collect::<Option<_>>()?;
    numbers.try_into().ok()
}

/// The path a file gets: from the format (unless it could not be identified), then the name and
/// folder of the user.
pub(crate) fn name_file(path: &Path, naming: Option<&Naming>, edit: &Edit) -> PlanOutcome {
    let separator = naming.map_or(std::path::MAIN_SEPARATOR, |n| n.options.separator);
    let extension = match naming {
        Some(_) => crate::media_files::extension(path),
        // Other files keep theirs as it is.
        None => path.extension().map(|e| e.to_string_lossy().into_owned()),
    }
    .map(|e| format!(".{e}"))
    .unwrap_or_default();
    let own_name = edit
        .name
        .as_deref()
        .map(|n| clean_name(n, &extension))
        .filter(|n| !n.is_empty());
    let (mut target, failures) = match naming {
        Some(naming) => {
            let rendered = naming.with_bindings(|b| {
                naming
                    .format
                    .render_with(b, MethodRegistry::shared(), &naming.options)
            });
            if own_name.is_none() {
                if rendered.path.trim().is_empty() {
                    return PlanOutcome::Skip(SkipReason::EmptyName);
                }
                if rendered.missing_file_name {
                    let blocks = rendered
                        .failures
                        .iter()
                        .map(|b| format!("{{{}}}: {}", b.source, b.error))
                        .collect::<Vec<_>>()
                        .join("; ");
                    return PlanOutcome::Skip(SkipReason::NoFileName(blocks));
                }
            }
            // Without a file name the whole path is a folder.
            let path = if rendered.missing_file_name {
                format!("{}{separator}", rendered.path)
            } else {
                rendered.path
            };
            (path, rendered.failures)
        }
        None => {
            let stem = path.file_stem().unwrap_or_default();
            (stem.to_string_lossy().into_owned(), Vec::new())
        }
    };
    if let Some(name) = own_name {
        let start = target.rfind(separator).map_or(0, |i| i + 1);
        target.replace_range(start.., &name);
    }
    if let Some(folder) = edit.folder.as_deref().filter(|f| !f.trim().is_empty()) {
        let folder = normalize_path(&sanitize_value(folder.trim()), separator);
        let start = target.rfind(separator).map_or(0, |i| i + 1);
        let name = target.split_off(start);
        target = format!("{}{separator}{name}", folder.trim_end_matches(separator));
    }
    let mut target = PathBuf::from(target + &extension);
    if !target.has_root() {
        // Already where a relative format puts it (sorted before, e.g. by the watcher):
        // sorting it again would nest it in itself (`Show/Show/…`).
        if path.ends_with(&target) {
            return PlanOutcome::Skip(SkipReason::AlreadyNamed);
        }
        // Files inside an archive are renamed next to the archive.
        let source = crate::archive::outside(path);
        let dir = source.parent().unwrap_or(Path::new(""));
        let sorted = target.parent().filter(|p| !p.as_os_str().is_empty());
        target = match (sorted, target.file_name()) {
            // Only the name changes in a folder that is already right.
            (Some(sorted), Some(name)) if !edit.is_empty() && dir.ends_with(sorted) => {
                dir.join(name)
            }
            _ => dir.join(&target),
        };
    }
    if target == path {
        return PlanOutcome::Skip(SkipReason::AlreadyNamed);
    }
    PlanOutcome::Rename {
        target,
        failures,
        replaces: None,
    }
}

/// A file name as typed: no folders, no invalid characters, and the extension only once.
pub(crate) fn clean_name(name: &str, extension: &str) -> String {
    let name = name.trim();
    let stem = name
        .len()
        .checked_sub(extension.len())
        .filter(|at| !extension.is_empty() && name.is_char_boundary(*at))
        .filter(|at| name[*at..].eq_ignore_ascii_case(extension))
        .map_or(name, |at| &name[..at]);
    let stem = sanitize_value(&stem.replace(['/', '\\'], "-"));
    normalize_path(&stem, '/')
}

#[cfg(test)]
mod tests {
    use super::*;
    use mediasort_domain::SeriesInfo;

    const FORMAT: &str = "{audio.language =~ /de/ ? localize.de.n : n} ({y}) {s00e00} \
                          {localize.de.t}{' '+vf}{' '+hdr}{' CD'+pi}{' '+nonsense} {drive}";

    fn naming(identified: Identified, format: &str) -> Naming {
        Naming {
            identified,
            media: None,
            file: FileContext::default(),
            format: Format::parse(format).unwrap(),
            options: RenderOptions { separator: '/' },
            language: "de".into(),
            overrides: BTreeMap::new(),
        }
    }

    fn episode() -> Identified {
        let german = Language::find("de").unwrap();
        let series = SeriesInfo::new("Dark")
            .with_year(2017)
            .with_localized_name(german, "Dunkel");
        Identified::Episode(Episode::new(series, 1, 2).with_title("Lies"))
    }

    fn set(naming: &Naming, list: &[(&str, &str)]) -> Result<Naming, String> {
        let pair = |(k, v): &(&str, &str)| (k.to_string(), v.to_string());
        naming.edited(&list.iter().map(pair).collect())
    }

    fn render(naming: &Naming, format: &str) -> String {
        let mut naming = naming.clone();
        naming.format = Format::parse(format).unwrap();
        naming.with_bindings(|b| naming.format.render(b))
    }

    #[test]
    fn the_fields_of_a_format_come_first() {
        let n = naming(episode(), FORMAT);
        let fields = n.fields();
        let used: Vec<_> = fields
            .iter()
            .filter(|f| f.used)
            .map(|f| &f.name[..])
            .collect();
        assert_eq!(
            used,
            [
                "n",
                "y",
                "s",
                "e",
                "localize.de.n",
                "localize.de.t",
                "drive",
                "hdr",
                "pi",
                "vf"
            ]
        );
        let rest: Vec<_> = fields[used.len()..].iter().map(|f| &f.name[..]).collect();
        assert_eq!(rest, ["t", "absolute", "airdate"]);
        let value = |name: &str| {
            fields
                .iter()
                .find(|f| f.name == name)
                .unwrap()
                .value
                .clone()
        };
        assert_eq!(value("localize.de.n").as_deref(), Some("Dunkel"));
        assert_eq!(value("localize.de.t").as_deref(), Some("Lies"));
        assert_eq!(value("s").as_deref(), Some("1"));
        assert_eq!(value("vf"), None);
    }

    #[test]
    fn changes_reach_everything_made_from_a_binding() {
        let n = naming(episode(), FORMAT);
        let e = set(
            &n,
            &[
                ("s", "3"),
                ("e", " 7 "),
                ("y", "2020"),
                ("vf", "1080p"),
                ("pi", "2"),
                ("localize.de.n", "Finster"),
                ("drive", "D:\\Media"),
                ("hdr", ""),
            ],
        )
        .unwrap();
        assert_eq!(
            render(
                &e,
                "{ny} {localize.de.n} {s00e00} {sxe} {vf}{' CD'+pi}{' '+hdr}"
            ),
            "Dark (2020) Finster S03E07 3x07 1080p CD2"
        );
        assert_eq!(
            render(&e, "{pi.pad(2)} {drive}"),
            format!("02 D:{}Media", std::path::MAIN_SEPARATOR)
        );
        // Empty: back to the original name, or undefined.
        let e = set(&n, &[("localize.de.n", ""), ("y", ""), ("t", "")]).unwrap();
        assert_eq!(render(&e, "{localize.de.n}{' '+y}{' '+t}"), "Dark");
    }

    #[test]
    fn wrong_values_are_refused() {
        let n = naming(episode(), FORMAT);
        assert!(
            set(&n, &[("s", "one")])
                .unwrap_err()
                .contains("{s} must be a number")
        );
        assert!(set(&n, &[("n", " ")]).is_err());
        assert!(set(&n, &[("lang", "klingonisch")]).is_err());
        let photo = naming(Identified::Photo(Photo::default()), "{date}");
        assert!(set(&photo, &[("date", "2024-02-30")]).is_err());
        assert!(set(&photo, &[("time", "10-00-00")]).is_err(), "no date yet");
        let p = set(&photo, &[("date", "2024-05-17"), ("time", "10:00:05")]).unwrap();
        assert_eq!(render(&p, "{date} {time}"), "2024-05-17 10-00-05");
    }

    #[test]
    fn names_are_cleaned() {
        assert_eq!(clean_name(" a: b?.mkv ", ".mkv"), "a - b");
        assert_eq!(clean_name("..", ".mkv"), "");
        assert_eq!(clean_name("ü", ".mkv"), "ü");
        assert_eq!(clean_name("a.b", ""), "a.b");
    }
}
