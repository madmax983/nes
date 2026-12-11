//! Workspace gates: the `checks`, `no-std` and `coverage` CI jobs.

use std::path::Path;

use smop::{Result, sh};

use crate::{gha, repo};

/// Bare-metal target for the `no_std` build. ESP32-C3/C6 class; any
/// `no_std` break shows up here first and it ships with upstream rustc.
pub const NO_STD_TARGET: &str = "riscv32imc-unknown-none-elf";

/// fmt check, clippy and tests, in the order the Windows job runs them.
pub fn ci() -> Result<()> {
    fmt(false)?;
    clippy()?;
    test()
}

/// `cargo fmt` of the host workspace: checks, or rewrites with `fix`.
pub fn fmt(fix: bool) -> Result<()> {
    fmt_in(&repo::root(), fix)
}

/// `cargo fmt --all` in the workspace at `dir`.
pub fn fmt_in(dir: &Path, fix: bool) -> Result<()> {
    let args: &[&str] = if fix {
        &["fmt", "--all"]
    } else {
        &["fmt", "--all", "--", "--check"]
    };
    sh::cargo().args(args).dir(dir).echo().run()
}

/// Clippy over every target and feature, warnings denied.
pub fn clippy() -> Result<()> {
    repo::cargo()
        .args([
            "clippy",
            "--workspace",
            "--all-targets",
            "--all-features",
            "--",
            "-D",
            "warnings",
        ])
        .run()
}

/// Every test in the workspace.
pub fn test() -> Result<()> {
    repo::cargo()
        .args(["test", "--workspace", "--all-targets", "--all-features"])
        .run()
}

/// nes-core as a library for a bare-metal target, with and without `tas`.
/// The dev-dependencies are hosted-only, so this is lib-only by design.
pub fn no_std() -> Result<()> {
    sh::cmd("rustup")
        .args(["target", "add", NO_STD_TARGET])
        .echo()
        .run()?;
    for features in [None, Some("tas")] {
        let label = features.map_or_else(|| "default".to_string(), |f| format!("+{f}"));
        gha::group(&format!("nes-core no_std ({label})"), || {
            repo::cargo().args(no_std_args(features)).run()
        })?;
    }
    Ok(())
}

fn no_std_args(features: Option<&str>) -> Vec<&str> {
    let mut args = vec!["build", "-p", "nes-core", "--no-default-features"];
    if let Some(features) = features {
        args.extend(["--features", features]);
    }
    args.extend(["--lib", "--target", NO_STD_TARGET]);
    args
}

/// lcov report of the workspace via cargo-llvm-cov.
///
/// xtask itself is excluded: most of it drives external tools (cargo, gh,
/// QEMU, Verus), and each of its jobs runs end to end in CI on every PR that
/// touches `xtask/`. Its unit tests still run in `cargo xtask test`. See
/// ADR 0015.
pub fn coverage(output: &Path) -> Result<()> {
    repo::cargo()
        .args([
            "llvm-cov",
            "--workspace",
            "--exclude",
            "xtask",
            "--all-features",
            "--all-targets",
            "--lcov",
            "--output-path",
        ])
        .arg(output)
        .run()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn no_std_builds_lib_only_for_bare_metal() {
        assert_eq!(
            no_std_args(None),
            [
                "build",
                "-p",
                "nes-core",
                "--no-default-features",
                "--lib",
                "--target",
                NO_STD_TARGET
            ]
        );
        let tas = no_std_args(Some("tas"));
        assert!(tas.windows(2).any(|w| w == ["--features", "tas"]));
        assert!(tas.contains(&"--lib"));
    }
}
