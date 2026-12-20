use std::io;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use gpapi::Gpapi;
use gpapi::error::ErrorKind as GpapiErrorKind;
use tokio::fs::OpenOptions;
use tokio::io::{AsyncWriteExt, BufWriter};

use crate::auth::{DEFAULT_DISPENSER_URL, DEFAULT_USER_AGENT, DispenserAuth, fetch_dispenser_auth};
use crate::device::{DeviceSource, ResolvedDevice, resolve_device};
use crate::error::{Error, Result, map_gpapi_error};
use crate::properties::random_u64;

static PART_COUNTER: AtomicU64 = AtomicU64::new(0);
const MAX_PART_ATTEMPTS: usize = 32;
const DOWNLOAD_BUFFER_BYTES: usize = 64 * 1024;

/// Configuration for [`Client`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClientConfig {
    pub dispenser_url: String,
    pub user_agent: String,
    pub connect_timeout: Duration,
    pub timeout: Duration,
    pub download_read_timeout: Duration,
    pub locale: Option<String>,
    pub timezone: Option<String>,
}

impl Default for ClientConfig {
    fn default() -> Self {
        Self {
            dispenser_url: DEFAULT_DISPENSER_URL.to_string(),
            user_agent: DEFAULT_USER_AGENT.to_string(),
            connect_timeout: Duration::from_secs(10),
            timeout: Duration::from_secs(30),
            download_read_timeout: Duration::from_secs(60),
            locale: None,
            timezone: None,
        }
    }
}

/// Options controlling what [`Session::download`] fetches and how files are written.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DownloadOptions {
    pub version_code: Option<i64>,
    pub splits: bool,
    pub dex_metadata: bool,
    pub additional_files: bool,
    pub overwrite: bool,
}

impl Default for DownloadOptions {
    fn default() -> Self {
        Self {
            version_code: None,
            splits: true,
            dex_metadata: false,
            additional_files: false,
            overwrite: false,
        }
    }
}

/// Pooled HTTP client for Aurora Store dispenser requests and Google Play logins.
#[derive(Debug, Clone)]
pub struct Client {
    http: reqwest::Client,
    config: ClientConfig,
}

impl Client {
    /// Creates a client with [`ClientConfig::default()`].
    pub fn new() -> Result<Self> {
        Self::from_config(ClientConfig::default())
    }

    /// Creates a client with custom configuration.
    pub fn from_config(config: ClientConfig) -> Result<Self> {
        let http = reqwest::Client::builder()
            .connect_timeout(config.connect_timeout)
            .read_timeout(config.download_read_timeout)
            .build()?;
        Ok(Self { http, config })
    }

    /// Fetches anonymous credentials from the configured dispenser URL.
    pub async fn fetch_dispenser_auth(&self) -> Result<DispenserAuth> {
        fetch_dispenser_auth(
            &self.http,
            &self.config.dispenser_url,
            &self.config.user_agent,
            self.config.timeout,
        )
        .await
    }

    /// Logs in to Google Play using the given device profile and credentials.
    pub async fn login(&self, source: DeviceSource<'_>, auth: DispenserAuth) -> Result<Session> {
        let device = resolve_device(source)?;
        self.login_resolved(device, auth).await
    }

    /// Validates the device profile, fetches dispenser credentials, and logs in to Google Play.
    pub async fn login_public(&self, source: DeviceSource<'_>) -> Result<Session> {
        // Validate device configuration before spending a dispenser request.
        let device = resolve_device(source)?;
        let auth = self.fetch_dispenser_auth().await?;
        self.login_resolved(device, auth).await
    }

    async fn login_resolved(&self, device: ResolvedDevice, auth: DispenserAuth) -> Result<Session> {
        let mut api = match device.props_path.as_deref() {
            Some(path) => {
                Gpapi::from_device_properties_file(device.profile.as_str(), &auth.email, path)
            }
            None => Gpapi::new(device.profile.as_str(), &auth.email),
        };
        // Delete any patched temporary properties file as soon as gpapi finishes reading it.
        drop(device);

        if let Some(locale) = &self.config.locale {
            api.set_locale(locale);
        }
        if let Some(timezone) = &self.config.timezone {
            api.set_timezone(timezone);
        }
        api.set_auth_token(auth.token);

        match tokio::time::timeout(self.config.timeout, api.login()).await {
            Err(_) => return Err(Error::Timeout("google play login")),
            Ok(Ok(())) => {}
            Ok(Err(e)) if matches!(e.kind(), GpapiErrorKind::TermsOfService) => {
                match tokio::time::timeout(self.config.timeout, api.accept_tos()).await {
                    Err(_) => return Err(Error::Timeout("google play accept_tos")),
                    Ok(Err(e)) => return Err(Error::TermsOfService(e.to_string())),
                    Ok(Ok(_)) => {}
                }
                // Re-run login after accept_tos so gpapi populates dfe_cookie via toc().
                match tokio::time::timeout(self.config.timeout, api.login()).await {
                    Err(_) => return Err(Error::Timeout("google play login")),
                    Ok(Err(e)) => return Err(map_gpapi_error(e)),
                    Ok(Ok(())) => {}
                }
            }
            Ok(Err(e)) => return Err(map_gpapi_error(e)),
        }

        Ok(Session {
            api,
            http: self.http.clone(),
            rpc_timeout: self.config.timeout,
        })
    }
}

