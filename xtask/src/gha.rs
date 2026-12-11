//! GitHub Actions workflow commands. Outside Actions they print plain text
//! (or nothing), so every task also reads well in a local terminal.

use std::path::Path;

use smop::{Result, fs};

/// Whether this process runs inside a GitHub Actions job.
pub fn in_actions() -> bool {
    std::env::var_os("GITHUB_ACTIONS").is_some_and(|v| v == "true")
}

/// Runs `f` inside a collapsible log group titled `title`.
pub fn group<T>(title: &str, f: impl FnOnce() -> T) -> T {
    if in_actions() {
        println!("::group::{title}");
    } else {
        println!("==> {title}");
    }
    let value = f();
    if in_actions() {
        println!("::endgroup::");
    }
    value
}

/// Emits an error annotation, attached to `file` when given.
pub fn error(file: Option<&str>, message: &str) {
    let line = error_line(in_actions(), file, message);
    eprintln!("{line}");
}

fn error_line(actions: bool, file: Option<&str>, message: &str) -> String {
    match (actions, file) {
        (true, Some(file)) => format!("::error file={file}::{message}"),
        (true, None) => format!("::error::{message}"),
        (false, Some(file)) => format!("error: {file}: {message}"),
        (false, None) => format!("error: {message}"),
    }
}

/// Exports `key=value` to later steps (`$GITHUB_ENV`). No-op locally.
pub fn set_env(key: &str, value: &str) -> Result<()> {
    append_kv("GITHUB_ENV", key, value)
}

/// Sets a step output (`$GITHUB_OUTPUT`). No-op locally.
pub fn set_output(key: &str, value: &str) -> Result<()> {
    append_kv("GITHUB_OUTPUT", key, value)
}

fn append_kv(file_var: &str, key: &str, value: &str) -> Result<()> {
    std::env::var_os(file_var).map_or(Ok(()), |path| write_kv(Path::new(&path), key, value))
}

fn write_kv(path: &Path, key: &str, value: &str) -> Result<()> {
    smop::anyhow::ensure!(
        !value.contains('\n'),
        "{key}: multi-line values are not supported"
    );
    fs::append(path, format!("{key}={value}\n"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn error_annotation_formats() {
        assert_eq!(
            error_line(true, Some("a.rs"), "boom"),
            "::error file=a.rs::boom"
        );
        assert_eq!(error_line(true, None, "boom"), "::error::boom");
        assert_eq!(error_line(false, Some("a.rs"), "boom"), "error: a.rs: boom");
        assert_eq!(error_line(false, None, "boom"), "error: boom");
    }

    #[test]
    fn group_returns_the_closure_value() {
        assert_eq!(group("title", || 42), 42);
    }

    #[test]
    fn kv_file_appends_lines() -> Result<()> {
        let dir = fs::temp_dir()?;
        let file = dir.path().join("env");
        write_kv(&file, "A", "1")?;
        write_kv(&file, "B", "two words")?;
        assert_eq!(fs::read_string(&file)?, "A=1\nB=two words\n");
        assert!(write_kv(&file, "C", "x\ny").is_err());
        Ok(())
    }
}
