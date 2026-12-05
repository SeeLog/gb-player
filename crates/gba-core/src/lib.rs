//! A minimal Game Boy Advance core: enough of the machine to run a game's sound engine
//! and render its output.

pub mod bios;
pub mod cpu;
pub mod machine;
pub mod sound;

pub use cpu::{Bus, Cpu, Step};
pub use machine::{CallError, Machine, CPU_CLOCK, CYCLES_PER_FRAME, CYCLES_PER_LINE};

/// Largest GBA ROM: 32 MiB.
pub const MAX_ROM_SIZE: usize = 32 << 20;

/// The game title in the ROM header (up to 12 characters at 0xA0).
pub fn title(rom: &[u8]) -> Option<String> {
    let raw = rom.get(0xA0..0xAC)?;
    let s: String = raw
        .iter()
        .take_while(|&&b| b != 0)
        .map(|&b| b as char)
        .collect();
    let s = s.trim().to_string();
    (!s.is_empty()).then_some(s)
}

/// The four-letter game code at 0xAC, e.g. "BPEJ".
pub fn game_code(rom: &[u8]) -> Option<String> {
    let raw = rom.get(0xAC..0xB0)?;
    raw.iter()
        .all(|b| b.is_ascii_alphanumeric())
        .then(|| raw.iter().map(|&b| b as char).collect())
}

/// Whether `rom` looks like a GBA ROM: the fixed header byte 0x96 at 0xB2 and a valid
/// header checksum.
pub fn is_gba_rom(rom: &[u8]) -> bool {
    if rom.len() < 0xC0 || rom[0xB2] != 0x96 {
        return false;
    }
    let sum = rom[0xA0..0xBD]
        .iter()
        .fold(0u8, |acc, &b| acc.wrapping_sub(b));
    sum.wrapping_sub(0x19) == rom[0xBD]
}
