//! Public CPU test ROMs, vendored under `roms/cpu-tests/` (see the README
//! there for where each comes from). Like the APU, PPU and mapper test ROMs
//! they run in CI with no `nes.toml`.
//!
//! - blargg's `cpu_interrupts_v2`: CLI latency, NMI hijacking `BRK` and IRQ
//!   sequences, IRQ timing around sprite DMA, and taken branches delaying
//!   an IRQ (ADR 0013).
//! - blargg's `instr_timing`: the cycle count of every official and
//!   unofficial instruction (bar the halting ones) and of branches.

use std::path::PathBuf;

use nes_test_harness::blargg::assert_blargg_passes;

fn rom(dir: &str, name: &str) -> Vec<u8> {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../roms/cpu-tests")
        .join(dir)
        .join(format!("{name}.nes"));
    std::fs::read(&path).unwrap_or_else(|err| panic!("read {}: {err}", path.display()))
}

macro_rules! cpu_tests {
    ($($test:ident => $dir:literal / $rom:literal),+ $(,)?) => {
        $(
            #[test]
            fn $test() {
                assert_blargg_passes($rom, &rom($dir, $rom));
            }
        )+
    };
}

cpu_tests! {
    cpu_interrupts_1_cli_latency => "blargg_cpu_interrupts_v2" / "1-cli_latency",
    cpu_interrupts_2_nmi_and_brk => "blargg_cpu_interrupts_v2" / "2-nmi_and_brk",
    cpu_interrupts_3_nmi_and_irq => "blargg_cpu_interrupts_v2" / "3-nmi_and_irq",
    cpu_interrupts_4_irq_and_dma => "blargg_cpu_interrupts_v2" / "4-irq_and_dma",
    cpu_interrupts_5_branch_delays_irq => "blargg_cpu_interrupts_v2" / "5-branch_delays_irq",
    instr_timing_1_instr_timing => "blargg_instr_timing" / "1-instr_timing",
    instr_timing_2_branch_timing => "blargg_instr_timing" / "2-branch_timing",
}
