use alloc::{vec, vec::Vec};

use crate::rom::NametableMirroring;
use serde::{Deserialize, Serialize};

use super::Mapper;

const PRG_BANK_8K: usize = 8 * 1024;
const CHR_BANK_1K: usize = 1024;
const CHR_WINDOW_BYTES: usize = 8 * 1024;
/// 8KB of cartridge PRG-RAM (WRAM) mapped at CPU `$6000..=$7FFF`.
const PRG_RAM_BYTES: usize = 8 * 1024;
const PRG_RAM_BASE: u16 = 0x6000;
const PRG_RAM_END: u16 = 0x7FFF;
const PPUCTRL_SPRITE_TABLE_ADDR: u8 = 0x08;
const PPUCTRL_BG_TABLE_ADDR: u8 = 0x10;
const PPUCTRL_SPRITE_SIZE_8X16: u8 = 0x20;

/// $A001 bit 7: PRG-RAM chip enable (1 = enabled).
const PRG_RAM_CHIP_ENABLE: u8 = 0x80;
/// $A001 bit 6: PRG-RAM write protect (1 = writes denied).
const PRG_RAM_WRITE_PROTECT: u8 = 0x40;

/// Number of PPU dots the PPU A12 line must remain continuously low before a
/// rising edge is allowed to clock the MMC3 scanline counter.
///
/// Real hardware filters A12 with an RC network that suppresses edges arriving
/// sooner than ~3 M2 (CPU) cycles after A12 last went low. Three CPU cycles is
/// ~8-10 PPU dots; nesdev documents values in that range. We use 10 (the high
/// end of the documented range). This suppresses two classes of spurious edge:
///
/// 1. The ~40 short nametable→pattern edges each scanline (only ~4 low dots),
///    which occur whenever the background uses the upper pattern table.
/// 2. The marginal ~9-dot low window in horizontal blank (dummy nametable
///    fetches + the idle dot), which would otherwise add a second, mistimed
///    clock in configurations where the background uses `$1000`.
///
/// while still catching the single genuine edge per scanline (preceded by a
/// long low window of 60+ dots) in every standard rendering configuration.
const A12_FILTER_DOTS: u16 = 10;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
/// Mapper 4 (MMC3): banked PRG/CHR with scanline IRQ support.
pub struct Mmc3 {
    prg_bank_count_8k: u8,
    prg_rom: Vec<u8>,
    chr_bank_count_1k: u16,
    chr_data: Vec<u8>,
    chr_writable: bool,
    bank_select: u8,
    bank_registers: [u8; 8],
    mirroring: NametableMirroring,
    irq_latch: u8,
    irq_counter: u8,
    irq_reload: bool,
    irq_enabled: bool,
    irq_pending: bool,
    /// 8KB cartridge PRG-RAM at `$6000..=$7FFF`.
    prg_ram: Vec<u8>,
    /// $A001 bit 7 — PRG-RAM chip enable.
    prg_ram_enabled: bool,
    /// $A001 bit 6 — PRG-RAM write protect.
    prg_ram_write_protect: bool,
    /// Previous PPU A12 level, for rising-edge detection. Transient PPU-timing
    /// state; deliberately excluded from the save-state snapshot.
    prev_a12: bool,
    /// Number of consecutive PPU dots A12 has been low. Transient; not snapshotted.
    a12_low_dots: u16,
    /// A12 of the address the PPU left on its bus outside rendering fetches
    /// (the VRAM address `v` after a `$2006`/`$2007` access; low after a
    /// rendering line, which ends on nametable fetches). Transient.
    #[serde(default)]
    idle_a12: bool,
    /// MMC3A-style IRQ (NES 2.0 submapper 4): reloading a counter that was
    /// already zero raises no IRQ unless `$C001` requested the reload.
    #[serde(default)]
    alt_irq: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Mmc3State {
    pub bank_select: u8,
    pub bank_registers: [u8; 8],
    pub mirroring: NametableMirroring,
    pub irq_latch: u8,
    pub irq_counter: u8,
    pub irq_reload: bool,
    pub irq_enabled: bool,
    pub irq_pending: bool,
    pub prg_ram: Vec<u8>,
    pub prg_ram_enabled: bool,
    pub prg_ram_write_protect: bool,
}

impl Mmc3 {
    /// Creates a synthetic MMC3 mapper for tests.
    ///
    /// PRG banks are 8KB each and CHR banks are 1KB each. Every bank is filled
    /// with its bank index to make mapping assertions straightforward.
    #[must_use]
    pub fn new(prg_bank_count_8k: u8, chr_bank_count_1k: u16) -> Self {
        let prg_banks = prg_bank_count_8k.max(4);
        let chr_banks = chr_bank_count_1k.max(8);

        let mut prg_rom = vec![0_u8; prg_banks as usize * PRG_BANK_8K];
        for bank in 0..usize::from(prg_banks) {
            let start = bank * PRG_BANK_8K;
            let end = start + PRG_BANK_8K;
            prg_rom[start..end].fill(bank as u8);
        }

        let mut chr_data = vec![0_u8; chr_banks as usize * CHR_BANK_1K];
        for bank in 0..usize::from(chr_banks) {
            let start = bank * CHR_BANK_1K;
            let end = start + CHR_BANK_1K;
            chr_data[start..end].fill(bank as u8);
        }

        Self {
            prg_bank_count_8k: prg_banks,
            prg_rom,
            chr_bank_count_1k: chr_banks,
            chr_data,
            chr_writable: false,
            bank_select: 0,
            bank_registers: [0, 2, 4, 5, 0, 0, 0, 1],
            mirroring: NametableMirroring::Horizontal,
            irq_latch: 0,
            irq_counter: 0,
            irq_reload: false,
            irq_enabled: false,
            irq_pending: false,
            prg_ram: vec![0_u8; PRG_RAM_BYTES],
            prg_ram_enabled: true,
            prg_ram_write_protect: false,
            prev_a12: false,
            a12_low_dots: 0,
            idle_a12: false,
            alt_irq: false,
        }
    }

    /// Builds MMC3 from raw ROM metadata.
    #[must_use]
    pub fn from_prg_chr(prg_rom: Vec<u8>, chr_rom: Vec<u8>, mirroring: NametableMirroring) -> Self {
        Self::with_chr_ram_bytes(prg_rom, chr_rom, mirroring, CHR_WINDOW_BYTES)
    }

