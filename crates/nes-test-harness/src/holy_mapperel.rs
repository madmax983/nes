//! Holy Mapperel: Damian Yerrick's multi-mapper cartridge test (zlib
//! License, see `roms/mapper-tests/holy_mapperel/LICENSE.txt`).
//!
//! The test detects the mapper through its mirroring and bank switching,
//! sizes PRG ROM, CHR ROM/RAM and work RAM, runs a per-mapper bank test and
//! leaves its findings in zero page. One 40 KiB "primary" build
//! (`mapperel-primary.nes`) is vendored; every board variant is made from it
//! by [`build_rom`], a port of the upstream `tools/make_roms.py`
//! (`handle_single_rom`, `make_nes2_header`): the PRG/CHR contents of a
//! given size are the same for every mapper and only the NES 2.0 header
//! differs.

use std::path::{Path, PathBuf};

/// One cartridge configuration (a row of upstream `romspecs_oneofeach`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BoardSpec {
    /// Upstream file name (without `.nes`), used in test output.
    pub name: &'static str,
    /// iNES mapper number.
    pub mapper: u8,
    /// PRG ROM bytes (multiple of 32 KiB).
    pub prg_bytes: usize,
    /// CHR ROM bytes (multiple of 8 KiB), 0 for CHR-RAM.
    pub chr_bytes: usize,
    /// CHR-RAM bytes, 0 for CHR-ROM.
    pub chr_ram_bytes: usize,
    /// Volatile work RAM bytes.
    pub wram_bytes: usize,
    /// Battery-backed work RAM bytes.
    pub save_bytes: usize,
    /// Header mirroring bit (ignored by mappers that control mirroring).
    pub vertical: bool,
}

const KIB: usize = 1024;

/// Every board that upstream `romspecs_oneofeach` expands to and whose
/// mapper the core supports, named as upstream names the files. Left out:
/// NROM with 32 KiB CHR-RAM (no such board; banking that much CHR-RAM is
/// mapper 13, CPROM) and the 1 MiB MMC3 ("HB only": the MMC3's 6-bit bank
/// registers reach 512 KiB).
pub const BOARDS: &[BoardSpec] = &[
    board("M0_P32K_C8K_V", 0, 32, 8, 0, 0, 0, true),
    board("M0_P32K_CR8K_V", 0, 32, 0, 8, 0, 0, true),
    board("M3_P32K_C32K_H", 3, 32, 32, 0, 0, 0, false),
    board("M2_P128K_CR8K_V", 2, 128, 0, 8, 0, 0, true),
    board("M7_P128K_CR8K", 7, 128, 0, 8, 0, 0, false),
    board("M11_P64K_C64K_V", 11, 64, 64, 0, 0, 0, true),
    board("M11_P64K_CR32K_V", 11, 64, 0, 32, 0, 0, true),
    board("M66_P64K_C16K_V", 66, 64, 16, 0, 0, 0, true),
    board("M1_P128K_C32K", 1, 128, 32, 0, 0, 0, false),
    board("M1_P128K_C32K_W8K", 1, 128, 32, 0, 8, 0, false),
    board("M1_P128K_C32K_S8K", 1, 128, 32, 0, 0, 8, false),
    board("M1_P128K_CR8K", 1, 128, 0, 8, 0, 0, false),
    board("M1_P512K_CR8K_S8K", 1, 512, 0, 8, 0, 8, false),
    board("M1_P512K_CR8K_S32K", 1, 512, 0, 8, 0, 32, false),
    board("M1_P128K_C128K", 1, 128, 128, 0, 0, 0, false),
    board("M1_P128K_C128K_W8K", 1, 128, 128, 0, 8, 0, false),
    board("M1_P128K_C128K_S8K", 1, 128, 128, 0, 0, 8, false),
    board("M9_P128K_C64K", 9, 128, 64, 0, 0, 0, true),
    board("M4_P256K_C256K", 4, 256, 256, 0, 0, 0, false),
    board("M4_P256K_CR32K", 4, 256, 0, 32, 0, 0, false),
    board("M4_P128K_CR8K", 4, 128, 0, 8, 0, 0, false),
    board("M4_P128K_CR32K", 4, 128, 0, 32, 0, 0, false),
    board("M10_P128K_C64K_W8K", 10, 128, 64, 0, 8, 0, true),
    board("M10_P128K_C64K_S8K", 10, 128, 64, 0, 0, 8, true),
    board("M69_P128K_C64K_W8K", 69, 128, 64, 0, 8, 0, false),
    board("M69_P128K_C64K_S8K", 69, 128, 64, 0, 0, 8, false),
];

