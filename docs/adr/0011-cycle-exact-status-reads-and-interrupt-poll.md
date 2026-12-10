# ADR 0011: Cycle-Exact `$2002` Reads, Interrupt Poll Point and Vblank Races

**Date:** 2026-12-10
**Status:** Accepted
**Context:** `crates/nes-core/src/api.rs` (`step_single_instruction`,
`replay_cpu_bus_side_effects`, `advance_cycle_polling_interrupts`),
`crates/nes-core/src/cpu/engine.rs` (`set_read_override`, `registers`),
`crates/nes-core/src/ppu.rs` (`on_status_read`, `write_ctrl`, odd-frame
skip), `crates/nes-proof/src/status_read_rerun.rs`, `roms/ppu-tests/`,
issue #1531

---

## Context

ADR 0010 left blargg `mmc3_test_2` 4-scanline_timing `#[ignore]`d. The
test times the MMC3 IRQ to the PPU dot against `$2002` reads, and blargg
`ppu_vbl_nmi` 02, 04 to 08 and 10 fail for related reasons.

The core runs a whole 6502 instruction against a memory image taken at the
instruction's start, then replays its bus side effects cycle by cycle
against the PPU, APU and mapper. A `$2002` read therefore returned
`PPUSTATUS` as it was up to 7 CPU cycles (21 dots) before the read. Worse,
the replay then applied the read's side effect on the right cycle, so a
vblank flag set between the instruction's start and its read cycle was
cleared without the CPU ever seeing it, and a `bit $2002` wait loop could
miss a whole frame.

Once reads were exact, three more dot-level gaps showed up, each pinned by
a `ppu_vbl_nmi` ROM:

- the CPU sampled IRQ and NMI at the end of the next-to-last cycle; it
  must sample one dot into it (05-nmi_timing, mmc3 4-scanline_timing);
- reads and `$2000` writes within a dot or two of the vblank edges race
  the flag and the NMI (02, 04, 06, 07, 08);
- a `$2001` write on the two dots before the odd-frame skip is not seen
  by the skip (10-even_odd_timing).

## Decision

### Re-run an instruction whose `$2002` read was wrong

Rather than make the CPU core call back into the PPU on every bus access (a
rewrite of the 6502 core and of the batched hardware advance from ADRs 0008
and 0009), keep the run-then-replay design and fix the one case it gets
wrong:

1. Before the instruction, save the CPU registers (`Cpu::registers`, no
   memory copy).
2. Run the instruction. Each MMIO read records the value it latched.
3. Replay. At a `$2002` read, the hardware has run exactly the cycles before
   the read, so `PPUSTATUS` is now correct. If it differs from the latched
   value, stop before that cycle's side effects.
4. Restore the registers, pin the correct value to that bus cycle with
   `Cpu::set_read_override`, run the instruction again and resume the
   replay at that cycle. Side effects before it already ran and are skipped.

A re-run is exact because nothing before the read cycle changes: the bus
pattern up to a read does not depend on the value it returns, and the only
instruction memory writes before a `$2002` read are to `$2002` itself
(read-modify-write), which the override covers. Each re-run pins a cycle
that was not pinned before, so an instruction re-runs at most 8 times, and
only when the status changes between the instruction's start and its read. `nes-proof/src/status_read_rerun.rs` proves
termination, that every read finally returns its cycle's status, and that
every cycle's hardware time and side effects run exactly once.

```mermaid
flowchart TD
    S[Save registers] --> R[Run instruction on CPU image]
    R --> P[Replay from resume cycle]
    P --> Q{$2002 read value == PPUSTATUS now?}
    Q -- yes --> N[Apply side effects, next cycle]
    N --> P
    Q -- no --> O[Restore registers, override read on that cycle, resume = that cycle]
    O --> R
    P -- all cycles done --> D[Take NMI / IRQ by the poll]
```

### Interrupt poll one dot into the next-to-last cycle

