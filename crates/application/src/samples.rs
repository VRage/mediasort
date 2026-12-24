//! Sample media for trying formats (format editor, `preview --demo`).

use mediasort_domain::{
    AudioCodec, AudioStream, Episode, Event, ExternalIds, HdrFormat, Language, MediaInfo, Movie,
    Photo, SeriesInfo, Taken, Track, VideoStream,
};

use crate::bindings::FileContext;

/// Variations of the samples, so conditions like `audio.language =~ /de/` can be tried.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct SampleOptions {
    /// German audio track first (else English only).
    pub german_audio: bool,
    /// Part index (`{pi}`), e.g. CD2.
    pub part: Option<u32>,
    /// Render as subtitle file in this language (`{lang}`).
    pub subtitle: Option<Language>,
}

fn lang(code: &str) -> Language {
    Language::find(code).expect("known language")
}

fn file(options: SampleOptions, extension: &str) -> FileContext {
    FileContext {
        part_index: options.part,
        subtitle_language: options.subtitle,
        original_name: None,
        extension: Some(if options.subtitle.is_some() {
            "srt".into()
        } else {
            extension.into()
        }),
        drive: None,
    }
}

fn audio(options: SampleOptions, codec: AudioCodec) -> Vec<AudioStream> {
    let english = AudioStream::new(codec.clone())
        .with_language(lang("en"))
        .with_channels(6);
    if options.german_audio {
        vec![
            AudioStream::new(codec)
                .with_language(lang("de"))
                .with_channels(6),
            english,
        ]
    } else {
        vec![english]
    }
}

/// Avatar: The Last Airbender S01E01, 1080p.
pub fn sample_episode(options: SampleOptions) -> (Episode, MediaInfo, FileContext) {
    let mut series = SeriesInfo::new("Avatar: The Last Airbender")
        .with_year(2005)
        .with_localized_name(lang("de"), "Avatar – Der Herr der Elemente");
    series.ids = ExternalIds {
        tmdb: Some(246),
        tvdb: Some(74852),
        imdb: Some("tt0417299".into()),
        anidb: None,
        ..Default::default()
    };
    let episode = Episode::new(series, 1, 1)
        .with_title("The Boy in the Iceberg")
        .with_localized_title(lang("de"), "Der Junge im Eisberg")
        .with_absolute(1);
    let media = MediaInfo {
        video: vec![VideoStream::new(1920, 1080)],
        audio: audio(options, AudioCodec::Eac3),
        ..Default::default()
    };
    (episode, media, file(options, "mkv"))
}

/// Dune: Part Two (2024), 2160p Dolby Vision, TrueHD.
pub fn sample_movie(options: SampleOptions) -> (Movie, MediaInfo, FileContext) {
    let mut movie = Movie::new("Dune: Part Two")
        .with_year(2024)
        .with_localized_name(lang("de"), "Dune: Part Two");
    movie.ids = ExternalIds {
        tmdb: Some(693134),
        imdb: Some("tt15239678".into()),
        ..Default::default()
    };
    movie.collection = Some("Dune Collection".into());
    let media = MediaInfo {
        video: vec![VideoStream::new(3840, 1608).with_hdr(HdrFormat::DolbyVision)],
        audio: audio(options, AudioCodec::TrueHd),
        ..Default::default()
    };
    (movie, media, file(options, "mkv"))
}

/// Queen – Bohemian Rhapsody (A Night at the Opera, 1975), track 11 of 12, FLAC.
/// `part` becomes the disc number; there are no audio languages for music.
/// A phone photo for trying photo formats.
pub fn sample_photo() -> (Photo, FileContext) {
    let photo = Photo {
        taken: Taken::new(2024, 5, 17, 14, 3, 22),
        make: Some("Apple".into()),
        model: Some("iPhone 15 Pro".into()),
        lens: Some("iPhone 15 Pro back triple camera 6.86mm f/1.78".into()),
        width: Some(4032),
        height: Some(3024),
        iso: Some(64),
        focal_length: Some(6.86),
        location: Some((48.13715, 11.57612)),
        keywords: vec!["Urlaub".into()],
        event: Taken::new(2024, 5, 17, 10, 30, 0)
            .zip(Taken::new(2024, 5, 18, 1, 15, 0))
            .map(|(start, end)| Event { start, end }),
        ..Photo::default()
    };
    let file = FileContext {
        original_name: Some("IMG_4711".into()),
        extension: Some("heic".into()),
        ..Default::default()
    };
    (photo, file)
}

pub fn sample_track(options: SampleOptions) -> (Track, MediaInfo, FileContext) {
    let track = Track {
        artist: Some("Queen".into()),
        album_artist: Some("Queen".into()),
        album: Some("A Night at the Opera".into()),
        title: Some("Bohemian Rhapsody".into()),
        track: Some(11),
        track_total: Some(12),
        disc: options.part,
        disc_total: options.part.map(|p| p.max(2)),
        year: Some(1975),
        genre: Some("Rock".into()),
    };
    let media = MediaInfo {
        audio: vec![AudioStream::new(AudioCodec::Flac).with_channels(2)],
        ..Default::default()
    };
    let file = FileContext {
        extension: Some("flac".into()),
        ..Default::default()
    };
    (track, media, file)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sample_track_uses_part_as_disc() {
        let (t, m, f) = sample_track(SampleOptions::default());
        assert!(t.is_identified());
        assert_eq!((t.track, t.disc), (Some(11), None));
        assert_eq!(m.audio.len(), 1);
        assert_eq!(f.extension.as_deref(), Some("flac"));
        let (t, _, _) = sample_track(SampleOptions {
            part: Some(2),
            ..Default::default()
        });
        assert_eq!((t.disc, t.disc_total), (Some(2), Some(2)));
    }

    #[test]
    fn samples_follow_options() {
        let (e, m, f) = sample_episode(SampleOptions::default());
        assert_eq!(e.s00e00().unwrap(), "S01E01");
        assert_eq!(m.audio_languages(), vec![lang("en")]);
        assert_eq!(f.extension.as_deref(), Some("mkv"));

        let opts = SampleOptions {
            german_audio: true,
            part: Some(2),
            subtitle: Some(lang("de")),
        };
        let (movie, m, f) = sample_movie(opts);
        assert_eq!(movie.name_year(), "Dune: Part Two (2024)");
        assert_eq!(m.audio_languages(), vec![lang("de"), lang("en")]);
        assert_eq!(
            (f.part_index, f.subtitle_language, f.extension.as_deref()),
            (Some(2), Some(lang("de")), Some("srt"))
        );
    }
}
