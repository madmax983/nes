//! Equivalence tests for the mapper fast paths the core batches with:
//!
//! - [`Mapper::prg_slot`] and `prg_ram_window` must read exactly what
//!   `read_prg` / `read_prg_ram` read, byte for byte, in every bank state;
//! - `on_ppu_dot_span` must leave the mapper exactly as the same dots fed
//!   one at a time to `on_ppu_dot`.
//!
//! The core relies on both for bit-identical output (the hot-loop golden
//! test in `nes-test-harness` checks the end result on real workloads).

use alloc::vec::Vec;

use proptest::prelude::*;

use super::*;
use crate::rom::NametableMirroring;

/// PRG image whose every byte depends on its offset, so a slice taken from
/// the wrong bank or at the wrong offset inside a bank shows up.
fn patterned_prg(len: usize) -> Vec<u8> {
    (0..len)
        .map(|i| (i as u32).wrapping_mul(2_654_435_761).rotate_left(7) as u8 ^ (i >> 13) as u8)
        .collect()
}

fn chr(len: usize) -> Vec<u8> {
    (0..len).map(|i| i as u8).collect()
}

/// Asserts every slot the mapper offers agrees with `read_prg`, and returns
/// how many slots it offered.
fn check_slots<M: Mapper>(mapper: &M) -> usize {
    let mut offered = 0;
    for slot in 0..4_usize {
        let Some(bytes) = mapper.prg_slot(slot) else {
            continue;
        };
        offered += 1;
        assert_eq!(bytes.len(), PRG_SLOT_BYTES, "slot {slot} length");
        let base = 0x8000 + slot * PRG_SLOT_BYTES;
        for (offset, &byte) in bytes.iter().enumerate() {
            let addr = (base + offset) as u16;
            assert_eq!(byte, mapper.read_prg(addr), "slot {slot} at ${addr:04X}");
        }
    }
    offered
}

fn check_prg_ram(window: Option<&[u8]>, read: impl Fn(u16) -> Option<u8>) {
    let window = window.expect("work-RAM mappers always offer a window");
    assert_eq!(window.len(), PRG_SLOT_BYTES);
    for (offset, &byte) in window.iter().enumerate() {
        let addr = 0x6000 + offset as u16;
        assert_eq!(Some(byte), read(addr), "PRG-RAM window at ${addr:04X}");
    }
}

/// Register writes biased toward each mapper's control ports.
fn writes() -> impl Strategy<Value = Vec<(u16, u8)>> {
    prop::collection::vec(
        (
            prop_oneof![
                0x8000_u16..=0xFFFF,
                prop::sample::select(vec![0x8000_u16, 0x8001, 0xA000, 0xA001, 0xC000, 0xE000]),
            ],
            any::<u8>(),
        ),
        0..24,
    )
}

