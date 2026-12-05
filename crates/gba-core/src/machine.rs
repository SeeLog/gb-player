//! The GBA memory map wired to the CPU, timers, DMA and sound.
//!
//! There is no PPU and no interrupts: video memory is plain RAM and VCOUNT follows the
//! cycle count, which is all a sound engine needs. BIOS calls are run in Rust
//! ([`crate::bios`]), so no BIOS image is needed.

use std::sync::Arc;

use crate::bios;
use crate::cpu::{Bus, Cpu, Step};
use crate::sound::Sound;

/// CPU cycles per second.
pub const CPU_CLOCK: u32 = 16_777_216;
/// Cycles per scanline and per frame (228 lines), i.e. the VBlank period.
pub const CYCLES_PER_LINE: u32 = 1232;
pub const CYCLES_PER_FRAME: u32 = CYCLES_PER_LINE * 228;

/// Address the CPU "returns" to when a host-initiated call finishes: the end of the BIOS,
/// where game code never runs.
const RETURN_ADDR: u32 = 0x0000_3FF0;
/// Stack for host-initiated calls: where games put their own user stack.
const CALL_STACK: u32 = 0x0300_7F00;
/// The scanline at which a frame starts here: games run their sound engine in VBlank.
const FIRST_LINE: u32 = 160;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CallError {
    /// The routine did not return within the cycle budget.
    Timeout { pc: u32 },
    /// The CPU met an undefined instruction.
    Undefined { pc: u32 },
    /// The routine called a BIOS function that is not emulated.
    Bios { pc: u32, function: u8 },
}

impl std::fmt::Display for CallError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            CallError::Timeout { pc } => write!(f, "routine did not return (pc={pc:08X})"),
            CallError::Undefined { pc } => write!(f, "undefined instruction (pc={pc:08X})"),
            CallError::Bios { pc, function } => {
                write!(
                    f,
                    "BIOS function {function:02X}h is not emulated (pc={pc:08X})"
                )
            }
        }
    }
}

impl std::error::Error for CallError {}

#[derive(Clone, Copy, Default)]
struct Timer {
    reload: u16,
    counter: u16,
    control: u16,
    /// Cycles not yet counted because of the prescaler.
    sub: u32,
}

impl Timer {
    fn enabled(&self) -> bool {
        self.control & 0x80 != 0
    }

    fn cascade(&self) -> bool {
        self.control & 0x04 != 0
    }

    fn prescale(&self) -> u32 {
        [1, 64, 256, 1024][(self.control & 3) as usize]
    }

    /// Cycles until the next overflow, if it counts by itself.
    fn until_overflow(&self) -> Option<u32> {
        if !self.enabled() || self.cascade() {
            return None;
        }
        let ticks = 0x1_0000 - self.counter as u32;
        Some(ticks * self.prescale() - self.sub)
    }

    /// Count `ticks`; returns the number of overflows.
    fn count(&mut self, ticks: u32) -> u32 {
        let mut overflows = 0;
        let mut left = ticks;
        while left > 0 {
            let to_wrap = 0x1_0000 - self.counter as u32;
            if left >= to_wrap {
                left -= to_wrap;
                self.counter = self.reload;
                overflows += 1;
            } else {
                self.counter += left as u16;
                left = 0;
            }
        }
        overflows
    }
}

#[derive(Clone, Copy, Default)]
struct Dma {
    src: u32,
    dst: u32,
    count: u16,
    control: u16,
    // Latched when the channel is enabled.
    cur_src: u32,
    cur_dst: u32,
}

const PAGE: usize = 0x1000;

/// RAM in pages shared between clones until written, so that a snapshot of the machine
/// costs little more than the pages the sound engine changes.
#[derive(Clone)]
struct Paged(Vec<Arc<[u8; PAGE]>>);

impl Paged {
    fn new(size: usize) -> Paged {
        // All pages start as the same page of zeros.
        let zeros = Arc::new([0; PAGE]);
        Paged((0..size / PAGE).map(|_| zeros.clone()).collect())
    }

    fn r8(&self, o: usize) -> u8 {
        self.0[o / PAGE][o % PAGE]
    }

    fn r16(&self, o: usize) -> u16 {
        le16(&self.0[o / PAGE][..], o % PAGE)
    }

    fn r32(&self, o: usize) -> u32 {
        le32(&self.0[o / PAGE][..], o % PAGE)
    }

    fn page_mut(&mut self, o: usize) -> &mut [u8; PAGE] {
        Arc::make_mut(&mut self.0[o / PAGE])
    }

