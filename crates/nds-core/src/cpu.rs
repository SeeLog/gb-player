//! The DS's ARM7TDMI (ARMv4T: ARM and Thumb), with the registers of each mode and the IRQ
//! exception, which the game's operating system switches its threads with.
//!
//! A software interrupt is handed back to the caller ([`Step::Swi`]) to run in its place, as
//! the BIOS would.

/// The memory seen by the CPU. Addresses of halfword and word accesses are aligned by the
/// CPU before the call.
pub trait Bus {
    fn read8(&mut self, addr: u32) -> u8;
    fn read16(&mut self, addr: u32) -> u16;
    fn read32(&mut self, addr: u32) -> u32;
    fn write8(&mut self, addr: u32, v: u8);
    fn write16(&mut self, addr: u32, v: u16);
    fn write32(&mut self, addr: u32, v: u32);
}

const FLAG_N: u32 = 1 << 31;
const FLAG_Z: u32 = 1 << 30;
const FLAG_C: u32 = 1 << 29;
const FLAG_V: u32 = 1 << 28;
const FLAG_T: u32 = 1 << 5;
const FLAG_I: u32 = 1 << 7;

const MODE_FIQ: u32 = 0x11;
const MODE_IRQ: u32 = 0x12;
/// The address the CPU continues at when it takes an IRQ.
const IRQ_VECTOR: u32 = 0x18;

/// The register bank of a mode: user and system share one.
fn bank(mode: u32) -> usize {
    match mode & 0x1F {
        MODE_FIQ => 1,
        MODE_IRQ => 2,
        0x13 => 3,
        0x17 => 4,
        0x1B => 5,
        _ => 0,
    }
}

/// What one instruction did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Step {
    /// It ran and took this many cycles (an estimate: one per instruction and memory
    /// access, no wait states).
    Ran(u32),
    /// A software interrupt with this BIOS function number. The CPU has moved on to the
    /// next instruction.
    Swi(u8),
    /// An undefined or coprocessor instruction.
    Undefined,
}

#[derive(Debug, Clone)]
pub struct Cpu {
    /// r0-r15. While an instruction runs, r15 reads as its address plus 8 (ARM) or 4
    /// (Thumb); between instructions it is the address of the next one.
    pub r: [u32; 16],
    /// Read freely; written with [`Cpu::set_cpsr`], which switches the registers.
    pub cpsr: u32,
    /// The SPSR, r13 and r14 of each bank (see [`bank`]) while another is in use; user and
    /// system mode have no SPSR.
    spsr: [u32; 6],
    r13: [u32; 6],
    r14: [u32; 6],
    /// r8-r12 of FIQ mode while in another, and of the others while in FIQ mode.
    r8_fiq: [u32; 5],
    r8_usr: [u32; 5],
    /// Set when the running instruction wrote r15.
    branched: bool,
    /// Extra cycles taken by the running instruction.
    cycles: u32,
}

impl Default for Cpu {
    fn default() -> Self {
        Cpu::new()
    }
}

impl Cpu {
    pub fn new() -> Cpu {
        Cpu {
            r: [0; 16],
            // System mode, IRQ and FIQ disabled.
            cpsr: 0xDF,
            spsr: [0; 6],
            r13: [0; 6],
            r14: [0; 6],
            r8_fiq: [0; 5],
            r8_usr: [0; 5],
            branched: false,
            cycles: 0,
        }
    }

    pub fn thumb(&self) -> bool {
        self.cpsr & FLAG_T != 0
    }

    /// The address of the next instruction.
    pub fn pc(&self) -> u32 {
        self.r[15]
    }

    /// Continue at `addr`; bit 0 selects Thumb, as with BX.
    pub fn jump(&mut self, addr: u32) {
        if addr & 1 != 0 {
            self.cpsr |= FLAG_T;
            self.r[15] = addr & !1;
        } else {
            self.cpsr &= !FLAG_T;
            self.r[15] = addr & !3;
        }
    }

    /// Write the CPSR, bringing in the registers of the mode it selects.
    pub fn set_cpsr(&mut self, v: u32) {
        let (old, new) = (bank(self.cpsr), bank(v));
        if old != new {
            self.r13[old] = self.r[13];
            self.r14[old] = self.r[14];
            self.r[13] = self.r13[new];
            self.r[14] = self.r14[new];
            if old == 1 {
                self.r8_fiq.copy_from_slice(&self.r[8..13]);
                self.r[8..13].copy_from_slice(&self.r8_usr);
            } else if new == 1 {
                self.r8_usr.copy_from_slice(&self.r[8..13]);
                self.r[8..13].copy_from_slice(&self.r8_fiq);
            }
        }
        self.cpsr = v;
    }

    /// The stack pointer of `mode` (a CPSR mode number), as the BIOS sets them at power-on.
    pub fn set_sp(&mut self, mode: u32, sp: u32) {
        if bank(mode) == bank(self.cpsr) {
            self.r[13] = sp;
        } else {
            self.r13[bank(mode)] = sp;
        }
    }

    fn spsr(&self) -> u32 {
        match bank(self.cpsr) {
            0 => self.cpsr,
            b => self.spsr[b],
        }
    }

    fn set_spsr(&mut self, v: u32) {
        let b = bank(self.cpsr);
        if b != 0 {
            self.spsr[b] = v;
        }
    }

    /// Whether the CPU takes IRQs now.
    pub fn irq_enabled(&self) -> bool {
        self.cpsr & FLAG_I == 0
    }

