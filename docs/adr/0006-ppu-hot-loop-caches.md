# ADR 0006: PPU/APU Hot-Loop Caches

**Date:** 2026-12-08
**Status:** Accepted
**Context:** `crates/nes-core/src/ppu.rs`, `crates/nes-core/src/apu.rs`, follows ADR 0005

---

## Context

ADR 0005 found compiler flags give no reliable speedup and said perf work
should start from a profiler. `perf record` on the homebrew ROM
(`crates/nes-core/examples/profile_frames.rs`) showed:

| Symbol | Share |
|---|---|
| `Ppu::step_dot` | 54% |
| `Apu::step_cpu_cycle` | 21% |
| `NesCore::advance_hardware_cycles` | 10% |
| CPU step + reads | 11% |
| `memmove` | 4.5% |

Inside `step_dot`, the top lines were the OAM scan in `nth_scanline_sprite`:
the sprite-fetch window (dots 257-320) asked for "the n-th sprite on the next
scanline" on every one of its 64 dots, and each ask walked all 64 OAM entries.
That is ~1M compares per frame for an answer that changes at most once per
scanline. In the APU, the mixer (`raw_mixed_sample`) ran every CPU cycle
although only ~1 in 40 cycles emits a sample. The `memmove` was the
64-entry sprite scanline cache being rebuilt and reset on every render-state
change, although at most 8 entries are ever used.

## Decision

Keep the per-dot PPU design and its output bit-identical, and remove the
redundant work:

1. **Sprite slot cache.** Scan OAM once per (scanline, sprite height,
   render revision) for the first eight in-range sprites; slot lookups index
   it. Reset with the other render caches on any OAM, `$2000`, scroll, CHR or
   palette change (`mark_render_state_dirty`), on reset and on restore.
2. **Lazy APU mixing.** Mix only when a sample is emitted. The mixer is a
   pure read of channel state, so the value is unchanged.
3. **8-entry sprite scanline cache** instead of 64.
4. **Background tile span.** After a full background lookup the tile cache
   records the 8-pixel span it covers on that row; later pixels in the span
   skip the nametable/attribute address math.
5. **Skip the MMC2/MMC4 fetch pump** when the PPU recorded no fetches (all
   other mappers), instead of zeroing a buffer per dot.

## Proof of equivalence

- **Golden test** `crates/nes-test-harness/tests/hot_loop_golden.rs` hashes
  every frame's framebuffer, audio and `state_hash` for the homebrew ROM with
  input, and a new sprite/audio stress ROM (`roms/homebrew/sprite_stress.nes`,
  64 sprites at 16 per line, 8x16 toggling, scrolling, three APU channels),
  plus a save-state round trip. Hashes were captured on trunk before any
  change.
- **Verus** `crates/nes-proof/src/ppu_render_cache.rs` proves the cached slot
  list equals the old counting walk for every OAM and slot, and that every
  pixel in a background span maps to the same tile and bit as a full lookup.
- **Unit tests** in `ppu.rs` compare the caches against the uncached
  lookups, including OAM writes through `$2004`, 8x16 toggles and all 256
  horizontal scroll values.

## Results

Release build, same VM, interleaved trunk/branch runs.

| Workload | Trunk | This change | Change |
|---|---|---|---|
| `homebrew_rom_frame_warm` (divan, fastest) | 2.51-2.67 ms | 1.49-1.55 ms | -41% |
| `sprite_stress_frame_warm` (divan, fastest) | 3.24-3.28 ms | 2.08-2.24 ms | -36% |
| homebrew, standalone 1200 frames (median of 5) | 2.98 ms | 2.04 ms | -31% |
| sprite stress, standalone 1200 frames (median of 5) | 3.84 ms | 2.48 ms | -35% |
| `step_frame_warm` NOP loop (divan, fastest) | 1.74 ms | 1.05 ms | -40% |

## Consequences

- Any new code path that changes OAM, `ctrl`, scroll, CHR, palette or mask
  must call `mark_render_state_dirty` (already true for every existing path;
  the caches depend on it the same way the older tile cache did).
- After this change `step_dot` cost is spread across its per-dot branches;
  the next step for speed is structural (batching dots between events, or a
  shift-register background pipeline), not another cache.
