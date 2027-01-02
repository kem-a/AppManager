//! One error type. `kind` keeps the errordomain codes that callers test.

use std::fmt;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Io(gio::IOErrorEnum),
    File(glib::FileError),
    Assets(crate::app_image_assets::AssetsError),
    Policy(crate::apphub_policy::PolicyError),
    Link(crate::appimg_link::LinkError),
    Installer(crate::installer::InstallerError),
    /// An update source gave no answer, which is not "no update".
    SourceUnavailable,
    Other,
}

#[derive(Debug, Clone)]
pub struct Error {
    pub kind: Kind,
    pub message: String,
}

pub type Result<T> = std::result::Result<T, Error>;

impl Error {
    pub fn new(kind: Kind, message: impl Into<String>) -> Self {
        Error {
            kind,
            message: message.into(),
        }
    }

    /// IOError.FAILED and friends, where nobody looks at the code.
    pub fn failed(message: impl Into<String>) -> Self {
        Error::new(Kind::Other, message)
    }

    pub fn cancelled() -> Self {
        Error::new(
            Kind::Io(gio::IOErrorEnum::Cancelled),
            "Operation was cancelled",
        )
    }

    pub fn is_cancelled(&self) -> bool {
        self.kind == Kind::Io(gio::IOErrorEnum::Cancelled)
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for Error {}

impl From<glib::Error> for Error {
    fn from(error: glib::Error) -> Self {
        let kind = if let Some(code) = error.kind::<gio::IOErrorEnum>() {
            Kind::Io(code)
        } else if let Some(code) = error.kind::<glib::FileError>() {
            Kind::File(code)
        } else {
            Kind::Other
        };
        Error::new(kind, error.message())
    }
}

/// `throw` with a message.
#[macro_export]
macro_rules! bail {
    ($format:literal $($arg:tt)*) => {
        return Err($crate::error::Error::failed(format!($format $($arg)*)))
    };
    ($message:expr $(,)?) => { return Err($crate::error::Error::failed($message)) };
}

/// Cancellable.set_error_if_cancelled ()
pub fn check_cancelled(cancellable: Option<&gio::Cancellable>) -> Result<()> {
    use gio::prelude::CancellableExt;
    match cancellable {
        Some(cancellable) if cancellable.is_cancelled() => Err(Error::cancelled()),
        _ => Ok(()),
    }
}
