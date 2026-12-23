//! The core emulator API surface.
//
//! This module provides the primary interface for controlling the NES emulator,
//! injecting inputs, and querying its state. The [`NesCore`] struct is the
//! main entry point for host applications.

use alloc::{boxed::Box, string::String, vec, vec::Vec};

use crate::constants::*;
use core::fmt;

use serde::{Deserialize, Serialize};

use crate::apu::{Apu, ApuSnapshot, DmcDmaRequest};
use crate::cheat_codes::{CheatCode, CheatCodeError};
use crate::cpu::{
    Cpu, CpuBusAccess, CpuError, CpuMmioRead, CpuRegisters, CpuSnapshot, CpuWrite,
    MAX_READ_OVERRIDE_CYCLE,
};
use crate::mapper::Mapper as _;
use crate::mapper::{
    Axrom, AxromState, Camerica, CamericaState, Cnrom, CnromState, ColorDreams, ColorDreamsState,
    Fme7, Fme7State, Gxrom, GxromState, Mmc1, Mmc1State, Mmc2, Mmc2State, Mmc3, Mmc3State, Mmc4,
    Mmc4State, Mmc5, Mmc5State, Namco108, Namco108State, Nrom, PRG_SLOT_BYTES, Uxrom, UxromState,
};
use crate::ppu::{CHR_FETCH_BUF_LEN, DotSpan, PRE_RENDER_SCANLINE, Ppu, PpuSnapshot};
use crate::rom::{InesRom, NametableMirroring, RomError, parse_ines};

/// NES 2.0 submapper of mapper 4 for MMC3A-style ("alternate") IRQs.
const MMC3A_SUBMAPPER: u8 = 4;

/// Work RAM assumed for boards whose iNES 1.0 header cannot state its size.
const PRG_RAM_DEFAULT_BYTES: usize = 8 * 1024;
use crate::scheduler::{Scheduler, SchedulerSnapshot};

const DEFAULT_START_PC: u16 = 0xC000;
const DEFAULT_SPEED_PERMILLE: u16 = 1_000;
const BASE_FPS_MILLI: u32 = 60_000;
const PRG_16K_BYTES: usize = 16 * 1024;
const PRG_32K_BYTES: usize = 32 * 1024;
const PRG_8K_BYTES: usize = 8 * 1024;
const PRG_BANK_BYTES: usize = 16 * 1024;
const CHR_8K_BYTES: usize = 8 * 1024;
const CHR_4K_BYTES: usize = 4 * 1024;
const CONTROLLER_OPEN_BUS_MASK: u8 = 0x40;

/// Represents a standard NES controller button.
#[derive(Debug, Clone, Copy, PartialEq, Eq, core::hash::Hash)]
pub enum Button {
    /// A button.
    A,
    /// B button.
    B,
    /// Select button.
    Select,
    /// Start button.
    Start,
    /// Up direction.
    Up,
    /// Down direction.
    Down,
    /// Left direction.
    Left,
    /// Right direction.
    Right,
}

impl Button {
    /// Returns this button's bit in controller bitfields.
    ///
    /// ## Examples
    ///
    /// ```
    /// use nes_core::Button;
    /// assert_eq!(Button::A.bit_mask(), 0b0000_0001);
    /// assert_eq!(Button::Start.bit_mask(), 0b0000_1000);
    /// ```
    #[must_use]
    pub fn bit_mask(self) -> u8 {
        match self {
            Self::A => 0b0000_0001,
            Self::B => 0b0000_0010,
            Self::Select => 0b0000_0100,
            Self::Start => 0b0000_1000,
            Self::Up => 0b0001_0000,
            Self::Down => 0b0010_0000,
            Self::Left => 0b0100_0000,
            Self::Right => 0b1000_0000,
        }
    }
}

/// Represents the controller port for a player.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Player {
    /// Controller port 1.
    One,
    /// Controller port 2.
    Two,
}

impl Player {
    pub(crate) const fn index(self) -> usize {
        match self {
            Self::One => 0,
            Self::Two => 1,
        }
    }
}

#[derive(Debug, Clone, Copy, Default)]
struct ControllerState {
    bits: u8,
    shift: u8,
}

#[derive(Debug, Clone, Default)]
struct ControllerPorts {
    controllers: [ControllerState; 2],
    controller_strobe: bool,
}

impl ControllerPorts {
    fn set_controller_bits(&mut self, bits: u8, player: Player) {
        let state = &mut self.controllers[player.index()];
        state.bits = bits;
        if self.controller_strobe {
            state.shift = bits;
        }
    }

    fn write_controller_strobe(&mut self, value: u8) {
        let next_strobe = value & 1 != 0;
        if next_strobe {
            self.controller_strobe = true;
            for c in &mut self.controllers {
                c.shift = c.bits;
            }
            return;
        }

        if self.controller_strobe {
            for c in &mut self.controllers {
                c.shift = c.bits;
            }
        }
        self.controller_strobe = false;
    }

    fn controller_port_sample(&self, player: Player) -> u8 {
        let state = &self.controllers[player.index()];
        let bit = if self.controller_strobe {
            state.bits & 1
        } else {
            state.shift & 1
        };
        bit | CONTROLLER_OPEN_BUS_MASK
    }

    fn consume_controller_read(&mut self, player: Player) {
        if !self.controller_strobe {
            let state = &mut self.controllers[player.index()];
            state.shift = (state.shift >> 1) | 0x80;
        }
    }
}

/// Commands that can be executed by the [`NesCore`] to change its state
/// or advance the emulation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Command {
    /// Pause emulation stepping.
    Pause,
    /// Resume emulation stepping.
    Resume,
    /// Reset runtime state while preserving speed setting.
    Reset,
    /// Reset runtime state and restore default speed.
    PowerCycle,
    /// Execute one CPU instruction.
    StepCpu,
    /// Execute until next scanline boundary.
    StepScanline,
    /// Execute until next frame boundary.
    StepFrame,
    /// Replace full controller bitfield.
    SetControllerState(u8),
    /// Replace full controller bitfield for player 2.
    SetController2State(u8),
    /// Press a single controller button.
    PressButton(Button),
    /// Press a single controller button for player 2.
    PressButton2(Button),
    /// Release a single controller button.
    ReleaseButton(Button),
    /// Release a single controller button for player 2.
    ReleaseButton2(Button),
    /// Set speed multiplier in permille (`1000 == 1.0x`).
    SetSpeed(u16),
}

/// Queries that can be sent to the [`NesCore`] to inspect its current state
/// without advancing the emulation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CoreQuery {
    /// Returns paused/speed/controller state.
    EmulatorState,
    /// Returns current CPU registers.
    Registers,
    /// Returns memory-mapped read value for one address.
    Memory(u16),
    /// Returns current target FPS in milli-Hz.
    FpsMilli,
    /// Returns PPU frame counter.
    PpuFrameCounter,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
/// Lightweight machine status query response.
pub struct EmulatorState {
    /// Pause state.
    pub paused: bool,
    /// Speed multiplier in permille.
    pub speed_permille: u16,
    /// Latched controller bits.
    pub controller_bits: u8,
    /// Latched controller bits for player 2.
    pub controller2_bits: u8,
}

/// The result of executing a [`CoreQuery`] on the [`NesCore`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum QueryResult {
    /// [`CoreQuery::EmulatorState`] response.
    EmulatorState(EmulatorState),
    /// [`CoreQuery::Registers`] response.
    Registers(Box<CpuSnapshot>),
    /// [`CoreQuery::Memory`] response.
    Memory(u8),
    /// [`CoreQuery::FpsMilli`] response.
    FpsMilli(u32),
    /// [`CoreQuery::PpuFrameCounter`] response.
    PpuFrameCounter(u64),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
/// Complete serializable machine snapshot for save-state support.
pub struct CoreSnapshot {
    /// Pause state.
    pub paused: bool,
    /// Speed multiplier.
    pub speed_permille: u16,
    /// Controller bits.
    pub controller_bits: u8,
    /// Controller bits for player 2.
    pub controller2_bits: u8,
    /// Scheduler counters.
    pub scheduler: SchedulerSnapshot,
    /// PPU state.
    pub ppu: PpuSnapshot,
    /// APU state.
    pub apu: ApuSnapshot,
    /// CPU state.
    pub cpu: CpuSnapshot,
    controller_strobe: bool,
    controller_shift: u8,
    controller2_shift: u8,
    pending_oam_dma_page: Option<u8>,
    mapper: Option<LoadedMapper>,
    cheat_codes: Vec<CheatCode>,
    reset_pc: u16,
}

