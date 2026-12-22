//! Random 6502 programs that exercise the hardware registers.

/// Zero-page byte the NMI handler counts in.
pub const NMI_COUNT: u16 = 0x10;
/// Zero-page byte the IRQ handler counts in.
pub const IRQ_COUNT: u16 = 0x11;

const BANK: usize = 0x2000;
const READ_REGISTERS: [u16; 14] = [
    0x2002, 0x2002, 0x2007, 0x2004, 0x2000, 0x3FFA, 0x200F, 0x4015, 0x4016, 0x4017, 0x5204, 0x5205,
    0x5C10, 0x4001,
];
const WRITE_REGISTERS: [u16; 24] = [
    0x2000, 0x2001, 0x2003, 0x2004, 0x2005, 0x2005, 0x2006, 0x2006, 0x2007, 0x2007, 0x3FFF, 0x4000,
    0x4003, 0x4008, 0x400B, 0x400F, 0x4010, 0x4012, 0x4013, 0x4015, 0x4016, 0x4017, 0x6123, 0x7FFF,
];

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }

    fn byte(&mut self) -> u8 {
        (self.next() >> 24) as u8
    }

    fn below(&mut self, bound: usize) -> usize {
        ((self.next() >> 16) as usize) % bound
    }

    fn pick<T: Copy>(&mut self, from: &[T]) -> T {
        from[self.below(from.len())]
    }
}

/// Whether the program may start DMC sample playback.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Dmc {
    Allowed,
    /// No write can set the DMC bit of `$4015`.
    Never,
}

struct Assembler {
    dmc: Dmc,
    code: Vec<u8>,
    rng: Rng,
    mapper: u8,
}

impl Assembler {
    fn bytes(&mut self, bytes: &[u8]) {
        self.code.extend_from_slice(bytes);
    }

    fn absolute(&mut self, opcode: u8, addr: u16) {
        let [low, high] = addr.to_le_bytes();
        self.bytes(&[opcode, low, high]);
    }

    fn store(&mut self, addr: u16, value: u8) {
        self.bytes(&[0xA9, value]); // LDA #
        self.absolute(0x8D, addr); // STA abs
    }