    /// Take an IRQ: between instructions, to IRQ mode in ARM state at the vector, from where
    /// `subs pc, lr, #4` comes back.
    pub fn irq(&mut self) {
        let old = self.cpsr;
        let next = self.r[15];
        self.set_cpsr((old & !0x3F) | MODE_IRQ | FLAG_I);
        self.spsr[2] = old;
        self.r[14] = next.wrapping_add(4);
        self.r[15] = IRQ_VECTOR;
    }

    /// A register as user mode sees it, for the block transfers that name that bank.
    fn user_reg(&self, i: usize) -> u32 {
        match (bank(self.cpsr), i) {
            (0, _) | (_, 0..=7) | (_, 15) => self.r[i],
            (1, 8..=12) => self.r8_usr[i - 8],
            (_, 13) => self.r13[0],
            (_, 14) => self.r14[0],
            _ => self.r[i],
        }
    }

    fn set_user_reg(&mut self, i: usize, v: u32) {
        match (bank(self.cpsr), i) {
            (0, _) | (_, 0..=7) | (_, 15) => self.r[i] = v,
            (1, 8..=12) => self.r8_usr[i - 8] = v,
            (_, 13) => self.r13[0] = v,
            (_, 14) => self.r14[0] = v,
            _ => self.r[i] = v,
        }
    }

    /// Return from an exception to `addr`: the SPSR comes back, with its mode and state.
    fn exception_return(&mut self, addr: u32) {
        let spsr = self.spsr();
        self.set_cpsr(spsr);
        self.branch_exchange(addr | self.thumb() as u32);
    }

    pub fn step(&mut self, bus: &mut impl Bus) -> Step {
        self.branched = false;
        self.cycles = 1;
        let pc = self.r[15];
        let result = if self.thumb() {
            let op = bus.read16(pc & !1);
            self.r[15] = pc.wrapping_add(4);
            let r = self.thumb_op(bus, op);
            if !self.branched {
                self.r[15] = pc.wrapping_add(2);
            }
            r
        } else {
            let op = bus.read32(pc & !3);
            self.r[15] = pc.wrapping_add(8);
            let r = if self.condition(op >> 28) {
                self.arm_op(bus, op)
            } else {
                None
            };
            if !self.branched {
                self.r[15] = pc.wrapping_add(4);
            }
            r
        };
        result.unwrap_or(Step::Ran(self.cycles))
    }

    fn flag(&self, f: u32) -> bool {
        self.cpsr & f != 0
    }

    fn set_flag(&mut self, f: u32, on: bool) {
        if on {
            self.cpsr |= f;
        } else {
            self.cpsr &= !f;
        }
    }

    fn set_nz(&mut self, v: u32) {
        self.set_flag(FLAG_N, v & 0x8000_0000 != 0);
        self.set_flag(FLAG_Z, v == 0);
    }

    fn condition(&self, cond: u32) -> bool {
        let n = self.flag(FLAG_N);
        let z = self.flag(FLAG_Z);
        let c = self.flag(FLAG_C);
        let v = self.flag(FLAG_V);
        match cond {
            0x0 => z,
            0x1 => !z,
            0x2 => c,
            0x3 => !c,
            0x4 => n,
            0x5 => !n,
            0x6 => v,
            0x7 => !v,
            0x8 => c && !z,
            0x9 => !c || z,
            0xA => n == v,
            0xB => n != v,
            0xC => !z && n == v,
            0xD => z || n != v,
            0xE => true,
            _ => false,
        }
    }

    /// Write a register; r15 branches (aligned for the current state).
    fn set_reg(&mut self, i: usize, v: u32) {
        if i == 15 {
            self.r[15] = if self.thumb() { v & !1 } else { v & !3 };
            self.branched = true;
            self.cycles += 2;
        } else {
            self.r[i] = v;
        }
    }

    /// BX: branch and pick ARM or Thumb by bit 0.
    fn branch_exchange(&mut self, v: u32) {
        self.jump(v);
        self.branched = true;
        self.cycles += 2;
    }

    fn add(&mut self, a: u32, b: u32, carry: bool, flags: bool) -> u32 {
        let wide = a as u64 + b as u64 + carry as u64;
        let res = wide as u32;
        if flags {
            self.set_nz(res);
            self.set_flag(FLAG_C, wide > 0xFFFF_FFFF);
            self.set_flag(FLAG_V, (!(a ^ b) & (a ^ res)) & 0x8000_0000 != 0);
        }
        res
    }

    fn sub(&mut self, a: u32, b: u32, carry: bool, flags: bool) -> u32 {
        self.add(a, !b, carry, flags)
    }

