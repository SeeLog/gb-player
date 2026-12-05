//! GBA sound: the Game Boy's four channels (from `gb-core`) plus Direct Sound A and B,
//! two FIFOs of 8-bit samples played at the rate of a timer.
//!
//! Levels follow mGBA. A Game Boy channel at full volume (with NR50 and SOUNDCNT_H at
//! their maximum) swings 240 steps of the 10-bit output, and a Direct Sound sample at 100%
//! is the sample times 4, so a full-scale FIFO is about four such channels.

use gb_core::Apu;

/// Bytes a FIFO holds.
const FIFO_SIZE: usize = 32;
/// One Game Boy channel at full volume in `Apu` units is 120 steps of the 10-bit output.
const STEPS_PER_UNIT: f32 = 120.0;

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

#[derive(Clone)]
pub struct Sound {
    pub apu: Apu,
    fifo: [Fifo; 2],
    /// 0x04000060-0x040000AF as last written.
    regs: [u8; 0x50],
    /// User volume of Direct Sound A and B, from 0 to 1.
    pub fifo_gain: [f32; 2],
}

/// The Game Boy register for a GBA PSG register offset.
fn gb_register(offset: usize) -> Option<u16> {
    Some(match offset {
        0x60 => 0xFF10,
        0x62 => 0xFF11,
        0x63 => 0xFF12,
        0x64 => 0xFF13,
        0x65 => 0xFF14,
        0x68 => 0xFF16,
        0x69 => 0xFF17,
        0x6C => 0xFF18,
        0x6D => 0xFF19,
        0x70 => 0xFF1A,
        0x72 => 0xFF1B,
        0x73 => 0xFF1C,
        0x74 => 0xFF1D,
        0x75 => 0xFF1E,
        0x78 => 0xFF20,
        0x79 => 0xFF21,
        0x7C => 0xFF22,
        0x7D => 0xFF23,
        0x80 => 0xFF24,
        0x81 => 0xFF25,
        _ => return None,
    })
}

impl Sound {
    pub fn new(sample_rate: u32) -> Sound {
        let mut s = Sound {
            apu: Apu::new(sample_rate),
            fifo: Default::default(),
            regs: [0; 0x50],
            fifo_gain: [1.0; 2],
        };
        s.update_mix();
        s
    }

    fn cnt_h(&self) -> u16 {
        u16::from_le_bytes([self.regs[0x22], self.regs[0x23]])
    }

    fn enabled(&self) -> bool {
        self.regs[0x24] & 0x80 != 0
    }

    pub fn read(&self, offset: usize) -> u8 {
        match offset {
            0x84 => self.apu.read(0xFF26) & 0x8F,
            0x90..=0x9F => self.apu.read_wave_gba(offset - 0x90),
            0xA0..=0xAF => 0,
            _ => match gb_register(offset) {
                Some(addr) => self.apu.read(addr),
                None => self.regs[offset - 0x60],
            },
        }
    }

    pub fn write(&mut self, offset: usize, v: u8) {
        self.regs[offset - 0x60] = v;
        match offset {
            0x70 => self.apu.write_nr30_gba(v),
            0x73 => self.apu.write_nr32_gba(v),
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
            0x84 => self.apu.write(0xFF26, v & 0x80),
            0x90..=0x9F => self.apu.write_wave_gba(offset - 0x90, v),
            0xA0..=0xA3 => self.fifo[0].push(v),
            0xA4..=0xA7 => self.fifo[1].push(v),
            _ => {
                if let Some(addr) = gb_register(offset) {
                    self.apu.write(addr, v);
                }
            }
        }
        self.update_mix();
    }

    /// Timer 0 or 1 overflowed: the FIFOs it drives play their next sample. Returns which
    /// FIFOs are half empty and want more from DMA.
    pub fn timer_overflow(&mut self, timer: usize) -> [bool; 2] {
        let cnt = self.cnt_h();
        let mut wants = [false; 2];
        for (i, want) in wants.iter_mut().enumerate() {
            let uses = ((cnt >> (10 + 4 * i)) & 1) as usize;
            if uses == timer {
                self.fifo[i].pop();
                *want = self.fifo[i].len <= FIFO_SIZE / 2;
            }
        }
        self.update_mix();
        wants
    }

    /// Advance by `cycles` of the Game Boy clock (a quarter of the GBA's).
    pub fn step(&mut self, cycles: u32) {
        self.apu.step(cycles);
    }

    fn update_mix(&mut self) {
        let cnt = self.cnt_h();
        self.apu.psg_scale = match cnt & 3 {
            0 => 0.25,
            1 => 0.5,
            _ => 1.0,
        };
        let mut out = [0.0f32; 2];
        if self.enabled() {
            for (i, fifo) in self.fifo.iter().enumerate() {
                let full = cnt & (4 << i) != 0;
                let level = fifo.sample as f32 * if full { 4.0 } else { 2.0 } / STEPS_PER_UNIT
                    * self.fifo_gain[i];
                // Bits 8/12: right, 9/13: left.
                if cnt & (0x200 << (4 * i)) != 0 {
                    out[0] += level;
                }
                if cnt & (0x100 << (4 * i)) != 0 {
                    out[1] += level;
                }
            }
        }
        self.apu.external = out;
    }
}
