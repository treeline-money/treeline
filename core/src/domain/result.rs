//! Result and error types for the core library

use thiserror::Error;

/// Core library error type
#[derive(Error, Debug)]
pub enum Error {
    #[error("Configuration error: {0}")]
    Config(String),

    #[error("Sync error: {0}")]
    Sync(String),

    /// A provider request that failed in a known way (sign in again, retry
    /// later, payment...), kept typed so sync can say what to do about it.
    #[error("{0}")]
    Provider(crate::ports::RequestFailure),

    #[error("IO error: {0}")]
    Io(#[from] std::io::Error),

    #[error("JSON error: {0}")]
    Json(#[from] serde_json::Error),
}

/// Core library result type
pub type Result<T> = std::result::Result<T, Error>;

impl Error {
    /// A provider failure: typed when it's a known request failure, a plain
    /// sync error otherwise.
    pub fn from_provider(error: anyhow::Error) -> Self {
        match error.downcast::<crate::ports::RequestFailure>() {
            Ok(failure) => Error::Provider(failure),
            Err(other) => Error::Sync(other.to_string()),
        }
    }
}
