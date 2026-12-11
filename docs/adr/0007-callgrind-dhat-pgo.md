# ADR 0007: Callgrind/dhat-Guided Hot Loop Fixes and PGO Release Builds

**Date:** 2026-12-08
**Status:** Accepted
**Context:** `crates/nes-core/src/ppu.rs` (`step_dot`), `crates/nes-core/src/api.rs`
(`advance_hardware_cycles`), `cargo xtask pgo-build`, `.github/workflows/edge-release.yml`

---

## Context

ADR 0005 measured release compiler options by wall clock and found nothing
outside the ±5% noise of a cloud VM. This ADR repeats that with deterministic
tools: callgrind instruction counts (identical on every run) to compare
compiler options and find hotspots, and dhat to find heap allocations in the
per-frame path.

Workloads: `nes-core/examples/profile_frames` on `roms/homebrew/homebrew.nes`
and `roms/homebrew/sprite_stress.nes` (120 warm-up frames, then N frames).
Machine: Linux x86-64 cloud VM, 4 cores, rustc 1.97.0. Wall-clock numbers are
interleaved runs of separately built binaries, ms per frame, best to worst.

## Findings

### Compiler options by instruction count (200 frames, before the code fixes)

| Variant | homebrew Ir | sprite_stress Ir |
|---|---|---|
| default release | 7.920 G | 8.264 G |
| `codegen-units = 1` | +1.9% | +1.8% |
| `lto = "fat"` | -1.1% | -1.1% |
| fat LTO + cgu 1 | -0.1% | -0.2% |
| `panic = "abort"` | 0.0% | 0.0% |
| `target-cpu = x86-64-v3` | +0.3% | +0.3% |
| fat LTO + cgu 1 + abort | -0.3% | -0.4% |
| **PGO** | **-4.0%** | **-4.6%** |

This confirms ADR 0005: the classic knobs do nothing for this code. PGO is
different. Its instruction count drops only 4%, but its wall clock dropped
about 25% (1.39 -> 1.05 ms/frame homebrew), because it inlines the CPU/APU
step into `NesCore::execute` and lays out `step_dot` branches for the
common case. That pointed at code layout in the hot loop.

### Hotspots by instruction count

`Ppu::step_dot` was 49% of all instructions, about 136 per dot, most of it
re-testing a dozen `scanline`/`dot` conditions on every one of the 89,342
dots per frame, plus two `cycle_in_frame()` multiplies for queues that are
almost always empty. `LoadedMapper::on_ppu_dot` and `take_chr_bg_dirty` were
another 5%: two enum dispatches per dot that do nothing for every mapper
except MMC3, FME-7 and MMC5.

### Allocations (dhat)

- `NesCore::execute(StepFrame)`: **zero** heap allocations per frame (24
  blocks total, all at load, for 0 or 300 frames).
- Host loop (`nes-rewind/examples/frame_loop_allocs`: step, drain audio,
  copy RGBA, record rewind): 3 blocks / ~38 KB per frame, all from
  `TimeMachine::record_frame` -> `NesCore::save_state` (mapper clone with PRG,
  PPU snapshot, boxed snapshot). Callgrind puts the whole recording path
  under 0.3% of the frame, so it was left alone.

## Decision

1. **`step_dot` dispatches on the region once.** Visible-pixel dots (61,440
   of 89,342) take a small path: sprite-0 check (skipped once the hit flag
   is set), live-update queues (skipped when empty), pixel, dot-256 scroll
   increment. Everything else goes to `step_non_pixel_dot`; the odd-frame
   skip and scanline wrap are out-of-line. The sprite prefetch is called
   only in its fetch window. The order of side effects within a dot is
   unchanged, proved in `nes-proof/src/ppu_dot_dispatch.rs`.
2. **Mapper dot hooks are gated per burst.** `advance_hardware_cycles` and
   the DMC stall loop decide once (`has_ppu_dot_hooks`) whether to call the
   per-dot mapper hook. The mapper cannot change inside a burst.
3. **Edge releases are built with PGO** via `cargo xtask pgo-build`: an
   instrumented build, a training run of `profile_frames` on both in-repo
   ROMs, `llvm-profdata merge`, then the real build with `-Cprofile-use`.
   The script fails if the PGO trainer's output fingerprint (state hash +
   framebuffer after 1200 frames) differs from the instrumented one.

Results (ms/frame):

| Build | homebrew | sprite_stress |
|---|---|---|
| trunk before, default release | 1.38-1.47 | 1.85-1.99 |
| code fixes, default release | 1.13-1.18 | 1.60-1.66 |
| code fixes + PGO | 0.87-0.90 | 1.36-1.40 |

Instruction counts after the code fixes: 6.466 G / 6.850 G (-18.4% /
-17.1%). `hot_loop_golden` hashes are unchanged.

## Consequences

- The ordinary `cargo build --release` gets the code-fix speedup (13-18%,
  including test and wasm builds); shipped edge binaries get 27-37% over the old trunk.
- **PGO pitfall:** LLVM matches profile records by mangled symbol name, and
  Cargo's symbol hash for a crate depends on feature unification and on
  `--target`. A profile trained with `cargo build -p nes-core --example
  profile_frames` and applied to `cargo build -p nes-tui` matched nothing:
  the build "succeeded" and ran at the non-PGO speed. The script therefore
  builds instrumented and optimized binaries with identical cargo arguments
  (trainer example included in both).
- The x86_64 macOS build is cross-compiled on an arm64 runner, so its
  instrumented trainer runs under Rosetta 2.
- Edge builds compile everything twice (instrumented + optimized).
- The profile covers the NROM homebrew workloads. Mapper-specific paths
  (MMC3 IRQ, MMC5) get no profile and compile as before; they are not slower
  than a plain release build, just not PGO-optimized.
- Wall-clock gains from instruction-count-neutral changes (PGO, inlining)
  are real; instruction counts alone under-predict them. Use callgrind to find
  work, wall clock (interleaved) to judge layout.

## How to re-measure

```text
CARGO_PROFILE_RELEASE_DEBUG=true cargo build --release -p nes-core --example profile_frames
valgrind --tool=callgrind target/release/examples/profile_frames 200 [rom]
callgrind_annotate --auto=yes callgrind.out.<pid>

cargo build --release -p nes-rewind --example frame_loop_allocs
valgrind --tool=dhat target/release/examples/frame_loop_allocs 400   # compare with 100

cargo xtask pgo-build -- -p nes-core   # needs: rustup component add llvm-tools
```
