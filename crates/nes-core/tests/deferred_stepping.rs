//! `StepFrame` lets the PPU and APU fall behind the CPU, refreshes the
//! register image only for instructions that can read it, and skips idle
//! loops (ADR 0017, ADR 0018). `StepCpu` catches the hardware up after every
//! instruction. Both must leave the same machine, for any program: these
//! tests run random programs that poke PPU, APU, controller and mapper
//! registers through every addressing mode both ways and compare the whole
//! state each frame.

mod common;

use common::random_program::random_rom;
use nes_core::{Button, Command, CoreError, NesCore};

const FRAMES: u32 = 6;

/// Steps `core` to the next frame one instruction at a time.
fn step_frame_by_instruction(core: &mut NesCore) -> Result<(), CoreError> {
    let frame = core.ppu_frame_counter();
    while core.ppu_frame_counter() == frame {
        core.execute(Command::StepCpu)?;
    }
    Ok(())
}

/// `$2000-$5FFF` as the CPU's memory image holds it.
fn register_image(core: &NesCore) -> Vec<u8> {
    (0x2000..=0x5FFF)
        .map(|addr| core.read_memory(addr))
        .collect()
}

fn assert_same_machine(mapper: u8, seed: u64) {
    let rom = random_rom(mapper, seed);
    let mut deferred = NesCore::new();
    deferred.load_ines_rom(&rom).expect("ROM should load");
    let mut stepped = deferred.clone();
    for frame in 0..FRAMES {
        let label = format!("mapper {mapper} seed {seed} frame {frame}");
        for core in [&mut deferred, &mut stepped] {
            let command = if frame % 2 == 0 {
                Command::PressButton(Button::A)
            } else {
                Command::ReleaseButton(Button::A)
            };
            core.execute(command).expect("input");
        }
        let by_frame = deferred.execute(Command::StepFrame);
        let by_instruction = step_frame_by_instruction(&mut stepped);
        assert_eq!(by_frame, by_instruction, "{label}");
        assert!(
            deferred.save_state() == stepped.save_state(),
            "{label}: state differs"
        );
        assert!(
            deferred.framebuffer_rgba() == stepped.framebuffer_rgba(),
            "{label}: picture differs"
        );
        assert_eq!(
            deferred.audio_chunk_i16(),
            stepped.audio_chunk_i16(),
            "{label}: audio differs"
        );
        assert_eq!(
            register_image(&deferred),
            register_image(&stepped),
            "{label}: register image differs"
        );
    }
}

fn assert_mapper(mapper: u8) {
    for seed in 0..150 {
        assert_same_machine(mapper, seed);
    }
}

#[test]
fn nrom_frame_step_matches_instruction_steps() {
    assert_mapper(0);
}

#[test]
fn mmc1_frame_step_matches_instruction_steps() {
    assert_mapper(1);
}

#[test]
fn mmc3_frame_step_matches_instruction_steps() {
    assert_mapper(4);
}

#[test]
fn mmc5_frame_step_matches_instruction_steps() {
    assert_mapper(5);
}

#[test]
fn mmc2_frame_step_matches_instruction_steps() {
    assert_mapper(9);
}

#[test]
fn fme7_frame_step_matches_instruction_steps() {
    assert_mapper(69);
}

/// The random programs reach what the tests above are about.
#[test]
fn random_programs_take_interrupts_and_draw() {
    let (mut nmis, mut irqs, mut drawn) = (0, 0, 0);
    for mapper in [0, 4, 5, 69] {
        for seed in 0..25 {
            let mut core = NesCore::new();
            core.load_ines_rom(&random_rom(mapper, seed))
                .expect("ROM should load");
            for _ in 0..FRAMES {
                core.execute(Command::StepFrame).expect("frame");
            }
            nmis += u32::from(core.read_memory(common::random_program::NMI_COUNT) > 0);
            irqs += u32::from(core.read_memory(common::random_program::IRQ_COUNT) > 0);
            let frame = core.framebuffer_rgba();
            drawn += u32::from(frame.chunks(4).any(|pixel| pixel != &frame[..4]));
        }
    }
    assert!(nmis >= 50, "NMIs in {nmis}/100 programs");
    assert!(irqs >= 30, "IRQs in {irqs}/100 programs");
    assert!(drawn >= 50, "a picture in {drawn}/100 programs");
}

/// Output of random programs, DMC playback included, recorded from the core
/// before ADR 0018 (PR #1538): deferring the PPU and skipping idle loops
/// changed no pixel, sample, register or RAM byte. Mappers 0, 4, 5 and 9 were
/// re-recorded when interrupt polling began to count DMC stalls (ADR 0019),
/// which moves an NMI by one instruction in a few of the programs. If a deliberate accuracy
/// fix changes these, re-record with
/// `NES_PRINT_GOLDEN=1 cargo test -p nes-core --test deferred_stepping -- --nocapture`.
#[test]
fn frame_steps_match_the_recorded_output() {
    const RECORDED: [(u8, u64); 6] = [
        (0, 0x67f1_6fb0_286b_67cc),
        (1, 0x5bd7_eea6_938b_7e26),
        (4, 0xd6b3_98c2_5c18_a1f8),
        (5, 0x6dfe_1dba_3880_f42d),
        (9, 0xda3d_e647_0d26_afc8),
        (69, 0x9a7a_35e8_9a91_9b54),
    ];
    for (mapper, recorded) in RECORDED {
        let mut hash = 0xcbf2_9ce4_8422_2325_u64;
        let mut add = |byte: u8| {
            hash = (hash ^ u64::from(byte)).wrapping_mul(0x0000_0100_0000_01b3);
        };
        for seed in 100..125 {
            let mut core = NesCore::new();
            core.load_ines_rom(&random_rom(mapper, seed))
                .expect("ROM should load");
            for _ in 0..FRAMES {
                core.execute(Command::StepFrame).expect("frame");
                core.framebuffer_rgba().into_iter().for_each(&mut add);
                for sample in core.audio_chunk_i16() {
                    sample.to_le_bytes().into_iter().for_each(&mut add);
                }
                core.state_hash()
                    .to_le_bytes()
                    .into_iter()
                    .for_each(&mut add);
                (0..=0x7FFF_u16)
                    .map(|addr| core.read_memory(addr))
                    .for_each(&mut add);
            }
        }
        if std::env::var_os("NES_PRINT_GOLDEN").is_some() {
            println!("({mapper}, {hash:#018x}),");
        } else {
            assert_eq!(hash, recorded, "mapper {mapper}: got {hash:#018x}");
        }
    }
}
