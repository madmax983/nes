use alloc::{vec, vec::Vec};

use super::Mapper;
use crate::rom::NametableMirroring;
use serde::{Deserialize, Serialize};

const PRG_BANK_BYTES: usize = 16 * 1024;
const CHR_BANK_4K: usize = 4 * 1024;
const CHR_WINDOW_BYTES: usize = 8 * 1024;
const PRG_RAM_BANK_BYTES: usize = 8 * 1024;
const PRG_RAM_BASE: u16 = 0x6000;
const PRG_RAM_END: u16 = 0x7FFF;
/// PRG banks reachable without the SUROM/SXROM outer-bank line (256 KiB).
const PRG_INNER_BANKS: usize = 16;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
/// Mapper 1 (MMC1, SxROM boards).
///
/// Implements the 5-bit serial port and all four registers: control
/// (mirroring, PRG and CHR modes), two CHR bank registers (8 KiB or 2 x
/// 4 KiB, CHR-ROM or CHR-RAM) and the PRG bank register with the MMC1B
/// work-RAM disable bit. Board wiring of the CHR register's high bits is
/// derived from the ROM's sizes, as on real SxROM boards:
///
/// * 512 KiB PRG (SUROM/SXROM): CHR bit 4 selects the 256 KiB PRG half.
/// * 32 KiB work RAM (SXROM): CHR bits 2-3 select the 8 KiB RAM bank;
///   16 KiB (SOROM): CHR bit 3.
/// * CHR-RAM with at most 256 KiB PRG (SNROM): CHR bit 4 disables work RAM.
///
/// The high bits are taken from CHR bank register 0, which is what every
/// SxROM game keeps them in (the hardware uses whichever register the PPU
/// is reading through).
pub struct Mmc1 {
    prg_bank_count: usize,
    _chr_bank_count: u8,
    control: u8,
    shift_register: u8,
    shift_count: u8,
    selected_prg_bank: u8,
    prg_rom: Vec<u8>,
    #[serde(default)]
    chr_bank_0: u8,
    #[serde(default)]
    chr_bank_1: u8,
    /// PRG bank register bit 4 (MMC1B+): work RAM disabled.
    #[serde(default)]
    prg_ram_disabled: bool,
    /// CHR-ROM, or CHR-RAM when `chr_writable`.
    #[serde(default)]
    chr_data: Vec<u8>,
    #[serde(default)]
    chr_writable: bool,
    /// Work RAM at `$6000-$7FFF` (empty when the board has none).
    #[serde(default)]
    prg_ram: Vec<u8>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Mmc1State {
    pub control: u8,
    pub shift_register: u8,
    pub shift_count: u8,
    pub selected_prg_bank: u8,
    pub chr_bank_0: u8,
    pub chr_bank_1: u8,
    pub prg_ram_disabled: bool,
    pub prg_ram: Vec<u8>,
}

impl Mmc1 {
    const SHIFT_RESET: u8 = 0x10;
    const CONTROL_RESET: u8 = 0x0C;

    /// Creates a synthetic MMC1 instance for tests.
    #[must_use]
    pub fn new(prg_bank_count: u8, chr_bank_count: u8) -> Self {
        let effective_prg_banks = usize::from(prg_bank_count.max(1));
        let mut mapper = Self::from_prg_chr(
            vec![0_u8; effective_prg_banks * PRG_BANK_BYTES],
            Vec::new(),
            CHR_WINDOW_BYTES,
            PRG_RAM_BANK_BYTES,
        );
        mapper._chr_bank_count = chr_bank_count.max(1);
        mapper
    }

    /// Builds MMC1 from PRG ROM bytes with 8 KiB CHR-RAM and 8 KiB work RAM.
    #[must_use]
    pub fn from_prg_rom(prg_rom: Vec<u8>, chr_bank_count: u8) -> Self {
        let mut mapper =
            Self::from_prg_chr(prg_rom, Vec::new(), CHR_WINDOW_BYTES, PRG_RAM_BANK_BYTES);
        mapper._chr_bank_count = chr_bank_count.max(1);
        mapper
    }

