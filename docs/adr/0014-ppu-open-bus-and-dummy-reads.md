# ADR 0014: PPU Open Bus, DMA Reads of PPU Registers, and Indexed Dummy Reads

**Date:** 2026-12-11
**Status:** Accepted
**Context:** `crates/nes-core/src/ppu.rs` (`cpu_read_value`,
`on_register_read`, `refresh_open_bus`, `decayed_open_bus`,
`peek_oam_data_for_cpu_read`), `crates/nes-core/src/api.rs`
(`sync_ppu_register_image`, `apply_cpu_read_side_effect`, `run_oam_dma`),
`crates/nes-core/src/cpu/engine.rs` (`indexed_addr`),
`crates/nes-proof/src/ppu_open_bus.rs`, `roms/ppu-tests/`

---

## Context

blargg `ppu_open_bus` failed at its first check (a write to any PPU
register must be readable back from `$2000`), and Bisqwit's
`test_ppu_read_buffer` failed "DMA + PPU bus" (OAM DMA from page `$20`
must read `$2007` 32 times with side effects) and #35 (`STA $2000,Y` with
`Y = 7` must dummy-read `$2007`).

The core synced only `$2000`, `$2001`, `$2002`, `$2004` and `$2007` into
the CPU's memory image, with no I/O latch: write-only registers read back
whatever the CPU last stored there. OAM DMA copied the source page from the
image without side effects. The CPU core never issued the 6502's dummy
reads, so they had no side effects and the bus cycles after them were
numbered one too low (an `STA abs,X` write showed as cycle 4, not 5).

## Decision

- **I/O latch.** `Ppu` keeps `open_bus` and the frame each bit was last
  refreshed (both in `PpuSnapshot`, `#[serde(default)]`). Every register
  write sets all eight bits. A read refreshes the bits the register drives:
  `$2002` bits 7-5, `$2004` all, `$2007` all (non-palette) or 5-0
  (palette). Bits not refreshed for 36 frames (~600 ms) read as 0.
  `cpu_read_value(register)` composes driven bits with the decayed latch,
  and `sync_ppu_register_image` writes it for all of `$2000-$2007`. The
  `$2002` re-run check compares that composed value. `$2004` reads are now
  recorded MMIO reads so they refresh the latch, and OAM attribute bytes
  read with bits 2-4 clear.
- **DMA from PPU registers.** `run_oam_dma` from page `$20-$3F` reads the
  (mirrored) registers through `cpu_read_value` and
  `apply_cpu_read_side_effect`. Other pages keep the image copy.
- **Dummy reads.** `Cpu::indexed_addr` issues the dummy read of
  `base + index` without the page carry: always for indexed stores and
  read-modify-writes (`abs,X`, `abs,Y`, `(zp),Y`, the unofficial `SH*`
  stores), and only on a page cross for indexed loads. It is a real bus
  read (MMIO reads record it), and the bus cycles after it now match
  hardware.

## Proof

`nes-proof/src/ppu_open_bus.rs` proves the latch's bit algebra: a read
shows driven bits only inside the driven mask and latch bits only outside
it, decay only clears bits, and a refresh overwrites exactly the masked
bits.

## Consequences

- `ppu_open_bus` and `test_ppu_read_buffer` pass and run in CI
  (`rom_ppu_tests.rs`); everything else in the ROM suites still passes and
  `hot_loop_golden` is unchanged.
- One unit test (`sta_absolute_x_writes_indexed_target`) now expects the
  write on bus cycle 5, the hardware cycle.
- Not modelled yet: the dummy read of `(zp,X)` and `zp,X` (always RAM, so
  only their bus-cycle numbering is off), read-modify-write dummy writes
  (`INC $2007` writes twice on hardware), and DMA reads of `$4000-$401F`.
