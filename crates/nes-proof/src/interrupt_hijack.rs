//! NMI hijacking of `BRK` and IRQ sequences (ADR 0013).
//!
//! `NesCore` runs a `BRK` (an instruction) or an IRQ sequence for 7 cycles
//! and looks at the NMI latch once, on `INTERRUPT_HIJACK_CYCLE` (4): a
//! latched NMI is taken there by fetching `$FFFA` instead of `$FFFE` and
//! clears the latch; otherwise the latch is left alone, nothing is polled
//! at the end of the sequence, and the NMI runs after the handler's first
//! instruction. Modelled with the latch as the sequence starts and an NMI
//! edge on cycle `edge` (1-7; 8 = none in the sequence). Proved:
//!
//! - the vector is `$FFFA` exactly when an NMI is latched by the hijack
//!   cycle, a step function of the edge time with no gaps;
//! - the latch is left set exactly when an edge came after the hijack
//!   cycle, so an NMI in the sequence is never lost: one that does not
//!   hijack is still pending for after the handler's first instruction;
//! - with no NMI at all the sequence uses `$FFFE` and leaves no latch.

use vstd::prelude::*;

verus! {

pub const SEQUENCE_CYCLES: u8 = 7;
pub const HIJACK_CYCLE: u8 = 4;

/// `(vector_is_nmi, latch_after)` for a sequence whose NMI edge is on cycle
/// `edge` (8: no edge), starting with latch `latch_before`.
pub fn run_sequence(latch_before: bool, edge: u8) -> (r: (bool, bool))
    requires 1 <= edge <= 8,
    ensures
        r.0 == (latch_before || edge <= HIJACK_CYCLE),
        r.1 == (HIJACK_CYCLE < edge <= SEQUENCE_CYCLES),
        !latch_before && edge > SEQUENCE_CYCLES ==> !r.0 && !r.1,
{
    let mut latch = latch_before;
    let mut vector_nmi = false;
    let mut cycle: u8 = 1;
    while cycle <= SEQUENCE_CYCLES
        invariant
            1 <= cycle <= SEQUENCE_CYCLES + 1,
            1 <= edge <= 8,
            vector_nmi == (cycle > HIJACK_CYCLE && (latch_before || edge <= HIJACK_CYCLE)),
            latch == (if cycle > HIJACK_CYCLE { HIJACK_CYCLE < edge < cycle }
                else { latch_before || edge < cycle }),
        decreases SEQUENCE_CYCLES + 1 - cycle,
    {
        if cycle == edge {
            latch = true;
        }
        if cycle == HIJACK_CYCLE && latch {
            vector_nmi = true;
            latch = false;
        }
        cycle = cycle + 1;
    }
    (vector_nmi, latch)
}

} // verus!

fn main() {}
