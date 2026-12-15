//! Verus proofs: install a pinned release and verify every proof file.
//!
//! Every `*.rs` in `crates/nes-proof/src` except `lib.rs` is a standalone
//! Verus crate root, so new proofs are picked up without editing this file.
//! A missing Verus is an error: CI must never silently skip proofs.

use std::path::{Path, PathBuf};

use smop::anyhow::{bail, ensure};
use smop::cli::{Args, Subcommand, clap};
use smop::{Context, Result, fs, path, sh};

use crate::{gha, pins, repo};

/// `cargo xtask verus ...`
#[derive(Subcommand, Debug)]
pub enum Command {
    /// Downloads a Verus release for x86-64 Linux and the rustc it needs.
    /// In Actions, exports `VERUS` for later steps.
    Install(InstallArgs),
    /// Verifies every proof file in crates/nes-proof/src.
    Check {
        /// Verus binary. Default: `$VERUS`, `verus` on PATH, then
        /// `~/verus/verus(.exe)`.
        #[arg(long)]
        verus: Option<PathBuf>,
    },
}

/// Arguments of `verus install`.
#[derive(Args, Debug)]
pub struct InstallArgs {
    /// Verus release tag.
    #[arg(long, default_value = pins::VERUS_TAG)]
    tag: String,
    /// Directory to unpack into.
    #[arg(long)]
    dest: PathBuf,
}

/// Runs a `verus` subcommand.
pub fn run(cmd: Command) -> Result<()> {
    match cmd {
        Command::Install(args) => install(&args),
        Command::Check { verus } => check(&resolve(verus)?),
    }
}

fn install(args: &InstallArgs) -> Result<()> {
    fs::create_dir_all(&args.dest)?;
    // `gh` authenticates with GH_TOKEN, so release downloads are not
    // rate-limited like anonymous ones.
    sh::cmd("gh")
        .args([
            "release",
            "download",
            &args.tag,
            "--repo",
            "verus-lang/verus",
        ])
        .args(["--pattern", "*x86-linux.zip", "--clobber", "--dir"])
        .arg(&args.dest)
        .echo()
        .run()?;
    let zip = fs::walk(&args.dest)?
        .into_iter()
        .find(|p| p.to_string_lossy().ends_with("x86-linux.zip"))
        .context("release download produced no *x86-linux.zip")?;
    sh::cmd("unzip")
        .args(["-q", "-o"])
        .arg(&zip)
        .arg("-d")
        .arg(&args.dest)
        .echo()
        .run()?;

    let verus = fs::walk(&args.dest)?
        .into_iter()
        .find(|p| {
            p.file_name().is_some_and(|n| n == "verus") && path::is_executable(p).unwrap_or(false)
        })
        .context("verus binary not found in the release archive")?;

    // Verus is built against one rustc; its rust-toolchain.toml names it.
    let toolchain_file = verus.with_file_name("rust-toolchain.toml");
    let toolchain = if toolchain_file.is_file() {
        toolchain_channel(&fs::read_string(&toolchain_file)?)
    } else {
        let version = sh::cmd(&verus).arg("--version").capture()?;
        toolchain_from_version(&format!("{}{}", version.stdout(), version.stderr()))
    };
    if let Some(toolchain) = toolchain {
        println!("Installing Rust toolchain {toolchain} for Verus");
        sh::cmd("rustup")
            .args(["toolchain", "install", &toolchain, "--profile", "minimal"])
            .echo()
            .run()?;
    }
    sh::cmd(&verus).arg("--version").run()?;
    gha::set_env("VERUS", &verus.to_string_lossy())
}

/// The `channel = "..."` of a rust-toolchain.toml.
fn toolchain_channel(toml: &str) -> Option<String> {
    toml.lines().find_map(|line| {
        let rest = line.trim().strip_prefix("channel")?.trim_start();
        let value = rest.strip_prefix('=')?.trim();
        Some(value.trim_matches('"').to_string()).filter(|v| !v.is_empty())
    })
}

/// A `<x.y.z>-x86_64-unknown-linux-gnu` toolchain named in `verus --version`.
fn toolchain_from_version(text: &str) -> Option<String> {
    const SUFFIX: &str = "-x86_64-unknown-linux-gnu";
    text.split(|c: char| c.is_whitespace() || c == '\'' || c == '"' || c == '`')
        .find(|word| {
            word.strip_suffix(SUFFIX).is_some_and(|ver| {
                let parts: Vec<_> = ver.split('.').collect();
                parts.len() == 3
                    && parts
                        .iter()
                        .all(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()))
            })
        })
        .map(str::to_string)
}

/// Finds the Verus binary: the flag, `$VERUS`, PATH, then `~/verus/`.
fn resolve(flag: Option<PathBuf>) -> Result<PathBuf> {
    let env = std::env::var_os("VERUS").map(PathBuf::from);
    let home = path::home()
        .join("verus")
        .join(if cfg!(windows) { "verus.exe" } else { "verus" });
    let candidates: Vec<PathBuf> = flag
        .into_iter()
        .chain(env)
        .chain([PathBuf::from("verus"), home])
        .collect();
    for candidate in &candidates {
        if let Ok(found) = path::which(candidate) {
            return Ok(found);
        }
        if candidate.is_file() {
            return Ok(candidate.clone());
        }
    }
    bail!(
        "Verus not found (tried {}). Put verus on PATH, set VERUS, pass --verus, \
         or run `cargo xtask verus install --dest <dir>` on Linux.",
        candidates
            .iter()
            .map(|c| c.display().to_string())
            .collect::<Vec<_>>()
            .join(", ")
    )
}

