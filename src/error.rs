use thiserror::Error;

#[derive(Debug, Error)]
#[non_exhaustive]
pub enum Error {
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("invalid data: {0}")]
    Parse(String),
    #[error("Unsupported format: {0}")]
    Unsupported(String),
    #[error("unexpected end of input at byte {offset}: need {need} bytes, have {have}")]
    NotEnoughData {
        offset: u64,
        need: usize,
        have: usize,
    },
    #[error("Invalid UTF-8: {0}")]
    Utf8(#[from] std::string::FromUtf8Error),
    #[error("Stream error: {0}")]
    Stream(String),
    #[error("{kind} count or size {actual} exceeds configured limit {limit}")]
    LimitExceeded {
        kind: &'static str,
        actual: u64,
        limit: u64,
    },
    #[error("integer conversion or arithmetic overflow while processing {0}")]
    Overflow(&'static str),
    #[error("unable to reserve memory for {kind} ({requested} elements)")]
    Allocation {
        kind: &'static str,
        requested: usize,
    },
    #[error("path has no valid file name: {0}")]
    InvalidPath(std::path::PathBuf),
    #[error("ZIP error: {0}")]
    Zip(#[from] zip::result::ZipError),
}

impl Error {
    pub fn parse(s: impl Into<String>) -> Self {
        Self::Parse(s.into())
    }
    pub fn unsupported(s: impl Into<String>) -> Self {
        Self::Unsupported(s.into())
    }
    pub fn stream(s: impl Into<String>) -> Self {
        Self::Stream(s.into())
    }

    pub fn limit(kind: &'static str, actual: usize, limit: usize) -> Self {
        Self::LimitExceeded {
            kind,
            actual: actual as u64,
            limit: limit as u64,
        }
    }
}

pub type Result<T> = std::result::Result<T, Error>;
