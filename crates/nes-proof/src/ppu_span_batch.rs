//! `Ppu::step_dots` (dot batching) does the same work as the same number of
//! `Ppu::step_dot` calls.
//!
//! Mirrors `crates/nes-core/src/ppu.rs` (`step_dots`, `span_kind`,
//! `run_pixel_span`, `run_sprite_fetch_span`) and builds on the per-dot
//! action model of `ppu_dot_dispatch.rs` (copied here: every proof file is a
//! standalone Verus crate).
//!
//! 1. **Span boundaries.** `span_kind` picks a span only where it ends on the
//!    same scanline (`dot + run <= 340`, so no line or frame wrap inside),
//!    and `run >= 1`, so `step_dots` always makes progress and consumes
//!    exactly the requested dots (`lemma_span_*_bounds`).
//! 2. **Work per dot.** Every dot inside a span does only the actions the
//!    span performs: pixel spans do sprite-0 checks and pixels (never the
//!    dot-256 vertical increment); sprite-fetch spans only fetch (never the
//!    dot-257 reload or overflow check); idle spans do nothing (never the
//!    vblank edge at (241, 1)). `ApplyLiveUpdates` is a no-op in every span
//!    because spans require both live-update queues to be empty, and render
//!    state is constant inside a span because CPU writes only land between
//!    bursts (`lemma_*_span_actions`).
//! 3. **One fetch per slot.** In the fetch window every dot of 8-dot slot
//!    `s` fetches the same sprite pattern into slot `s` (idempotent under
//!    constant state). `run_sprite_fetch_span` jumps from a dot to the first
//!    dot of the next slot, so it visits each slot touched by the span exactly
//!    once, in order (`lemma_next_slot_dot`).
//! 4. **Sprite line.** `build_sprite_line` flattens the scanline's sprites
//!    into `any[x]` (first opaque sprite pixel in OAM order) and `front[x]`
//!    (first opaque front-priority one). The old per-pixel walk returned the
//!    first opaque sprite pixel not hidden by an opaque background. For every
//!    x, that walk equals `front[x]` over an opaque background and `any[x]`
//!    over a transparent one (`lemma_sprite_line_matches_walk`).

use vstd::prelude::*;

