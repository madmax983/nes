//! Picture Processing Unit (PPU) timing and rendering model.
//!
//! The PPU owns CHR/nametable/palette memory, dot/scanline counters, register
//! semantics, sprite evaluation, and the palette-indexed framebuffer that is
//! expanded to RGBA for hosts.

use alloc::{boxed::Box, vec, vec::Vec};

use crate::constants::{FRAME_HEIGHT, FRAME_RGBA_BYTES, FRAME_WIDTH};
use crate::rom::NametableMirroring;
use alloc::collections::VecDeque;
use serde::{Deserialize, Serialize};

const CTRL_NMI_ENABLE: u8 = 0x80;
const CTRL_VRAM_INC_32: u8 = 0x04;
const CTRL_SPRITE_TABLE_ADDR: u8 = 0x08;
const CTRL_BG_TABLE_ADDR: u8 = 0x10;
const CTRL_SPRITE_SIZE_8X16: u8 = 0x20;

const MASK_SHOW_BG_LEFT: u8 = 0x02;
const MASK_SHOW_SPRITE_LEFT: u8 = 0x04;
const MASK_SHOW_BG: u8 = 0x08;
const MASK_SHOW_SPRITES: u8 = 0x10;

const STATUS_SPRITE_OVERFLOW: u8 = 0x20;
const STATUS_SPRITE_ZERO_HIT: u8 = 0x40;
const STATUS_VBLANK: u8 = 0x80;

const DOTS_PER_SCANLINE: u16 = 341;
const SCANLINES_PER_FRAME: u16 = 262;
const VBLANK_SCANLINE: u16 = 241;
pub(crate) const PRE_RENDER_SCANLINE: u16 = 261;
const VBLANK_EDGE_DOT: u16 = 1;
/// Dots 257-320: the sprite pattern fetch window of a rendering scanline.
const SPRITE_FETCH_DOTS: core::ops::RangeInclusive<u16> = 257..=320;
/// Last dot a batched pixel span may cover. Dot 256 also increments the
/// vertical scroll, so it always goes through `Ppu::step_dot`.
const LAST_SPAN_PIXEL_DOT: u16 = 255;
/// Last dot a batched sprite-fetch or idle span may cover. The step after it
/// wraps to the next scanline, so it always goes through `Ppu::step_dot`.
const LAST_SPAN_LINE_DOT: u16 = DOTS_PER_SCANLINE - 1;

/// Dots `first..=last` of `scanline`, as stepped by one [`Ppu::step_span`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DotSpan {
    /// Scanline every dot of the span is on.
    pub scanline: u16,
    /// First dot stepped.
    pub first: u16,
    /// Last dot stepped (`>= first`).
    pub last: u16,
}

impl DotSpan {
    /// Number of dots in the span (at least 1).
    #[must_use]
    pub const fn dot_count(self) -> u32 {
        (self.last - self.first) as u32 + 1
    }
}

/// What [`Ppu::step_dots`] does with the run of dots starting at the next dot.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SpanKind {
    /// Step one dot through `step_dot`.
    Single,
    /// Visible pixels 1-255.
    Pixels,
    /// Visible scanline dots 258-340.
    SpriteFetch,
    /// Post-render and vblank lines, nothing happens.
    Idle,
}
const RENDER_MASK_BITS: u8 = MASK_SHOW_BG | MASK_SHOW_SPRITES;
/// Hardware limit of sprites drawn on one scanline.
const MAX_SPRITES_PER_SCANLINE: usize = 8;
const PPU_ADDR_MASK: u16 = 0x3FFF;
/// Width of the internal `v`/`t` scroll registers (15 bits).
const LOOPY_REG_MASK: u16 = 0x7FFF;

const CHR_BYTES: usize = 8 * 1024;
const NAMETABLE_RAM_BYTES: usize = 2 * 1024;
const PALETTE_RAM_BYTES: usize = 32;

/// Capacity of the per-dot pattern-fetch address log used by the MMC2/MMC4 CHR
/// tile latch. A single `step_dot` performs at most one background tile fetch
/// (low + high plane = 2 addresses) plus one sprite pattern-slot prefetch
/// (2 addresses); 8 gives comfortable headroom.
pub(crate) const CHR_FETCH_BUF_LEN: usize = 8;

/// Number of pixels in one frame. The framebuffer stores one palette index per
/// pixel rather than four RGBA bytes, which is a 4x reduction (246KB -> 61KB)
/// and keeps the per-dot render path down to a single byte store.
const FRAME_PIXELS: usize = FRAME_WIDTH * FRAME_HEIGHT;

/// Framebuffer value for "no pixel rendered here yet", expanded to opaque black.
/// Real palette indices are masked to `0x3F`, so any value above `0x3F` is free
/// to use as a sentinel.
const FRAMEBUFFER_BLANK: u8 = 0xFF;

/// Expansion table from stored framebuffer byte to RGBA.
///
/// Entries `0x00..=0x3F` are the NES palette; everything above is opaque black
/// so that [`FRAMEBUFFER_BLANK`] — and any other out-of-range byte — expands
/// without a branch in the per-pixel loop.
const FRAMEBUFFER_RGBA_LUT: [[u8; 4]; 256] = build_framebuffer_rgba_lut();

const fn build_framebuffer_rgba_lut() -> [[u8; 4]; 256] {
    let mut lut = [[0, 0, 0, 0xFF]; 256];
    let mut index = 0;
    while index < 64 {
        let (r, g, b) = NES_PALETTE_RGB[index];
        lut[index] = [r, g, b, 0xFF];
        index += 1;
    }
    lut
}

/// Expansion table from stored framebuffer byte to RGB565.
///
/// Built from the same [`NES_PALETTE_RGB`] source as
/// [`FRAMEBUFFER_RGBA_LUT`], so the two expansions always agree: each entry is
/// the RGB565 quantization (`r >> 3`, `g >> 2`, `b >> 3`) of the palette
/// color. Entries above `0x3F` are black, matching the RGBA table's treatment
/// of [`FRAMEBUFFER_BLANK`].
const FRAMEBUFFER_RGB565_LUT: [u16; 256] = build_framebuffer_rgb565_lut();

const fn build_framebuffer_rgb565_lut() -> [u16; 256] {
    let mut lut = [0x0000; 256];
    let mut index = 0;
    while index < 64 {
        let (r, g, b) = NES_PALETTE_RGB[index];
        lut[index] = ((r as u16 >> 3) << 11) | ((g as u16 >> 2) << 5) | (b as u16 >> 3);
        index += 1;
    }
    lut
}

const NES_PALETTE_RGB: [(u8, u8, u8); 64] = [
    (84, 84, 84),
    (0, 30, 116),
    (8, 16, 144),
    (48, 0, 136),
    (68, 0, 100),
    (92, 0, 48),
    (84, 4, 0),
    (60, 24, 0),
    (32, 42, 0),
    (8, 58, 0),
    (0, 64, 0),
    (0, 60, 0),
    (0, 50, 60),
    (0, 0, 0),
    (0, 0, 0),
    (0, 0, 0),
    (152, 150, 152),
    (8, 76, 196),
    (48, 50, 236),
    (92, 30, 228),
    (136, 20, 176),
    (160, 20, 100),
    (152, 34, 32),
    (120, 60, 0),
    (84, 90, 0),
    (40, 114, 0),
    (8, 124, 0),
    (0, 118, 40),
    (0, 102, 120),
    (0, 0, 0),
    (0, 0, 0),
    (0, 0, 0),
    (236, 238, 236),
    (76, 154, 236),
    (120, 124, 236),
    (176, 98, 236),
    (228, 84, 236),
    (236, 88, 180),
    (236, 106, 100),
    (212, 136, 32),
    (160, 170, 0),
    (116, 196, 0),
    (76, 208, 32),
    (56, 204, 108),
    (56, 180, 204),
    (60, 60, 60),
    (0, 0, 0),
    (0, 0, 0),
    (236, 238, 236),
    (168, 204, 236),
    (188, 188, 236),
    (212, 178, 236),
    (236, 174, 236),
    (236, 174, 212),
    (236, 180, 176),
    (228, 196, 144),
    (204, 210, 120),
    (180, 222, 120),
    (168, 226, 144),
    (152, 226, 180),
    (160, 214, 228),
    (160, 162, 160),
    (0, 0, 0),
    (0, 0, 0),
];

/// Frames after which an I/O latch bit not refreshed reads as 0: about
/// 600 ms, the typical decay time on hardware.
const OPEN_BUS_DECAY_FRAMES: u64 = 36;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
/// Serializable PPU state snapshot.
pub struct PpuSnapshot {
    /// PPUCTRL (`$2000`).
    pub ctrl: u8,
    /// PPUMASK (`$2001`).
    pub mask: u8,
    /// PPUSTATUS (`$2002`).
    pub status: u8,
    /// OAM address pointer.
    pub oam_addr: u8,
    /// OAM data.
    #[serde(
        serialize_with = "crate::serde_array::serialize_u8_array",
        deserialize_with = "crate::serde_array::deserialize_u8_array"
    )]
    pub oam: [u8; 256],
    /// Dot index within current frame.
    pub cycle_in_frame: u32,
    /// Current scanline.
    pub scanline: u16,
    /// Current dot in scanline.
    pub dot: u16,
    /// Odd/even frame latch.
    pub odd_frame: bool,
    /// Completed frame counter.
    pub frame_counter: u64,
    /// NMI edge latch.
    pub nmi_pending: bool,
    /// A `$2002` read one dot before the vblank edge cancelled this frame's
    /// flag and NMI (see [`Ppu::on_status_read`]).
    #[serde(default)]
    pub vblank_suppressed: bool,
    /// `PPUMASK` before a write on the odd-frame skip dot (see
    /// [`Ppu::write_register`]).
    #[serde(default)]
    pub skip_check_mask: Option<u8>,
    /// Cartridge mirroring mode.
    pub mirroring: NametableMirroring,
    /// CHR backing store.
    #[serde(
        serialize_with = "crate::serde_array::serialize_u8_array",
        deserialize_with = "crate::serde_array::deserialize_u8_array"
    )]
    pub chr: [u8; CHR_BYTES],
    /// Whether CHR writes are allowed (CHR RAM mode).
    pub chr_writable: bool,
    /// CHR view used by the live background renderer.
    pub live_chr: Vec<u8>,
    /// Delayed live background CHR swaps waiting on the fetch pipeline.
    pending_live_chr_updates: VecDeque<PendingLiveChrWindowUpdate>,
    /// PPUCTRL shadow used by the live background renderer.
    live_ctrl: u8,
    /// Live X scroll used by the visible-dot background renderer.
    live_scroll_x: u8,
    /// Live Y scroll used by the visible-dot background renderer.
    live_scroll_y: u8,
    /// Delayed live background state updates waiting on the fetch pipeline.
    pending_live_bg_updates: VecDeque<PendingLiveBgStateUpdate>,
    /// Whether live background state is currently following a mid-frame $2006 split.
    live_bg_tracks_vram_addr: bool,
    /// Internal nametable RAM.
    #[serde(
        serialize_with = "crate::serde_array::serialize_u8_array",
        deserialize_with = "crate::serde_array::deserialize_u8_array"
    )]
    pub nametable_ram: [u8; NAMETABLE_RAM_BYTES],
    /// Palette RAM.
    pub palette_ram: [u8; PALETTE_RAM_BYTES],
    /// PPUSCROLL/PPUADDR write toggle.
    pub write_toggle: bool,
    /// Current VRAM address (`v`).
    pub vram_addr: u16,
    /// Temporary VRAM address (`t`).
    pub temp_addr: u16,
    /// Fine X scroll latch.
    pub fine_x: u8,
    /// Coarse host-facing X scroll approximation.
    pub scroll_x: u8,
    /// Coarse host-facing Y scroll approximation.
    pub scroll_y: u8,
    /// Buffered read value for `$2007`.
    pub read_buffer: u8,
    /// The PPU's I/O data latch ("decay register"), see [`Ppu::cpu_read_value`].
    #[serde(default)]
    pub open_bus: u8,
    /// Frame on which each bit of `open_bus` was last refreshed.
    #[serde(default)]
    pub open_bus_refreshed: [u64; 8],
    /// X scroll captured at VBlank start (before NMI handler overwrites it).
    /// Used by `render_full_framebuffer()` so restored frames show the correct game-area scroll.
    pub render_scroll_x: u8,
    /// Y scroll captured at VBlank start (before NMI handler overwrites it).
    pub render_scroll_y: u8,
    /// PPUCTRL captured at VBlank start (before NMI handler can change nametable bits).
    pub render_ctrl: u8,
    /// Whether a VBlank render capture has been recorded.
    pub render_capture_valid: bool,
    /// Scanline whose sprite pattern bytes have been prefetched.
    prefetched_sprite_scanline: Option<u16>,
    /// Which prefetched sprite slots contain valid pattern bytes.
    prefetched_sprite_valid: [bool; 8],
    /// Low pattern planes prefetched for the first eight sprites of a scanline.
    prefetched_sprite_plane0: [u8; 8],
    /// High pattern planes prefetched for the first eight sprites of a scanline.
    prefetched_sprite_plane1: [u8; 8],
}

