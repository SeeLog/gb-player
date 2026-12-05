//! GBA sound: the four PSG channels, Direct Sound A and B, and the mixer that feeds the
//! PWM output.
//!
//! The PSG channels are clocked in CPU cycles: a square's duty step takes (2048 - f) * 16
//! cycles, a wave sample (2048 - f) * 8, the frame sequencer steps every 32768 cycles (512 Hz).
//! Their outputs are unipolar, 0 to 15, as are the GBA's DACs.
//!
//! The mixer works as GBATEK and mGBA describe it. Per side, the enabled PSG channels are summed,
//! times 8, times the SOUNDCNT_L volume plus one, and shifted down by the SOUNDCNT_H ratio
//! (25%, 50%, 100%); a FIFO's sample is shifted up by 2 (100%) or 1 (50%). The SOUNDBIAS level is
//! added, the sum is clamped to 10 bits and cut to the amplitude resolution of SOUNDBIAS, and the
//! PWM plays it once per sampling cycle (32768 to 262144 Hz). The output here samples the mix at
//! that cycle, takes the bias off and resamples to the host rate.

/// CPU cycles per frame sequencer step.
const SEQUENCER_PERIOD: i32 = 32_768;
/// CPU cycles per second.
const CLOCK: f64 = 16_777_216.0;
/// Bytes a FIFO holds.
const FIFO_SIZE: usize = 32;

const DUTY: [[u8; 8]; 4] = [
    [0, 0, 0, 0, 0, 0, 0, 1],
    [1, 0, 0, 0, 0, 0, 0, 1],
    [1, 0, 0, 0, 0, 1, 1, 1],
    [0, 1, 1, 1, 1, 1, 1, 0],
];

/// The volume envelope of the squares and the noise (NRx2).
#[derive(Clone, Copy, Default)]
struct Envelope {
    initial: u8,
    add: bool,
    period: u8,
    volume: u8,
    timer: u8,
    /// Still stepping (not stopped at 0 or 15).
    running: bool,
}

impl Envelope {
    fn dac(reg: u8) -> bool {
        reg & 0xF8 != 0
    }

    /// A write to NRx2. While the channel plays, the volume changes as on the CGB ("zombie
    /// mode"): +1 if the old period was 0 and the envelope still ran, else +2 if it was
    /// decreasing, and mirrored (16 - volume) if the direction flips.
    fn write(&mut self, v: u8, playing: bool) {
        if playing {
            let mut vol = self.volume;
            if self.period == 0 && self.running {
                vol = vol.wrapping_add(1);
            } else if !self.add {
                vol = vol.wrapping_add(2);
            }
            if self.add != (v & 0x08 != 0) {
                vol = 16u8.wrapping_sub(vol);
            }
            self.volume = vol & 15;
        }
        self.initial = v >> 4;
        self.add = v & 0x08 != 0;
        self.period = v & 7;
    }

    fn trigger(&mut self) {
        self.volume = self.initial;
        self.timer = if self.period == 0 { 8 } else { self.period };
        self.running = true;
    }

    fn clock(&mut self) {
        if self.period == 0 || !self.running {
            return;
        }
        self.timer = self.timer.saturating_sub(1);
        if self.timer == 0 {
            self.timer = self.period;
            if self.add && self.volume < 15 {
                self.volume += 1;
            } else if !self.add && self.volume > 0 {
                self.volume -= 1;
            } else {
                self.running = false;
            }
        }
    }
}

/// A length counter: 64 steps (256 for the wave channel) at 256 Hz.
#[derive(Clone, Copy, Default)]
struct Length {
    count: u16,
    enabled: bool,
}

impl Length {
    /// Count down; false once the channel should stop.
    fn clock(&mut self) -> bool {
        if self.enabled && self.count > 0 {
            self.count -= 1;
            return self.count != 0;
        }
        true
    }
}

