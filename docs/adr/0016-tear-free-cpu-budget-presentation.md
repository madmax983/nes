# ADR 0016: Present the Last Finished Frame in CPU-Budget Mode

**Date:** 2026-12-13
**Status:** Accepted
**Context:** `crates/nes-desktop/src/present.rs` (`CompletedFrame`),
`crates/nes-desktop/src/main.rs` (`advance_core_for_host_frame`, redraw),
`crates/nes-proof/src/frame_present.rs`

---

## Context

Tecmo Super Bowl on the macOS desktop build showed yard lines broken
sideways partway down the field. The emulated picture was correct:
`StepFrame` output of the same ROM, same inputs, is clean on trunk and on
commits before ADR 0008/0009. The desktop was running with
`step_mode = "cpu"` and `cpu_steps_per_frame = 10000` in its `nes.toml`.

In that mode each host frame runs a fixed number of instructions, which
ends anywhere inside an NES frame. The PPU has one framebuffer and draws
into it as it goes, so the window showed the new frame above the current
scanline and the previous frame below it. In a game that scrolls every
frame the two parts sit at different scroll positions and every vertical
line breaks at the seam, which moves each host frame.

## Decision

The desktop keeps a copy of the last finished frame (`CompletedFrame`) and
shows it in CPU-budget mode.

- After every instruction, `capture_if_finished` copies the framebuffer
  when the PPU frame counter moved forward by exactly one. That is the same
  point where `Command::StepFrame` stops, so the copy is pixel-identical to
  what frame mode would show for that frame.
- Any other counter change (reset or ROM load to 0, rewind, state load) is
  not a frame boundary. It resynchronises and copies nothing.
- `present_into` shows the copy only while the core is still drawing the
  frame after it (`frame == ppu_frame_counter()`). Otherwise the copy is
  stale and the live framebuffer is shown, so paused state loads and
  rewinds still display immediately.
- Frame mode is unchanged: it already stops on a boundary.

The copy lives in the desktop, not in `nes-core`. A second framebuffer in
the core would cost every frontend, including the ESP32-S3 target
(ADR 0004), 61 KiB for a problem only fixed-budget stepping has.

## Verification

- `present::tests::cpu_budget_mid_frame_presents_a_finished_frame_not_a_torn_one`:
  the MMC3 IRQ stress ROM in budgets of 3,333 instructions. Every presented
  picture must equal a `StepFrame` frame, and the test asserts the live
  framebuffer really was torn at some point. Showing the live framebuffer
  (the old behaviour) fails it.
- Further tests: capture equals `StepFrame` output, nothing is captured
  before the first boundary, counter jumps don't capture, stale copies fall
  back to the live framebuffer.
- Verus, `nes-proof/src/frame_present.rs`: a copy is taken only on a +1
  counter step, and the held copy is shown only when its tag is a real
  boundary equal to the current counter.

## Consequences

- CPU-budget mode no longer tears. It still runs at the budget's speed
  rather than 60 NES frames per second (about 8,000 instructions per NES
  frame), so `step_mode = "frame"` remains the right setting for playing.
- One extra 240 KiB RGBA copy per finished frame in CPU-budget mode only.
