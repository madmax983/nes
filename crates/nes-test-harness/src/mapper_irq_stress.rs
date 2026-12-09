//! Mapper IRQ stress ROMs: one deterministic workload per IRQ mapper whose
//! IRQ is clocked by the PPU dot hook (MMC3, FME-7, MMC5).
//!
//! The sprite stress ROM is NROM, so it never touches the per-dot mapper
//! callback. These ROMs share its sprite/scroll/audio workload and add a
//! chain of mid-frame IRQs whose handler moves the fine X scroll and swaps a
//! CHR bank, so a mapper IRQ that fires one dot early or late changes the
//! picture:
//!
//! - **MMC3** (mapper 4): A12-clocked scanline counter, reloaded every 20
//!   lines. BG reads `$0000`, sprites `$1000`, and every 64 frames the ROM
//!   flips to 8x16 sprites and swaps the sprite table, which changes the A12
//!   edge pattern.
//! - **FME-7** (mapper 69): CPU-cycle down counter, reloaded with a period
//!   that is not a whole number of scanlines, so the IRQ walks across dots.
//! - **MMC5** (mapper 5): scanline compare IRQ every 30 lines, 1 KiB CHR
//!   mode with separate "B" background banks, so the 8x16 toggle flips the
//!   MMC5 background CHR latch.
//!
//! All three are built from one NROM-256 assembly (the code lives in the
//! fixed last 8 KiB bank at `$E000`, which every one of these mappers maps
//! there at power-on) and then re-labelled with the mapper number. They are
//! used by the hot-loop golden test (`tests/hot_loop_golden.rs`) and the
//! `mapper_irq_frame_warm` benchmarks in `nes-core`.

use std::path::{Path, PathBuf};

/// Mappers with a dot-clocked IRQ that have a stress ROM.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IrqMapper {
    /// Nintendo MMC3 (iNES mapper 4).
    Mmc3,
    /// Sunsoft FME-7 (iNES mapper 69).
    Fme7,
    /// Nintendo MMC5 (iNES mapper 5).
    Mmc5,
}

impl IrqMapper {
    /// Every mapper with a stress ROM.
    pub const ALL: [Self; 3] = [Self::Mmc3, Self::Fme7, Self::Mmc5];

    /// iNES mapper number.
    #[must_use]
    pub const fn ines_number(self) -> u8 {
        match self {
            Self::Mmc3 => 4,
            Self::Fme7 => 69,
            Self::Mmc5 => 5,
        }
    }

    /// File stem of the committed ROM.
    #[must_use]
    pub const fn file_stem(self) -> &'static str {
        match self {
            Self::Mmc3 => "irq_stress_mmc3",
            Self::Fme7 => "irq_stress_fme7",
            Self::Mmc5 => "irq_stress_mmc5",
        }
    }

    /// Mapper-specific assembly spliced into the shared source.
    const fn snippets(self) -> Snippets {
        match self {
            Self::Mmc3 => MMC3,
            Self::Fme7 => FME7,
            Self::Mmc5 => MMC5,
        }
    }
}

/// Default on-disk location of a committed stress ROM.
#[must_use]
pub fn default_mapper_irq_stress_rom_path(mapper: IrqMapper) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..")
        .join("roms")
        .join("homebrew")
        .join(format!("{}.nes", mapper.file_stem()))
}

/// Assembles the IRQ stress ROM for `mapper` (32 KiB PRG, 32 KiB CHR ROM).
///
/// # Errors
///
/// Returns the assembler error message if the source fails to build.
///
/// ## Examples
///
/// ```
/// use nes_test_harness::{IrqMapper, build_mapper_irq_stress_rom};
///
/// let rom = build_mapper_irq_stress_rom(IrqMapper::Mmc3).unwrap();
/// assert_eq!(&rom[0..4], b"NES\x1A");
/// assert_eq!(rom[6] >> 4, 4);
/// ```
pub fn build_mapper_irq_stress_rom(mapper: IrqMapper) -> Result<Vec<u8>, String> {
    let snippets = mapper.snippets();
    let source = SOURCE
        .replace(";@INIT", snippets.init)
        .replace(";@NMI", snippets.nmi)
        .replace(";@IRQ", snippets.irq);
    let options = nes_dsl::RomBuildOptions {
        mirroring: nes_dsl::Mirroring::Vertical,
        chr_rom: stress_chr(),
    };
    let mut rom = nes_dsl::build_ines_nrom_rom(&source, &options).map_err(|e| e.to_string())?;
    let number = mapper.ines_number();
    rom[6] = (rom[6] & 0x0F) | (number << 4);
    rom[7] = (rom[7] & 0x0F) | (number & 0xF0);
    Ok(rom)
}

/// Builds and writes every IRQ stress ROM into `dir`, creating it.
///
/// # Errors
///
/// Returns an error if a ROM fails to assemble or a file can't be written.
pub fn write_mapper_irq_stress_roms(dir: &Path) -> Result<Vec<PathBuf>, String> {
    std::fs::create_dir_all(dir)
        .map_err(|err| format!("failed to create '{}': {err}", dir.display()))?;
    IrqMapper::ALL
        .iter()
        .map(|&mapper| {
            let path = dir.join(format!("{}.nes", mapper.file_stem()));
            let rom = build_mapper_irq_stress_rom(mapper)?;
            std::fs::write(&path, rom)
                .map_err(|err| format!("failed to write '{}': {err}", path.display()))?;
            Ok(path)
        })
        .collect()
}

