//! Audio Processing Unit (APU) model and sample generation.
//!
//! Implements pulse/triangle/noise/DMC channels, frame sequencer timing,
//! IRQ behavior, and mixed PCM sample generation for host playback.

use alloc::collections::VecDeque;

use serde::{Deserialize, Serialize};

use crate::constants::{AUDIO_CHUNK_SAMPLES, AUDIO_SAMPLE_RATE};

const CPU_CLOCK_HZ: u64 = 1_789_773;
const MAX_SAMPLE_AMPLITUDE: f32 = 11_500.0;
/// Backlog cap for undrained samples, in whole host frames.
///
/// Hosts drain exactly one [`AUDIO_CHUNK_SAMPLES`] chunk per rendered frame, so
/// this is a jitter cushion rather than a working buffer. It was previously one
/// full second (44,100 samples, ~176KB once the deque doubled), which is far
/// more latency than any host wants and the second-largest allocation in the
/// core.
const MAX_QUEUED_FRAMES: usize = 8;

/// Maximum samples retained before the oldest are dropped (~133ms).
const MAX_QUEUED_SAMPLES: usize = AUDIO_CHUNK_SAMPLES * MAX_QUEUED_FRAMES;
const HPF_90_R_Q16: i64 = 64_701;
const HPF_440_R_Q16: i64 = 61_554;
const LPF_14K_A_Q16: i64 = 56_619;
const SOFT_CLIP_KNEE: i64 = 28_000;
const SOFT_CLIP_RATIO_SHIFT: u32 = 2;

// Frame sequencer steps in CPU cycles after the sequencer (re)started
// (NTSC). The often-quoted 3728.5/7456.5/... figures are APU cycles, two
// CPU cycles each.
/// First quarter-frame clock.
const FRAME_STEP_1: u16 = 7_457;
/// Quarter- and half-frame clock.
const FRAME_STEP_2: u16 = 14_913;
/// Second quarter-frame clock.
const FRAME_STEP_3: u16 = 22_371;
/// 4-step mode: the frame IRQ flag is raised on this cycle and the next two.
const FRAME_STEP_4_IRQ: u16 = 29_828;
/// 4-step mode: quarter- and half-frame clock (IRQ flag raised too).
const FRAME_STEP_4: u16 = 29_829;
/// 4-step mode: last cycle of the sequence (IRQ flag raised), then it wraps.
const FRAME_STEP_4_END: u16 = 29_830;
/// 5-step mode: quarter- and half-frame clock.
const FRAME_STEP_5: u16 = 37_281;
/// 5-step mode: last cycle of the sequence, then it wraps.
const FRAME_STEP_5_END: u16 = 37_282;
/// CPU cycles from a `$4017` write to the sequencer reset when the write
/// lands on an even (APU "put") cycle; one more on an odd cycle.
const FRAME_WRITE_DELAY: u8 = 3;

const DUTY_TABLE: [[u8; 8]; 4] = [
    [0, 1, 0, 0, 0, 0, 0, 0], // 12.5%
    [0, 1, 1, 0, 0, 0, 0, 0], // 25%
    [0, 1, 1, 1, 1, 0, 0, 0], // 50%
    [1, 0, 0, 1, 1, 1, 1, 1], // 25% negated
];

const TRIANGLE_TABLE: [u8; 32] = [
    15, 14, 13, 12, 11, 10, 9, 8, 7, 6, 5, 4, 3, 2, 1, 0, 0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12,
    13, 14, 15,
];

const NOISE_PERIOD_TABLE: [u16; 16] = [
    4, 8, 16, 32, 64, 96, 128, 160, 202, 254, 380, 508, 762, 1_016, 2_034, 4_068,
];

const DMC_RATE_TABLE: [u16; 16] = [
    428, 380, 340, 320, 286, 254, 226, 214, 190, 160, 142, 128, 106, 84, 72, 54,
];

const LENGTH_TABLE: [u8; 32] = [
    10, 254, 20, 2, 40, 4, 80, 6, 160, 8, 60, 10, 14, 12, 26, 14, 12, 16, 24, 18, 48, 20, 96, 22,
    192, 24, 72, 26, 16, 28, 32, 30,
];

