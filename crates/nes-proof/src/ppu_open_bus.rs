//! The PPU I/O latch ("open bus", ADR 0014): `Ppu::cpu_read_value`,
//! `Ppu::refresh_open_bus` and `Ppu::decayed_open_bus`.
//!
//! A read returns the register's driven bits and the decayed latch
//! elsewhere; a refresh overwrites exactly the masked bits. Proved:
//!
//! - a read never shows a latch bit inside the driven mask, nor a register
//!   bit outside it;
//! - decay only clears bits (the decayed latch is a subset of the latch);
//! - after `refresh(value, mask)` the masked bits of the latch equal
//!   `value`'s and the others are the decayed latch's, so a refresh can
//!   never resurrect a decayed bit outside its mask.

use vstd::prelude::*;

verus! {

/// `Ppu::cpu_read_value` from the driven `(value, driven)` pair.
pub fn read_value(value: u8, driven: u8, decayed: u8) -> (r: u8)
    ensures
        r & driven == value & driven,
        r & !driven == decayed & !driven,
{
    let r = (value & driven) | (decayed & !driven);
    assert(r & driven == value & driven) by (bit_vector)
        requires r == (value & driven) | (decayed & !driven);
    assert(r & !driven == decayed & !driven) by (bit_vector)
        requires r == (value & driven) | (decayed & !driven);
    r
}

/// `Ppu::decayed_open_bus`: clears the bits in `stale`.
pub fn decay(latch: u8, stale: u8) -> (r: u8)
    ensures r & latch == r, r & stale == 0,
{
    let r = latch & !stale;
    assert(r & latch == r && r & stale == 0) by (bit_vector)
        requires r == latch & !stale;
    r
}

/// `Ppu::refresh_open_bus` on the decayed latch.
pub fn refresh(decayed: u8, value: u8, mask: u8) -> (r: u8)
    ensures
        r & mask == value & mask,
        r & !mask == decayed & !mask,
{
    let r = (decayed & !mask) | (value & mask);
    assert(r & mask == value & mask && r & !mask == decayed & !mask) by (bit_vector)
        requires r == (decayed & !mask) | (value & mask);
    r
}

} // verus!

fn main() {}