    /// Like [`Self::from_prg_chr`], with `chr_ram_bytes` of CHR-RAM (at
    /// least 8 KiB) when `chr_rom` is empty, e.g. 32 KiB on TGROM boards.
    #[must_use]
    pub fn with_chr_ram_bytes(
        mut prg_rom: Vec<u8>,
        chr_rom: Vec<u8>,
        mirroring: NametableMirroring,
        chr_ram_bytes: usize,
    ) -> Self {
        let min_prg_bytes = 4 * PRG_BANK_8K;
        if prg_rom.len() < min_prg_bytes {
            prg_rom.resize(min_prg_bytes, 0);
        }
        let prg_remainder = prg_rom.len() % PRG_BANK_8K;
        if prg_remainder != 0 {
            prg_rom.resize(prg_rom.len() + (PRG_BANK_8K - prg_remainder), 0);
        }
        let prg_bank_count_8k = (prg_rom.len() / PRG_BANK_8K) as u8;

        let (mut chr_data, chr_writable) = if chr_rom.is_empty() {
            (vec![0_u8; chr_ram_bytes.max(CHR_WINDOW_BYTES)], true)
        } else {
            (chr_rom, false)
        };
        if chr_data.len() < CHR_WINDOW_BYTES {
            chr_data.resize(CHR_WINDOW_BYTES, 0);
        }
        let chr_remainder = chr_data.len() % CHR_BANK_1K;
        if chr_remainder != 0 {
            chr_data.resize(chr_data.len() + (CHR_BANK_1K - chr_remainder), 0);
        }
        let chr_bank_count_1k = (chr_data.len() / CHR_BANK_1K) as u16;

        Self {
            prg_bank_count_8k,
            prg_rom,
            chr_bank_count_1k,
            chr_data,
            chr_writable,
            bank_select: 0,
            bank_registers: [0, 2, 4, 5, 0, 0, 0, 1],
            mirroring,
            irq_latch: 0,
            irq_counter: 0,
            irq_reload: false,
            irq_enabled: false,
            irq_pending: false,
            prg_ram: vec![0_u8; PRG_RAM_BYTES],
            prg_ram_enabled: true,
            prg_ram_write_protect: false,
            prev_a12: false,
            a12_low_dots: 0,
            idle_a12: false,
            alt_irq: false,
        }
    }

    #[must_use]
    fn prg_mode(&self) -> bool {
        self.bank_select & 0x40 != 0
    }

    #[must_use]
    fn chr_inversion(&self) -> bool {
        self.bank_select & 0x80 != 0
    }

    #[must_use]
    fn last_prg_bank(&self) -> u8 {
        self.prg_bank_count_8k - 1
    }

    #[must_use]
    fn second_last_prg_bank(&self) -> u8 {
        self.last_prg_bank().saturating_sub(1)
    }

    #[must_use]
    fn normalize_prg_bank(&self, raw: u8) -> u8 {
        raw % self.prg_bank_count_8k
    }

    #[must_use]
    fn read_prg_bank(&self, bank: u8, addr: u16) -> u8 {
        let within = (usize::from(addr) - 0x8000) & 0x1FFF;
        let offset = usize::from(bank) * PRG_BANK_8K + within;
        self.prg_rom[offset]
    }

    #[must_use]
    fn prg_bank_for_slot(&self, slot: usize) -> u8 {
        // PRG bank registers are already masked to 6 bits when written ($8001),
        // so no second `& 0x3F` is needed here.
        let reg6 = self.normalize_prg_bank(self.bank_registers[6]);
        let reg7 = self.normalize_prg_bank(self.bank_registers[7]);
        let fixed_hi = self.second_last_prg_bank();
        let fixed_last = self.last_prg_bank();

        if self.prg_mode() {
            match slot {
                0 => fixed_hi,
                1 => reg7,
                2 => reg6,
                _ => fixed_last,
            }
        } else {
            match slot {
                0 => reg6,
                1 => reg7,
                2 => fixed_hi,
                _ => fixed_last,
            }
        }
    }

    #[must_use]
    fn normalize_chr_bank(&self, raw: u8) -> u16 {
        let count = self.chr_bank_count_1k.max(1);
        u16::from(raw) % count
    }

    fn copy_chr_1k_bank(&self, bank: u8, dst_offset: usize, dst: &mut [u8; CHR_WINDOW_BYTES]) {
        let index = usize::from(self.normalize_chr_bank(bank)) * CHR_BANK_1K;
        let end = index + CHR_BANK_1K;
        dst[dst_offset..dst_offset + CHR_BANK_1K].copy_from_slice(&self.chr_data[index..end]);
    }

    fn copy_chr_2k_bank(&self, bank: u8, dst_offset: usize, dst: &mut [u8; CHR_WINDOW_BYTES]) {
        let even = bank & !1;
        self.copy_chr_1k_bank(even, dst_offset, dst);
        self.copy_chr_1k_bank(even.wrapping_add(1), dst_offset + CHR_BANK_1K, dst);
    }

    fn queue_chr_1k_update(
        &self,
        bank: u8,
        src_offset: usize,
        window: &[u8; CHR_WINDOW_BYTES],
        planned_offsets: &mut [Option<usize>],
    ) {
        let bank_index = usize::from(self.normalize_chr_bank(bank));
        let dst_start = bank_index * CHR_BANK_1K;
        let dst_end = dst_start + CHR_BANK_1K;
        let src_slice = &window[src_offset..src_offset + CHR_BANK_1K];
        if src_slice != &self.chr_data[dst_start..dst_end] {
            planned_offsets[bank_index] = Some(src_offset);
        }
    }

    fn queue_chr_2k_update(
        &self,
        bank: u8,
        src_offset: usize,
        window: &[u8; CHR_WINDOW_BYTES],
        planned_offsets: &mut [Option<usize>],
    ) {
        let even = bank & !1;
        self.queue_chr_1k_update(even, src_offset, window, planned_offsets);
        self.queue_chr_1k_update(
            even.wrapping_add(1),
            src_offset + CHR_BANK_1K,
            window,
            planned_offsets,
        );
    }

    /// Fills `out` with the currently mapped 8KB CHR window.
    pub fn fill_chr_window(&self, out: &mut [u8; CHR_WINDOW_BYTES]) {
        if self.chr_inversion() {
            self.copy_chr_1k_bank(self.bank_registers[2], 0x0000, out);
            self.copy_chr_1k_bank(self.bank_registers[3], 0x0400, out);
            self.copy_chr_1k_bank(self.bank_registers[4], 0x0800, out);
            self.copy_chr_1k_bank(self.bank_registers[5], 0x0C00, out);
            self.copy_chr_2k_bank(self.bank_registers[0], 0x1000, out);
            self.copy_chr_2k_bank(self.bank_registers[1], 0x1800, out);
        } else {
            self.copy_chr_2k_bank(self.bank_registers[0], 0x0000, out);
            self.copy_chr_2k_bank(self.bank_registers[1], 0x0800, out);
            self.copy_chr_1k_bank(self.bank_registers[2], 0x1000, out);
            self.copy_chr_1k_bank(self.bank_registers[3], 0x1400, out);
            self.copy_chr_1k_bank(self.bank_registers[4], 0x1800, out);
            self.copy_chr_1k_bank(self.bank_registers[5], 0x1C00, out);
        }
    }

    /// Returns `true` when mapped CHR should be writable by the PPU.
    #[must_use]
    pub fn chr_writable(&self) -> bool {
        self.chr_writable
    }