#[allow(clippy::too_many_arguments)]
const fn board(
    name: &'static str,
    mapper: u8,
    prg_kib: usize,
    chr_kib: usize,
    chr_ram_kib: usize,
    wram_kib: usize,
    save_kib: usize,
    vertical: bool,
) -> BoardSpec {
    BoardSpec {
        name,
        mapper,
        prg_bytes: prg_kib * KIB,
        chr_bytes: chr_kib * KIB,
        chr_ram_bytes: chr_ram_kib * KIB,
        wram_bytes: wram_kib * KIB,
        save_bytes: save_kib * KIB,
        vertical,
    }
}

/// Path of the vendored primary build.
#[must_use]
pub fn primary_rom_path() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../roms/mapper-tests/holy_mapperel/mapperel-primary.nes")
}

/// NES 2.0 RAM size nibble (`64 << n` bytes; 0 for none).
fn nes2_ram_nibble(bytes: usize) -> u8 {
    if bytes == 0 {
        return 0;
    }
    // Smallest n with 64 << n >= bytes.
    let mut n = 0_u8;
    while (64_usize << n) < bytes {
        n += 1;
    }
    n
}

fn nes2_header(spec: &BoardSpec) -> [u8; 16] {
    let prg_units = spec.prg_bytes / (16 * KIB);
    let chr_units = spec.chr_bytes / (8 * KIB);
    let prg_ram = nes2_ram_nibble(spec.wram_bytes) | (nes2_ram_nibble(spec.save_bytes) << 4);
    let chr_ram = nes2_ram_nibble(spec.chr_ram_bytes);
    let battery = if spec.save_bytes > 0 { 2 } else { 0 };
    let mut header = [0_u8; 16];
    header[..4].copy_from_slice(b"NES\x1a");
    header[4] = (prg_units & 0xFF) as u8;
    header[5] = (chr_units & 0xFF) as u8;
    header[6] = u8::from(spec.vertical) | battery | ((spec.mapper & 0x0F) << 4);
    header[7] = (spec.mapper & 0xF0) | 0x08;
    header[9] = (((prg_units >> 8) & 0x0F) | (((chr_units >> 8) & 0x0F) << 4)) as u8;
    header[10] = prg_ram;
    header[11] = chr_ram;
    header
}

/// Builds the `.nes` image for `spec` from the primary build's bytes.
///
/// # Panics
///
/// Panics if `primary` is not a 16-byte header + 32 KiB PRG + 8 KiB CHR
/// image or `spec` sizes are not whole banks.
#[must_use]
pub fn build_rom(primary: &[u8], spec: &BoardSpec) -> Vec<u8> {
    const PRIMARY_PRG: usize = 32 * KIB;
    const PRIMARY_CHR: usize = 8 * KIB;
    assert!(primary.len() >= 16 + PRIMARY_PRG + PRIMARY_CHR);
    let primary_prg = &primary[16..16 + PRIMARY_PRG];
    let primary_chr = &primary[16 + PRIMARY_PRG..16 + PRIMARY_PRG + PRIMARY_CHR];
    let prg_size = spec.prg_bytes;
    assert!(prg_size >= PRIMARY_PRG && prg_size.is_multiple_of(PRIMARY_PRG));

    // SUROM/SXROM can't guarantee PRG A18 until CHR is set up, so the test
    // is duplicated in every 256 KiB outer bank.
    let dupli = prg_size.min(256 * KIB);
    let mut prg = vec![0xFF_u8; dupli - PRIMARY_PRG];
    prg.extend_from_slice(primary_prg);

    // "Wrong bank" handler in the last 128 bytes of every 4 KiB bank.
    let mut wrong_bank = primary_prg[0x7F80..0x8000].to_vec();
    let len = wrong_bank.len();
    wrong_bank[len - 4] = 0x80; // reset vector
    wrong_bank[len - 3] = 0xFF;
    for end in (4 * KIB..dupli).step_by(4 * KIB) {
        prg[end - 128..end].copy_from_slice(&wrong_bank);
    }

    // Stub at $BF6C that switches discrete mappers to the last bank, in
    // every 16 KiB bank, with the reset vector of the non-last banks on it.
    let stub = &primary_prg[0x3F6C..0x3F80];
    for base in (0..dupli).step_by(16 * KIB) {
        prg[base + 0x3F6C..base + 0x3F80].copy_from_slice(stub);
    }
    for base in (0..dupli - 16 * KIB).step_by(16 * KIB) {
        prg[base + 0x3FFC] = 0x6C;
        prg[base + 0x3FFD] = 0xBF;
    }

    let mut prg = prg.repeat(prg_size / prg.len());
    // The right bank in the first 16 KiB too (UNROM #180 boots there).
    prg[..0x3F6C].copy_from_slice(&primary_prg[..0x3F6C]);
    // PRG bank tags at offset $FF8 of every 4 KiB bank.
    for i in (4 * KIB - 8..prg_size).step_by(4 * KIB) {
        prg[i] = (i / (4 * KIB)) as u8;
        prg[i + 1] = 0;
    }
    prg[prg_size - 7] = 1;

    let mut chr = primary_chr.repeat(spec.chr_bytes / PRIMARY_CHR);
    for i in (508..spec.chr_bytes).step_by(KIB) {
        chr[i] = (i / KIB) as u8;
    }

    let mut rom = nes2_header(spec).to_vec();
    rom.extend_from_slice(&prg);
    rom.extend_from_slice(&chr);
    rom
}

