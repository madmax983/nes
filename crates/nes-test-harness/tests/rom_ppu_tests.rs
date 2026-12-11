//! Public PPU test ROMs, vendored under `roms/ppu-tests/` (see the README
//! there for where each comes from). Like the mapper test ROMs they run in
//! CI with no `nes.toml`.
//!
//! - blargg's `ppu_vbl_nmi`: the vblank flag and NMI to the PPU dot, as seen
//!   through cycle-exact `$2002` reads, `$2000` writes and the CPU's NMI
//!   poll, plus the odd-frame skipped dot (issue #1531, ADR 0011).
//! - blargg's `ppu_open_bus`: the PPU I/O latch and its decay (ADR 0014).
//! - Bisqwit's `test_ppu_read_buffer`: the `$2007` read buffer, palette
//!   and nametable mirroring, open bus, OAM DMA from the PPU registers and
//!   the CPU's dummy reads (ADR 0014).

use std::path::PathBuf;

use nes_test_harness::blargg::{assert_blargg_passes, assert_blargg_passes_within};

fn ppu_rom(dir: &str, name: &str) -> Vec<u8> {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../roms/ppu-tests")
        .join(dir)
        .join(format!("{name}.nes"));
    std::fs::read(&path).unwrap_or_else(|err| panic!("read {}: {err}", path.display()))
}

fn ppu_vbl_nmi(name: &str) -> Vec<u8> {
    ppu_rom("blargg_ppu_vbl_nmi", name)
}

#[test]
fn ppu_open_bus() {
    assert_blargg_passes(
        "ppu_open_bus",
        &ppu_rom("blargg_ppu_open_bus", "ppu_open_bus"),
    );
}

#[test]
fn ppu_read_buffer() {
    assert_blargg_passes_within(
        "test_ppu_read_buffer",
        &ppu_rom("bisqwit_ppu_read_buffer", "test_ppu_read_buffer"),
        2_000,
    );
}

macro_rules! ppu_vbl_nmi_tests {
    ($($test:ident => $rom:literal),+ $(,)?) => {
        $(
            #[test]
            fn $test() {
                assert_blargg_passes($rom, &ppu_vbl_nmi($rom));
            }
        )+
    };
}

ppu_vbl_nmi_tests! {
    ppu_vbl_nmi_01_vbl_basics => "01-vbl_basics",
    ppu_vbl_nmi_02_vbl_set_time => "02-vbl_set_time",
    ppu_vbl_nmi_03_vbl_clear_time => "03-vbl_clear_time",
    ppu_vbl_nmi_04_nmi_control => "04-nmi_control",
    ppu_vbl_nmi_05_nmi_timing => "05-nmi_timing",
    ppu_vbl_nmi_06_suppression => "06-suppression",
    ppu_vbl_nmi_07_nmi_on_timing => "07-nmi_on_timing",
    ppu_vbl_nmi_08_nmi_off_timing => "08-nmi_off_timing",
    ppu_vbl_nmi_09_even_odd_frames => "09-even_odd_frames",
    ppu_vbl_nmi_10_even_odd_timing => "10-even_odd_timing",
}
