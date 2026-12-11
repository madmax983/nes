# ADR 0013: NMI Hijack, Branch IRQ Delay, APU Phase and the Last Unofficial Opcodes

**Date:** 2026-12-11
**Status:** Accepted
**Context:** `crates/nes-core/src/api.rs` (`step_single_instruction`,
`run_irq_sequence`, `interrupt_poll_cycle`,
`advance_cycle_polling_interrupts`), `crates/nes-core/src/apu.rs`
(`Apu::new`), `crates/nes-core/src/cpu/engine.rs` (`0x8B`, `0x93`,
`0x9B`, `0x9C`, `0x9E`, `0x9F`, `0xBB`, `hijack_brk_to_nmi`),
`crates/nes-proof/src/interrupt_hijack.rs`, `roms/cpu-tests/`

---

## Context

After ADR 0012, blargg `cpu_interrupts_v2` 2 to 5 and `instr_timing`
1-instr_timing still failed:

- **Unofficial opcodes.** `instr_timing` stopped at `$8B` (ANE): the CPU
  had no `SHA` (`$93`, `$9F`), `TAS` (`$9B`), `SHY` (`$9C`), `SHX`
  (`$9E`), `LAS` (`$BB`) or `ANE`.
- **2-nmi_and_brk, 3-nmi_and_irq.** The core ran `BRK` as an ordinary
  instruction and polled interrupts at its end, and serviced an IRQ as one
  block. On a 6502 an NMI that arrives before the vector fetch of a `BRK`
  or IRQ sequence *hijacks* it (same pushes, `$FFFA` vector, the IRQ is
  dropped), and no interrupt is polled at the end of a sequence, so a later
  NMI runs after the handler's first instruction.
- **5-branch_delays_irq.** A taken branch that stays on its page polls
  during its operand fetch and not again, so an IRQ in its last two cycles
  waits one more instruction.
- **4-irq_and_dma.** Every IRQ landed one cycle early. Within a CPU cycle
  the core stepped the APU after the bus access, so a `$4015` read saw the
  APU up to the previous cycle while the IRQ poll saw the current one; the
  `$4017` write delay of ADR 0012 was calibrated against the reads, which
  left the poll a cycle ahead.

## Decision

- **APU phase.** The APU steps before the bus access of each CPU cycle:
  `Apu::new` takes one step, and the core keeps stepping APU and PPU in
  lockstep, so the APU stays one cycle ahead of the bus. Reads and writes on
  cycle `c` see the APU after `c`. The IRQ poll in
  `advance_cycle_polling_interrupts` samples the APU line before it steps
  the next cycle, so it also sees the APU after `c`. The `$4017` delay
  constants of ADR 0012 stay (3 CPU cycles, 4 on odd); only the parity's
  reference moved, and apu_test 1-8 still pass.
- **Interrupt sequences.** `INTERRUPT_HIJACK_CYCLE = 4`: `BRK` polls only
  on its cycle 4 (`interrupt_poll_cycle`); an NMI seen there moves `PC` to
  the NMI vector (`Cpu::hijack_brk_to_nmi`, `B` already pushed set);
  nothing else is serviced after a `BRK`. `run_irq_sequence` runs the IRQ's
  7 cycles with an NMI sample on cycle 4 and uses `$FFFA` if it is set. A
  later NMI stays latched for the poll of the handler's first instruction.
  3 and 5 both fail the ROMs; 4 passes both.
- **Branches.** `interrupt_poll_cycle` returns 1 for a 3-cycle branch
  (taken, same page); everything else polls on its next-to-last cycle.
- **Opcodes.** `SHA`/`SHX`/`SHY`/`TAS` store `value & (H + 1)` (`H` the
  base address's high byte) and, on a page cross, use that value as the
  address's high byte; `TAS` sets `SP = A & X`; `LAS` loads
  `memory & SP` into `A`, `X`, `SP`; `ANE` is `(A | $EE) & X & imm`. `ANE`
  and the `SH*` stores are unstable on real chips; these are the common
  models and only their timing is tested. The 12 halting `KIL` opcodes
  stay unimplemented (`CpuError::UnknownOpcode`).

## Proof

`nes-proof/src/interrupt_hijack.rs` models a 7-cycle sequence with an NMI
latch and an edge on any cycle, and proves the vector is `$FFFA` exactly
when an NMI is latched by the hijack cycle, and that an edge after it is
left latched (never lost, never serviced by the sequence).

## Consequences

- `cpu_interrupts_v2` 1-5 and `instr_timing` 1-2 pass and run in CI
  (`rom_cpu_tests.rs`), along with apu_test, ppu_vbl_nmi and the mapper
  ROMs.
- `representation_golden` audio and state hashes changed (its scenario
  writes APU registers right after power-on, now one APU cycle later
  relative to the sequencer); `hot_loop_golden` is unchanged.
- DMC DMA requests move one CPU cycle earlier relative to the bus. No ROM
  in the suite times them yet (`dmc_dma_during_read4` is a candidate).
