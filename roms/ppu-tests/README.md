# PPU test ROMs

Third-party test ROMs that check PPU timing. They run in CI by default
through `crates/nes-test-harness/tests/rom_ppu_tests.rs`; no `nes.toml` or
local ROM paths are needed.

| Directory | Tests | Source | License |
|---|---|---|---|
| `blargg_ppu_open_bus/` | PPU I/O latch: which register bits read it, which refresh it, and its decay | Shay Green (blargg), same repository and commit, `ppu_open_bus/` (`ppu_open_bus.nes`, `readme.txt`, `source/`) | As below. |
| `bisqwit_ppu_read_buffer/` | `$2007` read buffer, CIRAM/CHR/palette reads and mirroring, open bus, OAM DMA from the PPU registers, dummy reads of indexed instructions | Joel Yliluoma (Bisqwit), same repository and commit, `ppu_read_buffer/` (`test_ppu_read_buffer.nes`, `readme.txt`, `source/`); reports through blargg's `$6000` protocol | No license file; distributed freely for emulator testing like blargg's. `source/` is included as shipped. |
| `blargg_ppu_vbl_nmi/` | Vblank flag set/clear time, `$2002` read suppression, NMI enable/disable/timing, odd-frame skipped dot | Shay Green (blargg), from [christopherpow/nes-test-roms](https://github.com/christopherpow/nes-test-roms) commit `95d8f621ae55cee0d09b91519a8989ae0e64753b`, `ppu_vbl_nmi/` (`rom_singles/*.nes`, `readme.txt`, `source/`) | No license file. blargg's test ROMs are distributed freely for emulator testing and are vendored by most open-source emulators. `source/` is included as shipped. |

## What passes

All ten: 01-vbl_basics to 10-even_odd_timing. 02, 04 to 08 and 10 need
`$2002` reads timed to their CPU cycle, the CPU's interrupt poll one dot
into the next-to-last cycle and the vblank edge races in
`Ppu::on_status_read` / `write_ctrl` (ADR 0011, issue
[#1531](https://github.com/madmax983/nes/issues/1531)).

`ppu_open_bus` and `test_ppu_read_buffer` pass too (ADR 0014): the PPU
keeps an I/O latch that register writes and driven read bits refresh and
that decays to 0 after about 600 ms; OAM DMA from page `$20-$3F` reads the
registers with their side effects; and the CPU issues the 6502's dummy
read of the uncorrected address for indexed stores and page-crossing
indexed loads. `test_ppu_read_buffer` runs about 1,300 frames, so it gets a
2,000-frame budget.

Results are read through blargg's `$6000` protocol
(`nes_test_harness::blargg`): status at `$6000` (`0` for pass), signature
`DE B0 61` at `$6001-$6003`, message text from `$6004`.
