//! Rolling `edge` pre-release: build and package per target, checksum, and
//! publish. Every push to trunk replaces the release assets.

use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use smop::anyhow::{bail, ensure};
use smop::cli::{Subcommand, clap};
use smop::{Context, Result, fs, hash, sh};

use crate::{gha, pgo, repo};

/// Shipped binaries. `run_macro` and the nes-ai / test-harness bins are
/// developer tools and stay out of the release.
pub const BINS: [&str; 4] = ["nes-desktop", "nes-tui", "nes-mcp", "nes-relay"];
/// Checksum file published next to the archives.
pub const SUMS_FILE: &str = "SHA256SUMS.txt";
/// Prefix of every release archive.
const ASSET_PREFIX: &str = "nes-edge-";
const RELEASE_TAG: &str = "edge";

/// `cargo xtask edge ...`
#[derive(Subcommand, Debug)]
pub enum Command {
    /// PGO build, package, smoke test and (macOS) architecture check for one
    /// target. Writes the archive to `dist/` and sets the `asset` output.
    Build {
        /// Target triple.
        #[arg(long)]
        target: String,
    },
    /// Writes and verifies SHA256SUMS.txt for the archives in a directory.
    Checksums {
        /// Directory holding the archives.
        #[arg(long, default_value = "dist")]
        dir: PathBuf,
        /// Number of archives that must be present.
        #[arg(long, default_value_t = 4)]
        expect: usize,
    },
    /// Moves the `edge` tag to this commit and replaces the release assets.
    /// Only runs for trunk in GitHub Actions.
    Publish {
        /// Directory holding the archives and SHA256SUMS.txt.
        #[arg(long, default_value = "dist")]
        dir: PathBuf,
    },
}

/// Runs an `edge` subcommand.
pub fn run(cmd: Command) -> Result<()> {
    match cmd {
        Command::Build { target } => build(&target),
        Command::Checksums { dir, expect } => checksums(&dir, expect),
        Command::Publish { dir } => publish(&dir),
    }
}

/// Archive format for a target: zip on Windows, tar.gz elsewhere.
fn archive_ext(target: &str) -> &'static str {
    if target.contains("windows") {
        "zip"
    } else {
        "tar.gz"
    }
}

fn build_cargo_args() -> Vec<String> {
    let mut args: Vec<String> = ["--locked"].map(String::from).to_vec();
    for bin in BINS {
        args.extend(["-p".to_string(), bin.to_string()]);
    }
    args.extend(["--features", "nes-desktop/mcp-host"].map(String::from));
    for bin in BINS {
        args.extend(["--bin".to_string(), bin.to_string()]);
    }
    args
}

fn build(target: &str) -> Result<()> {
    let root = repo::root();
    let host = repo::host_triple()?;
    let mac = target.contains("apple-darwin");
    let mut env = Vec::new();
    if mac && std::env::var_os("MACOSX_DEPLOYMENT_TARGET").is_none() {
        env.push(("MACOSX_DEPLOYMENT_TARGET", "11.0"));
    }
    if target == "x86_64-apple-darwin" && host.starts_with("aarch64-apple") {
        // The x86_64 PGO trainer is cross-built and has to run here to
        // record its profile. Best effort: it may already be installed.
        let _ = sh::cmd("softwareupdate")
            .args(["--install-rosetta", "--agree-to-license"])
            .echo()
            .success();
    }

    pgo::build(Some(target), &build_cargo_args(), false, &env)?;

    let name = format!("{ASSET_PREFIX}{target}");
    let dist = root.join("dist");
    let stage = dist.join(&name);
    gha::group("Package", || stage_files(&root, target, &stage))?;
    let asset = format!("{name}.{}", archive_ext(target));
    fs::remove_if_exists(dist.join(&asset))?;
    if target.contains("windows") {
        sh::cmd("7z")
            .args(["a", "-tzip", &asset, &name])
            .dir(&dist)
            .quiet()
            .echo()
            .run()?;
    } else {
        sh::cmd("tar")
            .args(["-czf", &asset, &name])
            .dir(&dist)
            .echo()
            .run()?;
    }
    println!(
        "{asset}: {} bytes",
        std::fs::metadata(dist.join(&asset)).map_or(0, |m| m.len())
    );
    gha::set_output("asset", &asset)?;

    if target == host {
        smoke_test(&stage, target)?;
    } else {
        println!("Smoke test skipped: {target} is cross-built on {host}");
    }
    if mac {
        verify_arch(&stage.join("nes-desktop"), target)?;
    }
    Ok(())
}

