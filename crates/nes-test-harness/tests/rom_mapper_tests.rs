//! Public mapper test ROMs, vendored under `roms/mapper-tests/` (see the
//! README there for where each comes from and its license). Unlike the
//! `#[ignore]`d ROM gates that need paths in `nes.toml`, these run in CI.
//!
//! - blargg's `mmc3_test_2`: MMC3 scanline counter and IRQ, through the
//!   `$6000` status protocol.
//! - Holy Mapperel: mapper detection, PRG/CHR/WRAM sizing and bank tests for
//!   every supported board, read from the zero page report.
//! - Drag's `mmc5test` v2 and Quietust's ExRAM test: MMC5 CHR register sets
//!   and code running from ExRAM.

use std::path::PathBuf;

use nes_core::{Button, Command, NesCore};
use nes_test_harness::holy_mapperel::{self, BOARDS, Report};

fn rom_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../roms/mapper-tests")
}

fn read_rom(relative: &str) -> Vec<u8> {
    let path = rom_dir().join(relative);
    std::fs::read(&path).unwrap_or_else(|err| panic!("read {}: {err}", path.display()))
}

fn boot(rom: &[u8]) -> NesCore {
    let mut core = NesCore::new();
    core.load_ines_rom(rom).expect("ROM should load");
    core
}

fn step_frames(core: &mut NesCore, frames: u32) {
    for _ in 0..frames {
        core.execute(Command::StepFrame).expect("frame should step");
    }
}

// --- blargg $6000 protocol ---------------------------------------------------

/// Frames a blargg test may take before it is called hung.
const BLARGG_MAX_FRAMES: u32 = 1_200;

/// Runs a blargg-shell ROM until it reports a result at `$6000` and returns
/// `(status, text)`: status 0 is a pass, anything else the failing case.
fn run_blargg(rom: &[u8]) -> (u8, String) {
    let mut core = boot(rom);
    for _ in 0..BLARGG_MAX_FRAMES {
        core.execute(Command::StepFrame).expect("frame should step");
        let signature = [0x6001, 0x6002, 0x6003].map(|addr| core.read_memory(addr));
        let status = core.read_memory(0x6000);
        if signature == [0xDE, 0xB0, 0x61] && status < 0x80 {
            return (status, blargg_text(&core));
        }
    }
    panic!(
        "no result after {BLARGG_MAX_FRAMES} frames; status {:#04X}, text: {}",
        core.read_memory(0x6000),
        blargg_text(&core)
    );
}

fn blargg_text(core: &NesCore) -> String {
    let bytes: Vec<u8> = (0x6004_u16..0x7000)
        .map(|addr| core.read_memory(addr))
        .take_while(|&byte| byte != 0)
        .collect();
    String::from_utf8_lossy(&bytes).trim().to_owned()
}

fn assert_blargg_passes(name: &str, rom: &[u8]) {
    let (status, text) = run_blargg(rom);
    assert_eq!(status, 0, "{name} failed (code {status}): {text}");
}

fn mmc3_test_2(name: &str) -> Vec<u8> {
    read_rom(&format!("blargg_mmc3_test_2/{name}.nes"))
}

#[test]
fn mmc3_test_2_clocking() {
    assert_blargg_passes("1-clocking", &mmc3_test_2("1-clocking"));
}

#[test]
fn mmc3_test_2_details() {
    assert_blargg_passes("2-details", &mmc3_test_2("2-details"));
}

#[test]
fn mmc3_test_2_a12_clocking() {
    assert_blargg_passes("3-A12_clocking", &mmc3_test_2("3-A12_clocking"));
}

