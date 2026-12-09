/// Baseline throughput benchmarks for nes-core hot paths.
///
/// Covers three granularities of emulation stepping:
///   - `step_frame`     : ~89,341 CPU cycles (one full PPU frame)
///   - `step_scanline`  : 341 PPU dots (one scanline)
///   - `step_cpu`       : one 6502 instruction (2-8 cycles)
///
/// Run with:
///   cargo bench -p nes-core
///
/// Compare before/after an optimization with:
///   cargo bench -p nes-core -- --save-baseline before
///   # (make changes)
///   cargo bench -p nes-core -- --baseline before
use nes_core::{Command, NesCore};

fn main() {
    divan::main();
}

/// NOP ; JMP $C000 — infinite NOP loop.
/// Exercises the full emulation pipeline (CPU decode, PPU dots, APU ticks)
/// without any ROM data dependency.
const NOP_LOOP: &[u8] = &[0xEA, 0x4C, 0x00, 0xC0];

fn make_nop_core() -> NesCore {
    let mut core = NesCore::new();
    core.load_cpu_bytes(0xC000, NOP_LOOP);
    core
}

fn make_nop_core_no_trace() -> NesCore {
    let mut core = make_nop_core();
    core.set_trace_enabled(false);
    core
}

/// Single-frame throughput — how fast can we emulate one PPU frame?
///
/// Cold: fresh NesCore each sample (first-frame cost).
/// Warm: same core accumulating frames (steady-state throughput).
#[divan::bench]
fn step_frame_cold(bencher: divan::Bencher) {
    bencher.with_inputs(make_nop_core).bench_values(|mut core| {
        core.execute(Command::StepFrame).unwrap();
        core
    });
}

#[divan::bench]
fn step_frame_warm(bencher: divan::Bencher) {
    let mut core = make_nop_core();
    bencher.bench_local(|| {
        core.execute(Command::StepFrame).unwrap();
    });
}

/// In-repo homebrew ROM (built by `nes-test-harness`'s `build_homebrew_rom`).
/// Unlike the NOP loop it turns rendering on, so it exercises background and
/// sprite fetches the way a real game does. Use this one when judging
/// compiler-flag or profile changes.
const HOMEBREW_ROM: &[u8] = include_bytes!("../../../roms/homebrew/homebrew.nes");

#[divan::bench]
fn homebrew_rom_frame_warm(bencher: divan::Bencher) {
    let mut core = NesCore::new();
    core.load_ines_rom(HOMEBREW_ROM).unwrap();
    // Get past reset and PPU warm-up so samples measure steady-state frames.
    for _ in 0..120 {
        core.execute(Command::StepFrame).unwrap();
    }
    bencher.bench_local(|| {
        core.execute(Command::StepFrame).unwrap();
    });
}

/// Sprite/audio stress ROM (built by `nes-test-harness`'s
/// `build_sprite_stress_rom`): 64 sprites at 16 per scanline, 8x16 toggling,
/// scrolling background and three APU channels. Exercises the sprite
/// evaluation, overflow and mixer paths the homebrew ROM leaves idle.
const SPRITE_STRESS_ROM: &[u8] = include_bytes!("../../../roms/homebrew/sprite_stress.nes");

#[divan::bench]
fn sprite_stress_frame_warm(bencher: divan::Bencher) {
    let mut core = NesCore::new();
    core.load_ines_rom(SPRITE_STRESS_ROM).unwrap();
    for _ in 0..120 {
        core.execute(Command::StepFrame).unwrap();
    }
    bencher.bench_local(|| {
        core.execute(Command::StepFrame).unwrap();
    });
}

/// Mapper IRQ stress ROMs (built by `nes-test-harness`'s
/// `build_mapper_irq_stress_roms`): the sprite-stress workload plus a chain
/// of mid-frame IRQs that move the scroll and swap CHR banks, on the three
/// mappers whose IRQ watches PPU dots. Measures the dot-hook path and the
/// cost of mapper register writes (bank re-sync).
const IRQ_STRESS_ROMS: [(&str, &[u8]); 3] = [
    (
        "mmc3",
        include_bytes!("../../../roms/homebrew/irq_stress_mmc3.nes"),
    ),
    (
        "fme7",
        include_bytes!("../../../roms/homebrew/irq_stress_fme7.nes"),
    ),
    (
        "mmc5",
        include_bytes!("../../../roms/homebrew/irq_stress_mmc5.nes"),
    ),
];

#[divan::bench(args = ["mmc3", "fme7", "mmc5"])]
fn mapper_irq_frame_warm(bencher: divan::Bencher, mapper: &str) {
    let rom = IRQ_STRESS_ROMS
        .iter()
        .find(|(name, _)| *name == mapper)
        .map(|(_, rom)| *rom)
        .unwrap();
    let mut core = NesCore::new();
    core.load_ines_rom(rom).unwrap();
    for _ in 0..120 {
        core.execute(Command::StepFrame).unwrap();
    }
    bencher.bench_local(|| {
        core.execute(Command::StepFrame).unwrap();
    });
}

/// Scanline throughput — one 341-dot scanline.
///
/// Isolates per-scanline work (sprite evaluation, overflow check)
/// from per-frame and per-instruction overhead.
#[divan::bench]
fn step_scanline_warm(bencher: divan::Bencher) {
    let mut core = make_nop_core();
    bencher.bench_local(|| {
        core.execute(Command::StepScanline).unwrap();
    });
}

/// CPU instruction throughput — one 6502 NOP (2 CPU cycles, 6 PPU dots).
///
/// Measures raw cost of `advance_hardware_cycles(2)` plus dispatch overhead.
#[divan::bench]
fn step_cpu_nop(bencher: divan::Bencher) {
    let mut core = make_nop_core();
    bencher.bench_local(|| {
        core.execute(Command::StepCpu).unwrap();
    });
}

/// Sixty-frame burst — equivalent to 1 second at 60 Hz.
///
/// Exposes steady-state throughput and amortized frame-boundary costs
/// (odd-frame skip, VBlank NMI dispatch).
#[divan::bench]
fn sixty_frames_burst(bencher: divan::Bencher) {
    let mut core = make_nop_core();
    bencher.bench_local(|| {
        for _ in 0..60 {
            core.execute(Command::StepFrame).unwrap();
        }
    });
}

/// Same benchmarks with trace explicitly forced off.
///
/// In release builds this matches the default (trace is off by default via
/// `cfg!(debug_assertions)`). Kept as an explicit ceiling measurement.
mod no_trace {
    use super::*;

    #[divan::bench]
    fn step_frame_warm(bencher: divan::Bencher) {
        let mut core = make_nop_core_no_trace();
        bencher.bench_local(|| {
            core.execute(Command::StepFrame).unwrap();
        });
    }

    #[divan::bench]
    fn step_cpu_nop(bencher: divan::Bencher) {
        let mut core = make_nop_core_no_trace();
        bencher.bench_local(|| {
            core.execute(Command::StepCpu).unwrap();
        });
    }

    #[divan::bench]
    fn sixty_frames_burst(bencher: divan::Bencher) {
        let mut core = make_nop_core_no_trace();
        bencher.bench_local(|| {
            for _ in 0..60 {
                core.execute(Command::StepFrame).unwrap();
            }
        });
    }
}