fn stage_files(root: &Path, target: &str, stage: &Path) -> Result<()> {
    fs::remove_if_exists(stage)?;
    fs::create_dir_all(stage)?;
    let ext = repo::exe_suffix(target);
    let release = root.join("target").join(target).join("release");
    for bin in BINS {
        let file = format!("{bin}{ext}");
        fs::copy(release.join(&file), stage.join(&file))?;
    }
    for file in ["README.md", "nes.example.toml"] {
        fs::copy(root.join(file), stage.join(file))?;
    }
    fs::copy_dir(root.join("config"), stage.join("config"))?;
    fs::write_string(stage.join("COMMIT"), format!("{}\n", commit_sha()?))
}

fn commit_sha() -> Result<String> {
    if let Ok(sha) = std::env::var("GITHUB_SHA") {
        return Ok(sha);
    }
    sh::cmd("git")
        .args(["rev-parse", "HEAD"])
        .dir(repo::root())
        .quiet()
        .output()
}

fn smoke_test(stage: &Path, target: &str) -> Result<()> {
    let relay = stage.join(format!("nes-relay{}", repo::exe_suffix(target)));
    let out = sh::cmd(&relay).arg("--help").stderr_to_stdout().capture()?;
    println!("{}", out.stdout());
    ensure!(
        out.stdout().contains("Usage: nes-relay"),
        "smoke test: `{} --help` printed no usage line",
        relay.display()
    );
    Ok(())
}

/// The `lipo -archs` name of a target's CPU.
fn lipo_arch(target: &str) -> &str {
    match target.split('-').next() {
        Some("aarch64") => "arm64",
        Some(arch) => arch,
        None => target,
    }
}

fn verify_arch(binary: &Path, target: &str) -> Result<()> {
    sh::cmd("file").arg(binary).run()?;
    let archs = sh::cmd("lipo").arg("-archs").arg(binary).output()?;
    let want = lipo_arch(target);
    ensure!(
        archs.split_whitespace().any(|a| a == want),
        "{} is {archs}, expected {want}",
        binary.display()
    );
    Ok(())
}

/// The release archives in `dir`, sorted by name.
fn archives(dir: &Path) -> Result<Vec<String>> {
    let mut names: Vec<String> = std::fs::read_dir(dir)
        .with_context(|| format!("reading {}", dir.display()))?
        .filter_map(std::result::Result::ok)
        .filter(|e| e.path().is_file())
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| n.starts_with(ASSET_PREFIX))
        .collect();
    names.sort();
    Ok(names)
}

/// `sha256sum` format: `<hex>  <name>` per line.
fn sums_text(entries: &[(String, String)]) -> String {
    entries
        .iter()
        .fold(String::new(), |mut text, (digest, name)| {
            let _ = writeln!(text, "{digest}  {name}");
            text
        })
}

/// Parses `sha256sum` output back into `(digest, name)` pairs.
fn parse_sums(text: &str) -> Result<Vec<(String, String)>> {
    text.lines()
        .filter(|l| !l.trim().is_empty())
        .map(|line| {
            let (digest, name) = line
                .split_once("  ")
                .with_context(|| format!("bad checksum line: {line:?}"))?;
            ensure!(
                digest.len() == 64 && digest.bytes().all(|b| b.is_ascii_hexdigit()),
                "bad digest in {line:?}"
            );
            Ok((digest.to_string(), name.to_string()))
        })
        .collect()
}

fn checksums(dir: &Path, expect: usize) -> Result<()> {
    let names = archives(dir)?;
    ensure!(
        names.len() == expect,
        "expected {expect} archives in {}, found {}: {names:?}",
        dir.display(),
        names.len()
    );
    let entries = names
        .into_iter()
        .map(|name| Ok((hash::sha256_file(dir.join(&name))?, name)))
        .collect::<Result<Vec<_>>>()?;
    let text = sums_text(&entries);
    let sums = dir.join(SUMS_FILE);
    fs::write_string(&sums, &text)?;
    print!("{text}");

    // Read back and verify, like `sha256sum -c`.
    for (digest, name) in parse_sums(&fs::read_string(&sums)?)? {
        hash::verify_sha256_file(dir.join(&name), &digest)?;
        println!("{name}: OK");
    }
    Ok(())
}

/// `YYYY-MM-DDTHH:MMZ` for a Unix time (UTC).
fn utc_minute(unix_secs: u64) -> String {
    let days = unix_secs / 86_400;
    let rem = unix_secs % 86_400;
    let (y, m, d) = civil_from_days(days);
    format!(
        "{y:04}-{m:02}-{d:02}T{:02}:{:02}Z",
        rem / 3600,
        (rem % 3600) / 60
    )
}

