//! The ARM7 BIOS functions, run in Rust ("high-level emulation").

use crate::cpu::{Bus, Cpu};
use crate::machine::Memory;

/// Where the game's interrupt handler notes the interrupts it has handled, for IntrWait.
const IRQ_CHECK: u32 = 0x0380_FFF8;

/// Run BIOS function `function` with the CPU's registers as arguments, as the SWI would.
/// Returns the cycles it took, or `None` if it is not emulated.
pub fn call(cpu: &mut Cpu, mem: &mut Memory, function: u8) -> Option<u32> {
    match function {
        // WaitByLoop: four cycles a turn.
        0x03 => Some((cpu.r[0] & 0x00FF_FFFF) * 4 + 4),
        0x04 => Some(intr_wait(cpu, mem)),
        0x05 => {
            cpu.r[0] = 1;
            cpu.r[1] = 1;
            Some(intr_wait(cpu, mem))
        }
        // Halt, Sleep and CustomHalt: until an interrupt.
        0x06 | 0x07 | 0x1F => {
            mem.halted = true;
            Some(4)
        }
        0x08 => {
            // SoundBias: r0 = 0 lowers the bias to 0, anything else raises it to 0x200.
            let level: u16 = if cpu.r[0] == 0 { 0 } else { 0x200 };
            mem.write16(0x0400_0504, level);
            Some(10)
        }
        0x09 => {
            let (n, d) = (cpu.r[0] as i32, cpu.r[1] as i32);
            if d != 0 {
                let q = n.wrapping_div(d);
                cpu.r[0] = q as u32;
                cpu.r[1] = n.wrapping_rem(d) as u32;
                cpu.r[3] = q.unsigned_abs();
            }
            Some(50)
        }
        0x0B => Some(cpu_set(mem, cpu.r[0], cpu.r[1], cpu.r[2])),
        0x0C => {
            let control = cpu.r[2];
            let count = (control & 0x1F_FFFF).div_ceil(8) * 8;
            let control = count | (control & (1 << 24)) | (1 << 26);
            Some(cpu_set(mem, cpu.r[0], cpu.r[1], control))
        }
        0x0D => {
            cpu.r[0] = (cpu.r[0] as f64).sqrt() as u32;
            Some(50)
        }
        0x0E => {
            let (mut crc, addr, len) = (cpu.r[0] as u16, cpu.r[1], cpu.r[2]);
            for i in (0..len & !1).step_by(2) {
                crc = crc16(crc, mem.read16(addr.wrapping_add(i) & !1));
            }
            cpu.r[0] = crc as u32;
            Some(10 + len * 4)
        }
        // IsDebugger: no.
        0x0F => {
            cpu.r[0] = 0;
            Some(4)
        }
        0x1A => {
            cpu.r[0] = sine(cpu.r[0]) as u32;
            Some(4)
        }
        0x1B => {
            cpu.r[0] = pitch(cpu.r[0]) as u32;
            Some(4)
        }
        0x1C => {
            cpu.r[0] = volume(cpu.r[0]) as u32;
            Some(4)
        }
        _ => None,
    }
}

/// IntrWait: wait, halted, until the game's handler has noted one of the interrupts in r1.
/// With r0 set, those noted before do not count.
///
/// The CPU is left on the SWI itself while it waits, so that each interrupt comes back to
/// this check.
fn intr_wait(cpu: &mut Cpu, mem: &mut Memory) -> u32 {
    let mask = cpu.r[1];
    let noted = mem.ram.read32(IRQ_CHECK);
    mem.ime = true;
    if cpu.r[0] != 0 {
        cpu.r[0] = 0;
        mem.ram.write32(IRQ_CHECK, noted & !mask);
    } else if noted & mask != 0 {
        mem.ram.write32(IRQ_CHECK, noted & !mask);
        return 10;
    }
    mem.halted = true;
    cpu.r[15] = cpu.r[15].wrapping_sub(if cpu.thumb() { 2 } else { 4 });
    10
}