/// Advances a reload-on-zero down-counter (`counter == 0` reloads it from
/// `reload` and clocks the unit it drives, otherwise it decrements) by
/// `clocks` clocks at once. Returns how many reloads happened.
///
/// Equal to `clocks` single clocks: the first `counter` clocks only count
/// down, the next one reloads, and from then on every `reload + 1` clocks
/// reload once more.
fn advance_divider(counter: &mut u16, reload: u16, clocks: u64) -> u64 {
    let current = u64::from(*counter);
    if clocks <= current {
        // In range: `clocks <= current <= u16::MAX`.
        *counter = (current - clocks) as u16;
        return 0;
    }
    let rest = clocks - current - 1;
    let period = u64::from(reload) + 1;
    // In range: the remainder is below `period`, so this is in `0..=reload`.
    *counter = (u64::from(reload) - rest % period) as u16;
    1 + rest / period
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
/// DMC DMA fetch request produced by the APU.
pub struct DmcDmaRequest {
    /// CPU address to fetch sample byte from.
    pub addr: u16,
    /// CPU cycles to stall while performing the fetch.
    pub stall_cycles: u16,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
struct PulseChannel {
    is_pulse1: bool,
    enabled: bool,
    control: u8,
    sweep_enabled: bool,
    sweep_period: u8,
    sweep_negate: bool,
    sweep_shift: u8,
    sweep_divider: u8,
    sweep_reload: bool,
    timer_reload: u16,
    timer_counter: u16,
    duty_step: u8,
    length_counter: u8,
    envelope_start: bool,
    envelope_divider: u8,
    envelope_decay: u8,
}

impl PulseChannel {
    fn new(is_pulse1: bool) -> Self {
        Self {
            is_pulse1,
            enabled: false,
            control: 0x30,
            sweep_enabled: false,
            sweep_period: 0,
            sweep_negate: false,
            sweep_shift: 0,
            sweep_divider: 0,
            sweep_reload: false,
            timer_reload: 0,
            timer_counter: 0,
            duty_step: 0,
            length_counter: 0,
            envelope_start: true,
            envelope_divider: 0,
            envelope_decay: 15,
        }
    }

    fn boot_tone() -> Self {
        let mut channel = Self::new(true);
        channel.enabled = true;
        channel.control = 0x9F; // duty=2, constant volume=15
        channel.timer_reload = 0x80;
        channel.timer_counter = channel.timer_reload;
        channel.length_counter = LENGTH_TABLE[10];
        channel.envelope_decay = 15;
        channel
    }

    fn set_enabled(&mut self, enabled: bool) {
        self.enabled = enabled;
        if !enabled {
            self.length_counter = 0;
        }
    }

    fn write_control(&mut self, value: u8) {
        self.control = value;
    }

    fn write_sweep(&mut self, value: u8) {
        self.sweep_enabled = value & 0x80 != 0;
        self.sweep_period = (value >> 4) & 0x07;
        self.sweep_negate = value & 0x08 != 0;
        self.sweep_shift = value & 0x07;
        self.sweep_reload = true;
    }

    fn write_timer_low(&mut self, value: u8) {
        self.timer_reload = (self.timer_reload & 0x0700) | u16::from(value);
    }

    fn write_timer_high(&mut self, value: u8) {
        self.timer_reload = (self.timer_reload & 0x00FF) | (u16::from(value & 0x07) << 8);
        if self.enabled {
            self.length_counter = LENGTH_TABLE[((value >> 3) & 0x1F) as usize];
        }
        self.duty_step = 0;
        self.envelope_start = true;
    }

    fn clock_timer(&mut self) {
        if self.timer_counter == 0 {
            self.timer_counter = self.timer_reload;
            self.duty_step = (self.duty_step + 1) & 0x07;
        } else {
            self.timer_counter = self.timer_counter.saturating_sub(1);
        }
    }

    /// `clocks` calls of [`Self::clock_timer`].
    fn clock_timer_by(&mut self, clocks: u64) {
        let steps = advance_divider(&mut self.timer_counter, self.timer_reload, clocks);
        // In range: masked to the 8-step duty sequence.
        self.duty_step = ((u64::from(self.duty_step) + steps) & 0x07) as u8;
    }

    fn clock_quarter_frame(&mut self) {
        if self.envelope_start {
            self.envelope_start = false;
            self.envelope_decay = 15;
            self.envelope_divider = self.envelope_period();
            return;
        }

        if self.envelope_divider == 0 {
            self.envelope_divider = self.envelope_period();
            if self.envelope_decay == 0 {
                if self.length_halt() {
                    self.envelope_decay = 15;
                }
            } else {
                self.envelope_decay = self.envelope_decay.saturating_sub(1);
            }
            return;
        }

        self.envelope_divider = self.envelope_divider.saturating_sub(1);
    }

    fn clock_half_frame(&mut self) {
        if !self.length_halt() && self.length_counter > 0 {
            self.length_counter = self.length_counter.saturating_sub(1);
        }
        self.clock_sweep();
    }

    fn output(&self) -> u8 {
        if self.length_counter == 0 || self.sweep_muted() {
            return 0;
        }
        let duty = usize::from((self.control >> 6) & 0x03);
        let step = usize::from(self.duty_step);
        if DUTY_TABLE[duty][step] == 0 {
            0
        } else {
            self.volume()
        }
    }

    fn length_counter(&self) -> u8 {
        self.length_counter
    }

    fn length_halt(&self) -> bool {
        self.control & 0x20 != 0
    }

    fn envelope_period(&self) -> u8 {
        self.control & 0x0F
    }

    fn volume(&self) -> u8 {
        if self.control & 0x10 != 0 {
            self.control & 0x0F
        } else {
            self.envelope_decay
        }
    }

    fn clock_sweep(&mut self) {
        let target = self.sweep_target_period();
        let mute = self.sweep_mute_for_target(target);

        if self.sweep_divider == 0 {
            if self.sweep_enabled && self.sweep_shift > 0 && !mute {
                self.timer_reload = target as u16;
            }
            self.sweep_divider = self.sweep_period;
        } else {
            self.sweep_divider = self.sweep_divider.saturating_sub(1);
        }

        if self.sweep_reload {
            self.sweep_divider = self.sweep_period;
            self.sweep_reload = false;
        }
    }

    fn sweep_target_period(&self) -> i32 {
        let period = i32::from(self.timer_reload);
        let delta = period >> self.sweep_shift;
        if self.sweep_negate {
            period - delta - if self.is_pulse1 { 1 } else { 0 }
        } else {
            period + delta
        }
    }

    fn sweep_muted(&self) -> bool {
        self.sweep_mute_for_target(self.sweep_target_period())
    }

    fn sweep_mute_for_target(&self, target: i32) -> bool {
        self.timer_reload < 8 || !(0..=0x7FF).contains(&target)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
struct TriangleChannel {
    enabled: bool,
    control: u8,
    linear_reload_value: u8,
    linear_counter: u8,
    linear_reload_flag: bool,
    timer_reload: u16,
    timer_counter: u16,
    sequence_step: u8,
    length_counter: u8,
}

impl TriangleChannel {
    fn new() -> Self {
        Self {
            enabled: false,
            control: 0x80,
            linear_reload_value: 0,
            linear_counter: 0,
            linear_reload_flag: false,
            timer_reload: 0,
            timer_counter: 0,
            sequence_step: 0,
            length_counter: 0,
        }
    }

    fn set_enabled(&mut self, enabled: bool) {
        self.enabled = enabled;
        if !enabled {
            self.length_counter = 0;
        }
    }

    fn write_linear_control(&mut self, value: u8) {
        self.control = value;
        self.linear_reload_value = value & 0x7F;
    }

    fn write_timer_low(&mut self, value: u8) {
        self.timer_reload = (self.timer_reload & 0x0700) | u16::from(value);
    }

    fn write_timer_high(&mut self, value: u8) {
        self.timer_reload = (self.timer_reload & 0x00FF) | (u16::from(value & 0x07) << 8);
        if self.enabled {
            self.length_counter = LENGTH_TABLE[((value >> 3) & 0x1F) as usize];
        }
        self.linear_reload_flag = true;
    }

    fn clock_timer(&mut self) {
        if self.timer_counter == 0 {
            self.timer_counter = self.timer_reload;
            if self.length_counter > 0 && self.linear_counter > 0 && self.timer_reload >= 2 {
                self.sequence_step = (self.sequence_step + 1) & 0x1F;
            }
        } else {
            self.timer_counter = self.timer_counter.saturating_sub(1);
        }
    }

    /// `clocks` calls of [`Self::clock_timer`]. The sequencer gate reads
    /// only state that a timer clock does not change, so it holds for all.
    fn clock_timer_by(&mut self, clocks: u64) {
        let steps = advance_divider(&mut self.timer_counter, self.timer_reload, clocks);
        if self.length_counter > 0 && self.linear_counter > 0 && self.timer_reload >= 2 {
            // In range: masked to the 32-step sequence.
            self.sequence_step = ((u64::from(self.sequence_step) + steps) & 0x1F) as u8;
        }
    }

    fn clock_quarter_frame(&mut self) {
        if self.linear_reload_flag {
            self.linear_counter = self.linear_reload_value;
        } else if self.linear_counter > 0 {
            self.linear_counter = self.linear_counter.saturating_sub(1);
        }

        if !self.length_halt() {
            self.linear_reload_flag = false;
        }
    }

    fn clock_half_frame(&mut self) {
        if !self.length_halt() && self.length_counter > 0 {
            self.length_counter = self.length_counter.saturating_sub(1);
        }
    }

    fn output(&self) -> u8 {
        if self.length_counter == 0 || self.linear_counter == 0 || self.timer_reload < 2 {
            0
        } else {
            TRIANGLE_TABLE[usize::from(self.sequence_step)]
        }
    }

    fn length_counter(&self) -> u8 {
        self.length_counter
    }

    fn length_halt(&self) -> bool {
        self.control & 0x80 != 0
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
struct NoiseChannel {
    enabled: bool,
    control: u8,
    mode: bool,
    period_index: u8,
    timer_reload: u16,
    timer_counter: u16,
    length_counter: u8,
    shift_register: u16,
    envelope_start: bool,
    envelope_divider: u8,
    envelope_decay: u8,
}

impl NoiseChannel {
    fn new() -> Self {
        Self {
            enabled: false,
            control: 0x30,
            mode: false,
            period_index: 0,
            timer_reload: NOISE_PERIOD_TABLE[0],
            timer_counter: NOISE_PERIOD_TABLE[0],
            length_counter: 0,
            shift_register: 1,
            envelope_start: true,
            envelope_divider: 0,
            envelope_decay: 15,
        }
    }

    fn set_enabled(&mut self, enabled: bool) {
        self.enabled = enabled;
        if !enabled {
            self.length_counter = 0;
        }
    }

    fn write_control(&mut self, value: u8) {
        self.control = value;
    }

    fn write_period(&mut self, value: u8) {
        self.mode = value & 0x80 != 0;
        self.period_index = value & 0x0F;
        self.timer_reload = NOISE_PERIOD_TABLE[usize::from(self.period_index)];
    }

    fn write_length(&mut self, value: u8) {
        if self.enabled {
            self.length_counter = LENGTH_TABLE[((value >> 3) & 0x1F) as usize];
        }
        self.envelope_start = true;
    }

    fn clock_timer(&mut self) {
        if self.timer_counter == 0 {
            self.timer_counter = self.timer_reload;
            self.clock_shift_register();
        } else {
            self.timer_counter = self.timer_counter.saturating_sub(1);
        }
    }

    /// `clocks` calls of [`Self::clock_timer`].
    fn clock_timer_by(&mut self, clocks: u64) {
        let steps = advance_divider(&mut self.timer_counter, self.timer_reload, clocks);
        for _ in 0..steps {
            self.clock_shift_register();
        }
    }

    fn clock_shift_register(&mut self) {
        let tap = if self.mode { 6 } else { 1 };
        let feedback = (self.shift_register & 0x0001) ^ ((self.shift_register >> tap) & 0x0001);
        self.shift_register >>= 1;
        self.shift_register |= feedback << 14;
    }

    fn clock_quarter_frame(&mut self) {
        if self.envelope_start {
            self.envelope_start = false;
            self.envelope_decay = 15;
            self.envelope_divider = self.envelope_period();
            return;
        }

        if self.envelope_divider == 0 {
            self.envelope_divider = self.envelope_period();
            if self.envelope_decay == 0 {
                if self.length_halt() {
                    self.envelope_decay = 15;
                }
            } else {
                self.envelope_decay = self.envelope_decay.saturating_sub(1);
            }
            return;
        }

        self.envelope_divider = self.envelope_divider.saturating_sub(1);
    }

    fn clock_half_frame(&mut self) {
        if !self.length_halt() && self.length_counter > 0 {
            self.length_counter = self.length_counter.saturating_sub(1);
        }
    }

    fn output(&self) -> u8 {
        if self.length_counter == 0 || self.shift_register & 0x0001 != 0 {
            0
        } else {
            self.volume()
        }
    }

    fn length_counter(&self) -> u8 {
        self.length_counter
    }

    fn length_halt(&self) -> bool {
        self.control & 0x20 != 0
    }

    fn envelope_period(&self) -> u8 {
        self.control & 0x0F
    }

    fn volume(&self) -> u8 {
        if self.control & 0x10 != 0 {
            self.control & 0x0F
        } else {
            self.envelope_decay
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
struct DmcChannel {
    enabled: bool,
    irq_enabled: bool,
    loop_flag: bool,
    rate_index: u8,
    output_level: u8,
    sample_addr_reg: u8,
    sample_len_reg: u8,
    current_addr: u16,
    bytes_remaining: u16,
    sample_buffer: Option<u8>,
    shift_register: u8,
    bits_remaining: u8,
    silence: bool,
    timer_counter: u16,
    dma_pending: bool,
    irq_pending: bool,
    fetch_count: u64,
}

impl DmcChannel {
    fn new() -> Self {
        Self {
            enabled: false,
            irq_enabled: false,
            loop_flag: false,
            rate_index: 0,
            output_level: 0,
            sample_addr_reg: 0,
            sample_len_reg: 0,
            current_addr: 0xC000,
            bytes_remaining: 0,
            sample_buffer: None,
            shift_register: 0,
            bits_remaining: 8,
            silence: true,
            timer_counter: DMC_RATE_TABLE[0].saturating_sub(1),
            dma_pending: false,
            irq_pending: false,
            fetch_count: 0,
        }
    }

    fn write_control(&mut self, value: u8) {
        self.irq_enabled = value & 0x80 != 0;
        self.loop_flag = value & 0x40 != 0;
        self.rate_index = value & 0x0F;
        if !self.irq_enabled {
            self.irq_pending = false;
        }
    }

    fn write_direct_load(&mut self, value: u8) {
        self.output_level = value & 0x7F;
    }

    fn write_sample_addr(&mut self, value: u8) {
        self.sample_addr_reg = value;
    }

    fn write_sample_len(&mut self, value: u8) {
        self.sample_len_reg = value;
    }

    fn write_status_enable(&mut self, enabled: bool) {
        self.enabled = enabled;
        self.irq_pending = false;
        if enabled {
            if self.bytes_remaining == 0 {
                self.restart_sample();
            }
        } else {
            self.dma_pending = false;
            self.bytes_remaining = 0;
        }
    }

    fn load_sample(&mut self, sample: u8) {
        self.sample_buffer = Some(sample);
        self.complete_pending_fetch();
    }

    fn step_timer(&mut self) -> Option<DmcDmaRequest> {
        if self.timer_counter == 0 {
            self.timer_counter = self.rate_period_counter();
            self.clock_output();
        } else {
            self.timer_counter = self.timer_counter.saturating_sub(1);
        }

        if !self.dma_pending && self.sample_buffer.is_none() && self.bytes_remaining > 0 {
            self.dma_pending = true;
            let request = DmcDmaRequest {
                addr: self.current_addr,
                stall_cycles: 4,
            };
            self.fetch_count = self.fetch_count.saturating_add(1);
            return Some(request);
        }

        None
    }

    /// How many of the next cycles [`Self::step_timer`] request no DMA.
    ///
    /// With no sample bytes left it never requests one. Otherwise, while
    /// the buffer holds a byte, the request comes on the output clock that
    /// empties the shift register and takes the byte: the
    /// `bits_remaining`-th timer expiry from now, `timer_counter + 1`
    /// cycles away and then one every `rate_period` cycles.
    fn fetch_quiet_cycles(&self) -> u64 {
        if self.bytes_remaining == 0 {
            return u64::MAX;
        }
        if self.dma_pending || self.sample_buffer.is_none() {
            return 0;
        }
        u64::from(self.timer_counter)
            + u64::from(self.bits_remaining.saturating_sub(1)) * u64::from(self.rate_period())
    }

    /// How many of the next cycles [`Self::step_timer`] would only count
    /// its timer down: no output clock and no DMA request.
    fn quiet_cycles(&self) -> u64 {
        if !self.dma_pending && self.sample_buffer.is_none() && self.bytes_remaining > 0 {
            0
        } else {
            u64::from(self.timer_counter)
        }
    }

    fn clock_output(&mut self) {
        if !self.silence {
            if self.shift_register & 1 != 0 {
                if self.output_level <= 125 {
                    self.output_level = self.output_level.saturating_add(2);
                }
            } else if self.output_level >= 2 {
                self.output_level = self.output_level.saturating_sub(2);
            }
        }

        self.shift_register >>= 1;
        self.bits_remaining = self.bits_remaining.saturating_sub(1);
        if self.bits_remaining == 0 {
            self.bits_remaining = 8;
            if let Some(sample) = self.sample_buffer.take() {
                self.shift_register = sample;
                self.silence = false;
            } else {
                self.silence = true;
            }
        }
    }

    fn restart_sample(&mut self) {
        self.current_addr = 0xC000 | (u16::from(self.sample_addr_reg) << 6);
        self.bytes_remaining = (u16::from(self.sample_len_reg) << 4) | 1;
    }

    fn complete_pending_fetch(&mut self) {
        if !self.dma_pending {
            return;
        }
        self.dma_pending = false;
        self.current_addr = if self.current_addr == 0xFFFF {
            0x8000
        } else {
            self.current_addr.wrapping_add(1)
        };
        self.bytes_remaining = self.bytes_remaining.saturating_sub(1);
        if self.bytes_remaining == 0 {
            if self.loop_flag {
                self.restart_sample();
            } else if self.irq_enabled {
                self.irq_pending = true;
            }
        }
    }

    fn rate_period(&self) -> u16 {
        DMC_RATE_TABLE[usize::from(self.rate_index)]
    }

    fn rate_period_counter(&self) -> u16 {
        self.rate_period().saturating_sub(1)
    }

    fn output(&self) -> u8 {
        self.output_level
    }

    fn active(&self) -> bool {
        self.bytes_remaining > 0
    }

    fn irq_pending(&self) -> bool {
        self.irq_pending
    }

    fn clear_irq(&mut self) {
        self.irq_pending = false;
    }

    fn bytes_remaining(&self) -> u16 {
        self.bytes_remaining
    }

    fn fetch_count(&self) -> u64 {
        self.fetch_count
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
/// Serializable APU snapshot.
///
/// **Performance optimization:** The `samples` field uses `VecDeque<i16>` instead of `Vec<i16>`
/// to match `Apu`'s internal storage exactly. This avoids an expensive `Vec::from()` allocation
/// and underlying buffer rotation (to make the ring buffer contiguous) on every snapshot.
/// The APU channel structs (`PulseChannel`, `TriangleChannel`, etc.) derive `Copy` rather than
/// relying on `.clone()` since they contain only scalar primitives, replacing deep clones with
/// fast memcpys.
pub struct ApuSnapshot {
    cpu_cycles: u64,
    frame_cycle: u16,
    quarter_frame_ticks: u64,
    half_frame_ticks: u64,
    frame_irq_pending: bool,
    frame_irq_inhibit: bool,
    frame_mode_5: bool,
    /// Value of a `$4017` write that has not reset the sequencer yet.
    #[serde(default)]
    frame_write_value: u8,
    /// CPU cycles until `frame_write_value` takes effect (0: none pending).
    #[serde(default)]
    frame_write_delay: u8,
    pulse1: PulseChannel,
    pulse2: PulseChannel,
    triangle: TriangleChannel,
    noise: NoiseChannel,
    dmc: DmcChannel,
    sample_accumulator: u64,
    hp90_prev_out_q16: i64,
    hp90_prev_in_q16: i64,
    hp440_prev_out_q16: i64,
    hp440_prev_in_q16: i64,
    lp14k_prev_out_q16: i64,
    samples: alloc::collections::VecDeque<i16>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
/// Runtime APU state and channel graph.
pub struct Apu {
    cpu_cycles: u64,
    frame_cycle: u16,
    quarter_frame_ticks: u64,
    half_frame_ticks: u64,
    frame_irq_pending: bool,
    frame_irq_inhibit: bool,
    frame_mode_5: bool,
    /// Value of a `$4017` write that has not reset the sequencer yet.
    frame_write_value: u8,
    /// CPU cycles until `frame_write_value` takes effect (0: none pending).
    frame_write_delay: u8,
    pulse1: PulseChannel,
    pulse2: PulseChannel,
    triangle: TriangleChannel,
    noise: NoiseChannel,
    dmc: DmcChannel,
    sample_accumulator: u64,
    hp90_prev_out_q16: i64,
    hp90_prev_in_q16: i64,
    hp440_prev_out_q16: i64,
    hp440_prev_in_q16: i64,
    lp14k_prev_out_q16: i64,
    samples: VecDeque<i16>,
}

impl Apu {
    /// Creates a power-on initialized APU.
    ///
    /// The APU runs one CPU cycle ahead of the PPU: within a CPU cycle it
    /// steps before the CPU's bus access, so a `$4015` read or `$40xx` write
    /// on cycle `c` sees the APU after cycle `c`, and the CPU's IRQ poll on
    /// `c` sees the same state (ADR 0013). The core steps it in lockstep
    /// with the PPU, so the lead is this one step at power-on.
    #[must_use]
    pub fn new() -> Self {
        let mut apu = Self {
            cpu_cycles: 0,
            frame_cycle: 0,
            quarter_frame_ticks: 0,
            half_frame_ticks: 0,
            frame_irq_pending: false,
            frame_irq_inhibit: false,
            frame_mode_5: false,
            frame_write_value: 0,
            frame_write_delay: 0,
            pulse1: PulseChannel::boot_tone(),
            pulse2: PulseChannel::new(false),
            triangle: TriangleChannel::new(),
            noise: NoiseChannel::new(),
            dmc: DmcChannel::new(),
            sample_accumulator: 0,
            hp90_prev_out_q16: 0,
            hp90_prev_in_q16: 0,
            hp440_prev_out_q16: 0,
            hp440_prev_in_q16: 0,
            lp14k_prev_out_q16: 0,
            // One extra slot: a sample is pushed before the cap is enforced.
            samples: VecDeque::with_capacity(MAX_QUEUED_SAMPLES + 1),
        };
        // The lead: see above.
        let _ = apu.step_cpu_cycle(false);
        apu
    }

    /// Resets the APU to power-on state.
    pub fn reset(&mut self) {
        *self = Self::new();
    }

    /// Captures full APU snapshot.
    #[must_use]
    pub fn snapshot(&self) -> ApuSnapshot {
        ApuSnapshot {
            cpu_cycles: self.cpu_cycles,
            frame_cycle: self.frame_cycle,
            quarter_frame_ticks: self.quarter_frame_ticks,
            half_frame_ticks: self.half_frame_ticks,
            frame_irq_pending: self.frame_irq_pending,
            frame_irq_inhibit: self.frame_irq_inhibit,
            frame_mode_5: self.frame_mode_5,
            frame_write_value: self.frame_write_value,
            frame_write_delay: self.frame_write_delay,
            pulse1: self.pulse1,
            pulse2: self.pulse2,
            triangle: self.triangle,
            noise: self.noise,
            dmc: self.dmc,
            sample_accumulator: self.sample_accumulator,
            hp90_prev_out_q16: self.hp90_prev_out_q16,
            hp90_prev_in_q16: self.hp90_prev_in_q16,
            hp440_prev_out_q16: self.hp440_prev_out_q16,
            hp440_prev_in_q16: self.hp440_prev_in_q16,
            lp14k_prev_out_q16: self.lp14k_prev_out_q16,
            samples: self.samples.clone(),
        }
    }

    /// Restores APU from snapshot.
    pub fn restore(&mut self, snapshot: ApuSnapshot) {
        self.cpu_cycles = snapshot.cpu_cycles;
        self.frame_cycle = snapshot.frame_cycle;
        self.quarter_frame_ticks = snapshot.quarter_frame_ticks;
        self.half_frame_ticks = snapshot.half_frame_ticks;
        self.frame_irq_pending = snapshot.frame_irq_pending;
        self.frame_irq_inhibit = snapshot.frame_irq_inhibit;
        self.frame_mode_5 = snapshot.frame_mode_5;
        self.frame_write_value = snapshot.frame_write_value;
        self.frame_write_delay = snapshot.frame_write_delay;
        self.pulse1 = snapshot.pulse1;
        self.pulse2 = snapshot.pulse2;
        self.triangle = snapshot.triangle;
        self.noise = snapshot.noise;
        self.dmc = snapshot.dmc;
        self.sample_accumulator = snapshot.sample_accumulator;
        self.hp90_prev_out_q16 = snapshot.hp90_prev_out_q16;
        self.hp90_prev_in_q16 = snapshot.hp90_prev_in_q16;
        self.hp440_prev_out_q16 = snapshot.hp440_prev_out_q16;
        self.hp440_prev_in_q16 = snapshot.hp440_prev_in_q16;
        self.lp14k_prev_out_q16 = snapshot.lp14k_prev_out_q16;
        self.samples = snapshot.samples;
    }

    /// Writes an APU/MMIO register (`$4000-$4017`).
    pub fn write_register(&mut self, addr: u16, value: u8) {
        match addr {
            0x4000 => self.pulse1.write_control(value),
            0x4001 => self.pulse1.write_sweep(value),
            0x4002 => self.pulse1.write_timer_low(value),
            0x4003 => self.pulse1.write_timer_high(value),
            0x4004 => self.pulse2.write_control(value),
            0x4005 => self.pulse2.write_sweep(value),
            0x4006 => self.pulse2.write_timer_low(value),
            0x4007 => self.pulse2.write_timer_high(value),
            0x4008 => self.triangle.write_linear_control(value),
            0x400A => self.triangle.write_timer_low(value),
            0x400B => self.triangle.write_timer_high(value),
            0x400C => self.noise.write_control(value),
            0x400E => self.noise.write_period(value),
            0x400F => self.noise.write_length(value),
            0x4010 => self.dmc.write_control(value),
            0x4011 => self.dmc.write_direct_load(value),
            0x4012 => self.dmc.write_sample_addr(value),
            0x4013 => self.dmc.write_sample_len(value),
            0x4015 => self.write_status(value),
            0x4017 => self.write_frame_counter(value),
            _ => {}
        }
    }

    /// Steps one CPU cycle worth of APU timing.
    ///
    /// Returns an optional DMC DMA request that the host/core must service.
    pub fn step_cpu_cycle(&mut self, paused: bool) -> Option<DmcDmaRequest> {
        self.cpu_cycles = self.cpu_cycles.saturating_add(1);
        self.frame_cycle = self.frame_cycle.saturating_add(1);

        self.clock_frame_sequencer();
        let dmc_request = self.clock_timers();

        self.sample_accumulator = self
            .sample_accumulator
            .saturating_add(u64::from(AUDIO_SAMPLE_RATE));
        // Only ~1 in 40 CPU cycles emits a sample, so mix lazily: the mixer is
        // a pure read of channel state, and nothing below changes that state.
        while self.sample_accumulator >= CPU_CLOCK_HZ {
            self.sample_accumulator -= CPU_CLOCK_HZ;
            let raw_sample = self.raw_mixed_sample(paused);
            let filtered_sample = self.apply_output_filters(raw_sample);
            self.samples.push_back(filtered_sample);
            if self.samples.len() > MAX_QUEUED_SAMPLES {
                let _ = self.samples.pop_front();
            }
        }

        dmc_request
    }

    /// Steps up to `max_cycles` CPU cycles, stopping early right after a
    /// cycle that requests a DMC DMA. Returns the cycles run and that
    /// request.
    ///
    /// Equal to calling [`Self::step_cpu_cycle`] once per cycle (ADR 0017):
    /// runs of cycles on which nothing but the channel timers moves (no
    /// frame-sequencer step, `$4017` delay, DMC output clock or DMA
    /// request, or output sample) are advanced in closed form, and every
    /// other cycle runs through `step_cpu_cycle` itself.
    pub fn step_cycles(&mut self, max_cycles: u64, paused: bool) -> (u64, Option<DmcDmaRequest>) {
        let mut ran = 0_u64;
        while ran < max_cycles {
            let quiet = self.quiet_cycles().min(max_cycles - ran);
            if quiet > 0 {
                self.advance_quiet_cycles(quiet);
                ran += quiet;
                if ran == max_cycles {
                    break;
                }
            }
            ran += 1;
            if let Some(request) = self.step_cpu_cycle(paused) {
                return (ran, Some(request));
            }
        }
        (ran, None)
    }

    /// How many of the next CPU cycles leave everything the CPU can see
    /// unchanged while no APU register is touched: [`Self::peek_status`]
    /// and [`Self::irq_pending`] stay as they are and no DMC DMA is
    /// requested. Capped at one frame-sequencer period.
    ///
    /// The core runs that many cycles' worth of instructions before it
    /// steps the APU at all (ADR 0017): only the frame sequencer (length
    /// counters, frame IRQ), a pending `$4017` write and the DMC's next
    /// sample fetch (`$4015` bit 4, DMC IRQ) change what is visible.
    #[must_use]
    pub fn observable_quiet_cycles(&self) -> u64 {
        const CAP: u64 = FRAME_STEP_5_END as u64;
        if self.frame_write_delay > 0 {
            return 0;
        }
        self.frame_sequencer_quiet_cycles()
            .min(self.dmc.fetch_quiet_cycles())
            .min(CAP)
    }

    /// How many of the next CPU cycles only move the channel timers (see
    /// [`Self::step_cycles`]).
    fn quiet_cycles(&self) -> u64 {
        if self.frame_write_delay > 0 {
            return 0;
        }
        // Cycles before the next output sample: cycle `i` emits one once
        // `accumulator + i * rate` reaches the CPU clock.
        let Some(sample_room) = (CPU_CLOCK_HZ - 1).checked_sub(self.sample_accumulator) else {
            return 0;
        };
        let sample_quiet = sample_room / u64::from(AUDIO_SAMPLE_RATE);
        sample_quiet
            .min(self.frame_sequencer_quiet_cycles())
            .min(self.dmc.quiet_cycles())
    }

    /// Cycles before the frame sequencer's next step: the cycle whose
    /// incremented `frame_cycle` hits a step in
    /// [`Self::clock_frame_sequencer`].
    fn frame_sequencer_quiet_cycles(&self) -> u64 {
        const STEPS_4: [u16; 4] = [FRAME_STEP_1, FRAME_STEP_2, FRAME_STEP_3, FRAME_STEP_4_IRQ];
        const STEPS_5: [u16; 5] = [
            FRAME_STEP_1,
            FRAME_STEP_2,
            FRAME_STEP_3,
            FRAME_STEP_5,
            FRAME_STEP_5_END,
        ];
        let steps: &[u16] = if self.frame_mode_5 {
            &STEPS_5
        } else {
            &STEPS_4
        };
        let next_4_step_end =
            !self.frame_mode_5 && (FRAME_STEP_4_IRQ..FRAME_STEP_4_END).contains(&self.frame_cycle);
        if next_4_step_end {
            return 0;
        }
        steps
            .iter()
            .find(|&&step| step > self.frame_cycle)
            .map_or(u64::MAX, |&step| u64::from(step - self.frame_cycle - 1))
    }

    /// `cycles` quiet cycles of [`Self::step_cpu_cycle`] in closed form.
    fn advance_quiet_cycles(&mut self, cycles: u64) {
        let start = self.cpu_cycles;
        self.cpu_cycles = self.cpu_cycles.saturating_add(cycles);
        // In range: quiet runs end before the next output sample, so they
        // are at most `CPU_CLOCK_HZ / AUDIO_SAMPLE_RATE` (~40) cycles long.
        self.frame_cycle = self.frame_cycle.saturating_add(cycles as u16);
        self.triangle.clock_timer_by(cycles);
        // Pulse and noise timers tick on even CPU cycles: count the even
        // values among `start + 1 ..= start + cycles`.
        let even_cycles = self.cpu_cycles / 2 - start / 2;
        self.pulse1.clock_timer_by(even_cycles);
        self.pulse2.clock_timer_by(even_cycles);
        self.noise.clock_timer_by(even_cycles);
        // In range: callers pass at most the DMC timer's counter.
        self.dmc.timer_counter -= cycles as u16;
        self.sample_accumulator = self
            .sample_accumulator
            .saturating_add(cycles * u64::from(AUDIO_SAMPLE_RATE));
    }

    /// Loads one fetched DMC sample byte.
    pub fn load_dmc_sample(&mut self, sample: u8) {
        self.dmc.load_sample(sample);
    }

    /// Fills exactly `buffer.len()` PCM samples into the provided buffer.
    ///
    /// If insufficient samples are queued, the APU will keep stepping until
    /// enough samples are generated.
    pub fn fill_samples(&mut self, buffer: &mut [i16], paused: bool) {
        let mut idx = 0;
        let count = buffer.len();
        while idx < count {
            if let Some(sample) = self.samples.pop_front() {
                buffer[idx] = sample;
                idx += 1;
                continue;
            }
            let _ = self.step_cpu_cycle(paused);
        }
    }

    /// Reads status register with side-effects (clears frame IRQ latch).
    #[must_use]
    pub fn read_status(&mut self) -> u8 {
        let status = self.peek_status();
        self.frame_irq_pending = false;
        status
    }

    /// Reads status register without side-effects.
    #[must_use]
    pub fn peek_status(&self) -> u8 {
        let mut status = 0_u8;
        if self.pulse1.length_counter() > 0 {
            status |= 0x01;
        }
        if self.pulse2.length_counter() > 0 {
            status |= 0x02;
        }
        if self.triangle.length_counter() > 0 {
            status |= 0x04;
        }
        if self.noise.length_counter() > 0 {
            status |= 0x08;
        }
        if self.dmc.active() {
            status |= 0x10;
        }
        if self.frame_irq_pending {
            status |= 0x40;
        }
        if self.dmc.irq_pending() {
            status |= 0x80;
        }
        status
    }

    /// Returns total APU CPU-cycle ticks.
    #[must_use]
    pub fn total_cycles(&self) -> u64 {
        self.cpu_cycles
    }

    /// Returns frame-sequencer quarter-frame tick count.
    #[must_use]
    pub fn quarter_frame_ticks(&self) -> u64 {
        self.quarter_frame_ticks
    }

    /// Returns frame-sequencer half-frame tick count.
    #[must_use]
    pub fn half_frame_ticks(&self) -> u64 {
        self.half_frame_ticks
    }

    /// Whether the APU IRQ line could rise within the next `cycles` CPU
    /// cycles if the CPU touches no APU register meanwhile.
    ///
    /// Conservative: `false` means it certainly stays as it is, `true` only
    /// that it might. The core uses it to skip the mid-instruction IRQ poll
    /// split when nothing can change (see ADR 0010).
    #[must_use]
    pub fn irq_may_rise_within(&self, cycles: u8) -> bool {
        let frame_irq = !self.frame_mode_5
            && !self.frame_irq_inhibit
            && self.frame_cycle.saturating_add(u16::from(cycles)) >= FRAME_STEP_4_IRQ;
        // A DMC IRQ rises when the last sample byte is fetched, and just
        // after `$4015` starts a sample one instruction can see two fetches.
        let dmc_irq = self.dmc.irq_enabled && self.dmc.bytes_remaining <= 2;
        frame_irq || dmc_irq
    }

    /// Returns combined frame IRQ or DMC IRQ pending state.
    #[must_use]
    pub fn irq_pending(&self) -> bool {
        self.frame_irq_pending || self.dmc.irq_pending()
    }

    /// Returns DMC IRQ pending state.
    #[must_use]
    pub fn dmc_irq_pending(&self) -> bool {
        self.dmc.irq_pending()
    }

    /// Returns remaining bytes in active DMC sample playback.
    #[must_use]
    pub fn dmc_bytes_remaining(&self) -> u16 {
        self.dmc.bytes_remaining()
    }

    /// Returns total DMC fetch request count.
    #[must_use]
    pub fn dmc_fetch_count(&self) -> u64 {
        self.dmc.fetch_count()
    }

    /// Returns `(pulse1_timer_reload, pulse2_timer_reload)`.
    #[must_use]
    pub fn pulse_timer_reloads(&self) -> (u16, u16) {
        (self.pulse1.timer_reload, self.pulse2.timer_reload)
    }

    fn write_status(&mut self, value: u8) {
        self.pulse1.set_enabled(value & 0x01 != 0);
        self.pulse2.set_enabled(value & 0x02 != 0);
        self.triangle.set_enabled(value & 0x04 != 0);
        self.noise.set_enabled(value & 0x08 != 0);
        self.dmc.write_status_enable(value & 0x10 != 0);
        self.dmc.clear_irq();
    }

    /// `$4017`: the IRQ inhibit bit acts at once; the mode change and
    /// sequencer reset land [`FRAME_WRITE_DELAY`] CPU cycles after the write
    /// cycle, or one more when the write falls on an odd cycle.
    fn write_frame_counter(&mut self, value: u8) {
        self.frame_irq_inhibit = value & 0x40 != 0;
        if self.frame_irq_inhibit {
            self.frame_irq_pending = false;
        }
        self.frame_write_value = value;
        self.frame_write_delay = if self.cpu_cycles.is_multiple_of(2) {
            FRAME_WRITE_DELAY
        } else {
            FRAME_WRITE_DELAY + 1
        };
    }

    /// Counts down a pending `$4017` write; on its last cycle the sequencer
    /// restarts in the new mode, and 5-step mode clocks every unit at once.
    fn step_frame_write(&mut self) {
        if self.frame_write_delay == 0 {
            return;
        }
        self.frame_write_delay -= 1;
        if self.frame_write_delay > 0 {
            return;
        }
        self.frame_mode_5 = self.frame_write_value & 0x80 != 0;
        self.frame_cycle = 0;
        if self.frame_mode_5 {
            self.clock_quarter_frame();
            self.clock_half_frame();
        }
    }

    fn clock_timers(&mut self) -> Option<DmcDmaRequest> {
        self.triangle.clock_timer();
        if self.cpu_cycles.is_multiple_of(2) {
            self.pulse1.clock_timer();
            self.pulse2.clock_timer();
            self.noise.clock_timer();
        }
        self.dmc.step_timer()
    }

    fn clock_frame_sequencer(&mut self) {
        match self.frame_cycle {
            FRAME_STEP_1 | FRAME_STEP_3 => self.clock_quarter_frame(),
            FRAME_STEP_2 => {
                self.clock_quarter_frame();
                self.clock_half_frame();
            }
            FRAME_STEP_5 if self.frame_mode_5 => {
                self.clock_quarter_frame();
                self.clock_half_frame();
            }
            FRAME_STEP_5_END if self.frame_mode_5 => self.frame_cycle = 0,
            FRAME_STEP_4_IRQ..=FRAME_STEP_4_END if !self.frame_mode_5 => {
                if !self.frame_irq_inhibit {
                    self.frame_irq_pending = true;
                }
                if self.frame_cycle == FRAME_STEP_4 {
                    self.clock_quarter_frame();
                    self.clock_half_frame();
                } else if self.frame_cycle == FRAME_STEP_4_END {
                    self.frame_cycle = 0;
                }
            }
            _ => {}
        }
        self.step_frame_write();
    }

    fn clock_quarter_frame(&mut self) {
        self.quarter_frame_ticks = self.quarter_frame_ticks.saturating_add(1);
        self.pulse1.clock_quarter_frame();
        self.pulse2.clock_quarter_frame();
        self.triangle.clock_quarter_frame();
        self.noise.clock_quarter_frame();
    }

    fn clock_half_frame(&mut self) {
        self.half_frame_ticks = self.half_frame_ticks.saturating_add(1);
        self.pulse1.clock_half_frame();
        self.pulse2.clock_half_frame();
        self.triangle.clock_half_frame();
        self.noise.clock_half_frame();
    }

    // ESP32-S3 QEMU builds only (see build.rs: `NES_QEMU_APU_STUB` is set
    // by `cargo xtask esp32s3 boot` / esp32s3-qemu.yml, never by host builds): the
    // Espressif QEMU fork faults on the mixer's float instructions, so
    // the boot test runs with silence. The real mixer below is the only
    // implementation host builds ever see.
    #[cfg(qemu_apu_stub)]
    fn raw_mixed_sample(&self, _paused: bool) -> i16 {
        0
    }

    #[cfg(not(qemu_apu_stub))]
    fn raw_mixed_sample(&self, paused: bool) -> i16 {
        if paused {
            return 0;
        }

        // The mixer's inputs are sampled in every configuration: these
        // are pure integer reads of the channel state.
        let p1 = usize::from(self.pulse1.output());
        let p2 = usize::from(self.pulse2.output());
        let tri = usize::from(self.triangle.output());
        let noi = usize::from(self.noise.output());
        let dmc = usize::from(self.dmc.output());

        #[cfg(not(feature = "no-apu-tables"))]
        let pulse_out = PULSE_TABLE[p1 + p2];
        // `no-apu-tables`: compute the mixer directly per-sample, as the
        // feature documents — the precomputed tables live in a DROM
        // segment that is unavailable or broken on the target (e.g. the
        // ESP32-S3 QEMU emulation). This must keep producing real mixed
        // output: host builds with --all-features rely on it.
        #[cfg(feature = "no-apu-tables")]
        let pulse_out = if p1 + p2 == 0 {
            0.0
        } else {
            95.88 / ((8128.0 / (p1 + p2) as f32) + 100.0)
        };

        #[cfg(not(feature = "no-apu-tables"))]
        let tnd_out = {
            let tnd_idx = (tri * 16 * 128) + (noi * 128) + dmc;
            TND_TABLE[tnd_idx]
        };
        #[cfg(feature = "no-apu-tables")]
        let tnd_out = {
            let tnd_sum = (tri as f32 / 8227.0) + (noi as f32 / 12241.0) + (dmc as f32 / 22638.0);
            if tnd_sum == 0.0 {
                0.0
            } else {
                159.79 / ((1.0 / tnd_sum) + 100.0)
            }
        };

        let mut mixed = pulse_out + tnd_out;
        mixed = mixed.clamp(0.0, 1.0);

        (mixed * MAX_SAMPLE_AMPLITUDE) as i16
    }

    fn apply_output_filters(&mut self, raw_sample: i16) -> i16 {
        // NES hardware output path: high-pass 90 Hz, high-pass 440 Hz, then low-pass 14 kHz.
        let x_q16 = i64::from(raw_sample) << 16;

        let hp90 = (HPF_90_R_Q16
            * (self
                .hp90_prev_out_q16
                .saturating_add(x_q16)
                .saturating_sub(self.hp90_prev_in_q16)))
            >> 16;
        self.hp90_prev_in_q16 = x_q16;
        self.hp90_prev_out_q16 = hp90;

        let hp440 = (HPF_440_R_Q16
            * (self
                .hp440_prev_out_q16
                .saturating_add(hp90)
                .saturating_sub(self.hp440_prev_in_q16)))
            >> 16;
        self.hp440_prev_in_q16 = hp90;
        self.hp440_prev_out_q16 = hp440;

        let lp14k = self
            .lp14k_prev_out_q16
            .saturating_add((LPF_14K_A_Q16 * hp440.saturating_sub(self.lp14k_prev_out_q16)) >> 16);
        self.lp14k_prev_out_q16 = lp14k;

        let sample = lp14k >> 16;
        let sample = soft_limit_sample(sample);
        sample.clamp(i64::from(i16::MIN), i64::from(i16::MAX)) as i16
    }
}

fn soft_limit_sample(sample: i64) -> i64 {
    let abs = sample.unsigned_abs() as i64;
    if abs <= SOFT_CLIP_KNEE {
        return sample;
    }
    let excess = abs - SOFT_CLIP_KNEE;
    let compressed = SOFT_CLIP_KNEE + (excess >> SOFT_CLIP_RATIO_SHIFT);
    if sample.is_negative() {
        -compressed
    } else {
        compressed
    }
}

impl Default for Apu {
    fn default() -> Self {
        Self::new()
    }
}

/// Pre-computed APU mixer tables.
///
/// **Why this optimization matters:**
/// The original `raw_mixed_sample` method executed multiple floating-point divisions
/// and additions for every generated sample. Since the APU runs on every CPU cycle
/// (~1.78M times per second), eliminating f32 math and branches on the hot path
/// and replacing them with array lookups reduces a massive overhead and significantly
/// improves emulator performance.
#[cfg(not(feature = "no-apu-tables"))]
const PULSE_TABLE_LEN: usize = 31;
#[cfg(not(feature = "no-apu-tables"))]
const TND_TABLE_LEN: usize = 32_768;

/// Pulse mixer lookup, indexed by `pulse1 + pulse2`.
///
/// Evaluated at compile time so it lives in read-only data rather than being
/// built lazily on the heap. On a hosted target that just removes an allocation
/// and the per-sample `OnceLock` check; on an embedded target it moves ~131KB
/// out of RAM and into flash.
///
/// Disabled by the `no-apu-tables` feature (for targets where DROM is
/// broken, such as the ESP32-S3 QEMU emulation); in that configuration
/// `raw_mixed_sample` computes the mix directly per-sample instead.
#[cfg(not(feature = "no-apu-tables"))]
static PULSE_TABLE: [f32; PULSE_TABLE_LEN] = build_pulse_table();

/// Triangle/noise/DMC mixer lookup, indexed by
/// `(triangle * 16 * 128) + (noise * 128) + dmc`.
///
/// Disabled by the `no-apu-tables` feature; see above.
#[cfg(not(feature = "no-apu-tables"))]
static TND_TABLE: [f32; TND_TABLE_LEN] = build_tnd_table();

#[cfg(not(feature = "no-apu-tables"))]
const fn build_pulse_table() -> [f32; PULSE_TABLE_LEN] {
    let mut table = [0.0_f32; PULSE_TABLE_LEN];
    let mut i = 1;
    while i < PULSE_TABLE_LEN {
        table[i] = 95.88 / ((8128.0 / i as f32) + 100.0);
        i += 1;
    }
    table
}

#[cfg(not(feature = "no-apu-tables"))]
const fn build_tnd_table() -> [f32; TND_TABLE_LEN] {
    let mut table = [0.0_f32; TND_TABLE_LEN];
    let mut tri = 0;
    while tri < 16 {
        let mut noi = 0;
        while noi < 16 {
            let mut dmc = 0;
            while dmc < 128 {
                let tnd_sum =
                    (tri as f32 / 8227.0) + (noi as f32 / 12241.0) + (dmc as f32 / 22638.0);
                let idx = (tri * 16 * 128) + (noi * 128) + dmc;
                table[idx] = if tnd_sum == 0.0 {
                    0.0
                } else {
                    159.79 / ((1.0 / tnd_sum) + 100.0)
                };
                dmc += 1;
            }
            noi += 1;
        }
        tri += 1;
    }
    table
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The mixer tables moved from a runtime `OnceLock` build to `const fn`
    /// evaluation. Const-evaluated float arithmetic is required to match
    /// runtime IEEE-754 results, but "required to" is not "verified to" — and
    /// if it ever diverged, every mixed sample would shift silently. Calling
    /// the builders here evaluates them at runtime and compares bit patterns
    /// against the same formulas computed independently.
    #[cfg(not(feature = "no-apu-tables"))]
    #[test]
    fn const_pulse_table_matches_runtime_evaluation() {
        let runtime = build_pulse_table();
        for i in 0..PULSE_TABLE_LEN {
            let expected: f32 = if i == 0 {
                0.0
            } else {
                95.88 / ((8128.0 / i as f32) + 100.0)
            };
            assert_eq!(
                runtime[i].to_bits(),
                expected.to_bits(),
                "runtime pulse[{i}]"
            );
            assert_eq!(
                PULSE_TABLE[i].to_bits(),
                expected.to_bits(),
                "const pulse[{i}]"
            );
        }
    }

    #[cfg(not(feature = "no-apu-tables"))]
    #[test]
    fn const_tnd_table_matches_runtime_evaluation() {
        let runtime = build_tnd_table();
        for tri in 0..16 {
            for noi in 0..16 {
                for dmc in 0..128 {
                    let tnd_sum =
                        (tri as f32 / 8227.0) + (noi as f32 / 12241.0) + (dmc as f32 / 22638.0);
                    let expected: f32 = if tnd_sum == 0.0 {
                        0.0
                    } else {
                        159.79 / ((1.0 / tnd_sum) + 100.0)
                    };
                    let idx = (tri * 16 * 128) + (noi * 128) + dmc;
                    assert_eq!(
                        runtime[idx].to_bits(),
                        expected.to_bits(),
                        "runtime tnd[{idx}]"
                    );
                    assert_eq!(
                        TND_TABLE[idx].to_bits(),
                        expected.to_bits(),
                        "const tnd[{idx}]"
                    );
                }
            }
        }
    }

    /// Hardware invariants the tables must satisfy regardless of how they are
    /// built: silence maps to silence, both are monotonically non-decreasing,
    /// and the summed mix cannot saturate the output stage on its own.
    #[cfg(not(feature = "no-apu-tables"))]
    #[test]
    fn mixer_tables_satisfy_hardware_invariants() {
        assert_eq!(PULSE_TABLE[0], 0.0);
        assert_eq!(TND_TABLE[0], 0.0);

        for window in PULSE_TABLE.windows(2) {
            assert!(window[1] >= window[0], "pulse table must be non-decreasing");
        }

        let max_pulse = PULSE_TABLE[PULSE_TABLE_LEN - 1];
        let max_tnd = TND_TABLE[TND_TABLE_LEN - 1];
        assert!(
            max_pulse + max_tnd < 1.0,
            "full-scale mix ({}) must stay below the clamp ceiling",
            max_pulse + max_tnd
        );
    }

    #[test]
    fn pulse_control_write_does_not_restart_envelope() {
        let mut pulse = PulseChannel::new(true);
        pulse.envelope_start = false;
        pulse.write_control(0x1F);
        assert!(
            !pulse.envelope_start,
            "writing pulse control must not restart the envelope"
        );
    }

    #[test]
    fn noise_control_write_does_not_restart_envelope() {
        let mut noise = NoiseChannel::new();
        noise.envelope_start = false;
        noise.write_control(0x1F);
        assert!(
            !noise.envelope_start,
            "writing noise control must not restart the envelope"
        );
    }

    #[test]
    fn dmc_timer_uses_exact_period_cycles() {
        let mut dmc = DmcChannel::new();
        dmc.write_control(0x0F); // fastest rate => 54 CPU cycles
        dmc.timer_counter = dmc.rate_period_counter();
        let initial_bits = dmc.bits_remaining;

        for _ in 0..53 {
            dmc.step_timer();
            assert_eq!(dmc.bits_remaining, initial_bits);
        }

        dmc.step_timer();
        assert_eq!(dmc.bits_remaining, initial_bits - 1);
    }

    #[test]
    fn dmc_request_does_not_consume_sample_until_loaded() {
        let mut dmc = DmcChannel::new();
        dmc.write_control(0x8F); // IRQ enabled, no loop
        dmc.write_sample_addr(0x00);
        dmc.write_sample_len(0x00); // 1 byte sample
        dmc.write_status_enable(true);

        assert_eq!(dmc.bytes_remaining, 1);
        let request = dmc.step_timer();
        assert!(request.is_some(), "expected a DMA request");
        assert_eq!(
            dmc.bytes_remaining, 1,
            "bytes remaining must not decrement before DMA data arrives"
        );

        for _ in 0..8 {
            let follow_up = dmc.step_timer();
            assert!(follow_up.is_none(), "request should stay pending");
        }

        dmc.load_sample(0xAA);
        assert_eq!(dmc.bytes_remaining, 0);
        assert!(dmc.irq_pending, "finishing the sample should latch DMC IRQ");
    }

    /// APU steps after `write_register(0x4017, 0)` until the frame IRQ flag
    /// is set. The APU has already stepped the write's own cycle (it leads
    /// the bus access), so step `n` is cycle `n` after the write cycle, and
    /// a `$4015` read on that cycle is the first to see the flag.
    fn cycles_to_frame_irq(odd_write_cycle: bool) -> u32 {
        let mut apu = Apu::new();
        if apu.total_cycles().is_multiple_of(2) == odd_write_cycle {
            let _ = apu.step_cpu_cycle(false);
        }
        apu.write_register(0x4017, 0x00);
        let mut cycles = 0_u32;
        while !apu.irq_pending() {
            let _ = apu.step_cpu_cycle(false);
            cycles += 1;
        }
        cycles
    }

    #[test]
    fn frame_irq_rises_29831_cycles_after_an_even_4017_write() {
        // blargg apu_test 6: a read 29,831 cycles after the write cycle is
        // the first to see the flag.
        assert_eq!(cycles_to_frame_irq(false), 29_831);
        assert_eq!(cycles_to_frame_irq(true), 29_832, "odd write: one more");
    }

    #[test]
    fn frame_irq_flag_is_raised_on_three_consecutive_cycles() {
        let mut apu = Apu::new();
        apu.write_register(0x4017, 0x00);
        while !apu.irq_pending() {
            let _ = apu.step_cpu_cycle(false);
        }
        // Acknowledging on the first two cycles does not stick ...
        for _ in 0..2 {
            let _ = apu.read_status();
            let _ = apu.step_cpu_cycle(false);
            assert!(apu.irq_pending(), "raised again");
        }
        // ... after the third it does.
        let _ = apu.read_status();
        let _ = apu.step_cpu_cycle(false);
        assert!(!apu.irq_pending());
    }

    #[test]
    fn frame_sequencer_quarter_frames_land_on_hardware_cycles() {
        let mut apu = Apu::new();
        if !apu.total_cycles().is_multiple_of(2) {
            let _ = apu.step_cpu_cycle(false);
        }
        apu.write_register(0x4017, 0x00);
        let mut quarters = Vec::new();
        for cycle in 1..=2 * u32::from(FRAME_STEP_4_END) {
            let before = apu.quarter_frame_ticks();
            let _ = apu.step_cpu_cycle(false);
            if apu.quarter_frame_ticks() != before {
                quarters.push(cycle);
            }
        }
        // The reset lands 3 cycles after the write, then the steps follow.
        let start = u32::from(FRAME_WRITE_DELAY);
        let end = u32::from(FRAME_STEP_4_END);
        let steps = [FRAME_STEP_1, FRAME_STEP_2, FRAME_STEP_3, FRAME_STEP_4].map(u32::from);
        let expected: Vec<u32> = steps
            .iter()
            .map(|step| start + step)
            .chain(steps.iter().map(|step| start + end + step))
            .filter(|&cycle| cycle <= 2 * end)
            .collect();
        assert_eq!(quarters, expected);
    }

    #[test]
    fn five_step_mode_has_no_irq_and_a_longer_sequence() {
        let mut apu = Apu::new();
        apu.write_register(0x4017, 0x80);
        let mut halves = 0;
        for _ in 0..u32::from(FRAME_STEP_5_END) + 3 {
            let before = apu.half_frame_ticks();
            let _ = apu.step_cpu_cycle(false);
            halves += apu.half_frame_ticks() - before;
            assert!(!apu.irq_pending());
        }
        // The write's own clock, step 2 and step 5.
        assert_eq!(halves, 3);
    }

    #[test]
    fn dmc_rates_match_ntsc_hardware() {
        // blargg apu_test 8 (`8-dmc_rates`): rate 13 is 84 CPU cycles.
        assert_eq!(
            DMC_RATE_TABLE,
            [
                428, 380, 340, 320, 286, 254, 226, 214, 190, 160, 142, 128, 106, 84, 72, 54
            ]
        );
    }

    /// Soundness of the core's poll-split gate: the frame IRQ only rises in
    /// a window `irq_may_rise_within` flagged, and inhibit or 5-step mode
    /// rule it out.
    #[test]
    fn frame_irq_rises_only_when_predicted() {
        let mut apu = Apu::new();
        let mut flagged = 0_u32;
        for _ in 0..u32::from(FRAME_STEP_4) + 10 {
            let may = apu.irq_may_rise_within(1);
            flagged += u32::from(may);
            let before = apu.irq_pending();
            let _ = apu.step_cpu_cycle(false);
            if apu.irq_pending() && !before {
                assert!(may, "rose at frame cycle {}", apu.frame_cycle);
            }
        }
        assert!(apu.irq_pending());
        assert!((1..4).contains(&flagged), "flagged {flagged} cycles");

        let mut inhibited = Apu::new();
        inhibited.write_register(0x4017, 0x40);
        inhibited.frame_cycle = FRAME_STEP_4_IRQ - 1;
        assert!(!inhibited.irq_may_rise_within(7));
        let mut five = Apu::new();
        five.write_register(0x4017, 0x80);
        for _ in 0..4 {
            let _ = five.step_cpu_cycle(false);
        }
        five.frame_cycle = FRAME_STEP_4_IRQ - 1;
        assert!(!five.irq_may_rise_within(7));
    }

    /// `advance_divider` equals one reload-on-zero clock at a time.
    #[test]
    fn advance_divider_matches_single_clocks() {
        for reload in [0_u16, 1, 2, 7, 54, 2_034] {
            for start in [0_u16, 1, 3, 9, 300] {
                for clocks in 0_u64..700 {
                    let mut fast = start;
                    let fast_reloads = advance_divider(&mut fast, reload, clocks);
                    let mut slow = start;
                    let mut slow_reloads = 0;
                    for _ in 0..clocks {
                        if slow == 0 {
                            slow = reload;
                            slow_reloads += 1;
                        } else {
                            slow -= 1;
                        }
                    }
                    assert_eq!((fast, fast_reloads), (slow, slow_reloads));
                }
            }
        }
    }

    /// One step of the batched-vs-per-cycle comparison below: a register
    /// write, then a burst of `cycles` CPU cycles.
    #[derive(Debug, Clone)]
    struct BatchStep {
        addr: u16,
        value: u8,
        cycles: u16,
        dmc_byte: u8,
    }

    fn batch_step() -> impl proptest::strategy::Strategy<Value = BatchStep> {
        use proptest::prelude::*;
        // Weighted towards the registers that change timing: timers,
        // lengths, `$4015`, `$4017` and the DMC rate/length/loop/IRQ bits.
        let addr = prop_oneof![
            (0x4000_u16..=0x4013),
            Just(0x4015_u16),
            Just(0x4017_u16),
            Just(0x4003_u16),
            Just(0x400B_u16),
            Just(0x4010_u16),
            Just(0x4013_u16),
        ];
        (
            addr,
            any::<u8>(),
            prop_oneof![1_u16..8, 1_u16..600, Just(514_u16)],
            any::<u8>(),
        )
            .prop_map(|(addr, value, cycles, dmc_byte)| BatchStep {
                addr,
                value,
                cycles,
                dmc_byte,
            })
    }

    /// Runs `steps` on a per-cycle APU and a batched one, serving DMC DMA
    /// requests the way the core does, and checks every observable
    /// (requests, cycle of each, full state, queued samples) agrees.
    fn assert_batched_matches_per_cycle(steps: &[BatchStep], paused: bool) {
        let mut slow = Apu::new();
        let mut fast = Apu::new();
        for step in steps {
            slow.write_register(step.addr, step.value);
            fast.write_register(step.addr, step.value);
            let mut slow_requests = alloc::vec::Vec::new();
            for cycle in 0..u64::from(step.cycles) {
                if let Some(request) = slow.step_cpu_cycle(paused) {
                    slow_requests.push((cycle + 1, request));
                    slow.load_dmc_sample(step.dmc_byte);
                }
            }
            let mut fast_requests = alloc::vec::Vec::new();
            let mut done = 0_u64;
            while done < u64::from(step.cycles) {
                let (ran, request) = fast.step_cycles(u64::from(step.cycles) - done, paused);
                assert!(ran > 0);
                done += ran;
                if let Some(request) = request {
                    fast_requests.push((done, request));
                    fast.load_dmc_sample(step.dmc_byte);
                }
            }
            assert_eq!(done, u64::from(step.cycles));
            assert_eq!(fast_requests, slow_requests);
            assert_eq!(fast, slow, "after {step:?}");
        }
    }

    proptest::proptest! {
        #![proptest_config(proptest::prelude::ProptestConfig::with_cases(256))]

        /// `step_cycles` is bit-identical to `step_cpu_cycle` per cycle
        /// for any register traffic and burst lengths (ADR 0017).
        #[test]
        fn step_cycles_matches_step_cpu_cycle(
            steps in proptest::collection::vec(batch_step(), 1..40),
            paused in proptest::prelude::any::<bool>(),
        ) {
            assert_batched_matches_per_cycle(&steps, paused);
        }
    }

    proptest::proptest! {
        #![proptest_config(proptest::prelude::ProptestConfig::with_cases(256))]

        /// Soundness of the core's deferred APU stepping: through
        /// `observable_quiet_cycles` cycles nothing the CPU can see changes
        /// and no DMA is requested, from any reachable state.
        #[test]
        fn observable_quiet_cycles_hide_no_visible_change(
            steps in proptest::collection::vec(batch_step(), 1..40),
        ) {
            let mut apu = Apu::new();
            for step in &steps {
                apu.write_register(step.addr, step.value);
                for _ in 0..step.cycles {
                    let quiet = apu.observable_quiet_cycles();
                    let status = apu.peek_status();
                    let irq = apu.irq_pending();
                    let mut probe = apu.clone();
                    for cycle in 0..quiet.min(40_000) {
                        let request = probe.step_cpu_cycle(false);
                        proptest::prop_assert!(request.is_none(), "DMA at {cycle}/{quiet}");
                        proptest::prop_assert_eq!(probe.peek_status(), status, "status at {}/{}", cycle, quiet);
                        proptest::prop_assert_eq!(probe.irq_pending(), irq);
                    }
                    // Jump ahead so the next probe starts elsewhere.
                    let skip = quiet.clamp(1, 64);
                    for _ in 0..skip {
                        if apu.step_cpu_cycle(false).is_some() {
                            apu.load_dmc_sample(step.dmc_byte);
                        }
                    }
                    if skip > 1 {
                        break;
                    }
                }
            }
        }
    }

    /// A long run through whole frame-sequencer periods in both modes with
    /// all channels and a looping DMC sample playing.
    #[test]
    fn step_cycles_matches_step_cpu_cycle_over_long_runs() {
        let setup = [
            (0x4015, 0x1F),
            (0x4000, 0xBF),
            (0x4002, 0x23),
            (0x4003, 0x08),
            (0x4004, 0x7F),
            (0x4005, 0x89),
            (0x4006, 0x05),
            (0x4007, 0x01),
            (0x4008, 0x81),
            (0x400A, 0x40),
            (0x400B, 0x08),
            (0x400C, 0x3F),
            (0x400E, 0x83),
            (0x400F, 0x08),
            (0x4010, 0xCF),
            (0x4012, 0x10),
            (0x4013, 0x02),
            (0x4015, 0x1F),
        ];
        let mut steps: alloc::vec::Vec<BatchStep> = setup
            .iter()
            .map(|&(addr, value)| BatchStep {
                addr,
                value,
                cycles: 3,
                dmc_byte: 0xA5,
            })
            .collect();
        for (index, frame_mode) in [0x00_u8, 0x80, 0x40, 0xC0].into_iter().enumerate() {
            steps.push(BatchStep {
                addr: 0x4017,
                value: frame_mode,
                cycles: 7,
                dmc_byte: 0x5A,
            });
            for burst in 0..150_u16 {
                steps.push(BatchStep {
                    addr: 0x4010,
                    value: if burst % 50 == 0 { 0x4F } else { 0xCF },
                    cycles: 1 + (burst * 37 + index as u16) % 600,
                    dmc_byte: burst as u8,
                });
            }
        }
        assert_batched_matches_per_cycle(&steps, false);
    }
}
