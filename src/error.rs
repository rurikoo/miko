use std::error::Error as StdError;
use std::fmt;
use std::path::PathBuf;
use std::time::Duration;

use gpapi::error::ErrorKind as GpapiErrorKind;

/// Result alias using [`Error`].
pub type Result<T> = std::result::Result<T, Error>;

/// Errors returned by `miko` operations.
#[derive(Debug)]
#[non_exhaustive]
pub enum Error {
    /// The dispenser returned HTTP 403.
    DispenserBlocked,
    /// The dispenser rate-limited the request with HTTP 429 or 503.
    RateLimited {
        status: u16,
        retry_after: Option<Duration>,
    },
    /// The dispenser returned another non-2xx HTTP status.
    DispenserStatus(u16),
    /// The dispenser returned an invalid, oversized, or incomplete payload.
    DispenserResponse(String),
    /// The requested device profile, properties file, or architecture is invalid.
    InvalidDevice(String),
    /// The package name is empty or contains unsafe path characters.
    InvalidPackage(String),
    /// The output directory does not exist or is not a directory.
    DirectoryMissing(PathBuf),
    /// The destination file or directory already exists and overwrite is disabled.
    AlreadyExists(PathBuf),
    /// Google Play rejected the authentication credentials.
    AuthenticationRejected,
    /// Accepting Google Play's terms of service failed or is still required.
    TermsOfService(String),
    /// Google Play did not return a downloadable app for the package.
    InvalidApp(String),
    /// An operation exceeded its configured timeout.
    Timeout(&'static str),
    /// An HTTP transport or status error occurred.
    Http(reqwest::Error),
    /// A local filesystem I/O error occurred.
    Io(std::io::Error),
    /// Another error returned by `gpapi`.
    Gpapi(String),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::DispenserBlocked => write!(f, "dispenser blocked the request (HTTP 403)"),
            Error::RateLimited {
                status,
                retry_after: Some(delay),
            } => write!(
                f,
                "dispenser rate limited the request (HTTP {status}, retry after {}s)",
                delay.as_secs()
            ),
            Error::RateLimited {
                status,
                retry_after: None,
            } => write!(f, "dispenser rate limited the request (HTTP {status})"),
            Error::DispenserStatus(status) => {
                write!(f, "dispenser returned unexpected HTTP status {status}")
            }
            Error::DispenserResponse(msg) => write!(f, "invalid dispenser response: {msg}"),
            Error::InvalidDevice(msg) => write!(f, "invalid device configuration: {msg}"),
            Error::InvalidPackage(pkg) => write!(f, "invalid package name: {pkg:?}"),
            Error::DirectoryMissing(path) => {
                write!(f, "output directory does not exist: {}", path.display())
            }
            Error::AlreadyExists(path) => {
                write!(f, "destination already exists: {}", path.display())
            }
            Error::AuthenticationRejected => {
                write!(f, "google play rejected the authentication token")
            }
            Error::TermsOfService(msg) => write!(f, "google play terms of service error: {msg}"),
            Error::InvalidApp(msg) => write!(f, "invalid app response: {msg}"),
            Error::Timeout(op) => write!(f, "timed out during {op}"),
            Error::Http(err) => write!(f, "http error: {err}"),
            Error::Io(err) => write!(f, "io error: {err}"),
            Error::Gpapi(msg) => write!(f, "gpapi error: {msg}"),
        }
    }
}

impl StdError for Error {
    fn source(&self) -> Option<&(dyn StdError + 'static)> {
        match self {
            Error::Http(err) => Some(err),
            Error::Io(err) => Some(err),
            _ => None,
        }
    }
}

impl From<reqwest::Error> for Error {
    fn from(err: reqwest::Error) -> Self {
        Error::Http(err)
    }
}

impl From<std::io::Error> for Error {
    fn from(err: std::io::Error) -> Self {
        Error::Io(err)
    }
}

pub(crate) fn map_gpapi_error(e: gpapi::error::Error) -> Error {
    match e.kind() {
        GpapiErrorKind::Authentication => Error::AuthenticationRejected,
        GpapiErrorKind::TermsOfService => Error::TermsOfService(e.to_string()),
        GpapiErrorKind::InvalidApp => Error::InvalidApp(e.to_string()),
        GpapiErrorKind::DirectoryMissing => Error::DirectoryMissing(PathBuf::new()),
        GpapiErrorKind::FileExists | GpapiErrorKind::DirectoryExists => {
            Error::AlreadyExists(PathBuf::new())
        }
        _ => Error::Gpapi(e.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn assert_send_sync<T: Send + Sync + 'static>() {}

    #[test]
    fn error_is_send_and_sync() {
        assert_send_sync::<Error>();
    }

    #[test]
    fn display_messages_include_context() {
        assert!(Error::DispenserBlocked.to_string().contains("403"));
        assert!(
            Error::RateLimited {
                status: 429,
                retry_after: Some(Duration::from_secs(30)),
            }
            .to_string()
            .contains("30s")
        );
        assert!(
            Error::RateLimited {
                status: 503,
                retry_after: None,
            }
            .to_string()
            .contains("503")
        );
        assert!(Error::DispenserStatus(502).to_string().contains("502"));
        assert!(
            Error::DispenserResponse("bad json".into())
                .to_string()
                .contains("bad json")
        );
        assert!(
            Error::InvalidDevice("bad section".into())
                .to_string()
                .contains("bad section")
        );
        assert!(
            Error::InvalidPackage("../x".into())
                .to_string()
                .contains("../x")
        );
        assert!(
            Error::DirectoryMissing(PathBuf::from("/missing"))
                .to_string()
                .contains("/missing")
        );
        assert!(
            Error::AlreadyExists(PathBuf::from("/tmp/app.apk"))
                .to_string()
                .contains("/tmp/app.apk")
        );
        assert!(
            Error::AuthenticationRejected
                .to_string()
                .contains("rejected")
        );
        assert!(
            Error::TermsOfService("declined".into())
                .to_string()
                .contains("declined")
        );
        assert!(
            Error::InvalidApp("not found".into())
                .to_string()
                .contains("not found")
        );
        assert!(Error::Timeout("login").to_string().contains("login"));
        assert!(Error::Gpapi("boom".into()).to_string().contains("boom"));
    }

    #[test]
    fn source_returns_inner_io_error_and_none_for_leaf_variants() {
        let io_err = Error::from(std::io::Error::new(std::io::ErrorKind::NotFound, "missing"));
        let src = io_err.source().expect("Io error must expose source");
        assert!(src.to_string().contains("missing"));

        assert!(Error::DispenserBlocked.source().is_none());
        assert!(Error::Timeout("login").source().is_none());
    }
}
