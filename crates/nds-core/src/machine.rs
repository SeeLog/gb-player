//! The ARM7 side of a DS: its memory map wired to the CPU, interrupts, timers, the video
//! counters, the IPC with the ARM9, the SPI bus and sound.
//!
//! The ARM9 is not emulated. Whoever drives the machine stands in for it at the IPC
//! registers ([`Machine::ipc_send`] and the like) and in main memory, which both CPUs share.
//! BIOS calls are run in Rust ([`crate::bios`]), so no BIOS image is needed; the IRQ vector
//! holds the few instructions that pass an interrupt on to the game's handler.

use std::collections::VecDeque;

use crate::bios;
use crate::cpu::{Bus, Cpu, Step};
use crate::firmware::Spi;
use crate::ram::Ram;
use crate::sound::Sound;

/// ARM7 cycles per second: the bus clock, which the timers count too.
pub const CPU_CLOCK: u32 = 33_513_982;
/// Cycles per scanline and per frame (263 lines).
pub const CYCLES_PER_LINE: u32 = 2130;
pub const LINES: u32 = 263;
pub const CYCLES_PER_FRAME: u32 = CYCLES_PER_LINE * LINES;

pub const IRQ_VBLANK: u32 = 0;
const IRQ_VCOUNT: u32 = 2;
const IRQ_TIMER0: u32 = 3;
const IRQ_IPC_SYNC: u32 = 16;
const IRQ_IPC_SEND_EMPTY: u32 = 17;
const IRQ_IPC_RECV: u32 = 18;
const IRQ_SPI: u32 = 23;

/// Why the CPU cannot go on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Fault {
    /// It met an undefined instruction.
    Undefined { pc: u32 },
    /// It called a BIOS function that is not emulated.
    Bios { pc: u32, function: u8 },
}

impl std::fmt::Display for Fault {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Fault::Undefined { pc } => write!(f, "undefined instruction (pc={pc:08X})"),
            Fault::Bios { pc, function } => {
                write!(
                    f,
                    "BIOS function {function:02X}h is not emulated (pc={pc:08X})"
                )
            }
        }
    }
}

