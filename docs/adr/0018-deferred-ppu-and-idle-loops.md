# ADR 0018: Deferred PPU Stepping, Lazy Register Image, Idle-Loop Skipping

**Date:** 2026-12-22
**Status:** Accepted
**Context:** `crates/nes-core/src/api.rs` (`PpuDeferral`, `run_ppu_dots`,
`skip_idle_loop`), `crates/nes-core/src/ppu.rs` (`quiet_dots`,
`prepare_bg_line`, `render_span_pixels`), `crates/nes-core/src/cpu/engine.rs`
(`next_may_access_registers`), `irq_quiet_dots` in the MMC3, MMC5 and FME-7
mappers, `crates/nes-proof/src/ppu_deferral.rs`

---

## Context

ADR 0017 named the 6502 interpreter and its per-instruction bookkeeping as the
next target. A `perf` profile of trunk (share of self time):

| Symbol | homebrew | sprite_stress |
|---|---|---|
| `Ppu::render_span_pixels` | 25% | 38% |
| `NesCore::step_single_instruction` | 16% | 14% |
| `Cpu::step_with_trace_and_cycles` | 13% | 10% |
| `Ppu::cpu_register_image` | 9% | 6% |
| `Ppu::fetch_bg_tile_planes` + `bg_tile_key` | 10% | 7% |
| `Cpu::read` | 7% | 6% |

The costs share one cause. The register image was rebuilt before every
instruction, so the PPU had to be up to date before every instruction, so it
rendered in spans of 6 to 21 pixels and paid the span set-up each time.

## Decision

1. **Refresh the register image only for instructions that can read it.**
   `Cpu::next_may_access_registers` looks at the next instruction's bytes and,
   for the indirect modes, its pointer. It answers whether the instruction
   can touch `$2000-$5FFF`. It may say yes needlessly, never no wrongly.
2. **Defer the PPU, as ADR 0017 defers the APU.** `Ppu::quiet_dots` is the
   horizon: the dots during which the NMI latch and the frame counter cannot
   change. It ends before the vblank edge and before the pre-render line.
   Mappers with an IRQ counter shorten it with `irq_quiet_dots`.
   `run_ppu_dots` adds bursts to a debt while they fit. The debt is paid
   before any register image refresh, any bus side effect at `$2000` or
   above, `$2002` re-run checks, DMC and OAM DMA, the split interrupt poll,
   and at the end of every stepping command. MMC2/MMC4 watch every pattern
   fetch, so their horizon is always zero.
3. **Build the background line a tile at a time.** The nametable row,
   attribute row and pattern row are worked out once per line, and eight
   pixels are combined at once in a `u64`. The composition loops select
   without branches, so they vectorize.
4. **Skip idle loops.** Many games spend the rest of the frame in
   `JMP self`, or polling a RAM flag that the NMI handler sets. When one
   round of a loop is made only of pure instructions (no store, stack or
   register access, no interrupt, no `CLI`) and ends with the CPU registers
   it began with, every later round is the same until an interrupt.
   `skip_idle_loop` then runs as many whole rounds as fit in both horizons as
   one hardware burst. The round's length is counted from instruction cycles,
   not the cycle counter, which also counts DMC stalls. Only `StepFrame` does
   this.
5. **Work-RAM writes no longer take the per-cycle replay path.** They have
   no side effect outside the CPU's own memory.

`NesCore::read_memory` can show the register image after a command, so
`StepFrame` refreshes it for every instruction on the pre-render line, where
the last instruction of a frame always starts. What it shows is unchanged.

## Verification

- `tests/deferred_stepping.rs` runs random programs that reach PPU, APU,
  controller and mapper registers through every kind of addressing mode, on
  NROM, MMC1, MMC2, MMC3, MMC5 and FME-7. `StepFrame` must leave the same
  save state, picture, sound and register image as one `StepCpu` per
  instruction, and output recorded from the core before this change.
- While developing, 1,800 such programs were run for 8 frames each on trunk
  and on this change: every save state, picture, sample and all 64 KiB of
  CPU-visible memory were equal.
- The `hot_loop_golden` hashes are unchanged.
- `register_access_prediction_is_sound` (proptest) checks the prediction
  against the bus trace for all 256 opcodes. `quiet_dots_hide_no_visible_change`
  and the mappers' `irq_quiet_dots_*` tests check the horizons dot by dot.
- `nes-proof/src/ppu_deferral.rs` proves that the PPU horizon never reaches a
  visible event, that the page test covers index carries, and that repeating
  an idle round changes nothing.

## Results

`profile_frames 600`, default release build, best of 9 interleaved runs on a
shared 4-core cloud VM (ms per frame). The middle column is a build with
everything but idle-loop skipping, for games that never idle.

| ROM | Trunk | Without idle skip | This change |
|---|---|---|---|
| homebrew (NROM) | 0.62 | 0.33 | 0.10 |
| sprite_stress | 1.14 | 0.43 | 0.20 |
| irq_stress_mmc3 | 1.46 | 0.62 | 0.67 |
| irq_stress_fme7 | 1.14 | 0.73 | 0.48 |
| irq_stress_mmc5 | 0.97 | 0.53 | 0.31 |

The test ROMs idle for most of the frame, so the last column flatters. The
VM's timings vary by about 10% between runs, which is all that separates the
last two MMC3 numbers.

## Consequences

- Games that idle gain the most. A game that computes through the whole frame
  gets the middle column of the table. One that polls `$2002` or `$4015` in a loop
  catches the PPU up on every poll, as before.
- `StepCpu` and the desktop's CPU-budget mode catch up after every
  instruction and skip nothing, so they gain little.
- New PPU or mapper state that the CPU can see without a register access
  must bound `quiet_dots` or `irq_quiet_dots`. New code in `api.rs` that
  reads or changes the PPU inside a stepping command must call `flush_ppu`
  first.
- **Known, not changed here:** when a DMC sample fetch stalls the CPU into
  the vblank edge, `StepFrame` and `StepCpu` can take the NMI one instruction
  apart, because `nmi_may_rise_within` does not count the stall. Trunk did
  this before this change. The step-mode comparison therefore runs without
  DMC playback; the recorded-output test covers it.

## How to re-measure

```text
cargo build --release -p nes-core --example profile_frames
target/release/examples/profile_frames 3000 [rom]
```