/// Command-line entry for the `build_mapper_irq_stress_roms` binary: parses
/// `[--out-dir <dir>]`, writes the ROMs and returns the paths written.
///
/// # Errors
///
/// Returns a usage message for unknown arguments, or the write error.
pub fn run_mapper_irq_stress_cli<I>(args: I) -> Result<Vec<PathBuf>, String>
where
    I: IntoIterator<Item = String>,
{
    let mut args = args.into_iter();
    let mut dir = default_mapper_irq_stress_rom_path(IrqMapper::Mmc3)
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_default();
    while let Some(arg) = args.next() {
        match (arg.as_str(), args.next()) {
            ("--out-dir", Some(path)) => dir = PathBuf::from(path),
            _ => return Err("Usage: build_mapper_irq_stress_roms [--out-dir <dir>]".to_owned()),
        }
    }
    write_mapper_irq_stress_roms(&dir)
}

/// 32 1 KiB CHR banks, each with its own tile data, so a bank switch is
/// visible on screen.
fn stress_chr() -> Vec<u8> {
    let mut chr = vec![0_u8; 32 * 1024];
    for (index, byte) in chr.iter_mut().enumerate() {
        let bank = index / 1024;
        let tile = (index / 16) % 64;
        let row = index % 8;
        let plane = (index / 8) % 2;
        let seed = (tile * 37 + row * 11 + bank * 101 + plane * 53) as u8;
        *byte = seed.rotate_left((bank % 8) as u32) ^ (0x81 >> row);
    }
    chr
}

/// Mapper-specific code spliced into [`SOURCE`] at `;@INIT` (reset, before
/// rendering starts), `;@NMI` (re-arm the first IRQ of the frame) and `;@IRQ`
/// (acknowledge, re-arm the next IRQ and swap a CHR bank to the value in A).
#[derive(Debug, Clone, Copy)]
struct Snippets {
    init: &'static str,
    nmi: &'static str,
    irq: &'static str,
}

const MMC3: Snippets = Snippets {
    init: r"
    ; CHR: R0/R1 2 KiB at $0000, R2-R5 1 KiB at $1000; PRG R6/R7 = 0/1
    ldx #$00
mmc3_chr_loop:
    stx $8000
    lda mmc3_banks,X
    sta $8001
    inx
    cpx #$08
    bne mmc3_chr_loop
    lda #$00
    sta $A000
    lda #19
    sta $C000
    sta $C001
    sta $E001
",
    nmi: r"
    sta $E000
    lda #19
    sta $C000
    sta $C001
    sta $E001
",
    irq: r"
    sta $E000
    sta $E001
    and #$1E
    ldx #$00
    stx $8000
    sta $8001
",
};

const FME7: Snippets = Snippets {
    init: r"
    ; CHR regs 0-7 = banks 0-7, mirroring vertical, IRQ counter armed
    ldx #$00
fme7_chr_loop:
    stx $8000
    stx $A000
    inx
    cpx #$08
    bne fme7_chr_loop
    lda #$0C
    sta $8000
    lda #$00
    sta $A000
    jsr fme7_arm_first
",
    nmi: r"
    jsr fme7_arm_first
",
    irq: r"
    pha
    lda #$0D
    sta $8000
    lda #$00
    sta $A000
    ; 2593 CPU cycles: about 22.8 scanlines, so each IRQ lands on a new dot
    lda #$0E
    sta $8000
    lda #$21
    sta $A000
    lda #$0F
    sta $8000
    lda #$0A
    sta $A000
    lda #$0D
    sta $8000
    lda #$81
    sta $A000
    pla
    and #$1F
    ldx #$00
    stx $8000
    sta $A000
    jmp irq_done

fme7_arm_first:
    lda #$0D
    sta $8000
    lda #$00
    sta $A000
    lda #$0E
    sta $8000
    lda #$00
    sta $A000
    lda #$0F
    sta $8000
    lda #$10
    sta $A000
    lda #$0D
    sta $8000
    lda #$81
    sta $A000
    rts
",
};

const MMC5: Snippets = Snippets {
    init: r"
    ; 1 KiB CHR mode, A set = banks 0-7, B set = banks 8-11, vertical NT
    lda #$03
    sta $5101
    ldx #$00
mmc5_chr_loop:
    txa
    sta $5120,X
    inx
    cpx #$08
    bne mmc5_chr_loop
    ldx #$00
mmc5_chr_b_loop:
    txa
    clc
    adc #$08
    sta $5128,X
    inx
    cpx #$04
    bne mmc5_chr_b_loop
    lda #$44
    sta $5105
    lda #30
    sta NEXT_LINE
    sta $5203
    lda #$80
    sta $5204
",
    nmi: r"
    lda $5204
    lda #30
    sta NEXT_LINE
    sta $5203
",
    irq: r"
    tax
    lda $5204
    lda NEXT_LINE
    clc
    adc #30
    sta NEXT_LINE
    sta $5203
    txa
    and #$1F
    sta $5120
    sta $5128
",
};

