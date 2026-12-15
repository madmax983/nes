# ADR 0017: Deferred APU Stepping and a One-Pass Register Image

**Date:** 2026-12-14
**Status:** Accepted
**Context:** `crates/nes-core/src/apu.rs` (`step_cycles`,
`observable_quiet_cycles`), `crates/nes-core/src/api.rs`
(`advance_hardware_cycles`, `ApuDeferral`), `crates/nes-core/src/ppu.rs`
(`cpu_register_image`, `decayed_open_bus`),
`crates/nes-proof/src/apu_deferral.rs`

---

## Context

ADR 0008 left the APU's per-cycle step (about 20% of instructions) and
the CPU (about 18%) as the largest costs after PPU batching. A `perf` profile
of trunk (homebrew ROM) gave a different picture from the one those names
suggest:

| Symbol (self) | Share |
|---|---|
| `Ppu::cpu_read_value` | 28% |
| `Ppu::render_span_pixels` | 16% |
| `Apu::step_cpu_cycle` | 13% |
| `Cpu::step_with_trace_and_cycles` | 8% |
| `NesCore::sync_ppu_register_image` | 7% |

Most of the "CPU" cost was not the 6502 interpreter. It was
`sync_ppu_register_image`, which runs before every instruction and calls
`cpu_read_value` for each of `$2000-$2007`. Since ADR 0014, every call
decays the open-bus latch with an eight-step loop, so that work ran eight
times per instruction.

The APU was stepped once per CPU cycle, for every cycle. An earlier change
(ADR 0006) already mixes samples lazily, but the frame sequencer, five
channel timers and sample accumulator still ran on every cycle. Yet the CPU
sees almost none of that. Between two APU register accesses, `$4015` and the
IRQ line change only at frame-sequencer steps and DMC sample fetches.

The output must not change by a pixel, sample or cycle. `hot_loop_golden`
and the `irq_stress_*` golden ROMs guard this.

## Decision

1. **One-pass register image.** `Ppu::cpu_register_image` returns all
   eight register values from one decay of the open-bus latch, and
   `Cpu::write_ppu_register_image` copies them in one go.
   `decayed_open_bus` is now branch-free: a bit is kept while
   `refreshed > frame_counter - 36`, which is the same as the old saturating
   test.
2. **`Apu::step_cycles(max)` batches the APU.** It runs up to `max`
   cycles and stops right after a cycle that requests a DMC DMA. A run of
   "quiet" cycles is advanced in closed form. A quiet cycle has no
   frame-sequencer step, no pending `$4017` delay, no DMC output clock or DMA
   request, and no output sample. A quiet run is at most about 40 cycles,
   because one sample falls every 40.6 cycles. `advance_divider` gives the
   timer counter and reload count after `k` clocks. Pulse and noise clock on
   the even cycles in the run. Every other cycle goes through `step_cpu_cycle`
   itself, so the exact per-cycle code remains the only definition of
   behaviour.
3. **The core defers the APU across instructions.**
   `Apu::observable_quiet_cycles` is a horizon: the number of cycles during
   which `peek_status` and `irq_pending` cannot change and no DMC DMA can
   start. Only the frame sequencer, a pending `$4017` write and the DMC's
   next fetch bound it, and it is capped at one sequencer period.
   `advance_hardware_cycles` adds bursts to an `ApuDeferral` debt while they
   fit in the horizon, running only the PPU dots. The debt is paid with one
   `step_cycles` call when:
   - the next burst would pass the horizon,
   - an APU register is written,
   - `$4015` is read,
   - the per-cycle interrupt-poll path needs the APU,
   - a `StepCpu`, `StepScanline` or `StepFrame` command ends.

   Code outside the stepping commands therefore never sees a debt. Inside
   them, `$4015` image syncs, the cycle-exact `$4015` re-run check and the
   IRQ line all read the lagging APU, which is correct because nothing
   visible changes inside the horizon. `irq_may_rise_within` answers from
   the horizon while a debt is open: `false` inside it, and `true`
   (conservative) past it.

## Verification

- `apu::tests::step_cycles_matches_step_cpu_cycle` (proptest, 256 cases):
  random register writes on every APU register, bursts of 1-600 cycles and
  OAM-DMA length, paused and not, with DMC DMAs served as the core serves
  them. Requests, their cycles and the full `Apu` state (samples and filter
  state included) must equal per-cycle stepping after every burst.
