//! Photos (and videos in photo mode): when they were taken and with what.

/// Date and time a photo was taken (local time of the camera).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct Taken {
    pub year: i32,
    pub month: u32,
    pub day: u32,
    pub hour: u32,
    pub minute: u32,
    pub second: u32,
}

/// Where the date of a photo came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum DateSource {
    /// EXIF `DateTimeOriginal` (or `CreateDate`).
    Exif,
    /// The file name (`IMG_20240517_140322.jpg`, `PXL_20240517_…`, `IMG-20240517-WA0001`).
    FileName,
    /// The file's modification time.
    #[default]
    Modified,
}

impl DateSource {
    pub fn as_str(self) -> &'static str {
        match self {
            DateSource::Exif => "exif",
            DateSource::FileName => "name",
            DateSource::Modified => "file",
        }
    }
}

/// What is known about a photo or video.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Photo {
    pub taken: Option<Taken>,
    pub taken_from: DateSource,
    pub make: Option<String>,
    pub model: Option<String>,
    pub lens: Option<String>,
    pub width: Option<u32>,
    pub height: Option<u32>,
    pub iso: Option<u32>,
    /// Focal length in mm.
    pub focal_length: Option<f64>,
    /// Latitude and longitude in degrees.
    pub location: Option<(f64, f64)>,
    /// Keywords (Windows "Tags").
    pub keywords: Vec<String>,
    pub video: bool,
    /// The event it belongs to, when the photos of a run were grouped.
    pub event: Option<Event>,
    /// The burst it belongs to.
    pub burst: Option<Burst>,
}

/// Photos taken with no long break between them (a party, a hike, a day at the beach).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Event {
    pub start: Taken,
    pub end: Taken,
}

/// Photos of one camera taken in rapid succession.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Burst {
    pub start: Taken,
    /// Position of the photo in the burst, from 1.
    pub number: u32,
}

/// Photos of a burst are at most this many seconds apart.
const BURST_GAP: i64 = 1;
/// Fewer photos in succession are no burst.
const BURST_SIZE: usize = 3;

/// The event of every photo: a new one starts after `gap_hours` without a photo. Photos with
/// only a date (WhatsApp, `false`) join an event of that day.
pub fn events(photos: &[(Taken, bool)], gap_hours: u32) -> Vec<Event> {
    let mut times: Vec<Taken> = photos.iter().filter(|p| p.1).map(|p| p.0).collect();
    times.sort();
    let mut events: Vec<Event> = Vec::new();
    for time in times {
        match events.last_mut() {
            Some(e) if time.seconds() - e.end.seconds() <= gap_hours as i64 * 3600 => e.end = time,
            _ => events.push(Event {
                start: time,
                end: time,
            }),
        }
    }
    photos
        .iter()
        .map(|&(time, exact)| {
            let of_photo = events.iter().find(|e| {
                if exact {
                    (e.start..=e.end).contains(&time)
                } else {
                    (e.start.day_number()..=e.end.day_number()).contains(&time.day_number())
                }
            });
            of_photo.copied().unwrap_or(Event {
                start: time,
                end: time,
            })
        })
        .collect()
}

/// The burst of every photo of one camera, in the order given; `None` for single photos.
pub fn bursts(times: &[Taken]) -> Vec<Option<Burst>> {
    let mut order: Vec<usize> = (0..times.len()).collect();
    order.sort_by_key(|&i| times[i]);
    let mut result = vec![None; times.len()];
    for burst in order.chunk_by(|&a, &b| times[b].seconds() - times[a].seconds() <= BURST_GAP) {
        if burst.len() < BURST_SIZE {
            continue;
        }
        for (number, &i) in (1..).zip(burst) {
            result[i] = Some(Burst {
                start: times[burst[0]],
                number,
            });
        }
    }
    result
}

