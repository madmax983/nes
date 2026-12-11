//! Golden output for the emulator hot loop.
//!
//! These hashes were captured before the hot-loop optimizations (PPU sprite
//! prefetch cache, lazy APU mixing, smaller sprite caches) and must not
//! change: a perf change that alters a single pixel, audio sample or CPU
//! cycle fails here. If a deliberate accuracy fix changes output, re-capture
//! with `NES_PRINT_GOLDEN=1 cargo test -p nes-test-harness --test hot_loop_golden -- --nocapture`
//! and say why in the commit.
//!
//! Re-captured for cycle-exact `$2002` reads and interrupt polling (issue
//! #1531, ADR 0011). The homebrew and sprite stress ROMs wait for vblank
//! with `bit $2002` loops at boot; the old core could clear a flag set during
//! the reading instruction without the CPU seeing it, missing a frame, so
//! both now boot 1 and 2 frames sooner. After that shift their frames match
//! the old ones except 1-4 pixels at the left of row 0, which belong to the
//! next frame when `StepFrame` stops a few dots past the frame boundary, and
//! that overshoot follows the instruction alignment.
//!
//! Re-captured again for the APU frame sequencer fix (ADR 0012): it ran at
//! twice the hardware rate (its steps were APU-cycle counts used as CPU
//! cycles), so envelopes, length counters and sweeps clocked twice as often
//! and the audio samples and APU state changed. Every framebuffer of all six
//! scenarios is identical before and after.

use nes_core::{Button, Command, NesCore};
use nes_test_harness::{
    IrqMapper, build_homebrew_rom, build_mapper_irq_stress_rom, build_sprite_stress_rom,
};

const FNV_OFFSET: u64 = 0xcbf2_9ce4_8422_2325;
const FNV_PRIME: u64 = 0x0000_0001_0000_01b3;

fn fnv(hash: &mut u64, bytes: &[u8]) {
    for byte in bytes {
        *hash ^= u64::from(*byte);
        *hash = hash.wrapping_mul(FNV_PRIME);
    }
}

/// Hashes the framebuffer, the drained audio chunk and the core state hash.
fn hash_frame(core: &mut NesCore, hash: &mut u64) {
    fnv(hash, &core.framebuffer_rgba());
    for sample in core.audio_chunk_i16() {
        fnv(hash, &sample.to_le_bytes());
    }
    fnv(hash, &core.state_hash().to_le_bytes());
}

fn run_frames(core: &mut NesCore, frames: u32, hash: &mut u64) {
    for _ in 0..frames {
        core.execute(Command::StepFrame).expect("frame should step");
        hash_frame(core, hash);
    }
}

fn check(name: &str, actual: u64, expected: u64) {
    if std::env::var_os("NES_PRINT_GOLDEN").is_some() {
        println!("{name}: {actual:#018x}");
        return;
    }
    assert_eq!(
        actual, expected,
        "{name}: hot-loop output changed (got {actual:#018x})"
    );
}

#[test]
fn sprite_stress_rom_output_is_unchanged() {
    let rom = build_sprite_stress_rom().expect("stress ROM should build");
    let mut core = NesCore::new();
    core.load_ines_rom(&rom).expect("stress ROM should load");
    let mut hash = FNV_OFFSET;
    // 300 frames covers several 8x8 <-> 8x16 toggles (every 64 frames).
    run_frames(&mut core, 300, &mut hash);
    check("sprite_stress", hash, 0xe0c6_7888_cdd2_6a9e);
}

#[test]
fn homebrew_rom_with_input_output_is_unchanged() {
    let rom = build_homebrew_rom().expect("homebrew ROM should build");
    let mut core = NesCore::new();
    core.load_ines_rom(&rom).expect("homebrew ROM should load");
    let mut hash = FNV_OFFSET;
    run_frames(&mut core, 30, &mut hash);
    for button in [Button::Right, Button::Down, Button::Left, Button::Up] {
        core.execute(Command::PressButton(button)).expect("press");
        run_frames(&mut core, 40, &mut hash);
        core.execute(Command::ReleaseButton(button))
            .expect("release");
    }
    check("homebrew_input", hash, 0xd76b_6bc3_38f6_6c42);
}

