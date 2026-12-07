//! #1519: `nes-relay`'s `read_line_bounded` never returns more than `limit`
//! bytes.
//!
//! The relay copies at most `take_len(total, available, limit)` raw bytes per
//! buffer fill and decodes them as strict UTF-8 (no lossy expansion), so the
//! returned line's byte length equals the number of bytes consumed. This
//! file proves the consumed count never exceeds `limit`.

use vstd::prelude::*;

verus! {

/// Bytes to take from one `fill_buf` chunk.
pub fn take_len(total: usize, available: usize, limit: usize) -> (n: usize)
    requires total <= limit
    ensures
        n <= available,
        total + n <= limit,
        (total + available <= limit) ==> n == available,
{
    let room = limit - total;
    if available > room { room } else { available }
}

/// The read loop over a sequence of chunk sizes keeps `total <= limit`.
pub fn bounded_total(chunks: &Vec<usize>, limit: usize) -> (total: usize)
    ensures total <= limit
{
    let mut total: usize = 0;
    let mut i: usize = 0;
    while i < chunks.len()
        invariant
            total <= limit,
            i <= chunks.len(),
        decreases chunks.len() - i,
    {
        if total == limit {
            break;
        }
        let n = take_len(total, chunks[i], limit);
        total = total + n;
        i = i + 1;
    }
    total
}

} // verus!

fn main() {}
