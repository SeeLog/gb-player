//! The emulated console a sound engine runs on: a Game Boy (Color) or a Game Boy Advance.

use std::fmt;

use gb_core::Apu;

#[derive(Clone)]
pub enum Console {
    Gb(Box<gb_core::Machine>),
    Gba(Box<gba_core::Machine>),
}

impl Console {
    /// The Game Boy sound chip, which the GBA has as well.
    pub fn apu(&self) -> &Apu {
        match self {
            Console::Gb(m) => &m.mem.apu,
            Console::Gba(m) => &m.mem.sound.apu,
        }
    }

    pub fn apu_mut(&mut self) -> &mut Apu {
        match self {
            Console::Gb(m) => &mut m.mem.apu,
            Console::Gba(m) => &mut m.mem.sound.apu,
        }
    }

    /// A hash of the RAM the game keeps its state in; see [`gb_core::Machine::state_hash`].
    pub fn state_hash(&self) -> u64 {
        match self {
            Console::Gb(m) => m.state_hash(),
            Console::Gba(m) => m.state_hash(),
        }
    }
}

/// Why a game's sound engine stopped.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CallError {
    Gb(gb_core::CallError),
    Gba(gba_core::CallError),
    /// The driver was given a console it does not run on.
    WrongConsole,
}

impl fmt::Display for CallError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            CallError::Gb(e) => write!(f, "{e}"),
            CallError::Gba(e) => write!(f, "{e}"),
            CallError::WrongConsole => write!(f, "the sound engine is for another console"),
        }
    }
}

impl std::error::Error for CallError {}

impl From<gb_core::CallError> for CallError {
    fn from(e: gb_core::CallError) -> Self {
        CallError::Gb(e)
    }
}

impl From<gba_core::CallError> for CallError {
    fn from(e: gba_core::CallError) -> Self {
        CallError::Gba(e)
    }
}
