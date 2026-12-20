<h1 vertical-align="baseline">
  <img src=".github/assets/miko.webp" height="42" align="bottom" /> miko
</h1>

An async Rust library for downloading Android APKs from Google Play through Aurora Store's token dispenser.

## Getting started

Add `miko` and `tokio` to your `Cargo.toml`:

```toml
[dependencies]
miko = { git = "https://github.com/rurikoo/miko" }
tokio = { version = "1", features = ["macros", "rt-multi-thread"] }
```

### Downloading an APK

```rust
use std::path::Path;
use miko::{DeviceSource, download_apk};

#[tokio::main]
async fn main() -> miko::Result<()> {
    let files = download_apk(
        "com.example.app",
        DeviceSource::Builtin("px_9a"),
        Path::new("/tmp/out"),
    )
    .await?;
    println!("wrote {} files", files.len());
    Ok(())
}
```

### Choosing an architecture

Available arches:

- `Arch::X86_64`
- `Arch::Arm64V8a`
- `Arch::ArmV7a`

Built-in profiles have fixed ABIs, so `arch` is a field on `DeviceSource::File`. Pass a `device.properties` path, the section name, and the arch you want:

```rust
use std::path::Path;
use miko::{Arch, DeviceSource, download_apk};

#[tokio::main]
async fn main() -> miko::Result<()> {
    download_apk(
        "com.example.app",
        DeviceSource::File {
            path: Path::new("/path/to/device.properties"),
            section: "px_9a",
            arch: Some(Arch::X86_64),
        },
        Path::new("/tmp/out"),
    )
    .await?;
    Ok(())
}
```

### Reusing a session

Use `Client` and `Session` to reuse one dispenser token and Google Play login across multiple packages:

```rust
use std::path::Path;
use miko::{Arch, Client, DeviceSource, DownloadOptions};

#[tokio::main]
async fn main() -> miko::Result<()> {
    let client = Client::new()?;
    let session = client
        .login_public(DeviceSource::File {
            path: Path::new("/path/to/device.properties"),
            section: "px_9a",
            arch: Some(Arch::Arm64V8a),
        })
        .await?;

    let options = DownloadOptions::default();
    session
        .download("com.example.one", Path::new("/tmp/out"), &options)
        .await?;
    session
        .download("com.example.two", Path::new("/tmp/out"), &options)
        .await?;
    Ok(())
}
```

## License

Miko is licensed under the MIT License. See [LICENSE](LICENSE).
