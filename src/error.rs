//! Error types for the launcher.

use thiserror::Error;

#[derive(Debug, Error)]
pub enum LauncherError {
    #[error("network error: {0}")]
    Network(#[from] reqwest::Error),

    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),

    #[error("invalid JSON: {0}")]
    Json(#[from] serde_json::Error),

    #[error("invalid zip archive: {0}")]
    Zip(#[from] zip::result::ZipError),

    #[error("SHA1 mismatch for {path}: expected {expected}, got {actual}")]
    Sha1Mismatch {
        path: String,
        expected: String,
        actual: String,
    },

    #[error("size mismatch for {path}: expected {expected} bytes, got {actual}")]
    SizeMismatch {
        path: String,
        expected: u64,
        actual: u64,
    },

    #[error(
        "version `{0}` is not cached and cannot be launched offline; run `mc-offline sync --version {0}` while online"
    )]
    VersionNotCached(String),

    #[error("version `{0}` is not in the Mojang version manifest")]
    VersionNotInManifest(String),

    #[error("cannot set up a Java runtime: {0}")]
    JavaRuntime(String),

    #[error("`{0}` is not a valid version id")]
    InvalidVersionId(String),

    #[error("no data directory; set --data-dir or $XDG_DATA_HOME / $HOME")]
    NoDataDir,

    #[error("cannot write config: {0}")]
    Config(String),

    #[error("missing cached file(s):\n{0}")]
    MissingFiles(String),

    #[error("java executable `{0}` cannot be started: {1}")]
    JavaNotFound(String, String),

    #[error("{0}")]
    Other(String),
}

pub type Result<T> = std::result::Result<T, LauncherError>;

impl From<toml::de::Error> for LauncherError {
    fn from(err: toml::de::Error) -> Self {
        LauncherError::Config(format!("cannot parse config: {err}"))
    }
}

impl From<toml::ser::Error> for LauncherError {
    fn from(err: toml::ser::Error) -> Self {
        LauncherError::Config(format!("cannot serialize config: {err}"))
    }
}
