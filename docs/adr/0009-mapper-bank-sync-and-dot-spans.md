# ADR 0009: Slot-Copy Bank Sync and Batched Mapper Dot Hooks

**Date:** 2026-12-09
**Status:** Accepted
**Context:** `crates/nes-core/src/api.rs` (`sync_mapper_prg_window`,
`sync_mapper_prg_ram_window`, `advance_hardware_cycles`,
`step_dots_batched`), `crates/nes-core/src/mapper/*.rs` (`prg_slot`,
`prg_ram_window`, `on_ppu_dot_span`), `crates/nes-core/src/ppu.rs`
(`step_span`), `crates/nes-proof/src/{mapper_dot_span,prg_slot_copy}.rs`

---

## Context

ADR 0008 batched PPU dots for mappers without dot hooks and noted that
MMC3, FME-7 and MMC5 still stepped dot by dot. To measure those mappers,
this change adds three IRQ stress ROMs (`roms/homebrew/irq_stress_*.nes`,
source in `nes-test-harness/src/mapper_irq_stress.rs`). They run the
sprite-stress workload plus 7 to 12 mid-frame IRQs per frame, each of
which moves the scroll and swaps a CHR bank.

On trunk they ran at 8.7 (MMC3), 15.0 (FME-7) and 5.1 (MMC5) ms/frame,
against 1.05 for the same workload on NROM. `perf` showed the per-dot hooks
were not the main cost:

| Function | MMC3 | FME-7 |
|---|---|---|
| `Mmc3::read_prg` / `Fme7::read_prg` | 60% | 58% |
| `NesCore::sync_mapper_prg_window` | 15% | 22% |
| `NesCore::sync_mapper_prg_ram_window` | 4% | 6% |

Every CPU write to `$8000-$FFFF` (any mapper register: bank select, IRQ
latch, IRQ acknowledge) rebuilt the CPU's flat 32 KiB PRG image with
32,768 enum-dispatched `read_prg` calls, then the 8 KiB work-RAM window
with 8,192 more. Every write to work RAM (`$6000-$7FFF`) also rebuilt the
whole 8 KiB window. This affects every mapper, not only the three with
IRQs. MMC1 needs five serial writes per register, and an FME-7 register
write is two writes, which is why FME-7 was slowest.

The output must not change by a single pixel, sample or cycle.

## Decision

1. **Copy PRG as 8 KiB slots.** `Mapper::prg_slot(slot)` returns the 8 KiB
   slice the CPU sees at `$8000 + slot * $2000`. `banked_slot` covers 8, 16
   and 32 KiB banks, and `mirrored_slot` covers NROM/CNROM sizes that are a
   whole number of slots. All 14 mappers implement it. The core copies the
   four slices into the CPU image (`Cpu::write_block`), then patches only
   the cheat-coded addresses (`reapply_cheat_codes`). A mapper that returns
   `None` falls back to `read_prg` per byte. The four work-RAM mappers have
   a `prg_ram_window()` slice in the same way (the open bus reads `$FF`).
2. **A work-RAM write re-syncs one byte.** A write to `$6000-$7FFF` can only
   change the byte it addresses, so the core re-reads that byte instead of
   the whole window.
3. **Mapper dot hooks take PPU spans.** `Ppu::step_span` is one step of
   `step_dots` that returns the `(scanline, first..=last)` dots it covered.
   `step_dots_batched` hands each span to the mapper's `on_ppu_dot_span`:
   - **FME-7:** closed form. `n` dots from divider phase `sub` give
     `(sub + n) / 3` counter steps, and the IRQ fires if that is more than
     the counter.
   - **MMC3:** a line splits into five fetch windows. A window whose pattern
     table is `$0000` (or that fetches no pattern) keeps A12 low, so it only
     lengthens the filter's low run (one saturating add). The other windows
     go dot by dot.
   - **MMC5:** only dot 0 moves the scanline counter, and it can only be a
     span's first dot. The other dots re-latch two flags, which is
     idempotent.

   Inside a burst, PPUCTRL and PPUMASK (the hooks' only inputs besides the
   position) are constant, because CPU writes land between bursts. The
   hooks only change mapper IRQ state, which the CPU samples after the
   instruction. The one hook that changes rendering, the MMC5 8x16
   background-CHR latch, is predicted (`dot_hook_flips_chr`), and that dot
   is stepped alone so the CHR re-sync lands after the same dot. MMC2/MMC4
   (CHR-fetch recording) keep the per-dot loop.

