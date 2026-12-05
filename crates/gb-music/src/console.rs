//! The emulated console a sound engine runs on: a Game Boy (Color) or a Game Boy Advance.

use std::fmt;

use gb_core::midi_note;

/// The most channels a song can have: MP2K's tracks.
pub const MAX_CHANNELS: usize = 16;

/// What a channel plays at the end of a frame, for showing the notes.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Voice {
    /// The MIDI note; for the Game Boy's noise, that of its clock.
    pub note: u8,
    /// 0 (silent) to 15.
    pub volume: u8,
    /// Counts the times the channel was keyed on, wrapping round.
    pub triggers: u8,
}

/// The channels a song is played on: the Game Boy's four, or a GBA song's tracks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Channels {
    GameBoy,
    Tracks(usize),
}

impl Channels {
    pub fn count(self) -> usize {
        match self {
            Channels::GameBoy => 4,
            Channels::Tracks(n) => n,
        }
    }
}

/// A GBA with what the player asks of the song playing on it.
#[derive(Clone)]
pub struct Gba {
    pub machine: gba_core::Machine,
    /// The song started on it.
    pub song: u16,
    /// Each track muted or at a volume from 0 to 1, by the user.
    pub mute: [bool; MAX_CHANNELS],
    pub gain: [f32; MAX_CHANNELS],
    /// What the tracks played at the end of the last frame, and how many there are.
    pub voices: [Voice; MAX_CHANNELS],
    pub tracks: usize,
    /// Each track's note and channel at the end of the last frame, to tell key-ons.
    pub(crate) last: [(u8, u32, bool); MAX_CHANNELS],
}

impl Gba {
    pub fn new(machine: gba_core::Machine) -> Gba {
        Gba {
            machine,
            song: 0,
            mute: [false; MAX_CHANNELS],
            gain: [1.0; MAX_CHANNELS],
            voices: [Voice::default(); MAX_CHANNELS],
            tracks: 0,
            last: [(0, 0, false); MAX_CHANNELS],
        }
    }
}

#[derive(Clone)]
pub enum Console {
    Gb(Box<gb_core::Machine>),
    Gba(Box<Gba>),
}

impl Console {
    /// Interleaved stereo samples made so far.
    pub fn take_samples(&mut self) -> Vec<f32> {
        match self {
            Console::Gb(m) => m.mem.apu.take_samples(),
            Console::Gba(g) => g.machine.mem.sound.take_samples(),
        }
    }

    /// Stop making samples, e.g. to run a song faster than real time, or start again.
    pub fn set_output_enabled(&mut self, enabled: bool) {
        match self {
            Console::Gb(m) => m.mem.apu.set_output_enabled(enabled),
            Console::Gba(g) => g.machine.mem.sound.set_output_enabled(enabled),
        }
    }

    /// A hash of the RAM the game keeps its state in; see [`gb_core::Machine::state_hash`].
    pub fn state_hash(&self) -> u64 {
        match self {
            Console::Gb(m) => m.state_hash(),
            Console::Gba(g) => g.machine.state_hash(),
        }
    }

    pub fn channels(&self) -> Channels {
        match self {
            Console::Gb(_) => Channels::GameBoy,
            Console::Gba(g) => Channels::Tracks(g.tracks),
        }
    }

    pub fn muted(&self, channel: usize) -> bool {
        match self {
            Console::Gb(m) => m.mem.apu.mute.get(channel).copied().unwrap_or(false),
            Console::Gba(g) => g.mute.get(channel).copied().unwrap_or(false),
        }
    }

    pub fn set_muted(&mut self, channel: usize, muted: bool) {
        match self {
            Console::Gb(m) => {
                if let Some(x) = m.mem.apu.mute.get_mut(channel) {
                    *x = muted;
                }
            }
            Console::Gba(g) => {
                if let Some(x) = g.mute.get_mut(channel) {
                    *x = muted;
                }
            }
        }
    }

    pub fn gain(&self, channel: usize) -> f32 {
        match self {
            Console::Gb(m) => m.mem.apu.gain.get(channel).copied().unwrap_or(1.0),
            Console::Gba(g) => g.gain.get(channel).copied().unwrap_or(1.0),
        }
    }

    pub fn set_gain(&mut self, channel: usize, gain: f32) {
        let gain = gain.clamp(0.0, 1.0);
        match self {
            Console::Gb(m) => {
                if let Some(x) = m.mem.apu.gain.get_mut(channel) {
                    *x = gain;
                }
            }
            Console::Gba(g) => {
                if let Some(x) = g.gain.get_mut(channel) {
                    *x = gain;
                }
            }
        }
    }

    /// Take the user's mutes and volumes from `other`, as when this replaces it.
    pub fn copy_controls(&mut self, other: &Console) {
        match (self, other) {
            (Console::Gb(m), Console::Gb(o)) => {
                m.mem.apu.mute = o.mem.apu.mute;
                m.mem.apu.gain = o.mem.apu.gain;
            }
            (Console::Gba(g), Console::Gba(o)) => {
                g.mute = o.mute;
                g.gain = o.gain;
            }
            _ => {}
        }
    }

    /// What each channel plays now.
    pub fn voices(&self) -> Vec<Voice> {
        match self {
            Console::Gb(m) => m
                .mem
                .apu
                .channel_states()
                .iter()
                .enumerate()
                .map(|(ch, s)| Voice {
                    note: midi_note(s.hz(ch)).clamp(0, 255) as u8,
                    volume: if s.sounding { s.volume } else { 0 },
                    triggers: s.triggers,
                })
                .collect(),
            Console::Gba(g) => g.voices[..g.tracks].to_vec(),
        }
    }

    /// The peak level of each channel since the last call, from 0 to 1.
    pub fn take_levels(&mut self) -> Vec<f32> {
        match self {
            Console::Gb(m) => m.mem.apu.take_levels().to_vec(),
            Console::Gba(g) => (0..g.tracks)
                .map(|i| {
                    let heard = if g.mute[i] { 0.0 } else { g.gain[i] };
                    g.voices[i].volume as f32 / 15.0 * heard
                })
                .collect(),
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