/// Zero-page results the test leaves once it has drawn its report
/// (addresses from the linker map of the vendored build).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Report {
    /// Detected iNES mapper (`cur_mapper`, `$15`).
    pub mapper: u8,
    /// PRG ROM size in 4 KiB units minus one (`last_prg_bank`, `$17`).
    pub last_prg_bank: u8,
    /// Nonzero for CHR-ROM (`is_chrrom`, `$18`).
    pub is_chrrom: u8,
    /// CHR size in 8 KiB units minus one (`last_chr_bank`, `$19`).
    pub last_chr_bank: u8,
    /// Zero when CHR reads back correctly (`chr_test_result`, `$1A`).
    pub chr_test_result: u8,
    /// Nonzero when `SAVEDATA` was found (`has_savedata`, `$1B`).
    pub has_savedata: u8,
    /// Nonzero when `$6000-$7FFF` is RAM (`has_wram`, `$1C`).
    pub has_wram: u8,
    /// Work RAM size in 8 KiB units minus one (`last_wram_bank`, `$1D`).
    pub last_wram_bank: u8,
    /// Zero when work RAM holds values (`wram_test_result`, `$1E`).
    pub wram_test_result: u8,
    /// Detailed WRAM (high nibble) and PRG ROM (low) result (`$1F`).
    pub driver_prg_result: u8,
    /// Detailed IRQ (high nibble) and CHR (low) result (`$20`).
    pub driver_chr_result: u8,
}

impl Report {
    /// Reads the report through `peek` (a CPU-bus read).
    pub fn read(mut peek: impl FnMut(u16) -> u8) -> Self {
        Self {
            mapper: peek(0x15),
            last_prg_bank: peek(0x17),
            is_chrrom: peek(0x18),
            last_chr_bank: peek(0x19),
            chr_test_result: peek(0x1A),
            has_savedata: peek(0x1B),
            has_wram: peek(0x1C),
            last_wram_bank: peek(0x1D),
            wram_test_result: peek(0x1E),
            driver_prg_result: peek(0x1F),
            driver_chr_result: peek(0x20),
        }
    }

    /// What a correct emulation of `spec` reports.
    #[must_use]
    pub fn expected(spec: &BoardSpec) -> Self {
        let chr_total = spec.chr_bytes + spec.chr_ram_bytes;
        let wram_total = spec.wram_bytes + spec.save_bytes;
        Self {
            mapper: spec.mapper,
            last_prg_bank: (spec.prg_bytes / (4 * KIB) - 1) as u8,
            is_chrrom: if spec.chr_bytes > 0 { 0xFF } else { 0 },
            last_chr_bank: (chr_total / (8 * KIB) - 1) as u8,
            chr_test_result: 0,
            has_savedata: 0,
            has_wram: if wram_total > 0 { 0xFF } else { 0 },
            last_wram_bank: (wram_total / (8 * KIB)).saturating_sub(1) as u8,
            wram_test_result: 0,
            driver_prg_result: 0,
            driver_chr_result: 0,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn header_matches_upstream_make_nes2_header() {
        // make_nes2_header(131072, 65536, 69, 0, (8192, 0), 0) from upstream.
        let spec = board("M69_P128K_C64K_W8K", 69, 128, 64, 0, 8, 0, false);
        assert_eq!(
            nes2_header(&spec),
            [
                0x4E, 0x45, 0x53, 0x1A, 0x08, 0x08, 0x50, 0x48, 0, 0, 0x07, 0, 0, 0, 0, 0
            ]
        );
    }

    #[test]
    fn ram_nibble_rounds_up_to_a_power_of_two() {
        assert_eq!(nes2_ram_nibble(0), 0);
        assert_eq!(nes2_ram_nibble(8 * KIB), 7);
        assert_eq!(nes2_ram_nibble(32 * KIB), 9);
    }
}