/// Authenticated Google Play session that can download one or more packages.
#[derive(Debug)]
pub struct Session {
    api: Gpapi,
    http: reqwest::Client,
    rpc_timeout: Duration,
}

impl Session {
    /// Downloads a package into `out_dir` and returns the written file paths.
    pub async fn download(
        &self,
        package: &str,
        out_dir: &Path,
        options: &DownloadOptions,
    ) -> Result<Vec<PathBuf>> {
        self.download_with_progress(package, out_dir, options, |_, _, _| {})
            .await
    }

    /// Downloads a package into `out_dir`, reporting `(filename, bytes_written, total_bytes)`.
    pub async fn download_with_progress<F>(
        &self,
        package: &str,
        out_dir: &Path,
        options: &DownloadOptions,
        on_progress: F,
    ) -> Result<Vec<PathBuf>>
    where
        F: FnMut(&str, u64, Option<u64>),
    {
        validate_package(package)?;
        if !out_dir.is_dir() {
            return Err(Error::DirectoryMissing(out_dir.to_path_buf()));
        }

        let info = tokio::time::timeout(
            self.rpc_timeout,
            self.api.get_download_info(package, options.version_code),
        )
        .await
        .map_err(|_| Error::Timeout("google play get_download_info"))?
        .map_err(map_gpapi_error)?;

        let files = collect_download_files(package, info, options)?;
        download_files(
            &self.http,
            package,
            out_dir,
            options.overwrite,
            &files,
            on_progress,
        )
        .await
    }
}

/// One-shot helper that fetches dispenser credentials, logs in, and downloads a package.
pub async fn download_apk(
    package: &str,
    source: DeviceSource<'_>,
    out_dir: &Path,
) -> Result<Vec<PathBuf>> {
    validate_package(package)?;
    if !out_dir.is_dir() {
        return Err(Error::DirectoryMissing(out_dir.to_path_buf()));
    }
    let client = Client::new()?;
    let session = client.login_public(source).await?;
    session
        .download(package, out_dir, &DownloadOptions::default())
        .await
}

type GpapiDownloadInfo = (
    Option<String>,
    Vec<(Option<String>, Option<String>)>,
    Vec<(Option<String>, Option<String>)>,
    Option<String>,
);

fn collect_download_files(
    package: &str,
    info: GpapiDownloadInfo,
    options: &DownloadOptions,
) -> Result<Vec<(String, String)>> {
    let (main_url, splits, additional, dm_url) = info;
    let main_url = main_url.ok_or_else(|| {
        Error::InvalidApp(format!("no download URL available for package '{package}'"))
    })?;

    let mut files = Vec::new();
    if options.additional_files {
        for (name, url) in additional {
            if let (Some(filename), Some(url)) = (name, url) {
                validate_filename(&filename)?;
                files.push((filename, url));
            }
        }
    }

    if options.splits {
        for (name, url) in splits {
            if let (Some(split_name), Some(url)) = (name, url) {
                let filename = format!("{package}.{split_name}.apk");
                validate_filename(&filename)?;
                files.push((filename, url));
            }
        }
    }

    if options.dex_metadata
        && let Some(url) = dm_url
    {
        files.push((format!("{package}.dm"), url));
    }

    files.push((format!("{package}.apk"), main_url));
    Ok(files)
}