    fn w8(&mut self, o: usize, v: u8) {
        self.page_mut(o)[o % PAGE] = v;
    }

    fn w16(&mut self, o: usize, v: u16) {
        put16(self.page_mut(o), o % PAGE, v);
    }

    fn w32(&mut self, o: usize, v: u32) {
        put32(self.page_mut(o), o % PAGE, v);
    }
}

#[derive(Clone)]
pub struct Memory {
    rom: Arc<[u8]>,
    ewram: Paged,
    iwram: Paged,
    io: Vec<u8>,
    palette: Vec<u8>,
    vram: Paged,
    oam: Vec<u8>,
    timers: [Timer; 4],
    dma: [Dma; 4],
    pub sound: Sound,
    /// Cycles since power-on.
    now: u64,
    /// Cycles not yet given to the sound chip.
    pending: u32,
}

const IO_SIZE: usize = 0x400;

impl Memory {
    fn vcount(&self) -> u32 {
        let line = (self.now % CYCLES_PER_FRAME as u64) as u32 / CYCLES_PER_LINE;
        (line + FIRST_LINE) % 228
    }

    fn rom_byte(&self, addr: u32) -> u8 {
        let offset = (addr & 0x01FF_FFFF) as usize;
        match self.rom.get(offset) {
            Some(&b) => b,
            // Beyond the end of the ROM the bus returns the address bits.
            None => ((offset >> 1) >> ((offset & 1) * 8)) as u8,
        }
    }

    fn io_read8(&mut self, offset: usize) -> u8 {
        match offset {
            0x004 => {
                let line = self.vcount();
                (160..227).contains(&line) as u8
            }
            0x005 => 0,
            0x006 => self.vcount() as u8,
            0x007 => 0,
            0x060..=0x0AF => self.sound.read(offset),
            0x100..=0x10F => {
                let t = &self.timers[(offset - 0x100) / 4];
                let v = if offset & 2 == 0 {
                    t.counter
                } else {
                    t.control
                };
                (v >> ((offset & 1) * 8)) as u8
            }
            _ => self.io[offset],
        }
    }

    fn io_write8(&mut self, offset: usize, v: u8) {
        if offset >= IO_SIZE {
            return;
        }
        self.io[offset] = v;
        match offset {
            0x060..=0x0AF => {
                self.flush_sound();
                self.sound.write(offset, v);
            }
            0x0B0..=0x0DF => {
                let i = (offset - 0xB0) / 12;
                let reg = (offset - 0xB0) % 12;
                let base = 0xB0 + i * 12;
                let word = |io: &[u8], at: usize| {
                    u32::from_le_bytes(io[base + at..base + at + 4].try_into().unwrap())
                };
                let d = &mut self.dma[i];
                d.src = word(&self.io, 0);
                d.dst = word(&self.io, 4);
                d.count = u16::from_le_bytes([self.io[base + 8], self.io[base + 9]]);
                let was_on = d.control & 0x8000 != 0;
                d.control = u16::from_le_bytes([self.io[base + 10], self.io[base + 11]]);
                if reg == 11 && !was_on && d.control & 0x8000 != 0 {
                    d.cur_src = d.src;
                    d.cur_dst = d.dst;
                    if (d.control >> 12) & 3 == 0 {
                        self.run_dma(i);
                    }
                }
            }
            0x100..=0x10F => {
                let i = (offset - 0x100) / 4;
                let t = &mut self.timers[i];
                match offset & 3 {
                    0 => t.reload = (t.reload & 0xFF00) | v as u16,
                    1 => t.reload = (t.reload & 0x00FF) | (v as u16) << 8,
                    2 => {
                        let was_on = t.enabled();
                        t.control = v as u16;
                        if !was_on && t.enabled() {
                            t.counter = t.reload;
                            t.sub = 0;
                        }
                    }
                    _ => {}
                }
            }
            _ => {}
        }
    }

    /// A transfer started now (immediately), or by a sound FIFO (`fifo`: four words to
    /// a fixed destination).
    fn run_dma(&mut self, i: usize) {
        self.transfer(i, false);
    }

