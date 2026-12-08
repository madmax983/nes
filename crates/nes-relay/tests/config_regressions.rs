//! Regression tests for relay argument parsing.
//!
//! These used to be `#[should_panic]` havoc tests, but the panics came from
//! `.unwrap()` calls in the tests themselves, not from relay code:
//! `parse_args` already returned `Err` for an overflowing `--latency-ms`, and the
//! "DoS" test read an unbounded line with `std` directly instead of going through
//! the relay's bounded reader (covered by `read_line_bounded` unit tests in
//! `src/main.rs`). They now assert the real behavior.

use nes_relay::config::parse_args;
use proptest::prelude::*;

fn args_with_latency(latency: &str) -> Vec<String> {
    vec![
        "--bind".to_owned(),
        "0.0.0.0:9999".to_owned(),
        "--latency-ms".to_owned(),
        latency.to_owned(),
    ]
}

#[test]
fn latency_at_u64_max_is_accepted() {
    let parsed = parse_args(args_with_latency(&u64::MAX.to_string())).expect("u64::MAX parses");
    assert_eq!(parsed.link.latency_ms, u64::MAX);
}

#[test]
fn latency_one_past_u64_max_is_rejected() {
    assert!(parse_args(args_with_latency("18446744073709551616")).is_err());
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(500))]

    /// Any latency too large for `u64` is reported as an error, never a panic.
    #[test]
    fn overflowing_latency_returns_error(latency in "[1-9][0-9]{20,100}") {
        prop_assert!(parse_args(args_with_latency(&latency)).is_err());
    }
}
