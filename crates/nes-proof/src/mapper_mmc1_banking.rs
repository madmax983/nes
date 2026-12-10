//! MMC1 (SxROM) bank selection never leaves the ROM/RAM it indexes, for any
//! register values and any board size the core accepts, and the MMC3 IRQ
//! counter follows blargg's `mmc3_test_2` rules for both revisions.
//!
//! Mirrors `crates/nes-core/src/mapper/mmc1.rs` (`prg_bank_for`,
//! `chr_banks`, `prg_ram_bank_offset`) and `mmc3.rs` (`clock_irq_counter`).
//!
//! 1. **PRG.** `prg_bank_for` is below the 16 KiB bank count, so every byte
//!    offset `bank * 16384 + (addr & 0x3FFF)` is inside PRG ROM
//!    (`lemma_prg_bank_in_rom`). On boards up to 256 KiB, PRG mode 3 maps the
//!    last bank at `$C000` (`lemma_mode3_fixes_last_bank`).
//! 2. **CHR.** Both 4 KiB windows index existing banks (`lemma_chr_in_rom`).
//! 3. **Work RAM.** The 8 KiB window at `$6000` lies inside work RAM
//!    (`lemma_wram_window_in_ram`).
//! 4. **MMC3 IRQ.** With reload value 0 the MMC3B/C IRQ fires on every
//!    clock; the MMC3A ("alternate") one does not when the counter merely
//!    reloads from 0, but does after a `$C001` clear
//!    (`lemma_mmc3_zero_latch`), and both fire when a decrement reaches 0.

use vstd::prelude::*;