impl Photo {
    /// `Apple iPhone 15 Pro`, without the make twice (`Canon Canon EOS R6` → `Canon EOS R6`).
    pub fn camera(&self) -> Option<String> {
        let make = self
            .make
            .as_deref()
            .map(str::trim)
            .filter(|m| !m.is_empty());
        let model = self
            .model
            .as_deref()
            .map(str::trim)
            .filter(|m| !m.is_empty());
        match (make, model) {
            (Some(make), Some(model)) => {
                let first = make.split_whitespace().next().unwrap_or(make);
                if model.to_lowercase().starts_with(&first.to_lowercase()) {
                    Some(model.to_string())
                } else {
                    Some(format!("{make} {model}"))
                }
            }
            (None, Some(one)) | (Some(one), None) => Some(one.to_string()),
            (None, None) => None,
        }
    }
}

impl Taken {
    /// A checked date and time; `None` for impossible values (also EXIF's `0000:00:00`).
    pub fn new(
        year: i32,
        month: u32,
        day: u32,
        hour: u32,
        minute: u32,
        second: u32,
    ) -> Option<Self> {
        let leap = (year % 4 == 0 && year % 100 != 0) || year % 400 == 0;
        let days = match month {
            1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
            4 | 6 | 9 | 11 => 30,
            2 if leap => 29,
            2 => 28,
            _ => return None,
        };
        ((1900..=2200).contains(&year)
            && (1..=days).contains(&day)
            && hour < 24
            && minute < 60
            && second < 61)
            .then_some(Self {
                year,
                month,
                day,
                hour,
                minute,
                second,
            })
    }

    /// EXIF `2024:05:17 14:03:22` (also with `-` or `/` and without seconds).
    pub fn from_exif(text: &str) -> Option<Self> {
        let digits: Vec<u32> = text
            .trim()
            .trim_end_matches('\0')
            .split(|c: char| !c.is_ascii_digit())
            .filter(|p| !p.is_empty())
            .map(|p| p.parse().ok())
            .collect::<Option<_>>()?;
        match digits.as_slice() {
            [y, mo, d, h, mi, s, ..] => Self::new(*y as i32, *mo, *d, *h, *mi, *s),
            [y, mo, d, h, mi] => Self::new(*y as i32, *mo, *d, *h, *mi, 0),
            _ => None,
        }
    }

    /// A date in a file name: `IMG_20240517_140322`, `20240517_140322`, `PXL_20240517_140322123`,
    /// `Screenshot_2024-05-17-14-03-22`, `IMG-20240517-WA0001` (date only), `2024-05-17 14.03.22`.
    pub fn from_file_name(name: &str) -> Option<Self> {
        let bytes = name.as_bytes();
        let mut i = 0;
        while i < bytes.len() {
            if bytes[i].is_ascii_digit() && (i == 0 || !bytes[i - 1].is_ascii_digit()) {
                if let Some(taken) = Self::date_at(&name[i..]) {
                    return Some(taken);
                }
            }
            i += 1;
        }
        None
    }

    /// `YYYYMMDD` or `YYYY-MM-DD` at the start, optionally followed by a time.
    fn date_at(text: &str) -> Option<Self> {
        let num = |s: &str, from: usize, len: usize| -> Option<u32> {
            let part = s.get(from..from + len)?;
            part.bytes()
                .all(|b| b.is_ascii_digit())
                .then(|| part.parse().ok())?
        };
        let (year, month, day, rest) = if let (Some(y), Some(m), Some(d)) =
            (num(text, 0, 4), num(text, 4, 2), num(text, 6, 2))
        {
            if text.as_bytes().get(8).is_some_and(u8::is_ascii_digit) && !time_follows(&text[8..]) {
                return None;
            }
            (y, m, d, &text[8..])
        } else {
            let sep = text.as_bytes().get(4).copied()?;
            if !matches!(sep, b'-' | b'_' | b'.') || text.as_bytes().get(7) != Some(&sep) {
                return None;
            }
            (
                num(text, 0, 4)?,
                num(text, 5, 2)?,
                num(text, 8, 2)?,
                text.get(10..)?,
            )
        };
        // A time right after: `_140322`, `-14-03-22`, ` 14.03.22`.
        let time = rest.strip_prefix(['_', '-', ' ', 'T', '.']).and_then(|t| {
            if let (Some(h), Some(mi), Some(s)) = (num(t, 0, 2), num(t, 2, 2), num(t, 4, 2)) {
                Some((h, mi, s))
            } else {
                let sep = *t.as_bytes().get(2)?;
                (matches!(sep, b'-' | b'.' | b':' | b'_') && t.as_bytes().get(5) == Some(&sep))
                    .then(|| Some((num(t, 0, 2)?, num(t, 3, 2)?, num(t, 6, 2)?)))?
            }
        });
        match time {
            Some((h, mi, s)) => Self::new(year as i32, month, day, h, mi, s)
                .or_else(|| Self::new(year as i32, month, day, 0, 0, 0)),
            None => Self::new(year as i32, month, day, 0, 0, 0),
        }
    }