/// Opaque mapper-runtime delta between two [`CoreSnapshot`]s.
///
/// This captures mutable mapper state such as bank registers, mirroring mode,
/// and IRQ counters without exposing internal mapper implementations.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MapperDelta {
    kind: MapperDeltaKind,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum MapperDeltaKind {
    Replace(Option<LoadedMapper>),
    Uxrom(UxromState),
    Mmc1(Mmc1State),
    Cnrom(CnromState),
    Axrom(AxromState),
    Gxrom(GxromState),
    Mmc3(Mmc3State),
    ColorDreams(ColorDreamsState),
    Camerica(CamericaState),
    Namco108(Namco108State),
    Fme7(Fme7State),
    Mmc2(Mmc2State),
    Mmc4(Mmc4State),
    Mmc5(Mmc5State),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
/// Metadata returned after successfully loading a ROM.
pub struct RomLoadInfo {
    /// Mapper ID from iNES header.
    pub mapper_id: u8,
    /// PRG ROM payload size in bytes.
    pub prg_rom_bytes: usize,
    /// Effective reset vector used by the core.
    pub reset_pc: u16,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
enum LoadedMapper {
    Nrom(Nrom),
    Uxrom(Uxrom),
    Mmc1(Mmc1),
    Cnrom(Cnrom),
    Axrom(Axrom),
    Gxrom(Gxrom),
    Mmc3(Mmc3),
    ColorDreams(ColorDreams),
    Camerica(Camerica),
    Namco108(Namco108),
    Fme7(Fme7),
    Mmc2(Mmc2),
    Mmc4(Mmc4),
    Mmc5(Mmc5),
}

impl LoadedMapper {
    fn read_prg(&self, addr: u16) -> u8 {
        match self {
            Self::Nrom(mapper) => mapper.read_prg(addr),
            Self::Uxrom(mapper) => mapper.read_prg(addr),
            Self::Mmc1(mapper) => mapper.read_prg(addr),
            Self::Cnrom(mapper) => mapper.read_prg(addr),
            Self::Axrom(mapper) => mapper.read_prg(addr),
            Self::Gxrom(mapper) => mapper.read_prg(addr),
            Self::Mmc3(mapper) => mapper.read_prg(addr),
            Self::ColorDreams(mapper) => mapper.read_prg(addr),
            Self::Camerica(mapper) => mapper.read_prg(addr),
            Self::Namco108(mapper) => mapper.read_prg(addr),
            Self::Fme7(mapper) => mapper.read_prg(addr),
            Self::Mmc2(mapper) => mapper.read_prg(addr),
            Self::Mmc4(mapper) => mapper.read_prg(addr),
            Self::Mmc5(mapper) => mapper.read_prg(addr),
        }
    }

    fn write_prg(&mut self, addr: u16, value: u8) {
        match self {
            Self::Nrom(mapper) => mapper.write_prg(addr, value),
            Self::Uxrom(mapper) => mapper.write_prg(addr, value),
            Self::Mmc1(mapper) => mapper.write_prg(addr, value),
            Self::Cnrom(mapper) => mapper.write_prg(addr, value),
            Self::Axrom(mapper) => mapper.write_prg(addr, value),
            Self::Gxrom(mapper) => mapper.write_prg(addr, value),
            Self::Mmc3(mapper) => mapper.write_prg(addr, value),
            Self::ColorDreams(mapper) => mapper.write_prg(addr, value),
            Self::Camerica(mapper) => mapper.write_prg(addr, value),
            Self::Namco108(mapper) => mapper.write_prg(addr, value),
            Self::Fme7(mapper) => mapper.write_prg(addr, value),
            Self::Mmc2(mapper) => mapper.write_prg(addr, value),
            Self::Mmc4(mapper) => mapper.write_prg(addr, value),
            Self::Mmc5(mapper) => mapper.write_prg(addr, value),
        }
    }

    /// See [`Mapper::prg_slot`].
    fn prg_slot(&self, slot: usize) -> Option<&[u8]> {
        match self {
            Self::Nrom(mapper) => mapper.prg_slot(slot),
            Self::Uxrom(mapper) => mapper.prg_slot(slot),
            Self::Mmc1(mapper) => mapper.prg_slot(slot),
            Self::Cnrom(mapper) => mapper.prg_slot(slot),
            Self::Axrom(mapper) => mapper.prg_slot(slot),
            Self::Gxrom(mapper) => mapper.prg_slot(slot),
            Self::Mmc3(mapper) => mapper.prg_slot(slot),
            Self::ColorDreams(mapper) => mapper.prg_slot(slot),
            Self::Camerica(mapper) => mapper.prg_slot(slot),
            Self::Namco108(mapper) => mapper.prg_slot(slot),
            Self::Fme7(mapper) => mapper.prg_slot(slot),
            Self::Mmc2(mapper) => mapper.prg_slot(slot),
            Self::Mmc4(mapper) => mapper.prg_slot(slot),
            Self::Mmc5(mapper) => mapper.prg_slot(slot),
        }
    }

    /// Whether [`Self::read_prg_ram`] answers for `$6000..=$7FFF` at all.
    /// Must list every variant `read_prg_ram` handles.
    fn has_prg_ram_window(&self) -> bool {
        matches!(
            self,
            Self::Mmc1(_) | Self::Mmc3(_) | Self::Fme7(_) | Self::Mmc4(_) | Self::Mmc5(_)
        )
    }

    /// The `$6000..=$7FFF` window as one slice, when the mapper can give it
    /// (see `prg_ram_window` on the mappers with work RAM).
    fn prg_ram_window(&self) -> Option<&[u8]> {
        match self {
            Self::Mmc1(mapper) => mapper.prg_ram_window(),
            Self::Mmc3(mapper) => mapper.prg_ram_window(),
            Self::Fme7(mapper) => mapper.prg_ram_window(),
            Self::Mmc4(mapper) => mapper.prg_ram_window(),
            Self::Mmc5(mapper) => mapper.prg_ram_window(),
            _ => None,
        }
    }

    /// Reads a byte from cartridge PRG-RAM (`$6000..=$7FFF`), or `None` when the
    /// mapper has no work RAM at `addr`. Mappers without PRG-RAM return `None`
    /// so the CPU flat image at `$6000..=$7FFF` is left untouched.
    fn read_prg_ram(&self, addr: u16) -> Option<u8> {
        match self {
            Self::Mmc1(mapper) => mapper.read_prg_ram(addr),
            Self::Mmc3(mapper) => mapper.read_prg_ram(addr),
            Self::Fme7(mapper) => mapper.read_prg_ram(addr),
            Self::Mmc4(mapper) => mapper.read_prg_ram(addr),
            Self::Mmc5(mapper) => mapper.read_prg_ram(addr),
            _ => None,
        }
    }

    /// Writes a byte to cartridge PRG-RAM (`$6000..=$7FFF`). Mappers without
    /// work RAM ignore the write.
    fn write_prg_ram(&mut self, addr: u16, value: u8) {
        match self {
            Self::Mmc1(mapper) => mapper.write_prg_ram(addr, value),
            Self::Mmc3(mapper) => mapper.write_prg_ram(addr, value),
            Self::Fme7(mapper) => mapper.write_prg_ram(addr, value),
            Self::Mmc4(mapper) => mapper.write_prg_ram(addr, value),
            Self::Mmc5(mapper) => mapper.write_prg_ram(addr, value),
            _ => {}
        }
    }

    /// Fills `out` with the currently mapped 8KB CHR window.
    ///
    /// Returns `None` for mappers with no banked CHR window to push (e.g.
    /// NROM, whose CHR is loaded straight into the PPU); otherwise returns
    /// whether the mapped CHR is writable (CHR-RAM). The caller provides the
    /// buffer so no 8KB array is ever returned by value.
    fn fill_chr_window(&self, out: &mut [u8; CHR_8K_BYTES]) -> Option<bool> {
        let writable = match self {
            Self::Mmc1(mapper) => {
                mapper.fill_chr_window(out);
                mapper.chr_writable()
            }
            Self::Mmc3(mapper) => {
                mapper.fill_chr_window(out);
                mapper.chr_writable()
            }
            Self::Cnrom(mapper) => {
                mapper.fill_chr_window(out);
                mapper.chr_writable()
            }
            Self::Gxrom(mapper) => {
                mapper.fill_chr_window(out);
                mapper.chr_writable()
            }
            Self::ColorDreams(mapper) => {
                mapper.fill_chr_window(out);
                mapper.chr_writable()
            }
            Self::Camerica(mapper) => {
                mapper.fill_chr_window(out);
                mapper.chr_writable()
            }
            Self::Namco108(mapper) => {
                mapper.fill_chr_window(out);
                mapper.chr_writable()
            }
            Self::Fme7(mapper) => {
                mapper.fill_chr_window(out);
                mapper.chr_writable()
            }
            Self::Mmc2(mapper) => {
                mapper.fill_chr_window(out);
                mapper.chr_writable()
            }
            Self::Mmc4(mapper) => {
                mapper.fill_chr_window(out);
                mapper.chr_writable()
            }
            Self::Mmc5(mapper) => {
                mapper.fill_chr_window(out);
                mapper.chr_writable()
            }
            _ => return None,
        };
        Some(writable)
    }

    /// Fills `out` with the separate background CHR window (MMC5 8x16-sprite
    /// mode). Returns `None` for every mapper without an A/B CHR split, in
    /// which case backgrounds share the single window from
    /// [`LoadedMapper::fill_chr_window`]; returns `Some(active)` for MMC5,
    /// where `active` reports whether 8x16-sprite mode (and thus the "B"
    /// window) is currently in effect.
    fn fill_chr_bg_window(&self, out: &mut [u8; CHR_8K_BYTES]) -> Option<bool> {
        match self {
            Self::Mmc5(mapper) => Some(mapper.fill_chr_bg_window(out)),
            _ => None,
        }
    }

    /// Whether PPUDATA pattern reads use the background ("B") window.
    fn ppudata_uses_bg_set(&self) -> bool {
        match self {
            Self::Mmc5(mapper) => mapper.ppudata_uses_bg_set(),
            _ => false,
        }
    }

    /// Consumes the MMC5 "background CHR window changed" flag (the 8x16-sprite
    /// latch flipped). Always `false` for other mappers.
    fn take_chr_bg_dirty(&mut self) -> bool {
        match self {
            Self::Mmc5(mapper) => mapper.take_chr_bg_dirty(),
            _ => false,
        }
    }

    fn mirroring_override(&self) -> Option<NametableMirroring> {
        match self {
            Self::Mmc1(mapper) => Some(mapper.mirroring()),
            Self::Axrom(mapper) => Some(mapper.mirroring()),
            Self::Mmc3(mapper) => Some(mapper.mirroring()),
            Self::Fme7(mapper) => Some(mapper.mirroring()),
            Self::Mmc2(mapper) => Some(mapper.mirroring()),
            Self::Mmc4(mapper) => Some(mapper.mirroring()),
            Self::Mmc5(mapper) => Some(mapper.mirroring()),
            _ => None,
        }
    }

    /// Whether this mapper wants per-pattern-fetch CHR notifications (the
    /// MMC2/MMC4 tile latch). Used to gate PPU CHR-fetch recording so
    /// non-latching mappers pay zero cost in the render path.
    #[must_use]
    fn wants_chr_fetch_notify(&self) -> bool {
        matches!(self, Self::Mmc2(_) | Self::Mmc4(_))
    }

    /// Forwards a PPU pattern-table fetch address to the mapper's CHR latch.
    /// Returns `true` when the mapper's CHR window changed and must be re-synced
    /// to the PPU. All non-latching mappers are a no-op returning `false`.
    #[must_use]
    fn notify_ppu_chr_fetch(&mut self, addr: u16) -> bool {
        match self {
            Self::Mmc2(mapper) => mapper.notify_ppu_chr_fetch(addr),
            Self::Mmc4(mapper) => mapper.notify_ppu_chr_fetch(addr),
            _ => false,
        }
    }

    /// Tells the mapper which address the CPU just put on the PPU bus via
    /// `$2006`/`$2007` (only MMC3 watches it, for A12 clocking).
    fn set_ppu_bus_addr(&mut self, addr: u16) {
        if let Self::Mmc3(mapper) = self {
            mapper.set_ppu_bus_addr(addr);
        }
    }

    fn irq_pending(&self) -> bool {
        match self {
            Self::Mmc3(mapper) => mapper.irq_pending(),
            Self::Fme7(mapper) => mapper.irq_pending(),
            Self::Mmc5(mapper) => mapper.irq_pending(),
            _ => false,
        }
    }

    /// Whether this mapper's IRQ flag could rise within `cycles` CPU cycles
    /// with no CPU access to the mapper. Conservative: `true` may be wrong,
    /// `false` never is.
    fn irq_may_rise_within(&self, cycles: u8) -> bool {
        match self {
            Self::Mmc3(mapper) => mapper.irq_may_rise_soon(),
            Self::Fme7(mapper) => mapper.irq_may_rise_within(cycles),
            Self::Mmc5(mapper) => mapper.irq_may_rise_soon(),
            _ => false,
        }
    }

    /// How many of the next PPU dots leave [`Self::irq_pending`] unchanged
    /// while the CPU touches no register.
    fn irq_quiet_dots(&self) -> u32 {
        match self {
            Self::Mmc3(mapper) => mapper.irq_quiet_dots(),
            Self::Fme7(mapper) => mapper.irq_quiet_dots(),
            Self::Mmc5(mapper) => mapper.irq_quiet_dots(),
            _ => u32::MAX,
        }
    }

    /// Whether [`Self::on_ppu_dot`] or [`Self::take_chr_bg_dirty`] can do
    /// anything for this mapper. Must list every variant those two handle.
    #[must_use]
    fn has_ppu_dot_hooks(&self) -> bool {
        matches!(self, Self::Mmc3(_) | Self::Fme7(_) | Self::Mmc5(_))
    }

    /// [`Self::on_ppu_dot`] for each of dots `first..=last` of `scanline`.
    fn on_ppu_dot_span(&mut self, span: DotSpan, rendering_enabled: bool, ppu_ctrl: u8) {
        let DotSpan {
            scanline,
            first,
            last,
        } = span;
        match self {
            Self::Mmc3(mapper) => {
                mapper.on_ppu_dot_span(scanline, first, last, rendering_enabled, ppu_ctrl);
            }
            Self::Fme7(mapper) => {
                mapper.on_ppu_dot_span(scanline, first, last, rendering_enabled, ppu_ctrl);
            }
            Self::Mmc5(mapper) => {
                mapper.on_ppu_dot_span(scanline, first, last, rendering_enabled, ppu_ctrl);
            }
            _ => {}
        }
    }

    /// Whether the next [`Self::on_ppu_dot`] with this `ppu_ctrl` makes
    /// [`Self::take_chr_bg_dirty`] true. The core then steps that dot alone,
    /// so the CHR re-sync lands right after it, as in the per-dot loop.
    fn dot_hook_flips_chr(&self, ppu_ctrl: u8) -> bool {
        match self {
            Self::Mmc5(mapper) => mapper.sprite_latch_flips(ppu_ctrl),
            _ => false,
        }
    }

    fn on_ppu_dot(&mut self, scanline: u16, dot: u16, rendering_enabled: bool, ppu_ctrl: u8) {
        match self {
            Self::Mmc3(mapper) => mapper.on_ppu_dot(scanline, dot, rendering_enabled, ppu_ctrl),
            Self::Fme7(mapper) => mapper.on_ppu_dot(scanline, dot, rendering_enabled, ppu_ctrl),
            Self::Mmc5(mapper) => mapper.on_ppu_dot(scanline, dot, rendering_enabled, ppu_ctrl),
            _ => {}
        }
    }

    /// Whether this mapper exposes CPU-visible registers/RAM in the
    /// `$5000..=$5FFF` expansion window (MMC5). Gates the expansion image sync so
    /// other mappers pay no cost.
    #[must_use]
    fn has_expansion(&self) -> bool {
        matches!(self, Self::Mmc5(_))
    }

    /// Handles a CPU write to `$5000..=$5FFF`. Returns `true` when the mapper
    /// consumed it (so the core re-syncs PRG/CHR/mirroring and the expansion
    /// image); `false` for mappers without expansion registers.
    fn write_expansion(&mut self, addr: u16, value: u8) -> bool {
        match self {
            Self::Mmc5(mapper) => {
                mapper.write_expansion(addr, value);
                true
            }
            _ => false,
        }
    }

    /// Returns the byte a CPU read of `$5000..=$5FFF` observes, or `None` for
    /// write-only / unmapped addresses.
    #[must_use]
    fn expansion_read(&self, addr: u16) -> Option<u8> {
        match self {
            Self::Mmc5(mapper) => mapper.expansion_read(addr),
            _ => None,
        }
    }

    /// Applies the side effect of a CPU read of `$5000..=$5FFF` (MMC5 `$5204`
    /// clears the pending IRQ flag).
    fn on_expansion_read(&mut self, addr: u16) {
        if let Self::Mmc5(mapper) = self {
            mapper.on_expansion_read(addr);
        }
    }

    fn sync_chr_ram_from_ppu_window(&mut self, window: &[u8; CHR_8K_BYTES]) {
        match self {
            Self::Mmc1(mapper) => mapper.sync_chr_ram_from_ppu_window(window),
            Self::Cnrom(mapper) => mapper.sync_chr_ram_from_ppu_window(window),
            Self::Gxrom(mapper) => mapper.sync_chr_ram_from_ppu_window(window),
            Self::Mmc3(mapper) => mapper.sync_chr_ram_from_ppu_window(window),
            Self::ColorDreams(mapper) => mapper.sync_chr_ram_from_ppu_window(window),
            Self::Camerica(mapper) => mapper.sync_chr_ram_from_ppu_window(window),
            Self::Namco108(mapper) => mapper.sync_chr_ram_from_ppu_window(window),
            Self::Fme7(mapper) => mapper.sync_chr_ram_from_ppu_window(window),
            Self::Mmc2(mapper) => mapper.sync_chr_ram_from_ppu_window(window),
            Self::Mmc4(mapper) => mapper.sync_chr_ram_from_ppu_window(window),
            Self::Mmc5(mapper) => mapper.sync_chr_ram_from_ppu_window(window),
            _ => {}
        }
    }

    #[must_use]
    fn chr_writable(&self) -> bool {
        match self {
            Self::Mmc1(mapper) => mapper.chr_writable(),
            Self::Cnrom(mapper) => mapper.chr_writable(),
            Self::Gxrom(mapper) => mapper.chr_writable(),
            Self::Mmc3(mapper) => mapper.chr_writable(),
            Self::ColorDreams(mapper) => mapper.chr_writable(),
            Self::Camerica(mapper) => mapper.chr_writable(),
            Self::Namco108(mapper) => mapper.chr_writable(),
            Self::Fme7(mapper) => mapper.chr_writable(),
            Self::Mmc2(mapper) => mapper.chr_writable(),
            Self::Mmc4(mapper) => mapper.chr_writable(),
            Self::Mmc5(mapper) => mapper.chr_writable(),
            _ => false,
        }
    }

    fn delta_to(&self, after: &Self) -> Option<MapperDelta> {
        let kind = match (self, after) {
            (Self::Nrom(_), Self::Nrom(_)) => return None,
            (Self::Uxrom(before), Self::Uxrom(after)) => {
                let state = after.state();
                (before.state() != state).then_some(MapperDeltaKind::Uxrom(state))
            }
            (Self::Mmc1(before), Self::Mmc1(after)) => {
                let state = after.state();
                (before.state() != state).then_some(MapperDeltaKind::Mmc1(state))
            }
            (Self::Cnrom(before), Self::Cnrom(after)) => {
                let state = after.state();
                (before.state() != state).then_some(MapperDeltaKind::Cnrom(state))
            }
            (Self::Axrom(before), Self::Axrom(after)) => {
                let state = after.state();
                (before.state() != state).then_some(MapperDeltaKind::Axrom(state))
            }
            (Self::Gxrom(before), Self::Gxrom(after)) => {
                let state = after.state();
                (before.state() != state).then_some(MapperDeltaKind::Gxrom(state))
            }
            (Self::Mmc3(before), Self::Mmc3(after)) => {
                let state = after.state();
                (before.state() != state).then_some(MapperDeltaKind::Mmc3(state))
            }
            (Self::ColorDreams(before), Self::ColorDreams(after)) => {
                let state = after.state();
                (before.state() != state).then_some(MapperDeltaKind::ColorDreams(state))
            }
            (Self::Camerica(before), Self::Camerica(after)) => {
                let state = after.state();
                (before.state() != state).then_some(MapperDeltaKind::Camerica(state))
            }
            (Self::Namco108(before), Self::Namco108(after)) => {
                let state = after.state();
                (before.state() != state).then_some(MapperDeltaKind::Namco108(state))
            }
            (Self::Fme7(before), Self::Fme7(after)) => {
                let state = after.state();
                (before.state() != state).then_some(MapperDeltaKind::Fme7(state))
            }
            (Self::Mmc2(before), Self::Mmc2(after)) => {
                let state = after.state();
                (before.state() != state).then_some(MapperDeltaKind::Mmc2(state))
            }
            (Self::Mmc4(before), Self::Mmc4(after)) => {
                let state = after.state();
                (before.state() != state).then_some(MapperDeltaKind::Mmc4(state))
            }
            (Self::Mmc5(before), Self::Mmc5(after)) => {
                let state = after.state();
                (before.state() != state).then_some(MapperDeltaKind::Mmc5(state))
            }
            _ => Some(MapperDeltaKind::Replace(Some(after.clone()))),
        }?;

        Some(MapperDelta { kind })
    }

    #[must_use]
    fn snapshot_delta(&self) -> Option<MapperDelta> {
        let kind = match self {
            Self::Nrom(_) => return None,
            Self::Uxrom(mapper) => MapperDeltaKind::Uxrom(mapper.state()),
            Self::Mmc1(mapper) => MapperDeltaKind::Mmc1(mapper.state()),
            Self::Cnrom(mapper) => MapperDeltaKind::Cnrom(mapper.state()),
            Self::Axrom(mapper) => MapperDeltaKind::Axrom(mapper.state()),
            Self::Gxrom(mapper) => MapperDeltaKind::Gxrom(mapper.state()),
            Self::Mmc3(mapper) => MapperDeltaKind::Mmc3(mapper.state()),
            Self::ColorDreams(mapper) => MapperDeltaKind::ColorDreams(mapper.state()),
            Self::Camerica(mapper) => MapperDeltaKind::Camerica(mapper.state()),
            Self::Namco108(mapper) => MapperDeltaKind::Namco108(mapper.state()),
            Self::Fme7(mapper) => MapperDeltaKind::Fme7(mapper.state()),
            Self::Mmc2(mapper) => MapperDeltaKind::Mmc2(mapper.state()),
            Self::Mmc4(mapper) => MapperDeltaKind::Mmc4(mapper.state()),
            Self::Mmc5(mapper) => MapperDeltaKind::Mmc5(mapper.state()),
        };

        Some(MapperDelta { kind })
    }

    fn apply_delta(&mut self, delta: &MapperDelta, chr_window: &[u8; CHR_8K_BYTES]) {
        match &delta.kind {
            MapperDeltaKind::Uxrom(state) => {
                let Self::Uxrom(mapper) = self else {
                    debug_assert!(false, "mapper delta kind must match mapper variant");
                    return;
                };
                mapper.restore_state(*state);
            }
            MapperDeltaKind::Mmc1(state) => {
                let Self::Mmc1(mapper) = self else {
                    debug_assert!(false, "mapper delta kind must match mapper variant");
                    return;
                };
                mapper.restore_state(state.clone());
            }
            MapperDeltaKind::Cnrom(state) => {
                let Self::Cnrom(mapper) = self else {
                    debug_assert!(false, "mapper delta kind must match mapper variant");
                    return;
                };
                mapper.restore_state(*state);
            }
            MapperDeltaKind::Axrom(state) => {
                let Self::Axrom(mapper) = self else {
                    debug_assert!(false, "mapper delta kind must match mapper variant");
                    return;
                };
                mapper.restore_state(*state);
            }
            MapperDeltaKind::Gxrom(state) => {
                let Self::Gxrom(mapper) = self else {
                    debug_assert!(false, "mapper delta kind must match mapper variant");
                    return;
                };
                mapper.restore_state(*state);
            }
            MapperDeltaKind::Mmc3(state) => {
                let Self::Mmc3(mapper) = self else {
                    debug_assert!(false, "mapper delta kind must match mapper variant");
                    return;
                };
                mapper.restore_state(state.clone());
            }
            MapperDeltaKind::ColorDreams(state) => {
                let Self::ColorDreams(mapper) = self else {
                    debug_assert!(false, "mapper delta kind must match mapper variant");
                    return;
                };
                mapper.restore_state(*state);
            }
            MapperDeltaKind::Camerica(state) => {
                let Self::Camerica(mapper) = self else {
                    debug_assert!(false, "mapper delta kind must match mapper variant");
                    return;
                };
                mapper.restore_state(*state);
            }
            MapperDeltaKind::Namco108(state) => {
                let Self::Namco108(mapper) = self else {
                    debug_assert!(false, "mapper delta kind must match mapper variant");
                    return;
                };
                mapper.restore_state(*state);
            }
            MapperDeltaKind::Fme7(state) => {
                let Self::Fme7(mapper) = self else {
                    debug_assert!(false, "mapper delta kind must match mapper variant");
                    return;
                };
                mapper.restore_state(state.clone());
            }
            MapperDeltaKind::Mmc2(state) => {
                let Self::Mmc2(mapper) = self else {
                    debug_assert!(false, "mapper delta kind must match mapper variant");
                    return;
                };
                mapper.restore_state(*state);
            }
            MapperDeltaKind::Mmc4(state) => {
                let Self::Mmc4(mapper) = self else {
                    debug_assert!(false, "mapper delta kind must match mapper variant");
                    return;
                };
                mapper.restore_state(state.clone());
            }
            MapperDeltaKind::Mmc5(state) => {
                let Self::Mmc5(mapper) = self else {
                    debug_assert!(false, "mapper delta kind must match mapper variant");
                    return;
                };
                mapper.restore_state(state.clone());
            }
            MapperDeltaKind::Replace(_) => {
                debug_assert!(
                    false,
                    "replacement mapper deltas are handled by CoreSnapshot"
                );
                return;
            }
        }

        self.sync_chr_ram_from_ppu_window(chr_window);
    }
}

impl CoreSnapshot {
    /// Computes the mapper-specific delta needed to transform this snapshot into `after`.
    #[must_use]
    pub fn mapper_delta(&self, after: &Self) -> Option<MapperDelta> {
        match (&self.mapper, &after.mapper) {
            (None, None) => None,
            (Some(before), Some(after_mapper)) => before.delta_to(after_mapper).or_else(|| {
                (self.ppu.chr != after.ppu.chr && after_mapper.chr_writable())
                    .then(|| after_mapper.snapshot_delta())
                    .flatten()
            }),
            _ => Some(MapperDelta {
                kind: MapperDeltaKind::Replace(after.mapper.clone()),
            }),
        }
    }

    /// Applies a mapper-specific delta to this snapshot in-place.
    pub fn apply_mapper_delta(&mut self, delta: &MapperDelta) {
        match &delta.kind {
            MapperDeltaKind::Replace(mapper) => {
                self.mapper = mapper.clone();
            }
            _ => {
                if let Some(mapper) = self.mapper.as_mut() {
                    mapper.apply_delta(delta, &self.ppu.chr);
                } else {
                    debug_assert!(
                        false,
                        "non-replacement mapper delta requires existing mapper"
                    );
                }
            }
        }
    }
}

/// The central NES emulator state machine.
///
/// `NesCore` manages the execution of the CPU, PPU, and APU, synchronizing
/// their clocks and handling memory access between them. Host applications
/// use this struct to load ROMs, advance emulation frames, and extract
/// video/audio outputs.
///
/// ## Panics
///
/// The example below uses [`Result::unwrap`] for brevity. In a real application,
/// errors from [`NesCore::load_ines_rom`] and [`NesCore::execute`] should be
/// handled properly. Unwrapping a [`CoreError::RomLoadFailed`] or
/// [`CoreError::InvalidSpeed`] will cause a panic.
///
/// ## Examples
///
/// ```
/// use nes_core::{NesCore, Command, Button};
///
/// let mut core = NesCore::new();
/// // Load a minimal dummy ROM (normally you'd load a real .nes file)
/// let mut dummy_rom = vec![
///     0x4E, 0x45, 0x53, 0x1A, // "NES\x1A"
///     0x01, 0x01, 0x00, 0x00, // 16KB PRG, 8KB CHR, NROM
///     0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, // Padding
/// ];
/// // Append 16KB PRG ROM and 8KB CHR ROM to make it a valid cartridge
/// dummy_rom.extend(vec![0x00; 16 * 1024 + 8 * 1024]);
/// core.load_ines_rom(&dummy_rom).unwrap();
///
/// // Execute commands to drive the core
/// core.execute(Command::StepFrame).unwrap();
/// core.execute(Command::PressButton(Button::A)).unwrap();
///
/// // Extract framebuffer for rendering
/// let frame = core.framebuffer_rgba();
/// assert_eq!(frame.len(), 256 * 240 * 4);
/// ```
#[derive(Debug, Clone)]
pub struct NesCore {
    paused: bool,
    speed_permille: u16,
    scheduler: Scheduler,
    ppu: Ppu,
    ports: ControllerPorts,
    mapper: Option<LoadedMapper>,
    cheat_codes: Vec<CheatCode>,
    reset_pc: u16,
    cpu: Cpu,
    apu: Apu,
    pending_oam_dma_page: Option<u8>,
    last_cpu_trace: Option<String>,
    last_cpu_bus_trace: Vec<CpuBusAccess>,
    scratch_writes: Vec<CpuWrite>,
    scratch_mmio_reads: Vec<CpuMmioRead>,
    /// Reusable 8KB buffer for materializing banked CHR windows. Filled by
    /// [`LoadedMapper::fill_chr_window`] and immediately consumed by the PPU,
    /// so no 8KB array is ever held on the task stack or returned by value.
    chr_scratch: Box<[u8; CHR_8K_BYTES]>,
    /// The cartridge's NES 2.0 header says it has no work RAM: `$6000-$7FFF`
    /// is open bus (reads return the address high byte; writes are lost).
    prg_ram_absent: bool,
    /// APU cycles the hardware has run but the APU has not stepped yet
    /// (ADR 0017). Always empty outside the stepping commands.
    apu_deferral: ApuDeferral,
    /// PPU dots the hardware has run but the PPU (and the mapper's dot
    /// hooks) have not stepped yet (ADR 0018). Always empty outside the
    /// stepping commands.
    ppu_deferral: PpuDeferral,
}

/// Deferred PPU stepping (ADR 0018): while no PPU dot changes anything the
/// CPU can see ([`Ppu::quiet_dots`], [`LoadedMapper::irq_quiet_dots`]), the
/// core lets the PPU fall behind and steps it in one batch when the horizon
/// runs out, before any bus side effect or register image refresh, or at the
/// end of a stepping command.
#[derive(Debug, Clone, Copy, Default)]
struct PpuDeferral {
    /// Dots run by the hardware but not yet by the PPU.
    debt: u32,
    /// Dots, counted from the PPU's own position, during which deferring is
    /// safe. Zero when not yet measured.
    horizon: u32,
}

/// Deferred APU stepping (ADR 0017): while nothing the CPU can see in the
/// APU changes ([`Apu::observable_quiet_cycles`]), the core lets the APU
/// fall behind and steps it in one batch when the horizon runs out, at an
/// APU register access, or at the end of a stepping command.
#[derive(Debug, Clone, Copy, Default)]
struct ApuDeferral {
    /// Cycles run by the hardware but not yet by the APU.
    debt: u64,
    /// Cycles, counted from the APU's own position, during which deferring
    /// is safe. Zero when not yet measured.
    horizon: u64,
}

/// Errors that can occur when interacting with the [`NesCore`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CoreError {
    /// Command is not currently supported by the runtime mode.
    UnsupportedCommand,
    /// Speed value was zero.
    InvalidSpeed(u16),
    /// ROM parse/load failed.
    RomLoadFailed(RomError),
    /// CPU stepping failed.
    CpuStepFailed(CpuError),
}

impl fmt::Display for CoreError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnsupportedCommand => f.write_str("unsupported command"),
            Self::InvalidSpeed(speed) => write!(f, "invalid speed multiplier: {speed}"),
            Self::RomLoadFailed(err) => write!(f, "rom load failed: {err}"),
            Self::CpuStepFailed(err) => write!(f, "cpu step failed: {err}"),
        }
    }
}

impl core::error::Error for CoreError {}

impl NesCore {
    /// Creates a new core with power-on defaults and no loaded mapper.
    ///
    /// ## Examples
    ///
    /// ```
    /// use nes_core::NesCore;
    /// let core = NesCore::new();
    /// assert!(!core.is_paused());
    /// ```
    #[must_use]
    pub fn new() -> Self {
        Self {
            paused: false,
            speed_permille: DEFAULT_SPEED_PERMILLE,
            scheduler: Scheduler::new(),
            ppu: Ppu::new(),
            ports: ControllerPorts::default(),
            mapper: None,
            cheat_codes: Vec::new(),
            reset_pc: DEFAULT_START_PC,
            cpu: Cpu::new(DEFAULT_START_PC),
            apu: Apu::new(),
            pending_oam_dma_page: None,
            last_cpu_trace: None,
            last_cpu_bus_trace: Vec::new(),
            scratch_writes: Vec::new(),
            scratch_mmio_reads: Vec::new(),
            chr_scratch: Box::new([0; CHR_8K_BYTES]),
            prg_ram_absent: false,
            apu_deferral: ApuDeferral::default(),
            ppu_deferral: PpuDeferral::default(),
        }
    }

    /// Creates a boxed core, initializing in place on the heap.
    ///
    /// Unlike `Box::new(Self::new())`, this never materializes the ~78 KiB
    /// struct as a stack temporary, which would overflow the small main-task
    /// stacks on embedded targets (ESP32-S3 QEMU and RTOS tasks).
    ///
    /// Uses the raw allocator directly because `Box::new_uninit()` miscomputes
    /// layout sizes for large types on the ESP toolchain.
    #[must_use]
    pub fn new_boxed() -> alloc::boxed::Box<Self> {
        unsafe {
            let layout = alloc::alloc::Layout::new::<Self>();
            let ptr = alloc::alloc::alloc(layout) as *mut Self;
            assert!(!ptr.is_null(), "NesCore allocation failed");
            // Initialize field by field. The individual constructor
            // temporaries (Scheduler, Ppu, Cpu, Apu) are small enough for
            // the stack; only the aggregate 78 KiB struct must avoid it.
            core::ptr::write(&mut (*ptr).paused, false);
            core::ptr::write(&mut (*ptr).speed_permille, DEFAULT_SPEED_PERMILLE);
            core::ptr::write(&mut (*ptr).scheduler, Scheduler::new());
            core::ptr::write(&mut (*ptr).ppu, Ppu::new());
            core::ptr::write(&mut (*ptr).ports, ControllerPorts::default());
            core::ptr::write(&mut (*ptr).mapper, None);
            core::ptr::write(&mut (*ptr).cheat_codes, Vec::new());
            core::ptr::write(&mut (*ptr).reset_pc, DEFAULT_START_PC);
            core::ptr::write(&mut (*ptr).cpu, Cpu::new(DEFAULT_START_PC));
            core::ptr::write(&mut (*ptr).apu, Apu::new());
            core::ptr::write(&mut (*ptr).pending_oam_dma_page, None);
            core::ptr::write(&mut (*ptr).last_cpu_trace, None);
            core::ptr::write(&mut (*ptr).last_cpu_bus_trace, Vec::new());
            core::ptr::write(&mut (*ptr).scratch_writes, Vec::new());
            core::ptr::write(&mut (*ptr).scratch_mmio_reads, Vec::new());
            core::ptr::write(&mut (*ptr).prg_ram_absent, false);
            core::ptr::write(&mut (*ptr).apu_deferral, ApuDeferral::default());
            core::ptr::write(&mut (*ptr).ppu_deferral, PpuDeferral::default());
            // 8 KiB zeroed box via raw allocator (manual layout).
            let chr_size = CHR_8K_BYTES * core::mem::size_of::<u8>();
            let chr_layout =
                alloc::alloc::Layout::from_size_align(chr_size, 1).expect("chr layout");
            let chr_ptr = alloc::alloc::alloc(chr_layout);
            assert!(!chr_ptr.is_null(), "chr_scratch allocation failed");
            core::ptr::write_bytes(chr_ptr, 0, chr_size);
            core::ptr::write(
                &mut (*ptr).chr_scratch,
                alloc::boxed::Box::from_raw(chr_ptr as *mut [u8; CHR_8K_BYTES]),
            );
            alloc::boxed::Box::from_raw(ptr)
        }
    }

