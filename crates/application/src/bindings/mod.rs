//! Adapters from the domain model to FileBot-style format bindings.
//!
//! Each source covers one concern (episode metadata, media info, file context) and they are
//! chained with [`CompositeBindings`], so movie/music bindings can reuse the media and file sources.

mod episode;
mod file;
mod language;
mod media;
mod movie;
mod music;
mod photo;

pub use episode::EpisodeSource;
pub use file::{FileContext, FileSource};
pub use language::LanguageObject;
pub use media::{MEDIA_NAMES, MediaSource, uses_media};
pub use movie::MovieSource;
pub use music::MusicSource;
pub use photo::PhotoSource;

use mediasort_domain::{Episode, MediaInfo, Movie, Photo, Track};
use mediasort_format::CompositeBindings;

/// All bindings for an episode file.
pub fn episode_bindings(
    episode: Episode,
    media: Option<MediaInfo>,
    file: FileContext,
) -> CompositeBindings {
    let mut bindings = CompositeBindings::new().with(EpisodeSource::new(episode));
    if let Some(media) = media {
        bindings = bindings.with(MediaSource::new(media));
    }
    bindings.with(FileSource::new(file))
}

/// All bindings for a movie file.
pub fn movie_bindings(
    movie: Movie,
    media: Option<MediaInfo>,
    file: FileContext,
) -> CompositeBindings {
    let mut bindings = CompositeBindings::new().with(MovieSource::new(movie));
    if let Some(media) = media {
        bindings = bindings.with(MediaSource::new(media));
    }
    bindings.with(FileSource::new(file))
}

/// All bindings for an audio file (tags first, so `{pi}` is the track number).
pub fn music_bindings(
    track: Track,
    media: Option<MediaInfo>,
    file: FileContext,
) -> CompositeBindings {
    let mut bindings = CompositeBindings::new().with(MusicSource::new(track));
    if let Some(media) = media {
        bindings = bindings.with(MediaSource::new(media));
    }
    bindings.with(FileSource::new(file))
}

/// All bindings for a photo or a video in photo mode (`{monthName}` in `language`).
pub fn photo_bindings(photo: Photo, language: &str, file: FileContext) -> CompositeBindings {
    CompositeBindings::new()
        .with(PhotoSource::new(photo, language))
        .with(FileSource::new(file))
}

