use std::path::Path;

use crate::arch::Arch;
use crate::error::{Error, Result};
use crate::properties::{TempFile, patch_platforms, validate_device_properties};

pub(crate) const BUILTIN_PROFILES: &[&str] = &[
    "bravia_vu2",
    "google_kiwi_x86_64",
    "hw_mate20",
    "mi_a1",
    "nk_drx",
    "nothing_p1",
    "op_8_pro",
    "oppo_r17",
    "poco_f1",
    "px_9a",
    "px_9_fold",
    "px_tablet",
    "rm_5i",
    "rm_5_pro",
    "rm_7",
    "rm_note_12_4g",
    "sm_a13_5g",
    "sm_f34_5g",
    "sm_j5_prime",
    "sm_s20_plus",
    "sm_s25u",
    "xm_11a",
    "xp_5_dual",
];

/// Where the device profile comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeviceSource<'a> {
    /// A profile name compiled into `gpapi`, e.g. `"px_9a"`.
    Builtin(&'a str),
    /// A `device.properties` file, the section to use, and an optional ABI override.
    File {
        path: &'a Path,
        section: &'a str,
        arch: Option<Arch>,
    },
}

#[derive(Debug)]
pub(crate) struct ResolvedDevice {
    profile: String,
    props_path: Option<String>,
    _temp: Option<TempFile>,
}

impl ResolvedDevice {
    pub(crate) fn into_gpapi(self, email: &str) -> gpapi::Gpapi {
        match self.props_path.as_deref() {
            Some(path) => {
                gpapi::Gpapi::from_device_properties_file(self.profile.as_str(), email, path)
            }
            None => gpapi::Gpapi::new(self.profile.as_str(), email),
        }
    }
}

pub(crate) fn resolve_device(source: DeviceSource<'_>) -> Result<ResolvedDevice> {
    match source {
        DeviceSource::Builtin(name) => {
            if !BUILTIN_PROFILES.contains(&name) {
                return Err(Error::InvalidDevice(format!(
                    "unknown built-in device profile '{name}'"
                )));
            }
            Ok(ResolvedDevice {
                profile: name.to_string(),
                props_path: None,
                _temp: None,
            })
        }
        DeviceSource::File {
            path,
            section,
            arch,
        } => {
            let path_utf8 = path.to_str().ok_or_else(|| {
                Error::InvalidDevice(format!(
                    "device properties path is not valid UTF-8: {}",
                    path.display()
                ))
            })?;
            let text = std::fs::read_to_string(path).map_err(|e| {
                Error::InvalidDevice(format!(
                    "failed to read device properties {}: {e}",
                    path.display()
                ))
            })?;
            validate_device_properties(&text, section)?;

            // gpapi uses configparser::Ini::new(), which stores section names in lowercase.
            let profile = section.trim().to_lowercase();
            match arch {
                None => Ok(ResolvedDevice {
                    profile,
                    props_path: Some(path_utf8.to_owned()),
                    _temp: None,
                }),
                Some(arch) => {
                    let patched = patch_platforms(&text, section, arch)?;
                    let tmp = TempFile::write_properties(&patched)?;
                    let tmp_utf8 = tmp
                        .path()
                        .to_str()
                        .ok_or_else(|| {
                            Error::InvalidDevice(format!(
                                "temporary properties path is not valid UTF-8: {}",
                                tmp.path().display()
                            ))
                        })?
                        .to_owned();
                    Ok(ResolvedDevice {
                        profile,
                        props_path: Some(tmp_utf8),
                        _temp: Some(tmp),
                    })
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::path::PathBuf;

    const VALID_SECTION_BODY: &str = "\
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
Build.ID=x
";

    fn write_temp_src(contents: &str) -> TempFile {
        TempFile::write_properties(contents).unwrap()
    }

    #[test]
    fn all_builtin_profiles_resolve() {
        for &profile in BUILTIN_PROFILES {
            let d = resolve_device(DeviceSource::Builtin(profile)).unwrap();
            assert_eq!(d.profile, profile);
            assert!(d.props_path.is_none());
            assert!(d._temp.is_none());
        }
    }

    #[test]
    fn unknown_builtin_is_rejected_before_network() {
        let err = resolve_device(DeviceSource::Builtin("not_a_real_device")).unwrap_err();
        assert!(matches!(err, Error::InvalidDevice(_)));
        assert!(err.to_string().contains("unknown built-in device profile"));
    }

    #[test]
    fn file_without_arch_uses_path_directly_and_lowercases_section() {
        let src = write_temp_src(&format!("[Pixel_9a]\n{VALID_SECTION_BODY}"));
        let d = resolve_device(DeviceSource::File {
            path: src.path(),
            section: "Pixel_9a",
            arch: None,
        })
        .unwrap();
        assert_eq!(d.profile, "pixel_9a");
        assert_eq!(d.props_path.as_deref(), src.path().to_str());
        assert!(d._temp.is_none());

        let _ = d.into_gpapi("user@example.com");
    }

    #[test]
    fn file_with_arch_writes_patched_temp_copy_and_drops_cleanly() {
        let src = write_temp_src(&format!("[dev]\n{VALID_SECTION_BODY}"));
        let d = resolve_device(DeviceSource::File {
            path: src.path(),
            section: "dev",
            arch: Some(Arch::X86_64),
        })
        .unwrap();

        let tmp = PathBuf::from(d.props_path.as_deref().unwrap());
        assert_eq!(d._temp.as_ref().map(TempFile::path), Some(tmp.as_path()));
        let written = fs::read_to_string(&tmp).unwrap();
        assert!(written.contains("Platforms=x86_64,x86"));
        assert!(!written.contains("arm64-v8a"));

        let original = fs::read_to_string(src.path()).unwrap();
        assert!(original.contains("Platforms=arm64-v8a"));

        let _ = d.into_gpapi("user@example.com");
        assert!(!tmp.exists());
    }

    #[test]
    fn two_patched_copies_get_different_paths() {
        let src = write_temp_src(&format!("[dev]\n{VALID_SECTION_BODY}"));
        let a = resolve_device(DeviceSource::File {
            path: src.path(),
            section: "dev",
            arch: Some(Arch::X86_64),
        })
        .unwrap();
        let b = resolve_device(DeviceSource::File {
            path: src.path(),
            section: "dev",
            arch: Some(Arch::X86_64),
        })
        .unwrap();
        assert_ne!(a.props_path, b.props_path);
    }

    #[cfg(unix)]
    #[test]
    fn non_utf8_path_is_rejected() {
        use std::ffi::OsStr;
        use std::os::unix::ffi::OsStrExt;

        let raw = Path::new(OsStr::from_bytes(b"/tmp/bad-\xff.properties"));
        let err = resolve_device(DeviceSource::File {
            path: raw,
            section: "default",
            arch: None,
        })
        .unwrap_err();
        assert!(matches!(err, Error::InvalidDevice(_)));
        assert!(err.to_string().contains("UTF-8"));
    }
}
