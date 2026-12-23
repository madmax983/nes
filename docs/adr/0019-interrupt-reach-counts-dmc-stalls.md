# ADR 0019: Interrupt Reach Counts DMC Stalls

**Date:** 2026-12-22
**Status:** Accepted
**Context:** `crates/nes-core/src/api.rs` (`MAX_DMC_STALL_CYCLES`,
`run_side_effect_free_cycles`, `replay_cpu_bus_side_effects`),
`crates/nes-core/src/apu.rs` (`irq_may_rise_within`)

---

## Context

The 6502 polls NMI and IRQ on an instruction's next-to-last cycle (ADR 0011).
The core runs the instruction's hardware time in one burst when no interrupt
line can change during it, and splits the burst at the poll cycle otherwise.
"During it" was the instruction's own length. A DMC sample fetch stalls the
CPU for 4 more cycles, and the PPU runs on through them.

So when only the stall brought the vblank edge into the instruction, the burst
was not split, and the NMI was taken right after the instruction even if the
CPU had polled before the stall. Whether that happened depended on the step
mode: with the APU deferred (ADR 0017), `StepFrame` splits the burst whenever a
fetch is near and IRQs are enabled, while `StepCpu` did not. The two could
take the same NMI one instruction apart and then run different machines.

## Decision

Every "can an interrupt rise during this instruction" check adds
`MAX_DMC_STALL_CYCLES` (8) to the instruction's length. One instruction sees at
most two fetches: right after `$4015` starts a sample, the first byte can move
to the shift register at once and make room for a second. For the same reason
the DMC IRQ check counts two remaining bytes, not one.

The check is conservative: too long a reach only splits a burst that did not
need it, which gives the same result.

## Consequences

- `StepFrame` and `StepCpu` leave the same state with DMC playback on.
  `tests/deferred_stepping.rs` compares them over 150 random programs on each
  of six mappers. Without the fix, programs on every mapper differ.
- An NMI (or IRQ) that a stall brings in after the poll is taken one
  instruction later than before. Save states load as before, but a recorded
  input sequence can replay differently from such a point on.
- The recorded hashes in that test changed for four of the six mappers. The
  `hot_loop_golden` hashes, whose ROMs play no samples, did not.
