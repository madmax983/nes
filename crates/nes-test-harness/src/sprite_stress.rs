//! Sprite/audio stress ROM: a deterministic, in-repo workload for the
//! emulator's hot loop.
//!
//! The homebrew ROM draws one sprite and plays no sound, so it never
//! exercises the per-scanline sprite limit, sprite overflow, 8x16 sprites,
//! flips, priority or the APU mixer. This ROM does all of that every frame:
//!
//! - 64 sprites packed into a 32-pixel band (16 per scanline, so the 8-sprite
//!   limit and the overflow flag fire), cycling through tiles, all four
//!   palettes, both flips and both priorities, and drifting each frame.
//! - Every 64 frames it flips between 8x8 and 8x16 sprites and swaps the
//!   sprite pattern table.
//! - A tiled, horizontally scrolling background, so sprite-0 hit and
//!   background/sprite priority both happen.
//! - Pulse 1, triangle and noise playing, with the pulse pitch swept per
//!   frame.
//!
//! It is used by the hot-loop golden test (`tests/hot_loop_golden.rs`) to
//! prove optimizations keep output bit-identical, and by the
//! `sprite_stress_frame_warm` benchmark in `nes-core`.

use std::path::{Path, PathBuf};

/// Default on-disk location of the committed stress ROM.
#[must_use]
pub fn default_sprite_stress_rom_path() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..")
        .join("roms")
        .join("homebrew")
        .join("sprite_stress.nes")
}

/// Assembles the sprite/audio stress ROM (NROM, 8 KiB CHR ROM).
///
/// # Errors
///
/// Returns the assembler error message if the embedded source fails to build.
///
/// ## Examples
///
/// ```
/// let rom = nes_test_harness::build_sprite_stress_rom().unwrap();
/// assert_eq!(&rom[0..4], b"NES\x1A");
/// ```
pub fn build_sprite_stress_rom() -> Result<Vec<u8>, String> {
    let options = nes_dsl::RomBuildOptions {
        chr_rom: stress_chr(),
        ..nes_dsl::RomBuildOptions::default()
    };
    nes_dsl::build_ines_nrom_rom(SOURCE, &options).map_err(|e| e.to_string())
}

/// Builds and writes the stress ROM, creating parent directories.
///
/// # Errors
///
/// Returns an error if the ROM fails to assemble or the file can't be written.
pub fn write_sprite_stress_rom(path: &Path) -> Result<(), String> {
    let rom = build_sprite_stress_rom()?;
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|err| format!("failed to create '{}': {err}", parent.display()))?;
    }
    std::fs::write(path, rom).map_err(|err| format!("failed to write '{}': {err}", path.display()))
}

/// Command-line entry for the `build_sprite_stress_rom` binary: parses
/// `[--out <path>]`, writes the ROM and returns the path written.
///
/// # Errors
///
/// Returns a usage message for unknown arguments, or the write error.
pub fn run_sprite_stress_cli<I>(args: I) -> Result<PathBuf, String>
where
    I: IntoIterator<Item = String>,
{
    let mut args = args.into_iter();
    let mut out = default_sprite_stress_rom_path();
    while let Some(arg) = args.next() {
        match (arg.as_str(), args.next()) {
            ("--out", Some(path)) => out = PathBuf::from(path),
            _ => return Err("Usage: build_sprite_stress_rom [--out <path>]".to_owned()),
        }
    }
    write_sprite_stress_rom(&out)?;
    Ok(out)
}

/// Eight distinct 2-bit tiles, repeated in both pattern tables (the second
/// copy inverted) so swapping tables changes what is drawn.
fn stress_chr() -> Vec<u8> {
    let mut chr = vec![0_u8; 8192];
    for tile in 0..256_usize {
        for row in 0..8_usize {
            let seed = (tile * 37 + row * 11) as u8;
            let plane0 = seed.rotate_left((tile % 8) as u32) ^ (0x81 >> (row % 8));
            let plane1 = seed.rotate_right((row % 5) as u32) & (0xF0 >> (tile % 4));
            let lo = tile * 16 + row;
            chr[lo] = plane0;
            chr[lo + 8] = plane1;
            chr[0x1000 + lo] = !plane0;
            chr[0x1000 + lo + 8] = plane1 ^ 0x5A;
        }
    }
    chr
}

const SOURCE: &str = r"
.bank 0
.org $C000

.const PPUCTRL = $2000
.const PPUMASK = $2001
.const PPUSTATUS = $2002
.const OAMADDR = $2003
.const PPUSCROLL = $2005
.const PPUADDR = $2006
.const PPUDATA = $2007
.const OAMDMA = $4014
.const APU_STATUS = $4015
.const APU_FRAME = $4017

.const FRAME = $00
.const CTRL_SHADOW = $01
.const TMP = $02

reset:
    sei
    cld
    ldx #$40
    stx APU_FRAME
    ldx #$FF
    txs
    inx
    stx PPUCTRL
    stx PPUMASK
    stx $4010
    stx FRAME
    jsr vblank_wait
    jsr vblank_wait

    ; palettes: 32 bytes from table
    lda PPUSTATUS
    lda #$3F
    sta PPUADDR
    lda #$00
    sta PPUADDR
    ldx #$00