#[derive(Clone, Copy, Default)]
struct Square {
    on: bool,
    dac: bool,
    duty: u8,
    pos: u8,
    timer: i32,
    freq: u16,
    length: Length,
    env: Envelope,
    // Sweep (channel 1 only).
    sweep_period: u8,
    sweep_negate: bool,
    sweep_shift: u8,
    sweep_timer: u8,
    sweep_on: bool,
    shadow: u16,
    /// A negating calculation ran since the last trigger.
    negated: bool,
}

impl Square {
    fn period(&self) -> i32 {
        (2048 - self.freq as i32) * 16
    }

    fn step(&mut self, cycles: i32) {
        self.timer -= cycles;
        while self.timer <= 0 {
            self.timer += self.period();
            self.pos = (self.pos + 1) & 7;
        }
    }

    fn output(&self) -> u8 {
        if self.on && self.dac {
            DUTY[self.duty as usize][self.pos as usize] * self.env.volume
        } else {
            0
        }
    }

    fn sweep_calc(&mut self) -> u16 {
        let delta = self.shadow >> self.sweep_shift;
        let f = if self.sweep_negate {
            self.negated = true;
            self.shadow.wrapping_sub(delta)
        } else {
            self.shadow + delta
        };
        if f > 2047 {
            self.on = false;
        }
        f
    }

    fn clock_sweep(&mut self) {
        self.sweep_timer = self.sweep_timer.saturating_sub(1);
        if self.sweep_timer != 0 {
            return;
        }
        self.sweep_timer = if self.sweep_period == 0 {
            8
        } else {
            self.sweep_period
        };
        if self.sweep_on && self.sweep_period != 0 {
            let f = self.sweep_calc();
            if f <= 2047 && self.sweep_shift != 0 {
                self.shadow = f;
                self.freq = f;
                self.sweep_calc();
            }
        }
    }

    fn trigger(&mut self) {
        self.on = self.dac;
        self.timer = self.period();
        self.env.trigger();
        self.shadow = self.freq;
        self.sweep_timer = if self.sweep_period == 0 {
            8
        } else {
            self.sweep_period
        };
        self.sweep_on = self.sweep_period != 0 || self.sweep_shift != 0;
        self.negated = false;
        if self.sweep_shift != 0 {
            self.sweep_calc();
        }
    }
}

#[derive(Clone, Copy, Default)]
struct Wave {
    on: bool,
    dac: bool,
    /// 64 samples (both banks) instead of 32.
    double: bool,
    /// The bank that plays; the CPU reads and writes the other.
    bank: u8,
    /// NR32: 0 mute, 1 100%, 2 50%, 3 25%; `force75` overrides it.
    volume: u8,
    force75: bool,
    pos: u8,
    sample: u8,
    timer: i32,
    freq: u16,
    length: Length,
    ram: [u8; 32],
}

impl Wave {
    fn period(&self) -> i32 {
        (2048 - self.freq as i32) * 8
    }

    fn step(&mut self, cycles: i32) {
        self.timer -= cycles;
        while self.timer <= 0 {
            self.timer += self.period();
            let count = if self.double { 64 } else { 32 };
            self.pos = (self.pos + 1) % count;
            let index = (self.bank as usize * 32 + self.pos as usize) & 63;
            let byte = self.ram[index / 2];
            self.sample = if index & 1 == 0 { byte >> 4 } else { byte & 15 };
        }
    }

    fn output(&self) -> u8 {
        if !(self.on && self.dac) {
            return 0;
        }
        if self.force75 {
            return self.sample * 3 / 4;
        }
        match self.volume {
            1 => self.sample,
            2 => self.sample >> 1,
            3 => self.sample >> 2,
            _ => 0,
        }
    }

    fn trigger(&mut self) {
        self.on = self.dac;
        self.pos = 0;
        self.timer = self.period();
    }
}