    /// Barrel shifter. `imm` marks a shift by an immediate amount, where 0 has special
    /// meanings. Returns the result and the carry out.
    fn shift(&self, kind: u32, v: u32, amount: u32, imm: bool) -> (u32, bool) {
        let c = self.flag(FLAG_C);
        match kind {
            0 => match amount {
                0 => (v, c),
                1..=31 => (v << amount, (v >> (32 - amount)) & 1 != 0),
                32 => (0, v & 1 != 0),
                _ => (0, false),
            },
            1 => {
                let amount = if imm && amount == 0 { 32 } else { amount };
                match amount {
                    0 => (v, c),
                    1..=31 => (v >> amount, (v >> (amount - 1)) & 1 != 0),
                    32 => (0, v >> 31 != 0),
                    _ => (0, false),
                }
            }
            2 => {
                let amount = if imm && amount == 0 { 32 } else { amount };
                match amount {
                    0 => (v, c),
                    1..=31 => (((v as i32) >> amount) as u32, (v >> (amount - 1)) & 1 != 0),
                    _ => (((v as i32) >> 31) as u32, v >> 31 != 0),
                }
            }
            _ => {
                if imm && amount == 0 {
                    // RRX
                    (((c as u32) << 31) | (v >> 1), v & 1 != 0)
                } else if amount == 0 {
                    (v, c)
                } else {
                    let r = amount & 31;
                    if r == 0 {
                        (v, v >> 31 != 0)
                    } else {
                        (v.rotate_right(r), (v >> (r - 1)) & 1 != 0)
                    }
                }
            }
        }
    }

    fn load32(&mut self, bus: &mut impl Bus, addr: u32) -> u32 {
        self.cycles += 2;
        // An unaligned word load rotates the aligned word.
        bus.read32(addr & !3).rotate_right((addr & 3) * 8)
    }

    fn load16(&mut self, bus: &mut impl Bus, addr: u32) -> u32 {
        self.cycles += 2;
        (bus.read16(addr & !1) as u32).rotate_right((addr & 1) * 8)
    }

    fn load_s16(&mut self, bus: &mut impl Bus, addr: u32) -> u32 {
        self.cycles += 2;
        if addr & 1 != 0 {
            bus.read8(addr) as i8 as i32 as u32
        } else {
            bus.read16(addr) as i16 as i32 as u32
        }
    }

    fn load8(&mut self, bus: &mut impl Bus, addr: u32) -> u32 {
        self.cycles += 2;
        bus.read8(addr) as u32
    }

    fn store32(&mut self, bus: &mut impl Bus, addr: u32, v: u32) {
        self.cycles += 1;
        bus.write32(addr & !3, v);
    }

    fn store16(&mut self, bus: &mut impl Bus, addr: u32, v: u32) {
        self.cycles += 1;
        bus.write16(addr & !1, v as u16);
    }

    fn store8(&mut self, bus: &mut impl Bus, addr: u32, v: u32) {
        self.cycles += 1;
        bus.write8(addr, v as u8);
    }

    // ---------------------------------------------------------------- ARM

    fn arm_op(&mut self, bus: &mut impl Bus, op: u32) -> Option<Step> {
        if op & 0x0FFF_FFF0 == 0x012F_FF10 {
            let v = self.r[(op & 15) as usize];
            self.branch_exchange(v);
        } else if op & 0x0FC0_00F0 == 0x0000_0090 {
            self.arm_multiply(op);
        } else if op & 0x0F80_00F0 == 0x0080_0090 {
            self.arm_multiply_long(op);
        } else if op & 0x0FB0_0FF0 == 0x0100_0090 {
            self.arm_swap(bus, op);
        } else if op & 0x0E00_0090 == 0x0000_0090 && op & 0x60 != 0 {
            self.arm_halfword(bus, op);
        } else if op & 0x0FBF_0FFF == 0x010F_0000 {
            let v = if op & (1 << 22) != 0 {
                self.spsr()
            } else {
                self.cpsr
            };
            self.set_reg(((op >> 12) & 15) as usize, v);
        } else if op & 0x0DB0_F000 == 0x0120_F000 {
            self.arm_msr(op);
        } else if op & 0x0C00_0000 == 0 {
            self.arm_data(op);
        } else if op & 0x0C00_0000 == 0x0400_0000 {
            if op & 0x0200_0010 == 0x0200_0010 {
                return Some(Step::Undefined);
            }
            self.arm_single(bus, op);
        } else if op & 0x0E00_0000 == 0x0800_0000 {
            self.arm_block(bus, op);
        } else if op & 0x0E00_0000 == 0x0A00_0000 {
            if op & (1 << 24) != 0 {
                self.r[14] = self.r[15].wrapping_sub(4);
            }
            let offset = ((op << 8) as i32 >> 6) as u32;
            let target = self.r[15].wrapping_add(offset);
            self.set_reg(15, target);
        } else if op & 0x0F00_0000 == 0x0F00_0000 {
            return Some(Step::Swi(((op >> 16) & 0xFF) as u8));
        } else {
            return Some(Step::Undefined);
        }
        None
    }

