//! Adapters that implement the application ports on the real system.

mod ffprobe;
mod local_fs;
mod release_parser;
pub mod settings;
mod tags;

pub use ffprobe::{
    CommandOutput, CommandRunner, FfprobeInspector, SystemCommandRunner, parse_ffprobe_json,
};
pub use local_fs::{LocalFileSystem, SystemClock};
pub use release_parser::ReleaseNameParser;
pub use tags::LoftyTagReader;