#[derive(Clone, Copy, Default)]
struct Noise {
    on: bool,
    dac: bool,
    divisor: u8,
    narrow: bool,
    shift: u8,
    lfsr: u16,
    timer: i32,
    length: Length,
    env: Envelope,
}

impl Noise {
    fn period(&self) -> i32 {
        let base = if self.divisor == 0 {
            8
        } else {
            self.divisor as i32 * 16
        };
        (base << self.shift) * 4
    }

    fn step(&mut self, cycles: i32) {
        // Shifts of 14 and 15 stop the clock.
        if self.shift >= 14 {
            return;
        }
        self.timer -= cycles;
        while self.timer <= 0 {
            self.timer += self.period();
            let bit = (self.lfsr ^ (self.lfsr >> 1)) & 1;
            self.lfsr = (self.lfsr >> 1) | (bit << 14);
            if self.narrow {
                self.lfsr = (self.lfsr & !0x40) | (bit << 6);
            }
        }
    }

    fn output(&self) -> u8 {
        if self.on && self.dac && self.lfsr & 1 == 0 {
            self.env.volume
        } else {
            0
        }
    }

    fn trigger(&mut self) {
        self.on = self.dac;
        self.lfsr = 0x7FFF;
        self.timer = self.period();
        self.env.trigger();
    }
}

#[derive(Clone, Default)]
struct Fifo {
    buf: [i8; FIFO_SIZE],
    read: usize,
    len: usize,
    /// The sample playing now.
    sample: i8,
}

impl Fifo {
    fn push(&mut self, v: u8) {
        if self.len < FIFO_SIZE {
            self.buf[(self.read + self.len) % FIFO_SIZE] = v as i8;
            self.len += 1;
        }
    }

    fn pop(&mut self) {
        if self.len > 0 {
            self.sample = self.buf[self.read];
            self.read = (self.read + 1) % FIFO_SIZE;
            self.len -= 1;
        }
    }

    fn reset(&mut self) {
        self.read = 0;
        self.len = 0;
    }
}

/// Resamples the PWM's samples to the host rate (Catmull-Rom) and blocks DC like the
/// output's coupling capacitor.
#[derive(Clone)]
struct Output {
    rate: u32,
    /// The last four mixed samples, oldest first, as (left, right).
    history: [[f32; 2]; 4],
    /// The cycle of the next host sample.
    next: f64,
    dc: [f32; 2],
    dc_in: [f32; 2],
    dc_factor: f32,
    out: Vec<f32>,
    enabled: bool,
}

impl Output {
    fn new(rate: u32) -> Output {
        let mut o = Output {
            rate: 0,
            history: [[0.0; 2]; 4],
            next: 0.0,
            dc: [0.0; 2],
            dc_in: [0.0; 2],
            dc_factor: 0.0,
            out: Vec::with_capacity(4096),
            enabled: true,
        };
        o.set_rate(rate);
        o
    }

    fn set_rate(&mut self, rate: u32) {
        self.rate = rate.max(1);
        // About 5 Hz.
        self.dc_factor = (-2.0 * std::f32::consts::PI * 5.0 / self.rate as f32).exp();
    }

    /// The mix as the PWM plays it from cycle `at`, `interval` cycles after the one before.
    fn push(&mut self, at: u64, interval: u32, sample: [f32; 2]) {
        self.history = [self.history[1], self.history[2], self.history[3], sample];
        let step = CLOCK / self.rate as f64;
        let d = interval as f64;
        // Host samples between the second and third newest, which have a sample on either
        // side for the curve.
        let from = at as f64 - 2.0 * d;
        if self.next < from {
            self.next = from;
        }
        while self.next <= at as f64 - d {
            let t = ((self.next - from) / d) as f32;
            for side in 0..2 {
                let [p0, p1, p2, p3] = self.history.map(|s| s[side]);
                let v = p1
                    + 0.5
                        * t
                        * (p2 - p0
                            + t * (2.0 * p0 - 5.0 * p1 + 4.0 * p2 - p3
                                + t * (3.0 * (p1 - p2) + p3 - p0)));
                let y = v - self.dc_in[side] + self.dc_factor * self.dc[side];
                self.dc_in[side] = v;
                self.dc[side] = y;
                self.out.push(y);
            }
            self.next += step;
        }
    }
}

