use nes_core::NesCore;
use nes_mcp::macro_engine::execute_macro_script;
use nes_mcp::{ToolParams, dispatch_tool};
use proptest::prelude::*;

proptest! {
    #![proptest_config(ProptestConfig::with_cases(5000))]
    #[test]
    #[ignore = "havoc target"]
    fn havoc_fuzz_mcp_macro(script in ".*") {
        let mut core = NesCore::new();
        let _ = execute_macro_script(&mut core, &script, None);
    }

    #[test]
    #[ignore = "havoc target"]
    fn havoc_fuzz_mcp_params(
        tool_name in ".*",
        keys in proptest::collection::vec(".*", 0..5),
        values in proptest::collection::vec(".*", 0..5),
    ) {
        let mut core = NesCore::new();
        let mut params = ToolParams::new();
        for (k, v) in keys.into_iter().zip(values.into_iter()) {
            params.insert(k, v);
        }
        let _ = dispatch_tool(&mut core, &tool_name, &params);
    }
}

#[test]
fn regression_macro_wait_u64_max_returns_error() {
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

#[test]
fn regression_run_macro_tool_rejects_over_budget_wait() {
    let mut core = NesCore::new();
    let before = core.ppu_frame_counter();
    let mut params = ToolParams::new();
    params.insert("script".to_owned(), "WAIT 18446744073709551615".to_owned());
    let err = dispatch_tool(&mut core, "run_macro", &params)
        .expect_err("over-budget WAIT must be rejected by the run_macro tool");
    assert!(
        err.to_string().contains("exceeds the macro frame budget"),
        "{err}"
    );
    assert_eq!(core.ppu_frame_counter(), before);
}
