use std::io::Write;
use std::process::{Command, Stdio};

/// Regression: this test used to assert the daemon *crashed* on an
/// 18-exabyte `Content-Length`, so CI stayed green whether the daemon aborted
/// on a capacity overflow or failed cleanly. It now pins the clean failure:
/// a protocol error on stderr and exit code 1, not a signal or abort.
#[test]
fn regression_daemon_rejects_huge_content_length_cleanly() {
    let mut child = Command::new(env!("CARGO_BIN_EXE_nes-mcp"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn nes-mcp daemon");

    let payload = "Content-Length: 18446744073709551615\r\n\r\n";
    {
        let stdin = child.stdin.as_mut().expect("child stdin");
        stdin
            .write_all(payload.as_bytes())
            .expect("write bad payload");
        stdin.flush().expect("flush stdin");
    }
    drop(child.stdin.take());

    let output = child.wait_with_output().expect("wait on daemon");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(
        output.status.code(),
        Some(1),
        "daemon must exit with code 1, not crash; stderr: {stderr}"
    );
    assert!(
        stderr.contains("exceeds maximum allowed size"),
        "daemon must report the size limit; stderr: {stderr}"
    );
}

#[test]
fn regression_macro_wait_u64_max_does_not_hang() {
    use nes_core::NesCore;
    use nes_mcp::macro_engine::execute_macro_script;
    use std::sync::mpsc;
    use std::thread;
    use std::time::Duration;

    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        let mut core = NesCore::new();
        // Regression: WAIT u64::MAX used to step frames forever.
        let result = execute_macro_script(&mut core, "WAIT 18446744073709551615", None);
        let _ = tx.send(result);
    });

    let result = rx
        .recv_timeout(Duration::from_secs(5))
        .expect("WAIT u64::MAX must return promptly instead of hanging");
    let err = result.expect_err("WAIT u64::MAX must be rejected");
    assert!(err.contains("exceeds the macro frame budget"), "{err}");
}