    fn transfer(&mut self, i: usize, fifo: bool) {
        let d = self.dma[i];
        let wide = fifo || d.control & 0x0400 != 0;
        let size = if wide { 4 } else { 2 };
        let count = if fifo {
            4
        } else if d.count == 0 {
            if i == 3 {
                0x1_0000
            } else {
                0x4000
            }
        } else {
            d.count as u32
        };
        let step = |mode: u16| match mode {
            0 | 3 => size,
            1 => -size,
            _ => 0,
        };
        let src_step = step((d.control >> 7) & 3);
        let dst_step = if fifo { 0 } else { step((d.control >> 5) & 3) };
        let (mut src, mut dst) = (d.cur_src, d.cur_dst);
        for _ in 0..count {
            if wide {
                let v = self.read32(src & !3);
                self.write32(dst & !3, v);
            } else {
                let v = self.read16(src & !1);
                self.write16(dst & !1, v);
            }
            src = src.wrapping_add(src_step as u32);
            dst = dst.wrapping_add(dst_step as u32);
        }
        let d = &mut self.dma[i];
        d.cur_src = src;
        d.cur_dst = if (d.control >> 5) & 3 == 3 {
            d.dst
        } else {
            dst
        };
        let repeat = d.control & 0x0200 != 0;
        if !repeat || (d.control >> 12) & 3 == 0 {
            d.control &= !0x8000;
            self.io[0xB0 + i * 12 + 11] &= 0x7F;
        }
    }

    /// Give the sound chip the time that has passed.
    fn flush_sound(&mut self) {
        if self.pending > 0 {
            self.sound.step(self.pending);
            self.pending = 0;
        }
    }

    /// Let `cycles` pass for the timers, sound FIFOs and their DMA.
    fn tick(&mut self, cycles: u32) {
        let mut left = cycles;
        while left > 0 {
            let next = (0..2)
                .filter_map(|i| self.timers[i].until_overflow())
                .min()
                .unwrap_or(u32::MAX);
            let span = left.min(next.max(1));
            self.advance_timers(span);
            left -= span;
        }
    }

    fn advance_timers(&mut self, cycles: u32) {
        self.now += cycles as u64;
        self.pending += cycles;
        let mut carry = 0;
        for i in 0..4 {
            let t = &mut self.timers[i];
            if !t.enabled() {
                carry = 0;
                continue;
            }
            let ticks = if t.cascade() {
                carry
            } else {
                t.sub += cycles;
                let p = t.prescale();
                let n = t.sub / p;
                t.sub %= p;
                n
            };
            carry = t.count(ticks);
            if carry > 0 && i < 2 {
                self.flush_sound();
                for _ in 0..carry {
                    let wants = self.sound.timer_overflow(i);
                    for (fifo, &want) in wants.iter().enumerate() {
                        if want {
                            self.fill_fifo(fifo);
                        }
                    }
                }
            }
        }
    }

    /// FIFO A (0) or B (1) asks its DMA channel for four more words.
    fn fill_fifo(&mut self, fifo: usize) {
        let target = 0x0400_00A0 + fifo as u32 * 4;
        for i in 1..3 {
            let d = &self.dma[i];
            if d.control & 0x8000 != 0 && (d.control >> 12) & 3 == 3 && d.dst == target {
                self.transfer(i, true);
                return;
            }
        }
    }
}

impl Bus for Memory {
    fn read8(&mut self, addr: u32) -> u8 {
        match addr >> 24 {
            0x02 => self.ewram.r8((addr & 0x3FFFF) as usize),
            0x03 => self.iwram.r8((addr & 0x7FFF) as usize),
            0x04 => {
                let offset = (addr & 0xFF_FFFF) as usize;
                if offset < IO_SIZE {
                    self.io_read8(offset)
                } else {
                    0
                }
            }
            0x05 => self.palette[(addr & 0x3FF) as usize],
            0x06 => self.vram.r8(vram_index(addr)),
            0x07 => self.oam[(addr & 0x3FF) as usize],
            0x08..=0x0D => self.rom_byte(addr),
            0x0E | 0x0F => 0xFF,
            _ => 0,
        }
    }

    fn read16(&mut self, addr: u32) -> u16 {
        match addr >> 24 {
            0x02 => self.ewram.r16((addr & 0x3FFFF) as usize),
            0x03 => self.iwram.r16((addr & 0x7FFF) as usize),
            0x08..=0x0D => {
                let o = (addr & 0x01FF_FFFF) as usize;
                if o + 1 < self.rom.len() {
                    le16(&self.rom, o)
                } else {
                    (o >> 1) as u16
                }
            }
            _ => u16::from_le_bytes([self.read8(addr), self.read8(addr | 1)]),
        }
    }