    /// Synchronizes writable CHR-RAM from the currently visible PPU CHR window.
    pub fn sync_chr_ram_from_ppu_window(&mut self, window: &[u8; CHR_WINDOW_BYTES]) {
        if !self.chr_writable {
            return;
        }

        let mut planned_offsets = vec![None; usize::from(self.chr_bank_count_1k.max(1))];

        if self.chr_inversion() {
            self.queue_chr_1k_update(self.bank_registers[2], 0x0000, window, &mut planned_offsets);
            self.queue_chr_1k_update(self.bank_registers[3], 0x0400, window, &mut planned_offsets);
            self.queue_chr_1k_update(self.bank_registers[4], 0x0800, window, &mut planned_offsets);
            self.queue_chr_1k_update(self.bank_registers[5], 0x0C00, window, &mut planned_offsets);
            self.queue_chr_2k_update(self.bank_registers[0], 0x1000, window, &mut planned_offsets);
            self.queue_chr_2k_update(self.bank_registers[1], 0x1800, window, &mut planned_offsets);
        } else {
            self.queue_chr_2k_update(self.bank_registers[0], 0x0000, window, &mut planned_offsets);
            self.queue_chr_2k_update(self.bank_registers[1], 0x0800, window, &mut planned_offsets);
            self.queue_chr_1k_update(self.bank_registers[2], 0x1000, window, &mut planned_offsets);
            self.queue_chr_1k_update(self.bank_registers[3], 0x1400, window, &mut planned_offsets);
            self.queue_chr_1k_update(self.bank_registers[4], 0x1800, window, &mut planned_offsets);
            self.queue_chr_1k_update(self.bank_registers[5], 0x1C00, window, &mut planned_offsets);
        }

        for (bank_index, src_offset) in planned_offsets.into_iter().enumerate() {
            if let Some(src_offset) = src_offset {
                let dst_start = bank_index * CHR_BANK_1K;
                let dst_end = dst_start + CHR_BANK_1K;
                self.chr_data[dst_start..dst_end]
                    .copy_from_slice(&window[src_offset..src_offset + CHR_BANK_1K]);
            }
        }
    }

    /// Returns current nametable mirroring mode controlled by MMC3.
    #[must_use]
    pub fn mirroring(&self) -> NametableMirroring {
        self.mirroring
    }

    /// Returns pending mapper IRQ level.
    #[must_use]
    pub fn irq_pending(&self) -> bool {
        self.irq_pending
    }

    #[must_use]
    pub(crate) fn state(&self) -> Mmc3State {
        Mmc3State {
            bank_select: self.bank_select,
            bank_registers: self.bank_registers,
            mirroring: self.mirroring,
            irq_latch: self.irq_latch,
            irq_counter: self.irq_counter,
            irq_reload: self.irq_reload,
            irq_enabled: self.irq_enabled,
            irq_pending: self.irq_pending,
            prg_ram: self.prg_ram.clone(),
            prg_ram_enabled: self.prg_ram_enabled,
            prg_ram_write_protect: self.prg_ram_write_protect,
        }
    }

    pub(crate) fn restore_state(&mut self, state: Mmc3State) {
        self.bank_select = state.bank_select;
        self.bank_registers = state.bank_registers;
        self.mirroring = state.mirroring;
        self.irq_latch = state.irq_latch;
        self.irq_counter = state.irq_counter;
        self.irq_reload = state.irq_reload;
        self.irq_enabled = state.irq_enabled;
        self.irq_pending = state.irq_pending;
        if state.prg_ram.len() == self.prg_ram.len() {
            self.prg_ram.copy_from_slice(&state.prg_ram);
        } else {
            self.prg_ram = state.prg_ram;
            self.prg_ram.resize(PRG_RAM_BYTES, 0);
        }
        self.prg_ram_enabled = state.prg_ram_enabled;
        self.prg_ram_write_protect = state.prg_ram_write_protect;
    }

    /// Advances the scanline IRQ logic for a single PPU dot.
    ///
    /// This reconstructs the PPU A12 line (bit 12 of the PPU address bus) from
    /// the deterministic background/sprite fetch schedule and clocks the MMC3
    /// counter on filtered A12 rising edges, exactly like the hardware. It
    /// replaces the previous heuristic (one inferred clock per scanline at a
    /// PPUCTRL-derived dot), which mistimed or dropped IRQs — the bug that broke
    /// screen splits in games such as Tecmo Super Bowl.
    pub fn on_ppu_dot(&mut self, scanline: u16, dot: u16, rendering_enabled: bool, ppu_ctrl: u8) {
        let a12 = if Self::is_fetching(scanline, rendering_enabled) {
            self.idle_a12 = false;
            Self::a12_high(scanline, dot, rendering_enabled, ppu_ctrl)
        } else {
            self.idle_a12
        };
        self.observe_a12(a12);
    }

    /// Records the PPU address the CPU just put on the PPU bus through a
    /// `$2006` write or a `$2007` access (the post-increment `v`). Outside
    /// rendering fetches the bus keeps this address, so its A12 can clock the
    /// counter: blargg's `mmc3_test_2` clocks it exactly this way.
    pub fn set_ppu_bus_addr(&mut self, addr: u16) {
        self.idle_a12 = addr & 0x1000 != 0;
    }

    /// Whether the PPU drives its own fetch addresses on this line.
    const fn is_fetching(scanline: u16, rendering_enabled: bool) -> bool {
        rendering_enabled && (scanline < 240 || scanline == 261)
    }

    /// Feeds one dot's A12 level through the edge filter.
    fn observe_a12(&mut self, a12: bool) {
        if a12 {
            // Rising edge: only clock if A12 has been low long enough to clear
            // the hardware filter (this rejects the many short nametable→pattern
            // edges during normal rendering).
            if !self.prev_a12 && self.a12_low_dots >= A12_FILTER_DOTS {
                self.clock_irq_counter();
            }
            self.a12_low_dots = 0;
        } else {
            self.a12_low_dots = self.a12_low_dots.saturating_add(1);
        }

        self.prev_a12 = a12;
    }

    /// [`Self::on_ppu_dot`] for each of dots `first..=last` of one scanline,
    /// in order. Lines and frames where A12 stays low (rendering off, or
    /// post-render/vblank) only lengthen the low run, so they skip the
    /// per-dot A12 reconstruction.
    pub fn on_ppu_dot_span(
        &mut self,
        scanline: u16,
        first: u16,
        last: u16,
        rendering_enabled: bool,
        ppu_ctrl: u8,
    ) {
        if first > last {
            return;
        }
        if !Self::is_fetching(scanline, rendering_enabled) {
            if self.idle_a12 {
                // A12 held high: at most the first dot is a rising edge.
                self.observe_a12(true);
            } else {
                self.a12_low_run(last - first + 1);
            }
            return;
        }
        self.idle_a12 = false;
        // The fetch windows of `a12_high`: in a window that reads the low
        // pattern table (or no pattern table) A12 stays low for every dot,
        // so the run only lengthens; elsewhere step dot by dot.
        let bg_high = ppu_ctrl & PPUCTRL_BG_TABLE_ADDR != 0;
        let sprite_high = ppu_ctrl & (PPUCTRL_SPRITE_TABLE_ADDR | PPUCTRL_SPRITE_SIZE_8X16) != 0;
        let windows: [(u16, u16, bool); 5] = [
            (0, 0, false),
            (1, 256, bg_high),
            (257, 320, sprite_high),
            (321, 336, bg_high),
            (337, 340, false),
        ];
        for (start, end, may_be_high) in windows {
            let lo = first.max(start);
            let hi = last.min(end);
            if lo > hi {
                continue;
            }
            if may_be_high {
                for dot in lo..=hi {
                    self.on_ppu_dot(scanline, dot, rendering_enabled, ppu_ctrl);
                }
            } else {
                self.a12_low_run(hi - lo + 1);
            }
        }
    }