- `apu::tests::step_cycles_matches_step_cpu_cycle_over_long_runs`: all
  channels and a looping DMC sample through whole sequences in both modes,
  with and without the IRQ inhibit flag.
- `apu::tests::observable_quiet_cycles_hide_no_visible_change` (proptest):
  from reachable states, stepping through the horizon cycle by cycle never
  requests a DMA or changes `$4015` or the IRQ line.
- `apu::tests::advance_divider_matches_single_clocks`: the closed form
  against single clocks, exhaustively over small ranges.
- `api::tests::deferred_apu_stepping_matches_per_instruction_catch_up`: a
  ROM that plays every channel and restarts a DMC sample from its
  end-of-sample IRQ, acknowledges frame IRQs and polls `$4015`. Its APU,
  CPU and state hash after each `StepFrame` (deferral across the frame) must
  equal those after the same instructions run as `StepCpu` (catch-up after
  each one). The queued samples must match too.
- `ppu::tests::cpu_register_image_matches_per_register_reads`: the image
  against `cpu_read_value` through latch refreshes, partial and full decay,
  palette and OAM-attribute reads.
- Mutation checks: an off-by-one in the even-cycle count, a horizon one DMC
  period too long, or a horizon 50 cycles too long each fail these tests.
- Verus, `nes-proof/src/apu_deferral.rs`: `advance_divider` equals `k`
  single clocks for every counter, reload and `k`, and
  `frame_sequencer_quiet_cycles` never skips a frame-sequencer step.
- Output fingerprints from `profile_frames` are identical to trunk on 41
  ROMs: the five golden ROMs, all blargg APU, CPU, PPU and mapper test ROMs,
  and holy_mapperel. `hot_loop_golden` and the full `nes-core` and
  `nes-test-harness` suites pass.

## Results

Linux x86-64 cloud VM, rustc 1.97.0, default release profile,
`nes-core/examples/profile_frames`, 120 warm-up frames then 3000 timed. Five
interleaved runs per binary, ms/frame, best to worst. The output
fingerprints are identical.

| ROM | trunk | this change | change (best) |
|---|---|---|---|
| homebrew | 0.86-0.92 | 0.66-0.75 | -23% |
| sprite_stress | 1.15-1.21 | 0.93-0.98 | -19% |
| irq_stress_mmc3 | 1.48-1.56 | 1.24-1.30 | -16% |
| irq_stress_fme7 | 1.35-1.56 | 1.17-1.29 | -13% |
| irq_stress_mmc5 | 1.19-1.24 | 1.00-1.08 | -16% |

Instruction counts (callgrind, 200 frames plus warm-up): homebrew 5.10 G to
3.90 G (-24%), sprite_stress 5.21 G to 4.00 G (-23%). On homebrew, the APU
(inclusive) went from 876 M to 168 M instructions (-81%), and the register
image from 701 M to 226 M (-68%).

Trunk built with `CARGO_PROFILE_RELEASE_DEBUG=true` runs homebrew at
1.14-1.17 ms/frame, against 0.63-0.70 for this change. That is a layout
effect in trunk's build, not a real difference, so the table compares
default release builds only.

## Consequences

- The APU is now off the profile: `step_cycles` and `step_cpu_cycle`
  together are about 4% of homebrew's instructions. The PPU renderer and
  the 6502 interpreter, together with its per-instruction bookkeeping
  (`step_single_instruction`, the register image, the write and read logs),
  are what is left.
- Games that stream DMC samples or poll `$4015` in a loop catch up more
  often. Each catch-up is still one batched `step_cycles` call, never slower
  than the old per-cycle loop by more than the horizon check.
- New APU state that the CPU can see (a new status bit, a new IRQ source)
  must bound `observable_quiet_cycles`, and a new per-cycle effect must
  end `quiet_cycles`. Otherwise the proptests above fail.
- The register image is still rebuilt before every instruction. Skipping
  it when nothing changed would need every PPU state change to mark it
  dirty. That is the next step if the image shows up again.

## How to re-measure

```text
cargo build --release -p nes-core --example profile_frames
target/release/examples/profile_frames 3000 [rom]
perf record -g target/release/examples/profile_frames 3000 [rom]
valgrind --tool=callgrind target/release/examples/profile_frames 200 [rom]
```
