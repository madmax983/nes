# PPU test ROMs

Third-party test ROMs that check PPU timing. They run in CI by default
through `crates/nes-test-harness/tests/rom_ppu_tests.rs`; no `nes.toml` or
local ROM paths are needed.

| Directory | Tests | Source | License |
|---|---|---|---|
| `blargg_ppu_vbl_nmi/` | Vblank flag set/clear time, `$2002` read suppression, NMI enable/disable/timing, odd-frame skipped dot | Shay Green (blargg), from [christopherpow/nes-test-roms](https://github.com/christopherpow/nes-test-roms) commit `95d8f621ae55cee0d09b91519a8989ae0e64753b`, `ppu_vbl_nmi/` (`rom_singles/*.nes`, `readme.txt`, `source/`) | No license file. blargg's test ROMs are distributed freely for emulator testing and are vendored by most open-source emulators. `source/` is included as shipped. |

## What passes

All ten: 01-vbl_basics to 10-even_odd_timing. 02, 04 to 08 and 10 need
`$2002` reads timed to their CPU cycle, the CPU's interrupt poll one dot
into the next-to-last cycle and the vblank edge races in
`Ppu::on_status_read` / `write_ctrl` (ADR 0011, issue
[#1531](https://github.com/madmax983/nes/issues/1531)).

Results are read through blargg's `$6000` protocol
(`nes_test_harness::blargg`): status at `$6000` (`0` for pass), signature
`DE B0 61` at `$6001-$6003`, message text from `$6004`.