#[derive(Clone)]
pub struct Sound {
    /// 0x04000060-0x040000AF as last written.
    regs: [u8; 0x50],
    square: [Square; 2],
    wave: Wave,
    noise: Noise,
    /// Cycles to the next frame sequencer step, and that step (0-7).
    sequencer: i32,
    seq_step: u8,
    fifo: [Fifo; 2],
    /// Cycles since power-on, and the cycle of the next PWM sample.
    now: u64,
    next_sample: u64,
    output: Output,
    /// When set, the samples of FIFO A and B as each timer overflow plays them, and
    /// whether a FIFO was empty then.
    pub trace: Option<Vec<(i8, i8, bool)>>,
}

impl Sound {
    pub fn new(sample_rate: u32) -> Sound {
        let mut s = Sound {
            regs: [0; 0x50],
            square: [Square::default(); 2],
            wave: Wave::default(),
            noise: Noise::default(),
            sequencer: SEQUENCER_PERIOD,
            seq_step: 0,
            fifo: Default::default(),
            now: 0,
            next_sample: 0,
            output: Output::new(sample_rate),
            trace: None,
        };
        // The BIOS leaves the bias at 0x200.
        s.regs[0x29] = 0x02;
        s
    }

    pub fn set_sample_rate(&mut self, rate: u32) {
        self.output.set_rate(rate);
    }

    /// Stop making samples, e.g. to run a song faster than real time; the chip runs on.
    pub fn set_output_enabled(&mut self, enabled: bool) {
        self.output.enabled = enabled;
    }

    /// Interleaved stereo samples at the host rate made so far.
    pub fn take_samples(&mut self) -> Vec<f32> {
        std::mem::take(&mut self.output.out)
    }

    fn reg16(&self, offset: usize) -> u16 {
        u16::from_le_bytes([self.regs[offset - 0x60], self.regs[offset - 0x5F]])
    }

    fn power(&self) -> bool {
        self.regs[0x24] & 0x80 != 0
    }

    /// The PWM's sampling cycle in CPU cycles, from SOUNDBIAS bits 14-15.
    fn interval(&self) -> u32 {
        0x200 >> (self.regs[0x29] >> 6)
    }

    pub fn read(&self, offset: usize) -> u8 {
        let r = self.regs[offset - 0x60];
        match offset {
            0x60 => r & 0x7F,
            0x62 | 0x68 => r & 0xC0,
            0x63 | 0x69 | 0x79 | 0x7C | 0x80 | 0x81 | 0x82 | 0x88 => r,
            0x65 | 0x6D | 0x75 | 0x7D => r & 0x40,
            0x70 | 0x73 => r & 0xE0,
            0x83 => r & 0x77,
            0x84 => {
                (r & 0x80)
                    | self.square[0].on as u8
                    | (self.square[1].on as u8) << 1
                    | (self.wave.on as u8) << 2
                    | (self.noise.on as u8) << 3
            }
            0x89 => r & 0xC3,
            0x90..=0x9F => self.wave.ram[self.cpu_bank() * 16 + offset - 0x90],
            _ => 0,
        }
    }

    /// The wave RAM bank the CPU reaches: the one not playing, or bank 1 while off.
    fn cpu_bank(&self) -> usize {
        if self.power() {
            1 - self.wave.bank as usize
        } else {
            1
        }
    }

