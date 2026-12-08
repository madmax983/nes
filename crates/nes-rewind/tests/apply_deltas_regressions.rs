//! Regression tests for `apply_deltas` on malformed input.
//!
//! This file used to be an `#[ignore]`d havoc fuzz target that panicked with
//! a slice-index-out-of-range inside `apply_deltas` whenever a delta run
//! extended past the end of the target array. `apply_deltas` now bounds-checks
//! every run first and returns `DeltaOutOfBounds` without touching the target.

use nes_core::NesCore;
use nes_rewind::delta::{ArrayDelta, apply_deltas, check_deltas};
use nes_rewind::{DeltaOutOfBounds, FrameDelta};
use proptest::prelude::*;
use smallvec::SmallVec;

fn delta(offset: u16, data: &[u8]) -> ArrayDelta {
    ArrayDelta {
        offset,
        data: SmallVec::from_slice(data),
    }
}

#[test]
fn regression_run_past_end_is_rejected_not_panicking() {
    let mut target = vec![0_u8; 4];
    let err = apply_deltas(&mut target, &[delta(3, &[1, 2])]).expect_err("run past end");
    assert_eq!(
        err,
        DeltaOutOfBounds {
            offset: 3,
            len: 2,
            target_len: 4
        }
    );
    assert_eq!(target, vec![0; 4], "target must be untouched on error");
}

#[test]
fn regression_bad_run_after_good_run_leaves_target_untouched() {
    let mut target = vec![0_u8; 8];
    let deltas = [delta(0, &[9, 9]), delta(u16::MAX, &[1])];
    assert!(apply_deltas(&mut target, &deltas).is_err());
    assert_eq!(target, vec![0; 8]);
}

#[test]
fn run_ending_exactly_at_end_is_applied() {
    let mut target = vec![0_u8; 4];
    apply_deltas(&mut target, &[delta(2, &[7, 8])]).expect("fits exactly");
    assert_eq!(target, vec![0, 0, 7, 8]);
}

#[test]
fn empty_run_at_end_is_accepted() {
    let mut target = vec![1_u8; 4];
    apply_deltas(&mut target, &[delta(4, &[])]).expect("empty run at end fits");
    assert_eq!(target, vec![1; 4]);
}

#[test]
fn error_message_names_offset_and_lengths() {
    let err = check_deltas(4, &[delta(3, &[1, 2])]).expect_err("does not fit");
    assert_eq!(
        err.to_string(),
        "delta run at offset 3 with 2 bytes does not fit in a 4-byte array"
    );
}

#[test]
fn regression_frame_delta_with_bad_run_is_rejected_atomically() {
    let core = NesCore::new();
    let before = core.save_state();
    let mut after = before.clone();
    after.cpu.work_ram[0] = 0x42;
    after.ppu.oam[0] = 0x24;

    let mut fd = FrameDelta::compute(&before, &after);
    // A valid OAM change plus a palette run far past the 32-byte palette RAM.
    fd.palette_deltas.push(delta(1000, &[1]));

    let mut target = before.clone();
    let err = fd.apply(&mut target).expect_err("bad palette run");
    assert_eq!(err.offset, 1000);
    assert_eq!(target.cpu.work_ram[0], before.cpu.work_ram[0]);
    assert_eq!(target.ppu.oam[0], before.ppu.oam[0]);
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(2000))]

    /// Former havoc target: random deltas against random arrays. Must never
    /// panic, and must apply exactly when every run fits.
    #[test]
    fn fuzz_apply_deltas_never_panics(
        target in proptest::collection::vec(any::<u8>(), 0..1024),
        deltas_bytes in proptest::collection::vec(any::<u8>(), 0..1024),
    ) {
        let (chunks, _) = deltas_bytes.as_chunks::<5>();
        let deltas: Vec<ArrayDelta> = chunks
            .iter()
            .map(|[lo, hi, data @ ..]| delta(u16::from_le_bytes([*lo, *hi]), data))
            .collect();
        let all_fit = deltas
            .iter()
            .all(|d| usize::from(d.offset) + d.data.len() <= target.len());

        let mut out = target.clone();
        let result = apply_deltas(&mut out, &deltas);
        prop_assert_eq!(result.is_ok(), all_fit);
        if all_fit {
            let mut expected = target;
            for d in &deltas {
                let start = usize::from(d.offset);
                expected[start..start + d.data.len()].copy_from_slice(&d.data);
            }
            prop_assert_eq!(out, expected);
        } else {
            prop_assert_eq!(out, target);
        }
    }
}