    fn read32(&mut self, addr: u32) -> u32 {
        match addr >> 24 {
            0x02 => self.ewram.r32((addr & 0x3FFFF) as usize),
            0x03 => self.iwram.r32((addr & 0x7FFF) as usize),
            0x08..=0x0D => {
                let o = (addr & 0x01FF_FFFF) as usize;
                if o + 3 < self.rom.len() {
                    le32(&self.rom, o)
                } else {
                    self.read16(addr) as u32 | (self.read16(addr | 2) as u32) << 16
                }
            }
            _ => self.read16(addr) as u32 | (self.read16(addr | 2) as u32) << 16,
        }
    }

    fn write8(&mut self, addr: u32, v: u8) {
        match addr >> 24 {
            0x02 => self.ewram.w8((addr & 0x3FFFF) as usize, v),
            0x03 => self.iwram.w8((addr & 0x7FFF) as usize, v),
            0x04 => self.io_write8((addr & 0xFF_FFFF) as usize, v),
            0x05 => self.palette[(addr & 0x3FF) as usize] = v,
            0x06 => self.vram.w8(vram_index(addr), v),
            0x07 => self.oam[(addr & 0x3FF) as usize] = v,
            _ => {}
        }
    }

    fn write16(&mut self, addr: u32, v: u16) {
        match addr >> 24 {
            0x02 => self.ewram.w16((addr & 0x3FFFF) as usize, v),
            0x03 => self.iwram.w16((addr & 0x7FFF) as usize, v),
            _ => {
                let [a, b] = v.to_le_bytes();
                self.write8(addr, a);
                self.write8(addr | 1, b);
            }
        }
    }

    fn write32(&mut self, addr: u32, v: u32) {
        match addr >> 24 {
            0x02 => self.ewram.w32((addr & 0x3FFFF) as usize, v),
            0x03 => self.iwram.w32((addr & 0x7FFF) as usize, v),
            _ => {
                self.write16(addr, v as u16);
                self.write16(addr | 2, (v >> 16) as u16);
            }
        }
    }
}

fn vram_index(addr: u32) -> usize {
    let o = (addr & 0x1FFFF) as usize;
    if o >= 0x18000 {
        o - 0x8000
    } else {
        o
    }
}

fn le16(m: &[u8], o: usize) -> u16 {
    u16::from_le_bytes([m[o], m[o + 1]])
}

fn le32(m: &[u8], o: usize) -> u32 {
    u32::from_le_bytes([m[o], m[o + 1], m[o + 2], m[o + 3]])
}

fn put16(m: &mut [u8], o: usize, v: u16) {
    m[o..o + 2].copy_from_slice(&v.to_le_bytes());
}

fn put32(m: &mut [u8], o: usize, v: u32) {
    m[o..o + 4].copy_from_slice(&v.to_le_bytes());
}

/// A GBA reduced to what a sound driver needs. A clone is a snapshot of the whole machine;
/// it shares the ROM and the RAM pages neither has written since.
#[derive(Clone)]
pub struct Machine {
    pub cpu: Cpu,
    pub mem: Memory,
}

impl Machine {
    pub fn new(rom: Arc<[u8]>, sample_rate: u32) -> Machine {
        Machine {
            cpu: Cpu::new(),
            mem: Memory {
                rom,
                ewram: Paged::new(0x40000),
                iwram: Paged::new(0x8000),
                io: vec![0; IO_SIZE],
                palette: vec![0; 0x400],
                vram: Paged::new(0x18000),
                oam: vec![0; 0x400],
                timers: [Timer::default(); 4],
                dma: [Dma::default(); 4],
                sound: Sound::new(sample_rate),
                now: 0,
                pending: 0,
            },
        }
    }

    pub fn rom(&self) -> &[u8] {
        &self.mem.rom
    }

    pub fn read8(&mut self, addr: u32) -> u8 {
        self.mem.read8(addr)
    }

    pub fn read16(&mut self, addr: u32) -> u16 {
        self.mem.read16(addr & !1)
    }

    pub fn read32(&mut self, addr: u32) -> u32 {
        self.mem.read32(addr & !3)
    }

    pub fn write8(&mut self, addr: u32, v: u8) {
        self.mem.write8(addr, v)
    }

    pub fn write16(&mut self, addr: u32, v: u16) {
        self.mem.write16(addr & !1, v)
    }

    pub fn write32(&mut self, addr: u32, v: u32) {
        self.mem.write32(addr & !3, v)
    }

    /// Cycles since power-on.
    pub fn now(&self) -> u64 {
        self.mem.now
    }

