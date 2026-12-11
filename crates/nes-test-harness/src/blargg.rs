//! Runner for blargg's test ROMs, which report through the `$6000` status
//! protocol: `$6001-$6003` hold the signature `DE B0 61` once the result is
//! valid, `$6000` is the status (`0` pass, `$80` running, `$81` needs a
//! reset, any other value the failing case) and `$6004` starts the
//! zero-terminated result text.

use nes_core::{Command, NesCore};

/// Frames a blargg test may take before it is called hung.
pub const BLARGG_MAX_FRAMES: u32 = 1_200;

/// Runs a blargg-shell ROM until it reports a result at `$6000` and returns
/// `(status, text)`: status 0 is a pass, anything else the failing case.
///
/// # Panics
///
/// Panics if the ROM does not load, a frame fails to step, or no result is
/// reported within [`BLARGG_MAX_FRAMES`] frames.
#[must_use]
pub fn run_blargg(rom: &[u8]) -> (u8, String) {
    run_blargg_within(rom, BLARGG_MAX_FRAMES)
}

/// [`run_blargg`] with a frame budget of `max_frames`, for the few test
/// ROMs that run longer than [`BLARGG_MAX_FRAMES`] (Bisqwit's
/// `test_ppu_read_buffer` takes about 1,300 frames).
///
/// # Panics
///
/// As [`run_blargg`], with `max_frames` as the limit.
#[must_use]
pub fn run_blargg_within(rom: &[u8], max_frames: u32) -> (u8, String) {
    let mut core = NesCore::new();
    core.load_ines_rom(rom).expect("ROM should load");
    for _ in 0..max_frames {
        core.execute(Command::StepFrame).expect("frame should step");
        let signature = [0x6001, 0x6002, 0x6003].map(|addr| core.read_memory(addr));
        let status = core.read_memory(0x6000);
        if signature == [0xDE, 0xB0, 0x61] && status < 0x80 {
            return (status, blargg_text(&core));
        }
    }
    panic!(
        "no result after {max_frames} frames; status {:#04X}, text: {}",
        core.read_memory(0x6000),
        blargg_text(&core)
    );
}

/// The result text a blargg ROM wrote at `$6004`.
#[must_use]
pub fn blargg_text(core: &NesCore) -> String {
    let bytes: Vec<u8> = (0x6004_u16..0x7000)
        .map(|addr| core.read_memory(addr))
        .take_while(|&byte| byte != 0)
        .collect();
    String::from_utf8_lossy(&bytes).trim().to_owned()
}

/// Asserts that the blargg ROM `rom` (named `name` in the message) passes.
///
/// # Panics
///
/// Panics with the ROM's result text when it reports a failure, or as
/// [`run_blargg`] does.
pub fn assert_blargg_passes(name: &str, rom: &[u8]) {
    let (status, text) = run_blargg(rom);
    assert_eq!(status, 0, "{name} failed (code {status}): {text}");
}

/// [`assert_blargg_passes`] with a frame budget of `max_frames`.
///
/// # Panics
///
/// As [`assert_blargg_passes`].
pub fn assert_blargg_passes_within(name: &str, rom: &[u8], max_frames: u32) {
    let (status, text) = run_blargg_within(rom, max_frames);
    assert_eq!(status, 0, "{name} failed (code {status}): {text}");
}
