//! Error type for the format crate.

use std::path::PathBuf;

/// Result alias for this crate.
pub type Result<T, E = Error> = std::result::Result<T, E>;

/// Everything that can go wrong reading or writing an archive.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// An I/O operation failed.
    #[error("I/O error at {path}: {source}")]
    Io {
        /// The path involved.
        path: PathBuf,
        /// The underlying error.
        source: std::io::Error,
    },
    /// JSON could not be (de)serialised.
    #[error("JSON error{}: {source}", context.as_deref().map(|c| format!(" ({c})")).unwrap_or_default())]
    Json {
        /// Where it happened.
        context: Option<String>,
        /// The underlying error.
        source: serde_json::Error,
    },
    /// The directory is not an ostrakon repository, or is an unsupported version.
    #[error("not a supported ostrakon repository: {0}")]
    NotARepo(String),
    /// Another process holds the repository lock.
    #[error("repository is locked by another ostrakon process ({0})")]
    Locked(PathBuf),
    /// A write was attempted through a read-only handle.
    #[error("archive opened read-only (another ostrakon process is writing)")]
    ReadOnly,
    /// Data failed an integrity check.
    #[error("integrity failure: {0}")]
    Integrity(String),
    /// Well-formed data of a version this reader does not know (skip and report).
    #[error("unsupported version: {0}")]
    UnsupportedVersion(String),
    /// The caller misused the API.
    #[error("invalid input: {0}")]
    Invalid(String),
}

impl Error {
    /// Build an [`Error::Io`] with its path.
    pub fn io(path: impl Into<PathBuf>, source: std::io::Error) -> Self {
        Self::Io {
            path: path.into(),
            source,
        }
    }

    /// Build an [`Error::Json`] with context.
    pub fn json(context: impl Into<String>, source: serde_json::Error) -> Self {
        Self::Json {
            context: Some(context.into()),
            source,
        }
    }
}