verus! {

pub enum Action {
    SpriteZeroHit,
    HorizontalReload,
    SpriteOverflow,
    ApplyLiveUpdates,
    SpritePrefetch,
    WritePixel,
    VerticalIncrement,
    VerticalReload,
    ClearFlags,
    EnterVblank,
}

pub struct Flags {
    pub rendering: bool,
    pub sprite_zero_hit: bool,
    pub tracks_vram_addr: bool,
}

pub open spec fn push_if(s: Seq<Action>, c: bool, a: Action) -> Seq<Action> {
    if c { s.push(a) } else { s }
}

pub open spec fn visible(scanline: int) -> bool {
    scanline < 240
}

pub open spec fn fetch_window(dot: int) -> bool {
    257 <= dot && dot <= 320
}

/// Per-dot actions of `step_dot` after the counters advance to
/// (`scanline`, `dot`); identical to `new_actions` in `ppu_dot_dispatch.rs`.
pub open spec fn dot_actions(scanline: int, dot: int, f: Flags) -> Seq<Action> {
    if visible(scanline) && 1 <= dot && dot <= 256 {
        let s1 = push_if(Seq::empty(), !f.sprite_zero_hit, Action::SpriteZeroHit);
        let s2 = s1.push(Action::ApplyLiveUpdates).push(Action::WritePixel);
        push_if(s2, dot == 256 && f.rendering && f.tracks_vram_addr, Action::VerticalIncrement)
    } else if visible(scanline) {
        let s1 = push_if(Seq::empty(), dot == 257 && f.rendering, Action::HorizontalReload);
        let s2 = push_if(s1, dot == 257, Action::SpriteOverflow);
        let s3 = s2.push(Action::ApplyLiveUpdates);
        push_if(s3, fetch_window(dot) && scanline <= 238 && f.rendering, Action::SpritePrefetch)
    } else if scanline == 261 {
        let s1 = Seq::empty().push(Action::ApplyLiveUpdates);
        let s2 = push_if(s1, fetch_window(dot) && f.rendering, Action::SpritePrefetch);
        let s3 = push_if(s2, 280 <= dot && dot <= 304 && f.rendering, Action::VerticalReload);
        push_if(s3, dot == 1, Action::ClearFlags)
    } else {
        let s1 = push_if(Seq::empty(), scanline == 241 && dot == 1, Action::EnterVblank);
        s1.push(Action::ApplyLiveUpdates)
    }
}

pub enum SpanKind {
    Single,
    Pixels,
    SpriteFetch,
    Idle,
}

pub open spec fn last_span_pixel_dot() -> int { 255 }

pub open spec fn last_span_line_dot() -> int { 340 }

/// `Ppu::span_kind` with both live-update queues empty and recording off,
/// for the current (already processed) position (`scanline`, `dot`).
pub open spec fn span_kind(scanline: int, dot: int) -> SpanKind {
    if scanline < 240 {
        if dot < last_span_pixel_dot() {
            SpanKind::Pixels
        } else if 257 <= dot && dot < last_span_line_dot() {
            SpanKind::SpriteFetch
        } else {
            SpanKind::Single
        }
    } else if scanline < 261 && dot < last_span_line_dot() && !(scanline == 241 && dot < 1) {
        SpanKind::Idle
    } else {
        SpanKind::Single
    }
}

/// The run `step_dots` takes for a span starting after `dot`, with `dots`
/// dots left to step.
pub open spec fn span_run(kind: SpanKind, dot: int, dots: int) -> int {
    let end = match kind {
        SpanKind::Pixels => last_span_pixel_dot(),
        _ => last_span_line_dot(),
    };
    if end - dot < dots { end - dot } else { dots }
}

/// Every span makes progress, consumes no more dots than requested, and
/// stays on the current scanline (no line or frame wrap inside a span).
pub proof fn lemma_span_bounds(scanline: int, dot: int, dots: int)
    requires
        0 <= scanline < 262,
        0 <= dot < 341,
        dots >= 1,
        !(span_kind(scanline, dot) is Single),
    ensures
        1 <= span_run(span_kind(scanline, dot), dot, dots) <= dots,
        dot + span_run(span_kind(scanline, dot), dot, dots) <= 340,
{
}

/// Pixel span: every dot is a visible pixel dot other than 256, so it does
/// exactly a sprite-0 check (unless already hit), the (no-op) live-update
/// drain and the pixel. `run_pixel_span` does the sprite-0 checks first,
/// then the pixels; the check reads no pixel and the pixels read no status
/// flag, so the reordering is unobservable.
pub proof fn lemma_pixel_span_actions(scanline: int, dot: int, d: int, f: Flags)
    requires
        span_kind(scanline, dot) is Pixels,
        0 <= dot,
        dot < d <= last_span_pixel_dot(),
    ensures
        dot_actions(scanline, d, f) =~= push_if(Seq::empty(), !f.sprite_zero_hit, Action::SpriteZeroHit)
            .push(Action::ApplyLiveUpdates).push(Action::WritePixel),
{
}

/// Sprite-fetch span: dots 258-340 of a visible line do only the live
/// update drain and, inside the fetch window, the sprite fetch.
pub proof fn lemma_fetch_span_actions(scanline: int, dot: int, d: int, f: Flags)
    requires
        span_kind(scanline, dot) is SpriteFetch,
        dot < d <= last_span_line_dot(),
    ensures
        dot_actions(scanline, d, f) =~= push_if(
            Seq::empty().push(Action::ApplyLiveUpdates),
            fetch_window(d) && scanline <= 238 && f.rendering,
            Action::SpritePrefetch,
        ),
{
}

/// Idle span: lines 240-260 do only the live-update drain; the vblank edge
/// (241, 1) is never inside an idle span.
pub proof fn lemma_idle_span_actions(scanline: int, dot: int, d: int, f: Flags)
    requires
        0 <= scanline,
        span_kind(scanline, dot) is Idle,
        0 <= dot,
        dot < d <= last_span_line_dot(),
    ensures
        dot_actions(scanline, d, f) =~= Seq::empty().push(Action::ApplyLiveUpdates),
{
}

pub open spec fn slot(d: int) -> int {
    (d - 257) / 8
}

/// `run_sprite_fetch_span`'s step: first dot of the next slot.
pub open spec fn next_slot_dot(d: int) -> int {
    (d - 257) / 8 * 8 + 257 + 8
}

/// The step moves forward into the very next slot and lands on its first
/// dot, so starting anywhere in the window the loop visits each later slot
/// exactly once and skips only dots of slots it has already fetched.
pub proof fn lemma_next_slot_dot(d: int)
    requires
        257 <= d <= 320,
    ensures
        next_slot_dot(d) > d,
        slot(next_slot_dot(d)) == slot(d) + 1,
        (next_slot_dot(d) - 257) % 8 == 0,
        forall|e: int| d < e < next_slot_dot(d) ==> slot(e) == slot(d),
{
    assert forall|e: int| d < e < next_slot_dot(d) implies slot(e) == slot(d) by {
        assert((d - 257) / 8 * 8 <= e - 257 < (d - 257) / 8 * 8 + 8);
    }
}

/// One sprite's contribution at a fixed x: its colour there (0 = not
/// covering x, transparent, or clipped) and its behind-background flag.
pub struct SpritePixel {
    pub color: nat,
    pub behind_bg: bool,
}

/// The old per-pixel walk (`sprite_palette_index_cached`): first sprite, in
/// OAM order, with an opaque pixel that is not hidden behind an opaque
/// background; 0 when none.
pub open spec fn walk(s: Seq<SpritePixel>, bg_opaque: bool) -> nat
    decreases s.len(),
{
    if s.len() == 0 {
        0
    } else if s[0].color != 0 && !(s[0].behind_bg && bg_opaque) {
        s[0].color
    } else {
        walk(s.drop_first(), bg_opaque)
    }
}

/// `any[x]`: first opaque sprite pixel; `build_sprite_line` writes it only
/// while the slot is still 0, so earlier sprites win.
pub open spec fn line_any(s: Seq<SpritePixel>) -> nat
    decreases s.len(),
{
    if s.len() == 0 {
        0
    } else if s[0].color != 0 {
        s[0].color
    } else {
        line_any(s.drop_first())
    }
}

/// `front[x]`: first opaque front-priority sprite pixel.
pub open spec fn line_front(s: Seq<SpritePixel>) -> nat
    decreases s.len(),
{
    if s.len() == 0 {
        0
    } else if s[0].color != 0 && !s[0].behind_bg {
        s[0].color
    } else {
        line_front(s.drop_first())
    }
}

pub proof fn lemma_sprite_line_matches_walk(s: Seq<SpritePixel>, bg_opaque: bool)
    ensures
        walk(s, bg_opaque) == if bg_opaque { line_front(s) } else { line_any(s) },
    decreases s.len(),
{
    if s.len() > 0 {
        lemma_sprite_line_matches_walk(s.drop_first(), bg_opaque);
    }
}

fn main() {
}

} // verus!