async fn download_files<F>(
    http: &reqwest::Client,
    package: &str,
    out_dir: &Path,
    overwrite: bool,
    files: &[(String, String)],
    mut on_progress: F,
) -> Result<Vec<PathBuf>>
where
    F: FnMut(&str, u64, Option<u64>),
{
    let multi = files.len() > 1;
    let target_dir = if multi {
        out_dir.join(package)
    } else {
        out_dir.to_path_buf()
    };

    let mut created_dir = false;
    if multi {
        if target_dir.exists() {
            if !overwrite || !target_dir.is_dir() {
                return Err(Error::AlreadyExists(target_dir));
            }
        } else {
            tokio::fs::create_dir(&target_dir).await?;
            created_dir = true;
        }
    }

    if !overwrite {
        for (filename, _) in files {
            let final_path = target_dir.join(filename);
            if final_path.exists() {
                if created_dir {
                    let _ = tokio::fs::remove_dir_all(&target_dir).await;
                }
                return Err(Error::AlreadyExists(final_path));
            }
        }
    }

    let mut written = Vec::with_capacity(files.len());
    for (filename, url) in files {
        let final_path = target_dir.join(filename);
        if let Err(err) = stream_to_file(
            http,
            url,
            filename,
            &final_path,
            overwrite,
            &mut on_progress,
        )
        .await
        {
            for path in &written {
                let _ = tokio::fs::remove_file(path).await;
            }
            if created_dir {
                let _ = tokio::fs::remove_dir_all(&target_dir).await;
            }
            return Err(err);
        }
        written.push(final_path);
    }

    Ok(written)
}

struct PartFileGuard {
    path: Option<PathBuf>,
}

impl PartFileGuard {
    fn new(path: PathBuf) -> Self {
        Self { path: Some(path) }
    }

    fn disarm(&mut self) {
        self.path = None;
    }
}

impl Drop for PartFileGuard {
    fn drop(&mut self) {
        if let Some(path) = self.path.take() {
            let _ = std::fs::remove_file(path);
        }
    }
}

async fn create_part_file(final_path: &Path) -> io::Result<(tokio::fs::File, PathBuf)> {
    let dir = final_path.parent().unwrap_or_else(|| Path::new("."));
    let stem = final_path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("download");
    let pid = std::process::id();

    for _ in 0..MAX_PART_ATTEMPTS {
        let seq = PART_COUNTER.fetch_add(1, Ordering::Relaxed);
        let rand = random_u64();
        let part_path = dir.join(format!(".{stem}.{pid}-{seq}-{rand:08x}.part"));
        let mut opts = OpenOptions::new();
        opts.write(true).create_new(true);
        match opts.open(&part_path).await {
            Ok(file) => return Ok((file, part_path)),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        }
    }

    Err(io::Error::new(
        io::ErrorKind::AlreadyExists,
        "failed to allocate unique partial download file",
    ))
}

async fn stream_to_file<F>(
    http: &reqwest::Client,
    url: &str,
    label: &str,
    final_path: &Path,
    overwrite: bool,
    on_progress: &mut F,
) -> Result<()>
where
    F: FnMut(&str, u64, Option<u64>),
{
    if !overwrite && final_path.exists() {
        return Err(Error::AlreadyExists(final_path.to_path_buf()));
    }

    let mut resp = http
        .get(url)
        .send()
        .await
        .map_err(map_download_reqwest_error)?
        .error_for_status()?;
    let total = resp.content_length();

    let (file, part_path) = create_part_file(final_path).await?;
    let mut guard = PartFileGuard::new(part_path.clone());
    let mut writer = BufWriter::with_capacity(DOWNLOAD_BUFFER_BYTES, file);
    let mut downloaded: u64 = 0;

    while let Some(chunk) = resp.chunk().await.map_err(map_download_reqwest_error)? {
        writer.write_all(&chunk).await?;
        downloaded += chunk.len() as u64;
        on_progress(label, downloaded, total);
    }

    if let Some(expected) = total
        && downloaded != expected
    {
        return Err(Error::Io(io::Error::new(
            io::ErrorKind::UnexpectedEof,
            format!("incomplete download for {label}: got {downloaded} of {expected} bytes"),
        )));
    }

    writer.flush().await?;
    let file = writer.into_inner();
    file.sync_data().await?;
    drop(file);

    if !overwrite && final_path.exists() {
        return Err(Error::AlreadyExists(final_path.to_path_buf()));
    }

    tokio::fs::rename(&part_path, final_path).await?;
    guard.disarm();
    Ok(())
}

fn map_download_reqwest_error(err: reqwest::Error) -> Error {
    if err.is_timeout() {
        Error::Timeout("apk download")
    } else {
        Error::Http(err)
    }
}

pub(crate) fn validate_package(package: &str) -> Result<()> {
    if package.is_empty()
        || package.starts_with('.')
        || package.ends_with('.')
        || package.contains("..")
        || !package
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
    {
        return Err(Error::InvalidPackage(package.to_string()));
    }
    Ok(())
}