/// Metadata text must not create folders: slashes become dashes.
pub(crate) fn text_value(text: &str) -> mediasort_format::Value {
    mediasort_format::Value::Str(text.replace(['/', '\\'], "-"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use mediasort_domain::{AudioCodec, AudioStream, HdrFormat, Language, SeriesInfo, VideoStream};
    use mediasort_format::{Bindings, Format, MethodRegistry, RenderOptions};

    /// The owner's real-world series format.
    const SERIES_FORMAT: &str = r#"\\NAS\Movies\Serien/{ audio.language =~ /de/ ? localize.de.n : n } ({y})/{'Season '+s00}/{ audio.language =~ /de/ ? localize.de.n : n } ({y}){' CD'+pi}{'.'+lang} {s00e00}-{ audio.language =~ /de/ ? localize.de.t : t }{"_"+audioLanguages.ISO3}{"_"+vf}{"_"+hdr}{"_"+ac}"#;

    fn lang(code: &str) -> Language {
        Language::find(code).unwrap()
    }

    fn episode() -> Episode {
        let series = SeriesInfo::new("Avatar: The Last Airbender")
            .with_year(2005)
            .with_localized_name(lang("de"), "Avatar – Der Herr der Elemente");
        Episode::new(series, 1, 1)
            .with_title("The Boy in the Iceberg")
            .with_localized_title(lang("de"), "Der Junge im Eisberg")
    }

    fn render(bindings: &dyn Bindings) -> String {
        let format = Format::parse(SERIES_FORMAT).unwrap();
        format
            .render_with(
                bindings,
                MethodRegistry::shared(),
                &RenderOptions { separator: '\\' },
            )
            .path
    }

    #[test]
    fn series_format_with_german_audio_uses_german_names() {
        let media = MediaInfo {
            video: vec![VideoStream::new(1920, 1080)],
            audio: vec![
                AudioStream::new(AudioCodec::Eac3)
                    .with_language(lang("de"))
                    .with_channels(6),
                AudioStream::new(AudioCodec::Ac3)
                    .with_language(lang("en"))
                    .with_channels(6),
            ],
            ..Default::default()
        };
        let bindings = episode_bindings(episode(), Some(media), FileContext::default());
        assert_eq!(
            render(&bindings),
            r"\\NAS\Movies\Serien\Avatar – Der Herr der Elemente (2005)\Season 01\Avatar – Der Herr der Elemente (2005) S01E01-Der Junge im Eisberg_[deu, eng]_1080p_EAC3"
        );
    }

    #[test]
    fn series_format_with_english_audio_hdr_and_part() {
        let media = MediaInfo {
            video: vec![VideoStream::new(3840, 2160).with_hdr(HdrFormat::Hdr10)],
            audio: vec![AudioStream::new(AudioCodec::TrueHd).with_language(lang("en"))],
            ..Default::default()
        };
        let file = FileContext {
            part_index: Some(2),
            ..Default::default()
        };
        let bindings = episode_bindings(episode(), Some(media), file);
        assert_eq!(
            render(&bindings),
            r"\\NAS\Movies\Serien\Avatar - The Last Airbender (2005)\Season 01\Avatar - The Last Airbender (2005) CD2 S01E01-The Boy in the Iceberg_[eng]_2160p_HDR10_TrueHD"
        );
    }

    #[test]
    fn series_format_for_subtitle_file_adds_language() {
        let media = MediaInfo {
            video: vec![VideoStream::new(1920, 1080)],
            audio: vec![AudioStream::new(AudioCodec::Aac).with_language(lang("en"))],
            ..Default::default()
        };
        let file = FileContext {
            subtitle_language: Some(lang("de")),
            ..Default::default()
        };
        let out = render(&episode_bindings(episode(), Some(media), file));
        assert!(out.contains("(2005).ger S01E01-"), "{out}");
    }

    #[test]
    fn without_media_info_media_blocks_are_dropped() {
        let bindings = episode_bindings(episode(), None, FileContext::default());
        let format = Format::parse("{n} {s00e00}{'_'+vf}").unwrap();
        let out = format.render_with(
            &bindings,
            MethodRegistry::shared(),
            &RenderOptions { separator: '/' },
        );
        assert_eq!(out.path, "Avatar - The Last Airbender S01E01");
        assert_eq!(out.failures.len(), 1);
    }

    #[test]
    fn movie_bindings_combine_movie_media_and_file() {
        let media = MediaInfo {
            video: vec![VideoStream::new(3840, 1600).with_hdr(HdrFormat::DolbyVision)],
            audio: vec![AudioStream::new(AudioCodec::TrueHd).with_language(lang("de"))],
            ..Default::default()
        };
        let movie = Movie::new("Dune: Part Two")
            .with_year(2024)
            .with_localized_name(lang("de"), "Dune: Teil Zwei");
        let file = FileContext {
            part_index: Some(1),
            ..Default::default()
        };
        let format = Format::parse(
            "/movies/{ audio.language =~ /de/ ? localize.de.n : n } ({y})/{ny}{' CD'+pi}{'_'+vf}{'_'+hdr}{'_'+ac}",
        )
        .unwrap();
        let out = format.render_with(
            &movie_bindings(movie, Some(media), file),
            MethodRegistry::shared(),
            &RenderOptions { separator: '/' },
        );
        assert_eq!(
            out.path,
            "/movies/Dune - Teil Zwei (2024)/Dune - Part Two (2024) CD1_2160p_Dolby Vision_TrueHD"
        );
        assert!(out.failures.is_empty(), "{:?}", out.failures);
        let bare = movie_bindings(Movie::new("X"), None, FileContext::default());
        assert!(bare.get("vf").is_none());
    }

    #[test]
    fn text_value_replaces_slashes() {
        assert_eq!(
            text_value("Face/Off\\X"),
            mediasort_format::Value::from("Face-Off-X")
        );
    }
}