    /// Returns whether stepping is currently paused.
    #[must_use]
    pub fn is_paused(&self) -> bool {
        self.paused
    }

    /// Returns current speed multiplier in permille (`1000 == 1.0x`).
    #[must_use]
    pub const fn speed_permille(&self) -> u16 {
        self.speed_permille
    }

    /// Returns total CPU cycles observed by the scheduler.
    #[must_use]
    pub fn total_cycles(&self) -> u64 {
        self.scheduler.total_cycles()
    }

    /// Returns current controller bitfield.
    #[must_use]
    pub fn controller_bits(&self) -> u8 {
        self.ports.controllers[0].bits
    }

    /// Returns current controller bitfield for player 2.
    #[must_use]
    pub fn controller2_bits(&self) -> u8 {
        self.ports.controllers[1].bits
    }

    /// Loads raw bytes directly into the CPU's memory image.
    ///
    /// This bypasses standard cartridge loading and mapper interception, allowing
    /// you to construct synthetic memory environments. It is extremely useful for
    /// writing isolated instruction tests, executing headless machine code snippets,
    /// or bootstrapping a minimal runtime without needing a full `.nes` file header.
    ///
    /// When writing into PRG space (`>= 0x8000`), any previously active mapper state
    /// is intentionally cleared and the default reset vector is reset. This guarantees
    /// that raw memory execution semantics remain explicitly predictable.
    ///
    /// ## Examples
    ///
    /// ```
    /// use nes_core::{NesCore, Command};
    ///
    /// let mut core = NesCore::new();
    /// // Load a simple program: LDA #$42
    /// core.load_cpu_bytes(0xC000, &[0xA9, 0x42]);
    ///
    /// // Execute a single instruction
    /// core.execute(Command::StepCpu).unwrap();
    ///
    /// // The accumulator should now hold the loaded literal
    /// assert_eq!(core.cpu_a(), 0x42);
    /// ```
    pub fn load_cpu_bytes(&mut self, start: u16, bytes: &[u8]) {
        if start >= 0x8000 {
            self.mapper = None;
            self.reset_pc = DEFAULT_START_PC;
        }
        self.cpu.load_bytes(start, bytes);
    }

    /// Returns CPU program counter.
    #[must_use]
    pub fn cpu_pc(&self) -> u16 {
        self.cpu.pc()
    }

    /// Returns CPU accumulator.
    #[must_use]
    pub fn cpu_a(&self) -> u8 {
        self.cpu.a()
    }

    /// Returns CPU X register.
    #[must_use]
    pub fn cpu_x(&self) -> u8 {
        self.cpu.x()
    }

    /// Enables or disables CPU trace generation.
    ///
    /// Defaults to `true` in debug builds and `false` in release builds.
    /// Override to `true` in release if you need the disassembly view (debugger,
    /// step-cpu UI), or to `false` in debug for throughput profiling.
    pub fn set_trace_enabled(&mut self, enabled: bool) {
        self.cpu.set_trace_enabled(enabled);
    }

    /// Returns last executed instruction trace string, if any.
    #[must_use]
    pub fn last_cpu_trace(&self) -> Option<&str> {
        self.last_cpu_trace.as_deref()
    }

    /// Returns CPU register snapshot.
    #[must_use]
    pub fn cpu_snapshot(&self) -> CpuSnapshot {
        self.cpu.snapshot()
    }

    /// Returns last instruction's bus access trace entries.
    #[must_use]
    pub fn last_cpu_bus_trace(&self) -> &[CpuBusAccess] {
        &self.last_cpu_bus_trace
    }

    /// Reads CPU-visible memory with MMIO-aware behavior.
    #[must_use]
    pub fn read_memory(&self, addr: u16) -> u8 {
        match addr {
            0x2002 => self.ppu.status(),
            0x2004 => self.ppu.peek_oam_data_for_cpu_read(),
            0x2007 => self.ppu.peek_data_for_cpu_read(),
            0x4015 => self.apu.peek_status(),
            0x4016 => self.ports.controller_port_sample(Player::One),
            0x4017 => self.ports.controller_port_sample(Player::Two),
            _ => self.cpu.read_byte(addr),
        }
    }

    /// Reads `$4015` APU status and mirrors the result into CPU memory.
    pub fn read_apu_status(&mut self) -> u8 {
        let status = self.apu.read_status();
        self.cpu.write_byte(0x4015, status);
        status
    }

    /// Returns the currently configured cheat codes.
    #[must_use]
    pub fn cheat_codes(&self) -> &[CheatCode] {
        &self.cheat_codes
    }

    /// Adds one cheat code and reapplies PRG mappings immediately.
    ///
    /// # Errors
    ///
    /// Returns [`CheatCodeError`] when the code string is not a valid NES
    /// cheat code.
    pub fn add_cheat_code(&mut self, raw: &str) -> Result<CheatCode, CheatCodeError> {
        let code: CheatCode = raw.parse()?;
        self.cheat_codes.push(code.clone());
        if self.mapper.is_some() {
            self.sync_mapper_prg_window();
        }
        Ok(code)
    }

    /// Removes all configured cheat codes and restores the mapper PRG view.
    pub fn clear_cheat_codes(&mut self) {
        if self.cheat_codes.is_empty() {
            return;
        }
        self.cheat_codes.clear();
        if self.mapper.is_some() {
            self.sync_mapper_prg_window();
        }
    }

    /// Writes to CPU bus then applies mapped side-effects immediately.
    pub fn write_cpu_bus(&mut self, addr: u16, value: u8) {
        self.cpu.write_byte(addr, value);
        self.apply_cpu_write_side_effect(addr, value);
        self.sync_ppu_register_image();
    }

    /// Returns PPU frame counter.
    #[must_use]
    pub fn ppu_frame_counter(&self) -> u64 {
        self.ppu.frame_counter()
    }

    /// Returns current PPU scanline.
    #[must_use]
    pub fn ppu_scanline(&self) -> u16 {
        self.ppu.scanline()
    }

    /// Returns current PPU dot.
    #[must_use]
    pub fn ppu_dot(&self) -> u16 {
        self.ppu.dot()
    }

    /// Returns total PPU cycles from scheduler.
    #[must_use]
    pub fn ppu_total_cycles(&self) -> u64 {
        self.scheduler.ppu_cycles()
    }

    /// Returns total APU cycles from scheduler.
    #[must_use]
    pub fn apu_total_cycles(&self) -> u64 {
        self.scheduler.apu_cycles()
    }

    /// Returns APU quarter-frame tick counter.
    #[must_use]
    pub fn apu_quarter_frame_ticks(&self) -> u64 {
        self.apu.quarter_frame_ticks()
    }

    /// Returns APU half-frame tick counter.
    #[must_use]
    pub fn apu_half_frame_ticks(&self) -> u64 {
        self.apu.half_frame_ticks()
    }

    /// Returns whether any APU IRQ source is pending.
    #[must_use]
    pub fn apu_irq_pending(&self) -> bool {
        self.apu.irq_pending()
    }

    /// Returns whether DMC IRQ is pending.
    #[must_use]
    pub fn apu_dmc_irq_pending(&self) -> bool {
        self.apu.dmc_irq_pending()
    }

    /// Returns remaining DMC sample bytes.
    #[must_use]
    pub fn apu_dmc_bytes_remaining(&self) -> u16 {
        self.apu.dmc_bytes_remaining()
    }

    /// Returns DMC memory fetch count.
    #[must_use]
    pub fn apu_dmc_fetch_count(&self) -> u64 {
        self.apu.dmc_fetch_count()
    }

    /// Returns pulse timer reloads for debug/metrics inspection.
    #[must_use]
    pub fn apu_pulse_timer_reloads(&self) -> (u16, u16) {
        self.apu.pulse_timer_reloads()
    }

    /// Reads one OAM byte by index.
    #[must_use]
    pub fn ppu_oam_byte(&self, index: u8) -> u8 {
        self.ppu.oam_byte(index)
    }

    /// Returns target frames-per-second as milli-Hz.
    #[must_use]
    pub fn fps_milli(&self) -> u32 {
        BASE_FPS_MILLI.saturating_mul(self.speed_permille as u32) / DEFAULT_SPEED_PERMILLE as u32
    }

    /// Returns a freshly allocated RGBA framebuffer snapshot.
    #[must_use]
    pub fn framebuffer_rgba(&self) -> Vec<u8> {
        let mut frame = vec![0_u8; FRAME_RGBA_BYTES];
        self.fill_framebuffer_rgba(&mut frame);
        frame
    }

    /// Writes current RGBA framebuffer into caller-provided buffer.
    pub fn fill_framebuffer_rgba(&self, frame: &mut [u8]) {
        self.ppu.render_rgba(frame);
    }

    /// Writes the current framebuffer into a caller-provided RGB565 buffer
    /// (`FRAME_WIDTH * FRAME_HEIGHT` pixels, 5-6-5 bits each).
    ///
    /// This is the tiny-display counterpart to
    /// [`NesCore::fill_framebuffer_rgba`]: the same palette indices expanded
    /// through the same palette, so the two outputs always agree, but the
    /// buffer is half the size (120 KiB) and already in the pixel format most
    /// SPI TFT controllers consume.
    pub fn fill_framebuffer_rgb565(&self, frame: &mut [u16]) {
        self.ppu.render_rgb565(frame);
    }

    /// Drains one host-frame-sized audio chunk (`AUDIO_CHUNK_SAMPLES`).
    #[must_use]
    pub fn audio_chunk_i16(&mut self) -> Vec<i16> {
        let mut buffer = vec![0; AUDIO_CHUNK_SAMPLES];
        self.fill_audio_chunk_i16(&mut buffer);
        buffer
    }

    /// Fills caller-provided audio buffer with drained APU samples.
    pub fn fill_audio_chunk_i16(&mut self, samples: &mut [i16]) {
        self.apu.fill_samples(samples, self.paused);
    }

    /// Returns a compact hash of emulation state for regression checks.
    #[must_use]
    pub fn state_hash(&self) -> u64 {
        let paused = if self.paused { 1_u64 } else { 0_u64 };
        let cpu = self.cpu.snapshot();
        paused
            ^ self.scheduler.cpu_cycles().rotate_left(13)
            ^ self.scheduler.ppu_cycles().rotate_left(29)
            ^ self.scheduler.apu_cycles().rotate_left(47)
            ^ (self.speed_permille as u64).rotate_left(3)
            ^ (self.ports.controllers[0].bits as u64).rotate_left(7)
            ^ (self.ports.controllers[1].bits as u64).rotate_left(27)
            ^ ((if self.ports.controller_strobe {
                1_u64
            } else {
                0_u64
            })
            .rotate_left(15))
            ^ (self.ports.controllers[0].shift as u64).rotate_left(21)
            ^ (self.ports.controllers[1].shift as u64).rotate_left(33)
            ^ (cpu.pc as u64).rotate_left(19)
            ^ (cpu.a as u64).rotate_left(23)
            ^ (cpu.x as u64).rotate_left(31)
            ^ (cpu.y as u64).rotate_left(37)
            ^ (cpu.status as u64).rotate_left(41)
            ^ self.ppu.frame_counter().rotate_left(11)
            ^ (self.ppu.status() as u64).rotate_left(17)
            ^ self.apu.total_cycles().rotate_left(59)
            ^ self.apu.quarter_frame_ticks().rotate_left(5)
            ^ self.apu.half_frame_ticks().rotate_left(9)
            ^ ((if self.apu.irq_pending() { 1_u64 } else { 0_u64 }).rotate_left(57))
            ^ self.cheat_code_hash_component().rotate_left(25)
            ^ self.mapper_hash_component().rotate_left(53)
    }

    /// Captures full core save-state snapshot.
    /// Creates a complete snapshot of the emulation state for save states or rollback.
    ///
    /// ## Examples
    ///
    /// ```
    /// use nes_core::NesCore;
    /// let core = NesCore::new();
    /// let snap = core.save_state();
    /// ```
    #[must_use]
    pub fn save_state(&self) -> CoreSnapshot {
        CoreSnapshot {
            paused: self.paused,
            speed_permille: self.speed_permille,
            controller_bits: self.ports.controllers[0].bits,
            controller2_bits: self.ports.controllers[1].bits,
            scheduler: self.scheduler.snapshot(),
            ppu: self.ppu.snapshot(),
            apu: self.apu.snapshot(),
            cpu: self.cpu.snapshot(),
            controller_strobe: self.ports.controller_strobe,
            controller_shift: self.ports.controllers[0].shift,
            controller2_shift: self.ports.controllers[1].shift,
            pending_oam_dma_page: self.pending_oam_dma_page,
            mapper: self.mapper.clone(),
            cheat_codes: self.cheat_codes.clone(),
            reset_pc: self.reset_pc,
        }
    }

    /// Restores full core save-state snapshot.
    /// Restores the emulator from a previously created [`CoreSnapshot`].
    ///
    /// ## Examples
    ///
    /// ```
    /// use nes_core::NesCore;
    /// let mut core = NesCore::new();
    /// let snap = core.save_state();
    /// core.load_state(&snap);
    /// ```
    pub fn load_state(&mut self, snapshot: &CoreSnapshot) {
        self.paused = snapshot.paused;
        self.speed_permille = snapshot.speed_permille;
        self.ports.controllers[0].bits = snapshot.controller_bits;
        self.ports.controllers[1].bits = snapshot.controller2_bits;
        self.scheduler.restore(snapshot.scheduler);
        self.ppu.restore(snapshot.ppu.clone());
        self.apu.restore(snapshot.apu.clone());
        self.cpu.restore(snapshot.cpu);
        self.ports.controller_strobe = snapshot.controller_strobe;
        self.ports.controllers[0].shift = snapshot.controller_shift;
        self.ports.controllers[1].shift = snapshot.controller2_shift;
        self.pending_oam_dma_page = snapshot.pending_oam_dma_page;
        self.mapper = snapshot.mapper.clone();
        self.cheat_codes = snapshot.cheat_codes.clone();
        self.reset_pc = snapshot.reset_pc;
        self.sync_mapper_prg_window();
        self.sync_mapper_chr_window();
        self.sync_mapper_mirroring();
        self.sync_mapper_exram_image();
        self.sync_mapper_expansion_image();
        self.sync_ppu_register_image();
        self.last_cpu_trace = None;
        self.last_cpu_bus_trace.clear();
        self.scratch_writes.clear();
    }

    /// Replays a command stream identically on this core.
    ///
    /// Useful for recording and reproducing macros or input sequences.
    ///
    /// # Errors
    ///
    /// Propagates the first command execution failure.
    ///
    /// ## Examples
    ///
    /// ```
    /// use nes_core::{NesCore, Command};
    /// let mut core = NesCore::new();
    /// // Normally, you'd load a ROM first:
    /// // core.load_ines_rom(&rom_bytes).unwrap();
    /// // core.replay(&[Command::StepFrame, Command::StepFrame]).unwrap();
    /// ```
    pub fn replay(&mut self, commands: &[Command]) -> Result<(), CoreError> {
        for command in commands {
            self.execute(*command)?;
        }
        Ok(())
    }

    /// Parses and loads an iNES format ROM from bytes.
    ///
    /// This sets up the internal mapper and memory mappings, preparing the
    /// emulator to execute code.
    ///
    /// # Errors
    ///
    /// Returns [`CoreError::RomLoadFailed`] when parsing or mapper validation fails.
    ///
    /// # Examples
    ///
    /// ```
    /// use nes_core::{NesCore, Command};
    ///
    /// let mut core = NesCore::new();
    ///
    /// // Construct a minimal 16-byte iNES header for a 16KB PRG ROM (NROM)
    /// let mut rom = vec![
    ///     0x4E, 0x45, 0x53, 0x1A, // "NES\x1A"
    ///     0x01,                   // 1x 16KB PRG
    ///     0x00,                   // 0x 8KB CHR (Uses CHR-RAM)
    ///     0x00, 0x00, 0x00, 0x00, // Flags
    ///     0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    /// ];
    ///
    /// // Append the actual PRG ROM bytes
    /// rom.extend(vec![0x00; 16 * 1024]);
    ///
    /// // Load the constructed ROM
    /// let info = core.load_ines_rom(&rom).unwrap();
    /// assert_eq!(info.mapper_id, 0);
    /// assert_eq!(info.prg_rom_bytes, 16 * 1024);
    /// ```
    pub fn load_ines_rom(&mut self, rom_bytes: &[u8]) -> Result<RomLoadInfo, CoreError> {
        let rom = parse_ines(rom_bytes).map_err(CoreError::RomLoadFailed)?;
        let mapper = self.build_mapper(&rom)?;
        self.mapper = Some(mapper);
        self.prg_ram_absent = rom.prg_ram_bytes == Some(0);
        if self.prg_ram_absent {
            for addr in 0x6000..=0x7FFF_u16 {
                self.cpu.write_byte(addr, Self::open_bus_byte(addr));
            }
        }
        self.ppu.load_cartridge(rom.chr_rom, rom.mirroring);
        self.sync_mapper_prg_window();
        self.sync_mapper_chr_window();
        self.sync_mapper_mirroring();
        self.sync_mapper_exram_image();
        self.sync_mapper_expansion_image();

        let reset_pc = {
            let lo = self.cpu.read_byte(0xFFFC);
            let hi = self.cpu.read_byte(0xFFFD);
            let pc = u16::from_le_bytes([lo, hi]);
            if pc == 0 { 0x8000 } else { pc }
        };
        self.reset_pc = reset_pc;

        self.paused = false;
        self.ports.controllers = [ControllerState::default(); 2];
        self.ports.controller_strobe = false;
        self.scheduler.reset();
        self.ppu.reset();
        self.apu.reset();
        self.cpu.reset(reset_pc);
        self.pending_oam_dma_page = None;
        self.sync_ppu_register_image();
        self.last_cpu_trace = None;
        self.last_cpu_bus_trace.clear();
        self.scratch_writes.clear();

        Ok(RomLoadInfo {
            mapper_id: rom.mapper_id,
            prg_rom_bytes: rom.prg_rom.len(),
            reset_pc,
        })
    }

    /// Executes a single control or input command.
    ///
    /// This is the primary way to step the emulator forward, reset it,
    /// or pass inputs. See [`Command`] for available actions.
    ///
    /// # Errors
    ///
    /// Returns a [`CoreError`] when command preconditions fail or stepping fails.
    ///
    /// ## Examples
    ///
    /// ```
    /// use nes_core::{NesCore, Command, Button};
    /// let mut core = NesCore::new();
    /// // Normally you load a ROM first before stepping, but we can safely press buttons
    /// core.execute(Command::PressButton(Button::A)).unwrap();
    /// ```
    pub fn execute(&mut self, command: Command) -> Result<(), CoreError> {
        let (player, bits) = match command {
            Command::SetControllerState(bits) => (Player::One, bits),
            Command::SetController2State(bits) => (Player::Two, bits),
            Command::PressButton(button) => (
                Player::One,
                self.ports.controllers[0].bits | button.bit_mask(),
            ),
            Command::PressButton2(button) => (
                Player::Two,
                self.ports.controllers[1].bits | button.bit_mask(),
            ),
            Command::ReleaseButton(button) => (
                Player::One,
                self.ports.controllers[0].bits & !button.bit_mask(),
            ),
            Command::ReleaseButton2(button) => (
                Player::Two,
                self.ports.controllers[1].bits & !button.bit_mask(),
            ),
            Command::Pause => {
                self.paused = true;
                return Ok(());
            }
            Command::Resume => {
                self.paused = false;
                return Ok(());
            }
            Command::Reset => {
                self.reset_runtime();
                return Ok(());
            }
            Command::PowerCycle => {
                self.reset_runtime();
                self.speed_permille = DEFAULT_SPEED_PERMILLE;
                return Ok(());
            }
            Command::StepCpu => {
                let result = self.step_single_instruction(ImageRefresh::Always);
                self.catch_up_hardware();
                result?;
                return Ok(());
            }
            Command::StepScanline => {
                let result = self.step_until_next_scanline();
                self.catch_up_hardware();
                return result;
            }
            Command::StepFrame => {
                let result = self.step_until_next_frame();
                self.catch_up_hardware();
                return result;
            }
            Command::SetSpeed(speed) => {
                if speed == 0 {
                    return Err(CoreError::InvalidSpeed(speed));
                }
                self.speed_permille = speed;
                return Ok(());
            }
        };

        self.ports.set_controller_bits(bits, player);
        self.sync_ppu_register_image();
        Ok(())
    }

