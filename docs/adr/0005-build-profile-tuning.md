# ADR 0005: Build Profile Tuning

**Date:** 2026-12-08
**Status:** Accepted
**Context:** workspace `Cargo.toml` profiles, `crates/nes-core/benches/frame_throughput.rs`

---

## Context

We asked whether the Cargo profiles could be tuned for faster emulation in
release builds and cheaper dev/CI builds. Before this ADR the only override was
`[profile.dev.package.nes-core] opt-level = 2`; release used Cargo defaults.

Every candidate was measured rather than assumed.

## Method

- **Runtime:** frames per second in release, on two workloads:
  - `homebrew_rom_frame_warm` (new bench): the in-repo `roms/homebrew/homebrew.nes`
    with rendering on. This is the realistic one.
  - `step_frame_warm`: the existing `NOP ; JMP $C000` loop (rendering off).
  Each variant was built into its own target dir and the binaries were run
  **interleaved** (A, B, C, A, B, C, ...) to cancel out cloud-VM drift. Two
  harnesses were used: a standalone release binary (120 warm-up frames, then
  9 x 600 frames, median), and the divan bench binary.
- **Build:** clean `cargo build --workspace --all-targets --all-features`
  (what CI's clippy/test steps compile), wall time and `target/` size.
- Machine: Linux x86-64 cloud VM, 4 cores, rustc 1.97.0.

## Results: release runtime

Median ms/frame, standalone harness, 6 interleaved rounds (lower is better):

| Variant | homebrew ROM | NOP loop |
|---|---|---|
| baseline (Cargo defaults) | 2.183 | 1.214 |
| `codegen-units = 1` | 2.116 (-3.0%) | 1.151 (-5.2%) |
| `lto = "thin"` | 2.183 (0.0%) | 1.137 (-6.4%) |
| `lto = "fat"` | 2.186 (+0.2%) | 1.097 (-9.7%) |
| fat LTO + `codegen-units = 1` | 2.193 (+0.5%) | 1.106 (-8.9%) |
| fat LTO + cgu 1 + `panic = "abort"` | 2.234 (+2.3%) | 1.222 (+0.6%) |
| fat LTO + cgu 1 + `target-cpu=x86-64-v3` | 2.206 (+1.1%) | 1.252 (+3.1%) |
| fat LTO + cgu 1 + `target-cpu=native` | 2.116 (-3.1%) | 1.240 (+2.1%) |

The one candidate that looked like a win, `codegen-units = 1` on nes-core
only, was then checked in the divan bench binary, interleaved over 4 rounds:

| Variant | homebrew ROM | NOP loop |
|---|---|---|
| baseline | 2.16 to 2.26 ms | 1.13 to 1.21 ms |
| nes-core `codegen-units = 1` | 2.32 to 2.34 ms (about 5% **slower**) | 1.20 to 1.21 ms (about 5% slower) |

Fat LTO in the bench harness also came out between -5% and +7% depending on
the round.

**Reading:** every flag moves frame time by at most about 5%, and the sign
flips between harnesses. That is code-layout and inlining luck, not a real
speedup. The emulator's hot loop already lives in one crate (nes-core), so
cross-crate LTO has little to inline, and the core is branchy scalar code
that gets nothing from AVX2 (`x86-64-v3`) or `native`.

## Results: dev/CI builds

| Variant | Clean build | `target/` size |
|---|---|---|
| baseline | 99 s | 6.8 GB |
| `[profile.dev.package."*"] debug = false` | 90 s | 4.2 GB |
| `[profile.dev] debug = "line-tables-only"` | 87 s | 4.2 GB |

Dropping debug info for **third-party crates only** gets nearly all of the gain
while keeping full debug info for our own crates, so a debugger still shows
locals in workspace code. Backtraces still name dependency frames; they lose
dependency line numbers only.

## Decision

1. Add `[profile.dev.package."*"] debug = false` (dev and test builds; also
   covers CI clippy/test/coverage, which build the dev profile).
2. Leave the release profile at Cargo defaults. No `lto`, `codegen-units`,
   `panic = "abort"` or `target-cpu` override.
3. Add `homebrew_rom_frame_warm` to `frame_throughput.rs` so future flag or
   hot-path changes are judged on a rendering workload, not only the NOP loop.
4. Leave the ESP32-S3 firmware profile (`opt-level = 2`, no LTO,
   `panic = "abort"`) unchanged. Its speed can only be judged on real hardware
   (QEMU timing is not representative) and its existing LTO exclusion is
   documented in its own `Cargo.toml`.

`target-cpu=native` must never go into a committed profile or `.cargo/config.toml`:
binaries built that way crash with an illegal instruction on older CPUs than
the build machine.

## Consequences

- Faster, smaller dev/CI builds; no runtime change.
- Future runtime work should start from a profiler (the ADR 0003 method), not
  from flags. Revisit fat LTO + `codegen-units = 1` only alongside a profile
  showing cross-crate call overhead in the hot loop, or with PGO.
- When re-measuring, interleave binaries and use more than one harness: a
  single before/after run on a shared VM routinely shows 5% swings.
