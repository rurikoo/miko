use std::fmt;
use std::str::FromStr;

use crate::error::Error;

/// The native ABI to request from Google Play.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Arch {
    X86_64,
    Arm64V8a,
    ArmV7a,
}

impl Arch {
    /// Returns the Android ABI identifier for this architecture.
    pub const fn as_str(self) -> &'static str {
        match self {
            Arch::X86_64 => "x86_64",
            Arch::Arm64V8a => "arm64-v8a",
            Arch::ArmV7a => "armeabi-v7a",
        }
    }

    /// Returns the comma-separated `Platforms` property value for this architecture.
    pub const fn platforms(self) -> &'static str {
        match self {
            Arch::X86_64 => "x86_64,x86",
            Arch::Arm64V8a => "arm64-v8a,armeabi-v7a,armeabi",
            Arch::ArmV7a => "armeabi-v7a,armeabi",
        }
    }
}

impl fmt::Display for Arch {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for Arch {
    type Err = Error;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "x86_64" => Ok(Arch::X86_64),
            "arm64-v8a" => Ok(Arch::Arm64V8a),
            "armeabi-v7a" => Ok(Arch::ArmV7a),
            other => Err(Error::InvalidDevice(format!(
                "unknown architecture '{other}', expected one of: x86_64, arm64-v8a, armeabi-v7a"
            ))),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn arch_platforms_values() {
        assert_eq!(Arch::X86_64.platforms(), "x86_64,x86");
        assert_eq!(Arch::Arm64V8a.platforms(), "arm64-v8a,armeabi-v7a,armeabi");
        assert_eq!(Arch::ArmV7a.platforms(), "armeabi-v7a,armeabi");
    }

    #[test]
    fn arch_display_and_from_str_roundtrip() {
        for arch in [Arch::X86_64, Arch::Arm64V8a, Arch::ArmV7a] {
            let s = arch.to_string();
            assert_eq!(s, arch.as_str());
            assert_eq!(s.parse::<Arch>().unwrap(), arch);
        }
        assert!(matches!(
            "mips64".parse::<Arch>(),
            Err(Error::InvalidDevice(_))
        ));
    }
}