#[test]
fn sprite_stress_save_state_round_trip_is_unchanged() {
    let rom = build_sprite_stress_rom().expect("stress ROM should build");
    let mut core = NesCore::new();
    core.load_ines_rom(&rom).expect("stress ROM should load");
    let mut hash = FNV_OFFSET;
    run_frames(&mut core, 90, &mut hash);
    let snapshot = core.save_state();
    let mut discarded = FNV_OFFSET;
    run_frames(&mut core, 37, &mut discarded);
    core.load_state(&snapshot);
    // Mid-frame restores too: step part of a frame, then restore again.
    core.execute(Command::StepScanline).expect("scanline");
    core.load_state(&snapshot);
    run_frames(&mut core, 60, &mut hash);
    check("sprite_stress_save_state", hash, 0x6025_9552_eb99_04e9);
}

/// Per-mapper golden hashes for the IRQ stress ROMs: 300 frames (several
/// 8x8 <-> 8x16 toggles), then a mid-frame save-state round trip. These
/// pin the dot-hook mappers (MMC3 A12 counter, FME-7 cycle counter, MMC5
/// scanline IRQ and 8x16 background CHR latch): an IRQ one dot early or
/// late moves a scroll split or CHR bank switch and changes the hash.
///
/// Re-captured for the mapper test ROM fixes (ADR 0010): the CPU now polls
/// IRQ on an instruction's next-to-last cycle, with `CLI`/`SEI`/`PLP`
/// delaying their `I` change by one instruction (all three ROMs), and MMC3
/// A12 now follows the CPU's `$2006`/`$2007` address outside rendering, so
/// the ROM's `$3F00` palette upload clocks the counter (MMC3).
///
/// Re-captured again for #1531 (ADR 0011): the 6502 now samples IRQ and
/// NMI one dot into the next-to-last cycle instead of at its end, so an IRQ
/// raised in the last two dots of that cycle is taken one instruction later
/// (blargg `mmc3_test_2` 4-scanline_timing pins this to the dot), which
/// moves the handlers' mid-frame scroll and CHR writes.
fn mapper_irq_hash(mapper: IrqMapper) -> u64 {
    let rom = build_mapper_irq_stress_rom(mapper).expect("IRQ stress ROM should build");
    let mut core = NesCore::new();
    core.load_ines_rom(&rom)
        .expect("IRQ stress ROM should load");
    let mut hash = FNV_OFFSET;
    run_frames(&mut core, 300, &mut hash);
    let snapshot = core.save_state();
    let mut discarded = FNV_OFFSET;
    run_frames(&mut core, 11, &mut discarded);
    core.load_state(&snapshot);
    for _ in 0..77 {
        core.execute(Command::StepScanline).expect("scanline");
    }
    hash_frame(&mut core, &mut hash);
    run_frames(&mut core, 40, &mut hash);
    hash
}

#[test]
fn mmc3_irq_stress_output_is_unchanged() {
    check(
        "irq_stress_mmc3",
        mapper_irq_hash(IrqMapper::Mmc3),
        0xea24_d902_6651_885e,
    );
}

#[test]
fn fme7_irq_stress_output_is_unchanged() {
    check(
        "irq_stress_fme7",
        mapper_irq_hash(IrqMapper::Fme7),
        0xba0b_5b57_afb2_6f82,
    );
}

#[test]
fn mmc5_irq_stress_output_is_unchanged() {
    check(
        "irq_stress_mmc5",
        mapper_irq_hash(IrqMapper::Mmc5),
        0xab27_97f5_58a4_bc80,
    );
}
