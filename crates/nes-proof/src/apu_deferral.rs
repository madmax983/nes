//! Batched and deferred APU stepping (ADR 0017): the two facts the closed
//! form in `Apu::step_cycles` rests on.
//!
//! - `advance_divider` (the closed form of `k` clocks of a reload-on-zero
//!   down-counter, used for the pulse, triangle and noise timers) equals
//!   `k` single clocks: the same counter and the same number of reloads,
//!   for every start value, reload value and `k`.
//! - `frame_sequencer_quiet_cycles` never skips a frame-sequencer step:
//!   none of the next `q` cycles' incremented `frame_cycle` is a step of
//!   `Apu::clock_frame_sequencer` in the current mode.
//!
//! The DMC half of the horizon (`DmcChannel::fetch_quiet_cycles`) and the
//! whole-APU equivalence are covered by proptests in `apu.rs`.

use vstd::arithmetic::div_mod::{
    lemma_div_pos_is_pos, lemma_fundamental_div_mod, lemma_fundamental_div_mod_converse,
    lemma_mod_pos_bound,
};
use vstd::prelude::*;

verus! {

/// `clocks` single clocks of the divider: at zero it reloads (and clocks
/// the unit it drives), otherwise it counts down. `(counter, reloads)`.
pub open spec fn divider_clocks(counter: nat, reload: nat, clocks: nat) -> (nat, nat)
    decreases clocks,
{
    if clocks == 0 {
        (counter, 0)
    } else if counter == 0 {
        let rest = divider_clocks(reload, reload, (clocks - 1) as nat);
        (rest.0, rest.1 + 1)
    } else {
        divider_clocks((counter - 1) as nat, reload, (clocks - 1) as nat)
    }
}

/// The closed form `advance_divider` computes.
pub open spec fn divider_closed(counter: nat, reload: nat, clocks: nat) -> (nat, nat) {
    if clocks <= counter {
        ((counter - clocks) as nat, 0)
    } else {
        let rest = (clocks - counter - 1) as nat;
        let period = reload + 1;
        ((reload - rest % period) as nat, 1 + rest / period)
    }
}

pub proof fn lemma_divider_closed_form(counter: nat, reload: nat, clocks: nat)
    ensures divider_clocks(counter, reload, clocks) == divider_closed(counter, reload, clocks),
    decreases clocks,
{
    if clocks == 0 {
    } else if counter > 0 {
        lemma_divider_closed_form((counter - 1) as nat, reload, (clocks - 1) as nat);
    } else {
        lemma_divider_closed_form(reload, reload, (clocks - 1) as nat);
        let k1 = clocks - 1;
        let period = reload + 1;
        if k1 <= reload {
            lemma_fundamental_div_mod_converse(k1, period as int, 0, k1);
        } else {
            let rest2 = k1 - period;
            lemma_fundamental_div_mod(rest2, period as int);
            lemma_mod_pos_bound(rest2, period as int);
            let q2 = rest2 / (period as int);
            let m2 = rest2 % (period as int);
            assert(k1 == (q2 + 1) * period + m2) by (nonlinear_arith)
                requires
                    rest2 == period * q2 + m2,
                    k1 == rest2 + period,
            ;
            lemma_fundamental_div_mod_converse(k1, period as int, q2 + 1, m2);
        }
    }
}

/// `advance_divider` in `apu.rs`, returning `(counter, reloads)`.
pub fn advance_divider(counter: u16, reload: u16, clocks: u64) -> (r: (u16, u64))
    ensures
        (r.0 as nat, r.1 as nat) == divider_clocks(counter as nat, reload as nat, clocks as nat),
{
    proof {
        lemma_divider_closed_form(counter as nat, reload as nat, clocks as nat);
    }
    let current = counter as u64;
    if clocks <= current {
        return ((current - clocks) as u16, 0);
    }
    let rest = clocks - current - 1;
    let period = reload as u64 + 1;
    proof {
        lemma_fundamental_div_mod(rest as int, period as int);
        lemma_mod_pos_bound(rest as int, period as int);
        lemma_div_pos_is_pos(rest as int, period as int);
        let q = rest as int / period as int;
        let m = rest as int % period as int;
        assert(q <= rest) by (nonlinear_arith)
            requires
                rest == period * q + m,
                period >= 1,
                m >= 0,
                q >= 0,
        ;
    }
    let reloads = 1 + rest / period;
    ((reload as u64 - rest % period) as u16, reloads)
}

pub const FRAME_STEP_1: u16 = 7_457;
pub const FRAME_STEP_2: u16 = 14_913;
pub const FRAME_STEP_3: u16 = 22_371;
pub const FRAME_STEP_4_IRQ: u16 = 29_828;
pub const FRAME_STEP_4: u16 = 29_829;
pub const FRAME_STEP_4_END: u16 = 29_830;
pub const FRAME_STEP_5: u16 = 37_281;
pub const FRAME_STEP_5_END: u16 = 37_282;

/// Whether `Apu::clock_frame_sequencer` does anything when the incremented
/// `frame_cycle` is `v`.
pub open spec fn is_step(mode_5: bool, v: int) -> bool {
    v == FRAME_STEP_1 as int || v == FRAME_STEP_2 as int || v == FRAME_STEP_3 as int || if mode_5 {
        v == FRAME_STEP_5 as int || v == FRAME_STEP_5_END as int
    } else {
        FRAME_STEP_4_IRQ as int <= v <= FRAME_STEP_4_END as int
    }
}

/// `Apu::frame_sequencer_quiet_cycles`: the cycles before the next step.
pub fn frame_sequencer_quiet_cycles(frame_cycle: u16, mode_5: bool) -> (q: u64)
    ensures
        forall|v: int| frame_cycle < v <= frame_cycle + q ==> !#[trigger] is_step(mode_5, v),
{
    if !mode_5 && FRAME_STEP_4_IRQ <= frame_cycle && frame_cycle < FRAME_STEP_4_END {
        return 0;
    }
    let next = if frame_cycle < FRAME_STEP_1 {
        FRAME_STEP_1
    } else if frame_cycle < FRAME_STEP_2 {
        FRAME_STEP_2
    } else if frame_cycle < FRAME_STEP_3 {
        FRAME_STEP_3
    } else if !mode_5 && frame_cycle < FRAME_STEP_4_IRQ {
        FRAME_STEP_4_IRQ
    } else if mode_5 && frame_cycle < FRAME_STEP_5 {
        FRAME_STEP_5
    } else if mode_5 && frame_cycle < FRAME_STEP_5_END {
        FRAME_STEP_5_END
    } else {
        return u64::MAX;
    };
    (next - frame_cycle - 1) as u64
}

} // verus!

fn main() {}