/// CpuSet: copy or fill `control & 0x1FFFFF` halfwords (or words with bit 26).
fn cpu_set(bus: &mut impl Bus, src: u32, dst: u32, control: u32) -> u32 {
    let count = control & 0x1F_FFFF;
    let fill = control & (1 << 24) != 0;
    let words = control & (1 << 26) != 0;
    let size = if words { 4 } else { 2 };
    let (mut s, mut d) = (src, dst);
    for _ in 0..count {
        if words {
            let v = bus.read32(s & !3);
            bus.write32(d & !3, v);
        } else {
            let v = bus.read16(s & !1);
            bus.write16(d & !1, v);
        }
        if !fill {
            s = s.wrapping_add(size);
        }
        d = d.wrapping_add(size);
    }
    10 + count * 3
}

/// One step of the BIOS's CRC-16 (polynomial 0xA001), a halfword at a time.
pub(crate) fn crc16(mut crc: u16, v: u16) -> u16 {
    const TABLE: [u16; 16] = [
        0x0000, 0xCC01, 0xD801, 0x1400, 0xF001, 0x3C00, 0x2800, 0xE401, 0xA001, 0x6C00, 0x7800,
        0xB401, 0x5000, 0x9C01, 0x8801, 0x4400,
    ];
    for shift in [0, 4, 8, 12] {
        let t = TABLE[(crc & 15) as usize];
        crc = (crc >> 4) ^ t ^ TABLE[((v >> shift) & 15) as usize];
    }
    crc
}

/// GetSineTable: a quarter of a sine wave in 64 steps, out of 7FFFh.
fn sine(i: u32) -> u16 {
    let x = (i & 0x3F) as f64 * std::f64::consts::PI / 128.0;
    (x.sin() * 32767.0).round() as u16
}

/// GetPitchTable: 2^(i/768) - 1 with 16 fraction bits, an octave in 768 steps.
fn pitch(i: u32) -> u16 {
    let i = i.min(767) as f64;
    ((2f64.powf(i / 768.0) - 1.0) * 65536.0).round() as u16
}

/// GetVolumeTable: the amplitude at (i - 723) tenths of a decibel, for a sound channel's
/// volume of 0 to 127 together with its divider. A channel can halve its volume, quarter it
/// or take a sixteenth, which the driver has it do below -6, -12 and -24 dB, so the table
/// starts again there, that many times as large.
fn volume(i: u32) -> u8 {
    let db = i.min(723) as i32 - 723;
    let divider = match db {
        ..=-241 => 16.0,
        -240..=-121 => 4.0,
        -120..=-61 => 2.0,
        _ => 1.0,
    };
    // The BIOS's table has 127 only where this comes to 128.
    match (128.0 * divider * 10f64.powf(db as f64 / 200.0)).round() as u32 {
        128.. => 127,
        127 => 126,
        v => v as u8,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_tables_start_and_end_as_the_bios_ones() {
        assert_eq!(
            (sine(0), sine(1), sine(2), sine(63)),
            (0, 0x0324, 0x0648, 0x7FF5)
        );
        assert_eq!(
            (pitch(0), pitch(1), pitch(3), pitch(8)),
            (0, 0x3B, 0xB2, 0x1DB)
        );
        assert_eq!(pitch(767), 0xFF8A);
        assert_eq!((volume(0), volume(1), volume(723)), (0, 1, 127));
        // Each part of the volume table ends near 127 and the next starts lower.
        assert_eq!((volume(481), volume(482), volume(483)), (0x7E, 0x7F, 0x20));
        assert_eq!((volume(602), volume(603)), (0x7E, 0x40));
        assert_eq!((volume(662), volume(663), volume(722)), (0x7E, 0x40, 0x7E));
        assert_eq!((volume(300), volume(550), volume(640)), (0x10, 0x46, 0x62));
    }

    #[test]
    fn crc16_of_a_known_string() {
        // CRC-16/MODBUS of "1234" is 0x30BA.
        let crc = [0x3231, 0x3433].iter().fold(0xFFFF, |c, &v| crc16(c, v));
        assert_eq!(crc, 0x30BA);
    }
}
