//! The APU frame sequencer (`Apu::clock_frame_sequencer` and
//! `Apu::step_frame_write`, ADR 0012) stays inside its sequence, and its
//! frame IRQ only rises where `Apu::irq_may_rise_within` says it might.
//!
//! The core skips the mid-instruction IRQ poll split when
//! `irq_may_rise_within(cycles)` is false (ADR 0010), so that predicate must
//! be sound: if it is false, the IRQ flag cannot rise within `cycles` CPU
//! cycles. Proved here for the frame-IRQ half of it, over the sequencer as it
//! runs one CPU cycle at a time, `$4017` writes pending included:
//!
//! - `frame_cycle` stays below the end of the sequence of the current mode
//!   (29,830 in 4-step mode, 37,282 in 5-step mode), so `+ 1` never
//!   overflows and the sequence always wraps;
//! - a pending write's delay stays at most 4;
//! - if `may_rise(s, n)` is false, the flag does not rise in the next `n`
//!   cycles (`n` up to 255, the predicate's `u8` argument).

use vstd::prelude::*;

verus! {

pub const FRAME_STEP_4_IRQ: u16 = 29_828;
pub const FRAME_STEP_4: u16 = 29_829;
pub const FRAME_STEP_4_END: u16 = 29_830;
pub const FRAME_STEP_5: u16 = 37_281;
pub const FRAME_STEP_5_END: u16 = 37_282;
pub const FRAME_WRITE_DELAY_MAX: u8 = 4;

#[derive(Clone, Copy)]
pub struct FrameSeq {
    pub frame_cycle: u16,
    pub mode_5: bool,
    pub irq_inhibit: bool,
    pub irq_pending: bool,
    /// Mode bit of the pending `$4017` write.
    pub write_mode_5: bool,
    /// Cycles until the pending write lands (0: none).
    pub write_delay: u8,
}

pub open spec fn seq_end(mode_5: bool) -> u16 {
    if mode_5 { FRAME_STEP_5_END } else { FRAME_STEP_4_END }
}

pub open spec fn inv(s: FrameSeq) -> bool {
    s.frame_cycle < seq_end(s.mode_5) && s.write_delay <= FRAME_WRITE_DELAY_MAX
}

/// Frame-IRQ half of `Apu::irq_may_rise_within`.
pub open spec fn may_rise(s: FrameSeq, cycles: int) -> bool {
    !s.mode_5 && !s.irq_inhibit && s.frame_cycle + cycles >= FRAME_STEP_4_IRQ
}

/// One CPU cycle of `Apu::step_cpu_cycle`'s sequencer part: advance, the
/// step's effects, then a pending `$4017` write counts down.
pub fn step(s: FrameSeq) -> (r: FrameSeq)
    requires inv(s),
    ensures
        inv(r),
        r.irq_inhibit == s.irq_inhibit,
        // The flag only rises where the predicate allowed it.
        r.irq_pending && !s.irq_pending ==> may_rise(s, 1),
        // A rise ruled out for `n` cycles stays ruled out for `n - 1`.
        forall|n: int| 1 <= n <= 255 && #[trigger] may_rise(s, n) == false
            ==> !may_rise(r, n - 1),
{
    let mut r = s;
    r.frame_cycle = s.frame_cycle + 1;
    if r.mode_5 {
        if r.frame_cycle == FRAME_STEP_5_END {
            r.frame_cycle = 0;
        }
    } else if r.frame_cycle >= FRAME_STEP_4_IRQ {
        if !r.irq_inhibit {
            r.irq_pending = true;
        }
        if r.frame_cycle == FRAME_STEP_4_END {
            r.frame_cycle = 0;
        }
    }
    if r.write_delay > 0 {
        r.write_delay = r.write_delay - 1;
        if r.write_delay == 0 {
            r.mode_5 = r.write_mode_5;
            r.frame_cycle = 0;
        }
    }
    r
}

/// `$4017` write: inhibit acts at once (and acknowledges the flag), the
/// mode change waits 3 or 4 cycles.
pub fn write_4017(s: FrameSeq, mode_5: bool, inhibit: bool, odd_cycle: bool) -> (r: FrameSeq)
    requires inv(s),
    ensures inv(r), r.irq_pending ==> s.irq_pending,
{
    let mut r = s;
    r.irq_inhibit = inhibit;
    if inhibit {
        r.irq_pending = false;
    }
    r.write_mode_5 = mode_5;
    r.write_delay = if odd_cycle { 4 } else { 3 };
    r
}

/// Runs `n` cycles from a state where the predicate rules out a rise for
/// `n` cycles: the flag never goes from clear to set.
pub fn run_cycles(s: FrameSeq, n: u8) -> (r: FrameSeq)
    requires inv(s), !may_rise(s, n as int), !s.irq_pending,
    ensures inv(r), !r.irq_pending,
{
    let mut cur = s;
    let mut left = n;
    while left > 0
        invariant
            inv(cur),
            !cur.irq_pending,
            !may_rise(cur, left as int),
            cur.irq_inhibit == s.irq_inhibit,
        decreases left,
    {
        let next = step(cur);
        assert(!may_rise(cur, left as int));
        cur = next;
        left = left - 1;
    }
    cur
}

} // verus!

fn main() {}