    /// Builds MMC1 from PRG and CHR ROM. Empty `chr_rom` means CHR-RAM of
    /// `chr_ram_bytes` (at least 8 KiB); `prg_ram_bytes` of work RAM
    /// (0, 8, 16 or 32 KiB) is mapped at `$6000`.
    #[must_use]
    pub fn from_prg_chr(
        prg_rom: Vec<u8>,
        chr_rom: Vec<u8>,
        chr_ram_bytes: usize,
        prg_ram_bytes: usize,
    ) -> Self {
        let (prg_rom, prg_bank_count) = Self::normalize_prg_rom(prg_rom);
        let (mut chr_data, chr_writable) = if chr_rom.is_empty() {
            (vec![0_u8; chr_ram_bytes.max(CHR_WINDOW_BYTES)], true)
        } else {
            (chr_rom, false)
        };
        let chr_len = chr_data
            .len()
            .max(CHR_WINDOW_BYTES)
            .next_multiple_of(CHR_BANK_4K);
        chr_data.resize(chr_len, 0);
        let prg_ram_len = prg_ram_bytes.next_multiple_of(PRG_RAM_BANK_BYTES);
        Self {
            prg_bank_count,
            _chr_bank_count: 1,
            control: Self::CONTROL_RESET,
            shift_register: Self::SHIFT_RESET,
            shift_count: 0,
            selected_prg_bank: 0,
            prg_rom,
            chr_bank_0: 0,
            chr_bank_1: 0,
            prg_ram_disabled: false,
            chr_data,
            chr_writable,
            prg_ram: vec![0_u8; prg_ram_len],
        }
    }

    /// Returns whether the serial shift register is in reset state.
    #[must_use]
    pub fn shift_is_reset(&self) -> bool {
        self.shift_register == Self::SHIFT_RESET && self.shift_count == 0
    }

    /// Returns selected PRG bank register value.
    #[must_use]
    pub fn selected_prg_bank(&self) -> u8 {
        self.selected_prg_bank
    }

    #[must_use]
    pub(crate) fn state(&self) -> Mmc1State {
        Mmc1State {
            control: self.control,
            shift_register: self.shift_register,
            shift_count: self.shift_count,
            selected_prg_bank: self.selected_prg_bank,
            chr_bank_0: self.chr_bank_0,
            chr_bank_1: self.chr_bank_1,
            prg_ram_disabled: self.prg_ram_disabled,
            prg_ram: self.prg_ram.clone(),
        }
    }

    pub(crate) fn restore_state(&mut self, state: Mmc1State) {
        self.control = state.control;
        self.shift_register = state.shift_register;
        self.shift_count = state.shift_count;
        self.selected_prg_bank = state.selected_prg_bank;
        self.chr_bank_0 = state.chr_bank_0;
        self.chr_bank_1 = state.chr_bank_1;
        self.prg_ram_disabled = state.prg_ram_disabled;
        if state.prg_ram.len() == self.prg_ram.len() {
            self.prg_ram = state.prg_ram;
        }
    }

    /// Reads PRG through current MMC1 bank mode.
    #[must_use]
    pub fn read_prg(&self, addr: u16) -> u8 {
        <Self as Mapper>::read_prg(self, addr)
    }

    /// Writes serial control bits into MMC1 mapper registers.
    pub fn write_prg(&mut self, addr: u16, value: u8) {
        <Self as Mapper>::write_prg(self, addr, value);
    }

    fn normalize_prg_rom(mut prg_rom: Vec<u8>) -> (Vec<u8>, usize) {
        if prg_rom.is_empty() {
            prg_rom.resize(PRG_BANK_BYTES, 0);
        }
        let remainder = prg_rom.len() % PRG_BANK_BYTES;
        if remainder != 0 {
            prg_rom.resize(prg_rom.len() + (PRG_BANK_BYTES - remainder), 0);
        }
        let prg_bank_count = (prg_rom.len() / PRG_BANK_BYTES).max(1);
        (prg_rom, prg_bank_count)
    }

    fn reset_shift(&mut self) {
        self.shift_register = Self::SHIFT_RESET;
        self.shift_count = 0;
    }

    fn commit_shift_register(&mut self, addr: u16) {
        let value = self.shift_register & 0x1F;
        match addr {
            0x8000..=0x9FFF => self.control = value,
            0xA000..=0xBFFF => self.chr_bank_0 = value,
            0xC000..=0xDFFF => self.chr_bank_1 = value,
            _ => {
                self.selected_prg_bank = value & 0x0F;
                self.prg_ram_disabled = value & 0x10 != 0;
            }
        }
        self.reset_shift();
    }

