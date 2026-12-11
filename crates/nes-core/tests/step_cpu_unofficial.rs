use nes_core::cpu::Cpu;

#[test]
fn test_unofficial_instruction_trace_no_alloc() {
    let mut cpu = Cpu::new(0xC000);
    cpu.set_trace_enabled(true);

    // We execute various unofficial instructions to hit the trace branches.
    let program = vec![
        0x03, 0x00, // SLO ($00,X) -> length 2
        0x07, 0x00, // SLO $00 -> length 2
        0x0F, 0x00, 0x00, // SLO $0000 -> length 3
        0x13, 0x00, // SLO ($00),Y -> length 2
        0x17, 0x00, // SLO $00,X -> length 2
        0x1B, 0x00, 0x00, // SLO $0000,Y -> length 3
        0x1F, 0x00, 0x00, // SLO $0000,X -> length 3
        0x27, 0x00, // RLA $00 -> length 2
        0x4F, 0x00, 0x00, // SRE $0000 -> length 3
        0x73, 0x00, // RRA ($00),Y -> length 2
        0xD7, 0x00, // DCP $00,X -> length 2
        0xFB, 0x00, 0x00, // ISC $0000,Y -> length 3
        0xA3, 0x00, // LAX ($00,X) -> length 2
        0xA7, 0x00, // LAX $00 -> length 2
        0xAF, 0x00, 0x00, // LAX $0000 -> length 3
        0xB3, 0x00, // LAX ($00),Y -> length 2
        0xB7, 0x00, // LAX $00,Y -> length 2
        0xBF, 0x00, 0x00, // LAX $0000,Y -> length 3
        0x83, 0x00, // SAX ($00,X) -> length 2
        0x87, 0x00, // SAX $00 -> length 2
        0x8F, 0x00, 0x00, // SAX $0000 -> length 3
        0x97, 0x00, // SAX $00,Y -> length 2
        0x0B, 0x00, // ANC #imm
    ];

    cpu.load_bytes(0xC000, &program);

    for _ in 0..23 {
        let trace = cpu.step_with_trace().unwrap();
        assert!(!trace.is_empty(), "Trace should not be empty for opcode!");
    }
}

/// Runs `setup` (register loads) then `op`, returning the CPU and the
/// cycle count of `op`.
fn run_after(setup: &[u8], op: &[u8]) -> (Cpu, u8) {
    let mut cpu = Cpu::new(0x0200);
    let mut program = setup.to_vec();
    program.extend_from_slice(op);
    cpu.load_bytes(0x0200, &program);
    while cpu.pc() < 0x0200 + setup.len() as u16 {
        cpu.step_with_trace().unwrap();
    }
    let (_, cycles) = cpu.step_with_trace_and_cycles().unwrap();
    (cpu, cycles)
}

// LDA #$FF ; LDX #$F3 ; LDY #$01
const REGS: [u8; 6] = [0xA9, 0xFF, 0xA2, 0xF3, 0xA0, 0x01];

#[test]
fn shx_stores_x_and_high_plus_one() {
    // SHX $0310,Y: X & ($03 + 1) = $F3 & $04 = $00 at $0311.
    let (cpu, cycles) = run_after(&[0xA2, 0x07, 0xA0, 0x01], &[0x9E, 0x10, 0x03]);
    assert_eq!(cpu.read_byte(0x0311), 0x07 & 0x04);
    assert_eq!(cycles, 5);
}

#[test]
fn shy_and_sha_store_the_anded_value() {
    let (cpu, cycles) = run_after(&[0xA0, 0x0F, 0xA2, 0x01], &[0x9C, 0x10, 0x04]);
    assert_eq!(cpu.read_byte(0x0411), 0x0F & 0x05);
    assert_eq!(cycles, 5);
    let (cpu, cycles) = run_after(&REGS, &[0x9F, 0x10, 0x06]);
    assert_eq!(cpu.read_byte(0x0611), 0xF3 & 0x07, "A & X & (H + 1)");
    assert_eq!(cycles, 5);
}

#[test]
fn sha_indirect_y_takes_six_cycles() {
    // ($10),Y with $10/$11 = $0500: stores A & X & $06 at $0501.
    let mut cpu = Cpu::new(0x0200);
    cpu.load_bytes(0x0010, &[0x00, 0x05]);
    cpu.load_bytes(0x0200, &[0xA9, 0xFF, 0xA2, 0xFF, 0xA0, 0x01, 0x93, 0x10]);
    for _ in 0..3 {
        cpu.step_with_trace().unwrap();
    }
    let (_, cycles) = cpu.step_with_trace_and_cycles().unwrap();
    assert_eq!(cycles, 6);
    assert_eq!(cpu.read_byte(0x0501), 0x06);
}

#[test]
fn page_crossing_store_uses_the_value_as_high_byte() {
    // SHX $03FF,Y with Y=1, X=$02: value $02 & $04 = 0; the crossed
    // address $0400 gets its high byte replaced by 0 -> $0000.
    let mut cpu = Cpu::new(0x0200);
    cpu.load_bytes(0x0000, &[0xAA]);
    cpu.load_bytes(0x0200, &[0xA2, 0x02, 0xA0, 0x01, 0x9E, 0xFF, 0x03]);
    for _ in 0..3 {
        cpu.step_with_trace().unwrap();
    }
    assert_eq!(cpu.read_byte(0x0000), 0x00);
}

#[test]
fn tas_sets_sp_and_stores() {
    let (cpu, cycles) = run_after(&REGS, &[0x9B, 0x10, 0x06]);
    assert_eq!(cpu.sp(), 0xF3);
    assert_eq!(cpu.read_byte(0x0611), 0xF3 & 0x07);
    assert_eq!(cycles, 5);
}

#[test]
fn las_loads_memory_and_sp() {
    // SP starts at $FD; $0611 = $5F -> A = X = SP = $5D.
    let mut cpu = Cpu::new(0x0200);
    cpu.load_bytes(0x0611, &[0x5F]);
    cpu.load_bytes(0x0200, &[0xA0, 0x01, 0xBB, 0x10, 0x06]);
    cpu.step_with_trace().unwrap();
    let (_, cycles) = cpu.step_with_trace_and_cycles().unwrap();
    assert_eq!((cpu.a(), cpu.x(), cpu.sp()), (0x5D, 0x5D, 0x5D));
    assert_eq!(cycles, 4);
    // A page cross adds a cycle like any indexed read.
    let (_, cycles) = run_after(&[0xA0, 0xFF], &[0xBB, 0x10, 0x06]);
    assert_eq!(cycles, 5);
}

#[test]
fn ane_uses_the_ee_magic_constant() {
    // A = ($00 | $EE) & X($F3) & #$FF = $E2.
    let (cpu, cycles) = run_after(&[0xA9, 0x00, 0xA2, 0xF3], &[0x8B, 0xFF]);
    assert_eq!(cpu.a(), 0xE2);
    assert_eq!(cycles, 2);
}
