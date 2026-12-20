use std::collections::HashMap;
use std::collections::hash_map::RandomState;
use std::fs::{File, OpenOptions};
use std::hash::{BuildHasher, Hasher};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use crate::arch::Arch;
use crate::error::{Error, Result};

static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);
const MAX_TEMP_ATTEMPTS: usize = 32;

const REQUIRED_PARSE_KEYS: &[&str] = &["sharedlibraries", "features", "locales", "gl.extensions"];

const REQUIRED_TARGET_KEYS: &[&str] = &[
    "build.device",
    "build.hardware",
    "build.product",
    "build.model",
    "build.version.sdk_int",
];

const INT_KEYS: &[&str] = &[
    "build.version.sdk_int",
    "gsf.version",
    "touchscreen",
    "keyboard",
    "navigation",
    "screenlayout",
    "screen.density",
    "gl.version",
    "screen.width",
    "screen.height",
];

const BOOL_KEYS: &[&str] = &["hashardkeyboard", "hasfivewaynavigation"];

/// RAII temporary file created exclusively (`create_new`) and removed on drop.
#[derive(Debug)]
pub(crate) struct TempFile {
    path: PathBuf,
}

impl TempFile {
    pub(crate) fn write_properties(contents: &str) -> Result<Self> {
        Ok(Self::write_in(
            &std::env::temp_dir(),
            "miko-device",
            "properties",
            contents.as_bytes(),
        )?)
    }

    pub(crate) fn write_in(
        dir: &Path,
        prefix: &str,
        ext: &str,
        contents: &[u8],
    ) -> io::Result<Self> {
        let pid = std::process::id();
        for _ in 0..MAX_TEMP_ATTEMPTS {
            let seq = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
            let rand = random_u64();
            let path = dir.join(format!("{prefix}-{pid}-{seq}-{rand:016x}.{ext}"));
            match Self::create_at(path, contents) {
                Ok(temp) => return Ok(temp),
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(e),
            }
        }
        Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            "failed to allocate unique temporary file name",
        ))
    }

    fn create_at(path: PathBuf, contents: &[u8]) -> io::Result<Self> {
        let mut opts = OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        let mut file: File = opts.open(&path)?;
        // Bind guard before writing so Drop removes the file on partial write failure.
        let temp = Self { path };
        file.write_all(contents)?;
        file.flush()?;
        Ok(temp)
    }

    pub(crate) fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

pub(crate) fn random_u64() -> u64 {
    let mut hasher = RandomState::new().build_hasher();
    hasher.write_u64(TEMP_COUNTER.fetch_add(1, Ordering::Relaxed));
    hasher.finish()
}

fn strip_inline_comment(line: &str) -> &str {
    match line.find(['#', ';']) {
        Some(idx) => line[..idx].trim(),
        None => line,
    }
}

fn parse_section_header(trimmed: &str, line_no: usize) -> Result<String> {
    let Some(end) = trimmed.rfind(']') else {
        return Err(Error::InvalidDevice(format!(
            "unclosed section header at line {line_no}"
        )));
    };
    Ok(trimmed[1..end].trim().to_lowercase())
}

