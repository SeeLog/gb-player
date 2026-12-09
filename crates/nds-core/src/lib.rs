//! A minimal Nintendo DS core: the ARM7 side of the machine, which runs a game's sound
//! driver and has the sound hardware.

pub mod bios;
pub mod cpu;
mod firmware;
pub mod machine;
pub mod ram;
pub mod sound;

pub use cpu::{Bus, Cpu, Step};
pub use machine::{Fault, Machine, CPU_CLOCK, CYCLES_PER_FRAME, CYCLES_PER_LINE};
pub use ram::Ram;
