//! The span form of the mapper dot hooks (`on_ppu_dot_span`) leaves each
//! mapper exactly where the same dots fed one at a time to `on_ppu_dot`
//! would.
//!
//! Mirrors `crates/nes-core/src/mapper/{fme7,mmc3,mmc5}.rs`. Inside one span
//! the hooks' inputs other than the dot (PPUCTRL, PPUMASK, the IRQ enable
//! bits) are constant, because CPU writes only land between bursts.
//!
//! 1. **FME-7.** The counter steps once per three dots. `n` dots from divider
//!    phase `sub < 3` give `(sub + n) / 3` counter steps and leave phase
//!    `(sub + n) % 3`; `k` steps from counter `c` leave `c - k` (wrapping) and
//!    underflow iff `k > c` (`lemma_fme7_span`).
//! 2. **MMC3.** A dot that sees A12 low only lengthens the (saturating) low
//!    run and clears the previous level, so `n` such dots are one saturating
//!    add (`lemma_mmc3_low_run`). The span splits a line into five fetch
//!    windows that tile dots 0-340; in a window whose pattern table is low
//!    (or that reads no pattern table) A12 is low on every dot
//!    (`lemma_mmc3_low_windows`, `lemma_mmc3_windows_tile_line`).
//!    Off the fetch schedule (rendering off, or vblank) A12 is the CPU's last
//!    `$2006`/`$2007` address; a high span is one high dot
//!    (`lemma_mmc3_high_run`): only its first dot can be a rising edge.
//! 3. **MMC5.** Only dot 0 moves the scanline counter, and a span holds dot 0
//!    only as its first dot; every other dot re-latches the same two flags,
//!    which is idempotent (`lemma_mmc5_nonzero_dot_idempotent`).

use vstd::prelude::*;