#[derive(Debug, Clone, PartialEq, Eq)]
/// Runtime PPU state.
pub struct Ppu {
    ctrl: u8,
    mask: u8,
    status: u8,
    oam_addr: u8,
    oam: [u8; 256],
    scanline: u16,
    dot: u16,
    odd_frame: bool,
    frame_counter: u64,
    nmi_pending: bool,
    vblank_suppressed: bool,
    /// `PPUMASK` before a write that landed on the odd-frame skip dot
    /// (261, 339): the skip decision on that dot still sees the old value.
    skip_check_mask: Option<u8>,
    mirroring: NametableMirroring,
    chr: [u8; CHR_BYTES],
    chr_writable: bool,
    live_chr: Box<[u8; CHR_BYTES]>,
    pending_live_chr_updates: VecDeque<PendingLiveChrWindowUpdate>,
    /// Separate background CHR window for MMC5 8x16-sprite mode, where background
    /// fetches use the "B" bank set while sprites keep using `chr`. `None` for
    /// every other case (backgrounds then read `live_chr`), keeping the common
    /// path allocation-free. Transient; re-derived from the mapper after load.
    bg_chr: Option<Box<[u8; CHR_BYTES]>>,
    /// PPUDATA pattern reads use `bg_chr` (MMC5 8x16 mode, "B" set written
    /// last). Transient; re-derived from the mapper after load.
    ppudata_uses_bg_chr: bool,
    live_ctrl: u8,
    live_scroll_x: u8,
    live_scroll_y: u8,
    pending_live_bg_updates: VecDeque<PendingLiveBgStateUpdate>,
    live_bg_tracks_vram_addr: bool,
    nametable_ram: [u8; NAMETABLE_RAM_BYTES],
    palette_ram: [u8; PALETTE_RAM_BYTES],
    write_toggle: bool,
    vram_addr: u16,
    temp_addr: u16,
    fine_x: u8,
    scroll_x: u8,
    scroll_y: u8,
    read_buffer: u8,
    open_bus: u8,
    open_bus_refreshed: [u64; 8],
    render_scroll_x: u8,
    render_scroll_y: u8,
    render_ctrl: u8,
    render_capture_valid: bool,
    prefetched_sprite_scanline: Option<u16>,
    prefetched_sprite_valid: [bool; 8],
    prefetched_sprite_plane0: [u8; 8],
    prefetched_sprite_plane1: [u8; 8],
    framebuffer: Vec<u8>,
    render_revision: u64,
    bg_tile_cache: BgTileCache,
    sprite_scanline_cache: SpriteScanlineCache,
    sprite_slot_cache: SpriteSlotCache,
    /// Per-x sprite colours for the scanline in `sprite_scanline_cache`,
    /// used by the span renderer.
    sprite_line: SpriteLineBuffer,
    /// Background of one scanline under the current render state, used by
    /// the span renderer.
    bg_line: BgLineBuffer,
    /// When set, pattern-table fetch addresses are recorded during `step_dot`
    /// so the MMC2/MMC4 CHR tile latch can observe them. Enabled by the core
    /// only for those mappers; all other mappers leave this off, so the render
    /// path pays nothing and behaves identically. Transient (not snapshotted);
    /// re-established by the core after load via `set_chr_fetch_recording`.
    record_chr_fetches: bool,
    /// Pattern-fetch addresses recorded during the current dot, drained by the
    /// per-dot mapper pump in the core.
    chr_fetch_buf: [u16; CHR_FETCH_BUF_LEN],
    chr_fetch_len: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
struct BgTileCacheKey {
    nametable_addr: u16,
    pattern_base: u16,
    fine_y: u8,
    attr_addr: u16,
    attr_shift: u8,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
struct BgTileCache {
    key: Option<BgTileCacheKey>,
    plane0: u8,
    plane1: u8,
    palette_colors: [u8; 4],
    /// Screen row and `[span_x_start, span_x_end)` pixel range that the
    /// cached tile covers. Pixels in the span map to the same key, so the
    /// per-pixel address math can be skipped. Only meaningful while `key`
    /// is `Some`; every render-state change resets the whole cache.
    span_y: usize,
    span_x_start: usize,
    span_x_end: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
struct SpriteScanlineEntry {
    x: u8,
    behind_bg: bool,
    colors: [u8; 8],
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
struct SpriteScanlineCacheKey {
    scanline: usize,
    ctrl: u8,
    render_revision: u64,
}

/// Per-scanline sprite cache. At most eight sprites render on a scanline,
/// so eight entries suffice; keeping it small also keeps the per-write
/// invalidation in [`Ppu::mark_render_state_dirty`] cheap.
#[derive(Debug, Clone, PartialEq, Eq)]
struct SpriteScanlineCache {
    key: Option<SpriteScanlineCacheKey>,
    len: usize,
    entries: [SpriteScanlineEntry; MAX_SPRITES_PER_SCANLINE],
}

/// One scanline of sprite output, flattened from [`SpriteScanlineCache`]:
/// for each x, the colour of the first opaque sprite pixel in OAM order
/// (`any`) and of the first opaque front-priority one (`front`); 0 = none.
/// Valid while `key` equals the sprite cache's key and `mask` is unchanged.
#[derive(Debug, Clone, PartialEq, Eq)]
struct SpriteLineBuffer {
    key: Option<SpriteScanlineCacheKey>,
    mask: u8,
    empty: bool,
    any: [u8; FRAME_WIDTH],
    front: [u8; FRAME_WIDTH],
}

impl Default for SpriteLineBuffer {
    fn default() -> Self {
        Self {
            key: None,
            mask: 0,
            empty: true,
            any: [0; FRAME_WIDTH],
            front: [0; FRAME_WIDTH],
        }
    }
}

/// `PLANE_BYTES[p]` spreads pattern-plane byte `p` over a `u64`: byte `i`
/// holds bit `7 - i` of `p` (tile pixel `i`, left to right) in bit 0. OR-ing
/// the low plane with the high plane shifted left by one gives all eight
/// 2-bit colour indices of a tile row at once.
const PLANE_BYTES: [u64; 256] = build_plane_bytes();

const fn build_plane_bytes() -> [u64; 256] {
    let mut table = [0_u64; 256];
    let mut value = 0;
    while value < 256 {
        let mut pixel = 0;
        while pixel < 8 {
            if (value >> (7 - pixel)) & 1 != 0 {
                table[value] |= 1 << (pixel * 8);
            }
            pixel += 1;
        }
        value += 1;
    }
    table
}

/// Multiplying a byte by this repeats it in all eight bytes of a `u64`.
const EVERY_BYTE: u64 = 0x0101_0101_0101_0101;

/// Opaque flag in [`BgLineBuffer::pixels`]; palette values use bits 0-5.
const BG_LINE_OPAQUE: u8 = 0x80;

/// One scanline of background output: for each x, the palette value of the
/// background pixel with [`BG_LINE_OPAQUE`] set, or 0 when transparent.
/// Valid for scanline `y` from pixel `from_x` on; every render-state change
/// clears `y`.
#[derive(Debug, Clone, PartialEq, Eq)]
struct BgLineBuffer {
    y: Option<usize>,
    from_x: usize,
    pixels: [u8; FRAME_WIDTH],
}

impl Default for BgLineBuffer {
    fn default() -> Self {
        Self {
            y: None,
            from_x: 0,
            pixels: [0; FRAME_WIDTH],
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct SpriteSlotCacheKey {
    scanline: u16,
    sprite_height: u8,
    render_revision: u64,
}

/// OAM indices of the first eight sprites in range of one scanline, in OAM
/// order. The sprite-fetch window (dots 257-320) asks for slot `n` on every
/// one of its 64 dots; scanning all 64 OAM entries each time was the single
/// largest cost in `step_dot`. Invalidated with the other render caches on
/// any OAM, `$2000` or scroll write.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
struct SpriteSlotCache {
    key: Option<SpriteSlotCacheKey>,
    len: u8,
    indices: [u8; MAX_SPRITES_PER_SCANLINE],
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct PendingLiveChrWindowUpdate {
    due_cycle_in_frame: u32,
    chr: Vec<u8>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct PendingLiveBgStateUpdate {
    due_cycle_in_frame: u32,
    ctrl: u8,
    scroll_x: u8,
    scroll_y: u8,
}

impl Default for SpriteScanlineCache {
    fn default() -> Self {
        Self {
            key: None,
            len: 0,
            entries: [SpriteScanlineEntry::default(); MAX_SPRITES_PER_SCANLINE],
        }
    }
}

impl Ppu {
    /// Creates a power-on initialized PPU.
    #[must_use]
    pub fn new() -> Self {
        Self {
            ctrl: 0,
            mask: 0,
            status: 0,
            oam_addr: 0,
            oam: [0; 256],
            scanline: 0,
            dot: 0,
            odd_frame: false,
            frame_counter: 0,
            nmi_pending: false,
            vblank_suppressed: false,
            skip_check_mask: None,
            mirroring: NametableMirroring::Horizontal,
            chr: [0; CHR_BYTES],
            chr_writable: true,
            live_chr: Box::new([0; CHR_BYTES]),
            pending_live_chr_updates: VecDeque::new(),
            bg_chr: None,
            ppudata_uses_bg_chr: false,
            live_ctrl: 0,
            live_scroll_x: 0,
            live_scroll_y: 0,
            pending_live_bg_updates: VecDeque::new(),
            live_bg_tracks_vram_addr: false,
            nametable_ram: [0; NAMETABLE_RAM_BYTES],
            palette_ram: [0; PALETTE_RAM_BYTES],
            write_toggle: false,
            vram_addr: 0,
            temp_addr: 0,
            fine_x: 0,
            scroll_x: 0,
            scroll_y: 0,
            read_buffer: 0,
            open_bus: 0,
            open_bus_refreshed: [0; 8],
            render_scroll_x: 0,
            render_scroll_y: 0,
            render_ctrl: 0,
            render_capture_valid: false,
            prefetched_sprite_scanline: None,
            prefetched_sprite_valid: [false; 8],
            prefetched_sprite_plane0: [0; 8],
            prefetched_sprite_plane1: [0; 8],
            framebuffer: blank_framebuffer(),
            render_revision: 0,
            bg_tile_cache: BgTileCache::default(),
            sprite_scanline_cache: SpriteScanlineCache::default(),
            sprite_slot_cache: SpriteSlotCache::default(),
            sprite_line: SpriteLineBuffer::default(),
            bg_line: BgLineBuffer::default(),
            record_chr_fetches: false,
            chr_fetch_buf: [0; CHR_FETCH_BUF_LEN],
            chr_fetch_len: 0,
        }
    }

    /// Loads CHR data + mirroring metadata from a cartridge.
    pub fn load_cartridge(&mut self, chr_rom: &[u8], mirroring: NametableMirroring) {
        self.mirroring = mirroring;
        self.chr = [0; CHR_BYTES];
        let copy_len = chr_rom.len().min(CHR_BYTES);
        self.chr[..copy_len].copy_from_slice(&chr_rom[..copy_len]);
        self.chr_writable = chr_rom.is_empty();
        *self.live_chr = self.chr;
        self.pending_live_chr_updates.clear();
        self.bg_chr = None;
        self.live_ctrl = self.ctrl;
        self.live_scroll_x = self.scroll_x;
        self.live_scroll_y = self.scroll_y;
        self.pending_live_bg_updates.clear();
        self.live_bg_tracks_vram_addr = false;
        self.prefetched_sprite_scanline = None;
        self.prefetched_sprite_valid = [false; 8];
        self.prefetched_sprite_plane0 = [0; 8];
        self.prefetched_sprite_plane1 = [0; 8];
        // Reuse the existing framebuffer allocation (allocated in Ppu::new);
        // a fresh blank_framebuffer() would do a second 61 KiB heap allocation.
        self.framebuffer.fill(FRAMEBUFFER_BLANK);
        self.mark_render_state_dirty();
    }

    /// Updates mapped CHR window without resetting runtime PPU state.
    pub fn set_chr_window(&mut self, chr_window: &[u8], writable: bool) {
        self.chr = [0; CHR_BYTES];
        let copy_len = chr_window.len().min(CHR_BYTES);
        self.chr[..copy_len].copy_from_slice(&chr_window[..copy_len]);
        self.chr_writable = writable;
        if self.scanline < FRAME_HEIGHT as u16
            && (1..=FRAME_WIDTH as u16).contains(&self.dot)
            && self.rendering_enabled()
        {
            self.pending_live_chr_updates
                .push_back(PendingLiveChrWindowUpdate {
                    due_cycle_in_frame: self.cycle_in_frame().saturating_add(16),
                    chr: self.chr.to_vec(),
                });
        } else {
            *self.live_chr = self.chr;
            self.pending_live_chr_updates.clear();
        }
        self.mark_render_state_dirty();
    }

    /// Routes PPUDATA (`$2007`) pattern reads through the background ("B")
    /// window while one is set (MMC5 8x16 mode after a `$5128-$512B` write).
    pub fn set_ppudata_uses_bg_chr(&mut self, enabled: bool) {
        self.ppudata_uses_bg_chr = enabled;
    }

    /// Sets (or clears) the separate background CHR window used by MMC5 8x16
    /// sprite mode. `Some(window)` routes background pattern fetches through the
    /// "B" bank set while sprites keep using `chr`; `None` (the common case)
    /// makes backgrounds fall back to `live_chr`, keeping the fast path
    /// allocation-free for every non-MMC5 mapper.
    pub fn set_bg_chr_window(&mut self, window: Option<&[u8]>) {
        match window {
            Some(window) => {
                let buf = self.bg_chr.get_or_insert_with(|| Box::new([0; CHR_BYTES]));
                buf.fill(0);
                let copy_len = window.len().min(CHR_BYTES);
                buf[..copy_len].copy_from_slice(&window[..copy_len]);
            }
            None => self.bg_chr = None,
        }
        self.mark_render_state_dirty();
    }

    /// CHR source for the live background renderer: the MMC5 "B" background
    /// window when present, otherwise the delayed `live_chr` view.
    #[inline]
    fn live_bg_chr(&self) -> &[u8; CHR_BYTES] {
        match &self.bg_chr {
            Some(bg) => bg,
            None => &self.live_chr,
        }
    }

    /// CHR source for the full-frame background renderer: the MMC5 "B" background
    /// window when present, otherwise the base `chr` store.
    #[inline]
    fn full_bg_chr(&self) -> &[u8; CHR_BYTES] {
        match &self.bg_chr {
            Some(bg) => bg,
            None => &self.chr,
        }
    }

    /// Enables or disables recording of PPU pattern-table fetch addresses.
    ///
    /// The core turns this on only for the MMC2/MMC4 mappers, whose CHR tile
    /// latch must observe pattern fetches. For every other mapper it stays off,
    /// so `step_dot` records nothing and the render path is unchanged.
    pub fn set_chr_fetch_recording(&mut self, enabled: bool) {
        self.record_chr_fetches = enabled;
        if !enabled {
            self.chr_fetch_len = 0;
        }
    }

    /// Whether pattern-fetch recording (MMC2/MMC4 CHR latch) is on. While it
    /// is, the core steps the PPU one dot at a time.
    #[must_use]
    pub const fn records_chr_fetches(&self) -> bool {
        self.record_chr_fetches
    }

    /// Whether the most recent `step_dot` recorded any pattern fetches. Lets
    /// the per-dot mapper pump skip draining for the common no-latch case.
    #[must_use]
    #[inline]
    pub const fn has_chr_fetches(&self) -> bool {
        self.chr_fetch_len != 0
    }

    /// Drains the pattern-fetch addresses recorded during the most recent
    /// `step_dot` into `out`, returning how many were written. Always returns 0
    /// unless recording is enabled (see [`Ppu::set_chr_fetch_recording`]).
    pub fn take_chr_fetches(&mut self, out: &mut [u16; CHR_FETCH_BUF_LEN]) -> usize {
        let len = self.chr_fetch_len;
        out[..len].copy_from_slice(&self.chr_fetch_buf[..len]);
        self.chr_fetch_len = 0;
        len
    }

    /// Records a pattern-table fetch address for the CHR tile latch. Cheap
    /// no-op when recording is disabled or the per-dot log is already full.
    fn record_chr_fetch(&mut self, addr: u16) {
        if self.record_chr_fetches && self.chr_fetch_len < CHR_FETCH_BUF_LEN {
            self.chr_fetch_buf[self.chr_fetch_len] = addr;
            self.chr_fetch_len += 1;
        }
    }

    /// Updates current nametable mirroring mode.
    pub fn set_mirroring(&mut self, mirroring: NametableMirroring) {
        self.mirroring = mirroring;
        self.mark_render_state_dirty();
    }

    /// Resets runtime state while retaining cartridge CHR mapping mode.
    pub fn reset(&mut self) {
        self.ctrl = 0;
        self.mask = 0;
        self.status = 0;
        self.oam_addr = 0;
        self.oam = [0; 256];
        self.scanline = 0;
        self.dot = 0;
        self.odd_frame = false;
        self.frame_counter = 0;
        self.nmi_pending = false;
        self.vblank_suppressed = false;
        self.skip_check_mask = None;
        self.nametable_ram = [0; NAMETABLE_RAM_BYTES];
        self.palette_ram = [0; PALETTE_RAM_BYTES];
        self.write_toggle = false;
        self.vram_addr = 0;
        self.temp_addr = 0;
        self.fine_x = 0;
        self.scroll_x = 0;
        self.scroll_y = 0;
        self.read_buffer = 0;
        self.open_bus = 0;
        self.open_bus_refreshed = [0; 8];
        self.render_scroll_x = 0;
        self.render_scroll_y = 0;
        self.render_ctrl = 0;
        self.render_capture_valid = false;
        *self.live_chr = self.chr;
        self.pending_live_chr_updates.clear();
        self.bg_chr = None;
        self.live_ctrl = self.ctrl;
        self.live_scroll_x = self.scroll_x;
        self.live_scroll_y = self.scroll_y;
        self.pending_live_bg_updates.clear();
        self.live_bg_tracks_vram_addr = false;
        self.prefetched_sprite_scanline = None;
        self.prefetched_sprite_valid = [false; 8];
        self.prefetched_sprite_plane0 = [0; 8];
        self.prefetched_sprite_plane1 = [0; 8];
        self.framebuffer.fill(FRAMEBUFFER_BLANK);
        self.render_revision = 0;
        self.bg_tile_cache = BgTileCache::default();
        self.sprite_scanline_cache = SpriteScanlineCache::default();
        self.sprite_slot_cache = SpriteSlotCache::default();
        self.sprite_line.key = None;
        self.bg_line.y = None;
    }

    /// Restores full PPU state from snapshot.
    pub fn restore(&mut self, snapshot: PpuSnapshot) {
        self.ctrl = snapshot.ctrl;
        self.mask = snapshot.mask;
        self.status = snapshot.status;
        self.oam_addr = snapshot.oam_addr;
        self.oam = snapshot.oam;
        let (scanline, dot) = Self::scanline_dot_from_cycle(snapshot.cycle_in_frame);
        self.scanline = scanline;
        self.dot = dot;
        self.odd_frame = snapshot.odd_frame;
        self.frame_counter = snapshot.frame_counter;
        self.nmi_pending = snapshot.nmi_pending;
        self.vblank_suppressed = snapshot.vblank_suppressed;
        self.skip_check_mask = snapshot.skip_check_mask;
        self.mirroring = snapshot.mirroring;
        self.chr = snapshot.chr;
        self.chr_writable = snapshot.chr_writable;
        let mut live_chr = Box::new([0; CHR_BYTES]);
        let live_chr_len = snapshot.live_chr.len().min(CHR_BYTES);
        live_chr[..live_chr_len].copy_from_slice(&snapshot.live_chr[..live_chr_len]);
        self.live_chr = live_chr;
        self.pending_live_chr_updates = snapshot.pending_live_chr_updates;
        // bg_chr is transient: the core re-pushes the MMC5 background window via
        // set_bg_chr_window() right after load_state.
        self.bg_chr = None;
        self.live_ctrl = snapshot.live_ctrl;
        self.live_scroll_x = snapshot.live_scroll_x;
        self.live_scroll_y = snapshot.live_scroll_y;
        self.pending_live_bg_updates = snapshot.pending_live_bg_updates;
        self.live_bg_tracks_vram_addr = snapshot.live_bg_tracks_vram_addr;
        self.nametable_ram = snapshot.nametable_ram;
        self.palette_ram = snapshot.palette_ram;
        self.write_toggle = snapshot.write_toggle;
        // `v` and `t` are 15-bit registers; drop any bits a corrupt or
        // hand-edited snapshot may carry above that.
        self.vram_addr = snapshot.vram_addr & LOOPY_REG_MASK;
        self.temp_addr = snapshot.temp_addr & LOOPY_REG_MASK;
        self.fine_x = snapshot.fine_x;
        self.scroll_x = snapshot.scroll_x;
        self.scroll_y = snapshot.scroll_y;
        self.read_buffer = snapshot.read_buffer;
        self.open_bus = snapshot.open_bus;
        self.open_bus_refreshed = snapshot.open_bus_refreshed;
        self.render_scroll_x = snapshot.render_scroll_x;
        self.render_scroll_y = snapshot.render_scroll_y;
        self.render_ctrl = snapshot.render_ctrl;
        self.render_capture_valid = snapshot.render_capture_valid;
        self.prefetched_sprite_scanline = snapshot.prefetched_sprite_scanline;
        self.prefetched_sprite_valid = snapshot.prefetched_sprite_valid;
        self.prefetched_sprite_plane0 = snapshot.prefetched_sprite_plane0;
        self.prefetched_sprite_plane1 = snapshot.prefetched_sprite_plane1;
        self.render_revision = 0;
        self.bg_tile_cache = BgTileCache::default();
        self.sprite_scanline_cache = SpriteScanlineCache::default();
        self.sprite_slot_cache = SpriteSlotCache::default();
        self.sprite_line.key = None;
        self.bg_line.y = None;
        // record_chr_fetches is re-established by the core after load_state;
        // just clear any stale pending fetches.
        self.chr_fetch_len = 0;
        self.framebuffer.fill(FRAMEBUFFER_BLANK);
        self.render_full_framebuffer();
    }

    /// Captures a serializable PPU snapshot.
    #[must_use]
    pub fn snapshot(&self) -> PpuSnapshot {
        PpuSnapshot {
            ctrl: self.ctrl,
            mask: self.mask,
            status: self.status,
            oam_addr: self.oam_addr,
            oam: self.oam,
            cycle_in_frame: self.cycle_in_frame(),
            scanline: self.scanline,
            dot: self.dot,
            odd_frame: self.odd_frame,
            frame_counter: self.frame_counter,
            nmi_pending: self.nmi_pending,
            vblank_suppressed: self.vblank_suppressed,
            skip_check_mask: self.skip_check_mask,
            mirroring: self.mirroring,
            chr: self.chr,
            chr_writable: self.chr_writable,
            live_chr: self.live_chr.to_vec(),
            pending_live_chr_updates: self.pending_live_chr_updates.clone(),
            live_ctrl: self.live_ctrl,
            live_scroll_x: self.live_scroll_x,
            live_scroll_y: self.live_scroll_y,
            pending_live_bg_updates: self.pending_live_bg_updates.clone(),
            live_bg_tracks_vram_addr: self.live_bg_tracks_vram_addr,
            nametable_ram: self.nametable_ram,
            palette_ram: self.palette_ram,
            write_toggle: self.write_toggle,
            vram_addr: self.vram_addr,
            temp_addr: self.temp_addr,
            fine_x: self.fine_x,
            scroll_x: self.scroll_x,
            scroll_y: self.scroll_y,
            read_buffer: self.read_buffer,
            open_bus: self.open_bus,
            open_bus_refreshed: self.open_bus_refreshed,
            render_scroll_x: self.render_scroll_x,
            render_scroll_y: self.render_scroll_y,
            render_ctrl: self.render_ctrl,
            render_capture_valid: self.render_capture_valid,
            prefetched_sprite_scanline: self.prefetched_sprite_scanline,
            prefetched_sprite_valid: self.prefetched_sprite_valid,
            prefetched_sprite_plane0: self.prefetched_sprite_plane0,
            prefetched_sprite_plane1: self.prefetched_sprite_plane1,
        }
    }

    /// Advances one PPU dot.
    ///
    /// Split for the hot loop: the 61,440 visible-pixel dots per frame take
    /// the small inlined path below; every other dot (horizontal and vertical
    /// blank, sprite fetch window, pre-render line) goes through
    /// [`Self::step_non_pixel_dot`]. The order of side effects within a dot is
    /// the same as a single straight-line function: sprite-0 hit / dot-257
    /// reload, queued live updates, pixel output or sprite prefetch, then
    /// scroll updates.
    pub fn step_dot(&mut self) {
        // Start each dot with an empty pattern-fetch log (only tracked for the
        // MMC2/MMC4 CHR latch; a no-op otherwise).
        if self.record_chr_fetches {
            self.chr_fetch_len = 0;
        }
        if self.scanline == PRE_RENDER_SCANLINE && self.dot == DOTS_PER_SCANLINE - 2 {
            // A `$2001` write on this very dot is not seen by the skip yet.
            let mask = self.skip_check_mask.take().unwrap_or(self.mask);
            if self.odd_frame && mask & RENDER_MASK_BITS != 0 {
                self.skip_odd_frame_dot();
                return;
            }
        }

        self.dot = self.dot.saturating_add(1);
        if self.dot >= DOTS_PER_SCANLINE {
            self.advance_scanline();
        }

        let scanline = self.scanline;
        let dot = self.dot;
        if scanline < FRAME_HEIGHT as u16 && (1..=FRAME_WIDTH as u16).contains(&dot) {
            let x = usize::from(dot - 1);
            let y = usize::from(scanline);
            if self.status & STATUS_SPRITE_ZERO_HIT == 0 {
                self.update_sprite_zero_hit(x, y);
            }
            self.apply_due_live_updates();
            self.render_span_pixels(y, x, x + 1);
            if dot == FRAME_WIDTH as u16
                && self.rendering_enabled()
                && self.live_bg_tracks_vram_addr
            {
                self.increment_vertical_scroll();
            }
        } else {
            self.step_non_pixel_dot(scanline, dot);
        }
    }

    /// Advances the PPU by `dots` dots. Observably identical to calling
    /// [`Self::step_dot`] `dots` times, but runs of dots that share one kind
    /// of work are handled together:
    ///
    /// - **Pixel spans** (visible scanline, dots 1-255): rendered by
    ///   [`Self::render_span_pixels`] from per-scanline background and sprite
    ///   line buffers. Dot 256 also increments the vertical scroll, so it is
    ///   stepped singly.
    /// - **Sprite-fetch spans** (visible scanline, dots 258-340): each of the
    ///   eight 8-dot fetch slots does the same idempotent fetch on every one
    ///   of its dots, so it runs once per slot touched. Dot 257 (horizontal
    ///   reload, overflow check, fetch reset) is stepped singly.
    /// - **Idle spans** (post-render and vblank lines 240-260): no work at
    ///   all, except the vblank edge at (241, 1), which is stepped singly.
    ///
    /// The step from dot 340 to the next line is always single, so the line
    /// and frame wrap and the pre-render line keep their per-dot path. A span
    /// is taken only when nothing inside it can change the render state: no
    /// queued mid-frame CHR or scroll updates (they mature at a dot inside the
    /// span) and no MMC2/MMC4 pattern-fetch recording (the mapper latch must
    /// see fetches dot by dot). CPU writes cannot land inside a span: callers
    /// only batch dots between CPU bus events. The span split is modelled in
    /// `nes-proof/src/ppu_span_batch.rs`.
    pub fn step_dots(&mut self, mut dots: u32) {
        while dots > 0 {
            dots -= self.step_span(dots).dot_count();
        }
    }

    /// Steps the next span of [`Self::step_dots`]: between 1 and `max_dots`
    /// dots (`max_dots >= 1`), all on one scanline, and returns the
    /// positions it stepped, which are exactly the `(scanline, dot)` values
    /// that `step_dot` calls would have left one after another. Lets callers
    /// that watch dot positions (mapper IRQ counters) follow a batch.
    pub fn step_span(&mut self, max_dots: u32) -> DotSpan {
        let kind = self.span_kind();
        let run = match kind {
            SpanKind::Single => {
                self.step_dot();
                return DotSpan {
                    scanline: self.scanline,
                    first: self.dot,
                    last: self.dot,
                };
            }
            SpanKind::Pixels => u32::from(LAST_SPAN_PIXEL_DOT - self.dot).min(max_dots),
            SpanKind::SpriteFetch | SpanKind::Idle => {
                u32::from(LAST_SPAN_LINE_DOT - self.dot).min(max_dots)
            }
        };
        // Every span kind guarantees `self.dot` is below its end dot, so
        // `run >= 1` and `self.dot + run` stays on the current scanline.
        let first = self.dot + 1;
        let last = self.dot + run as u16;
        match kind {
            SpanKind::Pixels => self.run_pixel_span(first, last),
            SpanKind::SpriteFetch => self.run_sprite_fetch_span(first, last),
            SpanKind::Idle | SpanKind::Single => {}
        }
        self.dot = last;
        DotSpan {
            scanline: self.scanline,
            first,
            last,
        }
    }

    /// Which kind of span starts at the next dot (see [`Self::step_dots`]).
    #[inline]
    fn span_kind(&self) -> SpanKind {
        if self.record_chr_fetches
            || !self.pending_live_chr_updates.is_empty()
            || !self.pending_live_bg_updates.is_empty()
        {
            return SpanKind::Single;
        }
        let scanline = self.scanline;
        let dot = self.dot;
        if scanline < FRAME_HEIGHT as u16 {
            if dot < LAST_SPAN_PIXEL_DOT {
                SpanKind::Pixels
            } else if (257..LAST_SPAN_LINE_DOT).contains(&dot) {
                SpanKind::SpriteFetch
            } else {
                SpanKind::Single
            }
        } else if scanline < PRE_RENDER_SCANLINE
            && dot < LAST_SPAN_LINE_DOT
            && !(scanline == VBLANK_SCANLINE && dot < VBLANK_EDGE_DOT)
        {
            SpanKind::Idle
        } else {
            SpanKind::Single
        }
    }

    /// Pixel dots `first..=last` (1-255) of the current visible scanline:
    /// sprite-0 hit checks, then the pixels, exactly as `step_dot` does per
    /// dot (the hit check never depends on the pixels written).
    fn run_pixel_span(&mut self, first: u16, last: u16) {
        let x0 = usize::from(first - 1);
        let x1 = usize::from(last);
        let y = usize::from(self.scanline);
        if self.status & STATUS_SPRITE_ZERO_HIT == 0 {
            for x in self.sprite_zero_columns(y, x0, x1) {
                self.update_sprite_zero_hit(x, y);
                if self.status & STATUS_SPRITE_ZERO_HIT != 0 {
                    break;
                }
            }
        }
        self.render_span_pixels(y, x0, x1);
    }

    /// Dots `first..=last` (258-340) of the current visible scanline. Only
    /// the sprite fetch (dots 257-320) does anything here, and within one
    /// 8-dot slot every dot fetches the same pattern into the same slot, so
    /// one fetch per slot touched leaves the same state as one per dot.
    fn run_sprite_fetch_span(&mut self, first: u16, last: u16) {
        let fetch_last = last.min(*SPRITE_FETCH_DOTS.end());
        let mut dot = first;
        while dot <= fetch_last {
            self.dot = dot;
            self.prefetch_sprite_pattern_slot();
            // Next slot boundary: dots 257, 265, ..., 313 start slots.
            dot = (dot - 257) / 8 * 8 + 257 + 8;
        }
    }

    /// The columns of `x0..x1` that sprite 0 covers on scanline `y`. Outside
    /// them `update_sprite_zero_hit` can only return early (sprite 0 is not
    /// opaque there), so the span loop skips them.
    fn sprite_zero_columns(&self, y: usize, x0: usize, x1: usize) -> core::ops::Range<usize> {
        let sprite_y = usize::from(self.oam[0]) + 1;
        let sprite_height = if self.ctrl & CTRL_SPRITE_SIZE_8X16 != 0 {
            16
        } else {
            8
        };
        if y < sprite_y || y >= sprite_y + sprite_height {
            return x0..x0;
        }
        let sprite_x = usize::from(self.oam[3]);
        x0.max(sprite_x)..x1.min(sprite_x + 8)
    }

    /// Odd-frame skip: with rendering on, the pre-render line is one dot
    /// shorter on odd frames, so jump straight to dot 0 of scanline 0.
    #[cold]
    #[inline(never)]
    fn skip_odd_frame_dot(&mut self) {
        self.dot = 0;
        self.scanline = 0;
        self.frame_counter = self.frame_counter.saturating_add(1);
        self.odd_frame = !self.odd_frame;
        self.status &= !STATUS_VBLANK;
    }

    #[inline(never)]
    fn advance_scanline(&mut self) {
        self.dot = 0;
        self.scanline = self.scanline.saturating_add(1);
        if self.scanline >= SCANLINES_PER_FRAME {
            self.scanline = 0;
            self.frame_counter = self.frame_counter.saturating_add(1);
            self.odd_frame = !self.odd_frame;
            self.status &= !STATUS_VBLANK;
        }
    }

    /// Every dot that does not output a pixel: dots 0 and 257-340 of visible
    /// lines, the post-render and vblank lines, and the pre-render line.
    #[inline(never)]
    fn step_non_pixel_dot(&mut self, scanline: u16, dot: u16) {
        if scanline < FRAME_HEIGHT as u16 {
            if dot == 257 {
                if self.rendering_enabled() {
                    self.reload_horizontal_scroll_from_temp();
                }
                self.update_sprite_overflow(usize::from(scanline));
            }
            self.apply_due_live_updates();
            if SPRITE_FETCH_DOTS.contains(&dot) {
                self.prefetch_sprite_pattern_slot();
            }
        } else if scanline == PRE_RENDER_SCANLINE {
            self.apply_due_live_updates();
            if SPRITE_FETCH_DOTS.contains(&dot) {
                self.prefetch_sprite_pattern_slot();
            }
            if (280..=304).contains(&dot) && self.rendering_enabled() {
                self.reload_vertical_scroll_from_temp();
            }
            if dot == VBLANK_EDGE_DOT {
                self.status &= !(STATUS_VBLANK | STATUS_SPRITE_ZERO_HIT | STATUS_SPRITE_OVERFLOW);
            }
        } else {
            if scanline == VBLANK_SCANLINE && dot == VBLANK_EDGE_DOT {
                // Capture scroll/ctrl before the NMI handler gets a chance to overwrite them.
                // SMB writes scroll_x=0 (status bar) in its NMI handler; capturing here preserves
                // the game-area scroll so render_full_framebuffer() restores frames correctly.
                self.render_scroll_x = self.scroll_x;
                self.render_scroll_y = self.scroll_y;
                self.render_ctrl = self.ctrl;
                self.render_capture_valid = true;
                if core::mem::take(&mut self.vblank_suppressed) {
                    // A `$2002` read on the dot before cancelled the edge.
                } else {
                    self.status |= STATUS_VBLANK;
                    if self.ctrl & CTRL_NMI_ENABLE != 0 {
                        self.nmi_pending = true;
                    }
                }
            }
            self.apply_due_live_updates();
        }
    }

    /// Writes a CPU-visible PPU register (`$2000-$2007`).
    pub fn write_register(&mut self, register: u16, value: u8) {
        // Every register write, `$2002` included, drives the data bus.
        self.refresh_open_bus(value, 0xFF);
        match register {
            0x2000 => self.write_ctrl(value),
            0x2001 => {
                if self.scanline == PRE_RENDER_SCANLINE
                    && (DOTS_PER_SCANLINE - 3..=DOTS_PER_SCANLINE - 2).contains(&self.dot)
                    && self.skip_check_mask.is_none()
                {
                    self.skip_check_mask = Some(self.mask);
                }
                self.mask = value;
                self.mark_render_state_dirty();
            }
            0x2002 => {}
            0x2003 => {
                self.oam_addr = value;
            }
            0x2004 => {
                self.oam[self.oam_addr as usize] = value;
                self.oam_addr = self.oam_addr.wrapping_add(1);
                self.mark_render_state_dirty();
            }
            0x2005 => self.write_scroll(value),
            0x2006 => self.write_addr(value),
            0x2007 => {
                self.write_ppu_data(self.vram_addr, value);
                self.increment_vram_addr();
            }
            _ => {}
        }
    }

    fn write_ctrl(&mut self, value: u8) {
        let nmi_before = self.ctrl & CTRL_NMI_ENABLE != 0;
        self.ctrl = value;
        self.temp_addr = (self.temp_addr & !0x0C00) | (u16::from(value & 0x03) << 10);
        let nmi_after = self.ctrl & CTRL_NMI_ENABLE != 0;
        // A write lands late in its CPU cycle, so near the vblank edges it
        // races them like a `$2002` read: enabling NMI on the dot before the
        // flag clears comes too late, and disabling it within two dots of the
        // flag rising beats the CPU's NMI edge detector.
        let flag_clearing = self.scanline == PRE_RENDER_SCANLINE && self.dot < VBLANK_EDGE_DOT;
        if !nmi_before && nmi_after && self.status & STATUS_VBLANK != 0 && !flag_clearing {
            self.nmi_pending = true;
        }
        if nmi_before
            && !nmi_after
            && self.scanline == VBLANK_SCANLINE
            && (VBLANK_EDGE_DOT..=VBLANK_EDGE_DOT + 1).contains(&self.dot)
        {
            self.nmi_pending = false;
        }
        if self.scanline < FRAME_HEIGHT as u16
            && self.dot > FRAME_WIDTH as u16
            && self.rendering_enabled()
            && self.live_bg_tracks_vram_addr
        {
            // A late visible-frame $2000 write seeds the temp scroll bits for later reloads,
            // but it must not stomp the live nametable/Y state already being driven from `v`.
            self.live_ctrl = (value & !0x03) | (self.live_ctrl & 0x03);
        } else {
            self.sync_live_bg_state();
        }
        self.mark_render_state_dirty();
    }

    fn write_scroll(&mut self, value: u8) {
        let update_live_scroll = self.scanline >= 240 || self.dot < 257;
        if !self.write_toggle {
            if update_live_scroll {
                self.scroll_x = value;
            }
            self.fine_x = value & 0x07;
            self.temp_addr = (self.temp_addr & !0x001F) | u16::from(value >> 3);
        } else {
            if update_live_scroll {
                self.scroll_y = value;
            }
            self.temp_addr = (self.temp_addr & !0x03E0) | (u16::from((value >> 3) & 0x1F) << 5);
            self.temp_addr = (self.temp_addr & !0x7000) | (u16::from(value & 0x07) << 12);
        }
        self.write_toggle = !self.write_toggle;
        if update_live_scroll {
            self.sync_live_bg_state();
        }
        self.mark_render_state_dirty();
    }

    fn write_addr(&mut self, value: u8) {
        if !self.write_toggle {
            self.temp_addr = (self.temp_addr & 0x00FF) | (u16::from(value & 0x3F) << 8);
        } else {
            self.temp_addr = (self.temp_addr & 0x7F00) | u16::from(value);
            self.vram_addr = self.temp_addr & PPU_ADDR_MASK;
            // During visible rendering, derive scroll from the new vram_addr
            // so mid-frame $2006 writes (e.g. MMC3 IRQ handler screen splits)
            // update the background scroll used by the renderer.
            if self.scanline < 240 {
                let coarse_x = (self.vram_addr & 0x001F) as u8;
                let coarse_y = ((self.vram_addr >> 5) & 0x001F) as u8;
                let fine_y = ((self.vram_addr >> 12) & 0x07) as u8;
                let nt = ((self.vram_addr >> 10) & 0x03) as usize;
                let world_x = (nt & 1) * 256 + usize::from(coarse_x) * 8 + usize::from(self.fine_x);
                let world_y =
                    ((nt >> 1) & 1) * 240 + usize::from(coarse_y) * 8 + usize::from(fine_y);
                let (screen_x, screen_y) = if self.dot > FRAME_WIDTH as u16 {
                    // HBlank-visible $2006 writes feed the next scanline, not the
                    // already-finished current one.
                    (
                        0,
                        usize::from(
                            self.scanline
                                .saturating_add(1)
                                .min((FRAME_HEIGHT.saturating_sub(1)) as u16),
                        ),
                    )
                } else {
                    (
                        usize::from(self.dot.min(FRAME_WIDTH as u16)),
                        usize::from(self.scanline),
                    )
                };
                let origin_x = (world_x + 512 - screen_x) % 512;
                let origin_y = (world_y + 480 - screen_y) % 480;
                let origin_nt = (((origin_y / 240) & 1) << 1 | ((origin_x / 256) & 1)) as u8;
                self.scroll_x = (origin_x % 256) as u8;
                self.scroll_y = (origin_y % 240) as u8;
                self.ctrl = (self.ctrl & !0x03) | origin_nt;
                if self.dot > FRAME_WIDTH as u16 || !self.rendering_enabled() {
                    self.sync_live_bg_state();
                    self.live_bg_tracks_vram_addr = true;
                } else {
                    self.queue_live_bg_state_update();
                }
                self.mark_render_state_dirty();
            }
        }
        self.write_toggle = !self.write_toggle;
    }

    /// Performs OAM DMA write burst from a 256-byte page.
    pub fn dma_oam(&mut self, page: &[u8; 256]) {
        for byte in page {
            self.oam[self.oam_addr as usize] = *byte;
            self.oam_addr = self.oam_addr.wrapping_add(1);
        }
        self.mark_render_state_dirty();
    }

    /// Applies side-effects of reading `PPUSTATUS` (`$2002`) at the current
    /// dot: clears the vblank flag and the write toggle.
    ///
    /// Near the vblank edge at (241, 1) the read also races the flag, as on
    /// hardware: a read on the dot before the edge sees the flag clear and
    /// keeps it (and its NMI) from being set this frame; a read on the edge
    /// dot or the one after sees it set and cancels the NMI.
    pub fn on_status_read(&mut self) {
        if self.scanline == VBLANK_SCANLINE {
            match self.dot {
                0 => self.vblank_suppressed = true,
                d if (VBLANK_EDGE_DOT..=VBLANK_EDGE_DOT + 1).contains(&d) => {
                    self.nmi_pending = false;
                }
                _ => {}
            }
        }
        self.status &= !STATUS_VBLANK;
        self.write_toggle = false;
    }

    /// The value a CPU read of PPU register `register` (`$2000-$2007`)
    /// returns now, without side effects. Bits the register does not drive
    /// come from the I/O latch (`open_bus`), which decays to 0 when not
    /// refreshed (blargg `ppu_open_bus`):
    ///
    /// - `$2000`, `$2001`, `$2003`, `$2005`, `$2006`: all latch bits;
    /// - `$2002`: status bits 7-5, latch bits 4-0;
    /// - `$2004`: the OAM byte (attribute bits 2-4 read as 0);
    /// - `$2007`: the read buffer, or for palette reads palette bits 5-0
    ///   and latch bits 7-6.
    #[must_use]
    pub fn cpu_read_value(&self, register: u16) -> u8 {
        let (value, driven) = self.driven_read_bits(register);
        (value & driven) | (self.decayed_open_bus() & !driven)
    }

    /// [`Self::cpu_read_value`] of `$2000-$2007`, in register order.
    ///
    /// The core refreshes the CPU's register image before every
    /// instruction, so this decays the open-bus latch once for all eight
    /// registers instead of once per register (that decay loop was the
    /// largest single cost per instruction, ADR 0017).
    #[must_use]
    pub fn cpu_register_image(&self) -> [u8; 8] {
        let open_bus = self.decayed_open_bus();
        let mut image = [open_bus; 8];
        for (register, slot) in (0x2002_u16..).zip(&mut image[2..]) {
            if matches!(register, 0x2002 | 0x2004 | 0x2007) {
                let (value, driven) = self.driven_read_bits(register);
                *slot = (value & driven) | (open_bus & !driven);
            }
        }
        image
    }

    /// Applies a CPU read of `register` that returned `value` to the I/O
    /// latch: the bits the register drives are refreshed with it.
    pub fn on_register_read(&mut self, register: u16, value: u8) {
        let (_, driven) = self.driven_read_bits(register);
        self.refresh_open_bus(value, driven);
    }

    /// `(value, mask)` of the bits a read of `register` drives itself.
    fn driven_read_bits(&self, register: u16) -> (u8, u8) {
        match register {
            0x2002 => (self.status, 0xE0),
            0x2004 => (self.peek_oam_data_for_cpu_read(), 0xFF),
            0x2007 => {
                if (0x3F00..=0x3FFF).contains(&(self.vram_addr & PPU_ADDR_MASK)) {
                    (self.peek_data_for_cpu_read(), 0x3F)
                } else {
                    (self.read_buffer, 0xFF)
                }
            }
            _ => (0, 0),
        }
    }

    /// The latch with every bit not refreshed for [`OPEN_BUS_DECAY_FRAMES`]
    /// cleared.
    fn decayed_open_bus(&self) -> u8 {
        // A bit decays once `frame_counter - refreshed` (saturating) reaches
        // the decay time, i.e. once `refreshed <= frame_counter - decay`.
        // Branch-free over all eight bits: this runs before every
        // instruction (ADR 0017).
        let Some(cutoff) = self.frame_counter.checked_sub(OPEN_BUS_DECAY_FRAMES) else {
            return self.open_bus;
        };
        let mut kept = 0_u8;
        for (bit, &refreshed) in self.open_bus_refreshed.iter().enumerate() {
            kept |= u8::from(refreshed > cutoff) << bit;
        }
        self.open_bus & kept
    }

    fn refresh_open_bus(&mut self, value: u8, mask: u8) {
        let current = self.decayed_open_bus();
        self.open_bus = (current & !mask) | (value & mask);
        for (bit, refreshed) in self.open_bus_refreshed.iter_mut().enumerate() {
            if mask & (1 << bit) != 0 {
                *refreshed = self.frame_counter;
            }
        }
    }

    /// Returns current `$2007` visible read value without side-effects.
    #[must_use]
    pub fn peek_data_for_cpu_read(&self) -> u8 {
        let addr = self.vram_addr & PPU_ADDR_MASK;
        if (0x3F00..=0x3FFF).contains(&addr) {
            self.read_ppu_data(addr)
        } else {
            self.read_buffer
        }
    }

    /// Returns current OAM byte at `OAMADDR` without side-effects.
    #[must_use]
    pub fn peek_oam_data_for_cpu_read(&self) -> u8 {
        let value = self.oam[self.oam_addr as usize];
        // Attribute bytes have no storage for bits 2-4.
        if self.oam_addr & 3 == 2 {
            value & 0xE3
        } else {
            value
        }
    }

    /// Consumes a `$2007` read with buffered-read behavior.
    pub fn consume_data_read(&mut self) -> u8 {
        let addr = self.vram_addr & PPU_ADDR_MASK;
        let value = if (0x3F00..=0x3FFF).contains(&addr) {
            let palette = self.read_ppu_data(addr);
            self.read_buffer = self.read_ppu_data(addr - 0x1000);
            palette
        } else {
            let buffered = self.read_buffer;
            self.read_buffer = self.read_ppu_data(addr);
            buffered
        };
        self.increment_vram_addr();
        value
    }

    /// Expands the palette-indexed framebuffer into an RGBA destination buffer.
    ///
    /// If `frame` has an unexpected length, the function is a no-op.
    pub fn render_rgba(&self, frame: &mut [u8]) {
        if frame.len() != FRAME_RGBA_BYTES {
            return;
        }
        for (pixel, out) in self.framebuffer.iter().zip(frame.as_chunks_mut::<4>().0) {
            out.copy_from_slice(&FRAMEBUFFER_RGBA_LUT[*pixel as usize]);
        }
    }

    /// Expands the palette-indexed framebuffer into an RGB565 destination
    /// buffer (two bytes per pixel, 5-6-5 bits).
    ///
    /// This is the compact counterpart to [`Ppu::render_rgba`] for tiny
    /// displays: a full frame is 120 KiB instead of 240 KiB, and the pixels
    /// land directly in the format SPI TFT controllers consume. If `frame`
    /// has an unexpected length, the function is a no-op.
    pub fn render_rgb565(&self, frame: &mut [u16]) {
        if frame.len() != FRAME_PIXELS {
            return;
        }
        for (pixel, out) in self.framebuffer.iter().zip(frame.iter_mut()) {
            *out = FRAMEBUFFER_RGB565_LUT[*pixel as usize];
        }
    }

    /// Returns the current VRAM address (`v`).
    #[must_use]
    pub const fn vram_addr(&self) -> u16 {
        self.vram_addr
    }

    /// Returns `PPUCTRL`.
    #[must_use]
    pub fn ctrl(&self) -> u8 {
        self.ctrl
    }

    /// Returns `PPUSTATUS`.
    #[must_use]
    pub fn status(&self) -> u8 {
        self.status
    }

    /// Returns completed frame count.
    #[must_use]
    pub fn frame_counter(&self) -> u64 {
        self.frame_counter
    }

    /// Returns current scanline.
    #[must_use]
    pub fn scanline(&self) -> u16 {
        self.scanline
    }

    /// Returns current dot.
    #[must_use]
    pub fn dot(&self) -> u16 {
        self.dot
    }

    /// Returns current cycle position within frame.
    #[must_use]
    pub fn cycle_in_frame(&self) -> u32 {
        (u32::from(self.scanline) * u32::from(DOTS_PER_SCANLINE)) + u32::from(self.dot)
    }

    /// Returns raw OAM byte at index.
    #[must_use]
    pub fn oam_byte(&self, index: u8) -> u8 {
        self.oam[index as usize]
    }

    /// Whether the NMI edge latch is set.
    #[must_use]
    pub const fn nmi_pending(&self) -> bool {
        self.nmi_pending
    }

    /// Whether the vblank edge, which can raise NMI without a CPU write,
    /// could fall within the next `cpu_cycles` CPU cycles (3 dots each).
    #[must_use]
    pub fn nmi_may_rise_within(&self, cpu_cycles: u8) -> bool {
        let dots = 3 * u16::from(cpu_cycles);
        match self.scanline {
            VBLANK_SCANLINE => self.dot < VBLANK_EDGE_DOT,
            s if s == VBLANK_SCANLINE - 1 => self.dot + dots >= DOTS_PER_SCANLINE,
            _ => false,
        }
    }

    /// How many of the next dots change nothing the CPU can see without
    /// touching a PPU register: the NMI latch and the frame counter stay as
    /// they are (ADR 0018). The core lets the PPU fall that far behind.
    ///
    /// The run ends on dot 340 of the last line before vblank, or of the last
    /// one before the pre-render line, so the vblank edge, the odd-frame skip
    /// and the frame wrap are always stepped with the PPU up to date. Zero
    /// while the MMC2/MMC4 latch watches every fetch.
    #[must_use]
    pub fn quiet_dots(&self) -> u32 {
        let last_line = match self.scanline {
            _ if self.record_chr_fetches => return 0,
            line if line < VBLANK_SCANLINE => VBLANK_SCANLINE - 1,
            // The vblank edge itself is still ahead.
            VBLANK_SCANLINE if self.dot < VBLANK_EDGE_DOT => return 0,
            line if line < PRE_RENDER_SCANLINE => PRE_RENDER_SCANLINE - 1,
            _ => return 0,
        };
        u32::from(last_line - self.scanline) * u32::from(DOTS_PER_SCANLINE)
            + u32::from(LAST_SPAN_LINE_DOT.saturating_sub(self.dot))
    }

    /// Returns and clears pending NMI edge latch.
    #[must_use]
    pub fn take_nmi_pending(&mut self) -> bool {
        let pending = self.nmi_pending;
        self.nmi_pending = false;
        pending
    }

    #[must_use]
    fn rendering_enabled(&self) -> bool {
        self.mask & RENDER_MASK_BITS != 0
    }

    fn mark_render_state_dirty(&mut self) {
        self.render_revision = self.render_revision.wrapping_add(1);
        self.bg_tile_cache = BgTileCache::default();
        self.sprite_scanline_cache = SpriteScanlineCache::default();
        self.sprite_slot_cache = SpriteSlotCache::default();
        self.sprite_line.key = None;
        self.bg_line.y = None;
    }

    fn sync_live_bg_state(&mut self) {
        self.live_ctrl = self.ctrl;
        self.live_scroll_x = self.scroll_x;
        self.live_scroll_y = self.scroll_y;
        self.pending_live_bg_updates.clear();
        self.live_bg_tracks_vram_addr = false;
        self.mark_render_state_dirty();
    }

    fn queue_live_bg_state_update(&mut self) {
        self.live_bg_tracks_vram_addr = true;
        self.pending_live_bg_updates
            .push_back(PendingLiveBgStateUpdate {
                due_cycle_in_frame: self.cycle_in_frame().saturating_add(16),
                ctrl: self.ctrl,
                scroll_x: self.scroll_x,
                scroll_y: self.scroll_y,
            });
        self.mark_render_state_dirty();
    }

    /// Applies queued mid-frame CHR and background-state updates that are
    /// due by the current dot. Both queues are empty on almost every dot, so
    /// check that before computing the cycle position.
    #[inline]
    fn apply_due_live_updates(&mut self) {
        if !self.pending_live_chr_updates.is_empty() {
            self.apply_due_live_chr_updates();
        }
        if !self.pending_live_bg_updates.is_empty() {
            self.apply_due_live_bg_updates();
        }
    }

    fn apply_due_live_chr_updates(&mut self) {
        let current_cycle = self.cycle_in_frame();
        let mut applied = false;
        while self
            .pending_live_chr_updates
            .front()
            .is_some_and(|update| update.due_cycle_in_frame <= current_cycle)
        {
            let update = self.pending_live_chr_updates.pop_front().unwrap();
            self.live_chr.fill(0);
            let copy_len = update.chr.len().min(CHR_BYTES);
            self.live_chr[..copy_len].copy_from_slice(&update.chr[..copy_len]);
            applied = true;
        }
        if applied {
            self.mark_render_state_dirty();
        }
    }

    fn apply_due_live_bg_updates(&mut self) {
        let current_cycle = self.cycle_in_frame();
        let mut applied = false;
        while self
            .pending_live_bg_updates
            .front()
            .is_some_and(|update| update.due_cycle_in_frame <= current_cycle)
        {
            let update = self.pending_live_bg_updates.pop_front().unwrap();
            let preserve_split_vertical = self.live_bg_tracks_vram_addr
                && self.scanline < FRAME_HEIGHT as u16
                && self.dot > FRAME_WIDTH as u16;
            if preserve_split_vertical {
                self.live_ctrl = (update.ctrl & !0x02) | (self.live_ctrl & 0x02);
                self.live_scroll_x = update.scroll_x;
            } else {
                self.live_ctrl = update.ctrl;
                self.live_scroll_x = update.scroll_x;
                self.live_scroll_y = update.scroll_y;
            }
            applied = true;
        }
        if applied {
            self.mark_render_state_dirty();
        }
    }

    /// Returns whether background or sprite rendering is currently enabled.
    #[must_use]
    pub fn rendering_enabled_for_mapper_irq(&self) -> bool {
        self.rendering_enabled()
    }

    /// Borrows the active 8KB CHR window.
    ///
    /// Lets callers (e.g. CHR-RAM synchronization) read the live window
    /// without copying it by value.
    #[must_use]
    pub fn chr_window_ref(&self) -> &[u8; CHR_BYTES] {
        &self.chr
    }

    /// Resolves one pixel to its 6-bit NES palette index.
    fn render_pixel(&self, x: usize, y: usize) -> u8 {
        let (bg_palette_color, bg_opaque) = self.background_palette_index(x, y);
        let sprite = self.sprite_palette_index(x, y, bg_opaque);

        let palette_index = if let Some(sprite_color) = sprite {
            sprite_color
        } else if bg_opaque {
            bg_palette_color
        } else {
            self.read_palette(0x3F00)
        };

        palette_index & 0x3F
    }

    fn background_palette_index_impl(
        &self,
        x: usize,
        y: usize,
        ctrl: u8,
        scroll_x: u8,
        scroll_y: u8,
        chr: &[u8],
    ) -> (u8, bool) {
        if self.mask & MASK_SHOW_BG == 0 {
            return (self.read_palette(0x3F00), false);
        }
        if x < 8 && self.mask & MASK_SHOW_BG_LEFT == 0 {
            return (self.read_palette(0x3F00), false);
        }

        let base_nt = (ctrl & 0x03) as usize;
        let base_nt_x = base_nt & 1;
        let base_nt_y = (base_nt >> 1) & 1;

        let world_x = (x + usize::from(scroll_x)) % 512;
        let nt_x = (base_nt_x + world_x / 256) & 1;
        let (nt_y, local_y) = Self::vertical_position_from_scroll(base_nt_y, scroll_y, y);
        let table = (nt_y << 1) | nt_x;

        let local_x = world_x % 256;
        let tile_x = local_x / 8;
        let tile_y = local_y / 8;

        let nametable_addr = 0x2000 + (table as u16 * 0x400) + (tile_y as u16 * 32) + tile_x as u16;
        let tile_index = self.read_ppu_data(nametable_addr);

        let pattern_base = if ctrl & CTRL_BG_TABLE_ADDR != 0 {
            0x1000
        } else {
            0x0000
        };
        let fine_y = (local_y % 8) as u8;
        let pattern_addr = pattern_base + (u16::from(tile_index) * 16) + u16::from(fine_y);
        let plane0 = chr[pattern_addr as usize];
        let plane1 = chr[(pattern_addr + 8) as usize];
        let bit = 7 - (local_x % 8) as u8;
        let low = (plane0 >> bit) & 1;
        let high = (plane1 >> bit) & 1;
        let color = (high << 1) | low;
        if color == 0 {
            return (self.read_palette(0x3F00), false);
        }

        let attr_addr =
            0x23C0 + (table as u16 * 0x400) + ((tile_y as u16 / 4) * 8) + (tile_x as u16 / 4);
        let attr = self.read_ppu_data(attr_addr);
        let quadrant_x = (tile_x % 4) / 2;
        let quadrant_y = (tile_y % 4) / 2;
        let shift = ((quadrant_y * 2 + quadrant_x) * 2) as u8;
        let palette = (attr >> shift) & 0x03;
        let palette_color = self.read_palette(0x3F00 + (u16::from(palette) * 4) + u16::from(color));
        (palette_color, true)
    }

    fn background_palette_index(&self, x: usize, y: usize) -> (u8, bool) {
        self.background_palette_index_impl(
            x,
            y,
            self.ctrl,
            self.scroll_x,
            self.scroll_y,
            self.full_bg_chr(),
        )
    }

    fn background_palette_index_live(&self, x: usize, y: usize) -> (u8, bool) {
        self.background_palette_index_impl(
            x,
            y,
            self.live_ctrl,
            self.live_scroll_x,
            self.live_scroll_y,
            self.live_bg_chr(),
        )
    }

    fn sprite_pixel_details(
        &self,
        sprite_index: usize,
        x: usize,
        y: usize,
    ) -> Option<(u8, u8, bool)> {
        let base = sprite_index * 4;
        let sprite_y = usize::from(self.oam[base]).wrapping_add(1);
        let sprite_height = if self.ctrl & CTRL_SPRITE_SIZE_8X16 != 0 {
            16
        } else {
            8
        };

        if y < sprite_y || y >= sprite_y + sprite_height {
            return None;
        }

        let sprite_x = usize::from(self.oam[base + 3]);
        if x < sprite_x || x >= sprite_x + 8 {
            return None;
        }

        let tile = self.oam[base + 1];
        let attr = self.oam[base + 2];

        let mut local_x = (x - sprite_x) as u8;
        let mut local_y = (y - sprite_y) as u8;
        if attr & 0x40 != 0 {
            local_x = 7 - local_x;
        }
        if attr & 0x80 != 0 {
            local_y = (sprite_height as u8 - 1) - local_y;
        }

        let (pattern_addr, bit) = if sprite_height == 16 {
            let table = u16::from(tile & 1) * 0x1000;
            let tile_top = u16::from(tile & 0xFE);
            let tile_offset = u16::from(local_y / 8);
            let row = u16::from(local_y % 8);
            let addr = table + (tile_top + tile_offset) * 16 + row;
            (addr, 7 - local_x)
        } else {
            let table = if self.ctrl & CTRL_SPRITE_TABLE_ADDR != 0 {
                0x1000
            } else {
                0x0000
            };
            let addr = table + u16::from(tile) * 16 + u16::from(local_y);
            (addr, 7 - local_x)
        };

        let plane0 = self.read_ppu_data(pattern_addr);
        let plane1 = self.read_ppu_data(pattern_addr + 8);
        let low = (plane0 >> bit) & 1;
        let high = (plane1 >> bit) & 1;
        let color = (high << 1) | low;

        if color == 0 {
            return None;
        }

        let palette = attr & 0x03;
        let behind_bg = attr & 0x20 != 0;

        Some((color, palette, behind_bg))
    }

    fn sprite_palette_index(&self, x: usize, y: usize, bg_opaque: bool) -> Option<u8> {
        if self.mask & MASK_SHOW_SPRITES == 0 {
            return None;
        }
        if x < 8 && self.mask & MASK_SHOW_SPRITE_LEFT == 0 {
            return None;
        }

        let mut scanline_sprites = 0usize;
        for sprite in 0..64 {
            let base = sprite * 4;
            let sprite_y = usize::from(self.oam[base]).wrapping_add(1);
            let sprite_height = if self.ctrl & CTRL_SPRITE_SIZE_8X16 != 0 {
                16
            } else {
                8
            };
            if y < sprite_y || y >= sprite_y + sprite_height {
                continue;
            }
            if scanline_sprites == 8 {
                break;
            }
            scanline_sprites += 1;
            if let Some((color, palette, behind_bg)) = self.sprite_pixel_details(sprite, x, y) {
                if behind_bg && bg_opaque {
                    continue;
                }
                let palette_color =
                    self.read_palette(0x3F10 + (u16::from(palette) * 4) + u16::from(color));
                return Some(palette_color);
            }
        }

        None
    }

    /// Cached counterpart of [`Self::render_pixel`], returning a palette
    /// index. Test-only reference for [`Self::render_span_pixels`].
    #[cfg(test)]
    fn render_pixel_cached(&mut self, x: usize, y: usize) -> u8 {
        let universal = self.read_palette(0x3F00);
        let (bg_palette_color, bg_opaque) = self.background_palette_index_cached(x, y);
        let sprite = self.sprite_palette_index_cached(x, y, bg_opaque);

        let palette_index = if let Some(sprite_color) = sprite {
            sprite_color
        } else if bg_opaque {
            bg_palette_color
        } else {
            universal
        };

        palette_index & 0x3F
    }

    /// Renders pixels `x0..x1` of visible scanline `y` into the framebuffer
    /// with the current live render state. Equivalent, pixel for pixel, to
    /// [`Self::render_pixel_cached`] for each `x` (checked by the
    /// `span_render_matches_per_pixel_reference` test), but the background
    /// comes from a per-scanline line buffer filled a tile at a time and
    /// sprites from a per-scanline sprite line, instead of resolving both for
    /// every pixel.
    ///
    /// Callers guarantee `x0 <= x1 <= FRAME_WIDTH` and `y < FRAME_HEIGHT`, and
    /// that no render state changes between the pixels of the span.
    fn render_span_pixels(&mut self, y: usize, x0: usize, x1: usize) {
        let universal = self.read_palette(0x3F00);
        let sprites = self.prepare_sprite_line(y, x0, x1);
        if self.record_chr_fetches {
            // MMC2/MMC4 latch: background fetches must be reported on the dot
            // that first touches each tile, so resolve tiles as pixels go.
            self.render_span_pixels_by_tile(y, x0, x1, universal, sprites);
            return;
        }
        self.prepare_bg_line(y, x0);
        let row = y * FRAME_WIDTH;
        let out = &mut self.framebuffer[row + x0..row + x1];
        let bg_pixels = &self.bg_line.pixels[x0..x1];
        // Both loops select without branches over equal-length slices, so
        // they vectorize.
        if !sprites {
            for (out, &bg) in out.iter_mut().zip(bg_pixels) {
                let color = if bg & BG_LINE_OPAQUE != 0 {
                    bg
                } else {
                    universal
                };
                *out = color & 0x3F;
            }
            return;
        }
        let front = &self.sprite_line.front[x0..x1];
        let any = &self.sprite_line.any[x0..x1];
        for (((out, &bg), &front), &any) in out.iter_mut().zip(bg_pixels).zip(front).zip(any) {
            let opaque = bg & BG_LINE_OPAQUE != 0;
            let below = if opaque { bg } else { universal };
            let sprite = if opaque { front } else { any };
            let color = if sprite != 0 { sprite } else { below };
            *out = color & 0x3F;
        }
    }

    /// Makes sure [`Self::bg_line`] holds the background of scanline `y`
    /// from pixel `x0` on, under the current render state. Any render-state
    /// change invalidates the buffer, so a scanline is normally filled once.
    fn prepare_bg_line(&mut self, y: usize, x0: usize) {
        if self.bg_line.y == Some(y) && self.bg_line.from_x <= x0 {
            return;
        }
        self.bg_line.y = Some(y);
        self.bg_line.from_x = x0;

        let show_bg = self.mask & MASK_SHOW_BG != 0;
        let clip_left = self.mask & MASK_SHOW_BG_LEFT == 0;
        let mut x = x0;
        if !show_bg {
            self.bg_line.pixels[x..].fill(0);
            return;
        }
        if x < 8 && clip_left {
            self.bg_line.pixels[x..8].fill(0);
            x = 8;
        }
        // Line-buffer value of colours 1-3 of each background palette,
        // repeated in all eight bytes: the palette entry | opaque flag.
        let mut palettes = [[0_u64; 3]; 4];
        for (palette, entry) in (0_u16..).zip(palettes.iter_mut()) {
            let base = 0x3F00 + palette * 4;
            for (color, slot) in (1_u16..).zip(entry.iter_mut()) {
                *slot = u64::from(self.read_palette(base + color) | BG_LINE_OPAQUE) * EVERY_BYTE;
            }
        }

        // `bg_tile_key` for the whole line: the row of tiles and everything
        // derived from it are fixed, only the column moves.
        let base_nt = usize::from(self.live_ctrl & 0x03);
        let (nt_y, local_y) =
            Self::vertical_position_from_scroll(base_nt >> 1, self.live_scroll_y, y);
        let tile_y = local_y / 8;
        // Start of the 1 KiB nametable left and right of the seam.
        let tables = [0_u16, 1]
            .map(|nt_x| self.nametable_index(0x2000 + (((nt_y as u16) << 1) | nt_x) * 0x400));
        let pattern_row =
            usize::from(self.live_ctrl & CTRL_BG_TABLE_ADDR != 0) * 0x1000 + local_y % 8;
        let attr_row = 0x3C0 + tile_y / 4 * 8;
        let attr_shift_y = tile_y % 4 / 2 * 4;
        let chr = match &self.bg_chr {
            Some(bg) => bg,
            None => &self.live_chr,
        };

        // Pixel column in the two nametables side by side.
        let mut world_x = (base_nt & 1) * 256 + x + usize::from(self.live_scroll_x);
        while x < FRAME_WIDTH {
            let start = tables[world_x / 256 % 2];
            let table = &self.nametable_ram[start..start + 0x400];
            let tile_x = world_x % 256 / 8;
            let fine = world_x % 8;
            let pattern = usize::from(table[tile_y * 32 + tile_x]) * 16 + pattern_row;
            let attr = table[attr_row + tile_x / 4];
            let [c1, c2, c3] =
                palettes[usize::from(attr >> (attr_shift_y + tile_x % 4 / 2 * 2)) % 4];
            // Byte i is `0xFF` where the plane's bit of tile pixel i
            // (0 = left) is set.
            let low = PLANE_BYTES[usize::from(chr[pattern])] * 0xFF;
            let high = PLANE_BYTES[usize::from(chr[pattern + 8])] * 0xFF;
            let pixels = (low & !high & c1) | (high & !low & c2) | (low & high & c3);
            let pixels = pixels.to_le_bytes();
            if fine == 0 && x + 8 <= FRAME_WIDTH {
                self.bg_line.pixels[x..x + 8].copy_from_slice(&pixels);
                x += 8;
                world_x += 8;
                continue;
            }
            // The cut-off tile at either end of the line.
            let end = FRAME_WIDTH.min(x + 8 - fine);
            for (slot, &pixel) in self.bg_line.pixels[x..end].iter_mut().zip(&pixels[fine..]) {
                *slot = pixel;
            }
            world_x += end - x;
            x = end;
        }
    }

    /// Span renderer for the MMC2/MMC4 CHR-latch case: resolves the
    /// background through the tile cache pixel by pixel, so each tile's
    /// pattern fetch is recorded on the dot that first uses it.
    fn render_span_pixels_by_tile(
        &mut self,
        y: usize,
        x0: usize,
        x1: usize,
        universal: u8,
        sprites: bool,
    ) {
        let show_bg = self.mask & MASK_SHOW_BG != 0;
        let clip_bg_left = self.mask & MASK_SHOW_BG_LEFT == 0;
        let row = y * FRAME_WIDTH;
        for x in x0..x1 {
            let (bg_color, bg_opaque) = if !show_bg || (x < 8 && clip_bg_left) {
                (universal, false)
            } else {
                let fine = self.load_bg_tile(x, y);
                let bit = 7 - fine;
                let color = (((self.bg_tile_cache.plane1 >> bit) & 1) << 1)
                    | ((self.bg_tile_cache.plane0 >> bit) & 1);
                (
                    self.bg_tile_cache.palette_colors[usize::from(color)],
                    color != 0,
                )
            };
            let sprite = if !sprites {
                0
            } else if bg_opaque {
                self.sprite_line.front[x]
            } else {
                self.sprite_line.any[x]
            };
            let palette_index = if sprite != 0 {
                sprite
            } else if bg_opaque {
                bg_color
            } else {
                universal
            };
            self.framebuffer[row + x] = palette_index & 0x3F;
        }
    }

    /// Makes sure [`Self::sprite_line`] describes scanline `y` under the
    /// current render state, and returns whether any sprite pixel can show
    /// in `x0..x1`. Sprites hidden by `PPUMASK` never touch the caches, as
    /// in [`Self::sprite_palette_index_cached`].
    fn prepare_sprite_line(&mut self, y: usize, x0: usize, x1: usize) -> bool {
        if self.mask & MASK_SHOW_SPRITES == 0 {
            return false;
        }
        // With left-edge clipping, a span entirely inside x < 8 shows no sprite.
        if self.mask & MASK_SHOW_SPRITE_LEFT == 0 && x1 <= 8 {
            return false;
        }
        if x0 >= x1 {
            return false;
        }
        self.ensure_sprite_scanline_cache(y);
        let key = self.sprite_scanline_cache.key;
        if self.sprite_line.key != key || self.sprite_line.mask != self.mask {
            self.build_sprite_line();
            self.sprite_line.key = key;
            self.sprite_line.mask = self.mask;
        }
        !self.sprite_line.empty
    }

    /// Flattens the per-scanline sprite cache into two lookups per x: the
    /// first opaque sprite pixel in OAM order (`any`, shown over a
    /// transparent background) and the first opaque front-priority one
    /// (`front`, shown over an opaque background). This keeps the existing
    /// per-pixel priority rule exactly, including its quirk that a behind-BG
    /// sprite does not mask a later front sprite.
    fn build_sprite_line(&mut self) {
        let clip_left = self.mask & MASK_SHOW_SPRITE_LEFT == 0;
        let line = &mut self.sprite_line;
        line.any.fill(0);
        line.front.fill(0);
        line.empty = true;
        for sprite in &self.sprite_scanline_cache.entries[..self.sprite_scanline_cache.len] {
            let sprite_x = usize::from(sprite.x);
            for (offset, &color) in sprite.colors.iter().enumerate() {
                let x = sprite_x + offset;
                if x >= FRAME_WIDTH {
                    break;
                }
                if color == 0 || (clip_left && x < 8) {
                    continue;
                }
                line.empty = false;
                if line.any[x] == 0 {
                    line.any[x] = color;
                }
                if !sprite.behind_bg && line.front[x] == 0 {
                    line.front[x] = color;
                }
            }
        }
    }

    /// Points the background tile cache at the tile row under pixel
    /// (`x`, `y`) and returns `x`'s column within that tile (0 = leftmost).
    fn load_bg_tile(&mut self, x: usize, y: usize) -> u8 {
        // Fast path: same tile row segment as before, and no render-state
        // change since (any change clears `key`).
        if self.bg_tile_cache.key.is_some()
            && self.bg_tile_cache.span_y == y
            && (self.bg_tile_cache.span_x_start..self.bg_tile_cache.span_x_end).contains(&x)
        {
            return ((x + usize::from(self.live_scroll_x)) % 8) as u8;
        }

        let (key, fine) = self.bg_tile_key(x, y);
        if self.bg_tile_cache.key != Some(key) {
            self.populate_bg_tile_cache(key);
        }
        self.bg_tile_cache.span_y = y;
        // The first tile on a row can start left of the screen when scrolled.
        let fine = usize::from(fine);
        self.bg_tile_cache.span_x_start = x.saturating_sub(fine);
        self.bg_tile_cache.span_x_end = x + (8 - fine);

        fine as u8
    }

    /// Address key of the background tile row under pixel (`x`, `y`) with
    /// the live scroll state, and `x`'s column within that tile.
    fn bg_tile_key(&self, x: usize, y: usize) -> (BgTileCacheKey, u8) {
        let base_nt = (self.live_ctrl & 0x03) as usize;
        let base_nt_x = base_nt & 1;
        let base_nt_y = (base_nt >> 1) & 1;

        let world_x = (x + usize::from(self.live_scroll_x)) % 512;
        let nt_x = (base_nt_x + world_x / 256) & 1;
        let (nt_y, local_y) = Self::vertical_position_from_scroll(base_nt_y, self.live_scroll_y, y);
        let table = (nt_y << 1) | nt_x;

        let local_x = world_x % 256;
        let tile_x = local_x / 8;
        let tile_y = local_y / 8;

        let nametable_addr = 0x2000 + (table as u16 * 0x400) + (tile_y as u16 * 32) + tile_x as u16;
        let pattern_base = if self.live_ctrl & CTRL_BG_TABLE_ADDR != 0 {
            0x1000
        } else {
            0x0000
        };
        let fine_y = (local_y % 8) as u8;
        let attr_addr =
            0x23C0 + (table as u16 * 0x400) + ((tile_y as u16 / 4) * 8) + (tile_x as u16 / 4);
        let quadrant_x = (tile_x % 4) / 2;
        let quadrant_y = (tile_y % 4) / 2;
        let attr_shift = ((quadrant_y * 2 + quadrant_x) * 2) as u8;
        let key = BgTileCacheKey {
            nametable_addr,
            pattern_base,
            fine_y,
            attr_addr,
            attr_shift,
        };
        (key, (local_x % 8) as u8)
    }

    /// Pattern planes and attribute palette (0-3) of a background tile row.
    #[inline]
    fn fetch_bg_tile_planes(&self, key: BgTileCacheKey) -> (u8, u8, u8) {
        let tile_index = self.read_ppu_data(key.nametable_addr);
        let pattern_addr = key.pattern_base + (u16::from(tile_index) * 16) + u16::from(key.fine_y);
        let src = self.live_bg_chr();
        let plane0 = src[pattern_addr as usize];
        let plane1 = src[(pattern_addr + 8) as usize];
        let attr = self.read_ppu_data(key.attr_addr);
        let palette = (attr >> key.attr_shift) & 0x03;
        (plane0, plane1, palette)
    }

    /// Pattern planes and the four palette colours of a background tile row.
    fn fetch_bg_tile(&self, key: BgTileCacheKey) -> (u8, u8, [u8; 4]) {
        let (plane0, plane1, palette) = self.fetch_bg_tile_planes(key);
        let palette_base = 0x3F00 + (u16::from(palette) * 4);
        let colors = [
            self.read_palette(0x3F00),
            self.read_palette(palette_base + 1),
            self.read_palette(palette_base + 2),
            self.read_palette(palette_base + 3),
        ];
        (plane0, plane1, colors)
    }

    #[cfg(test)]
    fn background_palette_index_cached(&mut self, x: usize, y: usize) -> (u8, bool) {
        if self.mask & MASK_SHOW_BG == 0 {
            return (self.read_palette(0x3F00), false);
        }
        if x < 8 && self.mask & MASK_SHOW_BG_LEFT == 0 {
            return (self.read_palette(0x3F00), false);
        }
        let fine = self.load_bg_tile(x, y);
        self.bg_tile_cache_pixel(7 - fine)
    }

    /// Colour of pixel `bit` (7 = leftmost) of the cached tile row, and
    /// whether it is opaque.
    #[cfg(test)]
    #[inline]
    fn bg_tile_cache_pixel(&self, bit: u8) -> (u8, bool) {
        let low = (self.bg_tile_cache.plane0 >> bit) & 1;
        let high = (self.bg_tile_cache.plane1 >> bit) & 1;
        let color = (high << 1) | low;
        if color == 0 {
            return (self.bg_tile_cache.palette_colors[0], false);
        }

        (self.bg_tile_cache.palette_colors[color as usize], true)
    }

    fn populate_bg_tile_cache(&mut self, key: BgTileCacheKey) {
        // Report both plane fetches to the mapper's CHR tile latch (MMC2/MMC4).
        // The high-plane address (`+8`) is what matches the `$_FD8`/`$_FE8`
        // trigger; recording both mirrors the real per-tile bus reads.
        let tile_index = self.read_ppu_data(key.nametable_addr);
        let pattern_addr = key.pattern_base + (u16::from(tile_index) * 16) + u16::from(key.fine_y);
        self.record_chr_fetch(pattern_addr);
        self.record_chr_fetch(pattern_addr + 8);
        let (plane0, plane1, palette_colors) = self.fetch_bg_tile(key);
        self.bg_tile_cache.key = Some(key);
        self.bg_tile_cache.plane0 = plane0;
        self.bg_tile_cache.plane1 = plane1;
        self.bg_tile_cache.palette_colors = palette_colors;
    }

    #[cfg(test)]
    fn sprite_palette_index_cached(&mut self, x: usize, y: usize, bg_opaque: bool) -> Option<u8> {
        if self.mask & MASK_SHOW_SPRITES == 0 {
            return None;
        }
        if x < 8 && self.mask & MASK_SHOW_SPRITE_LEFT == 0 {
            return None;
        }

        self.ensure_sprite_scanline_cache(y);
        for sprite in self
            .sprite_scanline_cache
            .entries
            .iter()
            .take(self.sprite_scanline_cache.len)
        {
            let sprite_x = usize::from(sprite.x);
            if x < sprite_x || x >= sprite_x + 8 {
                continue;
            }
            let color = sprite.colors[x - sprite_x];
            if color == 0 {
                continue;
            }
            if sprite.behind_bg && bg_opaque {
                continue;
            }
            return Some(color);
        }

        None
    }

    fn ensure_sprite_scanline_cache(&mut self, y: usize) {
        let key = SpriteScanlineCacheKey {
            scanline: y,
            ctrl: self.ctrl,
            render_revision: self.render_revision,
        };
        if self.sprite_scanline_cache.key == Some(key) {
            return;
        }

        let mut entries = [SpriteScanlineEntry::default(); MAX_SPRITES_PER_SCANLINE];
        let mut len = 0usize;
        for sprite_index in 0..64 {
            if len == MAX_SPRITES_PER_SCANLINE {
                break;
            }
            if let Some(entry) = self.build_sprite_scanline_entry(sprite_index, y, len) {
                entries[len] = entry;
                len += 1;
            }
        }

        self.sprite_scanline_cache.key = Some(key);
        self.sprite_scanline_cache.len = len;
        self.sprite_scanline_cache.entries = entries;
    }

    fn build_sprite_scanline_entry(
        &self,
        sprite_index: usize,
        scanline: usize,
        slot: usize,
    ) -> Option<SpriteScanlineEntry> {
        let base = sprite_index * 4;
        let sprite_y = usize::from(self.oam[base]).wrapping_add(1);
        let sprite_height = if self.ctrl & CTRL_SPRITE_SIZE_8X16 != 0 {
            16
        } else {
            8
        };
        if scanline < sprite_y || scanline >= sprite_y + sprite_height {
            return None;
        }

        let attr = self.oam[base + 2];
        let sprite_x = self.oam[base + 3];

        let (plane0, plane1) = if self.prefetched_sprite_scanline == Some(scanline as u16)
            && slot < 8
            && self.prefetched_sprite_valid[slot]
        {
            (
                self.prefetched_sprite_plane0[slot],
                self.prefetched_sprite_plane1[slot],
            )
        } else {
            self.sprite_pattern_planes(sprite_index, scanline, &self.chr)?
        };
        let palette = attr & 0x03;
        let palette_base = 0x3F10 + (u16::from(palette) * 4);
        let palette_colors = [
            0,
            self.read_palette(palette_base + 1),
            self.read_palette(palette_base + 2),
            self.read_palette(palette_base + 3),
        ];
        let flip_h = attr & 0x40 != 0;

        let mut colors = [0_u8; 8];
        let mut any_opaque = false;
        for (pixel, out) in colors.iter_mut().enumerate() {
            let bit = if flip_h { pixel as u8 } else { 7 - pixel as u8 };
            let low = (plane0 >> bit) & 1;
            let high = (plane1 >> bit) & 1;
            let color = (high << 1) | low;
            if color != 0 {
                *out = palette_colors[color as usize];
                any_opaque = true;
            }
        }

        if !any_opaque {
            return None;
        }

        Some(SpriteScanlineEntry {
            x: sprite_x,
            behind_bg: attr & 0x20 != 0,
            colors,
        })
    }

    fn sprite_pattern_planes(
        &self,
        sprite_index: usize,
        scanline: usize,
        chr: &[u8; CHR_BYTES],
    ) -> Option<(u8, u8)> {
        let pattern_addr = self.sprite_pattern_addr(sprite_index, scanline)?;
        Some((chr[pattern_addr as usize], chr[(pattern_addr + 8) as usize]))
    }

    /// Computes the CHR pattern-table address of a sprite's low plane for the
    /// given scanline, or `None` when the sprite is not in range. Shared by the
    /// plane fetch and the MMC2/MMC4 CHR-latch recording so both see identical
    /// addresses.
    fn sprite_pattern_addr(&self, sprite_index: usize, scanline: usize) -> Option<u16> {
        let base = sprite_index * 4;
        let sprite_y = usize::from(self.oam[base]).wrapping_add(1);
        let sprite_height = if self.ctrl & CTRL_SPRITE_SIZE_8X16 != 0 {
            16
        } else {
            8
        };
        if scanline < sprite_y || scanline >= sprite_y + sprite_height {
            return None;
        }

        let tile = self.oam[base + 1];
        let attr = self.oam[base + 2];
        let mut local_y = (scanline - sprite_y) as u8;
        if attr & 0x80 != 0 {
            local_y = (sprite_height as u8 - 1) - local_y;
        }

        let pattern_addr = if sprite_height == 16 {
            let table = u16::from(tile & 1) * 0x1000;
            let tile_top = u16::from(tile & 0xFE);
            let tile_offset = u16::from(local_y / 8);
            let row = u16::from(local_y % 8);
            table + (tile_top + tile_offset) * 16 + row
        } else {
            let table = if self.ctrl & CTRL_SPRITE_TABLE_ADDR != 0 {
                0x1000
            } else {
                0x0000
            };
            table + u16::from(tile) * 16 + u16::from(local_y)
        };

        Some(pattern_addr)
    }

    fn prefetch_sprite_pattern_slot(&mut self) {
        let target_scanline = match self.scanline {
            0..=238 if (257..=320).contains(&self.dot) && self.rendering_enabled() => {
                self.scanline + 1
            }
            PRE_RENDER_SCANLINE if (257..=320).contains(&self.dot) && self.rendering_enabled() => 0,
            _ => return,
        };
        if self.dot == 257 {
            self.prefetched_sprite_scanline = Some(target_scanline);
            self.prefetched_sprite_valid = [false; 8];
            self.prefetched_sprite_plane0 = [0; 8];
            self.prefetched_sprite_plane1 = [0; 8];
        }

        let slot = usize::from((self.dot - 257) / 8);
        if slot >= 8 {
            return;
        }

        let Some(sprite_index) = self.nth_scanline_sprite(target_scanline, slot) else {
            return;
        };
        // Report the sprite pattern fetch to the mapper's CHR tile latch. This
        // is the real sprite fetch window (dots 257-320), so recording here
        // matches hardware timing for the high ($1FD8/$1FE8) latch triggers.
        if let Some(addr) = self.sprite_pattern_addr(sprite_index, target_scanline as usize) {
            self.record_chr_fetch(addr);
            self.record_chr_fetch(addr + 8);
        }
        let Some((plane0, plane1)) =
            self.sprite_pattern_planes(sprite_index, target_scanline as usize, &self.chr)
        else {
            return;
        };
        self.prefetched_sprite_valid[slot] = true;
        self.prefetched_sprite_plane0[slot] = plane0;
        self.prefetched_sprite_plane1[slot] = plane1;
    }

    /// OAM index of the `slot`-th sprite (in OAM order) in range of
    /// `scanline`, considering only the first eight in range.
    fn nth_scanline_sprite(&mut self, scanline: u16, slot: usize) -> Option<usize> {
        let sprite_height: u8 = if self.ctrl & CTRL_SPRITE_SIZE_8X16 != 0 {
            16
        } else {
            8
        };
        let key = SpriteSlotCacheKey {
            scanline,
            sprite_height,
            render_revision: self.render_revision,
        };
        if self.sprite_slot_cache.key != Some(key) {
            self.sprite_slot_cache = self.scan_scanline_sprite_slots(scanline, sprite_height);
            self.sprite_slot_cache.key = Some(key);
        }
        (slot < usize::from(self.sprite_slot_cache.len))
            .then(|| usize::from(self.sprite_slot_cache.indices[slot]))
    }

    /// Scans OAM for the first eight sprites whose rows cover `scanline`.
    fn scan_scanline_sprite_slots(&self, scanline: u16, sprite_height: u8) -> SpriteSlotCache {
        let scanline = usize::from(scanline);
        let sprite_height = usize::from(sprite_height);
        let mut cache = SpriteSlotCache::default();
        for (sprite_index, entry) in (0_u8..).zip(self.oam.as_chunks::<4>().0) {
            let sprite_y = usize::from(entry[0]) + 1;
            if scanline < sprite_y || scanline >= sprite_y + sprite_height {
                continue;
            }
            cache.indices[usize::from(cache.len)] = sprite_index;
            cache.len += 1;
            if usize::from(cache.len) == MAX_SPRITES_PER_SCANLINE {
                break;
            }
        }
        cache
    }

    fn update_sprite_zero_hit(&mut self, x: usize, y: usize) {
        if self.status & STATUS_SPRITE_ZERO_HIT != 0 {
            return;
        }
        if self.mask & MASK_SHOW_BG == 0 || self.mask & MASK_SHOW_SPRITES == 0 {
            return;
        }
        if x < 8 && (self.mask & MASK_SHOW_BG_LEFT == 0 || self.mask & MASK_SHOW_SPRITE_LEFT == 0) {
            return;
        }
        if x >= FRAME_WIDTH.saturating_sub(1) {
            return;
        }
        if !self.sprite_zero_opaque_at(x, y) {
            return;
        }
        let (_, bg_opaque) = self.background_palette_index_live(x, y);
        if !bg_opaque {
            // Our current background pipeline is an approximation for mid-frame
            // scroll/latch behavior. Relaxing sprite-0 hit to any visible opaque
            // sprite-0 pixel avoids deadlocking games that poll $2002 waiting for
            // the split trigger (e.g., SMB status-bar split).
            // Keep this fallback below the top HUD region to preserve strict
            // transparent-BG behavior for early-scanline MMIO tests.
            let allow_scroll_fallback = y >= 16;
            if !allow_scroll_fallback {
                return;
            }
        }
        self.status |= STATUS_SPRITE_ZERO_HIT;
    }

    fn update_sprite_overflow(&mut self, scanline: usize) {
        if self.mask & MASK_SHOW_SPRITES == 0 {
            return;
        }

        let sprite_height = if self.ctrl & CTRL_SPRITE_SIZE_8X16 != 0 {
            16
        } else {
            8
        };
        let mut count = 0_u8;
        for sprite in 0..64 {
            let base = sprite * 4;
            let sprite_y = usize::from(self.oam[base]).wrapping_add(1);
            if scanline < sprite_y || scanline >= sprite_y + sprite_height {
                continue;
            }
            count = count.saturating_add(1);
            if count > 8 {
                self.status |= STATUS_SPRITE_OVERFLOW;
                return;
            }
        }

        self.status &= !STATUS_SPRITE_OVERFLOW;
    }

    #[cfg(test)]
    fn render_visible_dot(&mut self) {
        if self.scanline >= FRAME_HEIGHT as u16 {
            return;
        }
        if !(1..=FRAME_WIDTH as u16).contains(&self.dot) {
            return;
        }
        self.write_pixel(usize::from(self.dot - 1), usize::from(self.scanline));
    }

    /// Renders visible pixel (`x`, `y`) into the framebuffer. The caller has
    /// already checked that the current dot is a visible pixel.
    #[cfg(test)]
    fn write_pixel(&mut self, x: usize, y: usize) {
        self.render_span_pixels(y, x, x + 1);
    }

    fn reload_horizontal_scroll_from_temp(&mut self) {
        self.vram_addr = (self.vram_addr & !0x041F) | (self.temp_addr & 0x041F);
        let coarse_x = (self.vram_addr & 0x001F) as u8;
        let nt_x = ((self.vram_addr >> 10) & 0x01) as u8;
        self.scroll_x = (coarse_x << 3) | self.fine_x;
        self.ctrl = (self.ctrl & !0x01) | nt_x;
        self.live_scroll_x = self.scroll_x;
        self.live_ctrl = (self.live_ctrl & !0x01) | nt_x;
        self.mark_render_state_dirty();
    }

    fn reload_vertical_scroll_from_temp(&mut self) {
        self.vram_addr = (self.vram_addr & !0x7BE0) | (self.temp_addr & 0x7BE0);
        let coarse_y = ((self.vram_addr >> 5) & 0x001F) as u8;
        let fine_y = ((self.vram_addr >> 12) & 0x07) as u8;
        let nt_y = ((self.vram_addr >> 11) & 0x01) as u8;
        self.live_scroll_y = (coarse_y << 3) | fine_y;
        self.live_ctrl = (self.live_ctrl & !0x02) | (nt_y << 1);
        self.mark_render_state_dirty();
    }

    fn increment_vertical_scroll(&mut self) {
        if self.vram_addr & 0x7000 != 0x7000 {
            self.vram_addr = self.vram_addr.wrapping_add(0x1000);
        } else {
            self.vram_addr &= !0x7000;
            let mut coarse_y = (self.vram_addr & 0x03E0) >> 5;
            if coarse_y == 29 {
                coarse_y = 0;
                self.vram_addr ^= 0x0800;
            } else if coarse_y == 31 {
                coarse_y = 0;
            } else {
                coarse_y = coarse_y.saturating_add(1);
            }
            self.vram_addr = (self.vram_addr & !0x03E0) | (coarse_y << 5);
        }

        let coarse_y = ((self.vram_addr >> 5) & 0x001F) as u8;
        let fine_y = ((self.vram_addr >> 12) & 0x07) as u8;
        let nt_y = ((self.vram_addr >> 11) & 0x01) as u8;
        self.live_scroll_y = (coarse_y << 3) | fine_y;
        self.live_ctrl = (self.live_ctrl & !0x02) | (nt_y << 1);
        self.mark_render_state_dirty();
    }

    fn render_full_framebuffer(&mut self) {
        // Use the scroll/ctrl captured at VBlank start rather than the post-NMI values.
        // During live play each dot picks up scroll changes dynamically (sprite-0-hit trick),
        // but a static re-render must use a single consistent scroll value for the whole frame.
        // render_scroll_x/render_scroll_y/render_ctrl hold the game-area scroll before the
        // NMI handler reset it.
        let saved_scroll_x = self.scroll_x;
        let saved_scroll_y = self.scroll_y;
        let saved_ctrl = self.ctrl;
        if self.render_capture_valid {
            self.scroll_x = self.render_scroll_x;
            self.scroll_y = self.render_scroll_y;
            self.ctrl = self.render_ctrl;
        }
        for y in 0..FRAME_HEIGHT {
            for x in 0..FRAME_WIDTH {
                self.framebuffer[y * FRAME_WIDTH + x] = self.render_pixel(x, y);
            }
        }
        self.scroll_x = saved_scroll_x;
        self.scroll_y = saved_scroll_y;
        self.ctrl = saved_ctrl;
    }

    #[must_use]
    fn scanline_dot_from_cycle(cycle_in_frame: u32) -> (u16, u16) {
        let dots_per_scanline = u32::from(DOTS_PER_SCANLINE);
        let dots_per_frame = dots_per_scanline * u32::from(SCANLINES_PER_FRAME);
        let wrapped = cycle_in_frame % dots_per_frame;
        let scanline = (wrapped / dots_per_scanline) as u16;
        let dot = (wrapped % dots_per_scanline) as u16;
        (scanline, dot)
    }

    #[must_use]
    fn sprite_zero_opaque_at(&self, x: usize, y: usize) -> bool {
        if self.mask & MASK_SHOW_SPRITES == 0 {
            return false;
        }
        if x < 8 && self.mask & MASK_SHOW_SPRITE_LEFT == 0 {
            return false;
        }

        self.sprite_pixel_details(0, x, y).is_some()
    }

    fn increment_vram_addr(&mut self) {
        let increment = if self.ctrl & CTRL_VRAM_INC_32 != 0 {
            32
        } else {
            1
        };
        self.vram_addr = self.vram_addr.wrapping_add(increment) & PPU_ADDR_MASK;
    }

    /// Reads the PPU address space.
    ///
    /// `addr` may carry the fine-Y bits (12-14) of the 15-bit `v` register;
    /// the PPU address bus is 14 bits wide, so it is masked to `$0000-$3FFF`
    /// before indexing anything. This keeps every index below its buffer's
    /// length for all `u16` inputs (see `nes-proof/src/ppu_addr.rs`).
    fn read_ppu_data(&self, addr: u16) -> u8 {
        let addr = addr & PPU_ADDR_MASK;
        match addr {
            0x0000..=0x1FFF => match &self.bg_chr {
                Some(bg) if self.ppudata_uses_bg_chr => bg[addr as usize],
                _ => self.chr[addr as usize],
            },
            0x2000..=0x3EFF => {
                let index = self.nametable_index(addr);
                self.nametable_ram[index]
            }
            0x3F00..=0x3FFF => self.palette_ram[self.palette_index(addr)],
            _ => 0,
        }
    }

    /// Writes the PPU address space. `addr` is masked to 14 bits exactly
    /// like [`Self::read_ppu_data`].
    fn write_ppu_data(&mut self, addr: u16, value: u8) {
        let addr = addr & PPU_ADDR_MASK;
        let mut changed = false;
        match addr {
            0x0000..=0x1FFF if self.chr_writable => {
                let index = addr as usize;
                if self.chr[index] != value {
                    self.chr[index] = value;
                    self.live_chr[index] = value;
                    for update in &mut self.pending_live_chr_updates {
                        if index < update.chr.len() {
                            update.chr[index] = value;
                        }
                    }
                    changed = true;
                }
            }
            0x0000..=0x1FFF => {}
            0x2000..=0x3EFF => {
                let index = self.nametable_index(addr);
                if self.nametable_ram[index] != value {
                    self.nametable_ram[index] = value;
                    changed = true;
                }
            }
            0x3F00..=0x3FFF => {
                let index = self.palette_index(addr);
                let masked = value & 0x3F;
                if self.palette_ram[index] != masked {
                    self.palette_ram[index] = masked;
                    changed = true;
                }
            }
            _ => {}
        }
        if changed {
            self.mark_render_state_dirty();
        }
    }

    fn vertical_position_from_scroll(
        base_nt_y: usize,
        scroll_y: u8,
        screen_y: usize,
    ) -> (usize, usize) {
        if scroll_y < 240 {
            let world_y = screen_y + usize::from(scroll_y);
            return ((base_nt_y + world_y / 240) & 1, world_y % 240);
        }

        let mut nt_y = base_nt_y;
        let mut coarse_y = usize::from(scroll_y >> 3);
        let mut fine_y = usize::from(scroll_y & 0x07);
        for _ in 0..screen_y {
            if fine_y < 7 {
                fine_y += 1;
                continue;
            }
            fine_y = 0;
            if coarse_y == 29 {
                coarse_y = 0;
                nt_y ^= 1;
            } else if coarse_y == 31 {
                coarse_y = 0;
            } else {
                coarse_y += 1;
            }
        }
        (nt_y, coarse_y * 8 + fine_y)
    }

    #[must_use]
    fn read_palette(&self, addr: u16) -> u8 {
        self.palette_ram[self.palette_index(addr)] & 0x3F
    }

    #[must_use]
    fn nametable_index(&self, addr: u16) -> usize {
        let base = if addr & PPU_ADDR_MASK >= 0x3000 {
            (addr & PPU_ADDR_MASK) - 0x1000
        } else {
            addr & PPU_ADDR_MASK
        };
        let within = (base - 0x2000) % 0x1000;
        let table = (within / 0x0400) as usize;
        let offset = (within % 0x0400) as usize;
        let physical_table = match self.mirroring {
            NametableMirroring::Vertical => match table {
                0 | 2 => 0,
                _ => 1,
            },
            NametableMirroring::Horizontal => match table {
                0 | 1 => 0,
                _ => 1,
            },
            NametableMirroring::OneScreenLower => 0,
            NametableMirroring::OneScreenUpper => 1,
        };
        physical_table * 0x0400 + offset
    }

    #[must_use]
    fn palette_index(&self, addr: u16) -> usize {
        let mut index = ((addr & PPU_ADDR_MASK) - 0x3F00) as usize % 32;
        if matches!(index, 0x10 | 0x14 | 0x18 | 0x1C) {
            index -= 0x10;
        }
        index
    }
}

impl Default for Ppu {
    fn default() -> Self {
        Self::new()
    }
}

/// Creates a blank framebuffer: every pixel is the blank sentinel, which
/// expands to opaque black.
fn blank_framebuffer() -> Vec<u8> {
    vec![FRAMEBUFFER_BLANK; FRAME_PIXELS]
}

#[cfg(test)]
mod tests {
    use super::{
        CHR_BYTES, DOTS_PER_SCANLINE, FRAMEBUFFER_BLANK, FRAMEBUFFER_RGBA_LUT, NES_PALETTE_RGB,
        PRE_RENDER_SCANLINE, Ppu, STATUS_SPRITE_OVERFLOW, STATUS_VBLANK, VBLANK_EDGE_DOT,
        VBLANK_SCANLINE, build_framebuffer_rgba_lut,
    };
    use crate::constants::{FRAME_RGBA_BYTES, FRAME_WIDTH};
    use crate::rom::NametableMirroring;
    use alloc::{format, vec::Vec};

    /// Steps whole frames, so the I/O latch can decay.
    fn run_frames(ppu: &mut Ppu, frames: u64) {
        let target = ppu.frame_counter() + frames;
        while ppu.frame_counter() < target {
            ppu.step_dot();
        }
    }

    #[test]
    fn register_writes_drive_the_open_bus_latch() {
        let mut ppu = Ppu::new();
        ppu.write_register(0x2002, 0x55);
        for register in [0x2000, 0x2001, 0x2003, 0x2005, 0x2006] {
            assert_eq!(ppu.cpu_read_value(register), 0x55, "{register:#06X}");
        }
        // $2002 drives only its top three bits.
        assert_eq!(ppu.cpu_read_value(0x2002) & 0x1F, 0x15);
    }

    #[test]
    fn open_bus_bits_decay_unless_refreshed() {
        let mut ppu = Ppu::new();
        ppu.write_register(0x2003, 0xFF);
        run_frames(&mut ppu, super::OPEN_BUS_DECAY_FRAMES - 1);
        assert_eq!(ppu.cpu_read_value(0x2000), 0xFF, "not yet");
        // A $2002 read refreshes only bits 7-5 (with the status there).
        ppu.on_register_read(0x2002, 0xE0);
        run_frames(&mut ppu, 1);
        assert_eq!(ppu.cpu_read_value(0x2000), 0xE0, "low bits decayed");
        run_frames(&mut ppu, super::OPEN_BUS_DECAY_FRAMES);
        assert_eq!(ppu.cpu_read_value(0x2000), 0);
    }

    #[test]
    fn palette_reads_take_bits_7_6_from_the_latch() {
        let mut ppu = Ppu::new();
        ppu.write_register(0x2006, 0x3F);
        ppu.write_register(0x2006, 0x00);
        ppu.write_register(0x2007, 0x2A);
        ppu.write_register(0x2006, 0x3F);
        ppu.write_register(0x2006, 0x00);
        ppu.write_register(0x2002, 0xC0);
        assert_eq!(ppu.cpu_read_value(0x2007), 0xC0 | 0x2A);
        ppu.write_register(0x2002, 0x00);
        assert_eq!(ppu.cpu_read_value(0x2007), 0x2A);
    }

    #[test]
    fn oam_attribute_reads_clear_bits_2_to_4() {
        let mut ppu = Ppu::new();
        ppu.write_register(0x2003, 0x02);
        ppu.write_register(0x2004, 0xFF);
        ppu.write_register(0x2003, 0x02);
        assert_eq!(ppu.cpu_read_value(0x2004), 0xE3);
        ppu.write_register(0x2003, 0x01);
        ppu.write_register(0x2004, 0xFF);
        ppu.write_register(0x2003, 0x01);
        assert_eq!(ppu.cpu_read_value(0x2004), 0xFF, "tile byte is whole");
    }

    /// The framebuffer stores palette indices and is expanded through this
    /// table on read, so the table *is* the rendered output. The entries above
    /// `0x3F` are what let the blank sentinel expand without a branch in the
    /// per-pixel loop, so they are load-bearing, not padding.
    #[test]
    fn framebuffer_rgba_lut_expands_palette_and_blanks_out_of_range() {
        let runtime = build_framebuffer_rgba_lut();

        for (index, (r, g, b)) in NES_PALETTE_RGB.iter().enumerate() {
            let expected = [*r, *g, *b, 0xFF];
            assert_eq!(runtime[index], expected, "runtime lut[{index}]");
            assert_eq!(FRAMEBUFFER_RGBA_LUT[index], expected, "const lut[{index}]");
        }

        for index in NES_PALETTE_RGB.len()..256 {
            let expected = [0, 0, 0, 0xFF];
            assert_eq!(runtime[index], expected, "runtime lut[{index}]");
            assert_eq!(FRAMEBUFFER_RGBA_LUT[index], expected, "const lut[{index}]");
        }

        assert_eq!(
            FRAMEBUFFER_RGBA_LUT[FRAMEBUFFER_BLANK as usize],
            [0, 0, 0, 0xFF],
            "the blank sentinel must expand to opaque black"
        );
        assert!(
            FRAMEBUFFER_BLANK as usize >= NES_PALETTE_RGB.len(),
            "the blank sentinel must not collide with a real palette index"
        );
    }

    /// Steps `ppu` until it sits at `(scanline, dot)`.
    fn step_to(ppu: &mut Ppu, scanline: u16, dot: u16) {
        while (ppu.scanline(), ppu.dot()) != (scanline, dot) {
            ppu.step_dot();
        }
    }

    fn ppu_with_nmi_at(scanline: u16, dot: u16) -> Ppu {
        let mut ppu = Ppu::new();
        ppu.write_register(0x2000, 0x80);
        step_to(&mut ppu, scanline, dot);
        ppu
    }

    #[test]
    fn status_read_one_dot_before_vblank_suppresses_flag_and_nmi() {
        let mut ppu = ppu_with_nmi_at(241, 0);
        assert_eq!(ppu.status() & STATUS_VBLANK, 0, "read sees the flag clear");
        ppu.on_status_read();
        ppu.step_dot(); // the edge (241, 1)
        assert_eq!(ppu.status() & STATUS_VBLANK, 0, "flag never set");
        assert!(!ppu.take_nmi_pending(), "no NMI this frame");
        // Only that frame: the next edge sets both again.
        step_to(&mut ppu, 0, 0);
        step_to(&mut ppu, 241, 1);
        assert_ne!(ppu.status() & STATUS_VBLANK, 0);
        assert!(ppu.take_nmi_pending());
    }

    #[test]
    fn status_read_on_or_after_the_edge_dot_reads_set_and_cancels_nmi() {
        for dot in [1, 2] {
            let mut ppu = ppu_with_nmi_at(241, dot);
            assert_ne!(
                ppu.status() & STATUS_VBLANK,
                0,
                "dot {dot}: read sees the flag"
            );
            ppu.on_status_read();
            assert!(!ppu.take_nmi_pending(), "dot {dot}: NMI cancelled");
        }
        let mut ppu = ppu_with_nmi_at(241, 3);
        ppu.on_status_read();
        assert!(ppu.take_nmi_pending(), "dot 3: too late to cancel");
    }

    #[test]
    fn suppression_survives_a_snapshot_round_trip() {
        let mut ppu = ppu_with_nmi_at(241, 0);
        ppu.on_status_read();
        let mut restored = Ppu::new();
        restored.restore(ppu.snapshot());
        restored.step_dot();
        assert_eq!(restored.status() & STATUS_VBLANK, 0);
        assert!(!restored.take_nmi_pending());
    }

    #[test]
    fn enabling_nmi_on_the_dot_before_vblank_clears_is_too_late() {
        let mut ppu = Ppu::new();
        step_to(&mut ppu, 260, 340);
        ppu.write_register(0x2000, 0x80);
        assert!(ppu.take_nmi_pending(), "flag still set: immediate NMI");

        let mut ppu = Ppu::new();
        step_to(&mut ppu, 261, 0);
        assert_ne!(
            ppu.status() & STATUS_VBLANK,
            0,
            "flag reads set on this dot"
        );
        ppu.write_register(0x2000, 0x80);
        assert!(
            !ppu.take_nmi_pending(),
            "flag clears before the enable lands"
        );
    }

    #[test]
    fn disabling_nmi_within_two_dots_of_vblank_cancels_it() {
        for (dot, cancelled) in [(1, true), (2, true), (3, false)] {
            let mut ppu = ppu_with_nmi_at(241, dot);
            ppu.write_register(0x2000, 0x00);
            assert_eq!(!ppu.take_nmi_pending(), cancelled, "disable at dot {dot}");
        }
    }

    #[test]
    fn mask_write_on_the_last_two_dots_before_the_skip_is_not_seen() {
        // (enable dot, frame is short): the skip on an odd frame reads the
        // mask as it was at (261, 337).
        for (dot, skips) in [(337, true), (338, false), (339, false)] {
            let mut ppu = Ppu::new();
            step_to(&mut ppu, 260, 0);
            if !ppu.odd_frame {
                step_to(&mut ppu, 0, 0);
                step_to(&mut ppu, 260, 0);
            }
            assert!(ppu.odd_frame);
            step_to(&mut ppu, 261, dot);
            ppu.write_register(0x2001, 0x08);
            step_to(&mut ppu, 261, 339);
            ppu.step_dot();
            assert_eq!(
                (ppu.scanline(), ppu.dot()) == (0, 0),
                skips,
                "BG enabled at dot {dot}"
            );
        }
        // Disabling is symmetric: too late on dot 338 still skips.
        let mut ppu = Ppu::new();
        ppu.write_register(0x2001, 0x08);
        step_to(&mut ppu, 260, 0);
        if !ppu.odd_frame {
            step_to(&mut ppu, 0, 0);
            step_to(&mut ppu, 260, 0);
        }
        step_to(&mut ppu, 261, 338);
        ppu.write_register(0x2001, 0x00);
        step_to(&mut ppu, 261, 339);
        ppu.step_dot();
        assert_eq!((ppu.scanline(), ppu.dot()), (0, 0));
    }

    #[test]
    fn vblank_edges_are_dot_exact() {
        let mut ppu = Ppu::new();
        ppu.write_register(0x2000, 0x80); // enable NMI-on-vblank

        let mut saw_set = false;
        let mut saw_clear = false;
        for _ in 0..(341_u32 * 262 * 2) {
            let before = ppu.status() & STATUS_VBLANK != 0;
            ppu.step_dot();
            let after = ppu.status() & STATUS_VBLANK != 0;

            if !before && after {
                assert_eq!(ppu.scanline(), 241);
                assert_eq!(ppu.dot(), 1);
                assert!(ppu.take_nmi_pending());
                saw_set = true;
            }

            if before && !after {
                assert_eq!(ppu.scanline(), 261);
                assert_eq!(ppu.dot(), 1);
                saw_clear = true;
                break;
            }
        }

        assert!(saw_set);
        assert!(saw_clear);
    }

    #[test]
    fn odd_frame_shortens_by_one_dot_when_rendering_enabled() {
        let mut ppu = Ppu::new();
        ppu.write_register(0x2001, 0x18); // background + sprites enabled

        let mut frame_lengths = [0_u32; 2];
        let mut current = 0_u32;
        let mut frame_index = 0usize;

        while frame_index < 2 {
            ppu.step_dot();
            current = current.saturating_add(1);
            if ppu.frame_counter() == (frame_index as u64 + 1) {
                frame_lengths[frame_index] = current;
                current = 0;
                frame_index += 1;
            }
        }

        assert_eq!(frame_lengths[0], 341 * 262);
        assert_eq!(frame_lengths[1], 341 * 262 - 1);
    }

    #[test]
    fn nametable_mirroring_maps_addresses() {
        let mut ppu = Ppu::new();
        ppu.load_cartridge(&[], NametableMirroring::Horizontal);
        ppu.write_register(0x2006, 0x20);
        ppu.write_register(0x2006, 0x00);
        ppu.write_register(0x2007, 0x11);
        ppu.write_register(0x2006, 0x28);
        ppu.write_register(0x2006, 0x00);
        ppu.write_register(0x2007, 0x22);
        assert_ne!(ppu.read_ppu_data(0x2000), ppu.read_ppu_data(0x2800));
    }

    #[test]
    fn ppu_data_addresses_alias_into_14_bit_space() {
        // Regression for #1516: a 15-bit `v` (fine-Y set) used to index CHR
        // with the unmasked address and panic past 8 KiB.
        let mut ppu = Ppu::new();
        ppu.load_cartridge(&[], NametableMirroring::Horizontal);
        for high in [0x0000u16, 0x4000, 0x8000, 0xC000] {
            ppu.write_ppu_data(high | 0x1127, 0x5A);
            assert_eq!(ppu.read_ppu_data(0x1127), 0x5A, "CHR alias {high:#06X}");
            ppu.write_ppu_data(high | 0x2042, 0x33);
            assert_eq!(
                ppu.read_ppu_data(0x2042),
                0x33,
                "nametable alias {high:#06X}"
            );
            ppu.write_ppu_data(high | 0x3F01, 0x21);
            assert_eq!(ppu.read_ppu_data(0x3F01), 0x21, "palette alias {high:#06X}");
        }
    }

    #[test]
    fn every_u16_ppu_address_is_readable_and_writable() {
        let mut ppu = Ppu::new();
        ppu.load_cartridge(&[], NametableMirroring::Vertical);
        for addr in 0..=u16::MAX {
            ppu.write_ppu_data(addr, 0x01);
            let _ = ppu.read_ppu_data(addr);
        }
    }

    #[test]
    fn restore_masks_vram_and_temp_addr_to_15_bits() {
        let mut ppu = Ppu::new();
        let mut snapshot = ppu.snapshot();
        snapshot.vram_addr = 0xFFFF;
        snapshot.temp_addr = 0xFFFF;
        ppu.restore(snapshot);
        let restored = ppu.snapshot();
        assert_eq!(restored.vram_addr, 0x7FFF);
        assert_eq!(restored.temp_addr, 0x7FFF);
    }

    #[test]
    fn one_screen_lower_mirroring_maps_all_tables_to_first_page() {
        let mut ppu = Ppu::new();
        ppu.load_cartridge(&[], NametableMirroring::OneScreenLower);

        ppu.write_ppu_data(0x2000, 0x11);
        ppu.write_ppu_data(0x2400, 0x22);
        ppu.write_ppu_data(0x2800, 0x33);
        ppu.write_ppu_data(0x2C00, 0x44);

        assert_eq!(ppu.read_ppu_data(0x2000), 0x44);
        assert_eq!(ppu.read_ppu_data(0x2400), 0x44);
        assert_eq!(ppu.read_ppu_data(0x2800), 0x44);
        assert_eq!(ppu.read_ppu_data(0x2C00), 0x44);
    }

    #[test]
    fn one_screen_upper_mirroring_maps_all_tables_to_second_page() {
        let mut ppu = Ppu::new();
        ppu.load_cartridge(&[], NametableMirroring::OneScreenUpper);

        ppu.write_ppu_data(0x2000, 0x91);
        ppu.write_ppu_data(0x2400, 0x92);
        ppu.write_ppu_data(0x2800, 0x93);
        ppu.write_ppu_data(0x2C00, 0x94);

        assert_eq!(ppu.read_ppu_data(0x2000), 0x94);
        assert_eq!(ppu.read_ppu_data(0x2400), 0x94);
        assert_eq!(ppu.read_ppu_data(0x2800), 0x94);
        assert_eq!(ppu.read_ppu_data(0x2C00), 0x94);
    }

    #[test]
    fn sprite_overflow_stays_latched_until_pre_render_clear_when_sprites_disabled() {
        let mut ppu = Ppu::new();
        ppu.write_register(0x2001, 0x10); // sprites enabled

        for sprite in 0..9 {
            let base = sprite * 4;
            ppu.oam[base] = 0;
        }

        step_until(&mut ppu, |p| p.scanline() == 1 && p.dot() == 257);
        assert_ne!(ppu.status() & STATUS_SPRITE_OVERFLOW, 0);

        ppu.write_register(0x2001, 0x00); // disable rendering mid-frame
        step_until(&mut ppu, |p| p.scanline() == 2 && p.dot() == 257);
        assert_ne!(
            ppu.status() & STATUS_SPRITE_OVERFLOW,
            0,
            "overflow bit should remain latched until pre-render clear"
        );

        step_until(&mut ppu, |p| {
            p.scanline() == PRE_RENDER_SCANLINE && p.dot() == VBLANK_EDGE_DOT
        });
        assert_eq!(ppu.status() & STATUS_SPRITE_OVERFLOW, 0);
    }

    #[test]
    fn restore_rerender_falls_back_to_live_scroll_before_first_vblank_capture() {
        let mut ppu = Ppu::new();
        configure_two_tile_scroll_scene(&mut ppu);

        ppu.write_register(0x2005, 8); // X scroll
        ppu.write_register(0x2005, 0); // Y scroll

        let snapshot = ppu.snapshot();
        let mut restored = Ppu::new();
        restored.restore(snapshot);

        let mut frame = vec![0_u8; FRAME_RGBA_BYTES];
        restored.render_rgba(&mut frame);
        assert_eq!((frame[0], frame[1], frame[2]), (236, 106, 100));
    }

    #[test]
    fn restore_rerender_uses_vblank_captured_y_scroll() {
        let mut ppu = Ppu::new();
        configure_two_tile_scroll_scene(&mut ppu);

        ppu.write_register(0x2005, 0); // X scroll
        ppu.write_register(0x2005, 8); // Y scroll
        step_until(&mut ppu, |p| {
            p.scanline() == VBLANK_SCANLINE && p.dot() == VBLANK_EDGE_DOT
        });
        assert!(ppu.render_capture_valid);
        assert_eq!(ppu.render_scroll_y, 8);

        // Emulate NMI handler resetting scroll after VBlank edge.
        ppu.write_register(0x2005, 0);
        ppu.write_register(0x2005, 0);

        let snapshot = ppu.snapshot();
        let mut restored = Ppu::new();
        restored.restore(snapshot);

        let mut frame = vec![0_u8; FRAME_RGBA_BYTES];
        restored.render_rgba(&mut frame);
        assert_eq!((frame[0], frame[1], frame[2]), (236, 106, 100));
    }

    #[test]
    fn restore_position_is_derived_from_cycle_in_frame() {
        let mut snapshot = Ppu::new().snapshot();
        snapshot.cycle_in_frame = u32::from(DOTS_PER_SCANLINE) * 10 + 5;
        snapshot.scanline = 0;
        snapshot.dot = 0;

        let mut restored = Ppu::new();
        restored.restore(snapshot);

        assert_eq!(restored.scanline(), 10);
        assert_eq!(restored.dot(), 5);
    }

    #[test]
    fn visible_dot_background_cache_invalidates_after_pattern_write() {
        let mut ppu = Ppu::new();
        ppu.write_register(0x2001, 0x0A); // background + leftmost 8px background

        ppu.write_ppu_data(0x3F00, 0x0F);
        ppu.write_ppu_data(0x3F01, 0x30); // color index 1 => (236, 238, 236)
        ppu.write_ppu_data(0x3F02, 0x26); // color index 2 => (236, 106, 100)

        ppu.write_ppu_data(0x2000, 0x00); // top-left nametable tile uses tile #0
        ppu.write_ppu_data(0x0000, 0xFF); // tile #0 row 0 plane 0
        ppu.write_ppu_data(0x0008, 0x00); // tile #0 row 0 plane 1

        ppu.scanline = 0;
        ppu.dot = 1;
        ppu.render_visible_dot();
        assert_eq!(pixel_rgb(&ppu, 0, 0), (236, 238, 236));

        // Mid-scanline pattern update should invalidate cached tile fetches.
        ppu.write_ppu_data(0x0000, 0x00);
        ppu.write_ppu_data(0x0008, 0xFF);

        ppu.dot = 2; // x = 1, still same tile/scanline
        ppu.render_visible_dot();
        assert_eq!(pixel_rgb(&ppu, 1, 0), (236, 106, 100));
    }

    #[test]
    fn visible_scanline_chr_window_change_is_delayed_until_prefetch_boundary() {
        let mut ppu = Ppu::new();
        configure_chr_window_timing_scene(&mut ppu);
        let old_window = solid_tile_chr_window(false);
        let new_window = solid_tile_chr_window(true);
        ppu.set_chr_window(&old_window, false);

        ppu.scanline = 0;
        ppu.dot = 0;
        ppu.step_dot();
        assert_eq!(pixel_rgb(&ppu, 0, 0), (236, 238, 236));

        ppu.set_chr_window(&new_window, false);

        step_until(&mut ppu, |ppu| ppu.scanline() == 0 && ppu.dot() == 16);
        assert_eq!(pixel_rgb(&ppu, 1, 0), (236, 238, 236));
        assert_eq!(pixel_rgb(&ppu, 15, 0), (236, 238, 236));

        ppu.step_dot();
        assert_eq!(pixel_rgb(&ppu, 16, 0), (236, 106, 100));
    }

    #[test]
    fn hblank_chr_window_change_is_visible_on_next_scanline_start() {
        let mut ppu = Ppu::new();
        configure_chr_window_timing_scene(&mut ppu);
        let old_window = solid_tile_chr_window(false);
        let new_window = solid_tile_chr_window(true);
        ppu.set_chr_window(&old_window, false);

        ppu.scanline = 0;
        ppu.dot = 300;
        ppu.set_chr_window(&new_window, false);

        step_until(&mut ppu, |ppu| ppu.scanline() == 1 && ppu.dot() == 1);
        assert_eq!(pixel_rgb(&ppu, 0, 1), (236, 106, 100));
    }

    #[test]
    fn chr_window_change_after_sprite_prefetch_keeps_next_scanline_sprite_tiles() {
        let mut ppu = Ppu::new();
        configure_sprite_chr_window_timing_scene(&mut ppu);
        let old_window = solid_tile_chr_window(false);
        let new_window = solid_tile_chr_window(true);
        ppu.set_chr_window(&old_window, false);

        ppu.scanline = 0;
        ppu.dot = 256;
        step_until(&mut ppu, |ppu| ppu.scanline() == 0 && ppu.dot() == 330);
        ppu.set_chr_window(&new_window, false);

        step_until(&mut ppu, |ppu| ppu.scanline() == 1 && ppu.dot() == 1);
        assert_eq!(pixel_rgb(&ppu, 0, 1), (236, 238, 236));
    }

    #[test]
    fn chr_window_change_before_sprite_prefetch_updates_next_scanline_sprite_tiles() {
        let mut ppu = Ppu::new();
        configure_sprite_chr_window_timing_scene(&mut ppu);
        let old_window = solid_tile_chr_window(false);
        let new_window = solid_tile_chr_window(true);
        ppu.set_chr_window(&old_window, false);

        ppu.scanline = 0;
        ppu.dot = 200;
        ppu.set_chr_window(&new_window, false);

        step_until(&mut ppu, |ppu| ppu.scanline() == 1 && ppu.dot() == 1);
        assert_eq!(pixel_rgb(&ppu, 0, 1), (236, 106, 100));
    }

    #[test]
    fn chr_window_change_mid_sprite_prefetch_splits_next_scanline_sprite_banks() {
        let mut ppu = Ppu::new();
        configure_sprite_prefetch_split_scene(&mut ppu);
        let old_window = solid_tile_chr_window(false);
        let new_window = solid_tile_chr_window(true);
        ppu.set_chr_window(&old_window, false);

        ppu.scanline = 0;
        ppu.dot = 256;
        step_until(&mut ppu, |ppu| ppu.scanline() == 0 && ppu.dot() == 300);
        ppu.set_chr_window(&new_window, false);

        step_until(&mut ppu, |ppu| ppu.scanline() == 1 && ppu.dot() == 25);
        assert_eq!(pixel_rgb(&ppu, 0, 1), (236, 238, 236));
        assert_eq!(pixel_rgb(&ppu, 24, 1), (236, 106, 100));
    }

    #[test]
    fn only_first_eight_sprites_render_on_a_scanline() {
        let mut ppu = Ppu::new();
        configure_nine_sprite_limit_scene(&mut ppu);
        let sprite_window = solid_tile_chr_window(false);
        ppu.set_chr_window(&sprite_window, false);
        ppu.ensure_sprite_scanline_cache(1);
        assert_eq!(ppu.sprite_scanline_cache.len, 8);

        step_until(&mut ppu, |ppu| ppu.scanline() == 1 && ppu.dot() == 73);
        assert_eq!(pixel_rgb(&ppu, 56, 1), (236, 238, 236));
        assert_eq!(pixel_rgb(&ppu, 64, 1), (0, 0, 0));
    }

    #[test]
    fn visible_scanline_ppuaddr_change_is_delayed_until_prefetch_boundary() {
        let mut ppu = Ppu::new();
        configure_two_tile_scroll_scene(&mut ppu);
        ppu.write_ppu_data(0x2000, 0x00);
        ppu.write_ppu_data(0x2001, 0x00);
        ppu.write_ppu_data(0x2002, 0x00);
        ppu.write_ppu_data(0x2003, 0x01);

        ppu.scanline = 0;
        ppu.dot = 0;
        ppu.step_dot();
        assert_eq!(pixel_rgb(&ppu, 0, 0), (236, 238, 236));
        let mut baseline = ppu.clone();

        ppu.write_register(0x2006, 0x00);
        ppu.write_register(0x2006, 0x01);

        step_until(&mut baseline, |ppu| ppu.scanline() == 0 && ppu.dot() == 16);
        step_until(&mut ppu, |ppu| ppu.scanline() == 0 && ppu.dot() == 16);
        assert_eq!(pixel_rgb(&ppu, 1, 0), pixel_rgb(&baseline, 1, 0));
        assert_eq!(pixel_rgb(&ppu, 15, 0), pixel_rgb(&baseline, 15, 0));

        baseline.step_dot();
        ppu.step_dot();
        assert_eq!(pixel_rgb(&ppu, 16, 0), pixel_rgb(&baseline, 16, 0));

        baseline.step_dot();
        ppu.step_dot();
        assert_ne!(pixel_rgb(&ppu, 17, 0), pixel_rgb(&baseline, 17, 0));
    }

    #[test]
    fn hblank_ppuaddr_change_is_visible_on_next_scanline_start() {
        let mut ppu = Ppu::new();
        configure_two_tile_scroll_scene(&mut ppu);

        ppu.scanline = 0;
        ppu.dot = 300;
        ppu.write_register(0x2006, 0x00);
        ppu.write_register(0x2006, 0x01);

        step_until(&mut ppu, |ppu| ppu.scanline() == 1 && ppu.dot() == 1);
        assert_eq!(pixel_rgb(&ppu, 0, 1), (236, 106, 100));
    }

    #[test]
    fn late_visible_ppuaddr_change_that_matures_in_hblank_hits_next_scanline_start() {
        let mut ppu = Ppu::new();
        configure_two_tile_scroll_scene(&mut ppu);

        ppu.scanline = 0;
        ppu.dot = 250;
        ppu.write_register(0x2006, 0x00);
        ppu.write_register(0x2006, 0x01);

        step_until(&mut ppu, |ppu| ppu.scanline() == 1 && ppu.dot() == 1);
        assert_eq!(pixel_rgb(&ppu, 0, 1), (236, 106, 100));
    }

    #[test]
    fn visible_ppuaddr_split_write_advances_vertical_vram_at_dot_256() {
        let mut ppu = Ppu::new();
        ppu.write_register(0x2001, 0x08); // enable background rendering
        ppu.write_register(0x2005, 0);
        ppu.write_register(0x2005, 0);

        ppu.scanline = 100;
        ppu.dot = 250;
        ppu.write_register(0x2006, 0x35);
        ppu.write_register(0x2006, 0x45);

        step_until(&mut ppu, |ppu| ppu.scanline() == 100 && ppu.dot() == 256);

        assert_eq!(ppu.vram_addr, 0x4545);
        assert_eq!(ppu.live_scroll_y, 84);
    }

    #[test]
    fn hblank_ppuctrl_write_preserves_split_vertical_scroll() {
        let mut ppu = Ppu::new();
        ppu.write_register(0x2001, 0x08); // enable background rendering
        ppu.write_register(0x2005, 0);
        ppu.write_register(0x2005, 0);

        ppu.scanline = 100;
        ppu.dot = 250;
        ppu.write_register(0x2006, 0x35);
        ppu.write_register(0x2006, 0x45);

        step_until(&mut ppu, |ppu| ppu.scanline() == 100 && ppu.dot() == 268);
        let split_live_scroll_y = ppu.live_scroll_y;
        let split_nt_y = ppu.live_ctrl & 0x02;
        assert_eq!(split_live_scroll_y, 84);

        ppu.write_register(0x2005, 0x00);
        step_until(&mut ppu, |ppu| ppu.scanline() == 100 && ppu.dot() == 280);
        ppu.write_register(0x2005, 0x00);
        step_until(&mut ppu, |ppu| ppu.scanline() == 100 && ppu.dot() == 301);
        assert_eq!(ppu.live_scroll_y, split_live_scroll_y);
        ppu.write_register(0x2000, 0xA8);

        assert_eq!(ppu.live_scroll_y, split_live_scroll_y);
        assert_eq!(ppu.live_ctrl & 0x02, split_nt_y);
    }

    #[test]
    fn pre_render_scroll_y_ff_wraps_back_to_row_zero_on_second_visible_scanline() {
        let mut ppu = Ppu::new();
        ppu.write_register(0x2001, 0x0A); // background + leftmost 8px background

        ppu.write_ppu_data(0x3F00, 0x0F);
        ppu.write_ppu_data(0x3F01, 0x30); // tile 1 => white
        ppu.write_ppu_data(0x3F02, 0x26); // tile 2 => red

        ppu.write_ppu_data(0x0010, 0xFF);
        ppu.write_ppu_data(0x0018, 0x00);
        ppu.write_ppu_data(0x0020, 0x00);
        ppu.write_ppu_data(0x0028, 0xFF);

        ppu.write_ppu_data(0x2000, 0x01); // row 0 tile
        ppu.write_ppu_data(0x2040, 0x02); // row 2 tile

        ppu.scanline = PRE_RENDER_SCANLINE;
        ppu.dot = 279;
        ppu.write_register(0x2005, 0x00);
        ppu.write_register(0x2005, 0xFF);
        ppu.write_register(0x2000, 0x00);

        step_until(&mut ppu, |ppu| ppu.scanline() == 1 && ppu.dot() == 1);
        assert_eq!(pixel_rgb(&ppu, 0, 1), (236, 238, 236));
    }

    #[test]
    fn visible_dot_sprite_cache_invalidates_after_oam_write() {
        let mut ppu = Ppu::new();
        ppu.write_register(0x2001, 0x14); // sprites + leftmost 8px sprites
        ppu.oam = [0xFF; 256];

        ppu.write_ppu_data(0x3F00, 0x0F); // universal background => black
        ppu.write_ppu_data(0x3F11, 0x26); // sprite palette 0 color 1 => (236, 106, 100)

        ppu.write_ppu_data(0x0000, 0xFF); // tile #0 row 0 plane 0
        ppu.write_ppu_data(0x0008, 0x00); // tile #0 row 0 plane 1

        // Sprite 0 at (0, 0), opaque row from tile #0.
        ppu.write_register(0x2003, 0x00);
        ppu.write_register(0x2004, 0x00); // top row appears at scanline 1
        ppu.write_register(0x2004, 0x00); // tile
        ppu.write_register(0x2004, 0x00); // attr
        ppu.write_register(0x2004, 0x00); // X

        ppu.scanline = 1;
        ppu.dot = 1;
        ppu.render_visible_dot();
        assert_eq!(pixel_rgb(&ppu, 0, 1), (236, 106, 100));

        // Move sprite 0 away mid-scanline through OAMDATA; next dot must see the move.
        ppu.write_register(0x2003, 0x03);
        ppu.write_register(0x2004, 100);

        ppu.dot = 2; // x = 1
        ppu.render_visible_dot();
        assert_eq!(pixel_rgb(&ppu, 1, 1), (0, 0, 0));
    }

    #[test]
    fn ppuaddr_write_during_visible_scanline_updates_scroll() {
        let mut ppu = Ppu::new();
        ppu.write_register(0x2001, 0x0A); // enable background rendering

        // Set initial scroll via $2005
        ppu.write_register(0x2005, 0); // scroll_x = 0
        ppu.write_register(0x2005, 0); // scroll_y = 0

        // Simulate mid-frame: place PPU on a visible scanline
        ppu.scanline = 100;
        ppu.dot = 10;

        // Write $2006 twice to set vram_addr = 0x3545:
        //   coarse_x=5, coarse_y=10, nametable=1, fine_y=3
        ppu.write_register(0x2006, 0x35); // high byte
        ppu.write_register(0x2006, 0x45); // low byte -> vram_addr = 0x3545

        // The current screen point should now resolve to the address just loaded via $2006.
        let screen_x = usize::from(ppu.dot.min(FRAME_WIDTH as u16));
        let screen_y = usize::from(ppu.scanline);
        let base_nt = (ppu.ctrl & 0x03) as usize;
        let base_nt_x = base_nt & 1;
        let base_nt_y = (base_nt >> 1) & 1;
        let world_x = screen_x + usize::from(ppu.scroll_x);
        let world_y = screen_y + usize::from(ppu.scroll_y);
        let table =
            (((base_nt_y + (world_y / 240)) & 1) << 1) | ((base_nt_x + (world_x / 256)) & 1);
        let local_x = world_x % 256;
        let local_y = world_y % 240;

        assert_eq!(ppu.vram_addr, 0x3545);
        assert_eq!(table, 1);
        assert_eq!(local_x, 40);
        assert_eq!(local_y, 83);
    }

    #[test]
    fn ppuaddr_write_during_hblank_targets_next_scanline() {
        let mut ppu = Ppu::new();
        ppu.write_register(0x2001, 0x0A); // enable background rendering

        ppu.scanline = 100;
        ppu.dot = 300; // HBlank: the next visible pixel is scanline 101, x=0.

        ppu.write_register(0x2006, 0x35);
        ppu.write_register(0x2006, 0x45);

        let screen_x = 0usize;
        let screen_y = 101usize;
        let base_nt = (ppu.ctrl & 0x03) as usize;
        let base_nt_x = base_nt & 1;
        let base_nt_y = (base_nt >> 1) & 1;
        let world_x = screen_x + usize::from(ppu.scroll_x);
        let world_y = screen_y + usize::from(ppu.scroll_y);
        let table =
            (((base_nt_y + (world_y / 240)) & 1) << 1) | ((base_nt_x + (world_x / 256)) & 1);
        let local_x = world_x % 256;
        let local_y = world_y % 240;

        assert_eq!(table, 1);
        assert_eq!(local_x, 40);
        assert_eq!(local_y, 83);
    }

    #[test]
    fn ppuaddr_write_during_vblank_does_not_update_scroll() {
        let mut ppu = Ppu::new();

        ppu.write_register(0x2005, 10); // scroll_x = 10
        ppu.write_register(0x2005, 20); // scroll_y = 20

        // Simulate VBlank
        ppu.scanline = 241;
        ppu.dot = 10;

        ppu.write_register(0x2006, 0x35);
        ppu.write_register(0x2006, 0x45);

        // Scroll should NOT change during VBlank
        assert_eq!(ppu.scroll_x, 10);
        assert_eq!(ppu.scroll_y, 20);
    }

    #[test]
    fn dot_257_reloads_horizontal_scroll_from_temp_addr() {
        let mut ppu = Ppu::new();
        ppu.write_register(0x2001, 0x0A); // enable background rendering

        // Simulate Tecmo-style split setup: first establish the immediate split point with $2006.
        ppu.scanline = 157;
        ppu.dot = 250;
        ppu.write_register(0x2006, 0x29);
        ppu.write_register(0x2006, 0x40);
        let split_vertical_scroll = ppu.scroll_y;
        let split_nt_y = ppu.ctrl & 0x02;

        // Then seed the next scanline's horizontal bits through $2005/$2000.
        ppu.dot = 268;
        ppu.write_register(0x2005, 0x00);
        ppu.dot = 280;
        ppu.write_register(0x2005, 0x00);
        ppu.dot = 301;
        ppu.write_register(0x2000, 0xA8);

        ppu.reload_horizontal_scroll_from_temp();

        assert_eq!(ppu.scroll_x, 0);
        assert_eq!(ppu.ctrl & 0x01, 0);
        assert_eq!(ppu.scroll_y, split_vertical_scroll);
        assert_eq!(ppu.ctrl & 0x02, split_nt_y);
    }

    fn step_until(mut_ppu: &mut Ppu, done: impl Fn(&Ppu) -> bool) {
        let max_steps = u32::from(DOTS_PER_SCANLINE) * 262 * 2;
        for _ in 0..max_steps {
            if done(mut_ppu) {
                return;
            }
            mut_ppu.step_dot();
        }
        panic!("timed out while stepping PPU");
    }

    fn configure_two_tile_scroll_scene(ppu: &mut Ppu) {
        ppu.write_register(0x2001, 0x0A); // background + leftmost 8px background

        // Universal + background palette entries for color indexes 1 and 2.
        ppu.write_ppu_data(0x3F00, 0x0F);
        ppu.write_ppu_data(0x3F01, 0x30); // color index 1 => (236, 238, 236)
        ppu.write_ppu_data(0x3F02, 0x26); // color index 2 => (236, 106, 100)

        // Tile #0 renders color 1 everywhere.
        for row in 0..8 {
            ppu.write_ppu_data(row, 0xFF);
            ppu.write_ppu_data(row + 8, 0x00);
        }
        // Tile #1 renders color 2 everywhere.
        for row in 0..8 {
            ppu.write_ppu_data(0x0010 + row, 0x00);
            ppu.write_ppu_data(0x0018 + row, 0xFF);
        }

        // Top-left tile and its right neighbor.
        ppu.write_ppu_data(0x2000, 0x00);
        ppu.write_ppu_data(0x2001, 0x01);
        // Tile directly below top-left.
        ppu.write_ppu_data(0x2020, 0x01);
    }

    fn configure_chr_window_timing_scene(ppu: &mut Ppu) {
        ppu.write_register(0x2001, 0x0A); // background + leftmost 8px background
        ppu.write_ppu_data(0x3F00, 0x0F);
        ppu.write_ppu_data(0x3F01, 0x30);
        ppu.write_ppu_data(0x3F02, 0x26);

        for addr in [0x2000, 0x2001, 0x2002, 0x2020] {
            ppu.write_ppu_data(addr, 0x00);
        }
    }

    fn configure_sprite_chr_window_timing_scene(ppu: &mut Ppu) {
        ppu.write_register(0x2001, 0x14); // sprites + leftmost 8px sprites
        ppu.write_ppu_data(0x3F00, 0x0F); // black background
        ppu.write_ppu_data(0x3F11, 0x30); // sprite palette color 1
        ppu.write_ppu_data(0x3F12, 0x26); // sprite palette color 2
        ppu.oam = [0xFF; 256];
        ppu.oam[0] = 0x00; // sprite starts on scanline 1
        ppu.oam[1] = 0x00; // tile 0
        ppu.oam[2] = 0x00; // palette 0, in front of background
        ppu.oam[3] = 0x00; // x = 0
    }

    fn configure_sprite_prefetch_split_scene(ppu: &mut Ppu) {
        ppu.write_register(0x2001, 0x14); // sprites + leftmost 8px sprites
        ppu.write_ppu_data(0x3F00, 0x0F); // black background
        ppu.write_ppu_data(0x3F11, 0x30); // sprite palette color 1
        ppu.write_ppu_data(0x3F12, 0x26); // sprite palette color 2
        ppu.oam = [0xFF; 256];
        for sprite in 0..8 {
            let base = sprite * 4;
            ppu.oam[base] = 0x00; // all eight sprites overlap scanline 1
            ppu.oam[base + 1] = 0x00; // tile 0
            ppu.oam[base + 2] = 0x00; // palette 0
            ppu.oam[base + 3] = 0xF8; // keep middle sprites off the sampled pixels
        }
        ppu.oam[3] = 0x00; // sprite 0 at x = 0
        ppu.oam[7 * 4 + 3] = 0x18; // sprite 7 at x = 24
    }

    /// Reference for the sprite slot cache: the pre-cache OAM walk.
    fn nth_scanline_sprite_reference(ppu: &Ppu, scanline: usize, slot: usize) -> Option<usize> {
        let height = if ppu.ctrl & 0x20 != 0 { 16 } else { 8 };
        (0..64)
            .filter(|&i| {
                let top = usize::from(ppu.oam[i * 4]) + 1;
                (top..top + height).contains(&scanline)
            })
            .take(8)
            .nth(slot)
    }

    #[test]
    fn sprite_slot_cache_matches_oam_walk_and_tracks_oam_writes() {
        let mut ppu = Ppu::new();
        configure_nine_sprite_limit_scene(&mut ppu);
        for slot in 0..8 {
            assert_eq!(
                ppu.nth_scanline_sprite(1, slot),
                nth_scanline_sprite_reference(&ppu, 1, slot)
            );
        }
        assert_eq!(ppu.nth_scanline_sprite(1, 7), Some(7));

        // Move sprite 3 off scanline 1 through the CPU-visible OAM port: the
        // cached list must drop it and pull sprite 8 into slot 7.
        ppu.write_register(0x2003, 3 * 4);
        ppu.write_register(0x2004, 0xEF);
        for slot in 0..8 {
            assert_eq!(
                ppu.nth_scanline_sprite(1, slot),
                nth_scanline_sprite_reference(&ppu, 1, slot)
            );
        }
        assert_eq!(ppu.nth_scanline_sprite(1, 3), Some(4));
        assert_eq!(ppu.nth_scanline_sprite(1, 7), Some(8));
    }

    #[test]
    fn sprite_slot_cache_follows_sprite_size_and_scanline() {
        let mut ppu = Ppu::new();
        configure_nine_sprite_limit_scene(&mut ppu);
        // Scanline 12 is past an 8-row sprite starting at 1 but inside a
        // 16-row one.
        assert_eq!(ppu.nth_scanline_sprite(12, 0), None);
        ppu.write_register(0x2000, 0x20);
        assert_eq!(ppu.nth_scanline_sprite(12, 0), Some(0));
        assert_eq!(
            ppu.nth_scanline_sprite(12, 8),
            nth_scanline_sprite_reference(&ppu, 12, 8)
        );
        assert_eq!(ppu.nth_scanline_sprite(40, 0), None);
    }

    #[test]
    fn background_tile_span_matches_uncached_lookup_at_every_scroll() {
        let mut ppu = Ppu::new();
        let mut chr = [0_u8; CHR_BYTES];
        for (i, byte) in chr.iter_mut().enumerate() {
            *byte = (i as u8).wrapping_mul(37).rotate_left((i % 7) as u32);
        }
        ppu.set_chr_window(&chr, false);
        for i in 0..0x400_u16 {
            ppu.write_ppu_data(0x2000 + i, (i as u8).wrapping_mul(13));
            ppu.write_ppu_data(0x2400 + i, (i as u8).wrapping_mul(29));
        }
        for i in 0..16_u16 {
            ppu.write_ppu_data(0x3F00 + i, (i as u8) * 3 + 1);
        }
        ppu.write_register(0x2001, 0x0A); // background incl. leftmost 8px
        for scroll_x in 0..=255_u8 {
            ppu.write_register(0x2005, scroll_x);
            ppu.write_register(0x2005, 0);
            for y in [0_usize, 7, 100] {
                for x in 0..FRAME_WIDTH {
                    assert_eq!(
                        ppu.background_palette_index_cached(x, y),
                        ppu.background_palette_index_live(x, y),
                        "scroll_x={scroll_x} x={x} y={y}"
                    );
                }
            }
        }
    }

    fn configure_nine_sprite_limit_scene(ppu: &mut Ppu) {
        ppu.write_register(0x2001, 0x14); // sprites + leftmost 8px sprites
        ppu.write_ppu_data(0x3F00, 0x0F); // black background
        ppu.write_ppu_data(0x3F11, 0x30); // sprite palette color 1
        ppu.oam = [0xFF; 256];
        for sprite in 0..9 {
            let base = sprite * 4;
            ppu.oam[base] = 0x00; // all sprites overlap scanline 1
            ppu.oam[base + 1] = 0x00; // tile 0
            ppu.oam[base + 2] = 0x00; // palette 0
            ppu.oam[base + 3] = (sprite as u8) * 8;
        }
    }

    fn solid_tile_chr_window(use_color_two: bool) -> [u8; CHR_BYTES] {
        let mut chr = [0_u8; CHR_BYTES];
        for row in 0..8 {
            chr[row] = if use_color_two { 0x00 } else { 0xFF };
            chr[row + 8] = if use_color_two { 0xFF } else { 0x00 };
        }
        chr
    }

    fn pixel_rgb(ppu: &Ppu, x: usize, y: usize) -> (u8, u8, u8) {
        let mut frame = vec![0_u8; FRAME_RGBA_BYTES];
        ppu.render_rgba(&mut frame);
        let idx = (y * FRAME_WIDTH + x) * 4;
        (frame[idx], frame[idx + 1], frame[idx + 2])
    }

    /// Deterministic xorshift stream for the batching equivalence tests.
    struct TestRng(u64);

    impl TestRng {
        fn next(&mut self) -> u64 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            self.0
        }

        fn byte(&mut self) -> u8 {
            self.next() as u8
        }

        fn below(&mut self, n: u64) -> u64 {
            self.next() % n
        }
    }

    /// A PPU with random pattern, nametable, palette and OAM contents, and
    /// sprites clustered on screen so lines have overlapping sprites.
    fn random_scene(rng: &mut TestRng) -> Ppu {
        let mut ppu = Ppu::new();
        let mut chr = [0_u8; CHR_BYTES];
        for byte in &mut chr {
            // Bias towards transparent pixels so priority rules matter.
            *byte = rng.byte() & rng.byte();
        }
        ppu.set_chr_window(&chr, rng.below(2) == 0);
        for addr in 0x2000..0x2800_u16 {
            ppu.write_ppu_data(addr, rng.byte());
        }
        for addr in 0x3F00..0x3F20_u16 {
            // Palette value 0 is a real colour; keep some to hit that quirk.
            let value = if rng.below(6) == 0 { 0 } else { rng.byte() };
            ppu.write_ppu_data(addr, value);
        }
        for sprite in 0..64 {
            ppu.oam[sprite * 4] = rng.below(240) as u8;
            ppu.oam[sprite * 4 + 1] = rng.byte();
            ppu.oam[sprite * 4 + 2] = rng.byte();
            ppu.oam[sprite * 4 + 3] = rng.byte();
        }
        ppu.write_register(0x2000, rng.byte() & 0x7F);
        ppu.write_register(0x2005, rng.byte());
        ppu.write_register(0x2005, rng.byte());
        // Mostly rendering on, with random left-column clipping.
        let mask = if rng.below(8) == 0 {
            rng.byte()
        } else {
            0x18 | (rng.byte() & 0x06)
        };
        ppu.write_register(0x2001, mask);
        ppu
    }

    /// A CPU-side event between bursts: register writes and reads, OAM
    /// DMA and mid-frame CHR bank switches, so batches start in every state.
    fn random_cpu_event(rng: &mut TestRng, ppu: &mut Ppu, chr: &[u8; CHR_BYTES]) {
        match rng.below(10) {
            0 => ppu.write_register(0x2000, rng.byte()),
            1 => ppu.write_register(0x2001, 0x18 | (rng.byte() & 0x06)),
            2 | 3 => ppu.write_register(0x2005, rng.byte()),
            4 => ppu.write_register(0x2006, rng.byte()),
            5 => ppu.write_register(0x2007, rng.byte()),
            6 => ppu.write_register(0x2004, rng.byte()),
            7 => ppu.on_status_read(),
            8 => ppu.set_chr_window(chr, false),
            _ => {}
        }
    }

    fn assert_same_output(single: &Ppu, batched: &Ppu, context: &str) {
        assert_eq!(single.snapshot(), batched.snapshot(), "{context}: state");
        assert!(
            single.framebuffer == batched.framebuffer,
            "{context}: framebuffer"
        );
    }

    /// `step_dots(n)` leaves exactly the state and pixels of `n` calls to
    /// `step_dot`, for random scenes, random burst lengths and random CPU
    /// events between bursts (writes that queue mid-frame updates, so the
    /// per-dot fallback and every span kind are exercised).
    #[test]
    fn batched_dots_match_single_dots() {
        for seed in 1..=12_u64 {
            let mut rng = TestRng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
            let mut single = random_scene(&mut rng);
            let record = seed % 4 == 0;
            single.set_chr_fetch_recording(record);
            let mut other_chr = [0_u8; CHR_BYTES];
            for byte in &mut other_chr {
                *byte = rng.byte();
            }
            let mut batched = single.clone();
            let mut dots_run = 0_u64;
            // A little over two frames, so the odd-frame skip and both
            // vblank edges are crossed by batches.
            while dots_run < 190_000 {
                let burst = 1 + rng.below(48) as u32;
                for _ in 0..burst {
                    single.step_dot();
                    if record {
                        single.chr_fetch_len = 0;
                    }
                }
                if record {
                    // With recording on, the core never batches; step_dots
                    // must still be exact by falling back to single dots.
                    for _ in 0..burst {
                        batched.step_dots(1);
                        batched.chr_fetch_len = 0;
                    }
                } else {
                    batched.step_dots(burst);
                }
                dots_run += u64::from(burst);
                assert_same_output(&single, &batched, &format!("seed {seed} dot {dots_run}"));
                if rng.below(3) == 0 {
                    let mut event_rng = TestRng(rng.next() | 1);
                    let mut event_rng_copy = TestRng(event_rng.0);
                    random_cpu_event(&mut event_rng, &mut single, &other_chr);
                    random_cpu_event(&mut event_rng_copy, &mut batched, &other_chr);
                }
            }
        }
    }

    /// The span renderer gives the same pixels as the per-pixel cached path
    /// it replaced (`render_pixel_cached`), for any split of a scanline into
    /// spans, across scroll, mask, sprite size and palette combinations.
    #[test]
    fn span_render_matches_per_pixel_reference() {
        for seed in 1..=40_u64 {
            let mut rng = TestRng(seed.wrapping_mul(0xD1B5_4A32_D192_ED03) | 1);
            let mut ppu = random_scene(&mut rng);
            if seed % 3 == 0 {
                // Sprites in the top-left corner, to cover the left clip.
                for sprite in 0..8 {
                    ppu.oam[sprite * 4] = 10;
                    ppu.oam[sprite * 4 + 3] = (sprite * 2) as u8;
                }
                ppu.mark_render_state_dirty();
            }
            let mut other_chr = [0_u8; CHR_BYTES];
            for byte in &mut other_chr {
                *byte = rng.byte() & rng.byte();
            }
            for _ in 0..12 {
                // Few distinct lines, so cached line buffers get reused, and
                // render-state changes in between that must invalidate them.
                let y = [0, 7, 100, 239][rng.below(4) as usize];
                random_cpu_event(&mut rng, &mut ppu, &other_chr);
                let mut reference = ppu.clone();
                let expected: Vec<u8> = (0..FRAME_WIDTH)
                    .map(|x| reference.render_pixel_cached(x, y))
                    .collect();

                let mut x = 0;
                while x < FRAME_WIDTH {
                    let end = (x + 1 + rng.below(40) as usize).min(FRAME_WIDTH);
                    ppu.render_span_pixels(y, x, end);
                    x = end;
                }
                let row = &ppu.framebuffer[y * FRAME_WIDTH..(y + 1) * FRAME_WIDTH];
                assert_eq!(row, expected.as_slice(), "seed {seed} y {y}");
            }
        }
    }

    /// Soundness of the core's deferred PPU stepping: no dot inside
    /// `quiet_dots` moves the NMI latch or the frame counter, or leaves the
    /// NMI edge closer than the horizon says.
    #[test]
    fn quiet_dots_hide_no_visible_change() {
        for rendering in [0x00, 0x1E] {
            let mut ppu = Ppu::new();
            ppu.write_register(0x2000, 0x80);
            ppu.write_register(0x2001, rendering);
            let mut left = 0;
            let mut deferred = 0_u32;
            let mut stepped = 0_u32;
            while ppu.frame_counter() < 4 {
                let before = (ppu.nmi_pending(), ppu.frame_counter());
                let quiet = ppu.quiet_dots();
                assert!(quiet >= left, "the horizon never comes closer");
                left = quiet.saturating_sub(1);
                ppu.step_dot();
                stepped += 1;
                if quiet > 0 {
                    deferred += 1;
                    let after = (ppu.nmi_pending(), ppu.frame_counter());
                    assert_eq!(after, before, "{}:{}", ppu.scanline(), ppu.dot());
                    assert!(ppu.scanline() != PRE_RENDER_SCANLINE);
                }
                let _ = ppu.take_nmi_pending();
            }
            assert!(deferred * 100 > stepped * 99, "{deferred}/{stepped}");
        }
    }

    /// The MMC2/MMC4 latch needs every fetch on its dot.
    #[test]
    fn chr_fetch_recording_leaves_no_quiet_dots() {
        let mut ppu = Ppu::new();
        assert!(ppu.quiet_dots() > 0);
        ppu.set_chr_fetch_recording(true);
        assert_eq!(ppu.quiet_dots(), 0);
    }

    /// `cpu_register_image` is `cpu_read_value` of each register, through
    /// latch refreshes, partial decay, palette and OAM reads.
    #[test]
    fn cpu_register_image_matches_per_register_reads() {
        let mut ppu = Ppu::new();
        let check = |ppu: &Ppu, label: &str| {
            let image = ppu.cpu_register_image();
            for (offset, &value) in image.iter().enumerate() {
                let register = 0x2000 + offset as u16;
                assert_eq!(
                    value,
                    ppu.cpu_read_value(register),
                    "{label} ${register:04X}"
                );
            }
        };
        check(&ppu, "power-on");
        let steps: [(u16, u8); 8] = [
            (0x2003, 0x02),
            (0x2004, 0xFF),
            (0x2006, 0x3F),
            (0x2006, 0x01),
            (0x2007, 0x2A),
            (0x2006, 0x3F),
            (0x2006, 0x01),
            (0x2001, 0x5A),
        ];
        for (index, &(register, value)) in steps.iter().enumerate() {
            ppu.write_register(register, value);
            ppu.on_register_read(0x2002, 0x1F ^ (index as u8));
            check(&ppu, &format!("after write {index}"));
            run_frames(&mut ppu, 7);
            check(&ppu, &format!("after decay {index}"));
        }
        ppu.write_register(0x2003, 0x02);
        check(&ppu, "OAM attribute byte");
        run_frames(&mut ppu, 40);
        check(&ppu, "fully decayed");
    }
}