## Verification

- `hot_loop_golden`: new per-frame hashes for the three IRQ stress ROMs
  (300 frames, then a mid-frame save-state round trip), captured on trunk
  **before** this change and unchanged after it. The homebrew and
  sprite-stress hashes are unchanged too.
- `mapper::batch_tests` (proptest):
  - `prg_slot` equals `read_prg` on every byte, for every mapper, PRG size
    and random register-write sequence;
  - `prg_ram_window` equals `read_prg_ram`;
  - `on_ppu_dot_span` leaves MMC3, FME-7 and MMC5 equal (`PartialEq` on
    the whole mapper) to per-dot `on_ppu_dot` calls, over random spans,
    PPUCTRL, rendering flags, counters and divider phases.

  A mutation check (wrong bank in `Mmc3::prg_slot`, wrong A12 window) fails
  both tests.
- `cheat_codes::cheat_codes_patch_bank_copied_prg_like_per_byte_reads`: 12
  sets of 24 random Game Genie codes, including codes that share an address,
  over MMC3 bank switches. Every byte of `$8000-$FFFF` must equal the raw
  byte with the codes applied in order.
- `mapper_irq_stress` tests check that the ROMs really take 7 to 12 mapper
  IRQs per frame.
- Verus:
  - `nes-proof/src/mapper_dot_span.rs`: the FME-7 closed form equals
    iterated per-dot steps for any phase and up to 341 dots; the MMC3 low
    run equals iterated low dots, and the five windows tile dots 0-340 with
    A12 low throughout every window that cannot be high; repeated MMC5
    non-zero dots are idempotent.
  - `nes-proof/src/prg_slot_copy.rs`: slot offsets equal `read_prg`'s
    per-address offsets for 8, 16 and 32 KiB banks and for mirrored PRG.

## Results

Linux x86-64 cloud VM, `nes-core/examples/profile_frames`, 120 warm-up
frames then 1000 timed, three interleaved runs per binary, ms/frame, best
to worst. Output fingerprints are identical between trunk and this change
for every ROM.

| ROM | trunk | this change | speed-up |
|---|---|---|---|
| irq_stress_mmc3 | 8.60-8.93 | 1.23-1.30 | 6.9x |
| irq_stress_fme7 | 15.17-15.49 | 1.22-1.27 | 12.4x |
| irq_stress_mmc5 | 5.01-5.25 | 1.01-1.08 | 4.9x |
| sprite_stress (NROM) | 1.00-1.06 | 1.02-1.09 | unchanged |
| homebrew (NROM) | 0.72-0.81 | 0.74-0.78 | unchanged |

Most of the gain is from the slot copy (MMC3 8.7 -> 2.1, FME-7 15.1 -> 2.1,
MMC5 5.1 -> 1.7 ms/frame on its own). The span hooks take the rest
(-35% to -40% on top).

## Consequences

- Games on MMC3, FME-7 and MMC5 now run at about the speed of NROM games
  with the same rendering load. Every mapper's register writes are cheap,
  so MMC1, UxROM and the rest gain too, in proportion to how often they
  bank-switch.
- A new mapper should implement `prg_slot`. The default `None` is correct
  but slow. If a mapper reads PRG in units smaller than 8 KiB, it must keep
  returning `None`.
- A save state taken mid-frame is byte-for-byte the same as before.
  Nothing in the PPU changed, only how the core feeds it.
- Each register write still re-syncs the CHR window: an 8 KiB fill and copy,
  render-cache invalidation and, mid-frame, a queued live update. This is
  now the largest mapper-specific cost (5-12% of an IRQ-heavy frame).
  Skipping re-syncs that change nothing would remove it, but it needs
  care: the live-update queue is part of the save state.

## How to re-measure

```text
cargo run -p nes-test-harness --bin build_mapper_irq_stress_roms
cargo build --release -p nes-core --example profile_frames
target/release/examples/profile_frames 3000 roms/homebrew/irq_stress_mmc3.nes
cargo bench -p nes-core --bench frame_throughput -- mapper_irq
```
