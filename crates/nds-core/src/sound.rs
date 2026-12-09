//! DS sound: sixteen channels (PCM8, PCM16, IMA-ADPCM, and on the last eight a pulse or
//! noise generator), the two capture units and the mixer.
//!
//! It works as GBATEK and melonDS describe it. The sound clock is half the ARM7's, and the
//! mixer makes a sample every 512 of its cycles (32.7 kHz). A channel's timer counts up from
//! its SOUNDxTMR value at the sound clock and steps the channel to its next sample on each
//! overflow; the mixer takes whatever sample the channel is at, with no interpolation.
//!
//! A sample is 16 bits. The volume divider and factor and the panning leave it with 8 fraction
//! bits; the mixer sums the channels, multiplies by the master volume, and keeps 14 bits; the
//! SOUNDBIAS level is added and the sum clipped to the 10 bits of the output. The output here
//! takes the bias off again and resamples to the host rate.

use crate::ram::Ram;

/// ARM7 cycles per mixer sample.
pub const CYCLES_PER_SAMPLE: u64 = 1024;
/// Sound clock cycles a channel timer is given per mixer sample.
const TIMER_STEP: u32 = 512;
/// Mixer samples per second: the ARM7 clock over [`CYCLES_PER_SAMPLE`].
const NATIVE_RATE: f64 = 33_513_982.0 / CYCLES_PER_SAMPLE as f64;

const ADPCM_STEP: [u16; 89] = [
    7, 8, 9, 10, 11, 12, 13, 14, 16, 17, 19, 21, 23, 25, 28, 31, 34, 37, 41, 45, 50, 55, 60, 66,
    73, 80, 88, 97, 107, 118, 130, 143, 157, 173, 190, 209, 230, 253, 279, 307, 337, 371, 408, 449,
    494, 544, 598, 658, 724, 796, 876, 963, 1060, 1166, 1282, 1411, 1552, 1707, 1878, 2066, 2272,
    2499, 2749, 3024, 3327, 3660, 4026, 4428, 4871, 5358, 5894, 6484, 7132, 7845, 8630, 9493,
    10442, 11487, 12635, 13899, 15289, 16818, 18500, 20350, 22385, 24623, 27086, 29794, 32767,
];
const ADPCM_INDEX: [i8; 8] = [-1, -1, -1, -1, 2, 4, 6, 8];

const FORMAT_PCM8: u32 = 0;
const FORMAT_PCM16: u32 = 1;
const FORMAT_ADPCM: u32 = 2;

const CNT_START: u32 = 1 << 31;

/// A channel reads its data four words at a time, into a FIFO of eight.
const FIFO_SIZE: usize = 32;
const FIFO_BURST: u32 = 16;
/// A capture unit writes what it recorded four words at a time.
const CAPTURE_BURST: usize = 16;

#[derive(Clone, Copy, Default)]
struct Channel {
    /// SOUNDxCNT, SOUNDxSAD, SOUNDxTMR, SOUNDxPNT and SOUNDxLEN as written.
    cnt: u32,
    sad: u32,
    tmr: u16,
    pnt: u16,
    len: u32,
    /// The timer, which overflows at 0x10000.
    timer: u32,
    /// The sample it is at: in samples for PCM, in nibbles from the header on for ADPCM, in
    /// steps for the generators. Negative while it starts up.
    pos: i32,
    sample: i16,
    adpcm: i32,
    adpcm_index: i32,
    /// The ADPCM state at the loop start, which the loop comes back to.
    loop_adpcm: i32,
    loop_index: i32,
    lfsr: u16,
    /// The data the channel has read ahead of what it plays, up to eight words of it: where
    /// the oldest byte is, how many there are, and where in the data the next come from.
    fifo: [u8; FIFO_SIZE],
    fifo_read: u8,
    fifo_level: u8,
    fetch: u32,
    /// The ADPCM byte whose second nibble comes next.
    byte: u8,
}

impl Channel {
    fn format(&self) -> u32 {
        (self.cnt >> 29) & 3
    }

    fn start(&mut self) {
        self.timer = self.tmr as u32;
        // A PCM channel plays its first sample three samples late, a generator one.
        self.pos = if self.format() == 3 { -1 } else { -3 };
        self.sample = 0;
        self.lfsr = 0x7FFF;
        self.fifo_read = 0;
        self.fifo_level = 0;
        self.fetch = 0;
    }