    /// Executes a readonly query against current state.
    /// Performs a non-mutating query against the emulator state.
    ///
    /// Useful for extracting out-of-band information, like [`EmulatorState`]
    /// or reading mapped memory addresses without modifying cycles.
    #[must_use]
    pub fn query(&self, query: CoreQuery) -> QueryResult {
        match query {
            CoreQuery::EmulatorState => QueryResult::EmulatorState(EmulatorState {
                paused: self.paused,
                speed_permille: self.speed_permille,
                controller_bits: self.ports.controllers[0].bits,
                controller2_bits: self.ports.controllers[1].bits,
            }),
            CoreQuery::Registers => QueryResult::Registers(Box::new(self.cpu.snapshot())),
            CoreQuery::Memory(addr) => QueryResult::Memory(self.read_memory(addr)),
            CoreQuery::FpsMilli => QueryResult::FpsMilli(self.fps_milli()),
            CoreQuery::PpuFrameCounter => QueryResult::PpuFrameCounter(self.ppu.frame_counter()),
        }
    }

    ///
    /// Returns the instruction's cycles if it was pure: it changed nothing
    /// but CPU registers (no store, stack or register access, interrupt or
    /// `CLI`), so from the same CPU registers it would do exactly the same
    /// again. DMC DMA stalls are not part of the count.
    fn step_single_instruction(&mut self, refresh: ImageRefresh) -> Result<Option<u8>, CoreError> {
        // Sync before the CPU step so reads during execution see current PPU/APU state,
        // but only when the instruction can read the image: the sync needs the PPU
        // caught up. No post-step sync is needed: nothing reads the image between
        // iterations.
        let refreshed = refresh == ImageRefresh::Always || self.cpu.next_may_access_registers();
        if refreshed {
            self.refresh_register_images();
        }
        let sp_before = self.cpu.sp();
        // The 6502 polls IRQ against the `I` flag as it was before `CLI`,
        // `SEI` and `PLP` change it (their effect is delayed one instruction);
        // every other instruction, `RTI` included, polls the updated flag.
        let opcode = self.cpu.read_byte(self.cpu.pc());
        let i_before = self.cpu.interrupt_disable();
        // With `I` set before and after, the poll result cannot matter, so
        // the hardware runs in one burst; otherwise it stops on the
        // next-to-last cycle to sample the IRQ line.
        let irq_may_be_taken = !i_before || matches!(opcode, 0x28 | 0x40 | 0x58 | 0x78);
        let registers = self.cpu.registers();
        // The CPU runs the whole instruction against the register image taken
        // above, then the hardware catches up cycle by cycle. A `$2002` or
        // `$4015` read that the hardware shows should have seen another value
        // re-runs the instruction from the same registers with that value pinned to its
        // bus cycle; the replay resumes at that cycle, as nothing before it
        // changes (see `nes-proof/src/status_read_rerun.rs`).
        let mut resume_cycle = 1_u8;
        let mut pure_cycles = None;
        let mut poll = InterruptPoll::default();
        loop {
            let (trace, cpu_cycles) = self.cpu.step_with_trace_and_cycles().map_err(|error| {
                // The command ends here, so leave the images fresh.
                self.refresh_register_images();
                CoreError::CpuStepFailed(error)
            })?;
            // When trace is disabled, `trace` is an empty String (no heap alloc) and
            // the bus_trace Vec is empty — skip the Option wrap and swap entirely.
            if trace.is_empty() {
                self.last_cpu_trace = None;
            } else {
                self.last_cpu_trace = Some(trace);
                self.last_cpu_bus_trace.clear();
                self.cpu.swap_bus_trace(&mut self.last_cpu_bus_trace);
            }

            if !self.cpu.has_bus_side_effects() {
                if !refreshed && opcode != 0x58 && !self.cpu.touched_memory_or_registers() {
                    pure_cycles = Some(cpu_cycles);
                }
                poll = self.run_side_effect_free_cycles(
                    cpu_cycles,
                    Self::interrupt_poll_cycle(opcode, cpu_cycles),
                    irq_may_be_taken,
                );
                break;
            }

            let mut writes = core::mem::take(&mut self.scratch_writes);
            writes.clear();
            self.cpu.swap_writes(&mut writes);

            let mut mmio_reads = core::mem::take(&mut self.scratch_mmio_reads);
            mmio_reads.clear();
            self.cpu.swap_mmio_reads(&mut mmio_reads);

            let outcome = self.replay_cpu_bus_side_effects(
                InstructionCycles {
                    total: cpu_cycles,
                    poll: Self::interrupt_poll_cycle(opcode, cpu_cycles),
                },
                &writes,
                &mmio_reads,
                irq_may_be_taken,
                resume_cycle,
                &mut poll,
            );
            self.scratch_writes = writes;
            self.scratch_mmio_reads = mmio_reads;
            match outcome {
                ReplayOutcome::Done => break,
                ReplayOutcome::Rerun { bus_cycle, value } => {
                    self.cpu.restore_registers(registers);
                    self.cpu.set_read_override(bus_cycle, value);
                    resume_cycle = bus_cycle;
                }
            }
        }
        if resume_cycle > 1 {
            self.cpu.clear_read_overrides();
        }

        // An NMI edge after the poll point waits for the next instruction.
        let mut nmi_seen = poll.nmi;
        if let Some(page) = self.pending_oam_dma_page.take() {
            self.run_oam_dma(page);
            nmi_seen = true;
        }
        if opcode == 0x00 {
            // BRK polled only at its hijack point (see
            // `interrupt_poll_cycle`): an NMI seen there takes over the
            // vector fetch; it never runs an interrupt right after itself.
            if nmi_seen && self.ppu.take_nmi_pending() {
                self.cpu.hijack_brk_to_nmi();
            }
        } else if nmi_seen && self.ppu.take_nmi_pending() {
            self.cpu.service_nmi();
            self.advance_hardware_cycles(INTERRUPT_SEQUENCE_CYCLES);
            return Ok(None);
        } else if poll.irq && !Self::polled_interrupt_disable(opcode, i_before, &self.cpu) {
            self.run_irq_sequence();
            return Ok(None);
        }
        // Pushes and pulls are the only instructions left to rule out, and
        // each moves the stack pointer.
        Ok(pure_cycles.filter(|_| self.cpu.sp() == sp_before))
    }

    /// The 7-cycle IRQ sequence. An NMI the CPU sees by cycle
    /// [`INTERRUPT_HIJACK_CYCLE`] (before the vector fetch) hijacks it: the
    /// CPU pushes the same state but fetches the NMI vector, and the IRQ is
    /// lost unless its line is still high afterwards. A later NMI waits for
    /// the handler's first instruction, as no interrupt is polled at the end
    /// of an interrupt sequence.
    fn run_irq_sequence(&mut self) {
        self.advance_hardware_cycles(u64::from(INTERRUPT_HIJACK_CYCLE - 1));
        let poll = self.advance_cycle_polling_interrupts(false);
        self.advance_hardware_cycles(INTERRUPT_SEQUENCE_CYCLES - u64::from(INTERRUPT_HIJACK_CYCLE));
        if poll.nmi && self.ppu.take_nmi_pending() {
            self.cpu.service_nmi();
        } else {
            self.cpu.enter_irq();
        }
    }

    /// The bus cycle during which the CPU polls IRQ and NMI for the
    /// instruction `opcode` that ran `cycles` cycles: the next-to-last one,
    /// except for a taken branch that stays on its page (3 cycles), which
    /// polls during its operand fetch and not again, so an interrupt that
    /// arrives in its last two cycles waits one more instruction (blargg
    /// `cpu_interrupts_v2` 5-branch_delays_irq). A page-crossing branch
    /// polls again in its fix-up cycle, the usual next-to-last one.
    fn interrupt_poll_cycle(opcode: u8, cycles: u8) -> u8 {
        let is_branch = opcode & 0x1F == 0x10;
        if is_branch && cycles == 3 {
            1
        } else if opcode == 0x00 {
            INTERRUPT_HIJACK_CYCLE
        } else {
            cycles.saturating_sub(1)
        }
    }

    /// The `I` flag the 6502 sees when it polls IRQ during the instruction
    /// `opcode`: the old value for `CLI` (`$58`), `SEI` (`$78`) and `PLP`
    /// (`$28`), the current one otherwise.
    fn polled_interrupt_disable(opcode: u8, i_before: bool, cpu: &Cpu) -> bool {
        match opcode {
            0x58 | 0x78 | 0x28 => i_before,
            _ => cpu.interrupt_disable(),
        }
    }

    /// Level of the CPU IRQ line (APU frame/DMC or mapper IRQ).
    fn irq_line(&self) -> bool {
        self.apu.irq_pending() || self.mapper_irq_pending()
    }

    /// See [`LoadedMapper::irq_may_rise_within`] and
    /// [`Apu::irq_may_rise_within`].
    fn irq_may_rise_within(&mut self, cycles: u8) -> bool {
        self.apu_irq_may_rise_within(cycles)
            || (self.ppu_events_may_fall_within(cycles)
                && self
                    .mapper
                    .as_ref()
                    .is_some_and(|mapper| mapper.irq_may_rise_within(cycles)))
    }

    /// [`Ppu::nmi_may_rise_within`] for the hardware's position.
    fn nmi_may_rise_within(&mut self, cycles: u8) -> bool {
        self.ppu_events_may_fall_within(cycles) && self.ppu.nmi_may_rise_within(cycles)
    }

    /// Whether the next `cycles` CPU cycles could leave the PPU horizon. If
    /// so the PPU is caught up first, so the caller can ask it (or the
    /// mapper) directly; if not, no PPU or mapper event is in reach.
    fn ppu_events_may_fall_within(&mut self, cycles: u8) -> bool {
        let PpuDeferral { debt, horizon } = self.ppu_deferral;
        if debt > 0 && debt + 3 * u32::from(cycles) <= horizon {
            return false;
        }
        self.flush_ppu();
        true
    }

    fn step_until_next_scanline(&mut self) -> Result<(), CoreError> {
        let start_scanline = self.ppu.scanline();
        while self.ppu.scanline() == start_scanline {
            let _ = self.step_single_instruction(ImageRefresh::Always)?;
            self.flush_ppu();
        }
        Ok(())
    }

    fn step_until_next_frame(&mut self) -> Result<(), CoreError> {
        let start_frame = self.ppu.frame_counter();
        // The frame counter only moves on the pre-render line, which is never
        // deferred (`Ppu::quiet_dots`), so the lagging PPU answers this.
        let mut idle_loop: Option<LoopHead> = None;
        while self.ppu.frame_counter() == start_frame {
            // The image stays readable after the command
            // (`NesCore::read_memory`) as the last instruction saw it. That
            // instruction starts on the pre-render line: earlier ones are too
            // short to reach the end of it, except the `$4014` writes, which
            // refresh the image anyway.
            let refresh = if self.ppu.scanline() == PRE_RENDER_SCANLINE {
                ImageRefresh::Always
            } else {
                ImageRefresh::WhenRead
            };
            let pc = self.cpu.pc();
            let Some(cycles) = self.step_single_instruction(refresh)? else {
                idle_loop = None;
                continue;
            };
            if let Some(LoopHead { round_cycles, .. }) = &mut idle_loop {
                *round_cycles += u64::from(cycles);
            }
            if self.cpu.pc() <= pc {
                let registers = self.cpu.registers();
                if let Some(head) = idle_loop.take_if(|head| head.registers == registers) {
                    self.skip_idle_loop(head.round_cycles);
                } else {
                    idle_loop = Some(LoopHead {
                        registers,
                        round_cycles: 0,
                    });
                }
            }
        }
        Ok(())
    }

    /// Runs whole rounds of an idle loop (`JMP` to itself, or polling a RAM
    /// flag until the NMI handler sets it) without executing them, as many as
    /// fit before the next hardware event (ADR 0018).
    ///
    /// The caller has seen one round of `period` cycles made of pure
    /// instructions (see [`Self::step_single_instruction`]) end with the CPU
    /// registers it began with. Nothing else feeds the CPU, so every further
    /// round is the same until an interrupt, and none can be taken inside
    /// both horizons.
    fn skip_idle_loop(&mut self, period: u64) {
        if self.ppu.nmi_pending() {
            return;
        }
        // A high line is only ignored while `I` is set, and stays so: a pure
        // round has no `CLI`, `PLP` or `RTI`.
        if self.irq_line() && !self.cpu.interrupt_disable() {
            return;
        }
        let apu_room = self.apu_deferral.horizon - self.apu_deferral.debt;
        let ppu_room = u64::from((self.ppu_deferral.horizon - self.ppu_deferral.debt) / 3);
        let rounds = apu_room.min(ppu_room) / period;
        if rounds > 0 {
            self.advance_hardware_cycles(rounds * period);
        }
    }

    fn reset_runtime(&mut self) {
        self.paused = false;
        self.ports.controllers = [ControllerState::default(); 2];
        self.ports.controller_strobe = false;
        self.scheduler.reset();
        self.ppu.reset();
        self.apu.reset();
        self.cpu.reset(self.reset_pc);
        self.pending_oam_dma_page = None;
        self.sync_ppu_register_image();
        self.last_cpu_trace = None;
        self.last_cpu_bus_trace.clear();
        self.scratch_writes.clear();
    }

    fn build_mapper(&self, rom: &InesRom<'_>) -> Result<LoadedMapper, CoreError> {
        let InesRom {
            mapper_id,
            prg_rom,
            chr_rom,
            mirroring,
            submapper,
            ..
        } = *rom;
        // Submapper 4 of mapper 4 is the MMC3A-style IRQ ("alternate" in
        // blargg's mmc3_test_2); no other submapper changes behavior here.
        if submapper != 0 && !(mapper_id == 4 && submapper == MMC3A_SUBMAPPER) {
            return Err(CoreError::RomLoadFailed(
                RomError::UnsupportedNes2Submapper(submapper),
            ));
        }
        match mapper_id {
            0 => self.build_nrom(prg_rom),
            1 => self.build_mmc1(prg_rom, chr_rom, rom.chr_ram_bytes, rom.prg_ram_bytes),
            2 => self.build_uxrom(prg_rom),
            3 => self.build_cnrom(prg_rom, chr_rom),
            4 => self
                .build_mmc3(prg_rom, chr_rom, mirroring, rom.chr_ram_bytes)
                .map(|mapper| match mapper {
                    LoadedMapper::Mmc3(mut mmc3) if submapper == MMC3A_SUBMAPPER => {
                        mmc3.set_alt_irq(true);
                        LoadedMapper::Mmc3(mmc3)
                    }
                    other => other,
                }),
            5 => self.build_mmc5(prg_rom, chr_rom, mirroring),
            7 => self.build_axrom(prg_rom),
            9 => self.build_mmc2(prg_rom, chr_rom),
            10 => self.build_mmc4(prg_rom, chr_rom),
            11 => self.build_color_dreams(prg_rom, chr_rom, rom.chr_ram_bytes),
            66 => self.build_gxrom(prg_rom, chr_rom),
            69 => self.build_fme7(prg_rom, chr_rom),
            71 => self.build_camerica(prg_rom),
            206 => self.build_namco108(prg_rom, chr_rom),
            _ => Err(CoreError::RomLoadFailed(RomError::UnsupportedMapper(
                mapper_id,
            ))),
        }
    }

    /// [`Self::build_mapper`] from bare parts with an iNES 1.0-style header.
    #[cfg(test)]
    fn build_mapper_parts(
        &self,
        mapper_id: u8,
        prg_rom: &[u8],
        chr_rom: &[u8],
        mirroring: NametableMirroring,
    ) -> Result<LoadedMapper, CoreError> {
        self.build_mapper(&InesRom {
            mapper_id,
            prg_rom,
            chr_rom,
            mirroring,
            submapper: 0,
            prg_ram_bytes: None,
            chr_ram_bytes: None,
        })
    }

    fn build_nrom(&self, prg_rom: &[u8]) -> Result<LoadedMapper, CoreError> {
        match prg_rom.len() {
            PRG_16K_BYTES | PRG_32K_BYTES => {
                Ok(LoadedMapper::Nrom(Nrom::from_prg_rom(prg_rom.to_vec())))
            }
            other => Err(CoreError::RomLoadFailed(RomError::UnsupportedPrgLayout(
                other,
            ))),
        }
    }

    fn build_uxrom(&self, prg_rom: &[u8]) -> Result<LoadedMapper, CoreError> {
        if prg_rom.len() < PRG_32K_BYTES || !prg_rom.len().is_multiple_of(PRG_BANK_BYTES) {
            return Err(CoreError::RomLoadFailed(RomError::UnsupportedPrgLayout(
                prg_rom.len(),
            )));
        }
        Ok(LoadedMapper::Uxrom(Uxrom::from_prg_rom(prg_rom.to_vec())))
    }

    fn build_mmc1(
        &self,
        prg_rom: &[u8],
        chr_rom: &[u8],
        chr_ram_bytes: Option<usize>,
        prg_ram_bytes: Option<usize>,
    ) -> Result<LoadedMapper, CoreError> {
        if prg_rom.len() < PRG_32K_BYTES || !prg_rom.len().is_multiple_of(PRG_BANK_BYTES) {
            return Err(CoreError::RomLoadFailed(RomError::UnsupportedPrgLayout(
                prg_rom.len(),
            )));
        }
        Ok(LoadedMapper::Mmc1(Mmc1::from_prg_chr(
            prg_rom.to_vec(),
            chr_rom.to_vec(),
            chr_ram_bytes.unwrap_or(CHR_8K_BYTES),
            prg_ram_bytes.unwrap_or(PRG_RAM_DEFAULT_BYTES),
        )))
    }

    fn build_axrom(&self, prg_rom: &[u8]) -> Result<LoadedMapper, CoreError> {
        if prg_rom.len() < PRG_32K_BYTES || !prg_rom.len().is_multiple_of(PRG_32K_BYTES) {
            return Err(CoreError::RomLoadFailed(RomError::UnsupportedPrgLayout(
                prg_rom.len(),
            )));
        }
        Ok(LoadedMapper::Axrom(Axrom::from_prg_rom(prg_rom.to_vec())))
    }

    fn build_cnrom(&self, prg_rom: &[u8], chr_rom: &[u8]) -> Result<LoadedMapper, CoreError> {
        match prg_rom.len() {
            PRG_16K_BYTES | PRG_32K_BYTES => {}
            other => {
                return Err(CoreError::RomLoadFailed(RomError::UnsupportedPrgLayout(
                    other,
                )));
            }
        }
        if !chr_rom.is_empty() && !chr_rom.len().is_multiple_of(CHR_8K_BYTES) {
            return Err(CoreError::RomLoadFailed(RomError::UnsupportedPrgLayout(
                chr_rom.len(),
            )));
        }
        Ok(LoadedMapper::Cnrom(Cnrom::from_prg_chr(
            prg_rom.to_vec(),
            chr_rom.to_vec(),
        )))
    }

    fn build_gxrom(&self, prg_rom: &[u8], chr_rom: &[u8]) -> Result<LoadedMapper, CoreError> {
        if prg_rom.len() < PRG_32K_BYTES || !prg_rom.len().is_multiple_of(PRG_32K_BYTES) {
            return Err(CoreError::RomLoadFailed(RomError::UnsupportedPrgLayout(
                prg_rom.len(),
            )));
        }
        if !chr_rom.is_empty() && !chr_rom.len().is_multiple_of(CHR_8K_BYTES) {
            return Err(CoreError::RomLoadFailed(RomError::UnsupportedPrgLayout(
                chr_rom.len(),
            )));
        }
        Ok(LoadedMapper::Gxrom(Gxrom::from_prg_chr(
            prg_rom.to_vec(),
            chr_rom.to_vec(),
        )))
    }

    fn build_color_dreams(
        &self,
        prg_rom: &[u8],
        chr_rom: &[u8],
        chr_ram_bytes: Option<usize>,
    ) -> Result<LoadedMapper, CoreError> {
        if prg_rom.len() < PRG_32K_BYTES || !prg_rom.len().is_multiple_of(PRG_32K_BYTES) {
            return Err(CoreError::RomLoadFailed(RomError::UnsupportedPrgLayout(
                prg_rom.len(),
            )));
        }
        if !chr_rom.is_empty() && !chr_rom.len().is_multiple_of(CHR_8K_BYTES) {
            return Err(CoreError::RomLoadFailed(RomError::UnsupportedPrgLayout(
                chr_rom.len(),
            )));
        }
        Ok(LoadedMapper::ColorDreams(ColorDreams::with_chr_ram_bytes(
            prg_rom.to_vec(),
            chr_rom.to_vec(),
            chr_ram_bytes.unwrap_or(CHR_8K_BYTES),
        )))
    }

    fn build_camerica(&self, prg_rom: &[u8]) -> Result<LoadedMapper, CoreError> {
        if prg_rom.len() < PRG_32K_BYTES || !prg_rom.len().is_multiple_of(PRG_BANK_BYTES) {
            return Err(CoreError::RomLoadFailed(RomError::UnsupportedPrgLayout(
                prg_rom.len(),
            )));
        }
        Ok(LoadedMapper::Camerica(Camerica::from_prg_rom(
            prg_rom.to_vec(),
        )))
    }

    fn build_namco108(&self, prg_rom: &[u8], chr_rom: &[u8]) -> Result<LoadedMapper, CoreError> {
        if prg_rom.len() < PRG_32K_BYTES || !prg_rom.len().is_multiple_of(PRG_8K_BYTES) {
            return Err(CoreError::RomLoadFailed(RomError::UnsupportedPrgLayout(
                prg_rom.len(),
            )));
        }
        if chr_rom.is_empty() || !chr_rom.len().is_multiple_of(CHR_8K_BYTES) {
            return Err(CoreError::RomLoadFailed(RomError::UnsupportedPrgLayout(
                chr_rom.len(),
            )));
        }
        Ok(LoadedMapper::Namco108(Namco108::from_prg_chr(
            prg_rom.to_vec(),
            chr_rom.to_vec(),
        )))
    }

    fn build_fme7(&self, prg_rom: &[u8], chr_rom: &[u8]) -> Result<LoadedMapper, CoreError> {
        if prg_rom.len() < PRG_16K_BYTES || !prg_rom.len().is_multiple_of(PRG_8K_BYTES) {
            return Err(CoreError::RomLoadFailed(RomError::UnsupportedPrgLayout(
                prg_rom.len(),
            )));
        }
        if !chr_rom.is_empty() && !chr_rom.len().is_multiple_of(CHR_8K_BYTES) {
            return Err(CoreError::RomLoadFailed(RomError::UnsupportedPrgLayout(
                chr_rom.len(),
            )));
        }
        Ok(LoadedMapper::Fme7(Fme7::from_prg_chr(
            prg_rom.to_vec(),
            chr_rom.to_vec(),
        )))
    }

