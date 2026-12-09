# Homebrew ROM

This directory holds a tiny custom NES ROM generated from in-repo source.

## Build

```powershell
cargo run -p nes-test-harness --bin build_homebrew_rom
```

Default output path:

`roms/homebrew/homebrew.nes`

## Run

```powershell
cargo run -p nes-desktop --release -- .\roms\homebrew\homebrew.nes
```

## Controls

- Arrows: move sprite
- `Esc`: quit desktop

## Sprite/audio stress ROM

`sprite_stress.nes` is a second generated ROM for benchmarks and the hot-loop
golden test: 64 sprites at 16 per scanline, 8x16 toggling, a scrolling
background and three APU channels. Rebuild it with:

```powershell
cargo run -p nes-test-harness --bin build_sprite_stress_rom
```

A test fails if the committed file drifts from its source in
`crates/nes-test-harness/src/sprite_stress.rs`.

## Mapper IRQ stress ROMs

`irq_stress_mmc3.nes`, `irq_stress_fme7.nes` and `irq_stress_mmc5.nes` run
the sprite-stress workload on MMC3, FME-7 and MMC5 with a chain of
mid-frame IRQs that move the scroll and swap CHR banks. They pin the
mapper IRQ timing in the hot-loop golden test and are benchmarked by
`mapper_irq_frame_warm`. Rebuild them with:

```powershell
cargo run -p nes-test-harness --bin build_mapper_irq_stress_roms
```

A test fails if the committed files drift from their source in
`crates/nes-test-harness/src/mapper_irq_stress.rs`.