    fn arm_data(&mut self, op: u32) {
        let opcode = (op >> 21) & 15;
        let s = op & (1 << 20) != 0;
        let rn = ((op >> 16) & 15) as usize;
        let rd = ((op >> 12) & 15) as usize;
        let mut rn_val = self.r[rn];
        let (op2, shifter_carry) = if op & (1 << 25) != 0 {
            let imm = op & 0xFF;
            let rot = ((op >> 8) & 15) * 2;
            let v = imm.rotate_right(rot);
            let c = if rot == 0 {
                self.flag(FLAG_C)
            } else {
                v >> 31 != 0
            };
            (v, c)
        } else {
            let rm = (op & 15) as usize;
            let kind = (op >> 5) & 3;
            if op & (1 << 4) != 0 {
                // Shift by register: r15 reads 4 further on.
                self.cycles += 1;
                let rs = ((op >> 8) & 15) as usize;
                let amount = self.r[rs] & 0xFF;
                let mut v = self.r[rm];
                if rm == 15 {
                    v = v.wrapping_add(4);
                }
                if rn == 15 {
                    rn_val = rn_val.wrapping_add(4);
                }
                self.shift(kind, v, amount, false)
            } else {
                let amount = (op >> 7) & 31;
                self.shift(kind, self.r[rm], amount, true)
            }
        };
        let c = self.flag(FLAG_C);
        let logical = |cpu: &mut Cpu, v: u32| {
            if s {
                cpu.set_nz(v);
                cpu.set_flag(FLAG_C, shifter_carry);
            }
            v
        };
        let result = match opcode {
            0x0 => Some(logical(self, rn_val & op2)),
            0x1 => Some(logical(self, rn_val ^ op2)),
            0x2 => Some(self.sub(rn_val, op2, true, s)),
            0x3 => Some(self.sub(op2, rn_val, true, s)),
            0x4 => Some(self.add(rn_val, op2, false, s)),
            0x5 => Some(self.add(rn_val, op2, c, s)),
            0x6 => Some(self.sub(rn_val, op2, c, s)),
            0x7 => Some(self.sub(op2, rn_val, c, s)),
            0x8 => {
                logical(self, rn_val & op2);
                None
            }
            0x9 => {
                logical(self, rn_val ^ op2);
                None
            }
            0xA => {
                self.sub(rn_val, op2, true, true);
                None
            }
            0xB => {
                self.add(rn_val, op2, false, true);
                None
            }
            0xC => Some(logical(self, rn_val | op2)),
            0xD => Some(logical(self, op2)),
            0xE => Some(logical(self, rn_val & !op2)),
            _ => Some(logical(self, !op2)),
        };
        if let Some(v) = result {
            if rd == 15 && s {
                self.exception_return(v);
            } else {
                self.set_reg(rd, v);
            }
        }
    }

    fn arm_msr(&mut self, op: u32) {
        let v = if op & (1 << 25) != 0 {
            (op & 0xFF).rotate_right(((op >> 8) & 15) * 2)
        } else {
            self.r[(op & 15) as usize]
        };
        let mut mask = 0;
        if op & (1 << 19) != 0 {
            mask |= 0xFF00_0000;
        }
        if op & (1 << 16) != 0 {
            // The control byte, without the T bit, which MSR cannot change.
            mask |= 0x0000_00DF;
        }
        if op & (1 << 22) != 0 {
            // The saved state bit is kept too.
            if op & (1 << 16) != 0 {
                mask |= FLAG_T;
            }
            self.set_spsr((self.spsr() & !mask) | (v & mask));
        } else {
            // User mode changes the flags only.
            if self.cpsr & 0x1F == 0x10 {
                mask &= 0xFF00_0000;
            }
            self.set_cpsr((self.cpsr & !mask) | (v & mask));
        }
    }

    fn arm_multiply(&mut self, op: u32) {
        let rd = ((op >> 16) & 15) as usize;
        let rn = ((op >> 12) & 15) as usize;
        let rs = ((op >> 8) & 15) as usize;
        let rm = (op & 15) as usize;
        let mut v = self.r[rm].wrapping_mul(self.r[rs]);
        if op & (1 << 21) != 0 {
            v = v.wrapping_add(self.r[rn]);
        }
        self.cycles += 2;
        if op & (1 << 20) != 0 {
            self.set_nz(v);
        }
        self.set_reg(rd, v);
    }

    fn arm_multiply_long(&mut self, op: u32) {
        let hi = ((op >> 16) & 15) as usize;
        let lo = ((op >> 12) & 15) as usize;
        let rs = ((op >> 8) & 15) as usize;
        let rm = (op & 15) as usize;
        let signed = op & (1 << 22) != 0;
        let mut v = if signed {
            (self.r[rm] as i32 as i64).wrapping_mul(self.r[rs] as i32 as i64) as u64
        } else {
            (self.r[rm] as u64) * (self.r[rs] as u64)
        };
        if op & (1 << 21) != 0 {
            v = v.wrapping_add(((self.r[hi] as u64) << 32) | self.r[lo] as u64);
        }
        self.cycles += 3;
        if op & (1 << 20) != 0 {
            self.set_flag(FLAG_N, v >> 63 != 0);
            self.set_flag(FLAG_Z, v == 0);
        }
        self.set_reg(lo, v as u32);
        self.set_reg(hi, (v >> 32) as u32);
    }

    fn arm_swap(&mut self, bus: &mut impl Bus, op: u32) {
        let rn = ((op >> 16) & 15) as usize;
        let rd = ((op >> 12) & 15) as usize;
        let rm = (op & 15) as usize;
        let addr = self.r[rn];
        let src = self.r[rm];
        if op & (1 << 22) != 0 {
            let old = self.load8(bus, addr);
            self.store8(bus, addr, src);
            self.set_reg(rd, old);
        } else {
            let old = self.load32(bus, addr);
            self.store32(bus, addr, src);
            self.set_reg(rd, old);
        }
    }

    /// Pre/post indexing shared by single transfers: returns the address to access and
    /// the base register's value after the access.
    fn index(&self, op: u32, base: u32, offset: u32) -> (u32, u32) {
        let up = op & (1 << 23) != 0;
        let moved = if up {
            base.wrapping_add(offset)
        } else {
            base.wrapping_sub(offset)
        };
        if op & (1 << 24) != 0 {
            (moved, moved)
        } else {
            (base, moved)
        }
    }

