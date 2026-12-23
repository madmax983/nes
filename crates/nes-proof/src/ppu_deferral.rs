//! Deferred PPU stepping, lazy register image and idle-loop skipping
//! (ADR 0018): the facts `NesCore` relies on.
//!
//! - `quiet_dots` (`Ppu::quiet_dots`): a run of that many dots never reaches
//!   the vblank edge, the pre-render line or the frame wrap, from any
//!   position. So the lagging PPU still answers for the NMI latch and the
//!   frame counter.
//! - `predicts_register_page` (`Cpu::next_may_access_registers`): if the
//!   effective address of an indexed access, or its dummy read, is in
//!   `$2000-$5FFF`, the page of the base address says so.
//! - `lemma_idle_rounds`: if one round of a loop brings the CPU back to
//!   the state it started from, so does any number of rounds
//!   (`NesCore::skip_idle_loop`).
//!
//! That the mapper horizons hide no IRQ, that every register access pays the
//! debt first, and the whole-machine equivalence are covered by the tests in
//! `mapper/*.rs` and `nes-core/tests/deferred_stepping.rs`.

use vstd::prelude::*;

verus! {

pub const DOTS_PER_SCANLINE: u16 = 341;
pub const LAST_DOT: u16 = 340;
pub const VBLANK_SCANLINE: u16 = 241;
pub const VBLANK_EDGE_DOT: u16 = 1;
pub const PRE_RENDER_SCANLINE: u16 = 261;

/// Dots since the start of the frame at `(scanline, dot)`.
pub open spec fn position(scanline: int, dot: int) -> int {
    scanline * 341 + dot
}

/// Stepping onto `at` does something the CPU can see without a register
/// access: raises NMI, or runs the pre-render line, which ends in the
/// odd-frame skip and the frame wrap.
pub open spec fn is_visible_event(at: int) -> bool {
    at == position(241, 1) || at >= position(261, 0)
}

/// `Ppu::quiet_dots`, with the MMC2/MMC4 fetch recording off.
pub fn quiet_dots(scanline: u16, dot: u16) -> (quiet: u32)
    requires
        scanline <= PRE_RENDER_SCANLINE,
        dot <= LAST_DOT,
    ensures
        forall|k: int|
            1 <= k <= quiet ==> !#[trigger] is_visible_event(
                position(scanline as int, dot as int) + k,
            ),
{
    let last_line: u16 = if scanline < VBLANK_SCANLINE {
        VBLANK_SCANLINE - 1
    } else if scanline == VBLANK_SCANLINE && dot < VBLANK_EDGE_DOT {
        return 0;
    } else if scanline < PRE_RENDER_SCANLINE {
        PRE_RENDER_SCANLINE - 1
    } else {
        return 0;
    };
    let lines: u32 = (last_line - scanline) as u32;
    let width: u32 = DOTS_PER_SCANLINE as u32;
    assert(width == 341);
    assert(lines * width == lines * 341 && lines * width <= 260 * 341) by (nonlinear_arith)
        requires
            lines <= 260,
            width == 341,
    ;
    lines * width + (LAST_DOT - dot) as u32
}

/// `page` is in the register part of the image, `$2000-$5FFF`.
pub open spec fn is_register_page(page: int) -> bool {
    0x20 <= page <= 0x5F
}

/// The page test of `Cpu::next_may_access_registers`.
pub open spec fn predicts_register_page(base_page: int) -> bool {
    base_page == 0x1F || is_register_page(base_page)
}

/// Neither `base + index` nor the dummy read before the carry is fixed up
/// (same page as `base`) reaches a register unpredicted.
pub proof fn lemma_indexed_access_is_predicted(base: int, index: int)
    requires
        0 <= base <= 0xFFFF,
        0 <= index <= 0xFF,
    ensures
        is_register_page(((base + index) % 0x1_0000) / 0x100) ==> predicts_register_page(
            base / 0x100,
        ),
        is_register_page(base / 0x100) ==> predicts_register_page(base / 0x100),
{
}

/// `rounds` applications of `step`.
pub open spec fn run<S>(step: spec_fn(S) -> S, state: S, rounds: nat) -> S
    decreases rounds,
{
    if rounds == 0 {
        state
    } else {
        run(step, step(state), (rounds - 1) as nat)
    }
}

/// An idle loop as the core sees it: `round` is one pass through the loop
/// (pure instructions only, so a function of the CPU registers). If it gives
/// back the state it started from, skipping any number of passes is exact.
pub proof fn lemma_idle_rounds<S>(round: spec_fn(S) -> S, state: S, rounds: nat)
    requires
        round(state) == state,
    ensures
        run(round, state, rounds) == state,
    decreases rounds,
{
    if rounds > 0 {
        lemma_idle_rounds(round, state, (rounds - 1) as nat);
    }
}

} // verus!

fn main() {}
