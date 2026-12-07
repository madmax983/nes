//! #1516: every `u16` the CPU (or a restored save state) can feed into the
//! PPU's `$2007` data port decodes to an in-bounds index.
//!
//! Mirrors `Ppu::read_ppu_data` / `Ppu::write_ppu_data` /
//! `Ppu::nametable_index` / `Ppu::palette_index` in
//! `crates/nes-core/src/ppu.rs`. The PPU's `v` register is 15 bits wide but
//! its address bus is 14 bits, so the address is masked with `0x3FFF` first.

use vstd::prelude::*;

verus! {

pub enum PpuTarget {
    Chr(usize),
    Nametable(usize),
    Palette(usize),
}

pub open spec fn target_in_bounds(t: PpuTarget) -> bool {
    match t {
        PpuTarget::Chr(i) => i < 0x2000,
        PpuTarget::Nametable(i) => i < 0x800,
        PpuTarget::Palette(i) => i < 32,
    }
}

/// Mirroring: 0 = vertical, 1 = horizontal, 2 = one-screen lower,
/// anything else = one-screen upper.
pub fn decode_ppu_addr(addr: u16, mirroring: u8) -> (t: PpuTarget)
    ensures target_in_bounds(t)
{
    let m: u16 = addr & 0x3FFF;
    assert(addr & 0x3FFFu16 <= 0x3FFFu16) by (bit_vector);
    if m < 0x2000 {
        PpuTarget::Chr(m as usize)
    } else if m < 0x3F00 {
        let base: u16 = if m >= 0x3000 { m - 0x1000 } else { m };
        let within: u16 = (base - 0x2000) % 0x1000;
        let table: u16 = within / 0x0400;
        let offset: u16 = within % 0x0400;
        let physical: u16 = if mirroring == 0 {
            if table == 0 || table == 2 { 0 } else { 1 }
        } else if mirroring == 1 {
            if table == 0 || table == 1 { 0 } else { 1 }
        } else if mirroring == 2 {
            0
        } else {
            1
        };
        PpuTarget::Nametable((physical * 0x0400 + offset) as usize)
    } else {
        let raw: u16 = (m - 0x3F00) % 32;
        let index: u16 = if raw == 0x10 || raw == 0x14 || raw == 0x18 || raw == 0x1C {
            raw - 0x10
        } else {
            raw
        };
        PpuTarget::Palette(index as usize)
    }
}

/// Snapshot restore keeps `v`/`t` within 15 bits.
pub fn restore_loopy(reg: u16) -> (r: u16)
    ensures r <= 0x7FFF
{
    assert(reg & 0x7FFFu16 <= 0x7FFFu16) by (bit_vector);
    reg & 0x7FFF
}

} // verus!

fn main() {}