    fn push_shift_bit(&mut self, value: u8) {
        let incoming = value & 1;
        self.shift_register = (self.shift_register >> 1) | (incoming << 4);
        self.shift_count = self.shift_count.saturating_add(1);
    }

    /// Whether CHR bit 4 drives PRG A18 (512 KiB SUROM/SXROM boards).
    fn has_outer_prg_bank(&self) -> bool {
        self.prg_bank_count > PRG_INNER_BANKS
    }

    /// The 16 KiB bank mapped at `$8000` (`low`) or `$C000`.
    fn prg_bank_for(&self, low: bool) -> usize {
        let inner_count = self.prg_bank_count.min(PRG_INNER_BANKS);
        let outer = if self.has_outer_prg_bank() {
            usize::from((self.chr_bank_0 >> 4) & 1) * PRG_INNER_BANKS
        } else {
            0
        };
        let prg_mode = (self.control >> 2) & 0b11;
        let selected = usize::from(self.selected_prg_bank);
        let inner = match prg_mode {
            0 | 1 => (selected & !1) + usize::from(!low),
            2 => {
                if low {
                    0
                } else {
                    selected
                }
            }
            _ => {
                if low {
                    selected
                } else {
                    inner_count - 1
                }
            }
        };
        (outer + inner % inner_count) % self.prg_bank_count
    }

    fn read_bank(&self, bank: usize, addr: u16) -> u8 {
        let within_bank = (addr as usize) & 0x3FFF;
        self.prg_rom[bank * PRG_BANK_BYTES + within_bank]
    }

    /// 4 KiB CHR banks mapped at PPU `$0000` and `$1000`.
    fn chr_banks(&self) -> [usize; 2] {
        let count = self.chr_data.len() / CHR_BANK_4K;
        let (lo, hi) = if self.control & 0x10 == 0 {
            let even = self.chr_bank_0 & 0x1E;
            (even, even | 1)
        } else {
            (self.chr_bank_0, self.chr_bank_1)
        };
        [usize::from(lo) % count, usize::from(hi) % count]
    }

    /// Fills `out` with the currently mapped 8 KiB CHR window.
    pub fn fill_chr_window(&self, out: &mut [u8; CHR_WINDOW_BYTES]) {
        for (half, bank) in self.chr_banks().into_iter().enumerate() {
            let src = bank * CHR_BANK_4K;
            out[half * CHR_BANK_4K..(half + 1) * CHR_BANK_4K]
                .copy_from_slice(&self.chr_data[src..src + CHR_BANK_4K]);
        }
    }

    /// Returns `true` when mapped CHR is CHR-RAM.
    #[must_use]
    pub fn chr_writable(&self) -> bool {
        self.chr_writable
    }

    /// Copies the PPU's (possibly written) CHR-RAM window back into the
    /// banks it maps, before a register write remaps them.
    pub fn sync_chr_ram_from_ppu_window(&mut self, window: &[u8; CHR_WINDOW_BYTES]) {
        if !self.chr_writable {
            return;
        }
        for (half, bank) in self.chr_banks().into_iter().enumerate() {
            let dst = bank * CHR_BANK_4K;
            self.chr_data[dst..dst + CHR_BANK_4K]
                .copy_from_slice(&window[half * CHR_BANK_4K..(half + 1) * CHR_BANK_4K]);
        }
    }

    /// Nametable mirroring selected by control bits 0-1.
    #[must_use]
    pub fn mirroring(&self) -> NametableMirroring {
        match self.control & 0b11 {
            0 => NametableMirroring::OneScreenLower,
            1 => NametableMirroring::OneScreenUpper,
            2 => NametableMirroring::Vertical,
            _ => NametableMirroring::Horizontal,
        }
    }

    /// Whether `$6000-$7FFF` currently reaches the work RAM chip.
    fn prg_ram_enabled(&self) -> bool {
        let snrom_disabled = self.chr_writable
            && !self.has_outer_prg_bank()
            && self.prg_ram.len() <= PRG_RAM_BANK_BYTES
            && self.chr_bank_0 & 0x10 != 0;
        !self.prg_ram.is_empty() && !self.prg_ram_disabled && !snrom_disabled
    }

