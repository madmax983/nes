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
