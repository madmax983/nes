//! The region-dispatched `Ppu::step_dot` does the same work, in the same
//! order, as the straight-line version it replaced; and the mapper dot-hook
//! gate skips only mappers whose dot hooks do nothing.
//!
//! Mirrors `crates/nes-core/src/ppu.rs` (`step_dot`, `step_non_pixel_dot`)
//! and `crates/nes-core/src/api.rs` (`advance_hardware_cycles`,
//! `LoadedMapper::has_ppu_dot_hooks`).
//!
//! 1. Per-dot work. After the dot/scanline counters advance, the old
//!    `step_dot` tested every condition in a fixed order. `old_actions`
//!    lists the side effects it performs for a given `(scanline, dot)` and
//!    flag state; `new_actions` lists what the region dispatch performs.
//!    Calls that were unconditional but return early without effect (the
//!    sprite-0 check once the hit flag is set, the sprite prefetch outside
//!    its window or with rendering off) are modelled by their effective
//!    condition, which is exactly what the new code tests before calling.
//!    `lemma_dispatch_equivalent` proves the two sequences are equal for
//!    every reachable dot (`scanline < 262`, `dot < 341`).
//!
//! 2. Mapper gate. Only MMC3, FME-7 and MMC5 implement `on_ppu_dot`, and only
//!    MMC5 can report a background CHR resync, so skipping the hook when
//!    `has_ppu_dot_hooks` is false changes nothing.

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

pub open spec fn visible(scanline: int) -> bool {
    scanline < 240
}

pub open spec fn pixel_dot(dot: int) -> bool {
    1 <= dot && dot <= 256
}

pub open spec fn fetch_window(dot: int) -> bool {
    257 <= dot && dot <= 320
}

/// Where `prefetch_sprite_pattern_slot` does anything: scanlines 0-238 and
/// the pre-render line, fetch window, rendering on.
pub open spec fn prefetch_effective(scanline: int, dot: int, f: Flags) -> bool {
    (scanline <= 238 || scanline == 261) && fetch_window(dot) && f.rendering
}

pub open spec fn push_if(s: Seq<Action>, c: bool, a: Action) -> Seq<Action> {
    if c { s.push(a) } else { s }
}

/// The straight-line `step_dot` (before this change), from the vblank check on.
pub open spec fn old_actions(scanline: int, dot: int, f: Flags) -> Seq<Action> {
    let s0 = push_if(Seq::empty(), scanline == 241 && dot == 1, Action::EnterVblank);
    let s1 = push_if(s0, visible(scanline) && pixel_dot(dot) && !f.sprite_zero_hit, Action::SpriteZeroHit);
    let s2 = push_if(s1, visible(scanline) && dot == 257 && f.rendering, Action::HorizontalReload);
    let s3 = push_if(s2, visible(scanline) && dot == 257, Action::SpriteOverflow);
    let s4 = s3.push(Action::ApplyLiveUpdates);
    let s5 = push_if(s4, prefetch_effective(scanline, dot, f), Action::SpritePrefetch);
    let s6 = push_if(s5, visible(scanline) && pixel_dot(dot), Action::WritePixel);
    let s7 = push_if(s6, visible(scanline) && dot == 256 && f.rendering && f.tracks_vram_addr, Action::VerticalIncrement);
    let s8 = push_if(s7, scanline == 261 && 280 <= dot && dot <= 304 && f.rendering, Action::VerticalReload);
    push_if(s8, scanline == 261 && dot == 1, Action::ClearFlags)
}

/// `step_dot` fast path plus `step_non_pixel_dot`.
pub open spec fn new_actions(scanline: int, dot: int, f: Flags) -> Seq<Action> {
    if visible(scanline) && pixel_dot(dot) {
        let s1 = push_if(Seq::empty(), !f.sprite_zero_hit, Action::SpriteZeroHit);
        let s2 = s1.push(Action::ApplyLiveUpdates).push(Action::WritePixel);
        push_if(s2, dot == 256 && f.rendering && f.tracks_vram_addr, Action::VerticalIncrement)
    } else if visible(scanline) {
        let s1 = push_if(Seq::empty(), dot == 257 && f.rendering, Action::HorizontalReload);
        let s2 = push_if(s1, dot == 257, Action::SpriteOverflow);
        let s3 = s2.push(Action::ApplyLiveUpdates);
        // Called only inside the fetch window; inside, it acts for
        // scanlines 0-238 with rendering on.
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

pub proof fn lemma_dispatch_equivalent(scanline: int, dot: int, f: Flags)
    requires
        0 <= scanline < 262,
        0 <= dot < 341,
    ensures
        old_actions(scanline, dot, f) =~= new_actions(scanline, dot, f),
{
}

pub enum MapperKind {
    Nrom, Uxrom, Mmc1, Cnrom, Axrom, Gxrom, Mmc3, ColorDreams, Camerica,
    Namco108, Fme7, Mmc2, Mmc4, Mmc5,
}

/// `LoadedMapper::on_ppu_dot` dispatches only these variants.
pub open spec fn has_on_ppu_dot(m: MapperKind) -> bool {
    m is Mmc3 || m is Fme7 || m is Mmc5
}

/// `LoadedMapper::take_chr_bg_dirty` can only return true for MMC5.
pub open spec fn can_report_bg_resync(m: MapperKind) -> bool {
    m is Mmc5
}

pub open spec fn has_ppu_dot_hooks(m: MapperKind) -> bool {
    m is Mmc3 || m is Fme7 || m is Mmc5
}

pub proof fn lemma_gate_skips_only_noop_hooks(m: MapperKind)
    ensures
        !has_ppu_dot_hooks(m) ==> !has_on_ppu_dot(m) && !can_report_bg_resync(m),
{
}

fn main() {
}

} // verus!