const SOURCE: &str = r"
.bank 0
.org $8000
    .byte $00

.org $E000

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
.const SPLIT = $03
.const NEXT_LINE = $04
.const IRQ_COUNT = $05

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
    stx SPLIT
    jsr vblank_wait
    jsr vblank_wait
;@INIT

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

    ; nametables 0 and 1 (+ attribute tables): 2048 bytes of tiles
    lda #$20
    sta PPUADDR
    lda #$00
    sta PPUADDR
    ldy #$08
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

    ; audio: pulse 1 and noise
    lda #$09
    sta APU_STATUS
    lda #$BF
    sta $4000
    lda #$00
    sta $4001
    lda #$80
    sta $4002
    lda #$01
    sta $4003
    lda #$3A
    sta $400C
    lda #$05
    sta $400E
    lda #$08
    sta $400F

    jsr build_oam

    ; NMI on, BG $0000, sprites $1000
    lda #$88
    sta CTRL_SHADOW
    sta PPUCTRL
    lda #$1E
    sta PPUMASK
    cli

main_loop:
    jmp main_loop

vblank_wait:
    bit PPUSTATUS
    bpl vblank_wait
    rts

; OAM page $0200: 64 sprites in a 32-line band (see sprite_stress.rs)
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
    adc #$50
    sta $0200,X
    lda FRAME
    and #$3F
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

    lda FRAME
    sta SPLIT
    sta PPUSCROLL
    lda #$00
    sta PPUSCROLL

    ; every 64 frames toggle 8x16 sprites and the sprite pattern table
    lda FRAME
    and #$3F
    bne no_toggle
    lda CTRL_SHADOW
    eor #$28
    sta CTRL_SHADOW
no_toggle:
    lda CTRL_SHADOW
    sta PPUCTRL
;@NMI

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

; Mid-frame split: move fine/coarse X and swap a CHR bank.
irq:
    pha
    txa
    pha
    inc IRQ_COUNT
    lda SPLIT
    clc
    adc #$13
    sta SPLIT
    sta PPUSCROLL
    sta PPUSCROLL
;@IRQ
irq_done:
    pla
    tax
    pla
    rti

mmc3_banks:
    .byte $00, $02, $04, $05, $06, $07, $00, $01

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
    use nes_core::{Command, NesCore};

    #[test]
    fn roms_carry_their_mapper_number_and_chr_size() {
        for mapper in IrqMapper::ALL {
            let rom = build_mapper_irq_stress_rom(mapper).expect("ROM should assemble");
            assert_eq!(&rom[0..4], b"NES\x1A");
            assert_eq!(rom[4], 2, "{mapper:?}: 32 KiB PRG");
            assert_eq!(rom[5], 4, "{mapper:?}: 32 KiB CHR");
            let number = (rom[6] >> 4) | (rom[7] & 0xF0);
            assert_eq!(number, mapper.ines_number());
        }
    }

    #[test]
    fn every_rom_takes_mapper_irqs_each_frame() {
        // The golden test only proves output is stable; this proves the
        // workload actually reaches the mapper IRQ path it is meant to cover.
        for mapper in IrqMapper::ALL {
            let rom = build_mapper_irq_stress_rom(mapper).expect("ROM should assemble");
            let mut core = NesCore::new();
            core.load_ines_rom(&rom).expect("ROM should load");
            for _ in 0..10 {
                core.execute(Command::StepFrame).expect("frame");
            }
            let before = core.read_memory(0x0005);
            core.execute(Command::StepFrame).expect("frame");
            let per_frame = core.read_memory(0x0005).wrapping_sub(before);
            // MMC3 every 20 lines, FME-7 every ~23, MMC5 every 30 (to 239).
            assert!(
                per_frame >= 7,
                "{mapper:?}: only {per_frame} IRQs in a frame"
            );
        }
    }

    #[test]
    fn cli_writes_all_roms_and_rejects_bad_arguments() {
        let dir = std::env::temp_dir().join(format!("nes_irq_roms_{}", std::process::id()));
        let written =
            run_mapper_irq_stress_cli(["--out-dir".to_owned(), dir.display().to_string()])
                .expect("CLI should write the ROMs");
        assert_eq!(written.len(), IrqMapper::ALL.len());
        assert!(run_mapper_irq_stress_cli(["--bogus".to_owned()]).is_err());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn committed_roms_match_source() {
        for mapper in IrqMapper::ALL {
            let built = build_mapper_irq_stress_rom(mapper).expect("ROM should assemble");
            let committed = std::fs::read(default_mapper_irq_stress_rom_path(mapper))
                .expect("roms/homebrew/irq_stress_*.nes should be committed");
            assert_eq!(
                built, committed,
                "{mapper:?}: regenerate with `cargo run -p nes-test-harness --bin build_mapper_irq_stress_roms`"
            );
        }
    }
}