impl std::error::Error for Fault {}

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
    fn until_overflow(&self) -> Option<u64> {
        if !self.enabled() || self.cascade() {
            return None;
        }
        let ticks = 0x1_0000 - self.counter as u64;
        Some(ticks * self.prescale() as u64 - self.sub as u64)
    }

    /// Count `ticks`; returns the number of overflows.
    fn count(&mut self, ticks: u64) -> u32 {
        let mut overflows = 0;
        let mut left = ticks;
        while left > 0 {
            let to_wrap = 0x1_0000 - self.counter as u64;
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

const FIFO_SIZE: usize = 16;

/// The IPC registers: four bits each way (IPCSYNC) and a FIFO of sixteen words each way.
#[derive(Clone, Default)]
struct Ipc {
    to_arm7: VecDeque<u32>,
    from_arm7: VecDeque<u32>,
    /// The four bits each side shows the other.
    arm9_sync: u8,
    arm7_sync: u8,
    /// IPCSYNC bit 14 and IPCFIFOCNT bits 2, 10, 14 and 15, as the ARM7 set them.
    sync_irq: bool,
    control: u16,
    last_received: u32,
    /// The ARM7 asked for the ARM9's IPCSYNC interrupt.
    arm9_irq: bool,
}

const FIFO_SEND_IRQ: u16 = 1 << 2;
const FIFO_RECV_IRQ: u16 = 1 << 10;
const FIFO_ERROR: u16 = 1 << 14;
const FIFO_ENABLE: u16 = 1 << 15;

const IO_SIZE: usize = 0x520;

/// The instructions at the IRQ vector, as in the BIOS: save the registers the handler may
/// change, call the handler whose address the game keeps at the top of the ARM7's RAM, and
/// return from the exception.
const IRQ_ENTRY: [u32; 6] = [
    0xE92D_500F, // stmfd sp!, {r0-r3, r12, lr}
    0xE3A0_0301, // mov   r0, #0x04000000
    0xE28F_E000, // add   lr, pc, #0
    0xE510_F004, // ldr   pc, [r0, #-4]
    0xE8BD_500F, // ldmfd sp!, {r0-r3, r12, lr}
    0xE25E_F004, // subs  pc, lr, #4
];

#[derive(Clone)]
pub struct Memory {
    pub ram: Ram,
    pub sound: Sound,
    /// Registers with nothing behind them, as last written.
    io: Vec<u8>,
    timers: [Timer; 4],
    /// The cycle the timers have counted up to.
    timers_at: u64,
    ipc: Ipc,
    spi: Spi,
    pub(crate) ime: bool,
    ie: u32,
    irf: u32,
    dispstat: u16,
    /// Cycles since power-on, and the cycle of the next timer overflow or scanline.
    now: u64,
    next_event: u64,
    next_line: u64,
    line: u32,
    /// The CPU waits for an interrupt.
    pub(crate) halted: bool,
}

impl Memory {
    fn new(sample_rate: u32) -> Memory {
        Memory {
            ram: Ram::new(),
            sound: Sound::new(sample_rate),
            io: vec![0; IO_SIZE],
            timers: [Timer::default(); 4],
            timers_at: 0,
            ipc: Ipc::default(),
            spi: Spi::new(),
            ime: false,
            ie: 0,
            irf: 0,
            dispstat: 0,
            now: 0,
            next_event: CYCLES_PER_LINE as u64,
            next_line: CYCLES_PER_LINE as u64,
            line: 0,
            halted: false,
        }
    }

    fn raise(&mut self, irq: u32) {
        self.irf |= 1 << irq;
    }

    /// Whether an enabled interrupt is waiting, which also ends a halt.
    fn irq_waiting(&self) -> bool {
        self.ie & self.irf != 0
    }

    // ------------------------------------------------------------ time

    /// Let `cycles` pass.
    fn advance(&mut self, cycles: u64) {
        self.now += cycles;
        while self.now >= self.next_event {
            self.event();
        }
    }

    /// Bring everything up to the next event's time and find the one after.
    fn event(&mut self) {
        let now = self.now;
        // Events are handled at their own time, so that a long halt misses none.
        self.now = self.next_event.min(now);
        self.sync_timers();
        while self.next_line <= self.now {
            self.next_line += CYCLES_PER_LINE as u64;
            self.start_line();
        }
        self.sound.run(self.now, &mut self.ram);
        self.schedule();
        self.now = now;
    }

    fn schedule(&mut self) {
        let timer = self
            .timers
            .iter()
            .filter_map(Timer::until_overflow)
            .min()
            .map_or(u64::MAX, |c| self.timers_at + c);
        self.next_event = timer.min(self.next_line).max(self.now + 1);
    }

    fn start_line(&mut self) {
        self.line = (self.line + 1) % LINES;
        if self.line == 192 && self.dispstat & 0x08 != 0 {
            self.raise(IRQ_VBLANK);
        }
        if self.line == self.vcount_match() && self.dispstat & 0x20 != 0 {
            self.raise(IRQ_VCOUNT);
        }
    }

    fn vcount_match(&self) -> u32 {
        ((self.dispstat >> 8) | ((self.dispstat & 0x80) << 1)) as u32
    }

    /// Count the cycles since the timers were last brought up to date.
    fn sync_timers(&mut self) {
        let mut left = self.now - self.timers_at;
        self.timers_at = self.now;
        while left > 0 {
            let next = self
                .timers
                .iter()
                .filter_map(Timer::until_overflow)
                .min()
                .unwrap_or(u64::MAX);
            let span = left.min(next.max(1));
            let mut carry = 0;
            for i in 0..4 {
                let t = &mut self.timers[i];
                if !t.enabled() {
                    carry = 0;
                    continue;
                }
                let ticks = if t.cascade() {
                    carry as u64
                } else {
                    let total = t.sub as u64 + span;
                    let p = t.prescale() as u64;
                    t.sub = (total % p) as u32;
                    total / p
                };
                carry = t.count(ticks);
                if carry > 0 && t.control & 0x40 != 0 {
                    self.irf |= 1 << (IRQ_TIMER0 + i as u32);
                }
            }
            left -= span;
        }
    }

    // ------------------------------------------------------------ IPC

    /// What the ARM7 reads from IPCFIFOCNT.
    fn fifo_status(&self) -> u16 {
        let ipc = &self.ipc;
        ipc.control
            | ipc.from_arm7.is_empty() as u16
            | ((ipc.from_arm7.len() == FIFO_SIZE) as u16) << 1
            | (ipc.to_arm7.is_empty() as u16) << 8
            | ((ipc.to_arm7.len() == FIFO_SIZE) as u16) << 9
    }

    fn write_fifo_control(&mut self, v: u16) {
        let old = self.ipc.control;
        if v & 0x08 != 0 {
            self.ipc.from_arm7.clear();
        }
        let mut control = (old & FIFO_ERROR) | (v & (FIFO_SEND_IRQ | FIFO_RECV_IRQ | FIFO_ENABLE));
        if v & FIFO_ERROR != 0 {
            control &= !FIFO_ERROR;
        }
        self.ipc.control = control;
        // Enabling an interrupt whose condition already holds raises it.
        if control & !old & FIFO_SEND_IRQ != 0 && self.ipc.from_arm7.is_empty() {
            self.raise(IRQ_IPC_SEND_EMPTY);
        }
        if control & !old & FIFO_RECV_IRQ != 0 && !self.ipc.to_arm7.is_empty() {
            self.raise(IRQ_IPC_RECV);
        }
    }

    fn fifo_send(&mut self, v: u32) {
        if self.ipc.control & FIFO_ENABLE == 0 {
            return;
        }
        if self.ipc.from_arm7.len() == FIFO_SIZE {
            self.ipc.control |= FIFO_ERROR;
        } else {
            self.ipc.from_arm7.push_back(v);
        }
    }

    fn fifo_receive(&mut self) -> u32 {
        if self.ipc.control & FIFO_ENABLE == 0 {
            return self.ipc.last_received;
        }
        match self.ipc.to_arm7.pop_front() {
            Some(v) => self.ipc.last_received = v,
            None => self.ipc.control |= FIFO_ERROR,
        }
        self.ipc.last_received
    }

    // ------------------------------------------------------------ registers

    fn io_read16(&mut self, offset: usize) -> u16 {
        match offset {
            0x004 => {
                let in_line = CYCLES_PER_LINE as u64 - (self.next_line - self.now).min(2129);
                let vblank = (192..LINES - 1).contains(&self.line);
                self.dispstat & 0xFFB8
                    | vblank as u16
                    | ((in_line >= 1606) as u16) << 1
                    | ((self.line == self.vcount_match()) as u16) << 2
            }
            0x006 => self.line as u16,
            0x100..=0x10E => {
                self.sync_timers();
                let t = &self.timers[(offset - 0x100) / 4];
                if offset & 2 == 0 {
                    t.counter
                } else {
                    t.control
                }
            }
            // No button held, the pen up and the lid open.
            0x130 => 0x03FF,
            0x136 => 0x007F,
            0x180 => {
                self.ipc.arm9_sync as u16
                    | (self.ipc.arm7_sync as u16) << 8
                    | (self.ipc.sync_irq as u16) << 14
            }
            0x184 => self.fifo_status(),
            0x1C0 => self.spi.control(),
            0x1C2 => self.spi.data() as u16,
            0x208 => self.ime as u16,
            0x210 => self.ie as u16,
            0x212 => (self.ie >> 16) as u16,
            0x214 => self.irf as u16,
            0x216 => (self.irf >> 16) as u16,
            // All of the shared work RAM is the ARM7's.
            0x240 => 0x0300,
            0x400..=0x51E => {
                self.sound.run(self.now, &mut self.ram);
                u16::from_le_bytes([self.sound.read8(offset), self.sound.read8(offset + 1)])
            }
            _ if offset + 1 < IO_SIZE => u16::from_le_bytes([self.io[offset], self.io[offset + 1]]),
            _ => 0,
        }
    }

    fn io_write16(&mut self, offset: usize, v: u16) {
        if offset + 1 < IO_SIZE {
            self.io[offset..offset + 2].copy_from_slice(&v.to_le_bytes());
        }
        match offset {
            0x004 => self.dispstat = v & 0xFFB8,
            0x0B0..=0x0DE => {
                let channel = (offset - 0xB0) / 12;
                if (offset - 0xB0) % 12 == 10 && v & 0x8000 != 0 {
                    self.run_dma(channel);
                }
            }
            0x100..=0x10E => {
                self.sync_timers();
                let t = &mut self.timers[(offset - 0x100) / 4];
                if offset & 2 == 0 {
                    t.reload = v;
                } else {
                    let was_on = t.enabled();
                    t.control = v & 0xC7;
                    if !was_on && t.enabled() {
                        t.counter = t.reload;
                        t.sub = 0;
                    }
                }
                self.schedule();
            }
            0x180 => {
                self.ipc.arm7_sync = (v >> 8) as u8 & 15;
                self.ipc.sync_irq = v & 0x4000 != 0;
                if v & 0x2000 != 0 {
                    self.ipc.arm9_irq = true;
                }
            }
            0x184 => self.write_fifo_control(v),
            0x1C0 => self.spi.set_control(v),
            0x1C2 => {
                if self.spi.transfer(v as u8) {
                    self.raise(IRQ_SPI);
                }
            }
            0x208 => self.ime = v & 1 != 0,
            0x210 => self.ie = (self.ie & 0xFFFF_0000) | v as u32,
            0x212 => self.ie = (self.ie & 0x0000_FFFF) | (v as u32) << 16,
            0x214 => self.irf &= !(v as u32),
            0x216 => self.irf &= !((v as u32) << 16),
            0x300 => {
                // POSTFLG stays set; HALTCNT in the high byte halts.
                self.io[0x300] = 1;
                if v >> 14 != 0 {
                    self.halted = true;
                }
            }
            0x400..=0x51E => {
                self.sound.run(self.now, &mut self.ram);
                let [a, b] = v.to_le_bytes();
                self.sound.write8(offset, a);
                self.sound.write8(offset + 1, b);
            }
            _ => {}
        }
    }

    fn io_write8(&mut self, offset: usize, v: u8) {
        match offset {
            // Bytes that act by themselves.
            0x400..=0x51F => {
                self.sound.run(self.now, &mut self.ram);
                self.sound.write8(offset, v);
            }
            0x214..=0x217 => self.irf &= !((v as u32) << ((offset - 0x214) * 8)),
            0x301 => {
                if v >> 6 != 0 {
                    self.halted = true;
                }
            }
            0x1C2 => self.io_write16(offset, v as u16),
            0x1C3 => {}
            _ => {
                let old = self.io_read16(offset & !1);
                let shift = (offset & 1) * 8;
                let v = (old & !(0xFF << shift)) | (v as u16) << shift;
                self.io_write16(offset & !1, v);
            }
        }
    }

    /// A transfer that starts at once; nothing a sound driver does needs the other timings.
    fn run_dma(&mut self, i: usize) {
        let base = 0xB0 + i * 12;
        let word = |io: &[u8], at: usize| u32::from_le_bytes(io[at..at + 4].try_into().unwrap());
        let control = word(&self.io, base + 8);
        if (control >> 28) & 3 != 0 {
            return;
        }
        let (mut src, mut dst) = (word(&self.io, base), word(&self.io, base + 4));
        let wide = control & (1 << 26) != 0;
        let size: u32 = if wide { 4 } else { 2 };
        let mask = if i == 3 { 0xFFFF } else { 0x3FFF };
        let count = match control & mask {
            0 => mask + 1,
            n => n,
        };
        let step = |mode: u32| match mode {
            0 | 3 => size,
            1 => size.wrapping_neg(),
            _ => 0,
        };
        let (src_step, dst_step) = (step((control >> 23) & 3), step((control >> 21) & 3));
        for _ in 0..count {
            if wide {
                let v = self.read32(src & !3);
                self.write32(dst & !3, v);
            } else {
                let v = self.read16(src & !1);
                self.write16(dst & !1, v);
            }
            src = src.wrapping_add(src_step);
            dst = dst.wrapping_add(dst_step);
        }
        self.io[base + 11] &= 0x7F;
    }
}

impl Bus for Memory {
    fn read8(&mut self, addr: u32) -> u8 {
        match addr >> 24 {
            0x02 | 0x03 => self.ram.read8(addr),
            _ => (self.read16(addr & !1) >> ((addr & 1) * 8)) as u8,
        }
    }

    fn read16(&mut self, addr: u32) -> u16 {
        match addr >> 24 {
            0x02 | 0x03 => self.ram.read16(addr),
            0x04 if addr & 0x00FF_FFFF < IO_SIZE as u32 => self.io_read16((addr & 0xFFE) as usize),
            0x00 => (self.read32(addr & !3) >> ((addr & 2) * 8)) as u16,
            // No cartridge in the GBA slot.
            0x08..=0x0A => 0xFFFF,
            _ => 0,
        }
    }

    fn read32(&mut self, addr: u32) -> u32 {
        match addr >> 24 {
            0x00 => {
                let i = (addr as usize).wrapping_sub(0x18) / 4;
                IRQ_ENTRY.get(i).copied().unwrap_or(0)
            }
            0x02 | 0x03 => self.ram.read32(addr),
            0x04 if addr == 0x0410_0000 => self.fifo_receive(),
            _ => self.read16(addr) as u32 | (self.read16(addr | 2) as u32) << 16,
        }
    }

    fn write8(&mut self, addr: u32, v: u8) {
        match addr >> 24 {
            0x02 | 0x03 => self.ram.write8(addr, v),
            0x04 if addr & 0x00FF_FFFF < IO_SIZE as u32 => {
                self.io_write8((addr & 0xFFF) as usize, v)
            }
            _ => {}
        }
    }

    fn write16(&mut self, addr: u32, v: u16) {
        match addr >> 24 {
            0x02 | 0x03 => self.ram.write16(addr, v),
            0x04 if addr & 0x00FF_FFFF < IO_SIZE as u32 => {
                self.io_write16((addr & 0xFFE) as usize, v)
            }
            _ => {}
        }
    }

    fn write32(&mut self, addr: u32, v: u32) {
        match addr >> 24 {
            0x02 | 0x03 => self.ram.write32(addr, v),
            0x04 if addr == 0x0400_0188 => self.fifo_send(v),
            0x04 => {
                self.write16(addr, v as u16);
                self.write16(addr | 2, (v >> 16) as u16);
            }
            _ => {}
        }
    }
}

/// The ARM7 side of a DS, reduced to what a sound driver needs. A clone is a snapshot of
/// the whole machine; it shares the RAM pages neither has written since.
#[derive(Clone)]
pub struct Machine {
    pub cpu: Cpu,
    pub mem: Memory,
}

impl Machine {
    /// A machine as the firmware leaves it when it starts a game: the ARM7's program
    /// (`arm7`) at `load`, about to run from `entry`.
    pub fn new(arm7: &[u8], load: u32, entry: u32, sample_rate: u32) -> Machine {
        let mut cpu = Cpu::new();
        // The stacks the BIOS sets up, in system mode.
        cpu.set_sp(0x12, 0x0380_FF80);
        cpu.set_sp(0x13, 0x0380_FFC0);
        cpu.set_cpsr(0x1F);
        cpu.r[13] = 0x0380_FD80;
        cpu.r[14] = entry;
        cpu.r[12] = entry;
        cpu.jump(entry);
        let mut mem = Memory::new(sample_rate);
        mem.ram.load(load, arm7);
        mem.io[0x300] = 1;
        Machine { cpu, mem }
    }

    /// Cycles since power-on.
    pub fn now(&self) -> u64 {
        self.mem.now
    }

    /// Run the CPU, or wait with it for an interrupt, for `cycles`.
    pub fn run(&mut self, cycles: u64) -> Result<(), Fault> {
        let end = self.mem.now + cycles;
        while self.mem.now < end {
            if self.mem.irq_waiting() {
                self.mem.halted = false;
                if self.mem.ime && self.cpu.irq_enabled() {
                    self.cpu.irq();
                }
            }
            if self.mem.halted {
                let to = end.min(self.mem.next_event);
                self.mem.advance(to - self.mem.now);
                continue;
            }
            let pc = self.cpu.pc();
            match self.cpu.step(&mut self.mem) {
                Step::Ran(c) => self.mem.advance(c as u64),
                Step::Swi(function) => {
                    let c = bios::call(&mut self.cpu, &mut self.mem, function)
                        .ok_or(Fault::Bios { pc, function })?;
                    self.mem.advance(c as u64);
                }
                Step::Undefined => return Err(Fault::Undefined { pc }),
            }
        }
        self.mem.sound.run(self.mem.now, &mut self.mem.ram);
        Ok(())
    }

    /// Whether the CPU waits for an interrupt.
    pub fn halted(&self) -> bool {
        self.mem.halted
    }

    // ------------------------------------------------------------ the ARM9's side

    /// Send a word to the ARM7 through the FIFO, as the ARM9 does; `false` if it is full.
    pub fn ipc_send(&mut self, v: u32) -> bool {
        let ipc = &mut self.mem.ipc;
        if ipc.to_arm7.len() == FIFO_SIZE {
            return false;
        }
        ipc.to_arm7.push_back(v);
        if ipc.to_arm7.len() == 1 && ipc.control & FIFO_RECV_IRQ != 0 {
            self.mem.raise(IRQ_IPC_RECV);
        }
        true
    }

    /// Take the next word the ARM7 sent through the FIFO.
    pub fn ipc_receive(&mut self) -> Option<u32> {
        let ipc = &mut self.mem.ipc;
        let v = ipc.from_arm7.pop_front()?;
        if ipc.from_arm7.is_empty() && ipc.control & FIFO_SEND_IRQ != 0 {
            self.mem.raise(IRQ_IPC_SEND_EMPTY);
        }
        Some(v)
    }

    /// The four IPCSYNC bits the ARM7 shows the ARM9.
    pub fn ipc_sync(&self) -> u8 {
        self.mem.ipc.arm7_sync
    }

    /// Set the four IPCSYNC bits the ARM9 shows the ARM7, and with `irq` ask for the ARM7's
    /// IPCSYNC interrupt.
    pub fn set_ipc_sync(&mut self, v: u8, irq: bool) {
        self.mem.ipc.arm9_sync = v & 15;
        if irq && self.mem.ipc.sync_irq {
            self.mem.raise(IRQ_IPC_SYNC);
        }
    }

    /// Whether the ARM7 has asked for the ARM9's IPCSYNC interrupt since the last call.
    pub fn take_ipc_irq(&mut self) -> bool {
        std::mem::take(&mut self.mem.ipc.arm9_irq)
    }

    /// A hash of the ARM7's own RAM. Equal hashes mean the sound driver is in the same
    /// state.
    pub fn state_hash(&self) -> u64 {
        self.mem.ram.state_hash()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const BASE: u32 = 0x0380_0000;

    fn machine(code: &[u32]) -> Machine {
        let bytes: Vec<u8> = code.iter().flat_map(|op| op.to_le_bytes()).collect();
        Machine::new(&bytes, BASE, BASE, 48_000)
    }

    #[test]
    fn a_timer_interrupt_wakes_a_halted_cpu_and_runs_the_handler() {
        // 0: swi 0x060000 (halt); 4: b 4.  Handler at +0x20: mov r5,#1;
        // mov r0,#0x04000000; mov r1,#8; str r1,[r0,#0x214] (acknowledge); bx lr.
        let mut m = machine(&[
            0xEF06_0000,
            0xEAFF_FFFE,
            0,
            0,
            0,
            0,
            0,
            0,
            0xE3A0_5001,
            0xE3A0_0301,
            0xE3A0_1008,
            0xE580_1214,
            0xE12F_FF1E,
        ]);
        m.mem.write32(0x0380_FFFC, BASE + 0x20);
        m.mem.write32(0x0400_0208, 1);
        m.mem.write32(0x0400_0210, 1 << 3);
        // Timer 0: overflows after 0x100 cycles, with its interrupt.
        m.mem.write32(0x0400_0100, 0x00C0_FF00);
        m.cpu.set_cpsr(0x1F);
        m.run(0x80).unwrap();
        assert!(m.halted());
        assert_eq!(m.cpu.r[5], 0);
        m.run(0x200).unwrap();
        assert_eq!(m.cpu.r[5], 1);
        assert_eq!(m.cpu.pc(), BASE + 4);
    }

    #[test]
    fn fifo_words_go_both_ways() {
        let mut m = machine(&[]);
        m.mem.write16(0x0400_0184, 0x8000);
        m.mem.write32(0x0400_0188, 0x1234);
        assert_eq!(m.ipc_receive(), Some(0x1234));
        assert_eq!(m.mem.read16(0x0400_0184) & 0x0101, 0x0101);
        assert!(m.ipc_send(0x5678));
        assert_eq!(m.mem.read16(0x0400_0184) & 0x0100, 0);
        assert_eq!(m.mem.read32(0x0410_0000), 0x5678);
    }

    #[test]
    fn vcount_follows_the_cycles() {
        let mut m = machine(&[0xEAFF_FFFE]);
        m.run(CYCLES_PER_LINE as u64 * 200 + 10).unwrap();
        assert_eq!(m.mem.read16(0x0400_0006), 200);
        assert_eq!(m.mem.read16(0x0400_0004) & 1, 1);
    }
}
