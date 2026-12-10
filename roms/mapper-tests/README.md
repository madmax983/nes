# Mapper test ROMs

Third-party test ROMs that check mapper behavior. They run in CI by default
through `crates/nes-test-harness/tests/rom_mapper_tests.rs`; no `nes.toml`
or local ROM paths are needed.

| Directory | Tests | Source | License |
|---|---|---|---|
| `blargg_mmc3_test_2/` | MMC3 IRQ counter, A12 clocking, MMC3 vs MMC3A | Shay Green (blargg), from [christopherpow/nes-test-roms](https://github.com/christopherpow/nes-test-roms) commit `95d8f621ae55cee0d09b91519a8989ae0e64753b`, `mmc3_test_2/` | No license file. blargg's test ROMs are distributed freely for emulator testing and are vendored by most open-source emulators. `source/` is included as shipped. |
| `holy_mapperel/` | Board detection: PRG/CHR banking, CHR-RAM, mirroring, work RAM, battery bit, IRQs for many boards | Damian Yerrick (PinoBatch), built from [pinobatch/holy-mapperel](https://github.com/pinobatch/holy-mapperel) commit `4e48b59432b5f1d3c011ac830e40ddf7ed5bbc61` (v0.03pre) | zlib, see `holy_mapperel/LICENSE.txt` |
| `mmc5/` | `mmc5test_v2`: which CHR register set `$2007` reads use. `mmc5exram`: running code from ExRAM | Drag (`mmc5test_v2`) and Quietust (`mmc5exram`), from the same nes-test-roms commit, `mmc5test_v2/` and `mmc5exram/` | No license file; same as blargg above. Assembly source included. |

## What passes

| ROM | Status |
|---|---|
| `mmc3_test_2` 1-clocking, 2-details, 3-A12_clocking, 5-MMC3 | Pass |
| `mmc3_test_2` 6-MMC3_alt | Passes when loaded as NES 2.0 mapper 4 submapper 4 (MMC3A). The test checks that the default MMC3 fails it and that the MMC3A board fails 5-MMC3, as on hardware. |
| `mmc3_test_2` 4-scanline_timing | `#[ignore]`d, see below |
| Holy Mapperel | Pass on 26 boards (mappers 0, 1, 2, 3, 4, 7, 9, 10, 11, 66, 69 in the sizes upstream ships) |
| `mmc5test_v2` | Pass: all 4 bank orders in 8x8 and 8x16 sprite mode |
| `mmc5exram` | Pass: raster bars move and the self-test table matches |

### Why 4-scanline_timing is ignored

The test reads `$2002` in a loop to find the exact PPU dot where the MMC3
IRQ fires. This core runs a whole CPU instruction and then catches the PPU
up, so a `$2002` read sees the PPU as it was when the instruction started,
up to 3 dots off. The same gap fails blargg `ppu_vbl_nmi` tests 02, 04 to
08 and 10. Fixing it means syncing the PPU before each CPU read of `$2000-$3FFF`,
which is a CPU/PPU timing change, not a mapper fix. Tracked in
[#1531](https://github.com/madmax983/nes/issues/1531).

### Holy Mapperel boards not tested

Upstream also builds ROMs for mappers 13, 28, 34, 78.3, 118 and 180, a
1 MiB MMC3 and NROM with 32 KiB CHR-RAM. This core does not implement those
boards, so `holy_mapperel::BOARDS` leaves them out.

## How the tests read results

- blargg: the ROM writes a status byte to `$6000` (`$80` while running, `0`
  for pass), the signature `DE B0 61` to `$6001-$6003` and a text message
  from `$6004`.
- Holy Mapperel: the result is in zero page (`$15` mapper, `$17-$20`
  detected sizes and features, see `nes_test_harness::holy_mapperel::Report`).
  The test waits until the CPU sits in the report's vsync loop
  (`$C1D7-$C1DC`, from `ld65 -Ln`) and compares with what each board should
  report.
- MMC5: these ROMs only draw to the screen, so the tests read the PPU and
  ExRAM state the screen is drawn from.

## Rebuilding Holy Mapperel

Only `mapperel-primary.nes` is vendored. The test makes each board's ROM in
memory with `holy_mapperel::build_rom`, a port of upstream
`tools/make_roms.py` that gives byte-identical files for all 26 boards.

```sh
sudo apt-get install cc65 python3-pil
git clone https://github.com/pinobatch/holy-mapperel
cd holy-mapperel
git checkout 4e48b59432b5f1d3c011ac830e40ddf7ed5bbc61
make mapperel-primary.nes
sha1sum mapperel-primary.nes  # 254f10aa7e06c3d5cd3d6fe3cbe6d61ac7525ebc
```

The build embeds the last commit's text, so a different checkout gives a
different SHA-1. If the code moves, update `HOLY_MAPPEREL_REPORT_LOOP` in
the test from the new `map.txt`.