    /// `dots` calls of [`Self::on_ppu_dot`] that all see A12 low.
    fn a12_low_run(&mut self, dots: u16) {
        self.a12_low_dots = self.a12_low_dots.saturating_add(dots);
        self.prev_a12 = false;
    }

    /// Clocks the MMC3 scanline counter using the canonical MMC3B/C sequence.
    ///
    /// From the nesdev "MMC3" wiki (IRQ operation):
    /// > When the IRQ is clocked (filtered A12 0→1), if the counter is zero or a
    /// > reload is pending, it is reloaded with the latch value; otherwise it is
    /// > decremented. Then, if the counter is now zero and IRQs are enabled, an
    /// > IRQ is asserted.
    ///
    /// With this ordering a latch of `L` (after a `$C001` reload request) first
    /// reloads to `L`, then decrements on each following clock, so the IRQ fires
    /// on the `(L + 1)`-th clock.
    fn clock_irq_counter(&mut self) {
        // MMC3A ("alternate") only raises IRQ when the counter goes from
        // non-zero to zero or a `$C001` reload lands on zero.
        let alt_may_fire = self.irq_counter != 0 || self.irq_reload;
        if self.irq_counter == 0 || self.irq_reload {
            self.irq_counter = self.irq_latch;
            self.irq_reload = false;
        } else {
            self.irq_counter -= 1;
        }

        if self.irq_counter == 0 && self.irq_enabled && (!self.alt_irq || alt_may_fire) {
            self.irq_pending = true;
        }
    }

    /// Whether the IRQ flag could be set by the next one or two counter
    /// clocks. A12 rises at most once per scanline (341 dots) while
    /// rendering, and `$2006`/`$2007` clocks arrive through CPU writes the
    /// core handles separately, so one instruction sees at most one or two.
    ///
    /// Conservative (ignores the MMC3A restriction): `false` means the flag
    /// cannot rise before the CPU next writes a mapper register.
    #[must_use]
    pub fn irq_may_rise_soon(&self) -> bool {
        if !self.irq_enabled {
            return false;
        }
        let next = |counter: u8, reload: bool| {
            if counter == 0 || reload {
                self.irq_latch
            } else {
                counter - 1
            }
        };
        let first = next(self.irq_counter, self.irq_reload);
        first == 0 || next(first, false) == 0
    }

    /// How many of the next PPU dots leave [`Self::irq_pending`] unchanged
    /// while the CPU touches neither the mapper nor the PPU (ADR 0018).
    ///
    /// Counter clocks are at least `A12_FILTER_DOTS + 1` dots apart (the
    /// filter wants that many low dots, then a high one), so if the flag
    /// needs `m` clocks to rise, `m - 1` such gaps are safe.
    #[must_use]
    pub fn irq_quiet_dots(&self) -> u32 {
        if !self.irq_enabled || self.irq_pending {
            return u32::MAX;
        }
        // Clocks after the next one before the counter can read zero.
        let clocks_after_next = if self.irq_counter == 0 || self.irq_reload {
            self.irq_latch
        } else {
            self.irq_counter - 1
        };
        u32::from(clocks_after_next) * (u32::from(A12_FILTER_DOTS) + 1)
    }

    /// Selects MMC3A-style ("alternate") IRQ behavior; see `alt_irq`.
    pub fn set_alt_irq(&mut self, alt: bool) {
        self.alt_irq = alt;
    }

    /// Reconstructs the PPU A12 level (address bit 12) for a given PPU dot.
    ///
    /// A12 is high whenever the address on the PPU bus targets the upper pattern
    /// table (`$1000..=$1FFF`). During a rendering scanline (visible lines
    /// `0..=239` and the pre-render line `261`) with rendering enabled, the PPU
    /// walks a fixed fetch schedule:
    ///
    /// * dots `1..=256`   — background tile fetches in 8-dot groups
    ///   (NT, AT, pattern-low, pattern-high). The NT/AT fetches read `$2xxx`
    ///   (A12 = 0); the two pattern fetches use the background pattern table
    ///   selected by PPUCTRL bit 4.
    /// * dots `257..=320` — sprite pattern fetches (8 sprites × 8 dots). The two
    ///   garbage nametable fetches read `$2xxx` (A12 = 0); the two pattern
    ///   fetches use the sprite pattern table selected by PPUCTRL bit 3.
    /// * dots `321..=336` — the first two background tiles of the next line
    ///   (background pattern table again).
    /// * dots `0`, `337..=340` — idle / dummy nametable fetches (A12 = 0).
    ///
    /// 8x16 sprites approximation: in 8x16 mode each sprite selects its pattern
    /// table from tile bit 0, which is per-sprite OAM data not available here. We
    /// approximate the sprite fetch window as A12 = 1, which reproduces the
    /// standard single filtered rising edge for the common `BG = $0000` layout.
    ///
    /// When rendering is disabled the PPU address is driven by the static VRAM
    /// address `v`, which is not visible from this hook and produces no periodic
    /// A12 rises, so A12 is treated as low (no clocks). CHR reads of `$1xxx`
    /// during forced blanking are out of scope.
    #[must_use]
    fn a12_high(scanline: u16, dot: u16, rendering_enabled: bool, ppu_ctrl: u8) -> bool {
        if !rendering_enabled {
            return false;
        }
        let is_rendering_line = scanline < 240 || scanline == 261;
        if !is_rendering_line {
            return false;
        }

        let bg_uses_high = ppu_ctrl & PPUCTRL_BG_TABLE_ADDR != 0;
        let sprite_uses_high = ppu_ctrl & PPUCTRL_SPRITE_TABLE_ADDR != 0;
        let sprite_8x16 = ppu_ctrl & PPUCTRL_SPRITE_SIZE_8X16 != 0;

        match dot {
            // Background tile fetches for this line, and the two prefetch tiles
            // for the next line: pattern fetches occupy the last four dots of
            // each 8-dot group.
            1..=256 => ((dot - 1) % 8 >= 4) && bg_uses_high,
            321..=336 => ((dot - 321) % 8 >= 4) && bg_uses_high,
            // Sprite pattern fetches.
            257..=320 => {
                if (dot - 257) % 8 < 4 {
                    false
                } else if sprite_8x16 {
                    true
                } else {
                    sprite_uses_high
                }
            }
            // dot 0 (idle) and dots 337..=340 (dummy nametable fetches).
            _ => false,
        }
    }