    fn arm_single(&mut self, bus: &mut impl Bus, op: u32) {
        let rn = ((op >> 16) & 15) as usize;
        let rd = ((op >> 12) & 15) as usize;
        let offset = if op & (1 << 25) != 0 {
            let rm = (op & 15) as usize;
            let kind = (op >> 5) & 3;
            let amount = (op >> 7) & 31;
            self.shift(kind, self.r[rm], amount, true).0
        } else {
            op & 0xFFF
        };
        let (addr, moved) = self.index(op, self.r[rn], offset);
        let pre = op & (1 << 24) != 0;
        let writeback = !pre || op & (1 << 21) != 0;
        let byte = op & (1 << 22) != 0;
        if op & (1 << 20) != 0 {
            let v = if byte {
                self.load8(bus, addr)
            } else {
                self.load32(bus, addr)
            };
            if writeback {
                self.set_reg(rn, moved);
            }
            self.set_reg(rd, v);
        } else {
            let mut v = self.r[rd];
            if rd == 15 {
                v = v.wrapping_add(4);
            }
            if byte {
                self.store8(bus, addr, v);
            } else {
                self.store32(bus, addr, v);
            }
            if writeback {
                self.set_reg(rn, moved);
            }
        }
    }

    fn arm_halfword(&mut self, bus: &mut impl Bus, op: u32) {
        let rn = ((op >> 16) & 15) as usize;
        let rd = ((op >> 12) & 15) as usize;
        let offset = if op & (1 << 22) != 0 {
            ((op >> 4) & 0xF0) | (op & 15)
        } else {
            self.r[(op & 15) as usize]
        };
        let (addr, moved) = self.index(op, self.r[rn], offset);
        let pre = op & (1 << 24) != 0;
        let writeback = !pre || op & (1 << 21) != 0;
        let kind = (op >> 5) & 3;
        if op & (1 << 20) != 0 {
            let v = match kind {
                1 => self.load16(bus, addr),
                2 => self.load8(bus, addr) as u8 as i8 as i32 as u32,
                _ => self.load_s16(bus, addr),
            };
            if writeback {
                self.set_reg(rn, moved);
            }
            self.set_reg(rd, v);
        } else {
            let mut v = self.r[rd];
            if rd == 15 {
                v = v.wrapping_add(4);
            }
            self.store16(bus, addr, v);
            if writeback {
                self.set_reg(rn, moved);
            }
        }
    }

    fn arm_block(&mut self, bus: &mut impl Bus, op: u32) {
        let rn = ((op >> 16) & 15) as usize;
        let list = op & 0xFFFF;
        let count = list.count_ones();
        let base = self.r[rn];
        let up = op & (1 << 23) != 0;
        let pre = op & (1 << 24) != 0;
        let load = op & (1 << 20) != 0;
        let writeback = op & (1 << 21) != 0;
        // With the S bit the user registers are transferred, or with r15 loaded, the SPSR
        // comes back.
        let s = op & (1 << 22) != 0;
        let user = s && !(load && list & 0x8000 != 0);
        let size = count * 4;
        // Registers go lowest first to the lowest address.
        let (mut addr, end) = if up {
            (base.wrapping_add(pre as u32 * 4), base.wrapping_add(size))
        } else {
            (
                base.wrapping_sub(size).wrapping_add((!pre) as u32 * 4),
                base.wrapping_sub(size),
            )
        };
        let first = list.trailing_zeros() as usize;
        for i in 0..16 {
            if list & (1 << i) == 0 {
                continue;
            }
            if load {
                let v = self.load32(bus, addr);
                if user {
                    self.set_user_reg(i, v);
                } else if i == 15 && s {
                    self.exception_return(v);
                } else {
                    self.set_reg(i, v);
                }
            } else {
                let mut v = if user { self.user_reg(i) } else { self.r[i] };
                if i == 15 {
                    v = v.wrapping_add(4);
                } else if i == rn && i != first && writeback {
                    v = end;
                }
                self.store32(bus, addr, v);
            }
            addr = addr.wrapping_add(4);
        }
        if writeback && !(load && list & (1 << rn) != 0) {
            self.set_reg(rn, end);
        }
    }

    // ---------------------------------------------------------------- Thumb