/// Days since 1970-01-01 to a proleptic Gregorian date (Howard Hinnant's
/// `civil_from_days`, for non-negative day counts).
const fn civil_from_days(days: u64) -> (u64, u64, u64) {
    let z = days + 719_468;
    let era = z / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + if m <= 2 { 1 } else { 0 };
    (y, m, d)
}

fn release_notes(sha: &str, now_unix: u64) -> String {
    format!(
        "Rolling build of `trunk` at {sha} ({}).\n\n\
         Unsigned development binaries, rebuilt on every push to trunk. macOS builds \
         are not notarized: run `xattr -d com.apple.quarantine <binary>` after \
         extracting. Verify downloads against `{SUMS_FILE}`.",
        utc_minute(now_unix)
    )
}

/// Assets on the release that this run did not build.
fn stale_assets<'a>(published: &'a [String], built: &[String]) -> Vec<&'a str> {
    published
        .iter()
        .filter(|a| !built.contains(a))
        .map(String::as_str)
        .collect()
}

fn publish(dir: &Path) -> Result<()> {
    let on_trunk = std::env::var("GITHUB_REF").is_ok_and(|r| r == "refs/heads/trunk");
    let is_pr = std::env::var("GITHUB_EVENT_NAME").is_ok_and(|e| e == "pull_request");
    if !gha::in_actions() || !on_trunk || is_pr {
        bail!("edge publish only runs in GitHub Actions for trunk (not pull requests)");
    }
    let sha = std::env::var("GITHUB_SHA").context("GITHUB_SHA is not set")?;
    let short = sha.get(..7).unwrap_or(&sha);
    let root = repo::root();

    sh::cmd("git")
        .args(["tag", "-f", RELEASE_TAG, &sha])
        .dir(&root)
        .echo()
        .run()?;
    sh::cmd("git")
        .args(["push", "-f", "origin"])
        .arg(format!("refs/tags/{RELEASE_TAG}"))
        .dir(&root)
        .echo()
        .run()?;

    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let notes = release_notes(&sha, now);
    let title = format!("Edge ({short})");
    let exists = sh::cmd("gh")
        .args(["release", "view", RELEASE_TAG])
        .quiet()
        .success()?;
    let verb = if exists { "edit" } else { "create" };
    let mut cmd = sh::cmd("gh")
        .args(["release", verb, RELEASE_TAG, "--prerelease"])
        .args(["--title", &title, "--notes", &notes]);
    if !exists {
        cmd = cmd.arg("--verify-tag");
    }
    cmd.echo().run()?;

    let mut built = archives(dir)?;
    built.push(SUMS_FILE.to_string());
    sh::cmd("gh")
        .args(["release", "upload", RELEASE_TAG, "--clobber"])
        .args(built.iter().map(|n| dir.join(n)))
        .echo()
        .run()?;

    // Drop assets left over from older layouts so the release only carries
    // what this run built.
    let published = sh::cmd("gh")
        .args([
            "release",
            "view",
            RELEASE_TAG,
            "--json",
            "assets",
            "--jq",
            ".assets[].name",
        ])
        .output_lines()?;
    for asset in stale_assets(&published, &built) {
        println!("Removing stale asset {asset}");
        sh::cmd("gh")
            .args(["release", "delete-asset", RELEASE_TAG, asset, "--yes"])
            .echo()
            .run()?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cargo_args_cover_every_shipped_bin() {
        let args = build_cargo_args();
        assert_eq!(args[0], "--locked");
        for bin in BINS {
            assert!(args.windows(2).any(|w| w == ["-p", bin]), "{bin}");
            assert!(args.windows(2).any(|w| w == ["--bin", bin]), "{bin}");
        }
        assert!(
            args.windows(2)
                .any(|w| w == ["--features", "nes-desktop/mcp-host"])
        );
    }

    #[test]
    fn archive_format_per_target() {
        assert_eq!(archive_ext("x86_64-pc-windows-msvc"), "zip");
        assert_eq!(archive_ext("x86_64-unknown-linux-gnu"), "tar.gz");
        assert_eq!(archive_ext("aarch64-apple-darwin"), "tar.gz");
    }

    #[test]
    fn lipo_arch_names() {
        assert_eq!(lipo_arch("aarch64-apple-darwin"), "arm64");
        assert_eq!(lipo_arch("x86_64-apple-darwin"), "x86_64");
    }

    #[test]
    fn checksums_round_trip_and_detect_count() -> Result<()> {
        let dir = fs::temp_dir()?;
        fs::write_string(dir.path().join("nes-edge-a.tar.gz"), "a")?;
        fs::write_string(dir.path().join("nes-edge-b.zip"), "b")?;
        fs::write_string(dir.path().join("unrelated.txt"), "c")?;
        assert!(checksums(dir.path(), 3).is_err());
        checksums(dir.path(), 2)?;
        let sums = parse_sums(&fs::read_string(dir.path().join(SUMS_FILE))?)?;
        assert_eq!(
            sums,
            [
                (hash::sha256(b"a"), "nes-edge-a.tar.gz".to_string()),
                (hash::sha256(b"b"), "nes-edge-b.zip".to_string()),
            ]
        );
        // The sums file itself is not an archive, so a rerun still finds 2.
        checksums(dir.path(), 2)
    }

    #[test]
    fn sums_text_matches_sha256sum_format() {
        let line = sums_text(&[("ab".repeat(32), "x.zip".into())]);
        assert_eq!(line, format!("{}  x.zip\n", "ab".repeat(32)));
        assert!(parse_sums("nothex  x\n").is_err());
        assert!(parse_sums("no-separator\n").is_err());
    }

    #[test]
    fn utc_formatting() {
        assert_eq!(utc_minute(0), "1970-01-01T00:00Z");
        // 2000-02-29 12:34:56 UTC (leap day).
        assert_eq!(utc_minute(951_827_696), "2000-02-29T12:34Z");
        // 2026-12-11 16:50:06 UTC.
        assert_eq!(utc_minute(1_797_007_806), "2026-12-11T16:50Z");
    }

    #[test]
    fn release_notes_name_commit_and_checksums() {
        let notes = release_notes("abc123", 0);
        assert!(notes.starts_with("Rolling build of `trunk` at abc123 (1970-01-01T00:00Z)."));
        assert!(notes.contains(SUMS_FILE));
    }

    #[test]
    fn stale_assets_are_the_unbuilt_ones() {
        let published = vec!["old.zip".to_string(), "nes-edge-a.zip".to_string()];
        let built = vec!["nes-edge-a.zip".to_string(), SUMS_FILE.to_string()];
        assert_eq!(stale_assets(&published, &built), ["old.zip"]);
    }

    #[cfg(unix)]
    fn executable(path: &Path, script: &str) -> Result<()> {
        fs::write_string(path, script)?;
        std::fs::set_permissions(path, std::os::unix::fs::PermissionsExt::from_mode(0o755))?;
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn smoke_test_needs_the_usage_line() -> Result<()> {
        let stage = fs::temp_dir()?;
        let relay = stage.path().join("nes-relay");
        executable(
            &relay,
            "#!/bin/sh\necho 'Usage: nes-relay [--bind <addr>]'\n",
        )?;
        smoke_test(stage.path(), "x86_64-unknown-linux-gnu")?;
        executable(&relay, "#!/bin/sh\necho 'something else'\n")?;
        assert!(smoke_test(stage.path(), "x86_64-unknown-linux-gnu").is_err());
        Ok(())
    }

    #[test]
    fn stage_files_lays_out_the_release() -> Result<()> {
        let root = fs::temp_dir()?;
        let root = root.path();
        let target = "x86_64-pc-windows-msvc";
        let release = root.join("target").join(target).join("release");
        fs::create_dir_all(&release)?;
        for bin in BINS {
            fs::write_string(release.join(format!("{bin}.exe")), bin)?;
        }
        fs::write_string(root.join("README.md"), "readme")?;
        fs::write_string(root.join("nes.example.toml"), "toml")?;
        fs::create_dir_all(root.join("config/ai"))?;
        fs::write_string(root.join("config/ai/x.toml"), "x")?;

        let stage = root.join("dist/nes-edge-x");
        fs::create_dir_all(&stage)?;
        fs::write_string(stage.join("stale.txt"), "old")?;
        stage_files(root, target, &stage)?;

        for bin in BINS {
            assert_eq!(fs::read_string(stage.join(format!("{bin}.exe")))?, bin);
        }
        assert!(stage.join("README.md").is_file());
        assert!(stage.join("nes.example.toml").is_file());
        assert!(stage.join("config/ai/x.toml").is_file());
        assert!(!stage.join("stale.txt").exists());
        let commit = fs::read_string(stage.join("COMMIT"))?;
        assert!(commit.trim().len() >= 40, "{commit:?}");
        Ok(())
    }

    #[test]
    fn stage_files_fails_on_a_missing_binary() -> Result<()> {
        let root = fs::temp_dir()?;
        let stage = root.path().join("stage");
        assert!(stage_files(root.path(), "x86_64-unknown-linux-gnu", &stage).is_err());
        Ok(())
    }

    #[test]
    fn publish_refuses_outside_actions() {
        if !gha::in_actions() {
            assert!(publish(Path::new("dist")).is_err());
        }
    }
}