/// Validates INI syntax and the keys `gpapi` unwraps on parse and login.
pub(crate) fn validate_device_properties(text: &str, section: &str) -> Result<()> {
    let mut sections: HashMap<String, HashMap<String, Option<String>>> = HashMap::new();
    let mut current = "default".to_string();
    let mut section_exists = false;

    for (idx, raw_line) in text.lines().enumerate() {
        let line_no = idx + 1;
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with(['#', ';']) {
            continue;
        }
        let trimmed = strip_inline_comment(line);
        if trimmed.is_empty() {
            continue;
        }
        if trimmed.starts_with('[') {
            current = parse_section_header(trimmed, line_no)?;
            sections.entry(current.clone()).or_default();
            section_exists = true;
            continue;
        }

        if !section_exists {
            sections.entry(current.clone()).or_default();
            section_exists = true;
        }

        let map = sections.get_mut(&current).expect("section inserted above");
        if let Some(delim) = trimmed.find(['=', ':']) {
            let key = trimmed[..delim].trim();
            if key.is_empty() {
                return Err(Error::InvalidDevice(format!(
                    "empty property key at line {line_no}"
                )));
            }
            let val = trimmed[delim + 1..].trim().to_string();
            map.insert(key.to_lowercase(), Some(val));
        } else {
            map.insert(trimmed.to_lowercase(), None);
        }
    }

    let target = section.trim().to_lowercase();
    if target.is_empty() {
        return Err(Error::InvalidDevice(
            "device properties section name cannot be empty".to_string(),
        ));
    }
    let Some(target_map) = sections.get(&target) else {
        return Err(Error::InvalidDevice(format!(
            "section [{section}] not found in device properties"
        )));
    };

    // gpapi::Gpapi::from_device_properties_file parses every section in the file.
    for (sec_name, map) in &sections {
        for &key in REQUIRED_PARSE_KEYS {
            if !matches!(map.get(key), Some(Some(_))) {
                return Err(Error::InvalidDevice(format!(
                    "section [{sec_name}] missing required key '{key}'"
                )));
            }
        }
        for &key in INT_KEYS {
            if let Some(Some(val)) = map.get(key)
                && val.parse::<i64>().is_err()
            {
                return Err(Error::InvalidDevice(format!(
                    "section [{sec_name}] key '{key}' is not a valid integer"
                )));
            }
        }
        // configparser::Ini::getbool (called by gpapi) only accepts "true" or "false".
        for &key in BOOL_KEYS {
            if let Some(Some(val)) = map.get(key)
                && !val.eq_ignore_ascii_case("true")
                && !val.eq_ignore_ascii_case("false")
            {
                return Err(Error::InvalidDevice(format!(
                    "section [{sec_name}] key '{key}' must be 'true' or 'false'"
                )));
            }
        }
    }

    for &key in REQUIRED_TARGET_KEYS {
        if !matches!(target_map.get(key), Some(Some(v)) if !v.is_empty()) {
            return Err(Error::InvalidDevice(format!(
                "section [{section}] missing required key '{key}'"
            )));
        }
    }

    Ok(())
}

