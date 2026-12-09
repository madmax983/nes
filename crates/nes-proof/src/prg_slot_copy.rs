//! Copying a mapper's PRG window as four 8 KiB slots (`Mapper::prg_slot`)
//! reads the same bytes as `read_prg` per address.
//!
//! Mirrors `banked_slot` / `mirrored_slot` in
//! `crates/nes-core/src/mapper/mod.rs` and the per-address bank arithmetic
//! of the mappers' `read_prg` (`bank * B + ((addr - $8000) mod B)` for a
//! bank size `B` of 8, 16 or 32 KiB, or `(addr - $8000) mod len` for
//! NROM/CNROM).
//!
//! 1. **Banked.** Byte `i` of slot `s` is at `bank * B + (s * 8K mod B) + i`,
//!    which equals `read_prg`'s offset for `addr = $8000 + s * 8K + i`
//!    because an 8 KiB slot never straddles a bank boundary
//!    (`lemma_banked_slot_offset`).
//! 2. **Mirrored.** For a PRG size that is a whole number of slots, byte `i`
//!    of slot `s` is at `(s * 8K mod len) + i`, again `read_prg`'s offset
//!    (`lemma_mirrored_slot_offset`).

use vstd::arithmetic::div_mod::lemma_fundamental_div_mod_converse;
use vstd::prelude::*;

verus! {

pub open spec fn slot_bytes() -> int { 8192 }

pub proof fn lemma_banked_slot_offset(bank: int, bank_bytes: int, slot: int, i: int)
    requires
        bank >= 0,
        bank_bytes == 8192 || bank_bytes == 16384 || bank_bytes == 32768,
        0 <= slot < 4,
        0 <= i < slot_bytes(),
    ensures
        bank * bank_bytes + (slot * slot_bytes()) % bank_bytes + i
            == bank * bank_bytes + (slot * slot_bytes() + i) % bank_bytes,
{
    // Four slots and three bank sizes: check each concrete case.
    assert(slot == 0 || slot == 1 || slot == 2 || slot == 3);
    assert((slot * slot_bytes()) % bank_bytes + i == (slot * slot_bytes() + i) % bank_bytes)
        by (nonlinear_arith)
        requires
            bank_bytes == 8192 || bank_bytes == 16384 || bank_bytes == 32768,
            slot == 0 || slot == 1 || slot == 2 || slot == 3,
            0 <= i < 8192,
    {}
}

pub proof fn lemma_mirrored_slot_offset(units: int, slot: int, i: int)
    requires
        units >= 1,
        0 <= slot < 4,
        0 <= i < slot_bytes(),
    ensures
        (slot * slot_bytes()) % (units * slot_bytes()) + i
            == (slot * slot_bytes() + i) % (units * slot_bytes()),
{
    let len = units * slot_bytes();
    let q = slot / units;
    let r = slot % units;
    assert(slot == q * units + r && 0 <= r < units) by (nonlinear_arith)
        requires units >= 1, 0 <= slot, q == slot / units, r == slot % units;
    // slot * 8K = q * len + r * 8K with 0 <= r * 8K + i < len.
    assert(slot * 8192 == q * len + r * 8192) by (nonlinear_arith)
        requires slot == q * units + r, len == units * 8192;
    assert(0 <= r * 8192 + i < len) by (nonlinear_arith)
        requires 0 <= r < units, 0 <= i < 8192, len == units * 8192;
    lemma_fundamental_div_mod_converse(slot * 8192, len, q, r * 8192);
    lemma_fundamental_div_mod_converse(slot * 8192 + i, len, q, r * 8192 + i);
}

} // verus!

fn main() {}
