//! Profile-guided release build. See docs/adr/0007-callgrind-dhat-pgo.md.
//!
//! 1. Builds nes-core's `profile_frames` example with LLVM instrumentation
//!    and runs it on the in-repo homebrew and sprite-stress ROMs.
//! 2. Merges the raw profiles with the toolchain's llvm-profdata.
//! 3. Runs `cargo build --release <args>` with `-Cprofile-use`, so every
//!    binary that links nes-core gets the profile-optimized emulator core.
//!
//! LLVM matches profile records to functions by mangled symbol name, and the
//! symbol hash of every crate depends on Cargo's feature unification and on
//! `--target`. So both builds use the exact same cargo arguments (plus the
//! trainer example); otherwise the profile silently matches nothing. With
//! `--target` the trainer is built for that target and must run on this
//! machine (the macOS `x86_64` build runs it under Rosetta 2).
//!
//! Needs the llvm-tools rustup component.

use std::path::{Path, PathBuf};

use smop::anyhow::{bail, ensure};
use smop::cli::{Args as ClapArgs, clap};
use smop::{Context, Result, fs, sh};

use crate::{gha, repo};

/// Frames per training run.
const TRAIN_FRAMES: &str = "1200";
/// ROM of the second training run (the first uses the trainer's default).
const STRESS_ROM: &str = "roms/homebrew/sprite_stress.nes";

/// Arguments of `pgo-build`.
#[derive(ClapArgs, Debug)]
pub struct Args {
    /// Target triple for both builds.
    #[arg(long)]
    pub target: Option<String>,
    /// Keep the raw profiles and the instrumented target dir.
    #[arg(long)]
    pub keep_profile: bool,
    /// Arguments for `cargo build --release`, after `--`.
    #[arg(last = true)]
    #[allow(clippy::struct_field_names)] // `cargo xtask pgo-build -- <cargo args>`
    pub cargo_args: Vec<String>,
}

/// Runs the PGO build.
pub fn run(args: &Args) -> Result<()> {
    build(
        args.target.as_deref(),
        &args.cargo_args,
        args.keep_profile,
        &[],
    )
}

/// Instrumented build, training, then the optimized build of `cargo_args`.
/// `env` is set on both builds. Fails if PGO changes the trainer's output.
pub fn build(
    target: Option<&str>,
    cargo_args: &[String],
    keep_profile: bool,
    env: &[(&str, &str)],
) -> Result<()> {
    let root = repo::root();
    let profdata = llvm_profdata()?;
    let pgo_dir = root.join("target/pgo");
    let raw_dir = pgo_dir.join("raw");
    let gen_target = pgo_dir.join("gen-target");
    let merged = pgo_dir.join("merged.profdata");
    reset_dir(&raw_dir)?;

    let base = std::env::var("RUSTFLAGS").unwrap_or_default();
    let args = build_args(target, cargo_args);

    gha::group("PGO: instrumented build", || {
        with_env(repo::cargo(), env)
            .arg("build")
            .args(&args)
            .env("RUSTFLAGS", rustflags(&base, "profile-generate", &raw_dir))
            .env("CARGO_TARGET_DIR", &gen_target)
            .run()
    })?;
    // Build scripts are instrumented too and drop profiles while the
    // instrumented build runs; only the trainer's runs matter.
    reset_dir(&raw_dir)?;

    let trainer = trainer_path(&gen_target, target);
    let baseline = gha::group("PGO: training", || fingerprints(&trainer))?;
    sh::cmd(&profdata)
        .arg("merge")
        .arg("-o")
        .arg(&merged)
        .arg(&raw_dir)
        .echo()
        .run()?;
    println!(
        "PGO: merged profile {} bytes",
        std::fs::metadata(&merged).map_or(0, |m| m.len())
    );

    gha::group("PGO: optimized build", || {
        with_env(repo::cargo(), env)
            .arg("build")
            .args(&args)
            .env("RUSTFLAGS", rustflags(&base, "profile-use", &merged))
            .run()
    })?;

    // PGO must not change behavior: the optimized trainer has to reproduce
    // the instrumented run's output fingerprints exactly.
    let optimized = trainer_path(&root.join("target"), target);
    let checked = gha::group("PGO: checking optimized output matches", || {
        fingerprints(&optimized)
    })?;
    ensure_same_output(&baseline, &checked)?;

    if !keep_profile {
        fs::remove_if_exists(&raw_dir)?;
        fs::remove_if_exists(&gen_target)?;
    }
    Ok(())
}

fn with_env(cmd: sh::CommandBuilder, env: &[(&str, &str)]) -> sh::CommandBuilder {
    env.iter().fold(cmd, |cmd, (k, v)| cmd.env(k, v))
}

fn reset_dir(dir: &Path) -> Result<()> {
    fs::remove_if_exists(dir)?;
    fs::create_dir_all(dir)
}