    /// Reads PRG using MMC3 bank mapping.
    #[must_use]
    pub fn read_prg(&self, addr: u16) -> u8 {
        <Self as Mapper>::read_prg(self, addr)
    }

    /// Writes to MMC3 register space.
    pub fn write_prg(&mut self, addr: u16, value: u8) {
        <Self as Mapper>::write_prg(self, addr, value);
    }

    /// Reads a byte from the `$6000..=$7FFF` PRG-RAM window.
    ///
    /// When the chip is disabled (`$A001` bit 7 clear) the region floats; the
    /// open bus is approximated as `0xFF`. This is the shared implementation
    /// used both by the `Mapper::read_prg` `$6000` arm and the CPU-bus
    /// `read_prg_ram` route so the two can never diverge.
    #[must_use]
    fn prg_ram_read(&self, addr: u16) -> u8 {
        if self.prg_ram_enabled {
            self.prg_ram[usize::from(addr - PRG_RAM_BASE)]
        } else {
            0xFF
        }
    }

    /// Writes a byte into the `$6000..=$7FFF` PRG-RAM window.
    ///
    /// Writes land only when the chip is enabled and not write-protected
    /// (`$A001` bit 7 set, bit 6 clear); otherwise they are ignored. Shared by
    /// the `Mapper::write_prg` `$6000` arm and the CPU-bus `write_prg_ram`
    /// route.
    fn prg_ram_write(&mut self, addr: u16, value: u8) {
        if self.prg_ram_enabled && !self.prg_ram_write_protect {
            self.prg_ram[usize::from(addr - PRG_RAM_BASE)] = value;
        }
    }

    /// The whole `$6000..=$7FFF` window as [`Self::read_prg_ram`] reads it,
    /// as one 8 KiB slice (`None` if the backing memory is too short, in
    /// which case callers read byte by byte).
    #[must_use]
    pub fn prg_ram_window(&self) -> Option<&[u8]> {
        if self.prg_ram_enabled {
            self.prg_ram.get(..PRG_RAM_BYTES)
        } else {
            Some(&super::PRG_RAM_OPEN_BUS)
        }
    }

    /// Reads PRG-RAM for the CPU bus, or `None` when `addr` is outside the
    /// `$6000..=$7FFF` window.
    #[must_use]
    pub fn read_prg_ram(&self, addr: u16) -> Option<u8> {
        (PRG_RAM_BASE..=PRG_RAM_END)
            .contains(&addr)
            .then(|| self.prg_ram_read(addr))
    }

    /// Writes PRG-RAM from the CPU bus; ignores addresses outside
    /// `$6000..=$7FFF`.
    pub fn write_prg_ram(&mut self, addr: u16, value: u8) {
        if (PRG_RAM_BASE..=PRG_RAM_END).contains(&addr) {
            self.prg_ram_write(addr, value);
        }
    }
}

impl Mapper for Mmc3 {
    fn read_prg(&self, addr: u16) -> u8 {
        if (PRG_RAM_BASE..=PRG_RAM_END).contains(&addr) {
            // $6000-$7FFF: 8KB PRG-RAM (shared with the CPU-bus read_prg_ram
            // route so behavior can never diverge).
            return self.prg_ram_read(addr);
        }
        if addr < 0x8000 {
            return 0xFF;
        }
        let slot = ((usize::from(addr) - 0x8000) / PRG_BANK_8K).min(3);
        let bank = self.prg_bank_for_slot(slot);
        self.read_prg_bank(bank, addr)
    }

    fn prg_slot(&self, slot: usize) -> Option<&[u8]> {
        let bank = self.prg_bank_for_slot(slot.min(3));
        super::banked_slot(&self.prg_rom, usize::from(bank), PRG_BANK_8K, 0)
    }

