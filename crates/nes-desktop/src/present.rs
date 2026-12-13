//! Tear-free presentation for CPU-budget stepping.
//!
//! The PPU draws into a single framebuffer as it goes. `step_mode = "frame"`
//! always stops on a frame boundary, so the framebuffer is a finished picture
//! when the window redraws. `step_mode = "cpu"` runs a fixed number of
//! instructions per host frame, which stops anywhere in the frame: the top of
//! the framebuffer is the new frame and the bottom is still the previous one.
//! In a scrolling game the two halves sit at different scroll positions, so
//! vertical lines (Tecmo Super Bowl's yard lines) break at the seam.
//!
//! [`CompletedFrame`] keeps a copy of the last framebuffer the PPU finished,
//! taken at the same point where `Command::StepFrame` would have stopped, and
//! the window presents that copy instead of the half-drawn one.

use nes_core::{FRAME_RGBA_BYTES, NesCore};

/// The last finished frame, captured at a PPU frame boundary.
///
/// Invariant: when `frame` is `Some(n)`, `rgba` holds the framebuffer exactly
/// as it was right after the instruction that moved the PPU frame counter to
/// `n`, which is what `Command::StepFrame` leaves behind.
#[derive(Debug, Clone)]
pub struct CompletedFrame {
    rgba: Vec<u8>,
    frame: Option<u64>,
    seen_counter: u64,
}

impl CompletedFrame {
    /// Starts watching `core`. Nothing is captured until the PPU finishes the
    /// frame it is drawing now.
    #[must_use]
    pub fn new(core: &NesCore) -> Self {
        Self {
            rgba: vec![0; FRAME_RGBA_BYTES],
            frame: None,
            seen_counter: core.ppu_frame_counter(),
        }
    }

    /// Copies the framebuffer if the PPU frame counter moved forward by one
    /// since the last call. Call it after every instruction. Returns `true`
    /// when it copied.
    ///
    /// Any other change of the counter (a reset or ROM load back to 0, a
    /// rewind, a state load) is not a frame boundary, so the framebuffer may
    /// be half drawn: it only resynchronises and copies nothing.
    pub fn capture_if_finished(&mut self, core: &NesCore) -> bool {
        let counter = core.ppu_frame_counter();
        let finished = self.seen_counter.checked_add(1) == Some(counter);
        self.seen_counter = counter;
        if !finished {
            return false;
        }
        core.fill_framebuffer_rgba(&mut self.rgba);
        self.frame = Some(counter);
        true
    }

    /// The PPU frame counter value at which the held frame was captured.
    #[must_use]
    pub const fn frame(&self) -> Option<u64> {
        self.frame
    }

