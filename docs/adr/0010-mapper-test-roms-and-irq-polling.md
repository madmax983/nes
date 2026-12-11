# ADR 0010: Mapper Test ROMs in CI, 6502 IRQ Polling and MMC3 A12 on the PPU Bus

**Date:** 2026-12-10
**Status:** Accepted
**Context:** `roms/mapper-tests/`, `crates/nes-test-harness/tests/rom_mapper_tests.rs`,
`crates/nes-test-harness/src/holy_mapperel.rs`, `crates/nes-core/src/api.rs`
(`step_single_instruction`, `replay_cpu_bus_side_effects`, `build_mapper`),
`crates/nes-core/src/mapper/{mmc1,mmc3,mmc5,fme7}.rs`, `crates/nes-core/src/rom.rs`,
`crates/nes-proof/src/{mapper_mmc1_banking,mapper_dot_span}.rs`

---

## Context

The mapper tests so far were our own unit tests and the golden-hash IRQ
stress ROMs from ADR 0009, which pin current output but do not say whether
that output is right. The existing third-party ROM gates (nestest, blargg
CPU/APU) are `#[ignore]`d and need local ROM paths, so CI never runs them.

We vendored three sets of mapper test ROMs (provenance and licenses in
`roms/mapper-tests/README.md`) and run them in CI by default. On trunk:

| ROM | Trunk result |
|---|---|
| blargg `mmc3_test_2` 1 to 6 | All 6 fail |
| Holy Mapperel | MMC1 boards detected as UNROM (no CHR banking, mirroring or work RAM). MMC2/MMC4 CHR latch fails. Every board reports work RAM, even boards without it. 32 KiB CHR-RAM refused. |
| `mmc5test_v2` | 16 KiB PRG ROM refused. In 8x16 mode `$2007` reads the wrong CHR register set. |

## Decision

Fix the emulator until each ROM reports a pass, except one test that needs
a CPU/PPU timing change (below). The fixes, by what each ROM found:

1. **6502 IRQ polling.** The CPU now samples the IRQ line at the end of an
   instruction's next-to-last cycle, not after the last one. `CLI`, `SEI`
   and `PLP` poll with the I flag from before the instruction, so an IRQ
   pending during `CLI` is taken one instruction later and one pending
   during `SEI` is still taken. `RTI` polls with the restored flag.
   (`mmc3_test_2` 2-details, 5-MMC3.)
2. **MMC3 A12 follows the PPU bus.** With rendering off, the PPU address
   bus holds `v`, so `$2006` writes and `$2007` accesses can raise A12 and
   clock the IRQ counter. A12 held high clocks it once. (3-A12_clocking.)
3. **MMC3A.** NES 2.0 mapper 4 submapper 4 selects the MMC3A IRQ: a counter
   that reloads to 0 by itself does not fire, only a `$C001` reload or a
   1 to 0 step does. (6-MMC3_alt.)
4. **MMC1, full board.** CHR banking in 8 KiB and 4 KiB modes, mirroring
   control, `$E000` bit 4 work-RAM disable, SNROM's CHR bit 4 disable,
   SUROM/SXROM 256 KiB PRG halves and SXROM work-RAM banks. The
   arithmetic is proved in `mapper_mmc1_banking.rs`.
5. **NES 2.0 RAM sizes.** The header's submapper, PRG-RAM and CHR-RAM sizes
   are parsed. PRG-RAM size 0 means no work RAM: `$6000-$7FFF` reads open
   bus. MMC1, MMC3 and Color Dreams take the CHR-RAM size (32 KiB boards).
6. **MMC2/MMC4 latch on `$2007` reads.** A `$2007` read of `$0FD8` etc.
   flips the latch, as a PPU fetch does.
7. **MMC5.** In 8x16 sprite mode, `$2007` reads use the register set the
   CPU wrote last (A for `$5120-$5127`, B for `$5128-$512B`). Small PRG ROMs
   are mirrored to 32 KiB, not padded with zeros.

```mermaid
flowchart LR
    I[Instruction runs on CPU] --> R{Bus side effects?}
    R -- no --> G{I clear, or CLI/SEI/PLP/RTI?}
    G -- no --> A[Advance all cycles]
    G -- yes --> L{IRQ line high, or a source could rise this soon?}
    L -- high --> A2[Advance all cycles, IRQ taken]
    L -- neither --> A
    L -- could rise --> S[Advance n-1 cycles, sample line, advance 1]
    R -- yes --> W[Replay cycle by cycle, sample line before the last]
```

### Cost of IRQ polling and how it was won back

Sampling one cycle early splits each instruction's hardware advance in
two. With the split on every instruction where an IRQ could be taken,
`irq_stress_mmc3` slowed from about 1.24 to 1.39 ms/frame (+12%).

Two facts make most splits unnecessary. First, every IRQ source (APU frame
counter, DMC, MMC3, FME-7, MMC5) is acknowledged only by a CPU register
access, so in an instruction with no bus side effects a line that is high
stays high. Second, each source can say cheaply whether it could rise in
the next few cycles: the MMC3 counter is one or two clocks from 0, the
FME-7 counter is within `cycles` of underflow, MMC5 is one line short of
its target, the APU frame step is near step 4, or DMC is on its last byte.
The split now happens only then. Each predicate has a unit test that runs
the hardware and checks that a "no" was never wrong.

Release build, 3000 frames, three interleaved runs each:

| ROM | Trunk ms/frame | This change ms/frame |
|---|---|---|
| `irq_stress_mmc3` | 1.23 to 1.32 | 1.27 to 1.34 |
| `irq_stress_fme7` | 1.18 to 1.29 | 1.21 to 1.22 |
| `irq_stress_mmc5` | 1.07 to 1.08 | 1.06 to 1.11 |
| homebrew | 0.74 to 0.78 | 0.76 to 0.79 |

## Golden hashes

`hot_loop_golden.rs` pins the IRQ stress ROMs' output. Three hashes change,
and only because of fixes 1 and 2: the IRQ handler now starts one
instruction later or earlier in some places (polling), and the MMC3 counter
is clocked by the ROM's `$3F00` palette upload (A12 on the bus). We checked
this by turning each fix off in turn: with both off, all three old hashes
come back. The sprite stress, save-state and homebrew hashes do not change.

## Not fixed: `mmc3_test_2` 4-scanline_timing

*Fixed later by ADR 0011 (cycle-exact `$2002` reads and the interrupt poll
point); the test now runs in CI.*

The test reads `$2002` to find the dot where the IRQ fires. This core runs
a CPU instruction and then catches the PPU up, so a `$2002` read sees the
PPU as it was at the start of the instruction. blargg `ppu_vbl_nmi` 02 and
04 to 08 and 10 fail for the same reason. Fixing it means catching the PPU up
before each CPU read of `$2000-$3FFF`, a CPU/PPU scheduling change with its
own performance cost. The test is `#[ignore]`d with a reason and tracked
in issue #1531.

## Consequences

- Mapper correctness is now checked by ROMs written against real hardware,
  in CI, on every PR.
- Holy Mapperel covers only boards this core implements (26). Boards for
  mappers 13, 28, 34, 78.3, 118 and 180 are listed in
  `holy_mapperel::BOARDS` as not tested and can be turned on when those
  mappers land.
- `LoadedMapper` grew IRQ "could rise soon" queries. A new mapper with an
  IRQ must add one, or it may take IRQs one instruction late in
  instructions with no bus side effects. The `_ => false` arm in
  `LoadedMapper::irq_may_rise_within` is correct only for mappers with no
  IRQ; `irq_pending` has the same arm list, so add both together.
