//! Cycle-exact `$2002` and `$4015` reads by re-running an instruction
//! (issue #1531, ADR 0011; `$4015` since ADR 0012).
//!
//! `NesCore::step_single_instruction` runs the CPU over the whole
//! instruction against a register image taken at its start, then
//! `replay_cpu_bus_side_effects` catches the hardware up cycle by cycle from
//! `resume`. At a `$2002` read whose latched value differs from `PPUSTATUS`
//! on that cycle it stops (the hardware has run `cycle - 1` cycles), the
//! core restores the registers, pins that value to that bus cycle with
//! `Cpu::set_read_override`, re-runs the instruction and resumes the replay
//! at that cycle.
//!
//! The model: `status[c]` is `PPUSTATUS` on cycle `c`. It depends only on
//! the hardware cycles and side effects before `c`, which a re-run does not
//! change (the CPU's bus pattern up to `c` is the same), so it is a fixed
//! input. The CPU sees `ov_val[c]` where an override is set, the image
//! value elsewhere. Proved:
//!
//! - the loop ends (each re-run pins a cycle that was not pinned, at or
//!   after `resume`, so `2 * resume + pinned(resume)` strictly grows);
//! - every `$2002` read of the final run returned `status` of its cycle;
//! - every cycle's hardware time and side effects ran exactly once.

use vstd::prelude::*;

verus! {

/// The longest 6502 instruction, in cycles (`Cpu`'s `MAX_READ_OVERRIDE_CYCLE`).
pub const MAX_CYCLES: usize = 8;

/// What the CPU's read on cycle `c` returns.
pub open spec fn seen(ov_set: Seq<bool>, ov_val: Seq<u8>, image: u8, c: int) -> u8 {
    if ov_set[c] { ov_val[c] } else { image }
}

/// Runs one instruction of `cycles` cycles with `$2002` reads on the cycles
/// where `reads[c]`, and returns how many times each cycle was replayed and
/// the value each read finally returned.
pub fn step_instruction(
    cycles: usize,
    reads: &Vec<bool>,
    image: u8,
    status: &Vec<u8>,
) -> (r: (Vec<u8>, Vec<u8>))
    requires
        1 <= cycles <= MAX_CYCLES,
        reads.len() == MAX_CYCLES + 1,
        status.len() == MAX_CYCLES + 1,
    ensures
        r.0.len() == MAX_CYCLES + 1,
        r.1.len() == MAX_CYCLES + 1,
        forall|c: int| 1 <= c <= cycles ==> r.0[c] == 1,
        forall|c: int| 1 <= c <= cycles && reads[c] ==> r.1[c] == status[c],
{
    let mut ov_set: Vec<bool> = Vec::new();
    let mut ov_val: Vec<u8> = Vec::new();
    let mut applied: Vec<u8> = Vec::new();
    let mut i: usize = 0;
    while i <= MAX_CYCLES
        invariant
            i <= MAX_CYCLES + 1,
            ov_set.len() == i,
            ov_val.len() == i,
            applied.len() == i,
            forall|c: int| 0 <= c < i ==> !ov_set[c] && applied[c] == 0,
        decreases MAX_CYCLES + 1 - i,
    {
        ov_set.push(false);
        ov_val.push(0);
        applied.push(0);
        i = i + 1;
    }

    let mut resume: usize = 1;
    loop
        invariant
            1 <= cycles <= MAX_CYCLES,
            reads.len() == MAX_CYCLES + 1,
            status.len() == MAX_CYCLES + 1,
            ov_set.len() == MAX_CYCLES + 1,
            ov_val.len() == MAX_CYCLES + 1,
            applied.len() == MAX_CYCLES + 1,
            1 <= resume <= cycles,
            // Cycles before `resume` ran once; the rest not yet.
            forall|c: int| 1 <= c < resume ==> applied[c] == 1,
            forall|c: int| resume <= c <= MAX_CYCLES ==> applied[c] == 0,
            // A pinned value is the cycle's status.
            forall|c: int| 0 <= c <= MAX_CYCLES && ov_set[c] ==> ov_val[c] == status[c],
            // Reads already replayed matched.
            forall|c: int| 1 <= c < resume && reads[c]
                ==> seen(ov_set@, ov_val@, image, c) == status[c],
        decreases 2 * (MAX_CYCLES + 1) - (2 * resume + if ov_set[resume as int] { 1usize } else { 0 }),
    {
        // One replay pass from `resume`, stopping at a mismatching read.
        let mut c = resume;
        let mut mismatch = false;
        while c <= cycles && !mismatch
            invariant
                1 <= cycles <= MAX_CYCLES,
                reads.len() == MAX_CYCLES + 1,
                status.len() == MAX_CYCLES + 1,
                ov_set.len() == MAX_CYCLES + 1,
                ov_val.len() == MAX_CYCLES + 1,
                applied.len() == MAX_CYCLES + 1,
                1 <= resume <= c <= cycles + 1,
                mismatch ==> c <= cycles && reads[c as int]
                    && seen(ov_set@, ov_val@, image, c as int) != status[c as int],
                forall|k: int| 1 <= k < c ==> applied[k] == 1,
                forall|k: int| c <= k <= MAX_CYCLES ==> applied[k] == 0,
                forall|k: int| 0 <= k <= MAX_CYCLES && ov_set[k] ==> ov_val[k] == status[k],
                forall|k: int| 1 <= k < c && reads[k]
                    ==> seen(ov_set@, ov_val@, image, k) == status[k],
            decreases 2 * (cycles + 1 - c) + if mismatch { 0usize } else { 1 },
        {
            let value = if ov_set[c] { ov_val[c] } else { image };
            if reads[c] && value != status[c] {
                mismatch = true;
            } else {
                applied.set(c, 1);
                c = c + 1;
            }
        }
        if !mismatch {
            assert(c == cycles + 1);
            let mut seen_values: Vec<u8> = Vec::new();
            let mut k: usize = 0;
            while k <= MAX_CYCLES
                invariant
                    k <= MAX_CYCLES + 1,
                    seen_values.len() == k,
                    ov_set.len() == MAX_CYCLES + 1,
                    ov_val.len() == MAX_CYCLES + 1,
                    forall|j: int| 0 <= j < k ==> seen_values[j] == seen(ov_set@, ov_val@, image, j),
                decreases MAX_CYCLES + 1 - k,
            {
                seen_values.push(if ov_set[k] { ov_val[k] } else { image });
                k = k + 1;
            }
            return (applied, seen_values);
        }
        // The mismatching cycle cannot have been pinned already (a pinned
        // value is its status), so pinning it grows the measure. Cycles
        // `resume..c` ran in this pass; the re-run resumes at `c`.
        let at = c;
        assert(!ov_set[at as int]);
        ov_set.set(at, true);
        ov_val.set(at, status[at]);
        assert forall|k: int| 1 <= k < at && reads[k]
            implies seen(ov_set@, ov_val@, image, k) == status[k] by {
            assert(k != at);
        }
        resume = at;
    }
}

} // verus!

fn main() {}
