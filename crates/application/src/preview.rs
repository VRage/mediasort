//! Use cases that only render names – nothing on disk is touched.

use mediasort_domain::{Episode, MediaInfo, Movie, Photo, Track};
use mediasort_format::{Format, MethodRegistry, ParseError, RenderOptions, Rendered};

use crate::bindings::{
    FileContext, episode_bindings, movie_bindings, music_bindings, photo_bindings,
};

/// Renders `format` for an episode and reports blocks that stayed empty.
pub fn preview_episode(
    format: &str,
    episode: Episode,
    media: Option<MediaInfo>,
    file: FileContext,
    options: &RenderOptions,
) -> Result<Rendered, ParseError> {
    let format = Format::parse(format)?;
    let bindings = episode_bindings(episode, media, file);
    Ok(format.render_with(&bindings, MethodRegistry::shared(), options))
}

/// Renders `format` for a movie and reports blocks that stayed empty.
pub fn preview_movie(
    format: &str,
    movie: Movie,
    media: Option<MediaInfo>,
    file: FileContext,
    options: &RenderOptions,
) -> Result<Rendered, ParseError> {
    let format = Format::parse(format)?;
    Ok(format.render_with(
        &movie_bindings(movie, media, file),
        MethodRegistry::shared(),
        options,
    ))
}

/// Renders `format` for an audio track and reports blocks that stayed empty.
pub fn preview_track(
    format: &str,
    track: Track,
    media: Option<MediaInfo>,
    file: FileContext,
    options: &RenderOptions,
) -> Result<Rendered, ParseError> {
    let format = Format::parse(format)?;
    Ok(format.render_with(
        &music_bindings(track, media, file),
        MethodRegistry::shared(),
        options,
    ))
}

/// Renders `format` for a photo (`{monthName}` in `language`).
pub fn preview_photo(
    format: &str,
    photo: Photo,
    language: &str,
    file: FileContext,
    options: &RenderOptions,
) -> Result<Rendered, ParseError> {
    let format = Format::parse(format)?;
    Ok(format.render_with(
        &photo_bindings(photo, language, file),
        MethodRegistry::shared(),
        options,
    ))
}

/// Validates the syntax of a format.
pub fn check_format(format: &str) -> Result<(), ParseError> {
    Format::parse(format).map(|_| ())
}

#[cfg(test)]
mod tests {
    use super::*;
    use mediasort_domain::{AudioCodec, AudioStream, SeriesInfo, VideoStream};

    const SLASH: RenderOptions = RenderOptions { separator: '/' };

    fn episode() -> Episode {
        Episode::new(SeriesInfo::new("Firefly").with_year(2002), 1, 2).with_title("The Train Job")
    }

    #[test]
    fn preview_renders_sample_track() {
        use crate::samples::{SampleOptions, sample_track};
        let (track, media, file) = sample_track(SampleOptions::default());
        let out = preview_track(
            "{n}/{album} ({y})/{pi.pad(2)} - {t}{' ['+ac+']'}",
            track,
            Some(media),
            file,
            &SLASH,
        )
        .unwrap();
        assert_eq!(
            out.path,
            "Queen/A Night at the Opera (1975)/11 - Bohemian Rhapsody [FLAC]"
        );
        assert!(
            preview_track("{n", Track::default(), None, FileContext::default(), &SLASH).is_err()
        );
    }

    #[test]
    fn preview_renders_sample_movie() {
        use crate::samples::{SampleOptions, sample_movie};
        let (movie, media, file) = sample_movie(SampleOptions {
            german_audio: true,
            ..Default::default()
        });
        let out = preview_movie(
            "{ny}{'_'+vf}{'_'+hdr}{'_'+audioLanguages.ISO3}{'.'+lang}",
            movie,
            Some(media),
            file,
            &SLASH,
        )
        .unwrap();
        assert_eq!(
            out.path,
            "Dune - Part Two (2024)_2160p_Dolby Vision_[deu, eng]"
        );
        assert_eq!(out.failures.len(), 1);
        assert!(
            preview_movie("{n", Movie::new("x"), None, FileContext::default(), &SLASH).is_err()
        );
    }

    #[test]
    fn preview_renders_episode_with_media() {
        let media = MediaInfo {
            video: vec![VideoStream::new(1280, 720)],
            audio: vec![AudioStream::new(AudioCodec::Aac)],
            ..Default::default()
        };
        let out = preview_episode(
            "{n} ({y})/{s00e00} - {t} [{vf} {ac}]",
            episode(),
            Some(media),
            FileContext::default(),
            &SLASH,
        )
        .unwrap();
        assert_eq!(out.path, "Firefly (2002)/S01E02 - The Train Job [720p AAC]");
        assert!(out.failures.is_empty());
    }

    #[test]
    fn preview_reports_empty_blocks() {
        let out = preview_episode(
            "{n}{'_'+vf}",
            episode(),
            None,
            FileContext::default(),
            &SLASH,
        )
        .unwrap();
        assert_eq!(out.path, "Firefly");
        assert_eq!(out.failures[0].source, "'_'+vf");
    }

    #[test]
    fn preview_rejects_invalid_format() {
        let err =
            preview_episode("{n", episode(), None, FileContext::default(), &SLASH).unwrap_err();
        assert_eq!(err, ParseError::UnclosedBlock { pos: 0 });
    }

    #[test]
    fn check_format_accepts_valid_and_rejects_invalid() {
        assert!(check_format("{n} - {s00e00}").is_ok());
        assert!(check_format("{n.}").is_err());
    }
}
