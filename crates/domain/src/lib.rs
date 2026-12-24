//! Core domain model of mediasort.
//!
//! Pure data and logic: no I/O, no knowledge of metadata providers, file systems or UIs.

pub mod language;
pub mod media_info;
pub mod metadata;
pub mod music;
pub mod photo;
pub mod quality;
pub mod release;

pub use language::Language;
pub use media_info::{
    AudioCodec, AudioStream, HdrFormat, MediaInfo, ScanType, TextStream, VideoStream,
};
pub use metadata::{Episode, ExternalIds, Movie, SeriesInfo};
pub use music::Track;
pub use photo::{Burst, DateSource, Event, Photo, Taken};
pub use quality::Quality;
pub use release::ReleaseInfo;