    fn thumb_op(&mut self, bus: &mut impl Bus, op: u16) -> Option<Step> {
        let op = op as u32;
        let lo = |n: u32| (n & 7) as usize;
        match op >> 11 {
            // Shift by immediate.
            0x00..=0x02 => {
                let rd = lo(op);
                let v = self.r[lo(op >> 3)];
                let (res, c) = self.shift(op >> 11, v, (op >> 6) & 31, true);
                self.set_nz(res);
                self.set_flag(FLAG_C, c);
                self.r[rd] = res;
            }
            // Add/subtract register or 3-bit immediate.
            0x03 => {
                let rd = lo(op);
                let a = self.r[lo(op >> 3)];
                let b = if op & (1 << 10) != 0 {
                    (op >> 6) & 7
                } else {
                    self.r[lo(op >> 6)]
                };
                self.r[rd] = if op & (1 << 9) != 0 {
                    self.sub(a, b, true, true)
                } else {
                    self.add(a, b, false, true)
                };
            }
            // MOV/CMP/ADD/SUB with an 8-bit immediate.
            0x04..=0x07 => {
                let rd = lo(op >> 8);
                let imm = op & 0xFF;
                match (op >> 11) & 3 {
                    0 => {
                        self.set_nz(imm);
                        self.r[rd] = imm;
                    }
                    1 => {
                        self.sub(self.r[rd], imm, true, true);
                    }
                    2 => self.r[rd] = self.add(self.r[rd], imm, false, true),
                    _ => self.r[rd] = self.sub(self.r[rd], imm, true, true),
                }
            }
            0x08 => {
                if op & (1 << 10) == 0 {
                    self.thumb_alu(op);
                } else {
                    self.thumb_hi(op);
                }
            }
            // LDR Rd, [PC, #imm]
            0x09 => {
                let addr = (self.r[15] & !3).wrapping_add((op & 0xFF) * 4);
                let v = self.load32(bus, addr);
                self.r[lo(op >> 8)] = v;
            }
            // Load/store with register offset.
            0x0A | 0x0B => {
                let rd = lo(op);
                let addr = self.r[lo(op >> 3)].wrapping_add(self.r[lo(op >> 6)]);
                match (op >> 9) & 7 {
                    0 => self.store32(bus, addr, self.r[rd]),
                    1 => self.store16(bus, addr, self.r[rd]),
                    2 => self.store8(bus, addr, self.r[rd]),
                    3 => self.r[rd] = self.load8(bus, addr) as u8 as i8 as i32 as u32,
                    4 => self.r[rd] = self.load32(bus, addr),
                    5 => self.r[rd] = self.load16(bus, addr),
                    6 => self.r[rd] = self.load8(bus, addr),
                    _ => self.r[rd] = self.load_s16(bus, addr),
                }
            }
            // Load/store word or byte with a 5-bit immediate offset.
            0x0C..=0x0F => {
                let rd = lo(op);
                let base = self.r[lo(op >> 3)];
                let imm = (op >> 6) & 31;
                let byte = op & (1 << 12) != 0;
                let addr = base.wrapping_add(if byte { imm } else { imm * 4 });
                match (byte, op & (1 << 11) != 0) {
                    (false, false) => self.store32(bus, addr, self.r[rd]),
                    (false, true) => self.r[rd] = self.load32(bus, addr),
                    (true, false) => self.store8(bus, addr, self.r[rd]),
                    (true, true) => self.r[rd] = self.load8(bus, addr),
                }
            }
            // Load/store halfword with an immediate offset.
            0x10 | 0x11 => {
                let rd = lo(op);
                let addr = self.r[lo(op >> 3)].wrapping_add(((op >> 6) & 31) * 2);
                if op & (1 << 11) != 0 {
                    self.r[rd] = self.load16(bus, addr);
                } else {
                    self.store16(bus, addr, self.r[rd]);
                }
            }
            // SP-relative load/store.
            0x12 | 0x13 => {
                let rd = lo(op >> 8);
                let addr = self.r[13].wrapping_add((op & 0xFF) * 4);
                if op & (1 << 11) != 0 {
                    self.r[rd] = self.load32(bus, addr);
                } else {
                    self.store32(bus, addr, self.r[rd]);
                }
            }
            // ADD Rd, PC/SP, #imm
            0x14 | 0x15 => {
                let base = if op & (1 << 11) != 0 {
                    self.r[13]
                } else {
                    self.r[15] & !3
                };
                self.r[lo(op >> 8)] = base.wrapping_add((op & 0xFF) * 4);
            }
            0x16 | 0x17 => {
                if op & 0x0F00 == 0 {
                    let imm = (op & 0x7F) * 4;
                    self.r[13] = if op & 0x80 != 0 {
                        self.r[13].wrapping_sub(imm)
                    } else {
                        self.r[13].wrapping_add(imm)
                    };
                } else if op & 0x0600 == 0x0400 {
                    self.thumb_push_pop(bus, op);
                } else {
                    return Some(Step::Undefined);
                }
            }
            // STMIA/LDMIA Rb!, {list}
            0x18 | 0x19 => {
                let rb = lo(op >> 8);
                let list = op & 0xFF;
                let mut addr = self.r[rb];
                let end = addr.wrapping_add(list.count_ones() * 4);
                let load = op & (1 << 11) != 0;
                let first = list.trailing_zeros() as usize;
                for i in 0..8 {
                    if list & (1 << i) == 0 {
                        continue;
                    }
                    if load {
                        self.r[i] = self.load32(bus, addr);
                    } else {
                        let v = if i == rb && i != first {
                            end
                        } else {
                            self.r[i]
                        };
                        self.store32(bus, addr, v);
                    }
                    addr = addr.wrapping_add(4);
                }
                if !(load && list & (1 << rb) != 0) {
                    self.r[rb] = end;
                }
            }
            // Conditional branch / SWI.
            0x1A | 0x1B => {
                let cond = (op >> 8) & 15;
                match cond {
                    0xF => return Some(Step::Swi((op & 0xFF) as u8)),
                    0xE => return Some(Step::Undefined),
                    _ => {
                        if self.condition(cond) {
                            let offset = ((op as u8 as i8 as i32) << 1) as u32;
                            self.set_reg(15, self.r[15].wrapping_add(offset));
                        }
                    }
                }
            }
            // Unconditional branch.
            0x1C => {
                let offset = (((op << 21) as i32) >> 20) as u32;
                self.set_reg(15, self.r[15].wrapping_add(offset));
            }
            // BL, first half: LR = PC + (offset << 12).
            0x1E => {
                let offset = (((op << 21) as i32) >> 9) as u32;
                self.r[14] = self.r[15].wrapping_add(offset);
            }
            // BL, second half.
            0x1F => {
                let next = self.r[15].wrapping_sub(2);
                let target = self.r[14].wrapping_add((op & 0x7FF) << 1);
                self.r[14] = next | 1;
                self.set_reg(15, target);
            }
            _ => return Some(Step::Undefined),
        }
        None
    }

