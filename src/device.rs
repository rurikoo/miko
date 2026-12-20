use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};

use crate::arch::Arch;
use crate::properties::{TempFile, patch_platforms, validate_device_properties};

/// Where the device profile comes from
pub enum DeviceSource<'a> {
    /// A profile name compiled into gpapi, e.g. "px_9a"
    Builtin(&'a str),
    /// A device.properties file and the section to use
    File { path: &'a Path, section: &'a str },
}

/// What gpapi needs to build its client
#[derive(Debug)]
pub(crate) struct ResolvedDevice {
    pub(crate) profile: String,
    pub(crate) props_path: Option<PathBuf>,
    pub(crate) _temp: Option<TempFile>,
}

pub(crate) fn resolve_device(source: DeviceSource, arch: Option<Arch>) -> Result<ResolvedDevice> {
    match source {
        DeviceSource::Builtin(name) => {
            if arch.is_some() {
                bail!(
                    "arch can only be applied to a device file, built-in profiles have fixed abis"
                );
            }
            Ok(ResolvedDevice {
                profile: name.to_string(),
                props_path: None,
                _temp: None,
            })
        }
        DeviceSource::File { path, section } => {
            let text = std::fs::read_to_string(path)
                .with_context(|| format!("failed to read device properties {}", path.display()))?;
            validate_device_properties(&text, section)?;

            match arch {
                None => Ok(ResolvedDevice {
                    profile: section.trim().to_lowercase(),
                    props_path: Some(path.to_path_buf()),
                    _temp: None,
                }),
                Some(arch) => {
                    let patched = patch_platforms(&text, section, arch)?;
                    let tmp = TempFile::write_properties(&patched)?;
                    let props_path = tmp.path().to_path_buf();
                    Ok(ResolvedDevice {
                        profile: section.trim().to_lowercase(),
                        props_path: Some(props_path),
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
    use crate::properties::TempFile;
    use std::fs;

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
    fn builtin_without_arch_resolves() {
        let d = resolve_device(DeviceSource::Builtin("px_9a"), None).unwrap();
        assert_eq!(d.profile, "px_9a");
        assert!(d.props_path.is_none());
        assert!(d._temp.is_none());
    }

    #[test]
    fn builtin_with_arch_is_rejected_before_network() {
        let err = resolve_device(DeviceSource::Builtin("px_9a"), Some(Arch::X86_64))
            .unwrap_err()
            .to_string();
        assert!(err.contains("arch can only be applied to a device file"));
    }

    #[test]
    fn file_without_arch_uses_path_directly() {
        let src = write_temp_src(&format!("[dev]\n{VALID_SECTION_BODY}"));
        let d = resolve_device(
            DeviceSource::File {
                path: src.path(),
                section: "dev",
            },
            None,
        )
        .unwrap();
        assert_eq!(d.profile, "dev");
        assert_eq!(d.props_path.as_deref(), Some(src.path()));
        assert!(d._temp.is_none());
    }

    #[test]
    fn file_with_arch_writes_patched_temp_copy_and_drops_cleanly() {
        let src = write_temp_src(&format!("[dev]\n{VALID_SECTION_BODY}"));
        let tmp_path = {
            let d = resolve_device(
                DeviceSource::File {
                    path: src.path(),
                    section: "dev",
                },
                Some(Arch::X86_64),
            )
            .unwrap();

            let tmp = d.props_path.clone().unwrap();
            assert_eq!(d._temp.as_ref().map(TempFile::path), Some(tmp.as_path()));
            let written = fs::read_to_string(&tmp).unwrap();
            assert!(written.contains("Platforms=x86_64,x86"));
            assert!(!written.contains("arm64-v8a"));

            let original = fs::read_to_string(src.path()).unwrap();
            assert!(original.contains("Platforms=arm64-v8a"));
            tmp
        };
        assert!(!tmp_path.exists());
    }

    #[test]
    fn two_patched_copies_get_different_paths() {
        let src = write_temp_src(&format!("[dev]\n{VALID_SECTION_BODY}"));
        let a = resolve_device(
            DeviceSource::File {
                path: src.path(),
                section: "dev",
            },
            Some(Arch::X86_64),
        )
        .unwrap();
        let b = resolve_device(
            DeviceSource::File {
                path: src.path(),
                section: "dev",
            },
            Some(Arch::X86_64),
        )
        .unwrap();
        assert_ne!(a.props_path, b.props_path);
    }
}