    /// NRx4's length enable and trigger, the same for all four channels. Enabling the
    /// length when the next frame sequencer step does not clock it (`odd`) clocks it once at
    /// once, and a trigger reloading an empty length there loads one less.
    fn length_write(length: &mut Length, on: &mut bool, v: u8, odd: bool, max: u16) {
        let was = length.enabled;
        length.enabled = v & 0x40 != 0;
        if odd && !was && length.enabled && length.count > 0 {
            length.count -= 1;
            if length.count == 0 && v & 0x80 == 0 {
                *on = false;
            }
        }
        if v & 0x80 != 0 && length.count == 0 {
            length.count = if odd && length.enabled { max - 1 } else { max };
        }
    }

    pub fn write(&mut self, offset: usize, v: u8) {
        let power = self.power();
        // While off, the PSG registers cannot be written.
        if !power && (0x60..=0x81).contains(&offset) {
            return;
        }
        self.regs[offset - 0x60] = v;
        let odd = self.seq_step & 1 == 1;
        match offset {
            0x60 => {
                let sq = &mut self.square[0];
                let negate = v & 0x08 != 0;
                if sq.sweep_negate && !negate && sq.negated {
                    sq.on = false;
                }
                sq.sweep_period = (v >> 4) & 7;
                sq.sweep_negate = negate;
                sq.sweep_shift = v & 7;
            }
            0x62 | 0x68 => {
                let sq = &mut self.square[(offset - 0x62) / 6];
                sq.duty = v >> 6;
                sq.length.count = 64 - (v & 63) as u16;
            }
            0x63 | 0x69 => {
                let sq = &mut self.square[(offset - 0x63) / 6];
                sq.env.write(v, sq.on);
                sq.dac = Envelope::dac(v);
                if !sq.dac {
                    sq.on = false;
                }
            }
            0x64 | 0x6C => {
                let sq = &mut self.square[(offset - 0x64) / 8];
                sq.freq = (sq.freq & 0x700) | v as u16;
            }
            0x65 | 0x6D => {
                let sq = &mut self.square[(offset - 0x65) / 8];
                sq.freq = (sq.freq & 0xFF) | ((v as u16 & 7) << 8);
                Self::length_write(&mut sq.length, &mut sq.on, v, odd, 64);
                if v & 0x80 != 0 {
                    sq.trigger();
                }
            }
            0x70 => {
                self.wave.double = v & 0x20 != 0;
                self.wave.bank = (v >> 6) & 1;
                self.wave.dac = v & 0x80 != 0;
                if !self.wave.dac {
                    self.wave.on = false;
                }
            }
            0x72 => self.wave.length.count = 256 - v as u16,
            0x73 => {
                self.wave.volume = (v >> 5) & 3;
                self.wave.force75 = v & 0x80 != 0;
            }
            0x74 => self.wave.freq = (self.wave.freq & 0x700) | v as u16,
            0x75 => {
                let w = &mut self.wave;
                w.freq = (w.freq & 0xFF) | ((v as u16 & 7) << 8);
                Self::length_write(&mut w.length, &mut w.on, v, odd, 256);
                if v & 0x80 != 0 {
                    w.trigger();
                }
            }
            0x78 => self.noise.length.count = 64 - (v & 63) as u16,
            0x79 => {
                let n = &mut self.noise;
                n.env.write(v, n.on);
                n.dac = Envelope::dac(v);
                if !n.dac {
                    n.on = false;
                }
            }
            0x7C => {
                self.noise.divisor = v & 7;
                self.noise.narrow = v & 0x08 != 0;
                self.noise.shift = v >> 4;
            }
            0x7D => {
                let n = &mut self.noise;
                Self::length_write(&mut n.length, &mut n.on, v, odd, 64);
                if v & 0x80 != 0 {
                    n.trigger();
                }
            }
            0x83 => {
                if v & 0x08 != 0 {
                    self.fifo[0].reset();
                }
                if v & 0x80 != 0 {
                    self.fifo[1].reset();
                }
                // The reset bits read back as 0.
                self.regs[0x23] &= 0x77;
            }
            0x84 => {
                if power && v & 0x80 == 0 {
                    // Off: the PSG registers clear and the channels stop.
                    self.regs[..0x22].fill(0);
                    let ram = self.wave.ram;
                    self.square = [Square::default(); 2];
                    self.wave = Wave {
                        ram,
                        ..Wave::default()
                    };
                    self.noise = Noise::default();
                } else if !power && v & 0x80 != 0 {
                    self.seq_step = 0;
                    self.sequencer = SEQUENCER_PERIOD;
                }
            }
            0x90..=0x9F => {
                let bank = self.cpu_bank();
                self.wave.ram[bank * 16 + offset - 0x90] = v;
            }
            0xA0..=0xA3 => self.fifo[0].push(v),
            0xA4..=0xA7 => self.fifo[1].push(v),
            _ => {}
        }
    }