    fn thumb_alu(&mut self, op: u32) {
        let rd = (op & 7) as usize;
        let rs = ((op >> 3) & 7) as usize;
        let a = self.r[rd];
        let b = self.r[rs];
        let c = self.flag(FLAG_C);
        let shift = |cpu: &mut Cpu, kind: u32| {
            cpu.cycles += 1;
            let (res, carry) = cpu.shift(kind, a, b & 0xFF, false);
            cpu.set_nz(res);
            cpu.set_flag(FLAG_C, carry);
            res
        };
        let logical = |cpu: &mut Cpu, v: u32| {
            cpu.set_nz(v);
            v
        };
        let result = match (op >> 6) & 15 {
            0x0 => Some(logical(self, a & b)),
            0x1 => Some(logical(self, a ^ b)),
            0x2 => Some(shift(self, 0)),
            0x3 => Some(shift(self, 1)),
            0x4 => Some(shift(self, 2)),
            0x5 => Some(self.add(a, b, c, true)),
            0x6 => Some(self.sub(a, b, c, true)),
            0x7 => Some(shift(self, 3)),
            0x8 => {
                logical(self, a & b);
                None
            }
            0x9 => Some(self.sub(0, b, true, true)),
            0xA => {
                self.sub(a, b, true, true);
                None
            }
            0xB => {
                self.add(a, b, false, true);
                None
            }
            0xC => Some(logical(self, a | b)),
            0xD => {
                self.cycles += 2;
                Some(logical(self, a.wrapping_mul(b)))
            }
            0xE => Some(logical(self, a & !b)),
            _ => Some(logical(self, !b)),
        };
        if let Some(v) = result {
            self.r[rd] = v;
        }
    }

    fn thumb_hi(&mut self, op: u32) {
        let rd = ((op & 7) | ((op >> 4) & 8)) as usize;
        let rs = ((op >> 3) & 15) as usize;
        let b = self.r[rs];
        match (op >> 8) & 3 {
            0 => {
                let v = self.r[rd].wrapping_add(b);
                self.set_reg(rd, v);
            }
            1 => {
                self.sub(self.r[rd], b, true, true);
            }
            2 => self.set_reg(rd, b),
            _ => {
                let target = if rs == 15 { b & !3 } else { b };
                self.branch_exchange(target);
            }
        }
    }