    /// Read the next four words of the data into the FIFO; after the end of a looping
    /// channel's data comes its loop start.
    fn fill(&mut self, ram: &Ram) {
        let total = (self.pnt as u32 + (self.len & 0x3F_FFFF)) * 4;
        if self.fetch >= total {
            if (self.cnt >> 27) & 3 != 1 || self.len & 0x3F_FFFF == 0 {
                return;
            }
            self.fetch = self.pnt as u32 * 4;
        }
        for _ in 0..FIFO_BURST.min(total - self.fetch) {
            let at = (self.fifo_read as usize + self.fifo_level as usize) % FIFO_SIZE;
            self.fifo[at] = ram.read8(self.sad.wrapping_add(self.fetch));
            self.fetch += 1;
            self.fifo_level += 1;
        }
    }

    /// The next byte of the data. The FIFO is filled up once it is half empty, so the
    /// channel plays what was in memory up to eight words before.
    fn take(&mut self, ram: &Ram) -> u8 {
        if self.fifo_level == 0 {
            self.fill(ram);
            if self.fifo_level == 0 {
                return 0;
            }
        }
        let v = self.fifo[self.fifo_read as usize];
        self.fifo_read = (self.fifo_read + 1) % FIFO_SIZE as u8;
        self.fifo_level -= 1;
        if self.fifo_level as u32 <= FIFO_BURST {
            self.fill(ram);
        }
        v
    }

    fn stop(&mut self) {
        self.cnt &= !CNT_START;
        self.sample = 0;
    }

    /// Whether the channel has reached its end and stopped; a looping one goes back to its
    /// loop start. `unit` is the samples (or nibbles) in a word.
    fn wrap(&mut self, unit: i32) -> bool {
        let start = self.pnt as i32 * unit;
        let end = start + (self.len & 0x3F_FFFF) as i32 * unit;
        if self.pos < end {
            return false;
        }
        if (self.cnt >> 27) & 3 == 1 && end > start {
            self.pos = start;
            false
        } else {
            self.stop();
            true
        }
    }

    fn next(&mut self, index: usize, ram: &Ram) {
        self.pos += 1;
        match self.format() {
            FORMAT_PCM8 => {
                if self.pos < 0 || self.wrap(4) {
                    return;
                }
                self.sample = ((self.take(ram) as i8) as i16) << 8;
            }
            FORMAT_PCM16 => {
                if self.pos < 0 || self.wrap(2) {
                    return;
                }
                self.sample = i16::from_le_bytes([self.take(ram), self.take(ram)]);
            }
            FORMAT_ADPCM => self.next_adpcm(ram),
            _ => match index {
                8..=13 => {
                    let duty = (self.cnt >> 24) & 7;
                    let high = (self.pos as u32 & 7) > 6 - duty.min(6) && duty != 7;
                    self.sample = if high { 0x7FFF } else { -0x7FFF };
                }
                14 | 15 => {
                    if self.lfsr & 1 != 0 {
                        self.lfsr = (self.lfsr >> 1) ^ 0x6000;
                        self.sample = -0x7FFF;
                    } else {
                        self.lfsr >>= 1;
                        self.sample = 0x7FFF;
                    }
                }
                _ => {}
            },
        }
    }

