# ADR 0012: APU Frame Sequencer on Hardware Cycles, Cycle-Exact `$4015` Reads

**Date:** 2026-12-11
**Status:** Accepted
**Context:** `crates/nes-core/src/apu.rs` (`clock_frame_sequencer`,
`write_frame_counter`, `step_frame_write`, `DMC_RATE_TABLE`),
`crates/nes-core/src/api.rs` (`cycle_exact_register`,
`replay_cpu_bus_side_effects`), `crates/nes-proof/src/apu_frame_sequencer.rs`,
`roms/apu-tests/`

---

## Context

blargg's `apu_test` 4-jitter, 5-len_timing, 6-irq_flag_timing and
8-dmc_rates failed. Three causes:

1. **The frame sequencer ran at twice the hardware rate.** Its step
   constants (3729, 7457, 11186, 14916, 18641) are the nesdev figures in
   *APU* cycles (3728.5, 7456.5, ...), but `Apu::step_cpu_cycle` advances
   them once per *CPU* cycle. Envelopes, length counters, sweeps and the
   linear counter clocked twice as often as on hardware and the frame IRQ
   fired every 14,916 CPU cycles instead of 29,830.
2. **`$4015` read the instruction-start image.** ADR 0011 made `$2002`
   reads exact by re-running an instruction whose read saw a stale value;
   `$4015` still answered from the image synced before the instruction,
   so a frame IRQ flag raised during it was missed for a whole instruction.
3. **DMC rate 13 was 85 cycles**; NTSC hardware uses 84.

## Decision

- Frame sequencer steps in CPU cycles after the sequencer restarts:
  quarter frames at 7457, 14913, 22371 and 29829 (4-step) or 37281
  (5-step); half frames at 14913 and the last step; in 4-step mode the IRQ
  flag is raised on 29828, 29829 and 29830 (so an acknowledge on the first
  two does not stick), and the sequence wraps after 29830 / 37282.
- A `$4017` write sets the IRQ inhibit at once, but the mode change and
  sequencer restart land 3 CPU cycles after the write cycle, or 4 when the
  write is on an odd cycle. 5-step mode clocks every unit as it restarts.
  The pending write is two fields (`frame_write_value`,
  `frame_write_delay`) in `Apu` and `ApuSnapshot` (`#[serde(default)]`,
  so older save states still load).
- The re-run check in `replay_cpu_bus_side_effects` now asks
  `cycle_exact_register(addr)`: `PPUSTATUS` for `$2002`, the APU status for
  `$4015`. The re-run model and its termination proof
  (`status_read_rerun.rs`) are about any register whose value is a function
  of the cycle, so they cover `$4015` unchanged.
- `DMC_RATE_TABLE[13] = 84`.

## Proof

`nes-proof/src/apu_frame_sequencer.rs` models the sequencer one CPU cycle
at a time, pending `$4017` writes included, and proves that `frame_cycle`
stays below the end of the current mode's sequence (so it never saturates
and always wraps), that a write's delay stays at most 4, and that the
frame-IRQ half of `Apu::irq_may_rise_within(n)` is sound: when it is
false, the flag does not rise in the next `n` cycles. The core relies on
that predicate to skip the mid-instruction IRQ poll split (ADR 0010).

## Consequences

- `apu_test` 1-8 pass and run in CI (`rom_apu_tests.rs`).
- Audio changes: envelope decay, length-counter cutoffs and sweeps now run
  at hardware speed (they were twice as fast). `hot_loop_golden` and
  `representation_golden` audio/state hashes were recaptured; every
  framebuffer of the hot-loop scenarios is identical before and after.
- Tests that encoded the old schedule (`apu_hardware_fidelity`,
  `dot_hardware_timing`) were updated to the hardware one.
- Not modelled: Mesen's one-cycle block on a frame clock right after
  another; no test ROM in the suite needs it.
