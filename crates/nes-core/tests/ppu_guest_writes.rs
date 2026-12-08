//! Regression tests for #1516: guest-controlled PPU register writes and
//! save-state round trips must never make the core panic.
//!
//! The PPU's internal `v` register is 15 bits wide (fine-Y lives in bits
//! 12-14), but its address bus is only 14 bits. Every VRAM access must mask
//! the address to `$0000-$3FFF` before indexing CHR, nametable or palette
//! memory.

use nes_core::{Command, NesCore};
use proptest::prelude::*;

/// The exact sequence from the original fuzz reproducer (#1367).
#[test]
fn fuzzed_mmio_and_save_state_sequence_does_not_panic() {
    let mut core = NesCore::new();
    core.execute(Command::StepCpu).expect("step cpu");
    core.write_cpu_bus(10213, 57);
    let _ = core.save_state();
    core.write_cpu_bus(14701, 77);
    let _ = core.save_state();
    core.write_cpu_bus(14097, 62);
    let _ = core.save_state();
    core.execute(Command::StepFrame).expect("step frame");
    let _ = core.save_state();
    core.write_cpu_bus(11463, 121);
}

/// `$2007` accesses through a 15-bit `v` (as left behind by rendering scroll
/// copies) must alias into the 14-bit PPU address space, like real hardware.
#[test]
fn ppudata_access_with_fine_y_bits_set_aliases_into_14_bit_space() {
    let mut core = NesCore::new();
    // Enable rendering so the renderer's scroll copies populate fine-Y bits.
    core.write_cpu_bus(0x2001, 0x1E);
    core.write_cpu_bus(0x2005, 0xFF);
    core.write_cpu_bus(0x2005, 0xFF);
    core.execute(Command::StepFrame).expect("step frame");
    for value in 0..=255u8 {
        core.write_cpu_bus(0x2007, value);
        let _ = core.read_memory(0x2007);
    }
}

/// A snapshot carrying out-of-range VRAM addresses (corrupt or hand-edited
/// save file) must restore without panicking on the next `$2007` access.
#[test]
fn restoring_snapshot_with_out_of_range_vram_addr_does_not_panic() {
    let mut core = NesCore::new();
    let mut snapshot = core.save_state();
    // 0x5127 masks to CHR address 0x1127 but indexes past 8 KiB if unmasked.
    snapshot.ppu.vram_addr = 0x5127;
    snapshot.ppu.temp_addr = u16::MAX;
    core.load_state(&snapshot);
    core.write_cpu_bus(0x2007, 0xAA);
    let _ = core.read_memory(0x2007);
    core.write_cpu_bus(0x2006, 0x00);
    core.write_cpu_bus(0x2006, 0x00);
    core.execute(Command::StepFrame).expect("step frame");
}

#[derive(Debug, Clone)]
enum Op {
    Write(u16, u8),
    Read(u16),
    StepCpu,
    StepFrame,
    SaveLoad,
}

fn op() -> impl Strategy<Value = Op> {
    prop_oneof![
        6 => (0x2000u16..0x2008, any::<u8>()).prop_map(|(a, v)| Op::Write(a, v)),
        1 => (0x2000u16..0x4020, any::<u8>()).prop_map(|(a, v)| Op::Write(a, v)),
        2 => (0x2000u16..0x4020).prop_map(Op::Read),
        2 => Just(Op::StepCpu),
        1 => Just(Op::StepFrame),
        1 => Just(Op::SaveLoad),
    ]
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(64))]

    /// Any interleaving of MMIO writes/reads, execution and save-state
    /// round trips leaves the core in a state that does not panic.
    #[test]
    fn random_mmio_execution_and_save_state_never_panics(ops in proptest::collection::vec(op(), 1..48)) {
        let mut core = NesCore::new();
        for op in ops {
            match op {
                Op::Write(addr, value) => core.write_cpu_bus(addr, value),
                Op::Read(addr) => {
                    let _ = core.read_memory(addr);
                }
                Op::StepCpu => {
                    let _ = core.execute(Command::StepCpu);
                }
                Op::StepFrame => {
                    let _ = core.execute(Command::StepFrame);
                }
                Op::SaveLoad => {
                    let snapshot = core.save_state();
                    core.load_state(&snapshot);
                }
            }
        }
    }
}