    /// Byte offset of the 8 KiB work RAM bank mapped at `$6000`.
    fn prg_ram_bank_offset(&self) -> usize {
        let banks = self.prg_ram.len() / PRG_RAM_BANK_BYTES;
        let bank = match banks {
            0 | 1 => 0,
            2 => usize::from((self.chr_bank_0 >> 3) & 1),
            _ => usize::from((self.chr_bank_0 >> 2) & 3),
        };
        // Verified in nes-proof/src/mapper_mmc1_banking.rs: in bounds.
        (bank % banks.max(1)) * PRG_RAM_BANK_BYTES
    }

    /// The `$6000-$7FFF` window, or `None` when the board has no work RAM.
    #[must_use]
    pub fn prg_ram_window(&self) -> Option<&[u8]> {
        if self.prg_ram.is_empty() {
            return None;
        }
        if !self.prg_ram_enabled() {
            return Some(&super::PRG_RAM_OPEN_BUS);
        }
        let start = self.prg_ram_bank_offset();
        self.prg_ram.get(start..start + PRG_RAM_BANK_BYTES)
    }

    /// Reads work RAM for the CPU bus; `None` outside `$6000-$7FFF` or when
    /// the board has no work RAM.
    #[must_use]
    pub fn read_prg_ram(&self, addr: u16) -> Option<u8> {
        if !(PRG_RAM_BASE..=PRG_RAM_END).contains(&addr) || self.prg_ram.is_empty() {
            return None;
        }
        Some(if self.prg_ram_enabled() {
            self.prg_ram[self.prg_ram_bank_offset() + usize::from(addr - PRG_RAM_BASE)]
        } else {
            0xFF
        })
    }

    /// Writes work RAM from the CPU bus; ignored while disabled.
    pub fn write_prg_ram(&mut self, addr: u16, value: u8) {
        if (PRG_RAM_BASE..=PRG_RAM_END).contains(&addr) && self.prg_ram_enabled() {
            let offset = self.prg_ram_bank_offset() + usize::from(addr - PRG_RAM_BASE);
            self.prg_ram[offset] = value;
        }
    }
}

impl Mapper for Mmc1 {
    fn read_prg(&self, addr: u16) -> u8 {
        self.read_bank(self.prg_bank_for(addr < 0xC000), addr)
    }

    fn prg_slot(&self, slot: usize) -> Option<&[u8]> {
        super::banked_slot(
            &self.prg_rom,
            self.prg_bank_for(slot < 2),
            PRG_BANK_BYTES,
            slot,
        )
    }

