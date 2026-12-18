use std::fmt;

#[derive(Debug, Clone)]
pub enum Error {
    Io(String),
    Syntax(&'static str),
    Missing(&'static str),
    Unsupported(String),
    Encrypted(&'static str),
    Cancelled,
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match self {
            Error::Io(s) => write!(f, "I/O error: {s}"),
            Error::Syntax(s) => write!(f, "syntax error: {s}"),
            Error::Missing(s) => write!(f, "missing {s}"),
            Error::Unsupported(s) => write!(f, "unsupported: {s}"),
            Error::Encrypted(s) => write!(f, "encryption: {s}"),
            Error::Cancelled => write!(f, "cancelled"),
        }
    }
}

impl std::error::Error for Error {}

impl From<std::io::Error> for Error {
    fn from(e: std::io::Error) -> Self {
        Error::Io(e.to_string())
    }
}

pub type Result<T> = std::result::Result<T, Error>;