    fn thumb_push_pop(&mut self, bus: &mut impl Bus, op: u32) {
        let list = op & 0xFF;
        let extra = op & (1 << 8) != 0;
        if op & (1 << 11) != 0 {
            let mut addr = self.r[13];
            for i in 0..8 {
                if list & (1 << i) != 0 {
                    self.r[i] = self.load32(bus, addr);
                    addr = addr.wrapping_add(4);
                }
            }
            if extra {
                // ARMv4T: POP {pc} stays in the current state.
                let v = self.load32(bus, addr);
                addr = addr.wrapping_add(4);
                self.set_reg(15, v);
            }
            self.r[13] = addr;
        } else {
            let n = list.count_ones() + extra as u32;
            let mut addr = self.r[13].wrapping_sub(n * 4);
            self.r[13] = addr;
            for i in 0..8 {
                if list & (1 << i) != 0 {
                    self.store32(bus, addr, self.r[i]);
                    addr = addr.wrapping_add(4);
                }
            }
            if extra {
                self.store32(bus, addr, self.r[14]);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Ram(Vec<u8>);

    impl Bus for Ram {
        fn read8(&mut self, a: u32) -> u8 {
            self.0[a as usize]
        }
        fn read16(&mut self, a: u32) -> u16 {
            u16::from_le_bytes([self.0[a as usize], self.0[a as usize + 1]])
        }
        fn read32(&mut self, a: u32) -> u32 {
            u32::from_le_bytes(self.0[a as usize..a as usize + 4].try_into().unwrap())
        }
        fn write8(&mut self, a: u32, v: u8) {
            self.0[a as usize] = v;
        }
        fn write16(&mut self, a: u32, v: u16) {
            self.0[a as usize..a as usize + 2].copy_from_slice(&v.to_le_bytes());
        }
        fn write32(&mut self, a: u32, v: u32) {
            self.0[a as usize..a as usize + 4].copy_from_slice(&v.to_le_bytes());
        }
    }

    fn arm(code: &[u32]) -> (Cpu, Ram) {
        let mut ram = Ram(vec![0; 0x1000]);
        for (i, op) in code.iter().enumerate() {
            ram.write32(i as u32 * 4, *op);
        }
        let mut cpu = Cpu::new();
        cpu.r[13] = 0x800;
        for _ in code {
            cpu.step(&mut ram);
        }
        (cpu, ram)
    }

    fn thumb(code: &[u16], steps: usize) -> (Cpu, Ram) {
        let mut ram = Ram(vec![0; 0x1000]);
        for (i, op) in code.iter().enumerate() {
            ram.write16(i as u32 * 2, *op);
        }
        let mut cpu = Cpu::new();
        cpu.r[13] = 0x800;
        cpu.jump(1);
        for _ in 0..steps {
            cpu.step(&mut ram);
        }
        (cpu, ram)
    }

    #[test]
    fn arm_data_processing_sets_flags() {
        // mov r0, #1; subs r1, r0, #2; adc r2, r0, #0
        let (cpu, _) = arm(&[0xE3A0_0001, 0xE250_1002, 0xE2A0_2000]);
        assert_eq!(cpu.r[1], 0xFFFF_FFFF);
        assert!(cpu.flag(FLAG_N) && !cpu.flag(FLAG_C));
        assert_eq!(cpu.r[2], 1);
    }

    #[test]
    fn arm_rotated_immediate_and_shifts() {
        // mov r0, #0xFF000000; mov r1, r0, lsr #24; movs r2, r1, lsl #31
        let (cpu, _) = arm(&[0xE3A0_04FF, 0xE1A0_1C20, 0xE1B0_2F81]);
        assert_eq!(cpu.r[0], 0xFF00_0000);
        assert_eq!(cpu.r[1], 0xFF);
        assert_eq!(cpu.r[2], 0x8000_0000);
        assert!(cpu.flag(FLAG_C));
    }

    #[test]
    fn arm_block_transfer_round_trip() {
        // mov r0,#1; mov r1,#2; stmdb sp!,{r0,r1}; ldmia sp!,{r2,r3}
        let (cpu, ram) = arm(&[0xE3A0_0001, 0xE3A0_1002, 0xE92D_0003, 0xE8BD_000C]);
        assert_eq!((cpu.r[2], cpu.r[3], cpu.r[13]), (1, 2, 0x800));
        assert_eq!(&ram.0[0x7F8..0x800], &[1, 0, 0, 0, 2, 0, 0, 0]);
    }

    #[test]
    fn arm_long_multiply() {
        // mvn r0,#0 (-1); mov r1,#3; smull r2,r3,r0,r1; umull r4,r5,r0,r1
        let (cpu, _) = arm(&[0xE3E0_0000, 0xE3A0_1003, 0xE0C3_2190, 0xE085_4190]);
        assert_eq!((cpu.r[2], cpu.r[3]), (0xFFFF_FFFD, 0xFFFF_FFFF));
        assert_eq!((cpu.r[4], cpu.r[5]), (0xFFFF_FFFD, 2));
    }

    #[test]
    fn thumb_bl_and_pop_pc_stay_in_thumb() {
        // 0: bl 8 (f000 f802); 4: b 4; 6: nop; 8: push {lr}; a: pop {pc}
        let (cpu, _) = thumb(&[0xF000, 0xF802, 0xE7FE, 0x46C0, 0xB500, 0xBD00], 4);
        assert_eq!(cpu.r[15], 4);
        assert!(cpu.thumb());
        assert_eq!(cpu.r[14], 5);
    }

    #[test]
    fn an_irq_switches_registers_and_returns() {
        // 0: mov r0,#1   ...   0x18: mov r13,#0x100; subs pc,lr,#4
        let mut ram = Ram(vec![0; 0x1000]);
        ram.write32(0, 0xE3A0_0001);
        ram.write32(4, 0xE3A0_0002);
        ram.write32(0x18, 0xE3A0_DC01);
        ram.write32(0x1C, 0xE25E_F004);
        let mut cpu = Cpu::new();
        cpu.set_cpsr(0x1F);
        cpu.r[13] = 0x800;
        cpu.step(&mut ram);
        cpu.irq();
        assert_eq!((cpu.pc(), cpu.cpsr & 0xBF, cpu.r[14]), (0x18, 0x92, 8));
        cpu.step(&mut ram);
        assert_eq!(cpu.r[13], 0x100);
        cpu.step(&mut ram);
        assert_eq!((cpu.pc(), cpu.cpsr, cpu.r[13]), (4, 0x1F, 0x800));
    }

    #[test]
    fn a_block_load_with_s_fills_the_user_registers() {
        // In IRQ mode: ldmia r0, {r13, r14}^
        let mut ram = Ram(vec![0; 0x1000]);
        ram.write32(0, 0xE8D0_6000);
        ram.write32(0x100, 0x1111);
        ram.write32(0x104, 0x2222);
        let mut cpu = Cpu::new();
        cpu.set_cpsr(0xD2);
        cpu.r[0] = 0x100;
        cpu.r[13] = 0x700;
        cpu.step(&mut ram);
        assert_eq!(cpu.r[13], 0x700);
        cpu.set_cpsr(0xDF);
        assert_eq!((cpu.r[13], cpu.r[14]), (0x1111, 0x2222));
    }

    #[test]
    fn thumb_bx_switches_to_arm() {
        // 0: mov r0, pc (r0 = 4); 2: add r0, #8 -> 12 ; 4: bx r0
        let (cpu, _) = thumb(&[0x4678, 0x3008, 0x4700], 3);
        assert!(!cpu.thumb());
        assert_eq!(cpu.r[15], 12);
    }

    #[test]
    fn thumb_alu_and_loads() {
        // mov r0,#0x80; lsl r0,r0,#24; asr r1,r0,#31; ldr r2,[pc,#0]; .word at 8
        let (cpu, _) = thumb(&[0x2080, 0x0600, 0x17C1, 0x4A00, 0x5678, 0x1234], 4);
        assert_eq!(cpu.r[0], 0x8000_0000);
        assert_eq!(cpu.r[1], 0xFFFF_FFFF);
        assert_eq!(cpu.r[2], 0x1234_5678);
    }
}
