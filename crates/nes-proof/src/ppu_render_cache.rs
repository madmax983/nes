//! The two PPU hot-loop caches return exactly what the uncached code did.
//!
//! Mirrors `crates/nes-core/src/ppu.rs`:
//!
//! 1. Sprite slot cache (`Ppu::nth_scanline_sprite` /
//!    `Ppu::scan_scanline_sprite_slots`). The old code rescanned all 64 OAM
//!    entries for every slot lookup, counting in-range sprites and stopping
//!    after eight. The cache scans once and stores the first eight in-range
//!    OAM indices. `nth_uncached` models the old scan, `build_slots` the
//!    cache builder; both are proved against the spec `slots`, so a cache
//!    lookup `slots[slot]` equals the old answer.
//!
//! 2. Background tile span (`Ppu::load_bg_tile`; the scanline fill in
//!    `Ppu::prepare_bg_line` steps tile by tile the same way). After a
//!    full lookup at pixel `x0`, pixels in `[x0 - o, x0 + 8 - o)` with
//!    `o = (x0 + scroll_x) % 8` reuse the cached tile. `lemma_span_same_tile`
//!    proves every such pixel lands in the same 8-pixel tile column (so the
//!    tile cache key is identical) and that the bit index used by the fast
//!    path equals the one the full path computes.

use vstd::prelude::*;