    /// Timer 0 or 1 overflowed: the FIFOs it drives play their next sample. Returns which
    /// FIFOs are half empty and want more from DMA.
    pub fn timer_overflow(&mut self, timer: usize) -> [bool; 2] {
        let cnt = self.reg16(0x82);
        let mut wants = [false; 2];
        let empty = self.fifo.iter().any(|f| f.len == 0);
        for (i, want) in wants.iter_mut().enumerate() {
            if ((cnt >> (10 + 4 * i)) & 1) as usize == timer {
                self.fifo[i].pop();
                *want = self.fifo[i].len <= FIFO_SIZE / 2;
            }
        }
        if let Some(t) = &mut self.trace {
            t.push((self.fifo[0].sample, self.fifo[1].sample, empty));
        }
        wants
    }

    fn clock_sequencer(&mut self) {
        let step = self.seq_step;
        if step & 1 == 0 {
            if !self.square[0].length.clock() {
                self.square[0].on = false;
            }
            if !self.square[1].length.clock() {
                self.square[1].on = false;
            }
            if !self.wave.length.clock() {
                self.wave.on = false;
            }
            if !self.noise.length.clock() {
                self.noise.on = false;
            }
        }
        if step == 2 || step == 6 {
            self.square[0].clock_sweep();
        }
        if step == 7 {
            self.square[0].env.clock();
            self.square[1].env.clock();
            self.noise.env.clock();
        }
        self.seq_step = (step + 1) & 7;
    }

    /// The mix of one side (0 right, 1 left) as the PWM plays it, in steps of the 10-bit
    /// output with the bias taken off.
    fn mix(&self, side: usize) -> f32 {
        let cnt = self.reg16(0x82);
        let mut v = 0i32;
        if self.power() {
            let nr51 = self.regs[0x21];
            let enable = if side == 0 { nr51 } else { nr51 >> 4 };
            let outs = [
                self.square[0].output(),
                self.square[1].output(),
                self.wave.output(),
                self.noise.output(),
            ];
            let psg: i32 = outs
                .iter()
                .enumerate()
                .filter(|(i, _)| enable & (1 << i) != 0)
                .map(|(_, &o)| o as i32)
                .sum();
            let nr50 = self.regs[0x20];
            let vol = if side == 0 { nr50 & 7 } else { (nr50 >> 4) & 7 } as i32;
            let shift = [4, 3, 2, 2][(cnt & 3) as usize];
            v += ((psg << 3) * (vol + 1)) >> shift;
            for (i, fifo) in self.fifo.iter().enumerate() {
                // Bits 8/12: right, 9/13: left.
                if cnt & (0x100 << (4 * i + side)) != 0 {
                    let full = cnt & (4 << i) != 0;
                    v += (fifo.sample as i32) << if full { 2 } else { 1 };
                }
            }
        }
        let bias = (self.reg16(0x88) & 0x3FE) as i32;
        let resolution = self.regs[0x29] >> 6;
        let cut = (1 << (resolution + 1)) - 1;
        let out = (v + bias).clamp(0, 0x3FF) & !cut;
        (out - bias) as f32
    }