    /// `targets` less its last entry (the one that reaches `$4015`) if the
    /// DMC must stay off.
    fn without_dmc_target<'a>(&self, targets: &'a [u16]) -> &'a [u16] {
        match self.dmc {
            Dmc::Allowed => targets,
            Dmc::Never => &targets[..targets.len() - 1],
        }
    }

    fn write_register(&mut self) -> u16 {
        self.rng.pick(&WRITE_REGISTERS)
    }

    /// Fills the palette, both nametables and OAM, then turns rendering on,
    /// so that a wrong dot shows in the picture.
    fn draw_setup(&mut self) {
        self.store(0x2006, 0x3F);
        self.store(0x2006, 0x00);
        for _ in 0..32 {
            let color = self.rng.byte() & 0x3F;
            self.store(0x2007, color);
        }
        self.store(0x2006, 0x20);
        self.store(0x2006, 0x00);
        self.bytes(&[0xA2, 0x00, 0x8A]); // LDX #0; TXA
        for _ in 0..8 {
            self.absolute(0x8D, 0x2007);
        }
        // STA $0200,X; EOR #; INX; BNE to the first STA
        self.bytes(&[0x9D, 0x00, 0x02, 0x49, 0x35, 0xE8, 0xD0, 0xE0]);
        self.store(0x4014, 0x02);
        let ctrl = self.rng.byte() & 0x38;
        self.store(0x2000, ctrl);
        self.store(0x2001, 0x1E);
    }

    /// One write that means something to the mapper: banks, IRQ counters.
    fn mapper_write(&mut self) {
        let value = self.rng.byte();
        match self.mapper {
            4 => {
                let addr = self.rng.pick(&[
                    0x8000, 0x8001, 0xA000, 0xC000, 0xC001, 0xE000, 0xE001, 0xE001,
                ]);
                self.store(addr, value & 0x3F);
            }
            5 => {
                let addr = self.rng.pick(&[
                    0x5101, 0x5104, 0x5105, 0x5120, 0x5127, 0x5128, 0x512B, 0x5203, 0x5204, 0x5205,
                    0x5C10,
                ]);
                self.store(addr, value);
            }
            69 => {
                let register = self.rng.pick(&[0, 1, 7, 12, 13, 13, 14, 15]);
                self.store(0x8000, register);
                self.store(0xA000, if register == 13 { value | 0x81 } else { value });
            }
            _ => {
                let addr = self.rng.pick(&[0x8000, 0xA000, 0xC000, 0xE000, 0xF000]);
                self.store(addr, value);
            }
        }
    }

    /// Code for the interrupt handlers: every IRQ source is acknowledged.
    fn acknowledge_irqs(&mut self) {
        self.absolute(0xAD, 0x4015);
        match self.mapper {
            4 => self.absolute(0x8D, 0xE000),
            5 => self.absolute(0xAD, 0x5204),
            69 => {
                self.store(0x8000, 13);
                self.store(0xA000, 0);
            }
            _ => {}
        }
    }

    fn block(&mut self) {
        let value = self.rng.byte();
        match self.rng.below(22) {
            0..=3 => {
                let addr = self.write_register();
                let dmc_start = addr == 0x4015 && self.dmc == Dmc::Never;
                self.store(addr, if dmc_start { value & 0x0F } else { value });
            }
            4 | 5 => {
                let addr = self.rng.pick(&READ_REGISTERS);
                let opcode = self.rng.pick(&[0xAD, 0x2C, 0x6D, 0xAE, 0xAF, 0x0C]);
                self.absolute(opcode, addr);
            }
            6 => {
                // Indexed, sometimes carrying from $1Fxx into the registers.
                self.bytes(&[0xA2, value, 0xA0, value ^ 0x07]); // LDX #, LDY #
                let bases = [0x1FF9, 0x2000, 0x1F80, 0x3F07, 0x5200, 0x4010];
                let base = self.rng.pick(self.without_dmc_target(&bases));
                let opcode = self.rng.pick(&[0xBD, 0xB9, 0x9D, 0x99, 0x1D, 0xFE, 0x3F]);
                self.absolute(opcode, base);
            }
            7 => {
                // Through a zero-page pointer at $20.
                let targets = [0x1FFE, 0x2002, 0x2000, 0x0300, 0x4015];
                let target = self.rng.pick(self.without_dmc_target(&targets));
                let [low, high] = u16::to_le_bytes(target);
                self.bytes(&[0xA9, low, 0x85, 0x20, 0xA9, high, 0x85, 0x21]);
                self.bytes(&[0xA0, value & 7, 0xA2, 0x05]);
                let access =
                    self.rng
                        .pick(&[[0xB1, 0x20], [0x91, 0x20], [0xA1, 0x1B], [0x81, 0x1B]]);
                self.bytes(&access);
            }
            8 => {
                // Read-modify-write of a register or RAM.
                let targets = [0x2007, 0x2002, 0x0310, 0x0010, 0x4015];
                let addr = self.rng.pick(self.without_dmc_target(&targets));
                let opcode = self.rng.pick(&[0xEE, 0xCE, 0x0E, 0x4E]);
                self.absolute(opcode, addr);
            }
            9 => {
                // Unstable stores, whose address depends on the value.
                self.bytes(&[0xA9, value, 0xA2, value | 0x41, 0xA0, 0xF3]);
                let base = self.rng.pick(&[0x3FF0, 0x1FF0, 0x03F0, 0x20F0]);
                let opcode = self.rng.pick(&[0x9C, 0x9E, 0x9F]);
                self.absolute(opcode, base);
            }
            10 | 11 => self.mapper_write(),
            12 => {
                let page = self.rng.pick(&[0x02, 0x02, 0x03, 0x20, 0x40, 0x50]);
                self.store(0x4014, page);
            }
            13 => {
                // Delay loop: LDX #; DEX; BNE.
                self.bytes(&[0xA2, value, 0xCA, 0xD0, 0xFD]);
            }
            14 | 15 => {
                // Turn NMI on and wait for the handler to count.
                self.store(0x2000, 0x80 | value);
                let waits: [&[u8]; 3] = [
                    // LDA $10; CMP $10; BEQ
                    &[0xA5, 0x10, 0xC5, 0x10, 0xF0, 0xFC],
                    // LDX $10; TXA; NOP; EOR $10; BEQ -6
                    &[0xA6, 0x10, 0x8A, 0xEA, 0x45, 0x10, 0xF0, 0xFA],
                    // LDA $0010; CMP $0010; CLC; BEQ
                    &[0xAD, 0x10, 0x00, 0xCD, 0x10, 0x00, 0x18, 0xF0, 0xFA],
                ];
                let wait = self.rng.pick(&waits);
                self.bytes(wait);
            }
            16 => {
                let opcode = self.rng.pick(&[0x58, 0x58, 0x78, 0x08, 0x18]);
                self.bytes(&[opcode]);
                if opcode == 0x08 {
                    self.bytes(&[0x28]); // PHP; PLP
                }
            }
            17 => {
                // Wait for vblank on $2002, at most 256 polls.
                self.bytes(&[0xA2, 0x00, 0xCA, 0xF0, 0x05]); // LDX #0; DEX; BEQ
                self.absolute(0x2C, 0x2002); // BIT
                self.bytes(&[0x10, 0xF8]); // BPL
            }
            18 => self.bytes(&[0x48, 0x68, 0xE6, 0x30]), // PHA; PLA; INC $30
            19 => {
                // Rendering on: most of the frame time should draw.
                self.store(0x2001, value | 0x18);
            }
            20 if self.dmc == Dmc::Allowed => {
                // A looping DMC sample.
                self.store(0x4010, 0x40 | (value & 0x8F));
                self.store(0x4013, value & 0x03);
                self.store(0x4015, 0x1F);
            }
            _ => {
                let addr = 0x0200 + u16::from(value);
                self.absolute(0x8D, addr);
                self.bytes(&[0x69, value]);
            }
        }
    }
}

