# APU test ROMs

Third-party test ROMs that check APU behaviour and timing. They run in CI
by default through `crates/nes-test-harness/tests/rom_apu_tests.rs`; no
`nes.toml` or local ROM paths are needed.

| Directory | Tests | Source | License |
|---|---|---|---|
| `blargg_apu_test/` | Length counters and table, frame IRQ flag, `$4017` write jitter, frame-sequencer step timing, IRQ flag timing, DMC basics and rates | Shay Green (blargg), from [christopherpow/nes-test-roms](https://github.com/christopherpow/nes-test-roms) commit `95d8f621ae55cee0d09b91519a8989ae0e64753b`, `apu_test/` (`rom_singles/*.nes`, `readme.txt`, `source/`) | No license file. blargg's test ROMs are distributed freely for emulator testing and are vendored by most open-source emulators. `source/` is included as shipped. |

## What passes

All eight: 1-len_ctr to 8-dmc_rates. 4 to 6 need the frame sequencer on
its hardware CPU-cycle schedule, the 3-or-4-cycle `$4017` write delay and
`$4015` reads timed to their CPU cycle; 8 needs NTSC DMC rate 13 = 84
cycles (ADR 0012).

Results are read through blargg's `$6000` protocol
(`nes_test_harness::blargg`).