#[test]
#[ignore = "needs CPU reads of $2002 timed to the PPU dot, not to the instruction \
            start; the same gap fails blargg ppu_vbl_nmi 02, 04-08 and 10 (issue #1531, roms/mapper-tests/README.md)"]
fn mmc3_test_2_scanline_timing() {
    assert_blargg_passes("4-scanline_timing", &mmc3_test_2("4-scanline_timing"));
}

#[test]
fn mmc3_test_2_mmc3() {
    assert_blargg_passes("5-MMC3", &mmc3_test_2("5-MMC3"));
}

/// Turns an iNES 1.0 mapper 4 header into NES 2.0 mapper 4, submapper 4.
fn as_mmc3a(mut rom: Vec<u8>) -> Vec<u8> {
    assert_eq!(rom[6] >> 4 | (rom[7] & 0xF0), 4, "expects an MMC3 ROM");
    rom[7] = (rom[7] & 0xF0) | 0x08;
    rom[8] = 0x40;
    rom[9..16].fill(0);
    rom[10] = 0x07; // 8 KiB work RAM, where the test writes its result
    rom
}

/// `6-MMC3_alt` tests the older MMC3A IRQ, which no iNES 1.0 header can ask
/// for: it runs as NES 2.0 submapper 4, and `5-MMC3` must then fail.
#[test]
fn mmc3_test_2_mmc3_alt_as_mmc3a_submapper() {
    assert_blargg_passes("6-MMC3_alt", &as_mmc3a(mmc3_test_2("6-MMC3_alt")));
    let (status, _) = run_blargg(&mmc3_test_2("6-MMC3_alt"));
    assert_ne!(status, 0, "6-MMC3_alt must fail on the default MMC3B/C IRQ");
    let (status, _) = run_blargg(&as_mmc3a(mmc3_test_2("5-MMC3")));
    assert_ne!(status, 0, "5-MMC3 must fail on the MMC3A IRQ");
}

// --- Holy Mapperel -----------------------------------------------------------

/// Address range of the `vsync` wait loop in the vendored build
/// (`.vsync` = `$C1D7`, `.vw3` = `$C1D9`, from `ld65 -Ln`). The program
/// first waits there once its report is drawn.
const HOLY_MAPPEREL_REPORT_LOOP: core::ops::RangeInclusive<u16> = 0xC1D7..=0xC1DC;
const HOLY_MAPPEREL_MAX_FRAMES: u32 = 900;

fn run_holy_mapperel(rom: &[u8]) -> Report {
    let mut core = boot(rom);
    for _ in 0..HOLY_MAPPEREL_MAX_FRAMES {
        core.execute(Command::StepFrame).expect("frame should step");
        if HOLY_MAPPEREL_REPORT_LOOP.contains(&core.cpu_pc()) {
            return Report::read(|addr| core.read_memory(addr));
        }
    }
    panic!(
        "no report after {HOLY_MAPPEREL_MAX_FRAMES} frames (pc {:04X})",
        core.cpu_pc()
    );
}

#[test]
fn holy_mapperel_passes_on_every_supported_board() {
    let primary = std::fs::read(holy_mapperel::primary_rom_path()).expect("primary build");
    let failures: Vec<String> = BOARDS
        .iter()
        .filter_map(|spec| {
            let got = run_holy_mapperel(&holy_mapperel::build_rom(&primary, spec));
            let want = Report::expected(spec);
            (got != want).then(|| format!("{}:\n  got  {got:?}\n  want {want:?}", spec.name))
        })
        .collect();
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

#[test]
fn holy_mapperel_report_flags_a_missing_work_ram() {
    // Guards the harness itself: a board declared with work RAM it does not
    // get must not pass.
    let primary = std::fs::read(holy_mapperel::primary_rom_path()).expect("primary build");
    let spec = BOARDS
        .iter()
        .find(|spec| spec.name == "M1_P128K_C32K")
        .expect("board");
    let got = run_holy_mapperel(&holy_mapperel::build_rom(&primary, spec));
    let mut claims_wram = *spec;
    claims_wram.wram_bytes = 8 * 1024;
    assert_ne!(got, Report::expected(&claims_wram));
}

// --- MMC5 --------------------------------------------------------------------

/// `mmc5test` v2 zero page: `bankorder` and the eight `databanks` bytes, the
/// tag (= bank number) at the end of each 1 KiB PPU window as read through
/// `$2007` in vblank.
const MMC5TEST_BANKORDER: u16 = 0x07;
const MMC5TEST_DATABANKS: u16 = 0x0A;

/// `BankOrderData` from `mmc5test.asm`: the order the test writes
/// `$5120-$512B`; the value written is the position in this list.
const MMC5TEST_BANK_ORDERS: [[u8; 12]; 4] = [
    [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11],
    [8, 9, 10, 11, 0, 1, 2, 3, 4, 5, 6, 7],
    [8, 0, 4, 9, 1, 5, 10, 2, 6, 3, 7, 11],
    [0, 4, 8, 1, 5, 9, 2, 6, 10, 11, 3, 7],
];

/// What `$2007` reads from each 1 KiB window (nesdev MMC5 wiki): the "A"
/// set (`$5120-$5127`) with 8x8 sprites; with 8x16 sprites, the set that was
/// written last, the four "B" registers repeating over both halves.
fn mmc5_expected_databanks(order: usize, sprites_8x16: bool) -> [u8; 8] {
    let writes = MMC5TEST_BANK_ORDERS[order];
    let value_of = |register: u8| {
        writes
            .iter()
            .position(|&written| written == register)
            .expect("every register is written") as u8
    };
    let b_last = writes[11] >= 8;
    core::array::from_fn(|window| {
        if sprites_8x16 && b_last {
            value_of(8 + (window as u8 & 3))
        } else {
            value_of(window as u8)
        }
    })
}

fn tap(core: &mut NesCore, button: Button) {
    core.execute(Command::PressButton(button)).expect("press");
    step_frames(core, 3);
    core.execute(Command::ReleaseButton(button))
        .expect("release");
    step_frames(core, 3);
}

#[test]
fn mmc5test_ppudata_uses_the_right_chr_register_set() {
    let mut core = boot(&read_rom("mmc5/mmc5test_v2.nes"));
    step_frames(&mut core, 30);
    // The test starts in 8x16 mode (PPUCTRL $30); START toggles the size.
    for sprites_8x16 in [true, false] {
        for order in 0..MMC5TEST_BANK_ORDERS.len() {
            assert_eq!(
                usize::from(core.read_memory(MMC5TEST_BANKORDER)),
                order,
                "bank order"
            );
            let got: [u8; 8] =
                core::array::from_fn(|i| core.read_memory(MMC5TEST_DATABANKS + i as u16));
            assert_eq!(
                got,
                mmc5_expected_databanks(order, sprites_8x16),
                "order {order}, 8x16 sprites: {sprites_8x16}"
            );
            tap(&mut core, Button::Right);
        }
        tap(&mut core, Button::Start);
    }
}

/// Steps to scanline 120, well after the vblank routine has finished.
fn run_to_mid_frame(core: &mut NesCore) {
    while core.ppu_scanline() != 120 {
        core.execute(Command::StepCpu)
            .expect("instruction should step");
    }
}

/// `mmc5exram.nes` copies its raster routine into ExRAM (mode 2, CPU RAM)
/// and calls it every vblank: each call advances the six bar positions
/// (`rbars`, `$04-$09`) by one and redraws the colour table (`ctabl`,
/// `$0A-$CB`). Both only happen if the code runs correctly from `$5C00`.
#[test]
fn mmc5_exram_runs_code_copied_into_it() {
    const RBARS: u16 = 0x04;
    const CTABL: u16 = 0x0A;
    let rom = read_rom("mmc5/mmc5exram.nes");
    let mut core = boot(&rom);
    step_frames(&mut core, 20);
    run_to_mid_frame(&mut core);
    let before: [u8; 6] = core::array::from_fn(|i| core.read_memory(RBARS + i as u16));
    step_frames(&mut core, 10);
    run_to_mid_frame(&mut core);
    let after: [u8; 6] = core::array::from_fn(|i| core.read_memory(RBARS + i as u16));
    for (bar, (b, a)) in before.iter().zip(after).enumerate() {
        assert_eq!(
            a,
            b.wrapping_add(10),
            "bar {bar} should move once per frame"
        );
    }

    // Re-derive the colour table do_rast built from the positions it used
    // (one less than now), with the sine and colour tables from PRG ROM.
    let prg = &rom[16..];
    let find = |needle: &[u8]| {
        prg.windows(needle.len())
            .position(|window| window == needle)
            .expect("table in PRG ROM")
    };
    let coltab = find(&[0x14, 0x10, 0x18, 0x08, 0x0C, 0x04]);
    let sinetab = &prg[coltab + 6..coltab + 6 + 256];
    // A bar near the bottom writes one byte past the cleared $C2.
    let mut table = [0_u8; 0xC3];
    for bar in (0..6).rev() {
        let pos = usize::from(sinetab[usize::from(after[bar].wrapping_sub(1))]);
        let colour = prg[coltab + bar] | 0x80;
        table[pos] = colour;
        table[pos + 4] = colour;
        table[pos + 1] = colour | 0x40;
        table[pos + 3] = colour | 0x40;
        table[pos + 2] = colour | 0x60;
    }
    let got: Vec<u8> = (0..0xC2_u16).map(|i| core.read_memory(CTABL + i)).collect();
    assert_eq!(got, table[..0xC2].to_vec(), "ctabl");
}