fn validate_filename(name: &str) -> Result<()> {
    if name.is_empty()
        || name.contains('/')
        || name.contains('\\')
        || name.contains('\0')
        || name.contains("..")
    {
        return Err(Error::Gpapi(format!(
            "unsafe download filename returned by Google Play: {name:?}"
        )));
    }
    let mut components = Path::new(name).components();
    match (components.next(), components.next()) {
        (Some(Component::Normal(_)), None) => Ok(()),
        _ => Err(Error::Gpapi(format!(
            "unsafe download filename returned by Google Play: {name:?}"
        ))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::sync::atomic::AtomicUsize;
    use tokio::io::AsyncReadExt;
    use tokio::net::TcpListener;

    struct TempDirGuard(PathBuf);

    impl TempDirGuard {
        fn new(label: &str) -> Self {
            let path = std::env::temp_dir().join(format!(
                "miko-dl-test-{label}-{}-{:x}",
                std::process::id(),
                random_u64()
            ));
            std::fs::create_dir(&path).unwrap();
            Self(path)
        }

        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TempDirGuard {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    async fn spawn_raw_server(responses: Vec<Vec<u8>>) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            for response in responses {
                let (mut socket, _) = listener.accept().await.unwrap();
                let mut req = [0u8; 1024];
                let _ = socket.read(&mut req).await;
                let _ = socket.write_all(&response).await;
                let _ = socket.shutdown().await;
            }
        });
        format!("http://{addr}")
    }

    fn assert_send_sync<T: Send + Sync + 'static>() {}

    #[test]
    fn public_types_are_send_and_sync() {
        assert_send_sync::<Client>();
        assert_send_sync::<ClientConfig>();
        assert_send_sync::<DownloadOptions>();
        assert_send_sync::<Session>();
        assert_send_sync::<DispenserAuth>();
        assert_send_sync::<crate::Arch>();
    }

    #[test]
    fn validate_package_accepts_valid_and_rejects_unsafe() {
        for good in ["com.example.app", "org.foo_bar.v2", "a.b-c"] {
            validate_package(good).unwrap();
        }
        for bad in [
            "",
            ".",
            "..",
            "../evil",
            "a/b",
            "a\\b",
            "com..app",
            ".hidden",
            "trailing.",
            "has space",
            "bad\0null",
        ] {
            assert!(matches!(
                validate_package(bad),
                Err(Error::InvalidPackage(_))
            ));
        }
    }

    #[test]
    fn validate_filename_rejects_traversal() {
        validate_filename("com.example.split_config.arm64_v8a.apk").unwrap();
        for bad in [
            "",
            ".",
            "..",
            "../evil.apk",
            "sub/a.apk",
            "sub\\a.apk",
            "a..b",
        ] {
            assert!(matches!(validate_filename(bad), Err(Error::Gpapi(_))));
        }
    }

    #[tokio::test]
    async fn stream_to_file_writes_atomically_and_reports_progress() {
        let body = b"hello apk payload bytes";
        let resp =
            format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n", body.len()).into_bytes();
        let mut full = resp;
        full.extend_from_slice(body);

        let base = spawn_raw_server(vec![full]).await;
        let dir = TempDirGuard::new("ok");
        let final_path = dir.path().join("app.apk");
        let client = reqwest::Client::new();

        let mut events = Vec::new();
        stream_to_file(
            &client,
            &format!("{base}/app.apk"),
            "app.apk",
            &final_path,
            false,
            &mut |name, written, total| {
                events.push((name.to_string(), written, total));
            },
        )
        .await
        .unwrap();

        assert_eq!(std::fs::read(&final_path).unwrap(), body);
        assert!(!events.is_empty());
        assert_eq!(
            events.last().unwrap(),
            &(
                "app.apk".to_string(),
                body.len() as u64,
                Some(body.len() as u64)
            )
        );
        // No leftover .part files.
        let entries: Vec<_> = std::fs::read_dir(dir.path())
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(entries.len(), 1);
    }

    #[tokio::test]
    async fn stream_to_file_cleans_up_on_http_500_and_disconnect_and_allows_retry() {
        let ok_body = b"complete-apk";
        let mut ok_resp = format!(
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n",
            ok_body.len()
        )
        .into_bytes();
        ok_resp.extend_from_slice(ok_body);

        let base = spawn_raw_server(vec![
            b"HTTP/1.1 500 Internal Server Error\r\nContent-Length: 0\r\n\r\n".to_vec(),
            // Truncated response: claims 100 bytes, sends only 4 before closing.
            b"HTTP/1.1 200 OK\r\nContent-Length: 100\r\n\r\npart".to_vec(),
            ok_resp,
        ])
        .await;

        let dir = TempDirGuard::new("retry");
        let final_path = dir.path().join("app.apk");
        let client = reqwest::Client::new();
        let url = format!("{base}/app.apk");

        let err = stream_to_file(
            &client,
            &url,
            "app.apk",
            &final_path,
            false,
            &mut |_, _, _| {},
        )
        .await
        .unwrap_err();
        assert!(matches!(err, Error::Http(_)));
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);

        let err = stream_to_file(
            &client,
            &url,
            "app.apk",
            &final_path,
            false,
            &mut |_, _, _| {},
        )
        .await
        .unwrap_err();
        assert!(matches!(err, Error::Http(_) | Error::Io(_)));
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);

        // Immediate retry succeeds cleanly with overwrite = false.
        stream_to_file(
            &client,
            &url,
            "app.apk",
            &final_path,
            false,
            &mut |_, _, _| {},
        )
        .await
        .unwrap();
        assert_eq!(std::fs::read(&final_path).unwrap(), ok_body);
    }

    #[tokio::test]
    async fn stream_to_file_respects_overwrite_flag() {
        let new_body = b"new-apk";
        let mut ok_resp = format!(
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n",
            new_body.len()
        )
        .into_bytes();
        ok_resp.extend_from_slice(new_body);

        let base = spawn_raw_server(vec![ok_resp]).await;
        let dir = TempDirGuard::new("overwrite");
        let final_path = dir.path().join("app.apk");
        std::fs::write(&final_path, b"old-apk").unwrap();

        let client = reqwest::Client::new();
        let url = format!("{base}/app.apk");

        let err = stream_to_file(
            &client,
            &url,
            "app.apk",
            &final_path,
            false,
            &mut |_, _, _| {},
        )
        .await
        .unwrap_err();
        assert!(matches!(err, Error::AlreadyExists(_)));
        assert_eq!(std::fs::read(&final_path).unwrap(), b"old-apk");

        stream_to_file(
            &client,
            &url,
            "app.apk",
            &final_path,
            true,
            &mut |_, _, _| {},
        )
        .await
        .unwrap();
        assert_eq!(std::fs::read(&final_path).unwrap(), new_body);
    }

    #[tokio::test]
    async fn download_files_rolls_back_created_dir_when_split_fails() {
        let base = spawn_raw_server(vec![
            b"HTTP/1.1 200 OK\r\nContent-Length: 3\r\n\r\nabc".to_vec(),
            b"HTTP/1.1 500 Internal Server Error\r\nContent-Length: 0\r\n\r\n".to_vec(),
        ])
        .await;

        let dir = TempDirGuard::new("rollback");
        let client = reqwest::Client::new();
        let files = vec![
            ("com.example.split1.apk".to_string(), format!("{base}/1")),
            ("com.example.apk".to_string(), format!("{base}/2")),
        ];

        let err = download_files(
            &client,
            "com.example",
            dir.path(),
            false,
            &files,
            |_, _, _| {},
        )
        .await
        .unwrap_err();
        assert!(matches!(err, Error::Http(_)));
        assert!(!dir.path().join("com.example").exists());
    }

    #[tokio::test]
    async fn login_public_validates_device_before_calling_dispenser() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let hits = Arc::new(AtomicUsize::new(0));
        let hits_bg = Arc::clone(&hits);
        let server = tokio::spawn(async move {
            if let Ok((_socket, _)) = listener.accept().await {
                hits_bg.fetch_add(1, Ordering::SeqCst);
            }
        });

        let client = Client::from_config(ClientConfig {
            dispenser_url: format!("http://{addr}/api/auth"),
            ..ClientConfig::default()
        })
        .unwrap();

        let err = client
            .login_public(DeviceSource::Builtin("not_a_real_profile"))
            .await
            .unwrap_err();
        assert!(matches!(err, Error::InvalidDevice(_)));
        server.abort();
        assert_eq!(hits.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn download_apk_validates_package_and_dir_before_network() {
        let dir = TempDirGuard::new("preflight");
        let err = download_apk("../evil", DeviceSource::Builtin("px_9a"), dir.path())
            .await
            .unwrap_err();
        assert!(matches!(err, Error::InvalidPackage(_)));

        let missing = dir.path().join("does-not-exist");
        let err = download_apk("com.example.app", DeviceSource::Builtin("px_9a"), &missing)
            .await
            .unwrap_err();
        assert!(matches!(err, Error::DirectoryMissing(_)));
    }
}
