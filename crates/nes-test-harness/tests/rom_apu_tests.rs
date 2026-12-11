//! Public APU test ROMs, vendored under `roms/apu-tests/` (see the README
//! there for where each comes from). Like the PPU and mapper test ROMs they
//! run in CI with no `nes.toml`.
//!
//! - blargg's `apu_test`: length counters and their table, the frame IRQ
//!   flag, `$4017` write jitter, frame-sequencer step timing, IRQ flag
//!   timing read through `$4015` on its exact cycle, and DMC basics and
//!   rates (ADR 0012).

use std::path::PathBuf;

use nes_test_harness::blargg::assert_blargg_passes;

fn apu_test(name: &str) -> Vec<u8> {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../roms/apu-tests/blargg_apu_test")
        .join(format!("{name}.nes"));
    std::fs::read(&path).unwrap_or_else(|err| panic!("read {}: {err}", path.display()))
}

macro_rules! apu_tests {
    ($($test:ident => $rom:literal),+ $(,)?) => {
        $(
            #[test]
            fn $test() {
                assert_blargg_passes($rom, &apu_test($rom));
            }
        )+
    };
}

apu_tests! {
    apu_test_1_len_ctr => "1-len_ctr",
    apu_test_2_len_table => "2-len_table",
    apu_test_3_irq_flag => "3-irq_flag",
    apu_test_4_jitter => "4-jitter",
    apu_test_5_len_timing => "5-len_timing",
    apu_test_6_irq_flag_timing => "6-irq_flag_timing",
    apu_test_7_dmc_basics => "7-dmc_basics",
    apu_test_8_dmc_rates => "8-dmc_rates",
}
