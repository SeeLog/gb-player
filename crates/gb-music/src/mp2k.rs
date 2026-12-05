//! Nintendo's GBA sound engine, MusicPlayer2000 (MP2K, also known as "Sappy" or m4a),
//! which most GBA games use.
//!
//! The engine is found by its machine code, as on the Game Boy: `m4aSongNumStart` has a
//! well-known byte pattern and its literal pool holds the song table. The engine is then
//! run as the game runs it: `m4aSoundInit` once, `m4aSongNumStart(n)` to start a song,
//! and every frame `m4aSoundVSync` and `m4aSoundMain`.

use std::collections::HashMap;

use gba_core::{CallError, Machine, CYCLES_PER_FRAME};

use crate::length::SongLength;

/// Where the engine's routines and tables are in a ROM. Routine addresses have bit 0 set
/// (Thumb).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Mp2k {
    pub init: u32,
    pub main: u32,
    pub vsync: u32,
    pub song_num_start: u32,
    pub song_table: u32,
    pub player_table: u32,
}

/// One entry of the song table.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Mp2kSong {
    /// Its number, which `m4aSongNumStart` takes.
    pub id: u16,
    /// The music player it plays on. Games usually play music on player 0 and sound
    /// effects on the others.
    pub player: u16,
    /// Its header, which songs that share it share.
    pub header: u32,
    pub tracks: u8,
}

const ROM_BASE: u32 = 0x0800_0000;

/// `m4aSongNumStart`: push {lr}; lsls r0,#16; ldr r2,=mplay table; ldr r1,=song table;
/// lsrs r0,#13; adds r0,r1; ldrh r3,[r0,#4]; ... bl MPlayStart.
const SONG_NUM_START: &[Option<u8>] = &pattern(&[
    0x00, 0xB5, 0x00, 0x04, -1, 0x4A, -1, 0x49, 0x40, 0x0B, 0x40, 0x18, 0x83, 0x88, 0x59, 0x00,
    0xC9, 0x18, 0x89, 0x00, 0x89, 0x18, 0x0A, 0x68, 0x01, 0x68, 0x10, 0x1C, 0x00, 0xF0,
]);
/// The start of `m4aSoundInit`: push {r4-r6,lr}; ldr r0,=SoundMainRAM; movs r1,#2;
/// negs r1,r1; ands r0,r1 (the copy of the mixer to IWRAM).
const SOUND_INIT: &[Option<u8>] =
    &pattern(&[0x70, 0xB5, -1, 0x48, 0x02, 0x21, 0x49, 0x42, 0x08, 0x40]);
/// `m4aSoundMain`: push {lr}; bl SoundMain; pop {r0}; bx r0.
const SOUND_MAIN: &[Option<u8>] = &pattern(&[0x00, 0xB5, -1, -1, -1, -1, 0x01, 0xBC, 0x00, 0x47]);
/// The start of `m4aSoundVSync`: ldr r0,=SOUND_INFO_PTR; ldr r0,[r0]; ldr r2,=ID_NUMBER;
/// ldr r3,[r0]; subs r3,r2; cmp r3,#1; bhi.
const SOUND_VSYNC: &[Option<u8>] = &pattern(&[
    -1, 0x48, 0x00, 0x68, -1, 0x4A, 0x03, 0x68, 0x9B, 0x1A, 0x01, 0x2B, -1, 0xD8,
]);

const fn pattern<const N: usize>(bytes: &[i16; N]) -> [Option<u8>; N] {
    let mut out = [None; N];
    let mut i = 0;
    while i < N {
        if bytes[i] >= 0 {
            out[i] = Some(bytes[i] as u8);
        }
        i += 1;
    }
    out
}

fn matches(rom: &[u8], at: usize, pat: &[Option<u8>]) -> bool {
    rom.get(at..at + pat.len())
        .is_some_and(|s| s.iter().zip(pat).all(|(b, p)| p.is_none_or(|p| p == *b)))
}

/// Thumb code is halfword aligned.
fn find_all<'a>(rom: &'a [u8], pat: &'a [Option<u8>]) -> impl Iterator<Item = usize> + 'a {
    let first = pat[0];
    (0..rom.len().saturating_sub(pat.len()))
        .step_by(2)
        .filter(move |&i| first.is_none_or(|b| rom[i] == b) && matches(rom, i, pat))
}