    fn next_adpcm(&mut self, ram: &Ram) {
        // The first word is a header: the first sample and the step index.
        if self.pos < 8 {
            if self.pos == 0 {
                let header = u32::from_le_bytes(std::array::from_fn(|_| self.take(ram)));
                self.adpcm = header as i16 as i32;
                self.adpcm_index = ((header >> 16) & 0x7F).min(88) as i32;
            }
            return;
        }
        let start = self.pnt as i32 * 8;
        let end = start + (self.len & 0x3F_FFFF) as i32 * 8;
        if self.pos >= end {
            if (self.cnt >> 27) & 3 == 1 && end > start {
                self.pos = start;
                self.adpcm = self.loop_adpcm;
                self.adpcm_index = self.loop_index;
                // The byte at the loop start, or the header before it.
                for _ in 0..if start == 0 { 4 } else { 1 } {
                    self.byte = self.take(ram);
                }
            } else {
                self.stop();
                return;
            }
        } else {
            let nibble = if self.pos & 1 != 0 {
                self.byte >> 4
            } else {
                self.byte = self.take(ram);
                self.byte & 15
            };
            let step = ADPCM_STEP[self.adpcm_index as usize] as i32;
            let mut diff = step >> 3;
            if nibble & 1 != 0 {
                diff += step >> 2;
            }
            if nibble & 2 != 0 {
                diff += step >> 1;
            }
            if nibble & 4 != 0 {
                diff += step;
            }
            if nibble & 8 != 0 {
                self.adpcm = (self.adpcm - diff).max(-0x7FFF);
            } else {
                self.adpcm = (self.adpcm + diff).min(0x7FFF);
            }
            self.adpcm_index =
                (self.adpcm_index + ADPCM_INDEX[(nibble & 7) as usize] as i32).clamp(0, 88);
            if self.pos == start {
                self.loop_adpcm = self.adpcm;
                self.loop_index = self.adpcm_index;
            }
        }
        self.sample = self.adpcm as i16;
    }

    /// One mixer sample: run the timer, then the sample with the volume applied, with 11
    /// fraction bits.
    fn run(&mut self, index: usize, ram: &Ram) -> i32 {
        if self.cnt & CNT_START == 0 {
            return 0;
        }
        self.timer += TIMER_STEP;
        while self.timer >> 16 != 0 {
            self.timer = self.tmr as u32 + (self.timer - 0x1_0000);
            self.next(index, ram);
            if self.cnt & CNT_START == 0 {
                return 0;
            }
        }
        let shift = [4, 3, 2, 0][((self.cnt >> 8) & 3) as usize];
        ((self.sample as i32) << shift) * factor(self.cnt & 0x7F)
    }

    /// The volume-applied sample to the left and right, with 8 fraction bits.
    fn pan(&self, v: i32) -> [i32; 2] {
        let pan = factor((self.cnt >> 16) & 0x7F) as i64;
        [
            ((v as i64 * (128 - pan)) >> 10) as i32,
            ((v as i64 * pan) >> 10) as i32,
        ]
    }
}

/// A 7-bit volume or panning as a factor of 128: 127 is full.
fn factor(v: u32) -> i32 {
    if v == 127 {
        128
    } else {
        v as i32
    }
}

#[derive(Clone, Copy, Default)]
struct Capture {
    /// SNDCAPxCNT, SNDCAPxDAD and SNDCAPxLEN.
    cnt: u8,
    dad: u32,
    len: u16,
    timer: u32,
    /// Bytes written so far.
    pos: u32,
    /// What it recorded and has yet to write.
    fifo: [u8; CAPTURE_BURST],
    level: u8,
}

impl Capture {
    fn running(&self) -> bool {
        self.cnt & 0x80 != 0
    }

    /// One mixer sample: write `sample` each time the timer of the unit's channel overflows.
    fn run(&mut self, reload: u16, sample: i16, ram: &mut Ram) {
        self.timer += TIMER_STEP;
        while self.timer >> 16 != 0 {
            self.timer = reload as u32 + (self.timer - 0x1_0000);
            let bytes = sample.to_le_bytes();
            let recorded = if self.cnt & 0x08 != 0 {
                &bytes[1..]
            } else {
                &bytes[..]
            };
            for &b in recorded {
                self.fifo[self.level as usize % CAPTURE_BURST] = b;
                self.level += 1;
            }
            // It writes four words at once, or what is left to the end of its buffer.
            let end = self.len as u32 * 4;
            if (self.level as usize) < CAPTURE_BURST && self.pos + (self.level as u32) < end {
                continue;
            }
            for i in 0..self.level.min(CAPTURE_BURST as u8) {
                ram.write8(self.dad.wrapping_add(self.pos), self.fifo[i as usize]);
                self.pos += 1;
            }
            self.level = 0;
            if self.pos >= end {
                self.pos = 0;
                if self.cnt & 0x04 != 0 {
                    self.cnt &= 0x7F;
                    return;
                }
            }
        }
    }
}

