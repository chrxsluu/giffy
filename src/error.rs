use std::fmt;
use std::path::PathBuf;

#[derive(Debug)]
pub enum Error {
    /// A file couldn't be read.
    Io(PathBuf, std::io::Error),
    /// A file was read, but isn't a photo this can decode.
    Photo(String),
    /// The options, or the photos together, don't make sense.
    Argument(String),
}

pub type Res<T> = Result<T, Error>;

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match self {
            Error::Io(path, e) => write!(f, "{}: {e}", path.display()),
            Error::Photo(why) | Error::Argument(why) => f.write_str(why),
        }
    }
}

impl std::error::Error for Error {}

impl From<String> for Error {
    fn from(why: String) -> Error {
        Error::Argument(why)
    }
}

impl From<&str> for Error {
    fn from(why: &str) -> Error {
        Error::Argument(why.into())
    }
}