/// Returns the text with only the target section's Platforms line replaced.
pub(crate) fn patch_platforms(text: &str, section: &str, arch: Arch) -> Result<String> {
    let target = section.trim().to_lowercase();
    if target.is_empty() {
        return Err(Error::InvalidDevice(
            "device properties section name cannot be empty".to_string(),
        ));
    }

    let mut current = "default".to_string();
    let mut found_section = false;
    let mut found_platforms = false;
    let mut out = String::with_capacity(text.len());

    for (idx, line) in text.lines().enumerate() {
        let line_no = idx + 1;
        let trimmed_raw = line.trim();

        if trimmed_raw.is_empty() || trimmed_raw.starts_with(['#', ';']) {
            out.push_str(line);
            out.push('\n');
            continue;
        }

        let trimmed = strip_inline_comment(trimmed_raw);
        if trimmed.starts_with('[') {
            current = parse_section_header(trimmed, line_no)?;
            if current == target {
                found_section = true;
            }
            out.push_str(line);
            out.push('\n');
            continue;
        }

        if current == target {
            found_section = true;
            if let Some(delim) = trimmed.find(['=', ':']) {
                let key = trimmed[..delim].trim();
                if key.eq_ignore_ascii_case("platforms") {
                    out.push_str("Platforms=");
                    out.push_str(arch.platforms());
                    out.push('\n');
                    found_platforms = true;
                    continue;
                }
            }
        }

        out.push_str(line);
        out.push('\n');
    }

    if !found_section {
        return Err(Error::InvalidDevice(format!(
            "section [{section}] not found in device properties"
        )));
    }
    if !found_platforms {
        return Err(Error::InvalidDevice(format!(
            "section [{section}] has no Platforms key to set the arch on"
        )));
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    const MINIMAL_VALID_SECTION: &str = "\
Build.DEVICE=tegu
Build.HARDWARE=tegu
Build.PRODUCT=tegu
Build.MODEL=Pixel 9a
Build.VERSION.SDK_INT=35
SharedLibraries=android.ext.shared
Features=android.hardware.wifi
Locales=en_US
GL.Extensions=GL_OES_EGL_image
Platforms=arm64-v8a
HasHardKeyboard=false
HasFiveWayNavigation=false
Screen.Density=420
";

    #[test]
    fn patch_changes_only_target_section() {
        let text = "[a]\nPlatforms=arm64-v8a\nBuild.ID=1\n[b]\nPlatforms=arm64-v8a\nBuild.ID=2\n";
        let out = patch_platforms(text, "b", Arch::X86_64).unwrap();

        assert!(out.contains("[a]\nPlatforms=arm64-v8a\n"));
        assert!(out.contains("[b]\nPlatforms=x86_64,x86\n"));
        assert!(out.contains("Build.ID=2"));
        assert!(out.contains("Build.ID=1"));
    }

    #[test]
    fn patch_keeps_other_lines_intact() {
        let text = "[dev]\nBuild.ID=abc\nPlatforms=arm64-v8a\nTouchScreen=3\n";
        let out = patch_platforms(text, "dev", Arch::ArmV7a).unwrap();
        assert_eq!(
            out,
            "[dev]\nBuild.ID=abc\nPlatforms=armeabi-v7a,armeabi\nTouchScreen=3\n"
        );
    }

    #[test]
    fn patch_handles_headerless_default_section() {
        let text = "# aurora properties\nPlatforms=arm64-v8a\nBuild.ID=1\n";
        let out = patch_platforms(text, "default", Arch::X86_64).unwrap();
        assert!(out.contains("# aurora properties\n"));
        assert!(out.contains("Platforms=x86_64,x86\n"));
    }

    #[test]
    fn patch_handles_mixed_case_whitespace_colon_and_inline_comments() {
        let text = "\
# Platforms=should-stay-comment
[  Pixel_9a  ] # device header
  platforms : arm64-v8a ; inline
Build.ID = 1
";
        let out = patch_platforms(text, "pixel_9a", Arch::ArmV7a).unwrap();
        assert!(out.contains("# Platforms=should-stay-comment\n"));
        assert!(out.contains("Platforms=armeabi-v7a,armeabi\n"));
        assert!(!out.contains("arm64-v8a"));
    }

    #[test]
    fn patch_errors_when_section_missing() {
        let err = patch_platforms("[a]\nPlatforms=x\n", "nope", Arch::X86_64).unwrap_err();
        assert!(matches!(err, Error::InvalidDevice(_)));
        assert!(err.to_string().contains("section [nope] not found"));
    }

    #[test]
    fn patch_errors_when_no_platforms_line() {
        let err = patch_platforms("[a]\nBuild.ID=1\n", "a", Arch::X86_64).unwrap_err();
        assert!(matches!(err, Error::InvalidDevice(_)));
        assert!(err.to_string().contains("has no Platforms"));
    }

    #[test]
    fn validate_accepts_headerless_default_and_mixed_case() {
        validate_device_properties(MINIMAL_VALID_SECTION, "DEFAULT").unwrap();
        let with_header = format!("[ Pixel_9a ] ; comment\n{MINIMAL_VALID_SECTION}");
        validate_device_properties(&with_header, "pixel_9a").unwrap();
    }

    #[test]
    fn validate_rejects_missing_required_keys() {
        let bad = "[dev]\nBuild.DEVICE=x\nPlatforms=arm64-v8a\n";
        let err = validate_device_properties(bad, "dev").unwrap_err();
        assert!(matches!(err, Error::InvalidDevice(_)));
        assert!(err.to_string().contains("missing required key"));
    }

    #[test]
    fn validate_rejects_bad_int_and_bool() {
        let bad_int = MINIMAL_VALID_SECTION.replace("Screen.Density=420", "Screen.Density=nope");
        assert!(matches!(
            validate_device_properties(&bad_int, "default"),
            Err(Error::InvalidDevice(_))
        ));

        let bad_bool =
            MINIMAL_VALID_SECTION.replace("HasHardKeyboard=false", "HasHardKeyboard=yes");
        assert!(matches!(
            validate_device_properties(&bad_bool, "default"),
            Err(Error::InvalidDevice(_))
        ));
    }

    #[test]
    fn validate_rejects_unclosed_section_header() {
        let bad = format!("[broken\n{MINIMAL_VALID_SECTION}");
        assert!(matches!(
            validate_device_properties(&bad, "broken"),
            Err(Error::InvalidDevice(_))
        ));
    }

    #[test]
    fn temp_file_is_removed_on_drop_and_has_private_mode() {
        let path = {
            let tmp = TempFile::write_properties("hello=world\n").unwrap();
            let p = tmp.path().to_path_buf();
            assert!(p.exists());
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let mode = std::fs::metadata(&p).unwrap().permissions().mode() & 0o777;
                assert_eq!(mode, 0o600);
            }
            p
        };
        assert!(!path.exists());
    }

    #[cfg(unix)]
    #[test]
    fn temp_file_create_at_refuses_symlink() {
        use std::os::unix::fs::symlink;

        let dir = std::env::temp_dir().join(format!(
            "miko-symlink-test-{}-{:x}",
            std::process::id(),
            random_u64()
        ));
        std::fs::create_dir(&dir).unwrap();
        let victim = dir.join("victim.txt");
        std::fs::write(&victim, "original").unwrap();
        let link = dir.join("link.properties");
        symlink(&victim, &link).unwrap();

        let err = TempFile::create_at(link.clone(), b"overwrite").unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::AlreadyExists);
        assert_eq!(std::fs::read_to_string(&victim).unwrap(), "original");

        let _ = std::fs::remove_dir_all(&dir);
    }
}
