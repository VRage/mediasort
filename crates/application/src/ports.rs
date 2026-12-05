//! Ports: interfaces the use cases depend on. Adapters (infra, providers) implement them.

use std::io;
use std::path::{Path, PathBuf};

use mediasort_domain::{Episode, MediaInfo, Movie, ReleaseInfo};
use thiserror::Error;

/// Error reported by an adapter (external tool, web service …).
#[derive(Debug, Clone, PartialEq, Eq, Error)]
#[error("{0}")]
pub struct PortError(pub String);

/// Access to files and folders.
pub trait FileSystem: Send + Sync {
    fn is_dir(&self, path: &Path) -> bool;
    fn exists(&self, path: &Path) -> bool;
    /// Files in `dir` (sorted); with `recursive` also in all subfolders.
    fn list_files(&self, dir: &Path, recursive: bool) -> io::Result<Vec<PathBuf>>;
    fn create_dir_all(&self, path: &Path) -> io::Result<()>;
    fn move_file(&self, from: &Path, to: &Path) -> io::Result<()>;
    fn copy_file(&self, from: &Path, to: &Path) -> io::Result<()>;
    fn hard_link(&self, from: &Path, to: &Path) -> io::Result<()>;
}

/// Extracts information from a file name.
pub trait ReleaseParser: Send + Sync {
    fn parse(&self, file_name: &str) -> ReleaseInfo;
}

/// Reads technical properties of a media file.
pub trait MediaInspector: Send + Sync {
    fn inspect(&self, path: &Path) -> Result<MediaInfo, PortError>;
}

/// Finds the episode a parsed release refers to (online database or offline).
pub trait EpisodeResolver: Send + Sync {
    fn resolve(&self, release: &ReleaseInfo) -> Result<Option<Episode>, PortError>;
}

/// Finds the movie a parsed release refers to (online database or offline).
pub trait MovieResolver: Send + Sync {
    fn resolve_movie(&self, release: &ReleaseInfo) -> Result<Option<Movie>, PortError>;
}