fn word(rom: &[u8], offset: usize) -> Option<u32> {
    Some(u32::from_le_bytes(
        rom.get(offset..offset + 4)?.try_into().ok()?,
    ))
}

/// The value a Thumb `ldr rX, [pc, #imm]` at `offset` loads.
fn literal(rom: &[u8], offset: usize) -> Option<u32> {
    let imm = *rom.get(offset)? as usize * 4;
    word(rom, ((offset + 4) & !3) + imm)
}

fn rom_offset(rom: &[u8], addr: u32) -> Option<usize> {
    let o = addr.checked_sub(ROM_BASE)? as usize;
    (o < rom.len()).then_some(o)
}

fn in_ram(addr: u32) -> bool {
    matches!(addr >> 24, 0x02 | 0x03)
}

impl Mp2k {
    /// Find the engine in `rom`, or `None` if it does not use MP2K.
    pub fn find(rom: &[u8]) -> Option<Mp2k> {
        let select = find_all(rom, SONG_NUM_START).next()?;
        let player_table = literal(rom, select + 4)?;
        let song_table = literal(rom, select + 6)?;
        // m4aSoundMain comes just before m4aSongNumStart, and m4aSoundInit before that.
        let main = (select.saturating_sub(0x20)..select)
            .step_by(2)
            .rev()
            .find(|&i| matches(rom, i, SOUND_MAIN))?;
        let init = (main.saturating_sub(0x200)..main)
            .step_by(2)
            .rev()
            .find(|&i| matches(rom, i, SOUND_INIT))?;
        let vsync = find_all(rom, SOUND_VSYNC).find(|&i| literal(rom, i) == Some(0x0300_7FF0))?;
        let thumb = |o: usize| (ROM_BASE + o as u32) | 1;
        Some(Mp2k {
            init: thumb(init),
            main: thumb(main),
            vsync: thumb(vsync),
            song_num_start: thumb(select),
            song_table,
            player_table,
        })
    }

    /// The music players: for each, its MusicPlayerInfo, its first MusicPlayerTrack and
    /// how many tracks it has.
    fn players(&self, rom: &[u8]) -> Vec<(u32, u32, u8)> {
        let Some(table) = rom_offset(rom, self.player_table) else {
            return Vec::new();
        };
        (0..)
            .map_while(|i| {
                let o = table + i * 12;
                let info = word(rom, o).filter(|&a| in_ram(a))?;
                let tracks = word(rom, o + 4).filter(|&a| in_ram(a))?;
                Some((info, tracks, *rom.get(o + 8)?))
            })
            .collect()
    }

    /// The song table, up to the first entry that is not a song.
    pub fn songs(&self, rom: &[u8]) -> Vec<Mp2kSong> {
        let players = self.players(rom).len();
        let Some(table) = rom_offset(rom, self.song_table) else {
            return Vec::new();
        };
        let mut songs = Vec::new();
        for id in 0..=u16::MAX {
            let o = table + id as usize * 8;
            let Some((header, at)) = word(rom, o).and_then(|h| Some((h, rom_offset(rom, h)?)))
            else {
                break;
            };
            let Some(player) = word(rom, o + 4).map(|v| v as u16) else {
                break;
            };
            if player as usize >= players {
                break;
            }
            songs.push(Mp2kSong {
                id,
                player,
                header,
                tracks: rom[at],
            });
        }
        songs
    }

    /// The songs worth listing: the music. Games list their sound effects first and the
    /// music after, which starts with the first song on player 0; fanfares among it may
    /// play on another player. Each header is listed once.
    pub fn music(&self, rom: &[u8]) -> Vec<Mp2kSong> {
        let songs = self.songs(rom);
        let first = songs
            .iter()
            .position(|s| s.player == 0 && s.tracks > 0)
            .unwrap_or(0);
        let mut seen = std::collections::HashSet::new();
        songs[first..]
            .iter()
            .filter(|s| s.tracks > 0 && seen.insert(s.header))
            .copied()
            .collect()
    }

    /// Run `m4aSoundInit` on a machine just powered on and start song `id`.
    pub fn start(&self, m: &mut Machine, id: u16) -> Result<(), CallError> {
        m.call(self.init, &[], CALL_BUDGET)?;
        m.finish_frame();
        m.call(self.song_num_start, &[id as u32], CALL_BUDGET)?;
        m.finish_frame();
        Ok(())
    }

