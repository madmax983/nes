//! Paths and toolchain facts shared by the tasks.

use std::path::{Path, PathBuf};

use smop::{Context, Result, sh};

/// Root of the host workspace (the directory holding `xtask/`).
pub fn root() -> PathBuf {
    let manifest = Path::new(env!("CARGO_MANIFEST_DIR"));
    manifest
        .parent()
        .map_or_else(|| manifest.to_path_buf(), Path::to_path_buf)
}

/// A `cargo` command run from the workspace root, echoed to the log.
pub fn cargo() -> sh::CommandBuilder {
    sh::cargo().dir(root()).echo()
}

/// The host target triple of the active `rustc`.
pub fn host_triple() -> Result<String> {
    let verbose = sh::cmd("rustc").arg("-vV").quiet().output()?;
    parse_host_triple(&verbose).context("`rustc -vV` printed no `host:` line")
}

/// The `host:` value of `rustc -vV` output.
pub fn parse_host_triple(rustc_vv: &str) -> Option<String> {
    rustc_vv
        .lines()
        .find_map(|line| line.strip_prefix("host: "))
        .map(|host| host.trim().to_string())
}

/// `path` with `.exe` appended on Windows targets when only that file exists.
pub fn exe_path(path: PathBuf) -> PathBuf {
    if path.is_file() {
        return path;
    }
    let mut with_ext = path.clone().into_os_string();
    with_ext.push(".exe");
    let with_ext = PathBuf::from(with_ext);
    if with_ext.is_file() { with_ext } else { path }
}

/// The `.exe` suffix for binaries built for `target`.
pub fn exe_suffix(target: &str) -> &'static str {
    if target.contains("windows") {
        ".exe"
    } else {
        ""
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn root_holds_the_workspace_manifest() {
        assert!(root().join("Cargo.toml").is_file());
        assert!(root().join("xtask").is_dir());
    }

    #[test]
    fn host_triple_from_rustc_output() {
        let out = "rustc 1.97.0 (2d8144b78 2026-07-07)\nbinary: rustc\nhost: x86_64-pc-windows-msvc\nrelease: 1.97.0\n";
        assert_eq!(
            parse_host_triple(out).as_deref(),
            Some("x86_64-pc-windows-msvc")
        );
        assert_eq!(parse_host_triple("rustc 1.0\n"), None);
    }

    #[test]
    fn exe_suffix_only_on_windows_targets() {
        assert_eq!(exe_suffix("x86_64-pc-windows-msvc"), ".exe");
        assert_eq!(exe_suffix("aarch64-apple-darwin"), "");
        assert_eq!(exe_suffix("x86_64-unknown-linux-gnu"), "");
    }

    #[test]
    fn exe_path_prefers_existing_file() -> Result<()> {
        let dir = smop::fs::temp_dir()?;
        let plain = dir.path().join("tool");
        assert_eq!(exe_path(plain.clone()), plain);
        smop::fs::write_string(dir.path().join("tool.exe"), "")?;
        assert_eq!(exe_path(plain), dir.path().join("tool.exe"));
        Ok(())
    }
}