fn prg_len() -> impl Strategy<Value = usize> {
    prop::sample::select(vec![
        16 * 1024,
        32 * 1024,
        64 * 1024,
        128 * 1024,
        256 * 1024,
    ])
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(48))]

    #[test]
    fn banked_mappers_prg_slots_match_read_prg(len in prg_len(), writes in writes()) {
        let prg = patterned_prg(len);
        let mut mmc3 = Mmc3::from_prg_chr(prg.clone(), chr(8192), NametableMirroring::Vertical);
        let mut fme7 = Fme7::from_prg_chr(prg.clone(), chr(8192));
        let mut mmc1 = Mmc1::from_prg_rom(prg.clone(), 2);
        let mut uxrom = Uxrom::from_prg_rom(prg.clone());
        let mut namco = Namco108::from_prg_chr(prg.clone(), chr(8192));
        let mut mmc2 = Mmc2::from_prg_chr(prg.clone(), chr(8192));
        let mut mmc4 = Mmc4::from_prg_chr(prg.clone(), chr(8192));
        let mut camerica = Camerica::from_prg_rom(prg.clone());
        for &(addr, value) in &writes {
            mmc3.write_prg(addr, value);
            fme7.write_prg(addr, value);
            mmc1.write_prg(addr, value);
            uxrom.write_prg(addr, value);
            namco.write_prg(addr, value);
            mmc2.write_prg(addr, value);
            mmc4.write_prg(addr, value);
            camerica.write_prg(addr, value);
        }
        // The mappers games bank-switch most must take the fast path.
        prop_assert_eq!(check_slots(&mmc3), 4);
        prop_assert_eq!(check_slots(&fme7), 4);
        prop_assert_eq!(check_slots(&mmc1), 4);
        prop_assert_eq!(check_slots(&uxrom), 4);
        prop_assert_eq!(check_slots(&namco), 4);
        prop_assert_eq!(check_slots(&mmc2), 4);
        prop_assert_eq!(check_slots(&mmc4), 4);
        prop_assert_eq!(check_slots(&camerica), 4);
    }

    #[test]
    fn whole_window_mappers_prg_slots_match_read_prg(
        len in prop::sample::select(vec![8 * 1024, 16 * 1024, 24 * 1024, 32 * 1024, 128 * 1024]),
        writes in writes(),
    ) {
        let prg = patterned_prg(len);
        let mut nrom = Nrom::from_prg_rom(prg.clone());
        let mut cnrom = Cnrom::from_prg_chr(prg.clone(), chr(32 * 1024));
        let mut axrom = Axrom::from_prg_rom(prg.clone());
        let mut gxrom = Gxrom::from_prg_chr(prg.clone(), chr(32 * 1024));
        let mut dreams = ColorDreams::from_prg_chr(prg.clone(), chr(32 * 1024));
        for &(addr, value) in &writes {
            nrom.write_prg(addr, value);
            cnrom.write_prg(addr, value);
            axrom.write_prg(addr, value);
            gxrom.write_prg(addr, value);
            dreams.write_prg(addr, value);
        }
        // A size that is not a whole number of 8 KiB slots may decline
        // (the core then reads byte by byte); whatever is offered must match.
        let whole = len % PRG_SLOT_BYTES == 0;
        prop_assert_eq!(check_slots(&nrom) == 4, whole);
        prop_assert_eq!(check_slots(&cnrom) == 4, whole);
        check_slots(&axrom);
        check_slots(&gxrom);
        check_slots(&dreams);
    }

    #[test]
    fn mmc5_prg_slots_and_ram_window_match_reads(
        len in prg_len(),
        regs in prop::collection::vec((0x5100_u16..=0x5117, any::<u8>()), 0..24),
        ram_writes in prop::collection::vec((0x6000_u16..=0x7FFF, any::<u8>()), 0..8),
    ) {
        let prg = patterned_prg(len);
        let mut mmc5 = Mmc5::from_prg_chr(prg, chr(8192), NametableMirroring::Vertical);
        // Unlock PRG-RAM so the writes land and RAM banks hold data.
        mmc5.write_expansion(0x5102, 0x02);
        mmc5.write_expansion(0x5103, 0x01);
        for &(addr, value) in &ram_writes {
            mmc5.write_prg_ram(addr, value);
        }
        for &(addr, value) in &regs {
            mmc5.write_expansion(addr, value);
        }
        prop_assert_eq!(check_slots(&mmc5), 4);
        check_prg_ram(mmc5.prg_ram_window(), |addr| mmc5.read_prg_ram(addr));
    }

    #[test]
    fn work_ram_windows_match_read_prg_ram(
        writes in writes(),
        ram_writes in prop::collection::vec((0x6000_u16..=0x7FFF, any::<u8>()), 0..8),
    ) {
        let prg = patterned_prg(128 * 1024);
        let mut mmc3 = Mmc3::from_prg_chr(prg.clone(), chr(8192), NametableMirroring::Vertical);
        let mut fme7 = Fme7::from_prg_chr(prg.clone(), chr(8192));
        let mut mmc4 = Mmc4::from_prg_chr(prg, chr(8192));
        for &(addr, value) in &ram_writes {
            mmc3.write_prg_ram(addr, value);
            fme7.write_prg_ram(addr, value);
            mmc4.write_prg_ram(addr, value);
        }
        for &(addr, value) in &writes {
            mmc3.write_prg(addr, value);
            fme7.write_prg(addr, value);
            mmc4.write_prg(addr, value);
        }
        check_prg_ram(mmc3.prg_ram_window(), |addr| mmc3.read_prg_ram(addr));
        check_prg_ram(fme7.prg_ram_window(), |addr| fme7.read_prg_ram(addr));
        check_prg_ram(mmc4.prg_ram_window(), |addr| mmc4.read_prg_ram(addr));
    }
}

