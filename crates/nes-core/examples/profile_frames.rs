//! Runs a ROM for a fixed number of frames and prints ms/frame, so a sampling
//! profiler (`perf record`, `samply`) has a steady hot loop to look at and
//! A/B timing runs have a standalone binary.
//!
//! ```text
//! CARGO_PROFILE_RELEASE_DEBUG=true cargo build --release -p nes-core --example profile_frames
//! perf record -g target/release/examples/profile_frames 3000 [path/to/rom.nes]
//! ```
//!
//! Defaults to the in-repo homebrew ROM. The first 120 frames (reset and PPU
//! warm-up) are not timed. The last line ends with an output fingerprint
//! (state hash + framebuffer) that must match between differently compiled
//! binaries.
use nes_core::{Command, NesCore};

const HOMEBREW_ROM: &[u8] = include_bytes!("../../../roms/homebrew/homebrew.nes");
const WARMUP_FRAMES: u32 = 120;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = std::env::args().skip(1);
    let frames: u32 = args.next().map_or(Ok(3000), |s| s.parse())?;
    let rom = match args.next() {
        Some(path) => std::fs::read(path)?,
        None => HOMEBREW_ROM.to_vec(),
    };
    let mut core = NesCore::new();
    core.load_ines_rom(&rom)?;
    for _ in 0..WARMUP_FRAMES {
        core.execute(Command::StepFrame)?;
    }
    let start = std::time::Instant::now();
    for _ in 0..frames {
        core.execute(Command::StepFrame)?;
    }
    let elapsed = start.elapsed();
    // Output fingerprint, so differently compiled binaries (PGO, LTO, ...) can
    // be checked for bit-identical emulation, not just timed.
    let mut fingerprint = core.state_hash();
    for byte in core.framebuffer_rgba() {
        fingerprint = (fingerprint ^ u64::from(byte)).wrapping_mul(0x0000_0100_0000_01b3);
    }
    println!(
        "{frames} frames in {elapsed:?} ({:.3} ms/frame), output {fingerprint:016x}",
        elapsed.as_secs_f64() * 1000.0 / f64::from(frames)
    );
    Ok(())
}
