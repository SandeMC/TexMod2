use std::io;

/// Errors produced by the core crate.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("io error: {0}")]
    Io(#[from] io::Error),
    #[error("zip container error: {0}")]
    Zip(String),
    #[error("zipcrypto error: {0}")]
    ZipCrypto(String),
    #[error("tpf error: {0}")]
    Tpf(String),
    #[error("definition error: {0}")]
    Def(String),
    #[error("unsupported: {0}")]
    Unsupported(String),
}

pub type Result<T> = std::result::Result<T, Error>;
