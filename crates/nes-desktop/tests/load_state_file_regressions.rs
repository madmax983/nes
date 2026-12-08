//! Regression tests for `load_state_file` on hostile paths.
//!
//! This file used to hold an `#[ignore]`d havoc test: `load_state_file` called
//! `std::fs::read`, so pointing it at `/dev/zero` allocated until the process
//! was OOM-killed. Save-state reads are now capped at
//! `nes_core::file_io::MAX_SAVE_STATE_FILE_BYTES`.

use nes_desktop::manual_state::load_state_file;
use std::path::Path;

#[cfg(unix)]
#[test]
fn regression_load_state_from_dev_zero_is_rejected_not_oom() {
    let err =
        load_state_file(Path::new("/dev/zero"), "hash").expect_err("endless file must be rejected");
    assert!(err.contains("failed to read save-state file"), "{err}");
    assert!(err.contains("limit"), "{err}");
}

#[test]
fn load_state_missing_file_reports_read_error() {
    let err = load_state_file(Path::new("/definitely/not/a/state.json"), "hash")
        .expect_err("missing file");
    assert!(err.contains("failed to read save-state file"), "{err}");
}