    /// Call the routine at `addr` (bit 0 set for Thumb) with up to four arguments and run
    /// until it returns. Time passes for the timers and sound while it runs. Returns r0.
    pub fn call(&mut self, addr: u32, args: &[u32], max_cycles: u64) -> Result<u32, CallError> {
        let cpu = &mut self.cpu;
        cpu.r[..args.len()].copy_from_slice(args);
        cpu.r[13] = CALL_STACK;
        cpu.r[14] = RETURN_ADDR;
        cpu.jump(addr);
        let start = self.mem.now;
        while self.cpu.pc() & !1 != RETURN_ADDR {
            if self.mem.now - start > max_cycles {
                return Err(CallError::Timeout { pc: self.cpu.pc() });
            }
            let pc = self.cpu.pc();
            match self.cpu.step(&mut self.mem) {
                Step::Ran(c) => self.mem.tick(c),
                Step::Swi(function) => {
                    let c = bios::call(&mut self.cpu, &mut self.mem, function)
                        .ok_or(CallError::Bios { pc, function })?;
                    self.mem.tick(c);
                }
                Step::Undefined => return Err(CallError::Undefined { pc }),
            }
        }
        Ok(self.cpu.r[0])
    }

    /// Let time pass without running the CPU, up to the start of the next frame.
    pub fn finish_frame(&mut self) {
        let into = (self.mem.now % CYCLES_PER_FRAME as u64) as u32;
        if into != 0 {
            self.mem.tick(CYCLES_PER_FRAME - into);
        }
        self.mem.flush_sound();
    }

    /// Let `cycles` pass without running the CPU.
    pub fn idle(&mut self, cycles: u32) {
        self.mem.tick(cycles);
        self.mem.flush_sound();
    }

    /// A hash of the RAM a game keeps its state in (EWRAM and IWRAM). Equal hashes at
    /// frame boundaries mean the sound engine is in the same state.
    pub fn state_hash(&self) -> u64 {
        let mut h: u64 = 0xcbf2_9ce4_8422_2325;
        for page in self.mem.ewram.0.iter().chain(&self.mem.iwram.0) {
            let (chunks, _) = page.as_chunks::<8>();
            for c in chunks {
                h = (h ^ u64::from_le_bytes(*c))
                    .wrapping_mul(0x0000_0100_0000_01B3)
                    .rotate_left(23);
            }
        }
        h
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn machine(code: &[u16]) -> Machine {
        let mut rom = vec![0u8; 0x200];
        for (i, op) in code.iter().enumerate() {
            rom[i * 2..i * 2 + 2].copy_from_slice(&op.to_le_bytes());
        }
        Machine::new(rom.into(), 48_000)
    }

    #[test]
    fn a_call_returns_r0() {
        // movs r0, #42; bx lr
        let mut m = machine(&[0x202A, 0x4770]);
        assert_eq!(m.call(0x0800_0001, &[], 1000), Ok(42));
    }

    #[test]
    fn a_call_that_never_returns_times_out() {
        // b .
        let mut m = machine(&[0xE7FE]);
        assert!(matches!(
            m.call(0x0800_0001, &[], 1000),
            Err(CallError::Timeout { .. })
        ));
    }

    #[test]
    fn vcount_follows_the_cycles_and_frames_start_in_vblank() {
        let mut m = machine(&[]);
        assert_eq!(m.read8(0x0400_0006), 160);
        m.idle(CYCLES_PER_LINE * 70);
        assert_eq!(m.read8(0x0400_0006), 2);
        m.finish_frame();
        assert_eq!(m.read8(0x0400_0006), 160);
    }

    #[test]
    fn a_timer_reloads_on_overflow() {
        let mut m = machine(&[]);
        m.write32(0x0400_0100, 0x0080_FFF0); // reload 0xFFF0, enable, prescaler 1
        m.idle(0x10 + 3);
        assert_eq!(m.read16(0x0400_0100), 0xFFF3);
    }

    #[test]
    fn immediate_dma_copies_words() {
        let mut m = machine(&[]);
        m.write32(0x0200_0000, 0x1234_5678);
        m.write32(0x0400_00D4, 0x0200_0000);
        m.write32(0x0400_00D8, 0x0300_0000);
        m.write32(0x0400_00DC, 0x8400_0001); // 1 word, 32-bit, enable
        assert_eq!(m.read32(0x0300_0000), 0x1234_5678);
        assert_eq!(m.read16(0x0400_00DE) & 0x8000, 0);
    }
}