pal_loop:
    lda palette,X
    sta PPUDATA
    inx
    cpx #$20
    bne pal_loop

    ; nametable 0 (+ attribute table): 1024 bytes of a tile pattern
    lda #$20
    sta PPUADDR
    lda #$00
    sta PPUADDR
    ldy #$04
    ldx #$00
nt_loop:
    txa
    eor TMP
    sta PPUDATA
    inx
    bne nt_loop
    inc TMP
    dey
    bne nt_loop

    ; audio: pulse 1, triangle, noise
    lda #$0F
    sta APU_STATUS
    lda #$BF
    sta $4000
    lda #$00
    sta $4001
    lda #$80
    sta $4002
    lda #$01
    sta $4003
    lda #$FF
    sta $4008
    lda #$40
    sta $400A
    lda #$02
    sta $400B
    lda #$3A
    sta $400C
    lda #$05
    sta $400E
    lda #$08
    sta $400F

    jsr build_oam

    lda #$88
    sta CTRL_SHADOW
    sta PPUCTRL
    lda #$1E
    sta PPUMASK

main_loop:
    jmp main_loop

vblank_wait:
    bit PPUSTATUS
    bpl vblank_wait
    rts

; OAM page $0200: sprite i (X = 4i)
;   Y    = ((i & 15) * 2) + $40 + (FRAME & 31)
;   tile = i + FRAME/4
;   attr = i * 4 + i/16 (palettes, priority, flips cycle)
;   X    = i * 8 + FRAME
build_oam:
    ldx #$00
oam_loop:
    txa
    lsr A
    lsr A
    sta TMP
    and #$0F
    asl A
    clc
    adc #$40
    sta $0200,X
    lda FRAME
    and #$1F
    clc
    adc $0200,X
    sta $0200,X
    lda FRAME
    lsr A
    lsr A
    clc
    adc TMP
    sta $0201,X
    txa
    clc
    adc TMP
    sta $0202,X
    txa
    asl A
    clc
    adc FRAME
    sta $0203,X
    inx
    inx
    inx
    inx
    bne oam_loop
    rts

nmi:
    pha
    txa
    pha
    tya
    pha

    lda #$00
    sta OAMADDR
    lda #$02
    sta OAMDMA

    ; scroll X by frame, Y fixed
    lda FRAME
    sta PPUSCROLL
    lda #$00
    sta PPUSCROLL

    ; every 64 frames toggle 8x16 sprites and sprite pattern table
    lda FRAME
    and #$3F
    bne no_toggle
    lda CTRL_SHADOW
    eor #$28
    sta CTRL_SHADOW
no_toggle:
    lda CTRL_SHADOW
    sta PPUCTRL

    ; sweep pulse pitch
    lda FRAME
    sta $4002

    inc FRAME
    jsr build_oam

    pla
    tay
    pla
    tax
    pla
    rti

irq:
    rti

palette:
    .byte $0F, $21, $16, $30
    .byte $0F, $01, $11, $31
    .byte $0F, $06, $16, $26
    .byte $0F, $09, $19, $29
    .byte $0F, $14, $24, $34
    .byte $0F, $02, $12, $22
    .byte $0F, $07, $17, $27
    .byte $0F, $0A, $1A, $2A

.reset reset
.nmi nmi
.irq irq
";

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stress_rom_builds_as_nrom() {
        let rom = build_sprite_stress_rom().expect("stress ROM should assemble");
        assert_eq!(&rom[0..4], b"NES\x1A");
        assert_eq!(rom[5], 1, "one 8 KiB CHR bank");
        assert_eq!(rom[6] >> 4, 0, "mapper 0");
    }

    #[test]
    fn cli_writes_rom_to_out_path_and_creates_parents() {
        let dir = std::env::temp_dir().join(format!("nes_stress_rom_{}", std::process::id()));
        let out = dir.join("nested").join("stress.nes");
        let written = run_sprite_stress_cli(["--out".to_owned(), out.display().to_string()])
            .expect("CLI should write the ROM");
        assert_eq!(written, out);
        assert_eq!(
            std::fs::read(&out).expect("ROM written"),
            build_sprite_stress_rom().expect("ROM builds")
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn cli_rejects_unknown_or_incomplete_arguments() {
        assert!(run_sprite_stress_cli(["--bogus".to_owned()]).is_err());
        assert!(run_sprite_stress_cli(["--out".to_owned()]).is_err());
    }

    #[test]
    fn write_reports_unwritable_path() {
        // A path under an existing file can't be created.
        let file = std::env::temp_dir().join(format!("nes_stress_file_{}", std::process::id()));
        std::fs::write(&file, b"x").expect("temp file");
        let err = write_sprite_stress_rom(&file.join("sub").join("rom.nes"));
        assert!(err.is_err());
        let _ = std::fs::remove_file(file);
    }

    #[test]
    fn committed_stress_rom_matches_source() {
        let built = build_sprite_stress_rom().expect("stress ROM should assemble");
        let committed = std::fs::read(default_sprite_stress_rom_path())
            .expect("roms/homebrew/sprite_stress.nes should be committed");
        assert_eq!(
            built, committed,
            "regenerate with `cargo run -p nes-test-harness --bin build_sprite_stress_rom`"
        );
    }
}