/// An iNES ROM for `mapper` with a random program: every 8 KiB PRG bank holds
/// the same code, so bank switches never pull it away.
pub fn random_rom(mapper: u8, seed: u64, dmc: Dmc) -> Vec<u8> {
    let mut asm = Assembler {
        dmc,
        code: Vec::new(),
        rng: Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ u64::from(mapper) ^ 0x5DEE_CE66),
        mapper,
    };
    asm.bytes(&[0xA2, 0xFF, 0x9A]); // LDX #$FF; TXS
    if seed.is_multiple_of(2) {
        asm.store(0x4017, 0x40); // no APU frame IRQ
    }
    asm.draw_setup();
    let main = 0xE000 + asm.code.len() as u16;
    for _ in 0..120 {
        asm.block();
    }
    asm.absolute(0x4C, main);

    let nmi = 0xE000 + asm.code.len() as u16;
    asm.bytes(&[0xE6, NMI_COUNT as u8, 0x48]); // INC; PHA
    if seed.is_multiple_of(3) {
        asm.absolute(0x2C, 0x2002);
        asm.store(0x2005, seed as u8);
        asm.store(0x2005, 0);
    }
    asm.bytes(&[0x68, 0x40]); // PLA; RTI
    let irq = 0xE000 + asm.code.len() as u16;
    asm.bytes(&[0xE6, IRQ_COUNT as u8, 0x48]);
    asm.acknowledge_irqs();
    asm.bytes(&[0x68, 0x40]);

    let mut bank = vec![0xEA; BANK];
    bank[..asm.code.len()].copy_from_slice(&asm.code);
    for (slot, vector) in [nmi, 0xE000, irq].into_iter().enumerate() {
        bank[BANK - 6 + slot * 2..][..2].copy_from_slice(&vector.to_le_bytes());
    }

    let (prg_16k, chr_8k): (u8, u8) = if mapper == 0 { (2, 1) } else { (8, 4) };
    let mut rom = b"NES\x1A".to_vec();
    rom.extend([
        prg_16k,
        chr_8k,
        (mapper & 0x0F) << 4 | (seed as u8 & 1),
        mapper & 0xF0,
    ]);
    rom.extend([0; 8]);
    for _ in 0..usize::from(prg_16k) * 2 {
        rom.extend_from_slice(&bank);
    }
    rom.extend((0..usize::from(chr_8k) * 0x2000).map(|_| asm.rng.byte() & asm.rng.byte()));
    rom
}