    fn build_mmc2(&self, prg_rom: &[u8], chr_rom: &[u8]) -> Result<LoadedMapper, CoreError> {
        // MMC2 (Punch-Out!!): switchable 8KB PRG bank + fixed last three banks.
        if prg_rom.len() < PRG_32K_BYTES || !prg_rom.len().is_multiple_of(PRG_8K_BYTES) {
            return Err(CoreError::RomLoadFailed(RomError::UnsupportedPrgLayout(
                prg_rom.len(),
            )));
        }
        // MMC2 titles ship CHR-ROM in 4KB banks (at least 8KB).
        if chr_rom.len() < CHR_8K_BYTES || !chr_rom.len().is_multiple_of(CHR_4K_BYTES) {
            return Err(CoreError::RomLoadFailed(RomError::UnsupportedPrgLayout(
                chr_rom.len(),
            )));
        }
        Ok(LoadedMapper::Mmc2(Mmc2::from_prg_chr(
            prg_rom.to_vec(),
            chr_rom.to_vec(),
        )))
    }

    fn build_mmc4(&self, prg_rom: &[u8], chr_rom: &[u8]) -> Result<LoadedMapper, CoreError> {
        // MMC4 (Fire Emblem): switchable 16KB PRG bank + fixed last 16KB bank.
        if prg_rom.len() < PRG_32K_BYTES || !prg_rom.len().is_multiple_of(PRG_16K_BYTES) {
            return Err(CoreError::RomLoadFailed(RomError::UnsupportedPrgLayout(
                prg_rom.len(),
            )));
        }
        // MMC4 titles ship CHR-ROM in 4KB banks (at least 8KB).
        if chr_rom.len() < CHR_8K_BYTES || !chr_rom.len().is_multiple_of(CHR_4K_BYTES) {
            return Err(CoreError::RomLoadFailed(RomError::UnsupportedPrgLayout(
                chr_rom.len(),
            )));
        }
        Ok(LoadedMapper::Mmc4(Mmc4::from_prg_chr(
            prg_rom.to_vec(),
            chr_rom.to_vec(),
        )))
    }

    fn build_mmc5(
        &self,
        prg_rom: &[u8],
        chr_rom: &[u8],
        mirroring: NametableMirroring,
    ) -> Result<LoadedMapper, CoreError> {
        // MMC5 PRG is banked in 8KB units.
        if prg_rom.is_empty() || !prg_rom.len().is_multiple_of(PRG_8K_BYTES) {
            return Err(CoreError::RomLoadFailed(RomError::UnsupportedPrgLayout(
                prg_rom.len(),
            )));
        }
        // CHR is either absent (CHR-RAM) or a whole number of 8KB banks.
        if !chr_rom.is_empty() && !chr_rom.len().is_multiple_of(CHR_8K_BYTES) {
            return Err(CoreError::RomLoadFailed(RomError::UnsupportedPrgLayout(
                chr_rom.len(),
            )));
        }
        Ok(LoadedMapper::Mmc5(Mmc5::from_prg_chr(
            prg_rom.to_vec(),
            chr_rom.to_vec(),
            mirroring,
        )))
    }

    fn build_mmc3(
        &self,
        prg_rom: &[u8],
        chr_rom: &[u8],
        mirroring: NametableMirroring,
        chr_ram_bytes: Option<usize>,
    ) -> Result<LoadedMapper, CoreError> {
        if prg_rom.len() < PRG_32K_BYTES || !prg_rom.len().is_multiple_of(PRG_8K_BYTES) {
            return Err(CoreError::RomLoadFailed(RomError::UnsupportedPrgLayout(
                prg_rom.len(),
            )));
        }
        if !chr_rom.is_empty() && !chr_rom.len().is_multiple_of(CHR_8K_BYTES) {
            return Err(CoreError::RomLoadFailed(RomError::UnsupportedPrgLayout(
                chr_rom.len(),
            )));
        }
        Ok(LoadedMapper::Mmc3(Mmc3::with_chr_ram_bytes(
            prg_rom.to_vec(),
            chr_rom.to_vec(),
            mirroring,
            chr_ram_bytes.unwrap_or(CHR_8K_BYTES),
        )))
    }

    /// Re-materializes the CPU's flat `$8000-$FFFF` image (and the
    /// `$6000-$7FFF` work-RAM window) from the mapper after a bank change.
    ///
    /// Runs after every mapper register write, so it copies whole 8 KiB
    /// slots ([`LoadedMapper::prg_slot`]) rather than calling `read_prg`
    /// 32 Ki times; the result is the same byte for byte, cheat codes
    /// included (see `mapper::batch_tests` and the `cheat_codes` tests).
    fn sync_mapper_prg_window(&mut self) {
        if let Some(mapper) = self.mapper.as_ref() {
            for slot in 0..4_u16 {
                let base = 0x8000 + slot * PRG_SLOT_BYTES as u16;
                if let Some(bytes) = mapper.prg_slot(usize::from(slot)) {
                    self.cpu.write_block(base, bytes);
                } else {
                    for addr in base..=base + (PRG_SLOT_BYTES as u16 - 1) {
                        self.cpu.write_byte(addr, mapper.read_prg(addr));
                    }
                }
            }
            self.reapply_cheat_codes(0x8000..=0xFFFF);
        }
        // Materialize the $6000-$7FFF PRG-RAM window for mappers that expose
        // work RAM. Mappers without WRAM return `None` for every address, so
        // the CPU flat image is left exactly as before.
        self.sync_mapper_prg_ram_window();
    }

    /// What an open-bus read of `addr` returns: the last byte on the data
    /// bus, which for an absolute-mode read is the address high byte.
    const fn open_bus_byte(addr: u16) -> u8 {
        (addr >> 8) as u8
    }

    fn sync_mapper_prg_ram_window(&mut self) {
        if self.prg_ram_absent {
            return;
        }
        let Some(mapper) = self.mapper.as_ref() else {
            return;
        };
        if !mapper.has_prg_ram_window() {
            return;
        }
        if let Some(bytes) = mapper.prg_ram_window() {
            self.cpu.write_block(0x6000, bytes);
        } else {
            for addr in 0x6000..=0x7FFF {
                if let Some(raw) = mapper.read_prg_ram(addr) {
                    self.cpu.write_byte(addr, raw);
                }
            }
        }
        self.reapply_cheat_codes(0x6000..=0x7FFF);
    }

    /// Re-materializes one `$6000-$7FFF` byte after a CPU write to it. A
    /// work-RAM write changes only the byte it addresses, so this equals a
    /// whole-window [`Self::sync_mapper_prg_ram_window`].
    fn sync_mapper_prg_ram_byte(&mut self, addr: u16) {
        if let Some(raw) = self.mapper.as_ref().and_then(|m| m.read_prg_ram(addr)) {
            let value = self.apply_cheat_codes(addr, raw);
            self.cpu.write_byte(addr, value);
        }
    }

    /// Patches the cheat-coded bytes in `range` of the freshly copied (raw)
    /// CPU image, exactly as [`Self::apply_cheat_codes`] would per byte.
    fn reapply_cheat_codes(&mut self, range: core::ops::RangeInclusive<u16>) {
        for index in 0..self.cheat_codes.len() {
            let addr = self.cheat_codes[index].address();
            if !range.contains(&addr) {
                continue;
            }
            // Every code at this address has been applied once the first of
            // them is seen, so later codes at the same address are skipped.
            if self.cheat_codes[..index]
                .iter()
                .any(|code| code.address() == addr)
            {
                continue;
            }
            let raw = self.cpu.read_byte(addr);
            let value = self.apply_cheat_codes(addr, raw);
            self.cpu.write_byte(addr, value);
        }
    }

    /// Materializes the MMC5 CPU-readable expansion registers ($5204 IRQ status,
    /// $5205/$5206 multiplier) into the CPU flat image so reads during execution
    /// observe current values. ExRAM is materialized separately (it changes only
    /// on CPU writes and at load). No-op for mappers without expansion registers.
    fn sync_mapper_expansion_image(&mut self) {
        let values = match self.mapper.as_ref() {
            Some(mapper) if mapper.has_expansion() => [
                mapper.expansion_read(0x5204),
                mapper.expansion_read(0x5205),
                mapper.expansion_read(0x5206),
            ],
            _ => return,
        };
        for (addr, value) in [0x5204_u16, 0x5205, 0x5206].into_iter().zip(values) {
            if let Some(value) = value {
                self.cpu.write_byte(addr, value);
            }
        }
    }

    /// Materializes the full MMC5 ExRAM window ($5C00-$5FFF) into the CPU flat
    /// image. Run once at load / restore; subsequent ExRAM writes keep the image
    /// in sync incrementally. No-op for mappers without expansion registers.
    fn sync_mapper_exram_image(&mut self) {
        let mut buf = [0_u8; 0x400];
        match self.mapper.as_ref() {
            Some(mapper) if mapper.has_expansion() => {
                for (offset, slot) in buf.iter_mut().enumerate() {
                    if let Some(value) = mapper.expansion_read(0x5C00 + offset as u16) {
                        *slot = value;
                    }
                }
            }
            _ => return,
        }
        for (offset, value) in buf.into_iter().enumerate() {
            self.cpu.write_byte(0x5C00 + offset as u16, value);
        }
    }

    fn sync_mapper_chr_window(&mut self) {
        // Gate per-pattern-fetch CHR recording to mappers that use the tile
        // latch (MMC2/MMC4). This is the single source of truth and is re-run on
        // every load and PRG-write remap, so the flag can never go stale.
        let wants_fetch = self
            .mapper
            .as_ref()
            .is_some_and(LoadedMapper::wants_chr_fetch_notify);
        self.ppu.set_chr_fetch_recording(wants_fetch);

        let Some(mapper) = self.mapper.as_ref() else {
            self.ppu.set_bg_chr_window(None);
            return;
        };
        // Fill the reusable scratch buffer instead of materializing an 8KB
        // array by value: `set_chr_window` copies it into the PPU immediately,
        // so the same buffer is reused for the MMC5 background window below.
        let Some(writable) = mapper.fill_chr_window(&mut self.chr_scratch) else {
            self.ppu.set_bg_chr_window(None);
            return;
        };
        self.ppu.set_chr_window(&self.chr_scratch[..], writable);
        // MMC5 8x16-sprite mode supplies a separate background ("B" bank)
        // window; every other mapper reports no split and backgrounds share
        // the main window.
        let bg_active = mapper
            .fill_chr_bg_window(&mut self.chr_scratch)
            .unwrap_or(false);
        let ppudata_bg = bg_active && mapper.ppudata_uses_bg_set();
        self.ppu
            .set_bg_chr_window(bg_active.then(|| &self.chr_scratch[..]));
        self.ppu.set_ppudata_uses_bg_chr(ppudata_bg);
    }

    fn sync_mapper_mirroring(&mut self) {
        let Some(mapper) = self.mapper.as_ref() else {
            return;
        };
        let Some(mirroring) = mapper.mirroring_override() else {
            return;
        };
        self.ppu.set_mirroring(mirroring);
    }

    /// [`Self::replay_cpu_bus_side_effects`] for an instruction without any:
    /// runs its `cpu_cycles` in one burst when the poll result is known up
    /// front, else splits the burst at `poll_cycle`.
    fn run_side_effect_free_cycles(
        &mut self,
        cpu_cycles: u8,
        poll_cycle: u8,
        poll_irq: bool,
    ) -> InterruptPoll {
        // With no register access in this instruction nothing can clear an
        // IRQ source (they are all acknowledged by register accesses),
        // so a line that is already high stays high, and a low line only
        // needs the sample split when a source could rise this soon.
        // NMI likewise only rises at the vblank edge without a write.
        let reach = cpu_cycles + MAX_DMC_STALL_CYCLES;
        let irq_split = poll_irq && !self.irq_line() && self.irq_may_rise_within(reach);
        let nmi_split = !self.ppu.nmi_pending() && self.nmi_may_rise_within(reach);
        if !(irq_split || nmi_split) || poll_cycle == 0 {
            let poll = InterruptPoll {
                irq: poll_irq && self.irq_line(),
                nmi: true,
            };
            self.advance_hardware_cycles(u64::from(cpu_cycles));
            return poll;
        }
        self.advance_hardware_cycles(u64::from(poll_cycle - 1));
        let poll = self.advance_cycle_polling_interrupts(poll_irq);
        self.advance_hardware_cycles(u64::from(cpu_cycles - poll_cycle));
        poll
    }

    /// Runs the instruction's `cpu_cycles` of hardware time with its bus side
    /// effects on their cycles, from bus cycle `resume_cycle` on (the cycles
    /// before it already ran), and samples the interrupt lines into `poll`
    /// the way the 6502 does: [`INTERRUPT_POLL_DOT`] dots into the
    /// instruction's next-to-last cycle. With `poll_irq` false (the IRQ
    /// cannot be taken) the IRQ sample reads `false`.
    ///
    /// Stops with [`ReplayOutcome::Rerun`] at a `$2002` or `$4015` read
    /// whose value differs from the register on that cycle (see
    /// [`Self::cycle_exact_register`]), before that cycle's side
    /// effects: the hardware has then run exactly `bus_cycle - 1` cycles.
    fn replay_cpu_bus_side_effects(
        &mut self,
        cycles: InstructionCycles,
        writes: &[CpuWrite],
        mmio_reads: &[CpuMmioRead],
        poll_irq: bool,
        resume_cycle: u8,
        poll: &mut InterruptPoll,
    ) -> ReplayOutcome {
        let InstructionCycles {
            total: cpu_cycles,
            poll: poll_cycle,
        } = cycles;
        let nmi_edge_possible = self.nmi_may_rise_within(cpu_cycles + MAX_DMC_STALL_CYCLES);
        // Side effects before `resume_cycle` were applied by an earlier run.
        let mut write_index = writes
            .iter()
            .take_while(|write| write.bus_cycle < resume_cycle)
            .count();
        let mut read_index = mmio_reads
            .iter()
            .take_while(|read| read.bus_cycle < resume_cycle)
            .count();
        // Cycles not yet run. `advance_hardware_cycles(a)` then `(b)` equals
        // `(a + b)`, so the hardware only has to catch up before a cycle
        // that has a bus side effect; the cycles in between run as one burst.
        let mut pending_cycles = 0_u64;

        for cycle in resume_cycle..=cpu_cycles {
            let read_due =
                read_index < mmio_reads.len() && mmio_reads[read_index].bus_cycle == cycle;
            let write_due = write_index < writes.len() && writes[write_index].bus_cycle == cycle;
            if read_due || write_due {
                self.advance_hardware_cycles(pending_cycles);
                pending_cycles = 0;
            }

            while read_index < mmio_reads.len() && mmio_reads[read_index].bus_cycle == cycle {
                let read = mmio_reads[read_index];
                // The override can only name cycles up to the longest
                // instruction; past that (never on a 6502) keep the old value
                // rather than re-run forever.
                if cycle <= MAX_READ_OVERRIDE_CYCLE
                    && let Some(live) = self.cycle_exact_register(read.addr)
                    && live != read.value
                {
                    return ReplayOutcome::Rerun {
                        bus_cycle: cycle,
                        value: live,
                    };
                }
                self.apply_cpu_read_side_effect(read.addr, read.value);
                read_index += 1;
            }

            while write_index < writes.len() && writes[write_index].bus_cycle == cycle {
                let write = writes[write_index];
                self.apply_cpu_write_side_effect(write.addr, write.value);
                write_index += 1;
            }

            if cycle == poll_cycle && (poll_irq || nmi_edge_possible) {
                self.advance_hardware_cycles(pending_cycles);
                pending_cycles = 0;
                *poll = self.advance_cycle_polling_interrupts(poll_irq);
            } else {
                if cycle == poll_cycle {
                    // Without a vblank edge in reach only the side effects
                    // applied above move the NMI latch, so no catch-up.
                    *poll = InterruptPoll {
                        irq: false,
                        nmi: self.ppu.nmi_pending(),
                    };
                }
                pending_cycles += 1;
            }
        }
        self.advance_hardware_cycles(pending_cycles);

        while read_index < mmio_reads.len() {
            let read = mmio_reads[read_index];
            self.apply_cpu_read_side_effect(read.addr, read.value);
            read_index += 1;
        }
        while write_index < writes.len() {
            let write = writes[write_index];
            self.apply_cpu_write_side_effect(write.addr, write.value);
            write_index += 1;
        }
        ReplayOutcome::Done
    }

    /// Runs one CPU cycle like `advance_hardware_cycles(1)`, sampling the
    /// IRQ line (when `poll_irq`) and the NMI latch [`INTERRUPT_POLL_DOT`]
    /// PPU dots into it: the APU has stepped the cycle, the PPU and mapper
    /// that many of its three dots.
    fn advance_cycle_polling_interrupts(&mut self, poll_irq: bool) -> InterruptPoll {
        // A line that is already high stays high through the cycle (only
        // register accesses, applied before it, lower them); one that is low
        // and cannot rise this cycle stays low. Either way the sample needs
        // no split.
        let irq_settled = !poll_irq || self.irq_line() || !self.irq_may_rise_within(1);
        let nmi_settled = self.ppu.nmi_pending() || !self.nmi_may_rise_within(1);
        if irq_settled && nmi_settled {
            let poll = InterruptPoll {
                irq: poll_irq && self.irq_line(),
                nmi: self.ppu.nmi_pending(),
            };
            self.advance_hardware_cycles(1);
            return poll;
        }
        self.catch_up_hardware();
        self.scheduler.advance_by(1);
        let dot_hooks = self.mapper_has_ppu_dot_hooks();
        let apu_irq = self.apu.irq_pending();
        let dmc_request = self.apu.step_cpu_cycle(self.paused);
        let mut poll = InterruptPoll::default();
        let chr_fetches = self.ppu.records_chr_fetches();
        for dot in 0..3 {
            if dot == INTERRUPT_POLL_DOT {
                poll = InterruptPoll {
                    irq: poll_irq && (apu_irq || self.mapper_irq_pending()),
                    nmi: self.ppu.nmi_pending(),
                };
            }
            if chr_fetches {
                self.ppu.step_dot();
                if dot_hooks {
                    self.run_mapper_dot_hooks();
                }
                self.pump_mapper_chr_fetches();
            } else {
                self.step_dots_batched(1, dot_hooks);
            }
        }
        if let Some(request) = dmc_request {
            self.apply_dmc_dma_request(request);
        }
        poll
    }

    fn apply_cpu_write_side_effect(&mut self, addr: u16, value: u8) {
        if addr < 0x2000 {
            // Work RAM: the CPU's own write already did everything.
            return;
        }
        self.flush_ppu();
        let remap_needed = if addr >= 0x8000 {
            if let Some(mapper) = self.mapper.as_mut() {
                // Persist CHR-RAM writes made through PPUDATA before bank remapping.
                // Borrows the PPU's live CHR window directly instead of taking an
                // 8KB snapshot copy.
                let chr_window = self.ppu.chr_window_ref();
                mapper.sync_chr_ram_from_ppu_window(chr_window);
                mapper.write_prg(addr, value);
                true
            } else {
                false
            }
        } else {
            false
        };

        // Route $6000-$7FFF writes to cartridge PRG-RAM. Mappers without work
        // RAM ignore the write and re-materialize nothing, so the flat image
        // keeps the written byte exactly as before.
        let prg_ram_write_needed = if (0x6000..=0x7FFF).contains(&addr) {
            if self.prg_ram_absent {
                // No chip answers: the CPU's write into its flat image is lost.
                self.cpu.write_byte(addr, Self::open_bus_byte(addr));
                false
            } else if let Some(mapper) = self.mapper.as_mut() {
                mapper.write_prg_ram(addr, value);
                true
            } else {
                false
            }
        } else {
            false
        };

        // Route $5000-$5FFF writes to the MMC5 expansion registers / ExRAM.
        // Mappers without expansion registers return `false` and the flat image
        // keeps the written byte.
        let expansion_write_needed = if (0x5000..=0x5FFF).contains(&addr) {
            self.mapper
                .as_mut()
                .is_some_and(|mapper| mapper.write_expansion(addr, value))
        } else {
            false
        };

        let ppu_changed = if (0x2000..=0x3FFF).contains(&addr) {
            let register = normalize_ppu_register_addr(addr);
            self.ppu.write_register(register, value);
            if matches!(register, 0x2006 | 0x2007) {
                self.notify_mapper_ppu_bus_addr();
            }
            true
        } else {
            false
        };

        if (0x4000..=0x4017).contains(&addr) {
            if addr == 0x4014 {
                self.pending_oam_dma_page = Some(value);
            } else if addr == 0x4016 {
                self.ports.write_controller_strobe(value);
            } else {
                self.flush_apu();
                self.apu.write_register(addr, value);
            }
        }

        if remap_needed {
            self.sync_mapper_prg_window();
            self.sync_mapper_mirroring();
            self.sync_mapper_chr_window();
        }
        if prg_ram_write_needed {
            // Re-materialize the written byte so a subsequent CPU read
            // observes the mapper's stored byte (respecting write protection /
            // chip-enable), rather than the raw flat write.
            self.sync_mapper_prg_ram_byte(addr);
        }
        if expansion_write_needed {
            // An MMC5 register write can change PRG/CHR banking, mirroring, and
            // the CPU-visible expansion image (multiplier / IRQ status / ExRAM),
            // so re-materialize all of them.
            self.sync_mapper_prg_window();
            self.sync_mapper_mirroring();
            self.sync_mapper_chr_window();
            self.sync_mapper_expansion_image();
            // ExRAM writes may be dropped (read-only mode, or non-rendering); the
            // authoritative byte lives in the mapper, so overwrite the flat image
            // with it (reverting any dropped write).
            if (0x5C00..=0x5FFF).contains(&addr)
                && let Some(byte) = self.mapper.as_ref().and_then(|m| m.expansion_read(addr))
            {
                self.cpu.write_byte(addr, byte);
            }
        }
        if ppu_changed {
            self.sync_ppu_register_image();
        }
    }