verus! {

// ---------------------------------------------------------------- FME-7 --

pub struct Fme7 {
    pub sub: int,
    pub counter: int,
    pub pending: bool,
}

pub open spec fn counter_ok(c: int) -> bool {
    0 <= c && c <= 65535
}

/// `clock_irq_cpu_cycle` with counting enabled.
pub open spec fn clock(s: Fme7, irq_enabled: bool) -> Fme7 {
    Fme7 {
        sub: s.sub,
        counter: if s.counter == 0 { 65535 } else { s.counter - 1 },
        pending: s.pending || (s.counter == 0 && irq_enabled),
    }
}

/// `k` counter steps.
pub open spec fn clocks(s: Fme7, k: nat, irq_enabled: bool) -> Fme7
    decreases k,
{
    if k == 0 { s } else { clock(clocks(s, (k - 1) as nat, irq_enabled), irq_enabled) }
}

/// `on_ppu_dot`.
pub open spec fn dot(s: Fme7, counting: bool, irq_enabled: bool) -> Fme7 {
    if s.sub + 1 >= 3 {
        let reset = Fme7 { sub: 0, ..s };
        if counting { clock(reset, irq_enabled) } else { reset }
    } else {
        Fme7 { sub: s.sub + 1, ..s }
    }
}

/// `n` calls of `on_ppu_dot`.
pub open spec fn dots(s: Fme7, n: nat, counting: bool, irq_enabled: bool) -> Fme7
    decreases n,
{
    if n == 0 { s } else { dot(dots(s, (n - 1) as nat, counting, irq_enabled), counting, irq_enabled) }
}

/// `k` counter steps in closed form, as `on_ppu_dot_span` computes them
/// (`wrapping_sub` and `cycles > counter`), for `k <= 65536`.
pub open spec fn clocks_closed(s: Fme7, k: int, irq_enabled: bool) -> Fme7 {
    Fme7 {
        sub: s.sub,
        counter: if k <= s.counter { s.counter - k } else { s.counter - k + 65536 },
        pending: s.pending || (k > s.counter && irq_enabled),
    }
}

pub proof fn lemma_fme7_clocks(s: Fme7, k: nat, irq_enabled: bool)
    requires
        counter_ok(s.counter),
        k <= 65536,
    ensures
        clocks(s, k, irq_enabled) == clocks_closed(s, k as int, irq_enabled),
        counter_ok(clocks(s, k, irq_enabled).counter),
    decreases k,
{
    if k > 0 {
        lemma_fme7_clocks(s, (k - 1) as nat, irq_enabled);
    }
}

/// `on_ppu_dot_span`: phase and step count from `sub + n`.
pub open spec fn span(s: Fme7, n: int, counting: bool, irq_enabled: bool) -> Fme7 {
    let total = s.sub + n;
    let stepped = Fme7 { sub: total % 3, ..s };
    if counting { clocks_closed(stepped, total / 3, irq_enabled) } else { stepped }
}

pub proof fn lemma_fme7_span(s: Fme7, n: nat, counting: bool, irq_enabled: bool)
    requires
        0 <= s.sub < 3,
        counter_ok(s.counter),
        n <= 341,
    ensures
        dots(s, n, counting, irq_enabled) == span(s, n as int, counting, irq_enabled),
    decreases n,
{
    if n > 0 {
        let m = (n - 1) as nat;
        lemma_fme7_span(s, m, counting, irq_enabled);
        let total = s.sub + m;
        assert(0 <= total && total <= 343);
        assert((total + 1) % 3 == if total % 3 == 2 { 0 } else { total % 3 + 1 }) by (nonlinear_arith)
            requires 0 <= total;
        assert((total + 1) / 3 == if total % 3 == 2 { total / 3 + 1 } else { total / 3 }) by (nonlinear_arith)
            requires 0 <= total;
        assert(total / 3 <= 115) by (nonlinear_arith)
            requires 0 <= total <= 343;
        if counting {
            let before = Fme7 { sub: total % 3, ..s };
            lemma_fme7_clocks(before, (total / 3) as nat, irq_enabled);
            lemma_fme7_clocks(before, (total / 3 + 1) as nat, irq_enabled);
        }
    }
}

// ----------------------------------------------------------------- MMC3 --

pub struct Mmc3Run {
    pub low_dots: int,
    pub prev_a12: bool,
}

pub open spec fn sat_add(a: int, b: int) -> int {
    if a + b > 65535 { 65535 } else { a + b }
}

/// `on_ppu_dot` for a dot that sees A12 low.
pub open spec fn low_dot(r: Mmc3Run) -> Mmc3Run {
    Mmc3Run { low_dots: sat_add(r.low_dots, 1), prev_a12: false }
}

pub open spec fn low_dots(r: Mmc3Run, n: nat) -> Mmc3Run
    decreases n,
{
    if n == 0 { r } else { low_dot(low_dots(r, (n - 1) as nat)) }
}

/// `a12_low_run(n)` for `n >= 1`.
pub proof fn lemma_mmc3_low_run(r: Mmc3Run, n: nat)
    requires
        0 <= r.low_dots <= 65535,
        n >= 1,
    ensures
        low_dots(r, n) == (Mmc3Run { low_dots: sat_add(r.low_dots, n as int), prev_a12: false }),
    decreases n,
{
    let m = (n - 1) as nat;
    if n > 1 {
        lemma_mmc3_low_run(r, m);
        assert(sat_add(sat_add(r.low_dots, m as int), 1) == sat_add(r.low_dots, n as int));
    } else {
        assert(low_dots(r, 0) == r);
    }
    assert(low_dots(r, n) == low_dot(low_dots(r, m)));
}

/// `Mmc3::a12_high` on a rendering line with rendering enabled.
pub open spec fn a12_high(dot: int, bg_high: bool, sprite_high: bool, sprite_8x16: bool) -> bool {
    if 1 <= dot && dot <= 256 {
        (dot - 1) % 8 >= 4 && bg_high
    } else if 321 <= dot && dot <= 336 {
        (dot - 321) % 8 >= 4 && bg_high
    } else if 257 <= dot && dot <= 320 {
        if (dot - 257) % 8 < 4 { false } else if sprite_8x16 { true } else { sprite_high }
    } else {
        false
    }
}

/// Window `i` of `on_ppu_dot_span`: `(start, end, may_be_high)`.
pub open spec fn window_start(i: int) -> int {
    if i == 0 { 0 } else if i == 1 { 1 } else if i == 2 { 257 } else if i == 3 { 321 } else { 337 }
}

pub open spec fn window_end(i: int) -> int {
    if i == 0 { 0 } else if i == 1 { 256 } else if i == 2 { 320 } else if i == 3 { 336 } else { 340 }
}

pub open spec fn window_may_be_high(i: int, bg_high: bool, sprite_high: bool, sprite_8x16: bool) -> bool {
    if i == 1 || i == 3 { bg_high } else if i == 2 { sprite_high || sprite_8x16 } else { false }
}

/// The windows tile dots 0-340 in order, without gaps or overlap.
pub proof fn lemma_mmc3_windows_tile_line()
    ensures
        window_start(0) == 0,
        window_end(4) == 340,
        forall|i: int| 0 <= i < 4 ==> window_end(i) + 1 == #[trigger] window_start(i + 1),
        forall|i: int| 0 <= i <= 4 ==> window_start(i) <= #[trigger] window_end(i),
{
}

/// A window that cannot be high has A12 low on every one of its dots.
pub proof fn lemma_mmc3_low_windows(i: int, dot: int, bg_high: bool, sprite_high: bool, sprite_8x16: bool)
    requires
        0 <= i <= 4,
        window_start(i) <= dot <= window_end(i),
        !window_may_be_high(i, bg_high, sprite_high, sprite_8x16),
    ensures
        !a12_high(dot, bg_high, sprite_high, sprite_8x16),
{
}

/// One dot of the A12 edge filter (`Mmc3::observe_a12`) with the counter
/// clock it may cause, for a dot that sees A12 high.
pub struct Mmc3Edge {
    pub run: Mmc3Run,
    pub clocks: nat,
}

pub open spec fn high_dot(e: Mmc3Edge, filter: int) -> Mmc3Edge {
    Mmc3Edge {
        run: Mmc3Run { low_dots: 0, prev_a12: true },
        clocks: if !e.run.prev_a12 && e.run.low_dots >= filter { e.clocks + 1 } else { e.clocks },
    }
}

pub open spec fn high_dots(e: Mmc3Edge, n: nat, filter: int) -> Mmc3Edge
    decreases n,
{
    if n == 0 { e } else { high_dot(high_dots(e, (n - 1) as nat, filter), filter) }
}

/// Outside rendering fetches the bus holds the CPU's last `$2006`/`$2007`
/// address, so a span with that A12 high is `n` high dots: only the first
/// can clock (a rising edge), so the span runs one `observe_a12(true)`.
pub proof fn lemma_mmc3_high_run(e: Mmc3Edge, n: nat, filter: int)
    requires
        n >= 1,
        filter >= 1,
    ensures
        high_dots(e, n, filter) == high_dot(e, filter),
    decreases n,
{
    if n > 1 {
        lemma_mmc3_high_run(e, (n - 1) as nat, filter);
        // The previous dot left A12 high and the low run at 0: no edge.
        assert(high_dots(e, n, filter) == high_dot(high_dot(e, filter), filter));
    } else {
        assert(high_dots(e, 0, filter) == e);
    }
}

// ----------------------------------------------------------------- MMC5 --

pub struct Mmc5Flags {
    pub rendering_active: bool,
    pub sprite_8x16: bool,
    pub chr_bg_dirty: bool,
}

/// `Mmc5::on_ppu_dot` for a dot other than 0.
pub open spec fn mmc5_nonzero_dot(f: Mmc5Flags, rendering: bool, latch: bool) -> Mmc5Flags {
    Mmc5Flags {
        rendering_active: rendering,
        sprite_8x16: latch,
        chr_bg_dirty: f.chr_bg_dirty || latch != f.sprite_8x16,
    }
}

/// After one non-zero dot, more non-zero dots with the same inputs change
/// nothing, so the span's first and last dots stand for the whole span.
pub proof fn lemma_mmc5_nonzero_dot_idempotent(f: Mmc5Flags, rendering: bool, latch: bool)
    ensures
        mmc5_nonzero_dot(mmc5_nonzero_dot(f, rendering, latch), rendering, latch)
            == mmc5_nonzero_dot(f, rendering, latch),
{
}

} // verus!

fn main() {}
