//! Adapters that implement the application ports on the real system.

mod archive;
mod ffprobe;
mod fingerprint;
mod history_store;
mod local_fs;
mod location;
mod originals;
mod photo;
mod release_parser;
mod script;
pub mod settings;
mod tag_writer;
mod tags;

pub use archive::LocalArchiveReader;
pub use ffprobe::{
    CommandOutput, CommandRunner, FfprobeInspector, SystemCommandRunner, parse_ffprobe_json,
};
pub use fingerprint::ChromaprintFingerprinter;
pub use history_store::JsonlHistoryStore;
pub use local_fs::{LocalFileSystem, SystemClock};
pub use photo::{ExifEditor, ExifPhotos};
pub use release_parser::ReleaseNameParser;
pub use script::ShellScriptRunner;
pub use tag_writer::LoftyTagWriter;
pub use tags::LoftyTagReader;