    /// Play one frame: the engine's VBlank work, then the time until the next one.
    pub fn run_frame(&self, m: &mut Machine) -> Result<(), CallError> {
        m.call(self.vsync, &[], CALL_BUDGET)?;
        m.call(self.main, &[], CALL_BUDGET)?;
        m.finish_frame();
        Ok(())
    }

    /// Where each track of song `id`'s music player is in its score, or `None` for a track
    /// that does not play; see [`Mp2k::analyze`].
    fn positions(&self, m: &mut Machine, tracks: u32, count: u8) -> Vec<Option<TrackKey>> {
        (0..count as u32)
            .map(|i| {
                let t = tracks + i * TRACK_SIZE;
                if m.read8(t) & TRACK_EXISTS == 0 {
                    return None;
                }
                let level = m.read8(t + 2).min(3);
                let mut stack = [0; 3];
                for (j, s) in stack.iter_mut().enumerate().take(level as usize) {
                    *s = m.read32(t + 0x44 + j as u32 * 4);
                }
                Some(TrackKey {
                    cmd: m.read32(t + 0x40),
                    stack,
                    level,
                    repeat: m.read8(t + 3),
                })
            })
            .collect()
    }

    /// Find the loop structure of song `id`, started on `m`, by following where each track
    /// is in its score. A track has looped once it reaches a place (command address,
    /// pattern call stack, repeat counter) it was at before; it has ended once it stops.
    pub fn analyze(
        &self,
        m: &mut Machine,
        id: u16,
        max_frames: u32,
    ) -> Result<SongLength, CallError> {
        let Some(song) = self.songs(m.rom()).into_iter().find(|s| s.id == id) else {
            return Ok(SongLength::Unknown);
        };
        let rom = m.rom().to_vec();
        let Some(&(_, tracks, count)) = self.players(&rom).get(song.player as usize) else {
            return Ok(SongLength::Unknown);
        };
        let mut prev = self.positions(m, tracks, count);
        let mut seen: Vec<HashMap<TrackKey, u32>> = vec![HashMap::new(); prev.len()];
        let mut state: Vec<TrackLoop> = prev
            .iter()
            .enumerate()
            .map(|(i, k)| match k {
                Some(k) => {
                    seen[i].insert(*k, 0);
                    TrackLoop::Searching
                }
                None => TrackLoop::Unused,
            })
            .collect();
        for frame in 1..max_frames {
            if !state.iter().any(|s| matches!(s, TrackLoop::Searching)) {
                break;
            }
            self.run_frame(m)?;
            let keys = self.positions(m, tracks, count);
            for (i, key) in keys.iter().enumerate() {
                if !matches!(state[i], TrackLoop::Searching) || *key == prev[i] {
                    continue;
                }
                state[i] = match key {
                    None => TrackLoop::Ended { at: frame },
                    Some(k) => match seen[i].get(k) {
                        Some(&first) => TrackLoop::Loops {
                            intro: first,
                            period: frame - first,
                        },
                        None => {
                            seen[i].insert(*k, frame);
                            TrackLoop::Searching
                        }
                    },
                };
            }
            prev = keys;
        }
        let (mut intro, mut period, mut end) = (0, 0, 0);
        for s in state {
            match s {
                TrackLoop::Searching => return Ok(SongLength::Unknown),
                TrackLoop::Unused => {}
                TrackLoop::Loops {
                    intro: i,
                    period: p,
                } => {
                    intro = intro.max(i);
                    period = period.max(p);
                }
                TrackLoop::Ended { at } => end = end.max(at),
            }
        }
        Ok(if period > 0 {
            SongLength::Loops { intro, period }
        } else {
            SongLength::Ends { at: end }
        })
    }
}

/// Cycles a routine may take before it is given up on.
const CALL_BUDGET: u64 = 4 * CYCLES_PER_FRAME as u64;

/// The size of a MusicPlayerTrack, and its flag for a track that plays.
const TRACK_SIZE: u32 = 0x50;
const TRACK_EXISTS: u8 = 0x80;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct TrackKey {
    cmd: u32,
    stack: [u32; 3],
    level: u8,
    repeat: u8,
}

#[derive(Clone, Copy)]
enum TrackLoop {
    Searching,
    Unused,
    Loops { intro: u32, period: u32 },
    Ended { at: u32 },
}