/// Same arguments for both builds; see the module docs.
fn build_args(target: Option<&str>, cargo_args: &[String]) -> Vec<String> {
    let mut args = vec!["--release".to_string()];
    if let Some(target) = target {
        args.extend(["--target".to_string(), target.to_string()]);
    }
    args.extend(cargo_args.iter().cloned());
    args.extend(["-p", "nes-core", "--example", "profile_frames"].map(String::from));
    args
}

fn rustflags(base: &str, flag: &str, path: &Path) -> String {
    let pgo = format!("-C{flag}={}", path.display());
    if base.trim().is_empty() {
        pgo
    } else {
        format!("{} {pgo}", base.trim())
    }
}

fn trainer_path(target_dir: &Path, target: Option<&str>) -> PathBuf {
    let mut dir = target_dir.to_path_buf();
    if let Some(target) = target {
        dir.push(target);
    }
    repo::exe_path(dir.join("release/examples/profile_frames"))
}

/// Output fingerprints of the two training runs (default ROM, stress ROM).
fn fingerprints(trainer: &Path) -> Result<[String; 2]> {
    let run = |rom: Option<&str>| -> Result<String> {
        let out = sh::cmd(trainer)
            .arg(TRAIN_FRAMES)
            .args(rom)
            .dir(repo::root())
            .echo()
            .output()?;
        eprintln!("{out}");
        parse_fingerprint(&out)
            .with_context(|| format!("no `output <hex>` line from {}", trainer.display()))
    };
    Ok([run(None)?, run(Some(STRESS_ROM))?])
}

/// The hex after `output ` at the end of `profile_frames` lines.
fn parse_fingerprint(out: &str) -> Option<String> {
    let found: Vec<&str> = out
        .lines()
        .filter_map(|line| {
            let (_, hex) = line.trim_end().rsplit_once("output ")?;
            (!hex.is_empty() && hex.bytes().all(|b| b.is_ascii_hexdigit())).then_some(hex)
        })
        .collect();
    (!found.is_empty()).then(|| found.join("\n"))
}

fn ensure_same_output(trained: &[String; 2], optimized: &[String; 2]) -> Result<()> {
    if trained != optimized {
        bail!(
            "PGO build changed emulator output ({}/{} -> {}/{})",
            trained[0],
            trained[1],
            optimized[0],
            optimized[1]
        );
    }
    Ok(())
}

/// The active toolchain's llvm-profdata.
fn llvm_profdata() -> Result<PathBuf> {
    let host = repo::host_triple()?;
    let sysroot = sh::cmd("rustc")
        .args(["--print", "sysroot"])
        .quiet()
        .output()?;
    let path = repo::exe_path(
        Path::new(sysroot.trim())
            .join("lib/rustlib")
            .join(&host)
            .join("bin/llvm-profdata"),
    );
    ensure!(
        path.is_file(),
        "llvm-profdata not found under {}; run: rustup component add llvm-tools",
        sysroot.trim()
    );
    Ok(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn both_builds_share_args_and_include_trainer() {
        let args = build_args(Some("aarch64-apple-darwin"), &["--locked".into()]);
        assert_eq!(
            args,
            [
                "--release",
                "--target",
                "aarch64-apple-darwin",
                "--locked",
                "-p",
                "nes-core",
                "--example",
                "profile_frames"
            ]
        );
        assert_eq!(build_args(None, &[])[0], "--release");
    }

    #[test]
    fn rustflags_append_to_base() {
        let p = Path::new("/t/raw");
        assert_eq!(
            rustflags("", "profile-generate", p),
            "-Cprofile-generate=/t/raw"
        );
        assert_eq!(
            rustflags(" -D warnings ", "profile-use", p),
            "-D warnings -Cprofile-use=/t/raw"
        );
    }

    #[test]
    fn trainer_path_uses_target_subdir() {
        let p = trainer_path(Path::new("target"), Some("x86_64-apple-darwin"));
        assert!(p.ends_with("x86_64-apple-darwin/release/examples/profile_frames"));
        let p = trainer_path(Path::new("target"), None);
        assert!(p.ends_with("target/release/examples/profile_frames"));
    }

    #[test]
    fn fingerprint_parsing() {
        let out = "1200 frames in 1.80 s (1.50 ms/frame), output 9f3a01\n";
        assert_eq!(parse_fingerprint(out).as_deref(), Some("9f3a01"));
        assert_eq!(parse_fingerprint("no fingerprint here\n"), None);
        assert_eq!(parse_fingerprint("output xyz\n"), None);
    }

    #[test]
    fn output_mismatch_is_an_error() {
        let a = ["aa".to_string(), "bb".to_string()];
        let b = ["aa".to_string(), "cc".to_string()];
        assert!(ensure_same_output(&a, &a).is_ok());
        let err = ensure_same_output(&a, &b).map_err(|e| e.to_string());
        assert!(err.is_err_and(|e| e.contains("aa/bb -> aa/cc")));
    }
}