/// A span on one scanline: `(scanline, first, last)`.
fn span() -> impl Strategy<Value = (u16, u16, u16)> {
    (0_u16..262, 0_u16..341, 0_u16..341).prop_map(|(line, a, b)| (line, a.min(b), a.max(b)))
}

/// Runs the same spans through `on_ppu_dot_span` and through per-dot
/// `on_ppu_dot` calls and asserts the two mappers stay equal.
macro_rules! assert_span_equivalence {
    ($mapper:expr, $spans:expr, $rendering:expr, $ctrl:expr) => {{
        let mut batched = $mapper.clone();
        let mut stepped = $mapper;
        for &(scanline, first, last) in &$spans {
            batched.on_ppu_dot_span(scanline, first, last, $rendering, $ctrl);
            for dot in first..=last {
                stepped.on_ppu_dot(scanline, dot, $rendering, $ctrl);
            }
            prop_assert_eq!(&batched, &stepped);
        }
    }};
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(256))]

    #[test]
    fn mmc3_dot_spans_match_per_dot_hooks(
        latch in any::<u8>(),
        spans in prop::collection::vec(span(), 1..12),
        rendering in any::<bool>(),
        ctrl in any::<u8>(),
    ) {
        let mut mmc3 = Mmc3::new(8, 8);
        mmc3.write_prg(0xC000, latch);
        mmc3.write_prg(0xC001, 0);
        mmc3.write_prg(0xE001, 0);
        assert_span_equivalence!(mmc3, spans, rendering, ctrl);
    }

    #[test]
    fn fme7_dot_spans_match_per_dot_hooks(
        counter in prop_oneof![0_u16..400, any::<u16>()],
        control in prop::sample::select(vec![0x00_u8, 0x01, 0x80, 0x81]),
        lead_dots in 0_u16..3,
        spans in prop::collection::vec(span(), 1..12),
    ) {
        let mut fme7 = Fme7::from_prg_chr(patterned_prg(64 * 1024), chr(8192));
        for (reg, value) in [(0x0E, counter as u8), (0x0F, (counter >> 8) as u8), (0x0D, control)] {
            fme7.write_prg(0x8000, reg);
            fme7.write_prg(0xA000, value);
        }
        // Start at every phase of the 3-dot CPU-cycle divider.
        for _ in 0..lead_dots {
            fme7.on_ppu_dot(0, 0, true, 0);
        }
        assert_span_equivalence!(fme7, spans, true, 0);
    }

    #[test]
    fn mmc5_dot_spans_match_per_dot_hooks(
        target in any::<u8>(),
        spans in prop::collection::vec(span(), 1..12),
        rendering in any::<bool>(),
        ctrl in any::<u8>(),
    ) {
        let mut mmc5 = Mmc5::new(8, 8);
        mmc5.write_expansion(0x5203, target);
        mmc5.write_expansion(0x5204, 0x80);
        assert_span_equivalence!(mmc5, spans, rendering, ctrl);
    }
}

#[test]
fn mmc5_sprite_latch_flip_is_predicted() {
    let mut mmc5 = Mmc5::new(8, 8);
    assert!(!mmc5.sprite_latch_flips(0x00));
    assert!(mmc5.sprite_latch_flips(0x20));
    mmc5.on_ppu_dot(0, 5, true, 0x20);
    assert!(mmc5.take_chr_bg_dirty());
    assert!(!mmc5.sprite_latch_flips(0x20));
    assert!(mmc5.sprite_latch_flips(0x00));
}
