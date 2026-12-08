//! Regression tests for the MCP `load_rom` tool's `rom_path` parameter.
//!
//! This file used to hold an `#[ignore]`d havoc test: `rom_path=/dev/zero` made
//! `load_rom` call `std::fs::read`, which allocated until the OOM killer took
//! the MCP server down. `rom_path` reads are now capped at
//! `nes_core::file_io::MAX_ROM_FILE_BYTES`.

use nes_core::NesCore;
use nes_core::file_io::MAX_ROM_FILE_BYTES;
use nes_mcp::{ToolParams, dispatch_tool};
use std::io::Write;

fn load_rom_path(path: &str) -> Result<(), String> {
    let mut core = NesCore::new();
    let mut params = ToolParams::new();
    params.insert("rom_path".to_owned(), path.to_owned());
    dispatch_tool(&mut core, "load_rom", &params)
        .map(|_| ())
        .map_err(|err| err.to_string())
}

#[cfg(unix)]
#[test]
fn regression_load_rom_from_dev_zero_is_rejected_not_oom() {
    let err = load_rom_path("/dev/zero").expect_err("endless file must be rejected");
    assert!(err.contains("unable to read rom_path '/dev/zero'"), "{err}");
    assert!(err.contains("limit"), "{err}");
}

#[test]
fn regression_load_rom_rejects_file_over_the_size_cap() {
    let path = std::env::temp_dir().join(format!("nes-mcp-oversized-{}.nes", std::process::id()));
    {
        let mut file = std::fs::File::create(&path).expect("create oversized rom");
        let len = usize::try_from(MAX_ROM_FILE_BYTES + 1).expect("cap fits usize");
        file.write_all(&vec![0_u8; len])
            .expect("write oversized rom");
    }
    let result = load_rom_path(&path.to_string_lossy());
    let _ = std::fs::remove_file(&path);
    let err = result.expect_err("oversized rom must be rejected");
    assert!(err.contains("limit"), "{err}");
}

#[test]
fn load_rom_missing_path_reports_read_error() {
    let err = load_rom_path("/definitely/not/a/rom.nes").expect_err("missing file");
    assert!(err.contains("unable to read rom_path"), "{err}");
}