    /// Let `cycles` CPU cycles pass.
    pub fn step(&mut self, cycles: u32) {
        let mut left = cycles as u64;
        while left > 0 {
            let to_sample = self.next_sample.saturating_sub(self.now).max(1);
            let to_seq = self.sequencer.max(1) as u64;
            let span = left.min(to_sample).min(to_seq);
            let c = span as i32;
            if self.power() {
                self.square[0].step(c);
                self.square[1].step(c);
                self.wave.step(c);
                self.noise.step(c);
                self.sequencer -= c;
                if self.sequencer <= 0 {
                    self.sequencer += SEQUENCER_PERIOD;
                    self.clock_sequencer();
                }
            }
            self.now += span;
            left -= span;
            if self.now >= self.next_sample {
                let interval = self.interval();
                self.next_sample = self.now + interval as u64;
                if self.output.enabled {
                    let left_side = self.mix(1) / 512.0;
                    let right_side = self.mix(0) / 512.0;
                    self.output
                        .push(self.now, interval, [left_side, right_side]);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn on(s: &mut Sound) {
        s.write(0x84, 0x80);
        s.write(0x80, 0x77);
        s.write(0x81, 0xFF);
        s.write(0x82, 0x02);
    }

    #[test]
    fn a_square_plays_at_its_frequency() {
        let mut s = Sound::new(48_000);
        on(&mut s);
        s.write(0x69, 0xF0);
        s.write(0x6C, 0x00);
        s.write(0x6D, 0x87); // 131072 / (2048 - 1792) = 512 Hz
        s.step(16_777_216 / 4);
        let out = s.take_samples();
        assert!((out.len() as i64 - 24_000).abs() < 8, "{}", out.len());
        let left: Vec<f32> = out.iter().step_by(2).copied().collect();
        let rising = left
            .windows(2)
            .filter(|w| w[0] < 0.0 && w[1] >= 0.0)
            .count();
        assert!((rising as i32 - 128).abs() <= 2, "{rising}");
    }

    #[test]
    fn a_silent_channel_switched_on_and_off_makes_no_click() {
        let mut s = Sound::new(48_000);
        on(&mut s);
        s.step(100_000);
        s.take_samples();
        // DAC on at volume 0, played, then off again.
        s.write(0x63, 0x08);
        s.write(0x65, 0x80);
        s.step(100_000);
        s.write(0x63, 0x00);
        s.step(100_000);
        let peak = s.take_samples().iter().fold(0.0f32, |m, v| m.max(v.abs()));
        assert!(peak < 1e-3, "{peak}");
    }

    #[test]
    fn the_bias_clamps_and_the_resolution_cuts() {
        let mut s = Sound::new(48_000);
        on(&mut s);
        s.write(0x82, 0x06); // FIFO A at 100%
        s.write(0x83, 0x03); // to both sides
        for _ in 0..4 {
            s.write(0xA0, 0x7F);
        }
        s.timer_overflow(0);
        // 127 << 2 = 508, under the 10-bit ceiling with the bias at 0x200.
        assert_eq!(s.mix(0), 508.0);
        s.write(0x89, 0x42); // 8-bit resolution: the two lowest bits go
        assert_eq!(s.mix(0), 508.0);
        s.write(0x88, 0x00);
        s.write(0x89, 0x43); // bias 0x300: 0x300 + 508 clamps at 0x3FF, cut to 0x3FC
        assert_eq!(s.mix(0), (0x3FC - 0x300) as f32);
    }

    #[test]
    fn wave_ram_writes_reach_the_bank_not_playing() {
        let mut s = Sound::new(48_000);
        on(&mut s);
        s.write(0x70, 0x40); // bank 1 plays
        s.write(0x90, 0xAB);
        assert_eq!(s.wave.ram[0], 0xAB);
        s.write(0x70, 0x00); // bank 0 plays
        assert_eq!(s.read(0x90), 0x00);
        s.write(0x90, 0xCD);
        assert_eq!(s.wave.ram[16], 0xCD);
    }
}
