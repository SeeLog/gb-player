//! The SPI bus and what is on it: the firmware's flash memory, the power management chip
//! and the touch screen controller.
//!
//! The flash holds no firmware program, only what a game reads from it: the header and the
//! user's settings, here those of a console just set up.

use std::sync::Arc;

use crate::bios::crc16;

const FLASH_SIZE: usize = 0x4_0000;
/// Where the two copies of the user's settings are.
const SETTINGS: [usize; 2] = [0x3_FE00, 0x3_FF00];

/// The flash memory's contents.
fn flash() -> Vec<u8> {
    let mut f = vec![0xFF; FLASH_SIZE];
    f[..0x200].fill(0);
    // The console type (a DS), and where the settings are, in units of eight bytes.
    f[0x1D] = 0xFF;
    f[0x20..0x22].copy_from_slice(&((SETTINGS[0] / 8) as u16).to_le_bytes());
    for (copy, &at) in SETTINGS.iter().enumerate() {
        let s = &mut f[at..at + 0x100];
        s.fill(0);
        s[0] = 5;
        // A birthday, a name of one letter, and the touch screen's calibration.
        s[3] = 1;
        s[4] = 1;
        s[6] = b'A';
        s[0x1A] = 1;
        for (i, v) in [0x02DFu16, 0x032C, 0x2020, 0x0D3B, 0x0CE7, 0xA0E0]
            .iter()
            .enumerate()
        {
            s[0x58 + i * 2..0x5A + i * 2].copy_from_slice(&v.to_le_bytes());
        }
        // Japanese, the settings made; and which copy is the newer.
        s[0x64] = 0;
        s[0x70] = copy as u8;
        let crc = s[..0x70]
            .chunks(2)
            .fold(0xFFFF, |c, w| crc16(c, u16::from_le_bytes([w[0], w[1]])));
        s[0x72..0x74].copy_from_slice(&crc.to_le_bytes());
    }
    f
}

#[derive(Clone)]
pub(crate) struct Spi {
    control: u16,
    data: u8,
    flash: Arc<[u8]>,
    /// The bytes of the transfer so far while the chip stays selected: for the flash, its
    /// command and address.
    command: u8,
    count: u32,
    address: u32,
    power: [u8; 8],
}

impl Spi {
    pub(crate) fn new() -> Spi {
        Spi {
            control: 0,
            data: 0,
            flash: flash().into(),
            command: 0,
            count: 0,
            address: 0,
            // Sound on and amplified, both backlights on.
            power: [0x0D, 0, 0, 0, 0x42, 0, 0, 0],
        }
    }

    pub(crate) fn control(&self) -> u16 {
        self.control
    }

    pub(crate) fn set_control(&mut self, v: u16) {
        // Another device ends the transfer.
        if (v ^ self.control) & 0x0300 != 0 || v & 0x8000 == 0 {
            self.count = 0;
        }
        self.control = v & 0xCF03;
    }

    pub(crate) fn data(&self) -> u8 {
        self.data
    }

    /// Exchange a byte with the selected device; whether the transfer asks for an interrupt.
    pub(crate) fn transfer(&mut self, v: u8) -> bool {
        if self.control & 0x8000 == 0 {
            return false;
        }
        self.data = match (self.control >> 8) & 3 {
            0 => self.power(v),
            1 => self.flash(v),
            _ => 0,
        };
        self.count += 1;
        // Without the hold bit the chip is deselected after the byte.
        if self.control & 0x0800 == 0 {
            self.count = 0;
        }
        self.control & 0x4000 != 0
    }

    fn power(&mut self, v: u8) -> u8 {
        if self.count == 0 {
            self.command = v;
            return 0;
        }
        let reg = (self.command & 7) as usize;
        if self.command & 0x80 != 0 {
            self.power[reg]
        } else {
            self.power[reg] = v;
            0
        }
    }

    fn flash(&mut self, v: u8) -> u8 {
        match self.count {
            0 => {
                self.command = v;
                self.address = 0;
                0
            }
            // Read: three address bytes, then the data.
            1..=3 if self.command == 0x03 => {
                self.address = (self.address << 8) | v as u32;
                0
            }
            _ if self.command == 0x03 => {
                let b = self.flash[self.address as usize % FLASH_SIZE];
                self.address += 1;
                b
            }
            // The status: not busy, not writable.
            _ => 0,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_flash_reads_back_valid_settings() {
        let mut spi = Spi::new();
        spi.set_control(0x8900);
        for b in [0x03, 0x03, 0xFE, 0x00] {
            spi.transfer(b);
        }
        let s: Vec<u8> = (0..0x74)
            .map(|_| {
                spi.transfer(0);
                spi.data()
            })
            .collect();
        assert_eq!(s[0], 5);
        let crc = s[..0x70]
            .chunks(2)
            .fold(0xFFFF, |c, w| crc16(c, u16::from_le_bytes([w[0], w[1]])));
        assert_eq!(crc, u16::from_le_bytes([s[0x72], s[0x73]]));
    }
}