    fn mapper_hash_component(&self) -> u64 {
        match self.mapper.as_ref() {
            None => 0,
            Some(LoadedMapper::Nrom(_)) => 0x10,
            Some(LoadedMapper::Uxrom(mapper)) => 0x20 ^ mapper.selected_bank() as u64,
            Some(LoadedMapper::Mmc1(mapper)) => 0x30 ^ mapper.selected_prg_bank() as u64,
            Some(LoadedMapper::Cnrom(mapper)) => 0x35 ^ mapper.selected_chr_bank() as u64,
            Some(LoadedMapper::Axrom(mapper)) => {
                0x37 ^ u64::from(mapper.selected_bank())
                    ^ (u64::from(mapper.selected_nametable_bank()) << 8)
            }
            Some(LoadedMapper::Gxrom(mapper)) => {
                0x38 ^ u64::from(mapper.selected_prg_bank())
                    ^ (u64::from(mapper.selected_chr_bank()) << 8)
            }
            Some(LoadedMapper::Mmc3(mapper)) => {
                0x40 ^ (u64::from(mapper.read_prg(0x8000)) << 8)
                    ^ (u64::from(mapper.read_prg(0xA000)) << 16)
            }
            Some(LoadedMapper::ColorDreams(mapper)) => {
                0x50 ^ u64::from(mapper.selected_prg_bank())
                    ^ (u64::from(mapper.selected_chr_bank()) << 8)
            }
            Some(LoadedMapper::Camerica(mapper)) => 0x51 ^ u64::from(mapper.selected_bank()),
            Some(LoadedMapper::Namco108(mapper)) => {
                0x52 ^ (u64::from(mapper.read_prg(0x8000)) << 8)
                    ^ (u64::from(mapper.read_prg(0xA000)) << 16)
            }
            Some(LoadedMapper::Fme7(mapper)) => {
                0x53 ^ (u64::from(mapper.read_prg(0x8000)) << 8)
                    ^ (u64::from(mapper.read_prg(0xA000)) << 16)
                    ^ (u64::from(mapper.irq_pending()) << 32)
            }
            Some(LoadedMapper::Mmc2(mapper)) => {
                0x54 ^ (u64::from(mapper.read_prg(0x8000)) << 8)
                    ^ (u64::from(mapper.chr_window_byte(0x0000)) << 16)
                    ^ (u64::from(mapper.chr_window_byte(0x1000)) << 24)
            }
            Some(LoadedMapper::Mmc4(mapper)) => {
                0x55 ^ (u64::from(mapper.read_prg(0x8000)) << 8)
                    ^ (u64::from(mapper.chr_window_byte(0x0000)) << 16)
                    ^ (u64::from(mapper.chr_window_byte(0x1000)) << 24)
            }
            Some(LoadedMapper::Mmc5(mapper)) => {
                0x56 ^ (u64::from(mapper.read_prg(0x8000)) << 8)
                    ^ (u64::from(mapper.read_prg(0xE000)) << 16)
                    ^ (u64::from(mapper.chr_window_first_byte()) << 24)
                    ^ (u64::from(mapper.irq_pending()) << 32)
                    ^ (u64::from(mapper.expansion_read(0x5205).unwrap_or(0)) << 40)
            }
        }
    }

    fn cheat_code_hash_component(&self) -> u64 {
        let mut hash = 0_u64;
        for (index, code) in self.cheat_codes.iter().enumerate() {
            let compare = code.compare().map_or(0x1FF_u64, u64::from);
            let component = u64::from(code.address())
                ^ (u64::from(code.value()) << 16)
                ^ (compare << 24)
                ^ ((index as u64) << 40);
            hash ^= component.rotate_left(((index % 63) + 1) as u32);
        }
        hash
    }

    /// Brings the register part of the CPU image up to date with the
    /// hardware's current cycle.
    fn refresh_register_images(&mut self) {
        self.flush_ppu();
        self.sync_ppu_register_image();
        self.sync_mapper_expansion_image();
    }

    fn sync_ppu_register_image(&mut self) {
        self.cpu
            .write_ppu_register_image(&self.ppu.cpu_register_image());
        self.cpu.write_byte(0x4015, self.apu.peek_status());
        self.cpu
            .write_byte(0x4016, self.ports.controller_port_sample(Player::One));
        self.cpu
            .write_byte(0x4017, self.ports.controller_port_sample(Player::Two));
    }

    /// The value on this cycle of a status register whose reads must be
    /// timed to their bus cycle: `PPUSTATUS` (vblank, sprite 0, overflow)
    /// and the APU status (`$4015`: frame IRQ, length counters, DMC), which
    /// change on hardware cycles inside an instruction. `None` for every
    /// other address, whose image value from the instruction start stands.
    fn cycle_exact_register(&mut self, addr: u16) -> Option<u8> {
        match addr {
            0x2002 => {
                self.flush_ppu();
                Some(self.ppu.cpu_read_value(0x2002))
            }
            0x4015 => Some(self.apu.peek_status()),
            _ => None,
        }
    }

    fn apply_cpu_read_side_effect(&mut self, addr: u16, value: u8) {
        self.flush_ppu();
        if matches!(addr, 0x2002 | 0x2004 | 0x2007) {
            self.ppu.on_register_read(addr, value);
        }
        match addr {
            0x2002 => self.ppu.on_status_read(),
            0x2007 => {
                let read_addr = self.ppu.vram_addr() & 0x3FFF;
                let _ = self.ppu.consume_data_read();
                self.notify_mapper_ppu_bus_addr();
                // A CPU read of pattern memory is a PPU bus read like a
                // rendering fetch, so it trips the MMC2/MMC4 tile latch too
                // (after the read, which still sees the old bank).
                if read_addr < 0x2000
                    && self
                        .mapper
                        .as_mut()
                        .is_some_and(|mapper| mapper.notify_ppu_chr_fetch(read_addr))
                {
                    self.sync_mapper_chr_window();
                }
            }
            0x4015 => {
                self.flush_apu();
                let _ = self.apu.read_status();
            }
            0x4016 => self.ports.consume_controller_read(Player::One),
            0x4017 => self.ports.consume_controller_read(Player::Two),
            0x5204 => {
                if let Some(mapper) = self.mapper.as_mut() {
                    mapper.on_expansion_read(0x5204);
                }
            }
            _ => {}
        }
    }

    fn apply_cheat_codes(&self, addr: u16, original: u8) -> u8 {
        let mut patched = original;
        for code in &self.cheat_codes {
            if code.applies_to(addr, original) {
                patched = code.value();
            }
        }
        patched
    }

    fn mapper_irq_pending(&self) -> bool {
        self.mapper.as_ref().is_some_and(LoadedMapper::irq_pending)
    }

    fn advance_hardware_cycles(&mut self, cycles: u64) {
        // Batch-advance scheduler accounting counters once for the whole burst.
        // The counters are not observed mid-loop, so this is equivalent to N
        // per-cycle calls but avoids 5 wrapping_add operations per CPU cycle.
        // One CPU cycle = 1 APU cycle = 3 PPU cycles.
        self.scheduler.advance_by(cycles);
        let deferral = &mut self.apu_deferral;
        if deferral.horizon == 0 && deferral.debt == 0 {
            deferral.horizon = self.apu.observable_quiet_cycles();
        }
        if deferral.debt + cycles <= deferral.horizon {
            // Nothing the CPU sees in the APU changes over these cycles and
            // no DMC DMA starts, so the APU can catch up later.
            deferral.debt += cycles;
            // In range: the longest burst is an OAM DMA stall (514 cycles).
            self.run_ppu_dots((cycles * 3) as u32);
            return;
        }
        self.flush_apu();

        // The APU never reads PPU or mapper state (nor they APU state), so
        // the burst's APU cycles run in one batch (`Apu::step_cycles`) and
        // the dots after them. The batch stops at a DMC DMA, which reads the
        // CPU bus and stalls with its own per-dot PPU steps, so the PPU and
        // mapper are first brought to exactly where the per-cycle loop would
        // have them at that point.
        let mut remaining = cycles;
        while remaining > 0 {
            let (ran, dmc_request) = self.apu.step_cycles(remaining, self.paused);
            remaining -= ran;
            // In range: the longest burst is an OAM DMA stall (514 cycles).
            self.run_ppu_dots((ran * 3) as u32);
            if let Some(request) = dmc_request {
                self.apply_dmc_dma_request(request);
            }
        }
    }

    /// Runs `dots` PPU dots of hardware time: later, if nothing the CPU sees
    /// changes over them (see [`PpuDeferral`]), else now.
    fn run_ppu_dots(&mut self, dots: u32) {
        if self.ppu_deferral.debt == 0 && self.ppu_deferral.horizon == 0 {
            let mapper_quiet = self
                .mapper
                .as_ref()
                .map_or(u32::MAX, LoadedMapper::irq_quiet_dots);
            self.ppu_deferral.horizon = self.ppu.quiet_dots().min(mapper_quiet);
        }
        let deferral = &mut self.ppu_deferral;
        if deferral.debt + dots <= deferral.horizon {
            deferral.debt += dots;
            return;
        }
        self.flush_ppu();
        self.step_dots_now(dots);
    }

    /// Steps the PPU through its deferred dots (see [`PpuDeferral`]) and
    /// forgets the horizon, which the next burst measures afresh.
    fn flush_ppu(&mut self) {
        let debt = core::mem::take(&mut self.ppu_deferral).debt;
        if debt > 0 {
            self.step_dots_now(debt);
        }
    }

    /// Pays every hardware debt, so all components are at the same cycle.
    fn catch_up_hardware(&mut self) {
        self.flush_ppu();
        self.flush_apu();
    }

    /// Steps `dots` PPU dots with the mapper hooks they need.
    fn step_dots_now(&mut self, dots: u32) {
        // The mapper variant cannot change inside a hardware burst, so decide
        // once whether it needs the per-dot callback at all (only MMC3, FME-7
        // and MMC5 do); every other mapper skips two enum dispatches per dot.
        let dot_hooks = self.mapper_has_ppu_dot_hooks();
        if self.ppu.records_chr_fetches() {
            // The MMC2/MMC4 CHR latch reacts to individual pattern
            // fetches, so it interleaves with every dot.
            for _ in 0..dots {
                self.ppu.step_dot();
                if dot_hooks {
                    self.run_mapper_dot_hooks();
                }
                self.pump_mapper_chr_fetches();
            }
        } else {
            self.step_dots_batched(dots, dot_hooks);
        }
    }

    /// Steps the APU through its deferred cycles (see [`ApuDeferral`]) and
    /// forgets the horizon, which the next burst measures afresh.
    fn flush_apu(&mut self) {
        let debt = core::mem::take(&mut self.apu_deferral).debt;
        if debt == 0 {
            return;
        }
        let (ran, request) = self.apu.step_cycles(debt, self.paused);
        // The horizon rules out a DMA request inside the debt
        // (`Apu::observable_quiet_cycles`, proptested), so the batch always
        // runs to the end; serve a request anyway rather than drop it.
        debug_assert!(ran == debt && request.is_none());
        if let Some(request) = request {
            self.apply_dmc_dma_request(request);
            let (_, _) = self.apu.step_cycles(debt - ran, self.paused);
        }
    }

    /// [`Apu::irq_may_rise_within`] for the hardware's position, which is
    /// ahead of the APU's by the deferred cycles.
    fn apu_irq_may_rise_within(&self, cycles: u8) -> bool {
        let ApuDeferral { debt, horizon } = self.apu_deferral;
        if debt == 0 {
            self.apu.irq_may_rise_within(cycles)
        } else {
            // Inside the horizon nothing visible changes, the IRQ line
            // included; past it, conservatively assume it may rise.
            debt + u64::from(cycles) > horizon
        }
    }

    /// Runs `dots` PPU dots in spans, and when the mapper has dot hooks
    /// (MMC3/FME-7/MMC5 IRQ counters, MMC5 sprite latch) feeds it each span.
    ///
    /// Equivalent to `step_dot` + `run_mapper_dot_hooks` per dot: inside a
    /// burst no CPU write lands, so PPUCTRL and PPUMASK (the hooks' only
    /// inputs besides the position) are constant; the hooks only change
    /// mapper IRQ state, which the CPU samples after the instruction; and
    /// the one hook that changes what the PPU renders (the MMC5 8x16 CHR
    /// latch) is stepped alone, so its re-sync lands after the same dot.
    fn step_dots_batched(&mut self, mut dots: u32, dot_hooks: bool) {
        if !dot_hooks {
            self.ppu.step_dots(dots);
            return;
        }
        let rendering = self.ppu.rendering_enabled_for_mapper_irq();
        let ctrl = self.ppu.ctrl();
        while dots > 0 {
            if self
                .mapper
                .as_ref()
                .is_some_and(|mapper| mapper.dot_hook_flips_chr(ctrl))
            {
                self.ppu.step_dot();
                self.run_mapper_dot_hooks();
                dots -= 1;
                continue;
            }
            let span = self.ppu.step_span(dots);
            if let Some(mapper) = self.mapper.as_mut() {
                mapper.on_ppu_dot_span(span, rendering, ctrl);
            }
            dots -= span.dot_count();
        }
    }

    /// Drains the PPU's per-dot pattern-fetch log into the mapper's CHR tile
    /// latch (MMC2/MMC4). When a latch flips, the mapper's CHR window changed,
    /// so it is re-synced to the PPU (deferred to the next prefetch boundary,
    /// exactly like an MMC3 mid-frame CHR split). For every non-latching mapper
    /// the PPU records nothing, so `take_chr_fetches` returns 0 and this is a
    /// single cheap early return — zero behavior change.
    fn pump_mapper_chr_fetches(&mut self) {
        if !self.ppu.has_chr_fetches() {
            return;
        }
        let mut buf = [0_u16; CHR_FETCH_BUF_LEN];
        let count = self.ppu.take_chr_fetches(&mut buf);
        if count == 0 {
            return;
        }
        let mut changed = false;
        if let Some(mapper) = self.mapper.as_mut() {
            for &addr in &buf[..count] {
                if mapper.notify_ppu_chr_fetch(addr) {
                    changed = true;
                }
            }
        }
        if changed {
            self.sync_mapper_chr_window();
        }
    }

    /// Forwards the PPU's VRAM address after a CPU `$2006`/`$2007` access.
    fn notify_mapper_ppu_bus_addr(&mut self) {
        let addr = self.ppu.vram_addr();
        if let Some(mapper) = self.mapper.as_mut() {
            mapper.set_ppu_bus_addr(addr);
        }
    }

    fn mapper_has_ppu_dot_hooks(&self) -> bool {
        self.mapper
            .as_ref()
            .is_some_and(LoadedMapper::has_ppu_dot_hooks)
    }

    /// Per-dot mapper callback (scanline IRQ counters, MMC5 sprite latch).
    /// Callers skip it when [`Self::mapper_has_ppu_dot_hooks`] is false.
    fn run_mapper_dot_hooks(&mut self) {
        let mut bg_resync = false;
        if let Some(mapper) = self.mapper.as_mut() {
            mapper.on_ppu_dot(
                self.ppu.scanline(),
                self.ppu.dot(),
                self.ppu.rendering_enabled_for_mapper_irq(),
                self.ppu.ctrl(),
            );
            bg_resync = mapper.take_chr_bg_dirty();
        }
        if bg_resync {
            // The MMC5 8x16-sprite latch flipped: re-push the background
            // ("B" bank) CHR window so backgrounds render from it.
            self.sync_mapper_chr_window();
        }
    }

    fn apply_dmc_dma_request(&mut self, request: DmcDmaRequest) {
        self.flush_ppu();
        let sample = self.cpu.read_byte(request.addr);
        self.apu.load_dmc_sample(sample);
        let dot_hooks = self.mapper_has_ppu_dot_hooks();
        for _ in 0..request.stall_cycles {
            self.scheduler.step_cpu_cycle();
            self.scheduler.step_apu_cycle();
            let dmc_request = self.apu.step_cpu_cycle(self.paused);
            for _ in 0..3 {
                self.scheduler.step_ppu_cycle();
                self.ppu.step_dot();
                if dot_hooks {
                    self.run_mapper_dot_hooks();
                }
                self.pump_mapper_chr_fetches();
            }
            if let Some(chained) = dmc_request {
                let byte = self.cpu.read_byte(chained.addr);
                self.apu.load_dmc_sample(byte);
            }
        }
    }

    fn run_oam_dma(&mut self, page: u8) {
        self.flush_ppu();
        let mut bytes = [0_u8; 256];
        let base = u16::from(page) << 8;
        if (0x20..0x40).contains(&page) {
            // A page in the PPU register mirrors reads the registers, side
            // effects included: each `$2007` read steps the VRAM address and
            // read buffer (blargg `ppu_read_buffer`).
            for (offset, slot) in bytes.iter_mut().enumerate() {
                let register = 0x2000 | (offset as u16 & 7);
                let value = self.ppu.cpu_read_value(register);
                self.apply_cpu_read_side_effect(register, value);
                *slot = value;
            }
        } else {
            for (offset, slot) in bytes.iter_mut().enumerate() {
                *slot = self.cpu.read_byte(base.wrapping_add(offset as u16));
            }
        }
        self.ppu.dma_oam(&bytes);

        let stall_cycles = if self.scheduler.cpu_cycles().is_multiple_of(2) {
            514
        } else {
            513
        };
        self.advance_hardware_cycles(stall_cycles);
    }
}

#[must_use]
fn normalize_ppu_register_addr(addr: u16) -> u16 {
    0x2000 + ((addr - 0x2000) % 8)
}

impl Default for NesCore {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn should_return_chr_window_for_mmc3() {
        let mmc3 = Mmc3::from_prg_chr(
            vec![0; 32 * 1024],
            vec![0; 8 * 1024],
            NametableMirroring::Vertical,
        );
        let mapper = LoadedMapper::Mmc3(mmc3);
        assert!(mapper.fill_chr_window(&mut [0_u8; CHR_8K_BYTES]).is_some());
    }

    #[test]
    fn should_return_mirroring_override_for_axrom() {
        let axrom = Axrom::from_prg_rom(vec![0; 32 * 1024]);
        let mapper = LoadedMapper::Axrom(axrom);
        assert_eq!(
            mapper.mirroring_override(),
            Some(NametableMirroring::OneScreenLower)
        );
    }

    #[test]
    fn should_return_mirroring_override_for_mmc3() {
        let mmc3 = Mmc3::from_prg_chr(
            vec![0; 32 * 1024],
            vec![0; 8 * 1024],
            NametableMirroring::Vertical,
        );
        let mapper = LoadedMapper::Mmc3(mmc3);
        assert_eq!(
            mapper.mirroring_override(),
            Some(NametableMirroring::Vertical)
        );
    }

    #[test]
    fn should_return_irq_pending_for_mmc3() {
        let mut mmc3 = Mmc3::from_prg_chr(
            vec![0; 32 * 1024],
            vec![0; 8 * 1024],
            NametableMirroring::Vertical,
        );
        // Force an IRQ
        mmc3.write_prg(0xC000, 1); // IRQ reload value
        mmc3.write_prg(0xC001, 0); // IRQ reload clear
        mmc3.write_prg(0xE001, 0); // IRQ enable
        // Drive two full visible scanlines of A12 edges (BG=$0000, sprites=$1000)
        // to reload then decrement the counter to zero.
        for scanline in 0..2 {
            for dot in 0..=340 {
                mmc3.on_ppu_dot(scanline, dot, true, 0x08);
            }
        }

        let mapper = LoadedMapper::Mmc3(mmc3);
        assert!(mapper.irq_pending());
    }

    #[test]
    fn should_call_on_ppu_dot_for_mmc3() {
        let mut mmc3 = Mmc3::from_prg_chr(
            vec![0; 32 * 1024],
            vec![0; 8 * 1024],
            NametableMirroring::Vertical,
        );

        mmc3.write_prg(0xC000, 1);
        mmc3.write_prg(0xC001, 0);
        mmc3.write_prg(0xE001, 0);

        let mut mapper = LoadedMapper::Mmc3(mmc3);

        for scanline in 0..2 {
            for dot in 0..=340 {
                mapper.on_ppu_dot(scanline, dot, true, 0x08);
            }
        }

        assert!(mapper.irq_pending());
    }

    #[test]
    fn should_sync_chr_ram_for_cnrom() {
        let cnrom = Cnrom::from_prg_chr(vec![0; 32 * 1024], vec![]);
        let mut mapper = LoadedMapper::Cnrom(cnrom);
        let window = [1; 8192];
        mapper.sync_chr_ram_from_ppu_window(&window);

        // Since Cnrom has writable CHR-RAM here, the window should have synced to its RAM.
        // There is no easy getter for CHR-RAM, but we can fill the CHR window.
        let writable = mapper.fill_chr_window(&mut [0_u8; CHR_8K_BYTES]);
        assert_eq!(writable, Some(true));
        let mut window = [0_u8; CHR_8K_BYTES];
        mapper.fill_chr_window(&mut window);
        assert_eq!(window[0], 1);
    }

    #[test]
    fn should_sync_chr_ram_for_gxrom() {
        let gxrom = Gxrom::from_prg_chr(vec![0; 32 * 1024], vec![]);
        let mut mapper = LoadedMapper::Gxrom(gxrom);
        let window = [2; 8192];
        mapper.sync_chr_ram_from_ppu_window(&window);

        let writable = mapper.fill_chr_window(&mut [0_u8; CHR_8K_BYTES]);
        assert_eq!(writable, Some(true));
        let mut window = [0_u8; CHR_8K_BYTES];
        mapper.fill_chr_window(&mut window);
        assert_eq!(window[0], 2);
    }

    #[test]
    fn should_return_chr_writable_for_cnrom() {
        let cnrom = Cnrom::from_prg_chr(vec![0; 32 * 1024], vec![]);
        let mapper = LoadedMapper::Cnrom(cnrom);
        assert!(mapper.chr_writable());
    }

    #[test]
    fn should_return_chr_writable_for_gxrom() {
        let gxrom = Gxrom::from_prg_chr(vec![0; 32 * 1024], vec![]);
        let mapper = LoadedMapper::Gxrom(gxrom);
        assert!(mapper.chr_writable());
    }