verus! {

pub open spec fn prg_inner_count(prg_count: int) -> int {
    if prg_count < 16 { prg_count } else { 16 }
}

/// `Mmc1::prg_bank_for`. `control`, `prg_reg` and `chr0` are 5-bit
/// register values; `low` selects `$8000` over `$C000`.
pub open spec fn prg_bank_for(prg_count: int, control: int, prg_reg: int, chr0: int, low: bool) -> int
    recommends prg_count >= 1,
{
    let inner_count = prg_inner_count(prg_count);
    let outer = if prg_count > 16 { ((chr0 / 16) % 2) * 16 } else { 0 };
    let mode = (control / 4) % 4;
    let selected = prg_reg % 16;
    let inner = if mode <= 1 {
        (selected - selected % 2) + if low { 0int } else { 1int }
    } else if mode == 2 {
        if low { 0 } else { selected }
    } else {
        if low { selected } else { inner_count - 1 }
    };
    (outer + inner % inner_count) % prg_count
}

pub proof fn lemma_prg_bank_in_rom(
    prg_count: int,
    control: int,
    prg_reg: int,
    chr0: int,
    low: bool,
    within: int,
)
    requires
        prg_count >= 2,
        0 <= control < 32,
        0 <= prg_reg < 32,
        0 <= chr0 < 32,
        0 <= within < 16384,
    ensures
        0 <= prg_bank_for(prg_count, control, prg_reg, chr0, low) < prg_count,
        0 <= prg_bank_for(prg_count, control, prg_reg, chr0, low) * 16384 + within
            < prg_count * 16384,
{
    let bank = prg_bank_for(prg_count, control, prg_reg, chr0, low);
    let inner_count = prg_inner_count(prg_count);
    let outer = if prg_count > 16 { ((chr0 / 16) % 2) * 16 } else { 0 };
    let mode = (control / 4) % 4;
    let selected = prg_reg % 16;
    let inner = if mode <= 1 {
        (selected - selected % 2) + if low { 0int } else { 1int }
    } else if mode == 2 {
        if low { 0 } else { selected }
    } else {
        if low { selected } else { inner_count - 1 }
    };
    assert(inner >= 0);
    assert(outer >= 0);
    assert(inner % inner_count >= 0) by (nonlinear_arith)
        requires inner >= 0, inner_count >= 1;
    assert(0 <= bank < prg_count) by (nonlinear_arith)
        requires bank == (outer + inner % inner_count) % prg_count, outer + inner % inner_count >= 0, prg_count >= 1;
    assert(bank * 16384 + within < prg_count * 16384) by (nonlinear_arith)
        requires 0 <= bank < prg_count, 0 <= within < 16384;
}

pub proof fn lemma_mode3_fixes_last_bank(prg_count: int, control: int, prg_reg: int, chr0: int)
    requires
        2 <= prg_count <= 16,
        (control / 4) % 4 == 3,
    ensures
        prg_bank_for(prg_count, control, prg_reg, chr0, false) == prg_count - 1,
{
    assert((prg_count - 1) % prg_count == prg_count - 1) by (nonlinear_arith)
        requires prg_count >= 2;
}

/// `Mmc1::chr_banks`: 4 KiB banks at `$0000` (`half` 0) and `$1000`.
pub open spec fn chr_bank(count4k: int, control: int, chr0: int, chr1: int, half: int) -> int
    recommends count4k >= 1,
{
    let raw = if (control / 16) % 2 == 0 {
        (chr0 - chr0 % 2) + half
    } else if half == 0 {
        chr0
    } else {
        chr1
    };
    raw % count4k
}

pub proof fn lemma_chr_in_rom(count4k: int, control: int, chr0: int, chr1: int, half: int, within: int)
    requires
        count4k >= 2,
        0 <= chr0 < 32,
        0 <= chr1 < 32,
        0 <= half <= 1,
        0 <= within < 4096,
    ensures
        0 <= chr_bank(count4k, control, chr0, chr1, half) * 4096 + within < count4k * 4096,
{
    let raw = if (control / 16) % 2 == 0 {
        (chr0 - chr0 % 2) + half
    } else if half == 0 {
        chr0
    } else {
        chr1
    };
    assert(raw >= 0);
    let bank = raw % count4k;
    assert(0 <= bank < count4k) by (nonlinear_arith)
        requires bank == raw % count4k, raw >= 0, count4k >= 1;
    assert(0 <= bank * 4096 + within < count4k * 4096) by (nonlinear_arith)
        requires 0 <= bank < count4k, 0 <= within < 4096;
}

/// `Mmc1::prg_ram_bank_offset` for `banks` 8 KiB banks of work RAM.
pub open spec fn wram_offset(banks: int, chr0: int) -> int {
    let bank = if banks <= 1 { 0 } else if banks == 2 { (chr0 / 8) % 2 } else { (chr0 / 4) % 4 };
    let divisor = if banks < 1 { 1 } else { banks };
    (bank % divisor) * 8192
}

pub proof fn lemma_wram_window_in_ram(banks: int, chr0: int, within: int)
    requires
        banks >= 1,
        0 <= chr0 < 32,
        0 <= within < 8192,
    ensures
        0 <= wram_offset(banks, chr0) + within < banks * 8192,
{
    let bank = if banks <= 1 { 0 } else if banks == 2 { (chr0 / 8) % 2 } else { (chr0 / 4) % 4 };
    assert(bank >= 0);
    let slot = bank % banks;
    assert(0 <= slot < banks) by (nonlinear_arith)
        requires slot == bank % banks, bank >= 0, banks >= 1;
    assert(0 <= slot * 8192 + within < banks * 8192) by (nonlinear_arith)
        requires 0 <= slot < banks, 0 <= within < 8192;
}

// ------------------------------------------------------------ MMC3 IRQ --

pub struct Mmc3Irq {
    pub counter: int,
    pub reload: bool,
    pub pending: bool,
}

/// `Mmc3::clock_irq_counter` with IRQs enabled.
pub open spec fn clock(s: Mmc3Irq, latch: int, alt: bool) -> Mmc3Irq {
    let alt_may_fire = s.counter != 0 || s.reload;
    let counter = if s.counter == 0 || s.reload { latch } else { s.counter - 1 };
    Mmc3Irq {
        counter,
        reload: false,
        pending: s.pending || (counter == 0 && (!alt || alt_may_fire)),
    }
}

pub proof fn lemma_mmc3_zero_latch(reload: bool)
    ensures
        // MMC3B/C: once at 0, latch 0 raises IRQ on every clock (5-MMC3 #2).
        clock(Mmc3Irq { counter: 0, reload, pending: false }, 0, false).pending,
        clock(Mmc3Irq { counter: 0, reload, pending: false }, 0, false).counter == 0,
        // MMC3A: a natural reload from 0 stays quiet (6-MMC3_alt #2) ...
        !clock(Mmc3Irq { counter: 0, reload: false, pending: false }, 0, true).pending,
        // ... but a $C001-requested reload to 0 fires (6-MMC3_alt #3).
        clock(Mmc3Irq { counter: 0, reload: true, pending: false }, 0, true).pending,
        // Both: decrementing 1 -> 0 fires (1-clocking #8).
        clock(Mmc3Irq { counter: 1, reload: false, pending: false }, 5, false).pending,
        clock(Mmc3Irq { counter: 1, reload: false, pending: false }, 5, true).pending,
{
}

} // verus!

fn main() {}