    /// Writes the picture to show into `out` (`FRAME_RGBA_BYTES` long).
    ///
    /// That is the captured frame while the core is still drawing the frame
    /// after it. If the core moved elsewhere without passing a frame boundary
    /// here (state load, rewind, reset, ROM load), the copy is stale, so the
    /// core's live framebuffer is shown instead.
    pub fn present_into(&self, core: &NesCore, out: &mut [u8]) {
        if self.frame == Some(core.ppu_frame_counter()) {
            out.copy_from_slice(&self.rgba);
        } else {
            core.fill_framebuffer_rgba(out);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nes_core::Command;
    use std::collections::HashMap;

    const IRQ_STRESS_MMC3: &[u8] = include_bytes!("../../../roms/homebrew/irq_stress_mmc3.nes");
    const HOMEBREW: &[u8] = include_bytes!("../../../roms/homebrew/homebrew.nes");

    fn core_for(rom: &[u8]) -> NesCore {
        let mut core = NesCore::new();
        core.load_ines_rom(rom).expect("in-repo ROM loads");
        core
    }

    /// Every finished frame of `frames` `StepFrame` calls, keyed by the PPU
    /// frame counter it ended on.
    fn reference_frames(rom: &[u8], frames: usize) -> HashMap<u64, Vec<u8>> {
        let mut core = core_for(rom);
        (0..frames)
            .map(|_| {
                core.execute(Command::StepFrame).expect("step frame");
                (core.ppu_frame_counter(), core.framebuffer_rgba())
            })
            .collect()
    }

    #[test]
    fn nothing_is_captured_until_a_frame_finishes() {
        let mut core = core_for(HOMEBREW);
        let mut completed = CompletedFrame::new(&core);
        assert!(!completed.capture_if_finished(&core));
        core.execute(Command::StepCpu).expect("step cpu");
        assert!(!completed.capture_if_finished(&core));
        assert_eq!(completed.frame(), None);
    }

    #[test]
    fn captures_exactly_what_step_frame_leaves_behind() {
        let reference = reference_frames(IRQ_STRESS_MMC3, 40);
        let mut core = core_for(IRQ_STRESS_MMC3);
        let mut completed = CompletedFrame::new(&core);
        let mut captures = 0;
        while captures < 30 {
            core.execute(Command::StepCpu).expect("step cpu");
            if completed.capture_if_finished(&core) {
                captures += 1;
                let frame = completed.frame().expect("captured");
                let mut shown = vec![0; FRAME_RGBA_BYTES];
                completed.present_into(&core, &mut shown);
                assert!(
                    reference[&frame] == shown,
                    "frame {frame} differs from StepFrame"
                );
            }
        }
    }

    /// Regression for the Tecmo Super Bowl report: a CPU budget that ends in
    /// the middle of a frame must still show a finished frame, never the
    /// half-new, half-old live framebuffer.
    #[test]
    fn cpu_budget_mid_frame_presents_a_finished_frame_not_a_torn_one() {
        let reference = reference_frames(IRQ_STRESS_MMC3, 80);
        let mut core = core_for(IRQ_STRESS_MMC3);
        let mut completed = CompletedFrame::new(&core);
        let mut shown = vec![0; FRAME_RGBA_BYTES];
        let mut live_was_torn = false;
        // 3,333 instructions is roughly 40% of a frame, so successive budgets
        // end at different scanlines.
        for _ in 0..150 {
            for _ in 0..3_333 {
                core.execute(Command::StepCpu).expect("step cpu");
                completed.capture_if_finished(&core);
            }
            let Some(frame) = completed.frame() else {
                continue;
            };
            completed.present_into(&core, &mut shown);
            assert!(
                reference[&frame] == shown,
                "presented frame is not finished frame {frame}"
            );
            let live = core.framebuffer_rgba();
            live_was_torn |= !reference.values().any(|finished| *finished == live);
        }
        assert!(
            live_was_torn,
            "the test ROM never tore, so this test cannot catch the bug"
        );
    }

    #[test]
    fn stale_capture_falls_back_to_live_framebuffer() {
        let mut core = core_for(HOMEBREW);
        let mut completed = CompletedFrame::new(&core);
        while !completed.capture_if_finished(&core) {
            core.execute(Command::StepCpu).expect("step cpu");
        }
        // Moving the core without passing through capture_if_finished (as a
        // rewind or state load does) makes the copy stale.
        core.execute(Command::StepFrame).expect("step frame");
        core.execute(Command::StepFrame).expect("step frame");
        let mut shown = vec![0; FRAME_RGBA_BYTES];
        completed.present_into(&core, &mut shown);
        assert!(shown == core.framebuffer_rgba());
    }

    #[test]
    fn counter_jump_resyncs_without_capturing_a_half_drawn_frame() {
        let mut core = core_for(HOMEBREW);
        for _ in 0..5 {
            core.execute(Command::StepFrame).expect("step frame");
        }
        let mut completed = CompletedFrame::new(&core);
        // A reset or ROM load puts the counter back to 0 mid-stream.
        core.load_ines_rom(HOMEBREW).expect("reload");
        core.execute(Command::StepCpu).expect("step cpu");
        assert!(!completed.capture_if_finished(&core));
        assert_eq!(completed.frame(), None);
        // The next real boundary after the jump is captured again.
        while !completed.capture_if_finished(&core) {
            core.execute(Command::StepCpu).expect("step cpu");
        }
        assert_eq!(completed.frame(), Some(core.ppu_frame_counter()));
    }
}