    #[test]
    fn should_return_chr_writable_for_mmc3() {
        let mmc3 = Mmc3::from_prg_chr(vec![0; 32 * 1024], vec![], NametableMirroring::Vertical);
        let mapper = LoadedMapper::Mmc3(mmc3);
        assert!(mapper.chr_writable());
    }

    #[test]
    fn should_return_false_for_chr_writable_unsupported_mappers() {
        let nrom = Nrom::from_prg_rom(vec![0; 32 * 1024]);
        let mapper = LoadedMapper::Nrom(nrom);
        assert!(!mapper.chr_writable());
    }

    #[test]
    fn should_sync_chr_ram_from_ppu_window_for_mmc3() {
        let mmc3 = Mmc3::from_prg_chr(vec![0; 32 * 1024], vec![], NametableMirroring::Vertical);
        let mut mapper = LoadedMapper::Mmc3(mmc3);
        let window = [3; 8192];
        mapper.sync_chr_ram_from_ppu_window(&window);

        let mut window = [0_u8; CHR_8K_BYTES];
        let writable = mapper.fill_chr_window(&mut window).unwrap();
        assert!(writable);
        assert_eq!(window[0], 3);
    }

    #[test]
    fn should_ignore_sync_chr_ram_for_unsupported_mappers() {
        let nrom = Nrom::from_prg_rom(vec![0; 32 * 1024]);
        let mut mapper = LoadedMapper::Nrom(nrom);
        let window = [4; 8192];
        // This should not panic or change anything
        mapper.sync_chr_ram_from_ppu_window(&window);
    }

    #[test]
    fn ppu_dot_hooks_gate_matches_mappers_with_dot_callbacks() {
        let nrom = LoadedMapper::Nrom(Nrom::from_prg_rom(vec![0; 32 * 1024]));
        assert!(!nrom.has_ppu_dot_hooks());
        let mmc3 = LoadedMapper::Mmc3(Mmc3::from_prg_chr(
            vec![0; 32 * 1024],
            vec![0; 8 * 1024],
            NametableMirroring::Vertical,
        ));
        assert!(mmc3.has_ppu_dot_hooks());
    }

    #[test]
    fn should_ignore_on_ppu_dot_for_unsupported_mappers() {
        let nrom = Nrom::from_prg_rom(vec![0; 32 * 1024]);
        let mut mapper = LoadedMapper::Nrom(nrom);
        // This should not panic
        mapper.on_ppu_dot(0, 0, true, 0x08);
    }

    /// An MMC3 ROM running `program` at `$8000` (IRQ handler at `$9000`)
    /// with the mapper IRQ already asserted.
    fn core_with_pending_irq(program: &[u8]) -> NesCore {
        let mut rom = vec![
            0x4E, 0x45, 0x53, 0x1A, 2, 0, 0x40, 0, 0, 0, 0, 0, 0, 0, 0, 0,
        ];
        let mut prg = vec![0xEA_u8; 32 * 1024]; // NOP sled
        prg[..program.len()].copy_from_slice(program);
        prg[0x7FFC..0x7FFE].copy_from_slice(&[0x00, 0x80]); // reset
        prg[0x7FFE..0x8000].copy_from_slice(&[0x00, 0x90]); // IRQ/BRK
        rom.extend_from_slice(&prg);
        let mut core = NesCore::new();
        core.load_ines_rom(&rom).expect("ROM loads");
        let Some(LoadedMapper::Mmc3(mmc3)) = core.mapper.as_mut() else {
            panic!("MMC3 expected");
        };
        mmc3.write_prg(0xC000, 0); // latch 0: IRQ on the next clock
        mmc3.write_prg(0xE001, 0);
        for dot in 0..=340 {
            mmc3.on_ppu_dot(0, dot, true, 0x08);
        }
        assert!(mmc3.irq_pending());
        core
    }

    /// An NROM core that plays every APU channel with a DMC sample whose
    /// end-of-sample IRQ restarts it, acknowledges frame IRQs, and polls
    /// `$4015` every 256 loop iterations: deferred APU stepping (ADR 0017)
    /// has to stop and catch up at each of those.
    fn apu_busy_core() -> NesCore {
        let program: &[u8] = &[
            0xA9, 0x8F, 0x8D, 0x10, 0x40, // DMC: IRQ on, rate 15
            0xA9, 0x00, 0x8D, 0x12, 0x40, // sample at $C000
            0xA9, 0x04, 0x8D, 0x13, 0x40, // 65 bytes
            0xA9, 0x1F, 0x8D, 0x15, 0x40, // all channels on
            0xA9, 0x00, 0x8D, 0x17, 0x40, // 4-step, frame IRQ on
            0xA9, 0xBF, 0x8D, 0x00, 0x40, // pulse 1
            0xA9, 0x08, 0x8D, 0x03, 0x40, 0xA9, 0x81, 0x8D, 0x08, 0x40, // triangle
            0xA9, 0x08, 0x8D, 0x0B, 0x40, 0xA9, 0x3F, 0x8D, 0x0C, 0x40, // noise
            0xA9, 0x08, 0x8D, 0x0F, 0x40, 0x58, // CLI
            0xE6, 0x01, 0xD0, 0xFC, // INC $01 / BNE
            0xAD, 0x15, 0x40, 0x85, 0x00, // LDA $4015 / STA $00
            0x4C, 0x38, 0x80, // JMP $8038
        ];
        let handler: &[u8] = &[
            0xAD, 0x15, 0x40, // LDA $4015 (acks the frame IRQ)
            0xA9, 0x1F, 0x8D, 0x15, 0x40, // restart DMC, ack its IRQ
            0xE6, 0x02, // INC $02
            0x40, // RTI
        ];
        let mut rom = vec![
            0x4E, 0x45, 0x53, 0x1A, 2, 1, 0x00, 0, 0, 0, 0, 0, 0, 0, 0, 0,
        ];
        let mut prg = vec![0xEA_u8; 32 * 1024];
        prg[..program.len()].copy_from_slice(program);
        prg[0x1000..0x1000 + handler.len()].copy_from_slice(handler);
        for (offset, byte) in prg[0x4000..0x4100].iter_mut().enumerate() {
            *byte = (offset as u8).wrapping_mul(0x5B) ^ 0x3C; // sample data
        }
        prg[0x7FFC..0x7FFE].copy_from_slice(&[0x00, 0x80]); // reset
        prg[0x7FFE..0x8000].copy_from_slice(&[0x00, 0x90]); // IRQ
        rom.extend_from_slice(&prg);
        rom.extend_from_slice(&[0; 8 * 1024]);
        let mut core = NesCore::new();
        core.load_ines_rom(&rom).expect("ROM loads");
        core
    }

    /// Deferring the APU across a whole frame (`StepFrame`) ends in exactly
    /// the state of catching it up after every instruction (`StepCpu`):
    /// DMC DMAs, DMC and frame IRQs, `$4015` reads and writes all land on
    /// the same cycles, and the same samples are queued.
    #[test]
    fn deferred_apu_stepping_matches_per_instruction_catch_up() {
        let mut framed = apu_busy_core();
        let mut stepped = apu_busy_core();
        for _ in 0..40 {
            framed.execute(Command::StepFrame).expect("frame");
            let frame = stepped.ppu.frame_counter();
            while stepped.ppu.frame_counter() == frame {
                stepped.execute(Command::StepCpu).expect("instruction");
            }
            assert_eq!(framed.apu_deferral.debt, 0);
            assert_eq!(framed.apu, stepped.apu);
            assert_eq!(framed.cpu.snapshot(), stepped.cpu.snapshot());
            assert_eq!(framed.state_hash(), stepped.state_hash());
        }
        // The program really exercised the paths that stop a deferral.
        assert!(framed.apu.dmc_fetch_count() > 100);
        assert!(framed.cpu.read_byte(0x0002) > 10, "IRQs taken");
        let mut framed_samples = [0_i16; 735];
        let mut stepped_samples = [0_i16; 735];
        framed.apu.fill_samples(&mut framed_samples, false);
        stepped.apu.fill_samples(&mut stepped_samples, false);
        assert_eq!(framed_samples, stepped_samples);
    }

    /// An NROM core running `program` at `$8000` (NMI handler at `$9000`),
    /// with the PPU parked so the next instruction starts at
    /// `(scanline, dot)`.
    fn nrom_core_at(program: &[u8], scanline: u16, dot: u16) -> NesCore {
        let mut rom = vec![
            0x4E, 0x45, 0x53, 0x1A, 2, 1, 0x00, 0, 0, 0, 0, 0, 0, 0, 0, 0,
        ];
        let mut prg = vec![0xEA_u8; 32 * 1024];
        prg[..program.len()].copy_from_slice(program);
        prg[0x7FFA..0x7FFC].copy_from_slice(&[0x00, 0x90]); // NMI
        prg[0x7FFC..0x7FFE].copy_from_slice(&[0x00, 0x80]); // reset
        rom.extend_from_slice(&prg);
        rom.extend_from_slice(&[0; 8 * 1024]);
        let mut core = NesCore::new();
        core.load_ines_rom(&rom).expect("ROM loads");
        core.ppu.write_register(0x2000, 0x80); // NMI on
        while (core.ppu.scanline(), core.ppu.dot()) != (scanline, dot) {
            core.ppu.step_dot();
        }
        core
    }

    /// `LDA $2002` reads on its 4th cycle, 9 dots after it starts.
    const LDA_2002: [u8; 3] = [0xAD, 0x02, 0x20];

    #[test]
    fn status_read_sees_vblank_set_during_the_instruction() {
        // The read lands on (241, 1), the edge dot: the old core answered
        // from the instruction start, missed the flag and cleared it.
        let mut core = nrom_core_at(&LDA_2002, 240, 333);
        core.execute(Command::StepCpu).expect("LDA");
        assert_eq!(core.cpu.a() & 0x80, 0x80, "flag seen on the read cycle");
        assert_eq!(core.ppu.status() & 0x80, 0, "and cleared by the read");
        assert_eq!(core.cpu_pc(), 0x8003, "NMI cancelled by the race");
    }

    /// `LDA $4015` with the frame sequencer parked `before` CPU cycles
    /// ahead of the instruction start relative to the first IRQ-flag cycle.
    fn apu_status_read_with_flag_rising_after(cycles: u16) -> u8 {
        let mut core = nrom_core_at(&[0xAD, 0x15, 0x40], 0, 0);
        while core.apu.total_cycles() < 7 {
            let _ = core.apu.step_cpu_cycle(false);
        }
        // Power-on is 4-step mode with the IRQ enabled; run the sequencer
        // up to `cycles` cycles before the flag rises.
        let mut apu = core.apu.clone();
        while !apu.irq_pending() {
            let _ = apu.step_cpu_cycle(false);
        }
        let rise = apu.total_cycles();
        while core.apu.total_cycles() + u64::from(cycles) < rise {
            let _ = core.apu.step_cpu_cycle(false);
        }
        core.execute(Command::StepCpu).expect("LDA");
        core.cpu.a()
    }

    #[test]
    fn apu_status_read_sees_the_frame_irq_raised_during_the_instruction() {
        // The read is on the 4th cycle: it sees a flag raised by the 3rd
        // cycle's APU step, which the instruction-start image missed.
        assert_eq!(apu_status_read_with_flag_rising_after(3) & 0x40, 0x40);
        assert_eq!(apu_status_read_with_flag_rising_after(4) & 0x40, 0);
    }

    /// Runs `BRK` starting at each dot from (240, 330) to (240, 340), with the NMI
    /// edge at (241, 1) in reach, and returns for each start whether the NMI
    /// hijacked the BRK (straight to the NMI vector).
    fn brk_hijacked_by_start_dot() -> Vec<bool> {
        (330..=340)
            .map(|dot| {
                let mut core = nrom_core_at(&[0x00], 240, dot);
                core.execute(Command::StepCpu).expect("BRK");
                let hijacked = core.cpu_pc() == 0x9000;
                let pushed_p = core.read_memory(0x0100 | u16::from(core.cpu.sp() + 1));
                if hijacked {
                    assert_ne!(pushed_p & 0x10, 0, "hijacked BRK still pushes B");
                } else {
                    // The IRQ/BRK vector is the NOP sled at $EAEA: the NMI
                    // waits for the handler's first instruction.
                    assert_eq!(core.cpu_pc(), 0xEAEA, "start dot {dot}");
                    core.execute(Command::StepCpu).expect("NOP");
                    assert_eq!(core.cpu_pc(), 0x9000, "NMI after one instruction");
                }
                hijacked
            })
            .collect()
    }

    #[test]
    fn nmi_hijacks_brk_only_before_the_vector_fetch() {
        // Later starts put the edge earlier in the BRK: once it is seen by
        // the hijack cycle, every later start hijacks too.
        let hijacked = brk_hijacked_by_start_dot();
        let first = hijacked.iter().position(|&h| h).expect("a hijack");
        assert!(
            first > 0,
            "an edge after the vector fetch waits: {hijacked:?}"
        );
        assert!(hijacked[first..].iter().all(|&h| h), "{hijacked:?}");
    }

    #[test]
    fn interrupt_poll_cycle_matches_the_6502() {
        assert_eq!(NesCore::interrupt_poll_cycle(0xEA, 2), 1);
        assert_eq!(NesCore::interrupt_poll_cycle(0xAD, 4), 3);
        // Taken branch on its page: polled on the operand cycle only.
        assert_eq!(NesCore::interrupt_poll_cycle(0x90, 3), 1);
        // Not taken, or crossing a page: the usual next-to-last cycle.
        assert_eq!(NesCore::interrupt_poll_cycle(0xD0, 2), 1);
        assert_eq!(NesCore::interrupt_poll_cycle(0xF0, 4), 3);
        assert_eq!(
            NesCore::interrupt_poll_cycle(0x00, 7),
            INTERRUPT_HIJACK_CYCLE
        );
    }

    #[test]
    fn oam_dma_from_the_ppu_registers_reads_them_with_side_effects() {
        // LDA #$20 ; STA $4014 with the VRAM address at $2000: the 256 DMA
        // reads hit $2000-$2007 mirrors, so $2007 is read 32 times.
        let mut core = nrom_core_at(&[0xA9, 0x20, 0x8D, 0x14, 0x40], 0, 0);
        core.ppu.write_register(0x2006, 0x20);
        core.ppu.write_register(0x2006, 0x00);
        for value in 0..40_u8 {
            core.ppu.write_register(0x2007, value);
        }
        core.ppu.write_register(0x2006, 0x20);
        core.ppu.write_register(0x2006, 0x00);
        core.execute(Command::StepCpu).expect("LDA");
        core.execute(Command::StepCpu).expect("STA $4014");
        assert_eq!(core.ppu.vram_addr() & 0x3FFF, 0x2000 + 32);
        // Byte 7 of each 8 came from $2007: the read buffer, one behind.
        assert_eq!(core.ppu_oam_byte(15), 0, "second $2007 read: $2000");
        assert_eq!(core.ppu_oam_byte(23), 1);
    }

    #[test]
    fn status_read_one_dot_early_suppresses_the_frame() {
        let mut core = nrom_core_at(&LDA_2002, 240, 332);
        core.execute(Command::StepCpu).expect("LDA");
        assert_eq!(core.cpu.a() & 0x80, 0);
        for _ in 0..100 {
            core.execute(Command::StepCpu).expect("NOP");
            assert_eq!(core.ppu.status() & 0x80, 0, "flag never set");
            assert!(core.cpu_pc() < 0x9000, "no NMI");
        }
    }

    #[test]
    fn status_read_a_cycle_later_is_unaffected() {
        let mut core = nrom_core_at(&LDA_2002, 240, 336);
        core.execute(Command::StepCpu).expect("LDA");
        assert_eq!(core.cpu.a() & 0x80, 0x80);
        assert_eq!(core.cpu_pc(), 0x9000, "edge before the poll: NMI taken");
    }

    #[test]
    fn enabling_nmi_in_vblank_waits_one_instruction() {
        // LDA #$00; STA $2000; LDA #$80; STA $2000; NOP
        let program = [
            0xA9, 0x00, 0x8D, 0x00, 0x20, 0xA9, 0x80, 0x8D, 0x00, 0x20, 0xEA,
        ];
        let mut core = nrom_core_at(&program, 245, 0);
        let _ = core.ppu.take_nmi_pending(); // the edge's NMI, long gone
        for _ in 0..4 {
            core.execute(Command::StepCpu).expect("setup");
        }
        assert_eq!(core.cpu_pc(), 0x800A, "the write lands after the poll");
        core.execute(Command::StepCpu).expect("NOP");
        assert_eq!(core.cpu_pc(), 0x9000, "taken after the next instruction");
    }

    #[test]
    fn cli_delays_a_pending_irq_by_one_instruction() {
        let mut core = core_with_pending_irq(&[0x58, 0xEA]); // CLI; NOP
        core.execute(Command::StepCpu).expect("CLI");
        assert_eq!(core.cpu_pc(), 0x8001, "no IRQ right after CLI");
        core.execute(Command::StepCpu).expect("NOP");
        assert_eq!(core.cpu_pc(), 0x9000, "IRQ after the next instruction");
    }

    #[test]
    fn irq_polled_during_sei_is_still_taken() {
        let mut core = core_with_pending_irq(&[0x58, 0x78]); // CLI; SEI
        core.execute(Command::StepCpu).expect("CLI");
        core.execute(Command::StepCpu).expect("SEI");
        assert_eq!(core.cpu_pc(), 0x9000);
    }

    #[test]
    fn nes2_board_without_work_ram_reads_open_bus() {
        // NES 2.0 NROM, PRG-RAM size 0.
        let mut rom = vec![
            0x4E, 0x45, 0x53, 0x1A, 2, 1, 0x00, 0x08, 0, 0, 0, 0, 0, 0, 0, 0,
        ];
        let mut prg = vec![0xEA_u8; 32 * 1024];
        prg[..5].copy_from_slice(&[0xA9, 0x42, 0x8D, 0x00, 0x60]); // LDA #$42; STA $6000
        prg[0x7FFC..0x7FFE].copy_from_slice(&[0x00, 0x80]);
        rom.extend_from_slice(&prg);
        rom.extend_from_slice(&[0; 8 * 1024]);
        let mut core = NesCore::new();
        core.load_ines_rom(&rom).expect("ROM loads");
        core.execute(Command::StepCpu).expect("LDA");
        core.execute(Command::StepCpu).expect("STA");
        assert_eq!(core.read_memory(0x6000), 0x60, "write lost, open bus");
    }

    #[test]
    fn should_return_false_for_irq_pending_unsupported_mappers() {
        let nrom = Nrom::from_prg_rom(vec![0; 32 * 1024]);
        let mapper = LoadedMapper::Nrom(nrom);
        assert!(!mapper.irq_pending());
    }

    #[test]
    fn should_return_true_for_irq_pending_when_mmc3_has_irq() {
        let mut mmc3 = Mmc3::from_prg_chr(vec![0; 32 * 1024], vec![], NametableMirroring::Vertical);
        // Force an IRQ
        mmc3.write_prg(0xC000, 1);
        mmc3.write_prg(0xC001, 0);
        mmc3.write_prg(0xE001, 0);
        for scanline in 0..2 {
            for dot in 0..=340 {
                mmc3.on_ppu_dot(scanline, dot, true, 0x08);
            }
        }
        let mapper = LoadedMapper::Mmc3(mmc3);
        assert!(mapper.irq_pending());
    }

    #[test]
    fn should_return_none_for_mirroring_override_unsupported_mappers() {
        let nrom = Nrom::from_prg_rom(vec![0; 32 * 1024]);
        let mapper = LoadedMapper::Nrom(nrom);
        assert_eq!(mapper.mirroring_override(), None);
    }

    #[test]
    fn should_return_none_for_chr_window_unsupported_mappers() {
        let nrom = Nrom::from_prg_rom(vec![0; 32 * 1024]);
        let mapper = LoadedMapper::Nrom(nrom);
        assert_eq!(mapper.fill_chr_window(&mut [0_u8; CHR_8K_BYTES]), None);
    }

    #[test]
    fn should_return_chr_window_for_gxrom() {
        let gxrom = Gxrom::from_prg_chr(vec![0; 32 * 1024], vec![]);
        let mapper = LoadedMapper::Gxrom(gxrom);
        assert!(mapper.fill_chr_window(&mut [0_u8; CHR_8K_BYTES]).is_some());
    }

    #[test]
    fn should_return_chr_window_for_cnrom() {
        let cnrom = Cnrom::from_prg_chr(vec![0; 32 * 1024], vec![]);
        let mapper = LoadedMapper::Cnrom(cnrom);
        assert!(mapper.fill_chr_window(&mut [0_u8; CHR_8K_BYTES]).is_some());
    }

    #[test]
    fn should_return_none_mirroring_override_for_nrom() {
        let nrom = Nrom::from_prg_rom(vec![0; 32 * 1024]);
        let mapper = LoadedMapper::Nrom(nrom);
        assert_eq!(mapper.mirroring_override(), None);
    }

    #[test]
    fn set_speed_returns_error_on_zero() {
        let mut core = NesCore::new();
        let result = core.execute(Command::SetSpeed(0));
        assert_eq!(result, Err(CoreError::InvalidSpeed(0)));
    }

    #[test]
    fn command_release_button_clears_controller_bit() {
        let mut core = NesCore::new();
        core.execute(Command::PressButton(Button::A)).unwrap();
        assert_ne!(core.controller_bits() & Button::A.bit_mask(), 0);
        core.execute(Command::ReleaseButton(Button::A)).unwrap();
        assert_eq!(core.controller_bits() & Button::A.bit_mask(), 0);

        core.execute(Command::PressButton2(Button::B)).unwrap();
        assert_ne!(core.controller2_bits() & Button::B.bit_mask(), 0);
        core.execute(Command::ReleaseButton2(Button::B)).unwrap();
        assert_eq!(core.controller2_bits() & Button::B.bit_mask(), 0);
    }

    #[test]
    fn command_power_cycle_resets_speed_to_default() {
        let mut core = NesCore::new();
        core.execute(Command::SetSpeed(2000)).unwrap();
        assert_eq!(core.speed_permille(), 2000);
        core.execute(Command::PowerCycle).unwrap();
        assert_eq!(core.speed_permille(), DEFAULT_SPEED_PERMILLE);
    }