    fn write_prg(&mut self, addr: u16, value: u8) {
        if addr < 0x8000 {
            return;
        }
        if value & 0x80 != 0 {
            self.reset_shift();
            self.control |= Self::CONTROL_RESET;
            return;
        }

        self.push_shift_bit(value);
        if self.shift_count >= 5 {
            self.commit_shift_register(addr);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mmc1_reset_shift_clears_count_and_sets_bit4() {
        let mut m = Mmc1::new(16, 8);
        m.write_prg(0x8000, 0x01); // shift bit
        assert!(!m.shift_is_reset());
        m.write_prg(0x8000, 0x80); // reset
        assert!(m.shift_is_reset());
    }

    #[test]
    fn mmc1_shift_register_accumulates_bits_and_commits_on_fifth_write() {
        let mut m = Mmc1::new(16, 8);
        m.write_prg(0x8000, 0x01); // 1
        m.write_prg(0x8000, 0x00); // 0
        m.write_prg(0x8000, 0x01); // 1
        m.write_prg(0x8000, 0x00); // 0
        m.write_prg(0x8000, 0x01); // 1, now commit to 0x8000 (control)
        // Shift bits enter at MSB (bit 4) and shift right.
        // Sequence: 1, 0, 1, 0, 1 -> 10101 binary -> 0x15
        assert_eq!(m.control, 0x15);
        assert!(m.shift_is_reset());
    }

    #[test]
    fn mmc1_commit_to_prg_bank_updates_selected_bank() {
        let mut m = Mmc1::new(16, 8);
        // We will commit a value to E000-FFFF. Let's write binary 01010 (0x0A)
        m.write_prg(0xE000, 0x00);
        m.write_prg(0xE000, 0x01);
        m.write_prg(0xE000, 0x00);
        m.write_prg(0xE000, 0x01);
        m.write_prg(0xE000, 0x00);
        // LSB is written first.
        // bit0=0, bit1=1, bit2=0, bit3=1, bit4=0 -> 0x0A
        assert_eq!(m.selected_prg_bank(), 0x0A);
    }

    #[test]
    fn mmc1_prg_mode_0_and_1_switch_32kb_banks() {
        let mut m = Mmc1::new(4, 8); // 4 PRG banks (64KB total)
        // Set first byte of bank 0
        m.prg_rom[0] = 0x11;
        // Set first byte of bank 1 (0x4000)
        m.prg_rom[0x4000] = 0x22;
        // Set first byte of bank 2 (0x8000)
        m.prg_rom[0x8000] = 0x33;
        // Set first byte of bank 3 (0xC000)
        m.prg_rom[0xC000] = 0x44;

        // Write control register (0x8000) to set PRG mode 0 (bits 2,3 = 0)
        m.write_prg(0x8000, 0x00);
        m.write_prg(0x8000, 0x00);
        m.write_prg(0x8000, 0x00);
        m.write_prg(0x8000, 0x00);
        m.write_prg(0x8000, 0x00);

        // Select bank 2 (0xE000-FFFF register)
        m.write_prg(0xE000, 0x00);
        m.write_prg(0xE000, 0x01); // bit 1 = 1
        m.write_prg(0xE000, 0x00);
        m.write_prg(0xE000, 0x00);
        m.write_prg(0xE000, 0x00); // 00010 binary -> 2

        // Mode 0/1 uses even/odd banks. It ignores the lowest bit of the selected bank.
        // Selected = 2 -> 0x8000 uses bank 2, 0xC000 uses bank 3
        assert_eq!(m.read_prg(0x8000), 0x33);
        assert_eq!(m.read_prg(0xC000), 0x44);

        // Select bank 3 (0xE000-FFFF register)
        m.write_prg(0xE000, 0x01); // bit 0 = 1
        m.write_prg(0xE000, 0x01); // bit 1 = 1
        m.write_prg(0xE000, 0x00);
        m.write_prg(0xE000, 0x00);
        m.write_prg(0xE000, 0x00); // 00011 binary -> 3

        // Mode 0/1 ignores lowest bit, so 3 -> banks 2 and 3
        assert_eq!(m.read_prg(0x8000), 0x33);
        assert_eq!(m.read_prg(0xC000), 0x44);

        // Write control register to set PRG mode 1 (bits 2,3 = 0,1)
        m.write_prg(0x8000, 0x00);
        m.write_prg(0x8000, 0x00);
        m.write_prg(0x8000, 0x01);
        m.write_prg(0x8000, 0x00);
        m.write_prg(0x8000, 0x00);

        assert_eq!(m.read_prg(0x8000), 0x33);
        assert_eq!(m.read_prg(0xC000), 0x44);
    }

    #[test]
    fn mmc1_prg_mode_2_fixes_first_bank_and_switches_second() {
        let mut m = Mmc1::new(4, 8); // 4 PRG banks (64KB total)
        m.prg_rom[0] = 0x11; // Bank 0
        m.prg_rom[0x4000] = 0x22; // Bank 1
        m.prg_rom[0x8000] = 0x33; // Bank 2
        m.prg_rom[0xC000] = 0x44; // Bank 3

        // Write control register to set PRG mode 2 (bits 2,3 = 1,0)
        m.write_prg(0x8000, 0x00);
        m.write_prg(0x8000, 0x00);
        m.write_prg(0x8000, 0x00);
        m.write_prg(0x8000, 0x01);
        m.write_prg(0x8000, 0x00);

        // Select bank 2
        m.write_prg(0xE000, 0x00);
        m.write_prg(0xE000, 0x01);
        m.write_prg(0xE000, 0x00);
        m.write_prg(0xE000, 0x00);
        m.write_prg(0xE000, 0x00); // 00010 -> 2

        // Mode 2 fixes 0x8000 at bank 0, switches 0xC000
        assert_eq!(m.read_prg(0x8000), 0x11);
        assert_eq!(m.read_prg(0xC000), 0x33);

        // Select bank 3
        m.write_prg(0xE000, 0x01);
        m.write_prg(0xE000, 0x01);
        m.write_prg(0xE000, 0x00);
        m.write_prg(0xE000, 0x00);
        m.write_prg(0xE000, 0x00); // 00011 -> 3

        assert_eq!(m.read_prg(0x8000), 0x11);
        assert_eq!(m.read_prg(0xC000), 0x44);
    }

    #[test]
    fn mmc1_prg_mode_3_switches_first_bank_and_fixes_last() {
        let mut m = Mmc1::new(4, 8); // 4 PRG banks (64KB total)
        m.prg_rom[0] = 0x11; // Bank 0
        m.prg_rom[0x4000] = 0x22; // Bank 1
        m.prg_rom[0x8000] = 0x33; // Bank 2
        m.prg_rom[0xC000] = 0x44; // Bank 3

        // Write control register to set PRG mode 3 (bits 2,3 = 1,1)
        m.write_prg(0x8000, 0x00);
        m.write_prg(0x8000, 0x00);
        m.write_prg(0x8000, 0x01);
        m.write_prg(0x8000, 0x01);
        m.write_prg(0x8000, 0x00);

        // Select bank 1
        m.write_prg(0xE000, 0x01);
        m.write_prg(0xE000, 0x00);
        m.write_prg(0xE000, 0x00);
        m.write_prg(0xE000, 0x00);
        m.write_prg(0xE000, 0x00); // 00001 -> 1

        // Mode 3 switches 0x8000, fixes 0xC000 at last bank (bank 3)
        assert_eq!(m.read_prg(0x8000), 0x22);
        assert_eq!(m.read_prg(0xC000), 0x44);

        // Select bank 2
        m.write_prg(0xE000, 0x00);
        m.write_prg(0xE000, 0x01);
        m.write_prg(0xE000, 0x00);
        m.write_prg(0xE000, 0x00);
        m.write_prg(0xE000, 0x00); // 00010 -> 2

        assert_eq!(m.read_prg(0x8000), 0x33);
        assert_eq!(m.read_prg(0xC000), 0x44);
    }

    #[test]
    fn mmc1_commit_to_unhandled_range_does_not_panic() {
        let mut m = Mmc1::new(16, 8);
        // Address 0xA000 is CHR bank 0, unhandled in our current simplified mmc1
        m.write_prg(0xA000, 0x01);
        m.write_prg(0xA000, 0x01);
        m.write_prg(0xA000, 0x01);
        m.write_prg(0xA000, 0x01);
        m.write_prg(0xA000, 0x01);
        assert!(m.shift_is_reset());

        // Address 0xC000 is CHR bank 1, unhandled in our current simplified mmc1
        m.write_prg(0xC000, 0x01);
        m.write_prg(0xC000, 0x01);
        m.write_prg(0xC000, 0x01);
        m.write_prg(0xC000, 0x01);
        m.write_prg(0xC000, 0x01);
        assert!(m.shift_is_reset());
    }

    #[test]
    fn mmc1_from_prg_rom_initializes_correctly() {
        let prg_rom = vec![0_u8; 16 * 1024]; // 1 bank
        let m = Mmc1::from_prg_rom(prg_rom, 8);
        assert_eq!(m.prg_bank_count, 1);
        assert_eq!(m._chr_bank_count, 8);
        assert!(m.shift_is_reset());
        assert_eq!(m.control, Mmc1::CONTROL_RESET);
        assert_eq!(m.selected_prg_bank, 0);

        // Test with empty ROM, should default to 1
        let m2 = Mmc1::from_prg_rom(vec![], 0);
        assert_eq!(m2.prg_bank_count, 1);
        assert_eq!(m2._chr_bank_count, 1);
        assert_eq!(m2.prg_rom.len(), 16 * 1024);
        assert_eq!(m2.read_prg(0x8000), 0);
    }

    #[test]
    fn mmc1_write_prg_with_bit7_set_resets_shift_and_updates_control() {
        let mut m = Mmc1::new(16, 8);
        // Push a bit to take shift register out of reset state
        m.write_prg(0x8000, 0x01);
        assert!(!m.shift_is_reset());
        assert_eq!(m.shift_count, 1);

        // Write value with bit 7 set
        m.write_prg(0x8000, 0x80);
        assert!(m.shift_is_reset());
        assert_eq!(m.shift_count, 0);
        assert_eq!(m.control & Mmc1::CONTROL_RESET, Mmc1::CONTROL_RESET);
    }

    #[test]
    fn mmc1_from_prg_rom_pads_partial_bank_and_reads_without_panic() {
        let mut prg_rom = vec![0_u8; 123];
        prg_rom[0] = 0xAB;
        let m = Mmc1::from_prg_rom(prg_rom, 1);
        assert_eq!(m.prg_bank_count, 1);
        assert_eq!(m.prg_rom.len(), 16 * 1024);
        assert_eq!(m.read_prg(0x8000), 0xAB);
        assert_eq!(m.read_prg(0xBFFF), 0x00);
    }

    #[test]
    fn mmc1_from_prg_rom_preserves_large_bank_count_without_u8_wrap() {
        let bank_bytes = 16 * 1024;
        let bank_count = 257_usize;
        let mut prg_rom = vec![0_u8; bank_count * bank_bytes];
        prg_rom[0] = 0x11;
        prg_rom[bank_bytes * 15] = 0xEE;

        let m = Mmc1::from_prg_rom(prg_rom, 1);
        assert_eq!(m.prg_bank_count, bank_count);
        assert_eq!(m.read_prg(0x8000), 0x11);
        // MMC1 reaches 16 banks per 256 KiB half; the fixed bank is the last
        // one of the selected half, not the last bank of an oversized ROM.
        assert_eq!(m.read_prg(0xC000), 0xEE);
    }

    #[test]
    fn state_and_restore_state_round_trip() {
        let mut m = Mmc1::new(16, 8);
        m.write_prg(0x8000, 0x01);
        let s = m.state();
        assert_eq!(s.shift_count, 1);
        assert!(!m.shift_is_reset());

        m.write_prg(0x8000, 0x01);
        m.write_prg(0x8000, 0x01);
        assert_eq!(m.shift_count, 3);

        m.restore_state(s);
        assert_eq!(m.shift_count, 1);
        assert!(!m.shift_is_reset());
    }

    #[test]
    fn mmc1_shift_is_reset_handles_partial_reset() {
        let mut m = Mmc1::new(16, 8);
        // Both conditions met
        assert!(m.shift_is_reset());

        // One condition met
        m.shift_count = 1;
        assert!(!m.shift_is_reset());

        // Other condition met
        m.shift_count = 0;
        m.shift_register = 0x00;
        assert!(!m.shift_is_reset());

        // Neither condition met
        m.shift_count = 1;
        m.shift_register = 0x00;
        assert!(!m.shift_is_reset());
    }

    #[test]
    fn mmc1_write_prg_with_bit7_set_preserves_other_control_bits() {
        let mut m = Mmc1::new(16, 8);
        m.control = 0x03; // set lower bits
        m.write_prg(0x8000, 0x80); // bit 7 set -> resets shift and sets bit 2,3

        // Before ORing: 0x03. OR with 0x0C (CONTROL_RESET). Expected: 0x0F
        assert_eq!(m.control, 0x0F);
    }

    /// Writes a 5-bit value to an MMC1 register through the serial port.
    fn write_reg(m: &mut Mmc1, addr: u16, value: u8) {
        for bit in 0..5 {
            m.write_prg(addr, (value >> bit) & 1);
        }
    }

    fn chr_rom_with_tags(banks_4k: usize) -> Vec<u8> {
        let mut chr = vec![0_u8; banks_4k * CHR_BANK_4K];
        for bank in 0..banks_4k {
            chr[bank * CHR_BANK_4K] = bank as u8;
        }
        chr
    }

    #[test]
    fn chr_8k_mode_ignores_low_bit_and_4k_mode_uses_both_registers() {
        let mut m = Mmc1::from_prg_chr(vec![0; 128 * 1024], chr_rom_with_tags(32), 0, 0);
        let mut window = [0_u8; CHR_WINDOW_BYTES];
        write_reg(&mut m, 0x8000, 0x0C); // 8 KiB CHR mode
        write_reg(&mut m, 0xA000, 5);
        m.fill_chr_window(&mut window);
        assert_eq!((window[0], window[CHR_BANK_4K]), (4, 5));

        write_reg(&mut m, 0x8000, 0x1C); // 4 KiB CHR mode
        write_reg(&mut m, 0xC000, 9);
        m.fill_chr_window(&mut window);
        assert_eq!((window[0], window[CHR_BANK_4K]), (5, 9));
        assert!(!m.chr_writable());
    }

    #[test]
    fn chr_ram_writes_survive_bank_switches() {
        let mut m = Mmc1::from_prg_chr(vec![0; 128 * 1024], Vec::new(), 8 * 1024, 0);
        let mut window = [0_u8; CHR_WINDOW_BYTES];
        window[0x1234] = 0xAB;
        m.sync_chr_ram_from_ppu_window(&window);
        write_reg(&mut m, 0x8000, 0x1C);
        write_reg(&mut m, 0xA000, 1); // swap the two 4 KiB halves
        write_reg(&mut m, 0xC000, 0);
        let mut out = [0_u8; CHR_WINDOW_BYTES];
        m.fill_chr_window(&mut out);
        assert_eq!(out[0x0234], 0xAB);
    }

    #[test]
    fn control_selects_all_four_mirroring_modes() {
        let mut m = Mmc1::new(8, 1);
        for (value, mirroring) in [
            (0, NametableMirroring::OneScreenLower),
            (1, NametableMirroring::OneScreenUpper),
            (2, NametableMirroring::Vertical),
            (3, NametableMirroring::Horizontal),
        ] {
            write_reg(&mut m, 0x8000, 0x0C | value);
            assert_eq!(m.mirroring(), mirroring);
        }
    }

    #[test]
    fn prg_bank_bit4_disables_work_ram() {
        let mut m = Mmc1::from_prg_chr(vec![0; 128 * 1024], chr_rom_with_tags(32), 0, 8 * 1024);
        m.write_prg_ram(0x6000, 0x42);
        write_reg(&mut m, 0xE000, 0x10);
        assert_eq!(m.read_prg_ram(0x6000), Some(0xFF));
        m.write_prg_ram(0x6000, 0x99);
        write_reg(&mut m, 0xE000, 0x00);
        assert_eq!(m.read_prg_ram(0x6000), Some(0x42));
    }

    #[test]
    fn snrom_chr_bit4_disables_work_ram_only_on_chr_ram_boards() {
        let mut snrom = Mmc1::from_prg_chr(vec![0; 128 * 1024], Vec::new(), 8 * 1024, 8 * 1024);
        snrom.write_prg_ram(0x6000, 0x42);
        write_reg(&mut snrom, 0xA000, 0x10);
        assert_eq!(snrom.read_prg_ram(0x6000), Some(0xFF));

        let mut skrom = Mmc1::from_prg_chr(vec![0; 128 * 1024], chr_rom_with_tags(32), 0, 8 * 1024);
        skrom.write_prg_ram(0x6000, 0x42);
        write_reg(&mut skrom, 0xA000, 0x10);
        assert_eq!(skrom.read_prg_ram(0x6000), Some(0x42));
    }

    #[test]
    fn sxrom_chr_bits_select_work_ram_bank_and_prg_half() {
        let mut prg = vec![0_u8; 512 * 1024];
        prg[16 * PRG_BANK_BYTES] = 0x55; // first bank of the upper 256 KiB
        prg[31 * PRG_BANK_BYTES] = 0x66; // its last bank
        let mut m = Mmc1::from_prg_chr(prg, Vec::new(), 8 * 1024, 32 * 1024);
        m.write_prg_ram(0x6000, 1);
        write_reg(&mut m, 0xA000, 0x0C); // WRAM bank 3
        m.write_prg_ram(0x6000, 4);
        assert_eq!(m.read_prg_ram(0x6000), Some(4));
        write_reg(&mut m, 0xA000, 0x00);
        assert_eq!(m.read_prg_ram(0x6000), Some(1));

        write_reg(&mut m, 0xA000, 0x10); // PRG A18
        write_reg(&mut m, 0xE000, 0);
        assert_eq!(m.read_prg(0x8000), 0x55);
        assert_eq!(m.read_prg(0xC000), 0x66);
    }

    #[test]
    fn board_without_work_ram_answers_none() {
        let m = Mmc1::from_prg_chr(vec![0; 128 * 1024], chr_rom_with_tags(32), 0, 0);
        assert_eq!(m.read_prg_ram(0x6000), None);
        assert!(m.prg_ram_window().is_none());
    }
}
