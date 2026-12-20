//! Asynchronous Rust library for downloading Android APKs from Google Play
//! through Aurora Store's token dispenser.
//!
//! # One-shot download
//!
//! ```no_run
//! use std::path::Path;
//! use miko::{DeviceSource, download_apk};
//!
//! # async fn run() -> miko::Result<()> {
//! let files = download_apk(
//!     "com.example.app",
//!     DeviceSource::Builtin("px_9a"),
//!     Path::new("/tmp/out"),
//! )
//! .await?;
//! println!("wrote {} files", files.len());
//! # Ok(())
//! # }
//! ```
//!
//! # Reusing a session across multiple packages
//!
//! ```no_run
//! use std::path::Path;
//! use miko::{Arch, Client, DeviceSource, DownloadOptions};
//!
//! # async fn run() -> miko::Result<()> {
//! let client = Client::new()?;
//! let session = client
//!     .login_public(DeviceSource::File {
//!         path: Path::new("/path/to/device.properties"),
//!         section: "px_9a",
//!         arch: Some(Arch::Arm64V8a),
//!     })
//!     .await?;
//!
//! let options = DownloadOptions::default();
//! session
//!     .download("com.example.one", Path::new("/tmp/out"), &options)
//!     .await?;
//! session
//!     .download("com.example.two", Path::new("/tmp/out"), &options)
//!     .await?;
//! # Ok(())
//! # }
//! ```

mod arch;
mod auth;
mod device;
mod download;
mod error;
mod properties;

pub use arch::Arch;
pub use auth::{
    DEFAULT_DISPENSER_URL, DEFAULT_USER_AGENT, DispenserAuth, fetch_public_dispenser_auth,
};
pub use device::DeviceSource;
pub use download::{Client, ClientConfig, DownloadOptions, Session, download_apk};
pub use error::{Error, Result};
