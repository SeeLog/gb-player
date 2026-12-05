//! The BIOS functions sound engines call, run in Rust ("high-level emulation").

use crate::cpu::{Bus, Cpu};

/// Run BIOS function `function` with the CPU's registers as arguments, as the SWI would.
/// Returns the cycles it took, or `None` if it is not emulated.
pub fn call(cpu: &mut Cpu, bus: &mut impl Bus, function: u8) -> Option<u32> {
    let r = &mut cpu.r;
    match function {
        // SoftReset, RegisterRamReset, Halt, Stop, IntrWait, VBlankIntrWait: nothing runs
        // but the sound engine, so there is nothing to reset or wait for.
        0x00..=0x05 => Some(10),
        0x06 => {
            div(r, r[0] as i32, r[1] as i32);
            Some(50)
        }
        0x07 => {
            div(r, r[1] as i32, r[0] as i32);
            Some(50)
        }
        0x08 => {
            r[0] = (r[0] as f64).sqrt() as u32;
            Some(50)
        }
        0x0B => Some(cpu_set(bus, r[0], r[1], r[2])),
        0x0C => Some(cpu_fast_set(bus, r[0], r[1], r[2])),
        0x19 => {
            // SoundBias: r0 = 0 lowers the bias to 0, anything else raises it to 0x200.
            let level: u16 = if r[0] == 0 { 0 } else { 0x200 };
            let v = bus.read16(0x0400_0088);
            bus.write16(0x0400_0088, (v & !0x3FF) | level);
            Some(10)
        }
        0x1F => {
            r[0] = midi_key_to_freq(bus, r[0], r[1], r[2]);
            Some(50)
        }
        _ => None,
    }
}

fn div(r: &mut [u32; 16], n: i32, d: i32) {
    if d == 0 {
        // The real BIOS loops for a long time and returns garbage.
        r[0] = if n < 0 { u32::MAX } else { 1 };
        r[1] = n as u32;
        r[3] = 1;
        return;
    }
    let q = n.wrapping_div(d);
    r[0] = q as u32;
    r[1] = n.wrapping_rem(d) as u32;
    r[3] = q.unsigned_abs();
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

/// CpuFastSet: like CpuSet in words, the count rounded up to a multiple of 8.
fn cpu_fast_set(bus: &mut impl Bus, src: u32, dst: u32, control: u32) -> u32 {
    let count = (control & 0x1F_FFFF).div_ceil(8) * 8;
    cpu_set(bus, src, dst, count | (control & (1 << 24)) | (1 << 26))
}

/// MidiKey2Freq: the sample rate that plays a WaveData (whose rate at key 60 is the word
/// at +4) at MIDI key `key` plus `fine`/256 semitones.
fn midi_key_to_freq(bus: &mut impl Bus, wave: u32, key: u32, fine: u32) -> u32 {
    let freq = bus.read32(wave.wrapping_add(4) & !3) as f64;
    let semitones = 180.0 - key as f64 - fine as f64 / 256.0;
    (freq / 2f64.powf(semitones / 12.0)) as u32
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn div_returns_quotient_remainder_and_its_magnitude() {
        let mut r = [0u32; 16];
        div(&mut r, -7, 2);
        assert_eq!((r[0] as i32, r[1] as i32, r[3]), (-3, -1, 3));
    }
}
