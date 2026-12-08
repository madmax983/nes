//! Runs the per-frame work a desktop host does (step a frame, drain one audio
//! chunk, copy the RGBA framebuffer, record a rewind snapshot) so a heap
//! profiler sees the same allocation pattern as a real session.
//!
//! ```text
//! cargo build --release -p nes-rewind --example frame_loop_allocs
//! valgrind --tool=dhat target/release/examples/frame_loop_allocs 600
//! ```
//!
//! Compare two frame counts: the difference in "Total ... blocks" is the
//! per-frame allocation count.
use nes_core::{AUDIO_CHUNK_SAMPLES, Command, FRAME_RGBA_BYTES, NesCore};
use nes_rewind::worker::{TimeMachine, TimeMachineConfig};

const HOMEBREW_ROM: &[u8] = include_bytes!("../../../roms/homebrew/homebrew.nes");

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = std::env::args().skip(1);
    let frames: u32 = args.next().map_or(Ok(600), |s| s.parse())?;
    let rom = match args.next() {
        Some(path) => std::fs::read(path)?,
        None => HOMEBREW_ROM.to_vec(),
    };
    let mut core = NesCore::new();
    core.load_ines_rom(&rom)?;
    let mut time_machine = TimeMachine::new(TimeMachineConfig::default());
    let mut frame_rgba = vec![0_u8; FRAME_RGBA_BYTES];
    let mut audio = [0_i16; AUDIO_CHUNK_SAMPLES];
    for _ in 0..frames {
        core.execute(Command::StepFrame)?;
        core.fill_audio_chunk_i16(&mut audio);
        core.fill_framebuffer_rgba(&mut frame_rgba);
        time_machine.record_frame(&core);
        // Give the worker a chance to drain so records aren't all dropped.
        std::thread::yield_now();
    }
    println!(
        "{frames} frames, last pixel {}",
        frame_rgba[FRAME_RGBA_BYTES - 1]
    );
    Ok(())
}