    #[test]
    fn should_return_correct_bit_mask_for_all_buttons() {
        assert_eq!(Button::A.bit_mask(), 0b0000_0001);
        assert_eq!(Button::B.bit_mask(), 0b0000_0010);
        assert_eq!(Button::Select.bit_mask(), 0b0000_0100);
        assert_eq!(Button::Start.bit_mask(), 0b0000_1000);
        assert_eq!(Button::Up.bit_mask(), 0b0001_0000);
        assert_eq!(Button::Down.bit_mask(), 0b0010_0000);
        assert_eq!(Button::Left.bit_mask(), 0b0100_0000);
        assert_eq!(Button::Right.bit_mask(), 0b1000_0000);
    }

    #[test]
    fn should_return_correct_index_for_players() {
        assert_eq!(Player::One.index(), 0);
        assert_eq!(Player::Two.index(), 1);
    }

    #[test]
    fn core_query_returns_expected_variants() {
        let mut core = NesCore::new();
        // FpsMilli
        core.execute(Command::SetSpeed(2000)).unwrap();
        if let QueryResult::FpsMilli(fps) = core.query(CoreQuery::FpsMilli) {
            assert_eq!(fps, 120_000);
        } else {
            panic!("Expected FpsMilli");
        }

        // PpuFrameCounter
        if let QueryResult::PpuFrameCounter(frames) = core.query(CoreQuery::PpuFrameCounter) {
            assert_eq!(frames, 0);
        } else {
            panic!("Expected PpuFrameCounter");
        }

        // Registers
        if let QueryResult::Registers(regs) = core.query(CoreQuery::Registers) {
            assert_eq!(regs.pc, DEFAULT_START_PC);
        } else {
            panic!("Expected Registers");
        }

        // Memory
        if let QueryResult::Memory(val) = core.query(CoreQuery::Memory(0x0000)) {
            assert_eq!(val, 0);
        } else {
            panic!("Expected Memory");
        }
    }

    #[test]
    fn test_core_snapshot_mapper_delta() {
        let core1 = NesCore::new();
        let snap1 = core1.save_state();
        let core2 = NesCore::new();
        let mut snap2 = core2.save_state();

        let delta = snap1.mapper_delta(&snap2);
        assert!(delta.is_none());

        let delta = MapperDelta {
            kind: MapperDeltaKind::Replace(None),
        };
        snap2.apply_mapper_delta(&delta);
        assert!(snap2.mapper.is_none());
    }

    #[test]
    fn test_core_error_display() {
        assert_eq!(
            format!("{}", CoreError::UnsupportedCommand),
            "unsupported command"
        );
        assert_eq!(
            format!("{}", CoreError::InvalidSpeed(123)),
            "invalid speed multiplier: 123"
        );
        assert_eq!(
            format!(
                "{}",
                CoreError::RomLoadFailed(crate::rom::RomError::InvalidMagic)
            ),
            "rom load failed: invalid iNES magic header"
        );
        assert_eq!(
            format!(
                "{}",
                CoreError::CpuStepFailed(crate::cpu::CpuError::UnknownOpcode(0x12))
            ),
            "cpu step failed: unknown opcode 0x12"
        );
    }

    #[test]
    fn test_nescore_default() {
        let core = NesCore::default();
        assert!(core.mapper.is_none());
    }

    #[test]
    fn test_core_query_fps_and_frame() {
        let core = NesCore::new();
        let fps = core.query(CoreQuery::FpsMilli);
        assert!(matches!(fps, QueryResult::FpsMilli(_)));

        let p_frame = core.query(CoreQuery::PpuFrameCounter);
        assert!(matches!(p_frame, QueryResult::PpuFrameCounter(_)));
    }

    #[test]
    fn test_mapper_hash_components() {
        use crate::mapper::Axrom;
        use crate::mapper::Cnrom;
        use crate::mapper::Gxrom;
        use crate::mapper::Mmc1;
        use crate::mapper::Mmc3;
        use crate::mapper::Nrom;
        use crate::mapper::Uxrom;
        use crate::rom::NametableMirroring;

        let mut core = NesCore::new();

        let nrom = Nrom::from_prg_rom(vec![0; 32 * 1024]);
        core.mapper = Some(LoadedMapper::Nrom(nrom));
        assert_eq!(core.mapper_hash_component(), 0x10);

        let uxrom = Uxrom::from_prg_rom(vec![0; 64 * 1024]);
        core.mapper = Some(LoadedMapper::Uxrom(uxrom));
        assert_eq!(core.mapper_hash_component(), 0x20);

        let mmc1 = Mmc1::from_prg_rom(vec![0; 64 * 1024], 0);
        core.mapper = Some(LoadedMapper::Mmc1(mmc1));
        assert_eq!(core.mapper_hash_component(), 0x30);

        let cnrom = Cnrom::from_prg_chr(vec![0; 32 * 1024], vec![]);
        core.mapper = Some(LoadedMapper::Cnrom(cnrom));
        assert_eq!(core.mapper_hash_component(), 0x35);

        let axrom = Axrom::from_prg_rom(vec![0; 64 * 1024]);
        core.mapper = Some(LoadedMapper::Axrom(axrom));
        assert_eq!(core.mapper_hash_component(), 0x37);

        let gxrom = Gxrom::from_prg_chr(vec![0; 32 * 1024], vec![]);
        core.mapper = Some(LoadedMapper::Gxrom(gxrom));
        assert_eq!(core.mapper_hash_component(), 0x38);

        let mmc3 = Mmc3::from_prg_chr(vec![0; 64 * 1024], vec![], NametableMirroring::Vertical);
        core.mapper = Some(LoadedMapper::Mmc3(mmc3));
        let mmc3_hash = core.mapper_hash_component();
        let bank_8000 = core.mapper.as_ref().unwrap().read_prg(0x8000);
        let bank_a000 = core.mapper.as_ref().unwrap().read_prg(0xA000);
        assert_eq!(
            mmc3_hash,
            0x40 ^ ((bank_8000 as u64) << 8) ^ ((bank_a000 as u64) << 16)
        );
    }

    #[test]
    fn test_cheat_code_hash_component() {
        use core::str::FromStr;
        let mut core = NesCore::new();
        let code = crate::cheat_codes::CheatCode::from_str("SXTPOU").unwrap();
        core.cheat_codes.push(code.clone());
        let hash = core.cheat_code_hash_component();
        let compare = 0x1FF_u64;
        let expected_comp =
            u64::from(code.address()) ^ (u64::from(code.value()) << 16) ^ (compare << 24);
        let expected_hash = expected_comp.rotate_left(1);
        assert_eq!(hash, expected_hash);
    }
}

#[cfg(test)]
mod tests_rom_loader_internal {
    use super::*;
    use crate::rom::NametableMirroring;

    #[test]
    fn test_build_mapper_invalid_sizes() {
        let core = NesCore::new();
        assert!(core.build_gxrom(&[0; 10], &[0; 10]).is_err());
        assert!(
            core.build_mmc3(&[0; 10], &[0; 10], NametableMirroring::Vertical, None)
                .is_err()
        );
    }

    #[test]
    fn test_build_mapper_unsupported_prg_layouts() {
        let core = NesCore::new();

        // NROM
        let err = core
            .build_mapper_parts(0, &[0; 48 * 1024], &[], NametableMirroring::Horizontal)
            .unwrap_err();
        assert!(matches!(
            err,
            CoreError::RomLoadFailed(RomError::UnsupportedPrgLayout(49152))
        ));

        // MMC1
        let err = core
            .build_mapper_parts(1, &[0; 16 * 1024], &[], NametableMirroring::Horizontal)
            .unwrap_err();
        assert!(matches!(
            err,
            CoreError::RomLoadFailed(RomError::UnsupportedPrgLayout(16384))
        ));

        // UXROM
        let err = core
            .build_mapper_parts(2, &[0; 16 * 1024], &[], NametableMirroring::Horizontal)
            .unwrap_err();
        assert!(matches!(
            err,
            CoreError::RomLoadFailed(RomError::UnsupportedPrgLayout(16384))
        ));

        // CNROM
        let err = core
            .build_mapper_parts(3, &[0; 48 * 1024], &[], NametableMirroring::Horizontal)
            .unwrap_err();
        assert!(matches!(
            err,
            CoreError::RomLoadFailed(RomError::UnsupportedPrgLayout(49152))
        ));

        let err = core
            .build_mapper_parts(
                3,
                &[0; 16 * 1024],
                &[0; 10 * 1024],
                NametableMirroring::Horizontal,
            )
            .unwrap_err();
        assert!(matches!(
            err,
            CoreError::RomLoadFailed(RomError::UnsupportedPrgLayout(10240))
        ));

        // MMC3
        let err = core
            .build_mapper_parts(4, &[0; 16 * 1024], &[], NametableMirroring::Horizontal)
            .unwrap_err();
        assert!(matches!(
            err,
            CoreError::RomLoadFailed(RomError::UnsupportedPrgLayout(16384))
        ));

        let err = core
            .build_mapper_parts(
                4,
                &[0; 32 * 1024],
                &[0; 10 * 1024],
                NametableMirroring::Horizontal,
            )
            .unwrap_err();
        assert!(matches!(
            err,
            CoreError::RomLoadFailed(RomError::UnsupportedPrgLayout(10240))
        ));

        // AXROM
        let err = core
            .build_mapper_parts(7, &[0; 16 * 1024], &[], NametableMirroring::Horizontal)
            .unwrap_err();
        assert!(matches!(
            err,
            CoreError::RomLoadFailed(RomError::UnsupportedPrgLayout(16384))
        ));

        // GXROM
        let err = core
            .build_mapper_parts(66, &[0; 16 * 1024], &[], NametableMirroring::Horizontal)
            .unwrap_err();
        assert!(matches!(
            err,
            CoreError::RomLoadFailed(RomError::UnsupportedPrgLayout(16384))
        ));

        let err = core
            .build_mapper_parts(
                66,
                &[0; 32 * 1024],
                &[0; 10 * 1024],
                NametableMirroring::Horizontal,
            )
            .unwrap_err();
        assert!(matches!(
            err,
            CoreError::RomLoadFailed(RomError::UnsupportedPrgLayout(10240))
        ));

        // Unsupported Mapper
        let err = core
            .build_mapper_parts(99, &[0; 16 * 1024], &[], NametableMirroring::Horizontal)
            .unwrap_err();
        assert!(matches!(
            err,
            CoreError::RomLoadFailed(RomError::UnsupportedMapper(99))
        ));
    }

    #[test]
    fn test_build_new_mapper_size_validation_errors() {
        let core = NesCore::new();
        let mirror = NametableMirroring::Horizontal;

        // Mapper 11 (Color Dreams): PRG must be a positive multiple of 32KB;
        // CHR (when present) a multiple of 8KB.
        assert!(
            core.build_mapper_parts(11, &[0; 16 * 1024], &[], mirror)
                .is_err()
        );
        assert!(
            core.build_mapper_parts(11, &[0; 32 * 1024], &[0; 10 * 1024], mirror)
                .is_err()
        );

        // Mapper 71 (Camerica): PRG at least 32KB and a multiple of 16KB.
        assert!(
            core.build_mapper_parts(71, &[0; 8 * 1024], &[], mirror)
                .is_err()
        );

        // Mapper 206 (Namco-108): PRG >= 32KB, multiple of 8KB; CHR required and
        // a multiple of 8KB.
        assert!(
            core.build_mapper_parts(206, &[0; 16 * 1024], &[0; 8 * 1024], mirror)
                .is_err()
        );
        assert!(
            core.build_mapper_parts(206, &[0; 32 * 1024], &[], mirror)
                .is_err()
        );
        assert!(
            core.build_mapper_parts(206, &[0; 32 * 1024], &[0; 10 * 1024], mirror)
                .is_err()
        );

        // Mapper 69 (FME-7): PRG >= 16KB, multiple of 8KB; CHR multiple of 8KB.
        assert!(
            core.build_mapper_parts(69, &[0; 8 * 1024], &[], mirror)
                .is_err()
        );
        assert!(
            core.build_mapper_parts(69, &[0; 16 * 1024], &[0; 10 * 1024], mirror)
                .is_err()
        );

        // Mapper 9 (MMC2): PRG >= 32KB, multiple of 8KB; CHR >= 8KB, multiple of 4KB.
        assert!(
            core.build_mapper_parts(9, &[0; 16 * 1024], &[0; 8 * 1024], mirror)
                .is_err()
        );
        assert!(
            core.build_mapper_parts(9, &[0; 32 * 1024], &[0; 4 * 1024], mirror)
                .is_err()
        );

        // Mapper 10 (MMC4): PRG >= 32KB, multiple of 16KB; CHR >= 8KB, multiple of 4KB.
        assert!(
            core.build_mapper_parts(10, &[0; 16 * 1024], &[0; 8 * 1024], mirror)
                .is_err()
        );
        assert!(
            core.build_mapper_parts(10, &[0; 32 * 1024], &[0; 4 * 1024], mirror)
                .is_err()
        );
    }
}

#[cfg(test)]
mod tests_new_mapper_deltas {
    //! Covers the per-mapper `delta_to` / `snapshot_delta` / `apply_delta`
    //! fan-out arms added for mappers 11/71/206/69/9/10. Each round trip mutates
    //! a mapper, captures the delta, and asserts that applying it reconciles a
    //! fresh copy back to the mutated state.
    use super::*;

    fn round_trip(before: LoadedMapper, mutate: impl FnOnce(&mut LoadedMapper)) {
        let mut after = before.clone();
        mutate(&mut after);

        // Exercise the per-variant `chr_writable` fan-out arm.
        let _ = before.chr_writable();

        // The mutated mapper must produce a full-state snapshot delta for its
        // variant (exercises the `snapshot_delta` arm).
        assert!(
            after.snapshot_delta().is_some(),
            "mutated mapper should yield a snapshot delta"
        );

        // `delta_to` captures the mutation as a variant-specific delta...
        let delta = before
            .delta_to(&after)
            .expect("a mutated mapper must produce a delta");

        // ...and applying it reconciles a fresh copy of `before` into `after`.
        let mut target = before.clone();
        target.apply_delta(&delta, &[0_u8; CHR_8K_BYTES]);
        assert!(
            target.delta_to(&after).is_none(),
            "apply_delta should reconcile the mapper runtime state"
        );
    }

    #[test]
    fn colordreams_delta_round_trip() {
        let before = LoadedMapper::ColorDreams(ColorDreams::from_prg_chr(
            vec![0; 64 * 1024],
            vec![0; 8 * 1024],
        ));
        round_trip(before, |m| m.write_prg(0x8000, 0x01)); // select PRG bank 1
    }

    #[test]
    fn camerica_delta_round_trip() {
        let before = LoadedMapper::Camerica(Camerica::from_prg_rom(vec![0; 64 * 1024]));
        round_trip(before, |m| m.write_prg(0xC000, 0x02)); // select bank 2
    }

    #[test]
    fn namco108_delta_round_trip() {
        let before = LoadedMapper::Namco108(Namco108::from_prg_chr(
            vec![0; 64 * 1024],
            vec![0; 8 * 1024],
        ));
        round_trip(before, |m| {
            m.write_prg(0x8000, 6); // select register 6 (R6 -> $8000 slot)
            m.write_prg(0x8001, 3); // bank 3
        });
    }

    #[test]
    fn fme7_delta_round_trip() {
        let before = LoadedMapper::Fme7(Fme7::from_prg_chr(vec![0; 32 * 1024], vec![0; 8 * 1024]));
        round_trip(before, |m| {
            m.write_prg(0x8000, 0x09); // command: PRG reg for $8000 slot
            m.write_prg(0xA000, 3); // bank 3
        });
    }

    #[test]
    fn mmc2_delta_round_trip() {
        let before = LoadedMapper::Mmc2(Mmc2::from_prg_chr(vec![0; 32 * 1024], vec![0; 8 * 1024]));
        round_trip(before, |m| m.write_prg(0xA000, 2)); // select $8000 bank 2
    }

    #[test]
    fn mmc4_delta_round_trip() {
        let before = LoadedMapper::Mmc4(Mmc4::from_prg_chr(vec![0; 32 * 1024], vec![0; 8 * 1024]));
        round_trip(before, |m| m.write_prg(0xA000, 1)); // select $8000 bank 1
    }

    #[test]
    fn unchanged_new_mappers_produce_no_delta() {
        // The `then_some(..)` false path: an unmutated mapper yields no delta.
        let cd = LoadedMapper::ColorDreams(ColorDreams::from_prg_chr(
            vec![0; 64 * 1024],
            vec![0; 8 * 1024],
        ));
        assert!(cd.delta_to(&cd.clone()).is_none());
        let fme7 = LoadedMapper::Fme7(Fme7::from_prg_chr(vec![0; 32 * 1024], vec![0; 8 * 1024]));
        assert!(fme7.delta_to(&fme7.clone()).is_none());
    }
}

/// PPU dots of the 6502's next-to-last instruction cycle that run before it
/// samples IRQ and NMI. One dot, against `$2002` reads that see the PPU at
/// the start of their cycle, matches blargg's `ppu_vbl_nmi` NMI tests and
/// `mmc3_test_2` scanline timing to the dot.
const INTERRUPT_POLL_DOT: u32 = 1;

/// CPU cycles of the `BRK` / IRQ / NMI sequence.
const INTERRUPT_SEQUENCE_CYCLES: u64 = 7;

/// The most CPU cycles DMC sample fetches can add to one instruction, during
/// which the PPU and the mapper run on. A fetch stalls for 4 cycles, and
/// there are at most two: after `$4015` starts a sample the first byte can
/// move to the shift register at once, but the next one takes 8 output
/// clocks of at least 54 cycles.
///
/// Whether an interrupt can rise during an instruction must count them.
/// Otherwise an edge that only the stall brings into the instruction is
/// taken at its end, even when the CPU polled before the stall.
const MAX_DMC_STALL_CYCLES: u8 = 8;

/// Cycle of a `BRK` or IRQ sequence (1-based) on which the CPU last looks
/// at the NMI latch before fetching the vector: an NMI seen then makes it
/// fetch `$FFFA` instead of `$FFFE` (blargg `cpu_interrupts_v2` 2 and 3).
const INTERRUPT_HIJACK_CYCLE: u8 = 4;

/// An instruction's length and the cycle on which it polls interrupts
/// ([`NesCore::interrupt_poll_cycle`]), both 1-based bus cycles.
#[derive(Debug, Clone, Copy)]
struct InstructionCycles {
    total: u8,
    poll: u8,
}

/// When [`NesCore::step_single_instruction`] refreshes the register part of
/// the CPU's memory image.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ImageRefresh {
    /// Before the instruction, whatever it is.
    Always,
    /// Only if the instruction may read the image
    /// ([`Cpu::next_may_access_registers`]).
    WhenRead,
}

/// The CPU at the target of a backward jump, a candidate idle loop head.
#[derive(Debug, Clone, Copy)]
struct LoopHead {
    registers: CpuRegisters,
    /// CPU cycles of the instructions run since.
    round_cycles: u64,
}

/// Interrupt lines as the 6502 sampled them during an instruction.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct InterruptPoll {
    /// The IRQ line was high (and the IRQ could be taken).
    irq: bool,
    /// The NMI edge latch was set; a later edge waits one instruction.
    nmi: bool,
}

/// How [`NesCore::replay_cpu_bus_side_effects`] ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ReplayOutcome {
    /// Every cycle ran.
    Done,
    /// The `$2002` read on `bus_cycle` must return `value`: re-run the
    /// instruction with that override and resume the replay there.
    Rerun { bus_cycle: u8, value: u8 },
}

#[cfg(test)]
mod tests_api_coverage_gaps {
    use super::*;
    use crate::rom::NametableMirroring;

    #[test]
    fn test_core_snapshot_mapper_delta_coverage() {
        use crate::mapper::Mmc1;
        let mut core1 = NesCore::new();
        let mmc1 = Mmc1::from_prg_rom(vec![0; 64 * 1024], 0);
        core1.mapper = Some(LoadedMapper::Mmc1(mmc1.clone()));

        let mut core2 = NesCore::new();
        core2.mapper = Some(LoadedMapper::Mmc1(mmc1.clone()));

        let snap1 = core1.save_state();
        let mut snap2 = core2.save_state();

        // This triggers the `Some, Some` arm in CoreSnapshot::mapper_delta
        let delta = snap1.mapper_delta(&snap2);

        // Apply mapper delta
        if let Some(d) = delta {
            snap2.apply_mapper_delta(&d);
        } else {
            // Force apply a Replace delta
            let d = MapperDelta {
                kind: MapperDeltaKind::Replace(core2.mapper.clone()),
            };
            snap2.apply_mapper_delta(&d);
        }

        // Force chr_writable path by using MMC3 (which has writable CHR if RAM)
        let mut core3 = NesCore::new();
        let mmc3 = crate::mapper::Mmc3::from_prg_chr(
            vec![0; 64 * 1024],
            vec![0; 8 * 1024],
            NametableMirroring::Vertical,
        );
        core3.mapper = Some(LoadedMapper::Mmc3(mmc3.clone()));

        let snap3 = core3.save_state();
        let mut snap4 = core3.save_state();

        // Modify PPU CHR so they differ, triggering `self.ppu.chr != after.ppu.chr`
        // AND `after_mapper.chr_writable()` is true for MMC3.
        snap4.ppu.chr[0] = 99;

        let diff = snap3.mapper_delta(&snap4);

        // Apply delta if returned
        if let Some(d) = diff {
            let mut snap_apply = core3.save_state();
            snap_apply.apply_mapper_delta(&d);
        }

        // Replace from different mapper type
        let diff2 = snap1.mapper_delta(&snap4);
        assert!(diff2.is_some());
    }

    #[test]
    fn test_execute_unsupported_commands_returns_ok() {
        let mut core = NesCore::new();

        // Check `execute` match arms like `SetSpeed`
        core.execute(Command::SetSpeed(1500)).unwrap();
        assert_eq!(core.speed_permille(), 1500);
    }
}