/// The proof files in `dir`: every `*.rs` but `lib.rs`, sorted.
fn proof_files(dir: &Path) -> Result<Vec<PathBuf>> {
    let mut files: Vec<PathBuf> = std::fs::read_dir(dir)
        .with_context(|| format!("reading {}", dir.display()))?
        .filter_map(|entry| entry.ok().map(|e| e.path()))
        .filter(|p| {
            p.extension().is_some_and(|e| e == "rs") && p.file_name().is_some_and(|n| n != "lib.rs")
        })
        .collect();
    files.sort();
    Ok(files)
}

fn check(verus: &Path) -> Result<()> {
    check_dir(verus, &repo::root().join("crates/nes-proof/src"))
}

fn check_dir(verus: &Path, dir: &Path) -> Result<()> {
    let files = proof_files(dir)?;
    ensure!(
        !files.is_empty(),
        "no proof files found in {}",
        dir.display()
    );

    let mut failed = Vec::new();
    for file in &files {
        let name = file
            .file_name()
            .map_or_default(|n| n.to_string_lossy().into_owned());
        let ok = gha::group(&format!("[verus] {name}"), || {
            // `status` lets Verus print its diagnostics into the log;
            // `success` would run it silently.
            Ok::<_, smop::anyhow::Error>(sh::cmd(verus).arg(file).status()?.success())
        })?;
        if !ok {
            gha::error(
                Some(&format!("crates/nes-proof/src/{name}")),
                "Verus verification failed",
            );
            failed.push(name);
        }
    }
    if !failed.is_empty() {
        bail!(
            "Verus failed on {} of {} file(s): {}",
            failed.len(),
            files.len(),
            failed.join(", ")
        );
    }
    println!("All {} Verus proof files verified.", files.len());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_channel_from_toolchain_file() {
        let toml = "[toolchain]\nchannel = \"1.100.1-x86_64-unknown-linux-gnu\"\ncomponents = []\n";
        assert_eq!(
            toolchain_channel(toml).as_deref(),
            Some("1.100.1-x86_64-unknown-linux-gnu")
        );
        assert_eq!(toolchain_channel("[toolchain]\n"), None);
        assert_eq!(toolchain_channel("channel = \"\"\n"), None);
    }

    #[test]
    fn finds_toolchain_in_version_text() {
        let text = "error: toolchain '1.100.1-x86_64-unknown-linux-gnu' is not installed";
        assert_eq!(
            toolchain_from_version(text).as_deref(),
            Some("1.100.1-x86_64-unknown-linux-gnu")
        );
        assert_eq!(
            toolchain_from_version("Verus 0.2026 stable-x86_64-unknown-linux-gnu"),
            None
        );
    }

    #[test]
    fn proof_files_skip_lib_and_non_rust() -> Result<()> {
        let dir = fs::temp_dir()?;
        for name in ["lib.rs", "b_proof.rs", "a_proof.rs", "notes.md"] {
            fs::write_string(dir.path().join(name), "")?;
        }
        let names: Vec<_> = proof_files(dir.path())?
            .iter()
            .filter_map(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()))
            .collect();
        assert_eq!(names, ["a_proof.rs", "b_proof.rs"]);
        Ok(())
    }

    #[test]
    fn repository_has_proof_files() -> Result<()> {
        let files = proof_files(&repo::root().join("crates/nes-proof/src"))?;
        assert_ne!(files, Vec::<PathBuf>::new());
        Ok(())
    }

    /// A stand-in `verus` that fails on any file whose name contains "bad".
    #[cfg(unix)]
    fn fake_verus(dir: &Path) -> Result<PathBuf> {
        let path = dir.join("fake-verus");
        fs::write_string(
            &path,
            "#!/bin/sh\ncase \"$1\" in *bad*) exit 1;; esac\nexit 0\n",
        )?;
        std::fs::set_permissions(&path, std::os::unix::fs::PermissionsExt::from_mode(0o755))?;
        Ok(path)
    }

    #[cfg(unix)]
    #[test]
    fn check_passes_when_every_proof_verifies() -> Result<()> {
        let tools = fs::temp_dir()?;
        let proofs = fs::temp_dir()?;
        for name in ["lib.rs", "a.rs", "b.rs"] {
            fs::write_string(proofs.path().join(name), "")?;
        }
        check_dir(&fake_verus(tools.path())?, proofs.path())
    }

    #[cfg(unix)]
    #[test]
    fn check_names_every_failed_proof() -> Result<()> {
        let tools = fs::temp_dir()?;
        let proofs = fs::temp_dir()?;
        for name in ["good.rs", "bad_one.rs", "bad_two.rs"] {
            fs::write_string(proofs.path().join(name), "")?;
        }
        let err = check_dir(&fake_verus(tools.path())?, proofs.path())
            .map_err(|e| e.to_string())
            .err()
            .unwrap_or_default();
        assert_eq!(
            err,
            "Verus failed on 2 of 3 file(s): bad_one.rs, bad_two.rs"
        );
        Ok(())
    }

    #[test]
    fn check_rejects_an_empty_proof_dir() -> Result<()> {
        let proofs = fs::temp_dir()?;
        assert!(check_dir(Path::new("verus"), proofs.path()).is_err());
        Ok(())
    }

    #[test]
    fn explicit_verus_path_wins() -> Result<()> {
        let dir = fs::temp_dir()?;
        let fake = dir.path().join("my-verus");
        fs::write_string(&fake, "")?;
        assert_eq!(resolve(Some(fake.clone()))?, fake);
        Ok(())
    }
}