/// Resamples the mixer's samples to the host rate (Catmull-Rom) and blocks DC like the
/// output's coupling capacitors.
#[derive(Clone)]
struct Output {
    /// Mixer samples per host sample.
    step: f64,
    /// The last four mixed samples, oldest first, as (left, right).
    history: [[f32; 2]; 4],
    /// Where the next host sample is between the second and third newest, in mixer samples.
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
            step: 1.0,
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
        let rate = rate.max(1);
        self.step = NATIVE_RATE / rate as f64;
        // About 5 Hz.
        self.dc_factor = (-2.0 * std::f32::consts::PI * 5.0 / rate as f32).exp();
    }

    fn push(&mut self, sample: [f32; 2]) {
        self.history = [self.history[1], self.history[2], self.history[3], sample];
        while self.next < 1.0 {
            let t = self.next as f32;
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
                if self.enabled {
                    self.out.push(y);
                }
            }
            self.next += self.step;
        }
        self.next -= 1.0;
    }
}

#[derive(Clone)]
pub struct Sound {
    channels: [Channel; 16],
    capture: [Capture; 2],
    /// SOUNDCNT and SOUNDBIAS.
    control: u16,
    bias: u16,
    /// The ARM7 cycle the next mixer sample is made at.
    next_sample: u64,
    output: Output,
    /// Each channel muted by the listener, which the hardware knows nothing of.
    pub mute: [bool; 16],
}

