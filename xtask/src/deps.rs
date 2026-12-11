//! apt packages for Linux CI jobs.

use smop::anyhow::ensure;
use smop::cli::{ValueEnum, clap};
use smop::{Result, sh};

/// A named set of apt packages.
#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub enum DepSet {
    /// Desktop crates: ALSA (alsa-sys) and udev (gilrs).
    Desktop,
    /// Runtime libraries of the prebuilt Espressif QEMU binary.
    Qemu,
}

impl DepSet {
    /// The packages in this set.
    pub const fn packages(self) -> &'static [&'static str] {
        match self {
            Self::Desktop => &["pkg-config", "libasound2-dev", "libudev-dev"],
            // The QEMU binary's direct NEEDED entries beyond the base image.
            // Installing only libslirp0 left the loader dead on
            // libSDL2-2.0.so.0 (exit 127) before QEMU ever started.
            Self::Qemu => &["libslirp0", "libsdl2-2.0-0", "libpixman-1-0", "libgcrypt20"],
        }
    }
}

/// `sudo apt-get install` the packages of `set`.
pub fn install(set: DepSet) -> Result<()> {
    ensure!(
        cfg!(target_os = "linux"),
        "install-deps uses apt-get and only runs on Linux"
    );
    sh::cmd("sudo")
        .args(["apt-get", "update", "-qq"])
        .echo()
        .run()?;
    sh::cmd("sudo")
        .args(["apt-get", "install", "-y", "-qq"])
        .args(set.packages())
        .echo()
        .run()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn package_sets_match_the_old_workflows() {
        assert!(DepSet::Desktop.packages().contains(&"libasound2-dev"));
        assert!(DepSet::Desktop.packages().contains(&"libudev-dev"));
        assert_eq!(DepSet::Qemu.packages().len(), 4);
    }
}
