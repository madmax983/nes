//! Cartridge PRG mapper abstractions and implementations.

mod axrom;
mod camerica;
mod cnrom;
mod colordreams;
mod fme7;
mod gxrom;
mod mmc1;
mod mmc2;
mod mmc3;
mod mmc4;
mod mmc5;
mod namco108;
mod nrom;
mod uxrom;

pub use axrom::Axrom;
pub(crate) use axrom::AxromState;
pub use camerica::Camerica;
pub(crate) use camerica::CamericaState;
pub use cnrom::Cnrom;
pub(crate) use cnrom::CnromState;
pub use colordreams::ColorDreams;
pub(crate) use colordreams::ColorDreamsState;
pub use fme7::Fme7;
pub(crate) use fme7::Fme7State;
pub use gxrom::Gxrom;
pub(crate) use gxrom::GxromState;
pub use mmc1::Mmc1;
pub(crate) use mmc1::Mmc1State;
pub use mmc2::Mmc2;
pub(crate) use mmc2::Mmc2State;
pub use mmc3::Mmc3;
pub(crate) use mmc3::Mmc3State;
pub use mmc4::Mmc4;
pub(crate) use mmc4::Mmc4State;
pub use mmc5::Mmc5;
pub(crate) use mmc5::Mmc5State;
pub use namco108::Namco108;
pub(crate) use namco108::Namco108State;
pub use nrom::Nrom;
pub use uxrom::Uxrom;
pub(crate) use uxrom::UxromState;

/// Common PRG read/write contract for cartridge mappers.
///
/// Addresses are CPU PRG-space addresses (`0x8000..=0xFFFF`).
///
/// Mappers intercept CPU reads and writes to provide bank switching and external hardware logic.
///
/// ## Examples
///
/// ```
/// use nes_core::mapper::Mapper;
///
/// struct DummyMapper { prg: Vec<u8> }
/// impl Mapper for DummyMapper {
///     fn read_prg(&self, addr: u16) -> u8 {
///         self.prg[(addr - 0x8000) as usize % self.prg.len()]
///     }
///     fn write_prg(&mut self, _addr: u16, _value: u8) {}
/// }
/// ```
pub trait Mapper {
    /// Reads a byte from mapped PRG space.
    fn read_prg(&self, addr: u16) -> u8;
    /// Handles mapper register writes in PRG space.
    fn write_prg(&mut self, addr: u16, value: u8);

    /// The 8 KiB the CPU reads at `$8000 + slot * $2000` (`slot` in `0..4`),
    /// when it is one contiguous slice of the mapper's PRG memory.
    ///
    /// Lets the core rebuild its flat `$8000-$FFFF` image with four slice
    /// copies after a mapper register write instead of 32 Ki calls to
    /// [`Self::read_prg`]. Must agree byte for byte with `read_prg`; the
    /// default `None` makes the core fall back to `read_prg`.
    fn prg_slot(&self, slot: usize) -> Option<&[u8]> {
        let _ = slot;
        None
    }
}

/// Bytes in one [`Mapper::prg_slot`] window.
pub const PRG_SLOT_BYTES: usize = 8 * 1024;

/// What a disabled PRG-RAM chip reads as (open bus approximated as `$FF`),
/// for `prg_ram_window` methods that must return a slice.
static PRG_RAM_OPEN_BUS: [u8; PRG_SLOT_BYTES] = [0xFF; PRG_SLOT_BYTES];

/// The 8 KiB `slot` half of a 16 KiB bank or quarter of a 32 KiB bank:
/// `bank_bytes`-sized bank `bank` of `prg`, at slot offset `slot` within
/// the `$8000` window. `None` if it runs past the end of `prg`.
fn banked_slot(prg: &[u8], bank: usize, bank_bytes: usize, slot: usize) -> Option<&[u8]> {
    let within = (slot * PRG_SLOT_BYTES) % bank_bytes;
    let start = bank.checked_mul(bank_bytes)?.checked_add(within)?;
    prg.get(start..start.checked_add(PRG_SLOT_BYTES)?)
}

/// The slot of a mapper that mirrors its PRG across `$8000-$FFFF` with
/// `addr - $8000` taken modulo the PRG size (NROM, CNROM). Only sizes that
/// are a whole number of slots map slots to contiguous slices.
fn mirrored_slot(prg: &[u8], slot: usize) -> Option<&[u8]> {
    if prg.is_empty() || !prg.len().is_multiple_of(PRG_SLOT_BYTES) {
        return None;
    }
    let start = (slot * PRG_SLOT_BYTES) % prg.len();
    prg.get(start..start + PRG_SLOT_BYTES)
}

#[cfg(test)]
mod batch_tests;
