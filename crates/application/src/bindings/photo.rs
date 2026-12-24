use mediasort_domain::Photo;
use mediasort_domain::photo::month_name;
use mediasort_format::{Bindings, Value};

use super::text_value;

/// Photo bindings: `y month monthName day hour minute second date time camera make model lens
/// width height iso focal gps tags type dateSource event eventEnd eventTime burst burstIndex`.
#[derive(Debug, Clone)]
pub struct PhotoSource {
    photo: Photo,
    /// ISO 639-1 code for `{monthName}`.
    language: String,
}

impl PhotoSource {
    pub fn new(photo: Photo, language: impl Into<String>) -> Self {
        Self {
            photo,
            language: language.into(),
        }
    }
}

impl Bindings for PhotoSource {
    fn get(&self, name: &str) -> Option<Value> {
        let p = &self.photo;
        let taken = p.taken;
        let text = |v: &Option<String>| {
            v.as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(text_value)
        };
        match name {
            "y" | "year" => taken.map(|t| Value::from(t.year as i64)),
            "month" => taken.map(|t| Value::from(t.month)),
            "monthName" => taken.and_then(|t| month_name(t.month, &self.language).map(Value::from)),
            "day" => taken.map(|t| Value::from(t.day)),
            "hour" => taken.map(|t| Value::from(t.hour)),
            "minute" => taken.map(|t| Value::from(t.minute)),
            "second" => taken.map(|t| Value::from(t.second)),
            "date" => taken.map(|t| Value::from(t.date())),
            "time" => taken.map(|t| Value::from(t.time())),
            "camera" => p.camera().map(|c| text_value(&c)),
            "make" => text(&p.make),
            "model" => text(&p.model),
            "lens" => text(&p.lens),
            "width" => p.width.map(Value::from),
            "height" => p.height.map(Value::from),
            "iso" => p.iso.map(Value::from),
            "focal" => p.focal_length.map(|f| Value::from(f.round() as i64)),
            "gps" => p
                .location
                .map(|(lat, lon)| Value::from(format!("{lat:.5},{lon:.5}"))),
            "tags" => (!p.keywords.is_empty()).then(|| text_value(&p.keywords.join(", "))),
            "type" => Some(Value::from(if p.video { "Video" } else { "Photo" })),
            "dateSource" => taken.map(|_| Value::from(p.taken_from.as_str())),
            "event" => p.event.map(|e| Value::from(e.start.date())),
            "eventEnd" => p.event.map(|e| Value::from(e.end.date())),
            "eventTime" => p.event.map(|e| Value::from(e.start.time())),
            "burst" => p.burst.map(|b| Value::from(b.start.time())),
            "burstIndex" => p.burst.map(|b| Value::from(b.number)),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mediasort_domain::{DateSource, Taken};
    use mediasort_format::{Format, MethodRegistry, RenderOptions};

    fn photo() -> Photo {
        Photo {
            taken: Taken::new(2024, 5, 7, 14, 3, 22),
            taken_from: DateSource::Exif,
            make: Some("Apple".into()),
            model: Some("iPhone 15 Pro".into()),
            lens: Some("iPhone 15 Pro back camera 6.86mm f/1.78".into()),
            width: Some(4032),
            height: Some(3024),
            iso: Some(64),
            focal_length: Some(6.86),
            location: Some((48.137154, 11.576124)),
            keywords: vec!["Urlaub".into(), "Familie".into()],
            video: false,
            event: None,
            burst: None,
        }
    }

    #[test]
    fn bindings() {
        let s = PhotoSource::new(photo(), "de");
        assert_eq!(s.get("y").unwrap(), Value::Int(2024));
        assert_eq!(s.get("month").unwrap(), Value::Int(5));
        assert_eq!(s.get("monthName").unwrap(), Value::from("Mai"));
        assert_eq!(s.get("date").unwrap(), Value::from("2024-05-07"));
        assert_eq!(s.get("time").unwrap(), Value::from("14-03-22"));
        assert_eq!(s.get("camera").unwrap(), Value::from("Apple iPhone 15 Pro"));
        assert_eq!(s.get("focal").unwrap(), Value::Int(7));
        assert_eq!(s.get("gps").unwrap(), Value::from("48.13715,11.57612"));
        assert_eq!(s.get("tags").unwrap(), Value::from("Urlaub, Familie"));
        assert_eq!(s.get("type").unwrap(), Value::from("Photo"));
        assert_eq!(s.get("dateSource").unwrap(), Value::from("exif"));
        assert!(PhotoSource::new(Photo::default(), "en").get("y").is_none());
    }

    #[test]
    fn a_photo_format() {
        let format =
            Format::parse(r#"{y}/{month.pad(2)} {monthName}/{date} {time}{" - "+camera}"#).unwrap();
        let out = format.render_with(
            &PhotoSource::new(photo(), "de"),
            MethodRegistry::shared(),
            &RenderOptions { separator: '/' },
        );
        assert_eq!(
            out.path,
            "2024/05 Mai/2024-05-07 14-03-22 - Apple iPhone 15 Pro"
        );
    }
}
