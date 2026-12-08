//! `nes-mcp`'s macro engine never steps more than `MAX_MACRO_FRAMES` frames
//! for one script.
//!
//! `execute_macro_script` calls `reserve_frames(elapsed, frames)` before each
//! `WAIT` and steps only when it returns `Some(total)`, then sets
//! `elapsed = total`. This file proves the check never admits a total past
//! the budget (including on `u64` overflow) and that the running total over
//! any sequence of `WAIT` counts stays within it.

use vstd::prelude::*;

verus! {

pub const MAX_MACRO_FRAMES: u64 = 36_000;

/// Mirrors `nes_mcp::macro_engine::reserve_frames`.
pub fn reserve_frames(elapsed: u64, frames: u64) -> (r: Option<u64>)
    ensures
        match r {
            Some(total) => total == elapsed + frames && total <= MAX_MACRO_FRAMES,
            None => elapsed + frames > MAX_MACRO_FRAMES,
        },
{
    match elapsed.checked_add(frames) {
        Some(total) => if total <= MAX_MACRO_FRAMES { Some(total) } else { None },
        None => None,
    }
}

/// The script loop over a sequence of `WAIT` counts keeps the frames stepped
/// within the budget, and stops at the first count that would exceed it.
pub fn run_waits(waits: &Vec<u64>) -> (elapsed: u64)
    ensures elapsed <= MAX_MACRO_FRAMES
{
    let mut elapsed: u64 = 0;
    let mut i: usize = 0;
    while i < waits.len()
        invariant
            elapsed <= MAX_MACRO_FRAMES,
            i <= waits.len(),
        decreases waits.len() - i,
    {
        match reserve_frames(elapsed, waits[i]) {
            Some(total) => elapsed = total,
            None => return elapsed,
        }
        i = i + 1;
    }
    elapsed
}

} // verus!

fn main() {}