    /// Days since 0000-03-01.
    fn day_number(&self) -> i64 {
        let (y, m) = if self.month > 2 {
            (self.year as i64, self.month as i64 - 3)
        } else {
            (self.year as i64 - 1, self.month as i64 + 9)
        };
        365 * y + y / 4 - y / 100 + y / 400 + (153 * m + 2) / 5 + self.day as i64 - 1
    }

    /// Seconds on the camera's clock, for comparing two photos.
    fn seconds(&self) -> i64 {
        self.day_number() * 86_400
            + self.hour as i64 * 3600
            + self.minute as i64 * 60
            + self.second as i64
    }

    /// `2024-05-17`
    pub fn date(&self) -> String {
        format!("{:04}-{:02}-{:02}", self.year, self.month, self.day)
    }

    /// `14-03-22` (no colons: they are not allowed in file names)
    pub fn time(&self) -> String {
        format!("{:02}-{:02}-{:02}", self.hour, self.minute, self.second)
    }
}

/// `YYYYMMDDhhmmss…` glued together (`PXL_20240517140322`) counts as a date with time.
fn time_follows(after_date: &str) -> bool {
    after_date.len() >= 6 && after_date.as_bytes()[..6].iter().all(u8::is_ascii_digit)
}

/// Month names for `{monthName}`; English for languages without names here.
pub fn month_name(month: u32, language: &str) -> Option<&'static str> {
    const EN: [&str; 12] = [
        "January",
        "February",
        "March",
        "April",
        "May",
        "June",
        "July",
        "August",
        "September",
        "October",
        "November",
        "December",
    ];
    const DE: [&str; 12] = [
        "Januar",
        "Februar",
        "März",
        "April",
        "Mai",
        "Juni",
        "Juli",
        "August",
        "September",
        "Oktober",
        "November",
        "Dezember",
    ];
    const FR: [&str; 12] = [
        "janvier",
        "février",
        "mars",
        "avril",
        "mai",
        "juin",
        "juillet",
        "août",
        "septembre",
        "octobre",
        "novembre",
        "décembre",
    ];
    const ES: [&str; 12] = [
        "enero",
        "febrero",
        "marzo",
        "abril",
        "mayo",
        "junio",
        "julio",
        "agosto",
        "septiembre",
        "octubre",
        "noviembre",
        "diciembre",
    ];
    const IT: [&str; 12] = [
        "gennaio",
        "febbraio",
        "marzo",
        "aprile",
        "maggio",
        "giugno",
        "luglio",
        "agosto",
        "settembre",
        "ottobre",
        "novembre",
        "dicembre",
    ];
    let names = match language {
        "de" => &DE,
        "fr" => &FR,
        "es" => &ES,
        "it" => &IT,
        _ => &EN,
    };
    names.get((month as usize).checked_sub(1)?).copied()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn t(y: i32, mo: u32, d: u32, h: u32, mi: u32, s: u32) -> Option<Taken> {
        Taken::new(y, mo, d, h, mi, s)
    }

    #[test]
    fn events_end_after_a_break() {
        let at = |d, h, mi| t(2024, 2, d, h, mi, 0).unwrap();
        let photos = [
            (at(29, 1, 30), true),
            (at(28, 20, 0), true),
            (at(28, 23, 0), true),
            (at(29, 12, 0), true),
            // Only the date is known.
            (at(28, 0, 0), false),
            (at(5, 0, 0), false),
        ];
        let events = events(&photos, 4);
        let party = Event {
            start: at(28, 20, 0),
            end: at(29, 1, 30),
        };
        assert_eq!(events[..3], [party; 3], "past midnight");
        assert_eq!(events[3].start, at(29, 12, 0));
        assert_eq!(events[4], party);
        assert_eq!(events[5].start, at(5, 0, 0));
        // Leap day and turn of the year.
        let gap = |a: Option<Taken>, b: Option<Taken>| b.unwrap().seconds() - a.unwrap().seconds();
        assert_eq!(
            gap(t(2024, 2, 28, 0, 0, 0), t(2024, 3, 1, 0, 0, 0)),
            172_800
        );
        assert_eq!(gap(t(2023, 12, 31, 23, 59, 59), t(2024, 1, 1, 0, 0, 0)), 1);
    }

    #[test]
    fn bursts_are_three_or_more_photos_in_succession() {
        let at = |s| t(2024, 5, 17, 14, 3, s).unwrap();
        let found = bursts(&[at(12), at(10), at(10), at(30), at(31), at(11)]);
        let numbers: Vec<_> = found.iter().map(|b| b.map(|b| b.number)).collect();
        assert_eq!(numbers, [Some(4), Some(1), Some(2), None, None, Some(3)]);
        assert_eq!(found[0].unwrap().start, at(10));
    }

    #[test]
    fn exif_dates() {
        assert_eq!(
            Taken::from_exif("2024:05:17 14:03:22"),
            t(2024, 5, 17, 14, 3, 22)
        );
        assert_eq!(
            Taken::from_exif("2024-05-17 14:03\0"),
            t(2024, 5, 17, 14, 3, 0)
        );
        assert_eq!(Taken::from_exif("0000:00:00 00:00:00"), None);
        assert_eq!(Taken::from_exif("    :  :     :  :  "), None);
        assert_eq!(
            Taken::from_exif("2023:02:29 10:00:00"),
            None,
            "no leap year"
        );
    }

    #[test]
    fn dates_in_file_names() {
        let n = Taken::from_file_name;
        assert_eq!(n("IMG_20240517_140322.jpg"), t(2024, 5, 17, 14, 3, 22));
        assert_eq!(n("20240517_140322.heic"), t(2024, 5, 17, 14, 3, 22));
        assert_eq!(n("PXL_20240517_140322123.jpg"), t(2024, 5, 17, 14, 3, 22));
        assert_eq!(
            n("Screenshot_2024-05-17-14-03-22-123_com.app.png"),
            t(2024, 5, 17, 14, 3, 22)
        );
        assert_eq!(n("IMG-20240517-WA0001.jpg"), t(2024, 5, 17, 0, 0, 0));
        assert_eq!(n("2024-05-17 14.03.22.jpg"), t(2024, 5, 17, 14, 3, 22));
        assert_eq!(n("VID_20231224_183000.mp4"), t(2023, 12, 24, 18, 30, 0));
        assert_eq!(n("Urlaub 2024.jpg"), None, "a year alone is no date");
        assert_eq!(n("DSC01234.JPG"), None);
        assert_eq!(n("IMG_12345678.jpg"), None, "no valid date");
    }

    #[test]
    fn camera_names_and_months() {
        let photo = |make: &str, model: &str| Photo {
            make: Some(make.into()),
            model: Some(model.into()),
            ..Default::default()
        };
        assert_eq!(
            photo("Apple", "iPhone 15 Pro").camera().unwrap(),
            "Apple iPhone 15 Pro"
        );
        assert_eq!(
            photo("Canon", "Canon EOS R6").camera().unwrap(),
            "Canon EOS R6"
        );
        assert_eq!(
            photo("NIKON CORPORATION", "NIKON Z 6").camera().unwrap(),
            "NIKON Z 6"
        );
        assert_eq!(Photo::default().camera(), None);
        assert_eq!(month_name(3, "de"), Some("März"));
        assert_eq!(month_name(3, "xx"), Some("March"));
        assert_eq!(month_name(13, "en"), None);
        let taken = t(2024, 5, 7, 9, 3, 2).unwrap();
        assert_eq!(
            (taken.date(), taken.time()),
            ("2024-05-07".into(), "09-03-02".into())
        );
    }
}
