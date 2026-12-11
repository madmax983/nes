# CPU test ROMs

Third-party test ROMs that check 6502 instruction timing and interrupt
behaviour. They run in CI by default through
`crates/nes-test-harness/tests/rom_cpu_tests.rs`; no `nes.toml` or local
ROM paths are needed.

| Directory | Tests | Source | License |
|---|---|---|---|
| `blargg_cpu_interrupts_v2/` | CLI/SEI/PLP latency, NMI hijacking `BRK` and IRQ, IRQ around sprite DMA, taken branches delaying IRQ | Shay Green (blargg), from [christopherpow/nes-test-roms](https://github.com/christopherpow/nes-test-roms) commit `95d8f621ae55cee0d09b91519a8989ae0e64753b`, `cpu_interrupts_v2/` (`rom_singles/*.nes`, `readme.txt`, `source/`) | No license file. blargg's test ROMs are distributed freely for emulator testing and are vendored by most open-source emulators. `source/` is included as shipped. |
| `blargg_instr_timing/` | Cycle count of every official and unofficial instruction (bar the 12 halting ones), branch timing | Same, `instr_timing/` (`rom_singles/*.nes`, `readme.txt`, `source/`) | Same. |

## What passes

All seven singles. The multi-test `instr_timing.nes` is not vendored: it
asks for a reset between tests (status `$81`), which the runner does not do,
and the singles cover the same tests.

What they needed (ADR 0013): the unofficial stores `SHA`/`SHX`/`SHY`/`TAS`
and `LAS`/`ANE`; an NMI on or before cycle 4 of a `BRK` or IRQ sequence
taking its vector; no interrupt poll at the end of an interrupt sequence;
a taken same-page branch polling only on its operand cycle; and the APU
stepping before the CPU's bus access within a cycle.

Results are read through blargg's `$6000` protocol
(`nes_test_harness::blargg`).
