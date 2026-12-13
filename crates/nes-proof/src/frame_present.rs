//! `nes-desktop`'s `CompletedFrame` only ever holds a finished frame.
//!
//! In `step_mode = "cpu"` the desktop calls `capture_if_finished` after every
//! instruction and presents the held copy. This file models the counter it
//! watches and proves:
//!
//! - a copy is taken only on a step where the PPU frame counter advanced by
//!   exactly one (the point where `Command::StepFrame` stops), never on a
//!   reset, rewind or state-load jump;
//! - the held frame's tag is always the counter value at a real boundary, so
//!   `present_into` shows it only while the core is still drawing the frame
//!   after it, and falls back to the live framebuffer otherwise.

use vstd::prelude::*;

verus! {

/// Mirrors the fields of `nes_desktop::present::CompletedFrame` that matter
/// for the proof. `boundary_seen` is ghost bookkeeping: the set of counter
/// values at which a +1 step was observed.
pub struct Latch {
    pub seen: u64,
    pub frame: Option<u64>,
    pub boundary_seen: Ghost<Set<u64>>,
}

pub open spec fn latch_inv(l: Latch) -> bool {
    match l.frame {
        Some(n) => l.boundary_seen@.contains(n),
        None => true,
    }
}

pub fn new_latch(counter: u64) -> (l: Latch)
    ensures
        l.seen == counter,
        l.frame.is_none(),
        latch_inv(l),
{
    Latch { seen: counter, frame: None, boundary_seen: Ghost(Set::empty()) }
}

/// Mirrors `capture_if_finished`: returns whether it copied.
pub fn capture(l: &mut Latch, counter: u64) -> (copied: bool)
    requires
        latch_inv(*old(l)),
    ensures
        latch_inv(*final(l)),
        final(l).seen == counter,
        copied <==> (old(l).seen < u64::MAX && counter == old(l).seen + 1),
        copied ==> final(l).frame == Some(counter),
        !copied ==> final(l).frame == old(l).frame,
        old(l).boundary_seen@.subset_of(final(l).boundary_seen@),
{
    let finished = old_seen_plus_one(l.seen) == Some(counter);
    l.seen = counter;
    if finished {
        l.frame = Some(counter);
        l.boundary_seen = Ghost(l.boundary_seen@.insert(counter));
    }
    finished
}

fn old_seen_plus_one(seen: u64) -> (r: Option<u64>)
    ensures
        match r {
            Some(v) => seen < u64::MAX && v == seen + 1,
            None => seen == u64::MAX,
        },
{
    seen.checked_add(1)
}

/// Mirrors `present_into`'s choice: `true` shows the held copy.
pub fn shows_copy(l: &Latch, counter: u64) -> (r: bool)
    requires
        latch_inv(*l),
    ensures
        r ==> l.frame == Some(counter) && l.boundary_seen@.contains(counter),
{
    match l.frame {
        Some(n) => n == counter,
        None => false,
    }
}

} // verus!

fn main() {}