`replay_cpu_bus_side_effects` now samples IRQ and the NMI latch
`INTERRUPT_POLL_DOT = 1` dots into the next-to-last cycle, after the APU's
step for that cycle. An NMI edge after that point is taken after the next
instruction instead of this one (04-nmi_control "immediate occurrence
should be after NEXT instruction", 05-nmi_timing). The dot was found by
the ROMs: with `$2002` reads at the start of their cycle, the end of the
cycle (the old sample) is two dots too late for 4-scanline_timing and
05-nmi_timing, and one dot in passes both and every other test. The split only happens when a line could change
in that cycle: an IRQ source that could rise (ADR 0010 predicates) or the
vblank edge within reach (`Ppu::nmi_may_rise_within`). Otherwise the sample
is read with no catch-up, as before.

### Vblank and odd-frame races

| Event at PPU position | Effect | ROM |
|---|---|---|
| `$2002` read at (241, 0) | Reads clear; flag and NMI not set this frame | 02, 06 |
| `$2002` read at (241, 1-2) | Reads set; NMI cancelled | 06 |
| `$2000` NMI enable at (261, 0) | No NMI (flag clears before the write lands) | 07 |
| `$2000` NMI disable at (241, 1-2) | NMI cancelled | 08 |
| `$2001` write at (261, 338-339) | Odd-frame skip uses the old mask | 10 |

Positions are where the core has the PPU when it applies the access, at
the start of the access's CPU cycle. The suppression flag and the mask
seen by the skip are in the PPU snapshot (`#[serde(default)]`, so older
save states load).

## Results

All 10 `ppu_vbl_nmi` ROMs and `mmc3_test_2` 1 to 5 pass (6 as MMC3A, as
before). `ppu_vbl_nmi` is vendored in `roms/ppu-tests/` and runs in CI.
blargg `cpu_interrupts_v2` 2 and 3 still fail (NMI hijacking BRK and IRQ
is not modelled), but their first three result lines now match hardware,
which they did not before. Other blargg suites checked locally
(`instr_timing`, `apu_test`, `ppu_open_bus`, `oam_read`) give the same
results as before.

### Performance

`cargo bench -p nes-core --bench frame_throughput`, fastest of 100 samples,
two runs each, before and after (divan medians are noisy on this host):

| Bench | Before | After |
|---|---|---|
| `homebrew_rom_frame_warm` | 0.74 ms | 0.73 ms |
| `sprite_stress_frame_warm` | 1.01-1.02 ms | 1.01-1.03 ms |
| `mapper_irq_frame_warm` mmc3 | 1.26-1.27 ms | 1.26-1.30 ms |
| `mapper_irq_frame_warm` fme7 | 1.21 ms | 1.20 ms |
| `mapper_irq_frame_warm` mmc5 | 1.03-1.04 ms | 0.99-1.04 ms |

No measurable cost: a re-run happens only when the status changes inside
an instruction, and the poll split only near a possible edge.

### Golden hashes

All six `hot_loop_golden` hashes change; we checked why by comparing
per-frame framebuffers with trunk:

- homebrew and sprite stress boot with `bit $2002` vblank waits that trunk
  could miss (above). They now boot 1 and 2 frames sooner. After that
  shift every frame matches trunk except 1 to 4 pixels at the left of
  row 0, which `StepFrame` draws from the next frame when it stops a few
  dots past the frame boundary; how far past depends on the instruction
  alignment.
- The MMC3, FME-7 and MMC5 IRQ stress ROMs move a scroll split and CHR bank
  in their IRQ handlers. An IRQ raised in the last two dots of the
  next-to-last cycle is now taken one instruction later, as
  4-scanline_timing requires, so those writes land later.

## Consequences

- `$2002` is exact to the dot. Other MMIO reads (`$2007`, `$4015`,
  `$4016/7`) still see the instruction-start image; the override mechanism
  is generic (`set_read_override` takes any MMIO read), so moving one of
  them over is a matter of checking it in the replay.
- NMI hijacking of BRK/IRQ (`cpu_interrupts_v2` 2, 3) is the next CPU
  timing gap.
- A new source of NMI must extend `Ppu::nmi_may_rise_within`, or an NMI it
  raises in an instruction with no bus access is seen one poll early.
