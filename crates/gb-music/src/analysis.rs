//! Loop-point analysis: running a song faster than real time to find its structure.

use std::collections::HashMap;

use std::sync::Arc;

use gb_core::Machine;

use crate::console::{CallError, Console};

use crate::driver::{Driver, Engine, Song};
use crate::length::{SongLength, FRAME_RATE};
use crate::nitro::ANALYSIS_SPEED;
use crate::probe::{ChannelKey, ChannelProbe, CHANNELS};

/// The default number of frames [`analyze`] runs a song for: ten minutes of music, long
/// enough for any loop in the supported games.
pub const ANALYSIS_FRAMES: u32 = (FRAME_RATE * 600.0) as u32;

/// Find the loop structure of `song` by running it faster than real time.
///
/// When the driver knows where the engine keeps each channel's position in the score, a
/// channel has looped once it reaches a position (command address, return address, loop
/// counter) it was at before. Tempo remainders are ignored on purpose: Gen 1 and 2 carry the
/// fractional part of note lengths over, so the full RAM may take many loops to repeat even
/// though the music has long started over.
///
/// Otherwise the whole RAM is compared between frames. Only the sound engine runs, so it is
/// the engine's state: once a snapshot repeats, everything after it repeats exactly.
///
/// MP2K is always followed through its score ([`crate::mp2k::Mp2k::analyze`]): its RAM
/// holds the mixed sound and its echo, which never repeat. So is a DS's driver
/// ([`crate::nitro::Nitro::analyze`]), whose RAM holds the whole ARM7 program's state; it
/// is played faster than its own tempo, as running a DS takes long.
pub fn analyze(
    rom: &Arc<[u8]>,
    driver: &Driver,
    song: &Song,
    max_frames: u32,
) -> Result<SongLength, CallError> {
    let Ok(mut console) = driver.console(rom, 48_000) else {
        return Ok(SongLength::Unknown);
    };
    if let Some(length) = song.length {
        return Ok(length);
    }
    console.set_output_enabled(false);
    driver.play(&mut console, song)?;
    match (&driver.engine, &mut console) {
        (Engine::Mp2k(e), Console::Gba(g)) => Ok(e.analyze(g, song.id, max_frames)?),
        (Engine::Nitro(e), Console::Nds(n)) => {
            let length = e.analyze(n, max_frames, ANALYSIS_SPEED)?;
            if length != SongLength::Unknown {
                return Ok(length);
            }
            // Played fast, a track may never be met at the same place twice; at the
            // song's own tempo it is.
            let Ok(Console::Nds(mut n)) = driver.console(rom, 48_000) else {
                return Ok(length);
            };
            n.machine.mem.sound.set_output_enabled(false);
            e.start(&mut n, song.id)?;
            Ok(e.analyze(&mut n, max_frames, 1)?)
        }
        (_, Console::Gb(m)) => match driver.probe {
            Some(probe) if probe.validate(m, song) => analyze_score(m, driver, probe, max_frames),
            _ => analyze_ram(m, driver, max_frames),
        },
        _ => Err(CallError::WrongConsole),
    }
}

#[derive(Clone, Copy)]
enum ChannelLoop {
    Searching,
    Unused,
    Loops { intro: u32, period: u32 },
    Ended { at: u32 },
}

fn analyze_score(
    m: &mut Machine,
    driver: &Driver,
    probe: ChannelProbe,
    max_frames: u32,
) -> Result<SongLength, CallError> {
    let mut seen: [HashMap<ChannelKey, u32>; CHANNELS] = Default::default();
    let mut phase = 0;
    let mut prev = probe.read(m);
    let mut prev_timers = probe.note_timers(m);
    let mut state = prev.map(|k| {
        if k.is_some() {
            ChannelLoop::Searching
        } else {
            ChannelLoop::Unused
        }
    });
    for (c, k) in prev.iter().enumerate() {
        if let Some(k) = k {
            seen[c].insert(*k, 0);
        }
    }
    for frame in 1..max_frames {
        if !state.iter().any(|s| matches!(s, ChannelLoop::Searching)) {
            break;
        }
        driver.playback.run_frame(m, &mut phase)?;
        let keys = probe.read(m);
        let timers = probe.note_timers(m);
        for c in 0..CHANNELS {
            let new_note = keys[c] != prev[c] || timers[c] > prev_timers[c];
            if !matches!(state[c], ChannelLoop::Searching) || !new_note {
                continue;
            }
            match keys[c] {
                None => state[c] = ChannelLoop::Ended { at: frame },
                Some(k) => match seen[c].get(&k) {
                    Some(&first) => {
                        state[c] = ChannelLoop::Loops {
                            intro: first,
                            period: frame - first,
                        }
                    }
                    None => {
                        seen[c].insert(k, frame);
                    }
                },
            }
        }
        prev = keys;
        prev_timers = timers;
    }

    let mut intro = 0;
    let mut period = 0;
    let mut end = 0;
    for s in state {
        match s {
            ChannelLoop::Searching => return Ok(SongLength::Unknown),
            ChannelLoop::Unused => {}
            ChannelLoop::Loops {
                intro: i,
                period: p,
            } => {
                intro = intro.max(i);
                period = period.max(p);
            }
            ChannelLoop::Ended { at } => end = end.max(at),
        }
    }
    Ok(if period > 0 {
        SongLength::Loops { intro, period }
    } else {
        SongLength::Ends { at: end }
    })
}

fn analyze_ram(m: &mut Machine, driver: &Driver, max_frames: u32) -> Result<SongLength, CallError> {
    // A timer-driven engine may skip a frame or run several updates in one, so only frames
    // that ran an update are compared, and the song ends when the state stays the same from
    // one such frame to the next. The time to the next update is left out on purpose: it
    // rarely comes back to the same value at a frame boundary, and the RAM alone already pins
    // the loop down to within one update.
    let mut seen: HashMap<u64, u32> = HashMap::new();
    let mut phase = 0;
    let mut updates = 1;
    let mut last = None;
    for frame in 0..max_frames {
        if updates == 0 {
            updates = driver.playback.run_frame(m, &mut phase)?;
            continue;
        }
        let hash = m.state_hash();
        if let Some(&first) = seen.get(&hash) {
            let period = frame - first;
            return Ok(if last == Some(first) {
                SongLength::Ends { at: first }
            } else {
                SongLength::Loops {
                    intro: first,
                    period,
                }
            });
        }
        seen.insert(hash, frame);
        last = Some(frame);
        updates = driver.playback.run_frame(m, &mut phase)?;
    }
    Ok(SongLength::Unknown)
}