impl Sound {
    pub fn new(sample_rate: u32) -> Sound {
        Sound {
            channels: [Channel::default(); 16],
            capture: [Capture::default(); 2],
            control: 0,
            // The firmware leaves the bias at 0x200.
            bias: 0x200,
            next_sample: 0,
            output: Output::new(sample_rate),
            mute: [false; 16],
        }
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

    /// Whether channel `i` is playing, and the SOUNDxCNT and SOUNDxTMR it plays with.
    pub fn channel(&self, i: usize) -> (bool, u32, u16) {
        let c = &self.channels[i];
        (c.cnt & CNT_START != 0, c.cnt, c.tmr)
    }

    /// The sample of its data channel `i` is at.
    pub fn position(&self, i: usize) -> u32 {
        self.channels[i].pos.max(0) as u32
    }

    /// A register from 0x04000400 on, by its offset from 0x04000000.
    pub fn read8(&self, offset: usize) -> u8 {
        let byte = |v: u32, at: usize| (v >> ((at & 3) * 8)) as u8;
        match offset {
            0x400..=0x4FF => {
                let c = &self.channels[(offset >> 4) & 15];
                match offset & 15 {
                    0..=3 => byte(c.cnt, offset),
                    _ => 0,
                }
            }
            0x500 | 0x501 => byte(self.control as u32, offset),
            0x504 | 0x505 => byte(self.bias as u32, offset),
            0x508 => self.capture[0].cnt,
            0x509 => self.capture[1].cnt,
            0x510..=0x513 => byte(self.capture[0].dad, offset),
            0x518..=0x51B => byte(self.capture[1].dad, offset),
            _ => 0,
        }
    }

    pub fn write8(&mut self, offset: usize, v: u8) {
        let put = |old: u32, at: usize| {
            let shift = (at & 3) * 8;
            (old & !(0xFF << shift)) | (v as u32) << shift
        };
        match offset {
            0x400..=0x4FF => {
                let c = &mut self.channels[(offset >> 4) & 15];
                match offset & 15 {
                    0..=3 => {
                        let was_on = c.cnt & CNT_START != 0;
                        c.cnt = put(c.cnt, offset) & 0xFF7F_837F;
                        if !was_on && c.cnt & CNT_START != 0 {
                            c.start();
                        }
                    }
                    4..=7 => c.sad = put(c.sad, offset) & 0x07FF_FFFC,
                    8 | 9 => c.tmr = put(c.tmr as u32, offset & 1) as u16,
                    10 | 11 => c.pnt = put(c.pnt as u32, offset & 1) as u16,
                    _ => c.len = put(c.len, offset) & 0x3F_FFFF,
                }
            }
            0x500 | 0x501 => self.control = put(self.control as u32, offset & 1) as u16 & 0xBF7F,
            0x504 | 0x505 => self.bias = put(self.bias as u32, offset & 1) as u16 & 0x3FF,
            0x508 | 0x509 => {
                let c = &mut self.capture[offset - 0x508];
                let was_on = c.running();
                c.cnt = v & 0x8F;
                if !was_on && c.running() {
                    c.pos = 0;
                    c.level = 0;
                    c.timer = self.channels[1 + (offset - 0x508) * 2].tmr as u32;
                }
            }
            0x510..=0x513 => self.capture[0].dad = put(self.capture[0].dad, offset) & 0x07FF_FFFC,
            0x514 | 0x515 => {
                self.capture[0].len = put(self.capture[0].len as u32, offset & 1) as u16
            }
            0x518..=0x51B => self.capture[1].dad = put(self.capture[1].dad, offset) & 0x07FF_FFFC,
            0x51C | 0x51D => {
                self.capture[1].len = put(self.capture[1].len as u32, offset & 1) as u16
            }
            _ => {}
        }
    }

    /// Make the mixer samples up to ARM7 cycle `now`.
    pub fn run(&mut self, now: u64, ram: &mut Ram) {
        while self.next_sample <= now {
            self.next_sample += CYCLES_PER_SAMPLE;
            self.mix(ram);
        }
    }

    fn mix(&mut self, ram: &mut Ram) {
        if self.control & 0x8000 == 0 {
            self.output.push([0.0; 2]);
            return;
        }
        let mut mixer = [0i32; 2];
        // Channels 0 to 3 by themselves, for the capture units and the output selection.
        let mut single = [[0i32; 2]; 4];
        for (i, c) in self.channels.iter_mut().enumerate() {
            let mut v = c.run(i, ram);
            if self.mute[i] {
                v = 0;
            }
            let lr = c.pan(v);
            if let Some(s) = single.get_mut(i) {
                *s = lr;
            }
            // Channels 1 and 3 can be kept out of the mixer.
            let skip =
                (i == 1 && self.control & 0x1000 != 0) || (i == 3 && self.control & 0x2000 != 0);
            if !skip {
                mixer[0] += lr[0];
                mixer[1] += lr[1];
            }
        }
        for unit in 0..2 {
            if !self.capture[unit].running() {
                continue;
            }
            let cnt = self.capture[unit].cnt;
            let v = if cnt & 0x02 != 0 {
                let mut v = single[unit * 2][unit];
                if cnt & 0x01 != 0 {
                    v += single[unit * 2 + 1][unit];
                }
                v
            } else {
                mixer[unit]
            };
            let sample = (v.clamp(-0x80_0000, 0x7F_FFFF) >> 8) as i16;
            let reload = self.channels[1 + unit * 2].tmr;
            self.capture[unit].run(reload, sample, ram);
        }
        let master = factor((self.control & 0x7F) as u32) as i64;
        let bias = self.bias as i32;
        let mut out = [0.0; 2];
        for side in 0..2 {
            let v = match (self.control >> (8 + side * 2)) & 3 {
                0 => mixer[side],
                1 => single[1][side],
                2 => single[3][side],
                _ => single[1][side] + single[3][side],
            };
            let v = ((v as i64 * master) >> 21) as i32;
            let level = (v + bias).clamp(0, 0x3FF);
            out[side] = (level - bias) as f32 / 512.0;
        }
        self.output.push(out);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write32(s: &mut Sound, offset: usize, v: u32) {
        for (i, b) in v.to_le_bytes().iter().enumerate() {
            s.write8(offset + i, *b);
        }
    }

    /// The sound switched on at full master volume, with the output at the mixer's own rate.
    fn sound() -> Sound {
        let mut s = Sound::new(NATIVE_RATE.round() as u32);
        write32(&mut s, 0x500, 0x807F);
        s
    }

    #[test]
    fn a_pulse_plays_at_its_timer() {
        let (mut s, mut ram) = (sound(), Ram::new());
        // Channel 8: a 50% pulse stepped every 32 sound clock cycles, i.e. a wave of 256
        // cycles: half a mixer sample.
        s.write8(0x488, (0x1_0000u32 - 2048) as u8);
        s.write8(0x489, ((0x1_0000u32 - 2048) >> 8) as u8);
        write32(&mut s, 0x480, 0xE340_007F);
        s.run(CYCLES_PER_SAMPLE * 3200, &mut ram);
        let out = s.take_samples();
        let left: Vec<f32> = out.iter().step_by(2).copied().collect();
        let crossings = left
            .windows(2)
            .filter(|w| w[0] <= 0.0 && w[1] > 0.0)
            .count();
        // 8 steps of 2048 clock cycles: one wave every 32 mixer samples.
        assert!((99..=101).contains(&crossings), "{crossings}");
    }

    #[test]
    fn a_one_shot_pcm_channel_stops_at_its_end() {
        let (mut s, mut ram) = (sound(), Ram::new());
        ram.load(0x0200_0000, &[0x40; 16]);
        write32(&mut s, 0x404, 0x0200_0000);
        s.write8(0x408, 0x00);
        s.write8(0x409, 0xFE);
        write32(&mut s, 0x40C, 4);
        write32(&mut s, 0x400, 0x9040_007F);
        s.run(CYCLES_PER_SAMPLE * 10, &mut ram);
        assert!(s.channel(0).0);
        s.run(CYCLES_PER_SAMPLE * 40, &mut ram);
        assert!(!s.channel(0).0);
        assert!(s.take_samples().iter().any(|&v| v > 0.1));
    }

    #[test]
    fn adpcm_decodes_from_its_header() {
        let (mut s, mut ram) = (sound(), Ram::new());
        // First sample 0x1000 at step index 0, then nibbles of +7/8 steps.
        ram.load(
            0x0200_0000,
            &[0x00, 0x10, 0x00, 0x00, 0x77, 0x77, 0x77, 0x77],
        );
        write32(&mut s, 0x404, 0x0200_0000);
        s.write8(0x408, 0x00);
        s.write8(0x409, 0xFE);
        write32(&mut s, 0x40C, 2);
        write32(&mut s, 0x400, 0xD040_007F);
        s.run(CYCLES_PER_SAMPLE * 14, &mut ram);
        let c = &s.channels[0];
        assert!(c.adpcm > 0x1000 && c.adpcm_index > 0);
    }

    #[test]
    fn a_channel_plays_what_a_capture_unit_recorded_a_buffer_before() {
        let (mut s, mut ram) = (sound(), Ram::new());
        // Channel 0: a burst of 32 samples to the left, one to a mixer sample.
        ram.load(0x0200_0000, &[0x7F; 32]);
        write32(&mut s, 0x404, 0x0200_0000);
        s.write8(0x409, 0xFE);
        write32(&mut s, 0x40C, 8);
        // Unit 0 records the left mixer round a buffer of 32 samples, and channel 1 plays
        // that buffer round at the same rate: the reverb's set-up. Only channel 1 is
        // heard, and it stays out of the mixer.
        write32(&mut s, 0x414, 0x0200_1000);
        s.write8(0x419, 0xFE);
        write32(&mut s, 0x41C, 16);
        write32(&mut s, 0x510, 0x0200_1000);
        s.write8(0x514, 16);
        write32(&mut s, 0x500, 0x917F);
        write32(&mut s, 0x400, 0x9000_007F);
        write32(&mut s, 0x410, 0xA800_007F);
        s.write8(0x508, 0x80);
        s.run(CYCLES_PER_SAMPLE * 80, &mut ram);
        let out = s.take_samples();
        let left: Vec<f32> = out.iter().step_by(2).copied().collect();
        // The burst comes back a buffer later, not as it is recorded.
        assert!(
            left[..30].iter().all(|v| v.abs() < 0.01),
            "{:?}",
            &left[..30]
        );
        assert!(left[40..60].iter().all(|&v| v > 0.1), "{:?}", &left[40..60]);
    }

    #[test]
    fn a_capture_unit_records_the_mixer() {
        let (mut s, mut ram) = (sound(), Ram::new());
        ram.load(0x0200_0000, &[0x7F; 64]);
        write32(&mut s, 0x404, 0x0200_0000);
        s.write8(0x409, 0xFE);
        write32(&mut s, 0x40C, 16);
        // Panned hard left, looping.
        write32(&mut s, 0x400, 0x8800_007F);
        // Unit 0 records the left mixer at channel 1's timer.
        s.write8(0x419, 0xFE);
        write32(&mut s, 0x510, 0x0200_1000);
        s.write8(0x514, 4);
        s.write8(0x508, 0x80);
        s.run(CYCLES_PER_SAMPLE * 12, &mut ram);
        assert_eq!(ram.read16(0x0200_1004), 0x7F00);
    }
}