    fn write_prg(&mut self, addr: u16, value: u8) {
        if (PRG_RAM_BASE..=PRG_RAM_END).contains(&addr) {
            // Shared with the CPU-bus write_prg_ram route.
            self.prg_ram_write(addr, value);
            return;
        }
        if addr < 0x8000 {
            return;
        }
        match addr {
            0x8000..=0x9FFE if addr & 1 == 0 => {
                self.bank_select = value;
            }
            0x8001..=0x9FFF if addr & 1 == 1 => {
                let register = (self.bank_select & 0x07) as usize;
                self.bank_registers[register] = match register {
                    0 | 1 => value & 0xFE,
                    6 | 7 => value & 0x3F,
                    _ => value,
                };
            }
            0xA000..=0xBFFE if addr & 1 == 0 => {
                self.mirroring = if value & 1 == 0 {
                    NametableMirroring::Vertical
                } else {
                    NametableMirroring::Horizontal
                };
            }
            0xA001..=0xBFFF if addr & 1 == 1 => {
                // PRG-RAM protect register: bit 7 enables the chip, bit 6 write
                // protects it.
                self.prg_ram_enabled = value & PRG_RAM_CHIP_ENABLE != 0;
                self.prg_ram_write_protect = value & PRG_RAM_WRITE_PROTECT != 0;
            }
            0xC000..=0xDFFE if addr & 1 == 0 => {
                self.irq_latch = value;
            }
            0xC001..=0xDFFF if addr & 1 == 1 => {
                self.irq_counter = 0;
                self.irq_reload = true;
            }
            0xE000..=0xFFFE if addr & 1 == 0 => {
                self.irq_enabled = false;
                self.irq_pending = false;
            }
            0xE001..=0xFFFF if addr & 1 == 1 => {
                self.irq_enabled = true;
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Total number of PPU dots in one scanline (0..=340).
    const DOTS_PER_SCANLINE: u16 = 341;

    /// Common Tecmo-style rendering config: 8x8 sprites, background pattern
    /// table `$0000` (bit 4 clear), sprite pattern table `$1000` (bit 3 set).
    const CTRL_BG_LOW_SPR_HIGH: u8 = PPUCTRL_SPRITE_TABLE_ADDR;

    /// Drives every PPU dot of one scanline through the IRQ hook.
    fn run_scanline(m: &mut Mmc3, scanline: u16, ctrl: u8) {
        for dot in 0..DOTS_PER_SCANLINE {
            m.on_ppu_dot(scanline, dot, true, ctrl);
        }
    }

    /// Measures how many times the scanline counter is clocked during a single
    /// steady-state rendering scanline for the given PPUCTRL configuration.
    fn clocks_per_scanline(ctrl: u8) -> u32 {
        let mut m = Mmc3::new(8, 8);
        m.write_prg(0xC000, 100); // high latch so clocks show up as decrements
        m.write_prg(0xC001, 0); // request reload
        // Prime steady-state rendering: consumes the reload and settles the A12
        // filter so the measured scanline reflects normal operation.
        for scanline in 0..3 {
            run_scanline(&mut m, scanline, ctrl);
        }
        let before = m.state().irq_counter;
        run_scanline(&mut m, 3, ctrl);
        let after = m.state().irq_counter;
        u32::from(before.saturating_sub(after))
    }

    #[test]
    fn from_prg_chr_short_inputs_do_not_panic_on_reads() {
        let m = Mmc3::from_prg_chr(
            vec![0x11; PRG_BANK_8K + 17],
            vec![0x22; (4 * CHR_BANK_1K) + 9],
            NametableMirroring::Horizontal,
        );

        let _ = m.read_prg(0x8000);
        let _ = m.read_prg(0xE000);
        let mut window = [0_u8; CHR_WINDOW_BYTES];
        m.fill_chr_window(&mut window);
        assert_eq!(window.len(), CHR_WINDOW_BYTES);
    }

    #[test]
    fn mmc3_mirroring_writes_update_nametable_mirroring() {
        let mut m = Mmc3::new(8, 8);
        assert_eq!(m.mirroring(), NametableMirroring::Horizontal);

        m.write_prg(0xA000, 0x00);
        assert_eq!(m.mirroring(), NametableMirroring::Vertical);

        m.write_prg(0xA000, 0x01);
        assert_eq!(m.mirroring(), NametableMirroring::Horizontal);
    }

    #[test]
    fn prg_bank_for_slot_prg_mode_true() {
        let mut m = Mmc3::new(8, 8);
        m.write_prg(0x8000, 0x40); // Set PRG mode to true (bit 6 set)
        m.write_prg(0x8001, 0x03); // Write something (doesn't matter)

        m.bank_registers[6] = 4;
        m.bank_registers[7] = 5;

        assert_eq!(m.prg_bank_for_slot(0), 6); // fixed_hi
        assert_eq!(m.prg_bank_for_slot(1), 5); // reg7
        assert_eq!(m.prg_bank_for_slot(2), 4); // reg6
        assert_eq!(m.prg_bank_for_slot(3), 7); // fixed_last
    }

    #[test]
    fn sync_chr_ram_returns_early_when_not_writable() {
        let mut m = Mmc3::from_prg_chr(
            vec![0; 32 * 1024],
            vec![0; 8 * 1024], // Non-empty chr_rom implies chr_writable is false
            NametableMirroring::Vertical,
        );
        let window = [1; CHR_WINDOW_BYTES];
        m.sync_chr_ram_from_ppu_window(&window);
        assert_eq!(m.chr_data[0], 0);
    }

    #[test]
    fn sync_chr_ram_with_chr_inversion() {
        let mut m = Mmc3::from_prg_chr(
            vec![0; 32 * 1024],
            vec![], // Empty chr_rom implies chr_writable is true
            NametableMirroring::Vertical,
        );
        m.write_prg(0x8000, 0x80); // Set CHR inversion (bit 7 set)

        // Setup bank registers to distinct values
        m.bank_registers[0] = 0;
        m.bank_registers[1] = 2;
        m.bank_registers[2] = 4;
        m.bank_registers[3] = 5;
        m.bank_registers[4] = 6;
        m.bank_registers[5] = 7;

        let mut window = [0; CHR_WINDOW_BYTES];
        for (i, v) in window.iter_mut().enumerate() {
            *v = (i / CHR_BANK_1K) as u8 + 1;
        }

        m.sync_chr_ram_from_ppu_window(&window);

        // Based on chr_inversion mapping:
        // window[0..1k] goes to bank_registers[2] (bank 4)
        assert_eq!(m.chr_data[4 * CHR_BANK_1K], 1);
        // window[1k..2k] goes to bank_registers[3] (bank 5)
        assert_eq!(m.chr_data[5 * CHR_BANK_1K], 2);
        // window[2k..3k] goes to bank_registers[4] (bank 6)
        assert_eq!(m.chr_data[6 * CHR_BANK_1K], 3);
        // window[3k..4k] goes to bank_registers[5] (bank 7)
        assert_eq!(m.chr_data[7 * CHR_BANK_1K], 4);

        // window[4k..6k] goes to bank_registers[0] (bank 0)
        assert_eq!(m.chr_data[0], 5);
        assert_eq!(m.chr_data[CHR_BANK_1K], 6);

        // window[6k..8k] goes to bank_registers[1] (bank 2)
        assert_eq!(m.chr_data[2 * CHR_BANK_1K], 7);
        assert_eq!(m.chr_data[3 * CHR_BANK_1K], 8);
    }

    #[test]
    fn new_initializes_banks_and_fills_memory() {
        let mapper = Mmc3::new(8, 8);
        assert_eq!(mapper.prg_bank_count_8k, 8);
        assert_eq!(mapper.chr_bank_count_1k, 8);
        assert_eq!(mapper.prg_rom[0], 0);
        assert_eq!(mapper.chr_data[0], 0);
    }

    #[test]
    fn mmc3_write_e001_enables_irq() {
        let mut m = Mmc3::new(8, 8);
        m.write_prg(0xE001, 1);
        let state = m.state();
        assert!(state.irq_enabled);
    }

    #[test]
    fn state_and_restore_state_round_trip() {
        let mut original = Mmc3::new(8, 8);
        original.bank_select = 0x55;
        original.bank_registers = [1, 2, 3, 4, 5, 6, 7, 8];
        original.mirroring = NametableMirroring::Horizontal;
        original.irq_latch = 42;
        original.irq_counter = 17;
        original.irq_reload = true;
        original.irq_enabled = true;
        original.irq_pending = true;

        let state = original.state();

        let mut restored = Mmc3::new(8, 8);
        restored.restore_state(state);

        assert_eq!(restored.bank_select, 0x55);
        assert_eq!(restored.bank_registers, [1, 2, 3, 4, 5, 6, 7, 8]);
        assert_eq!(restored.mirroring, NametableMirroring::Horizontal);
        assert_eq!(restored.irq_latch, 42);
        assert_eq!(restored.irq_counter, 17);
        assert!(restored.irq_reload);
        assert!(restored.irq_enabled);
        assert!(restored.irq_pending);
    }

    #[test]
    fn write_prg_unmapped_address() {
        let mut m = Mmc3::new(8, 8);
        // Write to $7FFF (unmapped/fallthrough in MMC3 since it only cares about $8000+)
        // Ensure it doesn't panic or modify expected state
        let original_state = m.state();
        m.write_prg(0x7FFF, 0xFF);
        let new_state = m.state();

        assert_eq!(original_state.bank_select, new_state.bank_select);
        assert_eq!(original_state.bank_registers, new_state.bank_registers);
    }

    #[test]
    fn mmc3_from_prg_chr_pads_unaligned_roms() {
        let prg = vec![0_u8; 8192 * 4 + 1];
        let chr = vec![0_u8; 1024 * 8 + 1];
        let mmc3 = Mmc3::from_prg_chr(prg, chr, NametableMirroring::Horizontal);

        assert_eq!(mmc3.prg_bank_count_8k, 5);
        assert_eq!(mmc3.prg_rom.len(), 5 * 8192);

        assert_eq!(mmc3.chr_bank_count_1k, 9);
        assert_eq!(mmc3.chr_data.len(), 9 * 1024);
    }

    #[test]
    fn mmc3_from_prg_chr_pads_short_roms_to_minimum() {
        let prg = vec![0_u8; 8192]; // Only 1 bank
        let chr = vec![0_u8; 1024]; // Only 1 bank
        let mmc3 = Mmc3::from_prg_chr(prg, chr, NametableMirroring::Horizontal);

        // Minimum PRG is 4 banks (32K)
        assert_eq!(mmc3.prg_bank_count_8k, 4);
        assert_eq!(mmc3.prg_rom.len(), 4 * 8192);

        // Minimum CHR is 8 banks (8K)
        assert_eq!(mmc3.chr_bank_count_1k, 8);
        assert_eq!(mmc3.chr_data.len(), 8 * 1024);
    }

    #[test]
    fn mmc3_c001_clears_counter_for_mmc3c_behavior() {
        let mut m = Mmc3::new(8, 8);

        // Set latch to 5 and request a reload.
        m.write_prg(0xC000, 5); // latch = 5
        m.write_prg(0xC001, 0); // reload + clear counter
        m.write_prg(0xE001, 0); // enable IRQ

        // First scanline's filtered A12 edge reloads the counter from the latch.
        run_scanline(&mut m, 0, CTRL_BG_LOW_SPR_HIGH);
        assert_eq!(m.state().irq_counter, 5);

        // Two more scanlines decrement to 3.
        run_scanline(&mut m, 1, CTRL_BG_LOW_SPR_HIGH);
        run_scanline(&mut m, 2, CTRL_BG_LOW_SPR_HIGH);
        assert_eq!(m.state().irq_counter, 3);

        // Writing $C001 mid-count clears the counter and arms a reload (MMC3C).
        m.write_prg(0xC001, 0);
        assert_eq!(m.state().irq_counter, 0);
        assert!(m.state().irq_reload);

        // Next scanline reloads from the latch (5) again.
        run_scanline(&mut m, 3, CTRL_BG_LOW_SPR_HIGH);
        assert_eq!(m.state().irq_counter, 5);
    }

    #[test]
    fn mmc3_irq_clocks_once_per_scanline_when_bg_uses_high_table() {
        // Background pattern table $1000 (bit 4), sprites $0000: the single
        // filtered A12 rising edge lands in the next-line prefetch window.
        let ctrl = PPUCTRL_BG_TABLE_ADDR;
        assert_eq!(clocks_per_scanline(ctrl), 1);

        let mut m = Mmc3::new(8, 8);
        m.write_prg(0xC000, 1);
        m.write_prg(0xC001, 0);
        m.write_prg(0xE001, 0);

        run_scanline(&mut m, 0, ctrl); // reloads counter to 1
        assert_eq!(m.state().irq_counter, 1);
        assert!(!m.irq_pending());

        run_scanline(&mut m, 1, ctrl); // 1 -> 0 -> IRQ
        assert!(m.irq_pending());
    }

    #[test]
    fn mmc3_irq_does_not_clock_when_bg_and_sprites_share_pattern_table_0000() {
        // With both background and sprites in pattern table $0000, A12 never
        // rises during rendering, so the counter is never clocked.
        assert_eq!(clocks_per_scanline(0x00), 0);

        let mut m = Mmc3::new(8, 8);
        m.write_prg(0xC000, 1);
        m.write_prg(0xC001, 0);
        m.write_prg(0xE001, 0);

        run_scanline(&mut m, 0, 0x00);
        run_scanline(&mut m, 1, 0x00);
        assert_eq!(m.state().irq_counter, 0);
        assert!(!m.irq_pending());
    }

    #[test]
    fn mmc3_a12_filter_suppresses_spurious_edges_when_sharing_high_table() {
        // Both background and sprites in $1000 produce ~40 short A12 rising
        // edges per scanline (each preceded by only ~4 low dots) plus the ~9-dot
        // horizontal-blank low window. All fall under the filter threshold, so
        // the counter is never clocked — matching the hardware fact that a
        // shared pattern table cannot drive the scanline IRQ.
        let ctrl = PPUCTRL_BG_TABLE_ADDR | PPUCTRL_SPRITE_TABLE_ADDR;
        assert_eq!(clocks_per_scanline(ctrl), 0);
    }

    #[test]
    fn mmc3_irq_clocks_once_per_scanline_for_8x16_sprites() {
        // 8x16 sprites with background in $0000: the sprite-fetch window is
        // approximated as A12 high, giving exactly one filtered edge per line.
        let ctrl = PPUCTRL_SPRITE_SIZE_8X16; // 8x16, BG=$0000
        assert_eq!(clocks_per_scanline(ctrl), 1);
    }

    #[test]
    fn mmc3_irq_not_clocked_during_vblank_scanlines() {
        // Scanlines 240..=260 do not perform rendering fetches, so no clocks.
        let mut m = Mmc3::new(8, 8);
        m.write_prg(0xC000, 1);
        m.write_prg(0xC001, 0);
        m.write_prg(0xE001, 0);

        for scanline in 240..=260 {
            run_scanline(&mut m, scanline, CTRL_BG_LOW_SPR_HIGH);
        }
        assert_eq!(m.state().irq_counter, 0);
        assert!(!m.irq_pending());
    }

    #[test]
    fn mmc3_prg_ram_read_write_round_trip() {
        let mut m = Mmc3::new(8, 8);
        m.write_prg(0x6000, 0xAB);
        m.write_prg(0x6001, 0xCD);
        m.write_prg(0x7FFF, 0xEF);
        assert_eq!(m.read_prg(0x6000), 0xAB);
        assert_eq!(m.read_prg(0x6001), 0xCD);
        assert_eq!(m.read_prg(0x7FFF), 0xEF);
    }

    #[test]
    fn mmc3_prg_ram_write_protect_blocks_writes() {
        let mut m = Mmc3::new(8, 8);
        m.write_prg(0x6000, 0x11);
        // Enable chip (bit 7) + write protect (bit 6).
        m.write_prg(0xA001, PRG_RAM_CHIP_ENABLE | PRG_RAM_WRITE_PROTECT);
        m.write_prg(0x6000, 0x22); // ignored
        assert_eq!(m.read_prg(0x6000), 0x11);

        // Clear write protect (chip still enabled): writes land again.
        m.write_prg(0xA001, PRG_RAM_CHIP_ENABLE);
        m.write_prg(0x6000, 0x33);
        assert_eq!(m.read_prg(0x6000), 0x33);
    }

    #[test]
    fn mmc3_prg_ram_disabled_chip_reads_open_bus_and_ignores_writes() {
        let mut m = Mmc3::new(8, 8);
        m.write_prg(0x6000, 0x44);
        // Disable the chip entirely (bit 7 clear).
        m.write_prg(0xA001, 0x00);
        assert_eq!(m.read_prg(0x6000), 0xFF); // open-bus approximation
        m.write_prg(0x6000, 0x55); // ignored while disabled

        // Re-enable and confirm the original contents survived.
        m.write_prg(0xA001, PRG_RAM_CHIP_ENABLE);
        assert_eq!(m.read_prg(0x6000), 0x44);
    }

    #[test]
    fn mmc3_prg_ram_participates_in_state_snapshot() {
        let mut m = Mmc3::new(8, 8);
        m.write_prg(0x6000, 0x9A);
        m.write_prg(0x7FFF, 0x5C);
        m.write_prg(0xA001, PRG_RAM_CHIP_ENABLE | PRG_RAM_WRITE_PROTECT);

        let state = m.state();
        assert_eq!(state.prg_ram[0], 0x9A);
        assert_eq!(state.prg_ram[PRG_RAM_BYTES - 1], 0x5C);
        assert!(state.prg_ram_enabled);
        assert!(state.prg_ram_write_protect);

        let mut restored = Mmc3::new(8, 8);
        restored.restore_state(state);
        assert_eq!(restored.read_prg(0x6000), 0x9A);
        assert_eq!(restored.read_prg(0x7FFF), 0x5C);
    }
}

#[cfg(test)]
mod more_tests {
    use super::*;

    #[test]
    fn mmc3_mirroring_toggles_between_vertical_and_horizontal() {
        let mut m = Mmc3::new(8, 8);
        m.write_prg(0xA000, 0x00);
        assert_eq!(m.mirroring(), NametableMirroring::Vertical);

        m.write_prg(0xA000, 0x01);
        assert_eq!(m.mirroring(), NametableMirroring::Horizontal);
    }

    #[test]
    fn mmc3_prg_ram_protect_register_updates_flags() {
        let mut m = Mmc3::new(8, 8);
        // Chip enabled, write-protected.
        m.write_prg(0xA001, PRG_RAM_CHIP_ENABLE | PRG_RAM_WRITE_PROTECT);
        assert!(m.state().prg_ram_enabled);
        assert!(m.state().prg_ram_write_protect);

        // Chip disabled.
        m.write_prg(0xA001, 0x00);
        assert!(!m.state().prg_ram_enabled);
        assert!(!m.state().prg_ram_write_protect);
    }

    #[test]
    fn mmc3_write_e000_disables_irq() {
        let mut m = Mmc3::new(8, 8);
        m.write_prg(0xE001, 1);
        assert!(m.state().irq_enabled);

        m.write_prg(0xE000, 0);
        let state = m.state();
        assert!(!state.irq_enabled);
        assert!(!state.irq_pending);
    }

    /// The two `$2006` writes of blargg's `clock_counter`: v goes to `$1010`
    /// and back to `$0000`, with dots passing while rendering is off.
    fn clock_via_ppuaddr(m: &mut Mmc3) {
        m.set_ppu_bus_addr(0x1010);
        m.on_ppu_dot_span(241, 0, 30, false, 0);
        m.set_ppu_bus_addr(0x0000);
        m.on_ppu_dot_span(241, 31, 60, false, 0);
    }

    #[test]
    fn ppuaddr_a12_toggle_clocks_counter_while_rendering_is_off() {
        let mut m = Mmc3::new(8, 8);
        m.write_prg(0xC000, 1); // latch
        m.write_prg(0xC001, 0); // reload on next clock
        m.write_prg(0xE001, 0); // enable IRQ
        m.on_ppu_dot_span(241, 0, 40, false, 0); // settle the A12 filter
        clock_via_ppuaddr(&mut m); // reload to 1
        assert!(!m.irq_pending());
        clock_via_ppuaddr(&mut m); // 1 -> 0
        assert!(m.irq_pending());
    }

    #[test]
    fn a12_held_high_clocks_once() {
        let mut m = Mmc3::new(8, 8);
        m.write_prg(0xC000, 5);
        m.write_prg(0xC001, 0);
        m.on_ppu_dot_span(241, 0, 40, false, 0);
        m.set_ppu_bus_addr(0x3F00); // palette address: A12 high
        m.on_ppu_dot_span(241, 41, 300, false, 0);
        m.on_ppu_dot_span(242, 0, 340, false, 0);
        assert_eq!(m.irq_counter, 5, "one rising edge, one reload");
    }

    #[test]
    fn mmc3a_alt_irq_skips_natural_zero_reload() {
        for (alt, fires) in [(false, true), (true, false)] {
            let mut m = Mmc3::new(8, 8);
            m.set_alt_irq(alt);
            m.write_prg(0xE001, 0);
            m.irq_counter = 0; // reached 0 by counting, no reload request
            m.clock_irq_counter(); // latch 0: reload to 0
            assert_eq!(m.irq_pending(), fires, "alt={alt}");
        }
    }

    /// Soundness of the core's deferred dots: the IRQ flag never moves
    /// inside `irq_quiet_dots`, for any pattern-table layout (some clock the
    /// counter several times a line) and start position.
    #[test]
    fn irq_quiet_dots_hide_no_irq() {
        let mut bounded = 0;
        for ctrl in [0x00, 0x08, 0x10, 0x18, 0x20, 0x28] {
            for (latch, reload) in [(0, true), (1, true), (7, true), (30, false)] {
                for start in [0_u32, 3, 200, 256, 259, 330] {
                    let mut m = Mmc3::new(8, 8);
                    m.write_prg(0xC000, latch);
                    m.write_prg(0xE001, 0);
                    m.irq_counter = 5;
                    m.irq_reload = reload;
                    let mut quiet = 0;
                    for position in start..start + 40 * 341 {
                        quiet = m.irq_quiet_dots().max(quiet);
                        let (line, dot) = (position / 341, position % 341);
                        m.on_ppu_dot(line as u16, dot as u16, true, ctrl);
                        if quiet > 0 {
                            assert!(
                                !m.irq_pending(),
                                "ctrl {ctrl:02X} latch {latch} at {position}"
                            );
                            quiet -= 1;
                        }
                        if m.irq_pending() {
                            bounded += 1;
                            assert_eq!(m.irq_quiet_dots(), u32::MAX, "stays until acknowledged");
                            break;
                        }
                    }
                }
            }
        }
        assert!(bounded > 50, "only {bounded} runs reached the IRQ");
    }

    /// Soundness of the core's poll-split gate: whenever `irq_may_rise_soon`
    /// says no, two counter clocks never set the IRQ flag.
    #[test]
    fn irq_may_rise_soon_is_never_wrong_when_it_says_no() {
        let mut said_yes = 0;
        for enabled in [false, true] {
            for reload in [false, true] {
                for latch in 0..=4u8 {
                    for counter in 0..=4u8 {
                        let mut m = Mmc3::new(8, 8);
                        m.irq_enabled = enabled;
                        m.irq_reload = reload;
                        m.irq_latch = latch;
                        m.irq_counter = counter;
                        let may = m.irq_may_rise_soon();
                        said_yes += usize::from(may);
                        m.clock_irq_counter();
                        m.clock_irq_counter();
                        if !may {
                            assert!(!m.irq_pending(), "{enabled} {reload} {latch} {counter}");
                        }
                    }
                }
            }
        }
        // It is not trivially `true`: a far-off counter answers no.
        assert!((1..2 * 2 * 5 * 5).contains(&said_yes));
        let mut far = Mmc3::new(8, 8);
        far.irq_enabled = true;
        far.irq_latch = 50;
        far.irq_counter = 30;
        assert!(!far.irq_may_rise_soon());
    }
}