verus! {

pub open spec fn in_range(y: u8, scanline: int, height: int) -> bool {
    let top = y as int + 1;
    top <= scanline && scanline < top + height
}

/// OAM indices of the first (at most eight) sprites among `ys[0..n]` whose
/// rows cover `scanline`, in OAM order.
pub open spec fn slots(ys: Seq<u8>, n: int, scanline: int, height: int) -> Seq<int>
    decreases n,
{
    if n <= 0 {
        Seq::empty()
    } else {
        let prev = slots(ys, n - 1, scanline, height);
        if prev.len() < 8 && in_range(ys[n - 1], scanline, height) {
            prev.push(n - 1)
        } else {
            prev
        }
    }
}

proof fn lemma_slots_len(ys: Seq<u8>, n: int, scanline: int, height: int)
    ensures
        slots(ys, n, scanline, height).len() <= 8,
        forall|k: int| 0 <= k < slots(ys, n, scanline, height).len()
            ==> 0 <= #[trigger] slots(ys, n, scanline, height)[k] < n,
    decreases n,
{
    if n > 0 {
        lemma_slots_len(ys, n - 1, scanline, height);
    }
}

/// `slots(i)` is a prefix of `slots(j)` for `i <= j`, and once eight slots
/// are found the list stops growing.
proof fn lemma_slots_prefix(ys: Seq<u8>, i: int, j: int, scanline: int, height: int)
    requires
        0 <= i <= j,
    ensures
        slots(ys, i, scanline, height).len() <= slots(ys, j, scanline, height).len(),
        forall|k: int| 0 <= k < slots(ys, i, scanline, height).len()
            ==> #[trigger] slots(ys, j, scanline, height)[k] == slots(ys, i, scanline, height)[k],
        slots(ys, i, scanline, height).len() == 8
            ==> slots(ys, j, scanline, height) == slots(ys, i, scanline, height),
    decreases j - i,
{
    if j > i {
        lemma_slots_prefix(ys, i, j - 1, scanline, height);
    }
}

/// The pre-cache lookup: walk OAM counting in-range sprites, return the
/// `slot`-th, stop after eight.
pub fn nth_uncached(ys: &Vec<u8>, scanline: u16, height: u8, slot: usize) -> (r: Option<usize>)
    requires
        ys.len() == 64,
        height == 8 || height == 16,
    ensures
        ({
            let s = slots(ys@, 64, scanline as int, height as int);
            match r {
                Some(i) => slot < s.len() && s[slot as int] == i as int,
                None => slot >= s.len(),
            }
        }),
{
    let mut count: usize = 0;
    let mut i: usize = 0;
    while i < 64
        invariant
            ys.len() == 64,
            height == 8 || height == 16,
            0 <= i <= 64,
            count == slots(ys@, i as int, scanline as int, height as int).len(),
            count <= slot || count == 0,
            count < 8,
        decreases 64 - i,
    {
        let top: u16 = ys[i] as u16 + 1;
        proof {
            lemma_slots_len(ys@, i as int, scanline as int, height as int);
        }
        if top <= scanline && scanline < top + height as u16 {
            assert(in_range(ys@[i as int], scanline as int, height as int));
            if count == slot {
                proof {
                    lemma_slots_prefix(ys@, i as int + 1, 64, scanline as int, height as int);
                }
                return Some(i);
            }
            count += 1;
            if count >= 8 {
                proof {
                    lemma_slots_prefix(ys@, i as int + 1, 64, scanline as int, height as int);
                }
                return None;
            }
        } else {
            assert(!in_range(ys@[i as int], scanline as int, height as int));
        }
        i += 1;
    }
    None
}

/// The cache builder: one OAM scan collecting the first eight in-range
/// indices. A cached lookup of `slot` is `r[slot]` when `slot < r.len()`.
pub fn build_slots(ys: &Vec<u8>, scanline: u16, height: u8) -> (r: Vec<u8>)
    requires
        ys.len() == 64,
        height == 8 || height == 16,
    ensures
        r.len() == slots(ys@, 64, scanline as int, height as int).len(),
        forall|k: int| 0 <= k < r.len()
            ==> r[k] as int == #[trigger] slots(ys@, 64, scanline as int, height as int)[k],
{
    let mut out: Vec<u8> = Vec::new();
    let mut i: usize = 0;
    while i < 64
        invariant
            ys.len() == 64,
            height == 8 || height == 16,
            0 <= i <= 64,
            out.len() == slots(ys@, i as int, scanline as int, height as int).len(),
            forall|k: int| 0 <= k < out.len()
                ==> out[k] as int == #[trigger] slots(ys@, i as int, scanline as int, height as int)[k],
            out.len() < 8,
        decreases 64 - i,
    {
        let top: u16 = ys[i] as u16 + 1;
        proof {
            lemma_slots_len(ys@, i as int, scanline as int, height as int);
        }
        if top <= scanline && scanline < top + height as u16 {
            assert(in_range(ys@[i as int], scanline as int, height as int));
            out.push(i as u8);
            if out.len() == 8 {
                proof {
                    lemma_slots_prefix(ys@, i as int + 1, 64, scanline as int, height as int);
                }
                return out;
            }
        } else {
            assert(!in_range(ys@[i as int], scanline as int, height as int));
        }
        i += 1;
    }
    out
}

/// Every pixel in the cached span shares the tile column of `x0`, and the
/// fast path's bit index `7 - (x + s) % 8` is the full path's
/// `7 - (local_x % 8)` (with `world_x = x + s < 512`, `local_x = world_x % 256`).
pub proof fn lemma_span_same_tile(x0: int, x: int, s: int)
    requires
        0 <= x0 < 256,
        0 <= s < 256,
        ({
            let o = (x0 + s) % 8;
            let start = if x0 >= o { x0 - o } else { 0 };
            start <= x < x0 + 8 - o
        }),
        0 <= x < 256,
    ensures
        (x + s) / 8 == (x0 + s) / 8,
        (x + s) % 512 == x + s,
        ((x + s) % 256) % 8 == (x + s) % 8,
        ((x + s) % 256) / 8 == ((x0 + s) % 256) / 8,
        (x + s) / 256 == (x0 + s) / 256,
{
    let o = (x0 + s) % 8;
    assert((x0 + s) - o == 8 * ((x0 + s) / 8)) by (nonlinear_arith)
        requires o == (x0 + s) % 8;
    assert(8 * ((x0 + s) / 8) <= x + s < 8 * ((x0 + s) / 8) + 8);
    assert((x + s) / 8 == (x0 + s) / 8) by (nonlinear_arith)
        requires
            8 * ((x0 + s) / 8) <= x + s,
            x + s < 8 * ((x0 + s) / 8) + 8,
            x + s >= 0;
    assert(((x + s) % 256) % 8 == (x + s) % 8) by (nonlinear_arith)
        requires x + s >= 0;
    assert((x + s) / 256 == (x0 + s) / 256 && ((x + s) % 256) / 8 == ((x0 + s) % 256) / 8)
        by (nonlinear_arith)
        requires
            (x + s) / 8 == (x0 + s) / 8,
            x + s >= 0,
            x0 + s >= 0;
}

} // verus!

fn main() {}
