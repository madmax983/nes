# ADR 0008: Batched PPU Dots and Scanline Span Rendering

**Date:** 2026-12-09
**Status:** Accepted
**Context:** `crates/nes-core/src/ppu.rs` (`step_dots`, `render_span_pixels`),
`crates/nes-core/src/api.rs` (`advance_hardware_cycles`,
`replay_cpu_bus_side_effects`), `crates/nes-proof/src/ppu_span_batch.rs`

---

## Context

ADR 0006 and ADR 0007 took the hot loop from 2.5 to 1.2 ms/frame (0.9 with
PGO) with caches and a cheaper `step_dot` dispatch, and concluded that the
next step had to be structural. Callgrind on trunk still put 44% of all
instructions in `Ppu::step_dot` (about 158 per dot), plus 3% each in
`step_non_pixel_dot` and `prefetch_sprite_pattern_slot`. That cost was mostly
not rendering work. It was per-dot overhead: region tests, the sprite-0
check, the background tile-cache fast-path check, and a walk over up to
eight cached sprites, all repeated for each of the 89,342 dots of a frame.

The core stepped the PPU one dot at a time because CPU, APU and PPU were
interleaved cycle by cycle. But inside one instruction's burst of cycles
nothing outside the PPU looks at it unless a mapper watches dots (MMC3,
FME-7 and MMC5 IRQ counters, MMC2/MMC4 CHR latch). The APU never reads PPU
state, and CPU bus writes are applied between bursts.

The output must not change by a single pixel, sample or cycle.
`hot_loop_golden` guards that.

## Decision

1. **The core batches PPU dots per burst.** For mappers without dot hooks
   and without CHR-fetch recording, `advance_hardware_cycles` steps the APU
   per cycle and hands the PPU all of the burst's dots at once
   (`Ppu::step_dots`). It flushes before a DMC DMA, which reads the bus and
   steps the PPU in its stall loop. `replay_cpu_bus_side_effects` runs the
   cycles between two bus side effects as one burst
   (`advance(a) + advance(b) == advance(a + b)`) instead of one call per
   cycle, so instructions that write memory batch too. Mappers with dot
   hooks keep the exact per-dot loop.
2. **`Ppu::step_dots(n)` equals `n` calls of `step_dot`,** but runs of dots
   with the same work become spans:
   - **Pixel spans** (visible line, dots 1-255): sprite-0 checks only over
     the columns sprite 0 covers, then `render_span_pixels`.
   - **Sprite-fetch spans** (visible line, dots 258-340): one pattern fetch
     per 8-dot slot touched. Every dot in a slot did the same idempotent
     fetch.
   - **Idle spans** (lines 240-260): nothing, except the vblank edge at
     (241, 1), which is never inside a span.
   Dots 256 and 257 (scroll increment and reload), the line and frame wrap,
   and the whole pre-render line stay on `step_dot`. A span is only taken
   when both mid-frame live-update queues are empty and recording is off.
3. **Rendering goes through scanline line buffers.** The background of a
   scanline is resolved once, a tile at a time, into `bg_line` (a palette
   value plus an opaque flag per x; a 256-entry table spreads a pattern
   plane byte into eight 2-bit colour indices at once). Sprites are
   flattened once per scanline into `sprite_line.any` and
   `sprite_line.front`, the first opaque sprite pixel and the first opaque
   front-priority one. These keep the existing priority rule exactly,
   including its quirk that a behind-background sprite does not mask a later
   front sprite. Every render-state change invalidates both buffers, as
   with the existing caches. `step_dot`'s pixel path uses the same renderer,
   so per-dot and batched stepping share one implementation. MMC2/MMC4
   (CHR-fetch recording) resolve background tiles pixel by pixel through the
   old tile cache, so each tile's fetch is still reported on the dot that
   first uses it.

## Verification

- `hot_loop_golden`: unchanged (per-frame framebuffer, audio and state
  hashes of the homebrew and sprite-stress ROMs).
- `ppu::tests::batched_dots_match_single_dots`: 12 random scenes, a little
  over two frames each, random bursts of 1-48 dots with random CPU events
  between them (`$2000`, `$2001`, `$2005`, `$2006`, `$2007`, `$2004`
  writes, `$2002` reads, mid-frame CHR switches that queue live updates).
  State snapshot and framebuffer must match per-dot stepping after every
  burst. Also covers recording on.
- `ppu::tests::span_render_matches_per_pixel_reference`: span rendering with
  random span splits against the old per-pixel cached renderer (kept as a
  test oracle), with render-state changes between lines.
- Both tests fail if the slot fetch, the sprite-priority rule or the
  line-buffer invalidation is broken (checked by mutation).
- Verus, `nes-proof/src/ppu_span_batch.rs`: spans make progress and never
  cross a line; every dot inside a span does only the work the span does
  (no vertical increment, horizontal reload, overflow check or vblank edge);
  the fetch loop visits each slot once; the sprite line equals the old
  per-pixel walk for opaque and transparent backgrounds.

## Results

Linux x86-64 cloud VM, rustc 1.97.0, `nes-core/examples/profile_frames`, 120
warm-up frames then 3000 timed. Five interleaved runs per binary, ms/frame,
best to worst. The output fingerprints are identical for all builds.

| Build | homebrew | sprite_stress |
|---|---|---|
| trunk, default release | 1.21-1.37 | 1.69-1.77 |
| this change, default release | 0.72-0.79 | 1.00-1.07 |
| trunk + PGO (`cargo xtask pgo-build`) | 0.88-1.06 | 1.36-1.50 |
| this change + PGO | 0.49-0.54 | 0.83-0.98 |

Instruction counts (callgrind, 200 frames): homebrew 6.468 G -> 4.113 G
(-36%), sprite_stress 6.851 G -> 4.187 G (-39%). On homebrew, the PPU
(inclusive) went from 58% of instructions to 42%. It falls in absolute terms
from 18.8 M to 8.5 M instructions per frame. The APU's per-cycle step (20%)
and the CPU (18%) are now the next largest items.

## Consequences

- Default release builds run 40% faster, and PGO edge builds 45%, on NROM
  workloads.
- MMC3, FME-7 and MMC5 still step dot by dot because their mapper hooks
  must see every dot. They still gain from the line-buffer renderer, which
  resolves each background tile once per scanline instead of checking the
  tile cache on every pixel. Batching them would need the mapper to predict
  its next IRQ or latch event, which is the natural next step for those
  mappers. (Done in ADR 0009, which feeds the hooks whole spans instead.)
- A game that writes PPU registers in the middle of visible scanlines
  invalidates the line buffers on each write. That refills the rest of the
  line (at most 32 tiles), so heavy mid-line writing costs more than before
  for those lines. No in-repo workload does this. Mid-frame splits through
  the live-update queues fall back to `step_dot` until the queue drains.
- `Ppu` grows by 512 bytes of sprite line and 256 bytes of background line.
  This is fine for the ESP32-S3 target (ADR 0004).
- The PPU's per-dot invariants now live in two places (`step_dot` and the
  span kinds). Any new per-dot side effect must be added to `span_kind`'s
  exclusions and to the Verus model, or the batch tests will catch the
  difference.

## How to re-measure

```text
cargo build --release -p nes-core --example profile_frames
target/release/examples/profile_frames 3000 [rom]
valgrind --tool=callgrind target/release/examples/profile_frames 200 [rom]
cargo xtask pgo-build -- -p nes-core
```
