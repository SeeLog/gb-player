//! The DS sound system of Nintendo's SDK ("Nitro"), which most DS games use.
//!
//! A DS has two processors. The sound chip belongs to the ARM7, and so does the sound driver:
//! the sequencer that reads a song's score and works the sixteen channels is part of the
//! ARM7 program every game carries. The game itself runs on the ARM9, where it loads songs
//! from its sound archive (SDAT) into main memory and tells the driver, through the FIFO
//! between the processors, what to play.
//!
//! The game's ARM7 program is run as it is on [`nds_core::Machine`]. This module stands in
//! for the ARM9: it answers the ARM7 while that starts up, puts a song's sequence, bank and
//! wave archives in main memory as the SDK's library does, and sends the driver the commands
//! that library sends to start a sequence.
//!
//! Two more things are the ARM9's and done here as the library does them. A stream (STRM) is
//! recorded sound, too long for memory: two looping channels play a small buffer, which is
//! kept filled ahead of them. The reverb some games put on a few songs is the capture units
//! recording the mixer into a buffer that channels 1 and 3 play again, one buffer later.

use std::collections::HashMap;
use std::io::{self, Read, Seek, SeekFrom};

use nds_core::{Fault, Machine, Ram, CPU_CLOCK, CYCLES_PER_LINE};

use crate::console::{Nds, Voice, MAX_CHANNELS};
use crate::length::SongLength;

// ---------------------------------------------------------------- the ROM, cut down

/// A DS ROM is far larger than its music, so only what plays it is kept in memory: the
/// header, the ARM7 program and the sound archive, behind this mark and their two lengths.
const MAGIC: &[u8; 8] = b"NDSMUSIC";
const HEADER_SIZE: usize = 0x200;
const PACK_HEADER: usize = MAGIC.len() + 8 + HEADER_SIZE;
/// The ARM7 program shares 4 MiB of main memory with everything else.
const MAX_ARM7: usize = 0x10_0000;
const MAX_SDAT: usize = 0x2000_0000;
const MAX_FILES: usize = 0x1_0000;

/// Whether `header`, the first bytes of a file, is a DS ROM's: the checksum of the logo in
/// it is always the same.
pub fn is_nds_header(header: &[u8]) -> bool {
    header.len() >= HEADER_SIZE && header[0x15C..0x15E] == [0x56, 0xCF]
}

/// Read from a DS ROM, whose first [`HEADER_SIZE`] bytes are `header`, what its music needs.
/// The sound archive is the largest file that is one: a few games carry a second, left over
/// from an earlier one.
pub fn pack<F: Read + Seek>(file: &mut F, header: &[u8]) -> io::Result<Vec<u8>> {
    let word = |o: usize| u32::from_le_bytes(header[o..o + 4].try_into().unwrap());
    let mut read_at = |at: u32, len: usize| -> io::Result<Vec<u8>> {
        let mut data = Vec::new();
        file.seek(SeekFrom::Start(at as u64))?;
        file.take(len as u64).read_to_end(&mut data)?;
        Ok(data)
    };
    let arm7 = read_at(word(0x30), (word(0x3C) as usize).min(MAX_ARM7))?;
    let fat = read_at(word(0x48), (word(0x4C) as usize).min(MAX_FILES * 8))?;
    let mut sdat = (0, 0);
    for entry in fat.as_chunks::<8>().0 {
        let start = u32::from_le_bytes(entry[..4].try_into().unwrap());
        let end = u32::from_le_bytes(entry[4..].try_into().unwrap());
        let len = end.saturating_sub(start) as usize;
        if len <= sdat.1 || !(0x40..=MAX_SDAT).contains(&len) {
            continue;
        }
        if read_at(start, 4)? == b"SDAT" {
            sdat = (start, len);
        }
    }
    let sdat = read_at(sdat.0, sdat.1)?;
    let mut out = Vec::with_capacity(PACK_HEADER + arm7.len() + sdat.len());
    out.extend_from_slice(MAGIC);
    out.extend_from_slice(&(arm7.len() as u32).to_le_bytes());
    out.extend_from_slice(&(sdat.len() as u32).to_le_bytes());
    out.extend_from_slice(&header[..HEADER_SIZE]);
    out.extend_from_slice(&arm7);
    out.extend_from_slice(&sdat);
    Ok(out)
}

struct Pack<'a> {
    header: &'a [u8],
    arm7: &'a [u8],
    sdat: &'a [u8],
}

fn unpack(rom: &[u8]) -> Option<Pack<'_>> {
    if rom.get(..MAGIC.len())? != MAGIC {
        return None;
    }
    let arm7_len = le32(rom, 8)? as usize;
    let sdat_len = le32(rom, 12)? as usize;
    let header = rom.get(16..PACK_HEADER)?;
    let arm7 = rom.get(PACK_HEADER..PACK_HEADER.checked_add(arm7_len)?)?;
    let rest = &rom[PACK_HEADER + arm7_len..];
    Some(Pack {
        header,
        arm7,
        sdat: rest.get(..sdat_len)?,
    })
}

/// Whether `rom` is what [`pack`] made of a DS ROM.
pub fn is_nds_rom(rom: &[u8]) -> bool {
    rom.starts_with(MAGIC)
}

/// The title in the header of a DS ROM.
pub fn title(rom: &[u8]) -> Option<String> {
    let header = unpack(rom)?.header;
    let text: String = header[..12]
        .iter()
        .take_while(|&&b| b != 0)
        .map(|&b| if b.is_ascii_graphic() { b as char } else { ' ' })
        .collect();
    Some(text.trim().to_string())
}

fn le16(data: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_le_bytes(
        data.get(at..at.checked_add(2)?)?.try_into().ok()?,
    ))
}

fn le32(data: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_le_bytes(
        data.get(at..at.checked_add(4)?)?.try_into().ok()?,
    ))
}

// ---------------------------------------------------------------- the sound archive

/// The kinds of entries in a sound archive's tables, by their place there.
const SEQ: usize = 0;
const BANK: usize = 2;
const WAVE_ARC: usize = 3;
const PLAYER: usize = 4;
const STREAM_PLAYER: usize = 6;
const STREAM: usize = 7;

/// A sound archive: tables of sequences, banks, wave archives and players (INFO), their
/// names where the game kept them (SYMB), and the files themselves (FAT).
#[derive(Clone, Copy)]
struct Sdat<'a>(&'a [u8]);

struct SeqInfo {
    file: u16,
    bank: u16,
    volume: u8,
    channel_priority: u8,
    player: u8,
}

impl<'a> Sdat<'a> {
    fn new(data: &'a [u8]) -> Option<Sdat<'a>> {
        (data.get(..4)? == b"SDAT").then_some(Sdat(data))
    }

    /// Where a block starts: 0 the names, 1 the tables, 2 the file table.
    fn block(&self, i: usize) -> Option<usize> {
        le32(self.0, 0x10 + i * 8)
            .map(|o| o as usize)
            .filter(|&o| o != 0)
    }

    /// The entries a table of `block` has for `kind`, and where entry `i` is in it.
    fn entry(&self, block: usize, kind: usize, i: usize) -> Option<usize> {
        let base = self.block(block)?;
        let table = base.checked_add(le32(self.0, base + 8 + kind * 4)? as usize)?;
        if i >= le32(self.0, table)? as usize {
            return None;
        }
        let at = le32(self.0, table + 4 + i * 4)? as usize;
        (at != 0).then(|| base.checked_add(at)).flatten()
    }

    fn count(&self, kind: usize) -> usize {
        (|| {
            let base = self.block(1)?;
            let table = base.checked_add(le32(self.0, base + 8 + kind * 4)? as usize)?;
            Some((le32(self.0, table)? as usize).min(MAX_FILES))
        })()
        .unwrap_or(0)
    }

    fn name(&self, kind: usize, i: usize) -> Option<&'a str> {
        let at = self.entry(0, kind, i)?;
        let text = self.0.get(at..)?;
        let end = text.iter().position(|&b| b == 0)?;
        std::str::from_utf8(&text[..end])
            .ok()
            .filter(|s| !s.is_empty())
    }

    fn file(&self, id: u16) -> Option<&'a [u8]> {
        let fat = self.block(2)?;
        if id as u32 >= le32(self.0, fat + 8)? {
            return None;
        }
        let record = fat + 12 + id as usize * 16;
        let start = le32(self.0, record)? as usize;
        let len = le32(self.0, record + 4)? as usize;
        self.0.get(start..start.checked_add(len)?)
    }

    fn seq(&self, i: usize) -> Option<SeqInfo> {
        let at = self.entry(1, SEQ, i)?;
        let b = self.0.get(at..at + 10)?;
        Some(SeqInfo {
            file: le16(b, 0)?,
            bank: le16(b, 4)?,
            volume: b[6],
            channel_priority: b[7],
            player: b[9],
        })
    }

    /// A bank's file and its wave archives.
    fn bank(&self, i: usize) -> Option<(u16, [u16; 4])> {
        let at = self.entry(1, BANK, i)?;
        let mut arcs = [NONE; 4];
        for (j, a) in arcs.iter_mut().enumerate() {
            *a = le16(self.0, at + 4 + j * 2)?;
        }
        Some((le16(self.0, at)?, arcs))
    }

    fn wave_arc(&self, i: usize) -> Option<u16> {
        le16(self.0, self.entry(1, WAVE_ARC, i)?)
    }

    /// The channels a player's sequences may use; none set means all.
    fn player_channels(&self, i: usize) -> Option<u16> {
        le16(self.0, self.entry(1, PLAYER, i)? + 2)
    }

    /// A stream's file, its volume and its player.
    fn stream(&self, i: usize) -> Option<(u16, u8, u8)> {
        let at = self.entry(1, STREAM, i)?;
        let b = self.0.get(at..at + 7)?;
        Some((le16(b, 0)?, b[4], b[6]))
    }

    /// The sound channels a stream player plays the left and right of its streams on.
    fn stream_channels(&self, i: usize) -> Option<[u8; 2]> {
        let at = self.entry(1, STREAM_PLAYER, i)?;
        let b = self.0.get(at..at + 3)?;
        let right = if b[0] >= 2 { b[2] } else { b[1] };
        (b[0] >= 1 && b[1] < 16 && right < 16).then_some([b[1], right])
    }
}

/// A stream file: PCM in blocks, each with the channels one after another.
struct StreamFile<'a> {
    data: &'a [u8],
    /// Bytes to a sample: 1 or 2.
    width: usize,
    looped: bool,
    channels: usize,
    /// The channels' timer for its sample rate.
    timer: u16,
    loop_start: u32,
    samples: u32,
    start: usize,
    blocks: usize,
    block_len: usize,
    block_samples: usize,
    last_len: usize,
}

impl<'a> StreamFile<'a> {
    /// `None` for what is no stream, or one in ADPCM, which is not played.
    fn new(data: &'a [u8]) -> Option<StreamFile<'a>> {
        if data.get(..4)? != b"STRM" || data.get(0x10..0x14)? != b"HEAD" {
            return None;
        }
        let width = match *data.get(0x18)? {
            0 => 1,
            1 => 2,
            _ => return None,
        };
        let word = |at| le32(data, at).map(|v| v as usize);
        // The file has its timer in units of 32, and its rate besides.
        let timer = match (le16(data, 0x1E)?, le16(data, 0x1C)?) {
            (0, 0) => return None,
            (0, rate) => SOUND_CLOCK / rate as u32,
            (time, _) => time as u32 * 32,
        };
        let file = StreamFile {
            data,
            width,
            looped: data[0x19] != 0,
            channels: data[0x1A] as usize,
            timer: timer.clamp(1, 0xFFFF) as u16,
            loop_start: le32(data, 0x20)?,
            samples: le32(data, 0x24)?,
            start: word(0x28)?,
            blocks: word(0x2C)?,
            block_len: word(0x30)?,
            block_samples: word(0x34)?,
            last_len: word(0x38)?,
        };
        let playable = (1..=2).contains(&file.channels)
            && file.samples > 0
            && file.blocks > 0
            && file.block_samples > 0
            && file.loop_start < file.samples;
        playable.then_some(file)
    }

    /// Sample `i` of a channel, as 16 bits.
    fn sample(&self, channel: usize, i: u32) -> i16 {
        let block = (i as usize / self.block_samples).min(self.blocks - 1);
        let len = if block + 1 == self.blocks {
            self.last_len
        } else {
            self.block_len
        };
        let within = (i as usize - block * self.block_samples) * self.width;
        let read = || {
            let at = block
                .checked_mul(self.block_len)?
                .checked_mul(self.channels)?
                .checked_add(self.start)?
                .checked_add(channel * len)?
                .checked_add(within)?;
            let bytes = self.data.get(at..at + self.width)?;
            Some(match *bytes {
                [b] => ((b as i8) as i16) << 8,
                _ => i16::from_le_bytes([bytes[0], bytes[1]]),
            })
        };
        if within < len {
            read().unwrap_or(0)
        } else {
            0
        }
    }

    /// The `n`th sample it plays, counting on through its loop, or `None` after its end.
    fn played(&self, n: u64) -> Option<u32> {
        if n < self.samples as u64 {
            Some(n as u32)
        } else if self.looped {
            let period = (self.samples - self.loop_start) as u64;
            Some(self.loop_start + ((n - self.loop_start as u64) % period) as u32)
        } else {
            None
        }
    }
}

/// The clock of the sound channels' timers: half the ARM7's.
const SOUND_CLOCK: u32 = CPU_CLOCK / 2;

/// A stream as it plays: see [`Nitro::start`].
#[derive(Debug, Clone, Copy)]
pub(crate) struct Stream {
    /// Its number in the archive.
    index: u16,
    /// How many channels it has, the sound channels they play on, and their buffers.
    count: usize,
    channels: [u8; 2],
    buffers: [u32; 2],
    /// The timer for its sample rate, and what the channels have, by the tempo.
    timer: u16,
    set_timer: u16,
    /// The volumes the channels have.
    volume: u8,
    set_volume: [u8; 2],
    /// Samples put in the buffers and samples played, from its start on.
    filled: u64,
    played: u64,
    /// Where the first channel was in its buffer at the last look.
    cursor: u32,
    /// It reached its end and was stopped.
    ended: bool,
}

/// The samples of a stream's buffer for each channel: a quarter of a second.
const STREAM_BUFFER: u32 = 0x2000;
/// The buffer is filled up to this far behind where the channels play.
const STREAM_GUARD: u64 = 64;

/// No wave archive, in a bank's list of them.
const NONE: u16 = 0xFFFF;

/// The tracks a sequence plays on, as the numbers its score gives them: it starts with the
/// command that names them all (FEh), or else has the one track 0.
fn track_numbers(sseq: &[u8]) -> Vec<u8> {
    let mask = (|| {
        let data = sseq.get(le32(sseq, 0x18)? as usize..)?;
        (*data.first()? == 0xFE).then(|| le16(data, 1)).flatten()
    })()
    .unwrap_or(1);
    (0..16).filter(|i| (mask | 1) >> i & 1 != 0).collect()
}

// ---------------------------------------------------------------- the driver

/// Why a song could not be played.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Error {
    /// The ARM7 program stopped.
    Fault(Fault),
    /// The ARM7 program did not start a sound driver that answers.
    NoDriver,
    /// The song's data is missing, broken or too large for the console's memory.
    Data,
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Error::Fault(e) => write!(f, "{e}"),
            Error::NoDriver => write!(f, "the game's sound driver did not start"),
            Error::Data => write!(f, "the song's data cannot be loaded"),
        }
    }
}

impl std::error::Error for Error {}

impl From<Fault> for Error {
    fn from(e: Fault) -> Self {
        Error::Fault(e)
    }
}

/// A sequence of a sound archive that is music.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NitroSong {
    /// Its number in the archive.
    pub id: u16,
    /// Its name there, where the game kept the names.
    pub name: Option<String>,
}

/// A DS game with the SDK's sound driver: where its ARM7 program goes and starts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Nitro {
    load: u32,
    entry: u32,
}

// What the ARM9 shares with the ARM7 at the top of main memory: a copy of the ROM's header,
// each side's flags for the FIFO tags it listens to, and the owner of the lock both
// processors' card code takes.
const SHARED_HEADER: u32 = 0x027F_FE00;
const ARM9_LISTENS: u32 = 0x027F_FF88;
const ARM7_LISTENS: u32 = 0x027F_FF8C;
const LOCK_OWNER: u32 = 0x027F_FFF4;
/// The lock as the ARM9's start-up code leaves it.
const LOCK_FREE: u16 = 0x7F;

// FIFO words are a tag in bits 0 to 4 and data from bit 6.
const TAG_SOUND: u32 = 7;
const TAG_CARTRIDGE: u32 = 13;
const DATA_SHIFT: u32 = 6;

// Main memory as this module lays it out below the ARM7 program: the work the driver shares,
// room for its answer to READ_DRIVER_INFO, the buffer the cartridge code asks for, command
// lists, and then the song.
const SHARED_WORK: u32 = 0x0200_0000;
const DRIVER_INFO: u32 = 0x0200_1000;
const CARTRIDGE_WORK: u32 = 0x0200_3000;
const COMMANDS: u32 = 0x0200_4000;
const COMMANDS_END: u32 = 0x0200_8000;
const SONG_DATA: u32 = 0x0200_8000;
/// Above this the two processors share their system work.
const MAIN_TOP: u32 = 0x023F_0000;

// The driver's commands, as SNDCommand { next, id, arg[4] }.
const COMMAND_SIZE: u32 = 0x18;
const CMD_PREPARE_SEQ: u32 = 2;
const CMD_START_PREPARED_SEQ: u32 = 3;
const CMD_PLAYER_PARAM: u32 = 6;
const CMD_TRACK_PARAM: u32 = 7;
const CMD_ALLOCATABLE_CHANNEL: u32 = 9;
const CMD_START_TIMER: u32 = 12;
const CMD_STOP_TIMER: u32 = 13;
const CMD_SETUP_CHANNEL_PCM: u32 = 14;
const CMD_SETUP_CAPTURE: u32 = 17;
const CMD_CHANNEL_TIMER: u32 = 19;
const CMD_CHANNEL_VOLUME: u32 = 20;
const CMD_LOCK_CHANNEL: u32 = 26;
const CMD_SHARED_WORK: u32 = 29;
const CMD_READ_DRIVER_INFO: u32 = 33;

// READ_DRIVER_INFO's answer ends with where the driver's work is; in it are the players
// and the tracks.
const INFO_WORK_POINTER: u32 = 0x11C0;
const WORK_PLAYERS: u32 = 0x540;
const WORK_TRACKS: u32 = 0x780;
const TRACK_SIZE: u32 = 0x40;
const MAX_TRACKS: u8 = 32;

// SNDPlayer: flags (bit 0: it plays), the priority of its channels, its volume in 0.1 dB,
// its tracks by their numbers in the score (FFh: none), and the tempo factor (256: the
// song's own).
const PLAYER_ACTIVE: u8 = 1;
const PLAYER_PRIORITY: u32 = 0x04;
const PLAYER_FADER: u32 = 0x06;
const PLAYER_TRACKS: u32 = 0x08;
const PLAYER_TEMPO_RATIO: u32 = 0x1A;

// SNDTrack: flags (bit 0: it plays), volume and expression, the listener's volume in 0.1 dB,
// where it is in the score with its calls and loops, and its first channel.
const TRACK_ACTIVE: u8 = 1;
const TRACK_VOLUME: u32 = 0x04;
const TRACK_EXPRESSION: u32 = 0x05;
const TRACK_FADER: u32 = 0x0A;
const TRACK_CURSOR: u32 = 0x28;
const TRACK_CALL_STACK: u32 = 0x2C;
const TRACK_LOOP_COUNTS: u32 = 0x38;
const TRACK_CALL_DEPTH: u32 = 0x3B;
const TRACK_CHANNELS: u32 = 0x3C;

// SNDExChannel: the envelope's phase (3: release), flags (bit 0: it plays), key and
// velocity, and the track's next channel.
const CHANNEL_ENVELOPE: u32 = 0x02;
const CHANNEL_FLAGS: u32 = 0x03;
const CHANNEL_KEY: u32 = 0x08;
const CHANNEL_VELOCITY: u32 = 0x09;
const CHANNEL_NEXT: u32 = 0x50;
const ENVELOPE_RELEASE: u8 = 3;

/// Silence, in the 0.1 dB the driver counts volumes in; it plays nothing below -72.3 dB.
const SILENT: i16 = -0x8000;
const QUIETEST: i32 = -723;

/// A track must stay at one place this long, and as long as the other tracks' loop, to
/// count as parked: ten seconds.
const PARKED_FRAMES: u32 = 600;

/// A player whose sequences may use at least this many channels plays music.
const MUSIC_CHANNELS: u32 = 8;

/// The tempo factor that plays a song at its own tempo.
pub const TEMPO_OWN: u16 = 256;

/// How many times as fast [`crate::analyze`] plays a song to find its loop.
pub const ANALYSIS_SPEED: u16 = 4;

/// Sequences are counted from 0 and streams from here, as songs.
pub const STREAM_ID: u16 = 0x8000;

/// SND_SetupChannelPcm for 16-bit samples that loop from their start: `words` of them at
/// `data`, at a volume and panning of 0 to 127.
fn setup_channel(channel: u8, timer: u16, data: u32, words: u32, volume: u8, pan: u8) -> [u32; 5] {
    const LOOP: u32 = 1 << 26;
    const PCM16: u32 = 1 << 24;
    [
        CMD_SETUP_CHANNEL_PCM,
        channel as u32 | (timer as u32) << 16,
        data,
        (volume as u32) << 24 | words,
        LOOP | PCM16 | (pan as u32) << 16,
    ]
}

/// The reverb a game puts on a song: what its ARM9 code starts when it plays the song, as
/// it is not in the sound archive. `channels` are those the song may use meanwhile.
struct Reverb {
    volume: u8,
    channels: u16,
}

/// Diamond, Pearl and Platinum play their opening and title screen with a reverb, and their
/// credits with a quieter one, on fifteen channels instead of the usual eleven.
fn reverb(title: &str, name: Option<&str>) -> Option<Reverb> {
    if !matches!(title, "POKEMON D" | "POKEMON P" | "POKEMON PL") {
        return None;
    }
    let volume = match name? {
        "SEQ_TITLE00" | "SEQ_TITLE01" => 30,
        "SEQ_BLD_ENDING" => 15,
        _ => return None,
    };
    Some(Reverb {
        volume,
        channels: 0x7FFF,
    })
}

// The reverb as NNS_SndCaptureStartReverb sets it up for these games: each capture unit
// records its side of the mixer at 16 kHz into its half of a buffer, which channels 1 and 3
// play at the same rate, so what sounded comes again 64 ms later.
const REVERB_BUFFER: u32 = 0x1000;
const REVERB_TIMER: u16 = (SOUND_CLOCK / 16_000) as u16;
const REVERB_CHANNELS: u32 = 1 << 1 | 1 << 3;
/// SND_SetupCapture's flags: the second unit, and recording round and round.
const CAPTURE_UNIT_1: u32 = 1 << 31;
const CAPTURE_LOOP: u32 = 1 << 29;

fn reverb_commands(buffer: u32, volume: u8) -> Vec<[u32; 5]> {
    let half = REVERB_BUFFER / 2;
    let words = half / 4;
    let (left, right) = (buffer, buffer + half);
    vec![
        [CMD_LOCK_CHANNEL, REVERB_CHANNELS, 0, 0, 0],
        setup_channel(1, REVERB_TIMER, left, words, volume, 0),
        [CMD_SETUP_CAPTURE, left, words, CAPTURE_LOOP, 0],
        setup_channel(3, REVERB_TIMER, right, words, volume, 127),
        [
            CMD_SETUP_CAPTURE,
            right,
            words,
            CAPTURE_UNIT_1 | CAPTURE_LOOP,
            0,
        ],
        [CMD_START_TIMER, REVERB_CHANNELS, 0b11, 0, 0],
    ]
}

/// The player of the driver's sixteen the song is started on.
const SLOT: u32 = 0;

/// While it starts, the ARM7 gives the ARM9 about a thousand cycles to answer on IPCSYNC.
const BOOT_SLICE: u64 = 200;
/// The longest the ARM7 program may take to start its sound driver (the games take up to
/// an eighth of this), and the driver to answer a command list.
const BOOT_CYCLES: u64 = CPU_CLOCK as u64;
const ANSWER_CYCLES: u64 = CPU_CLOCK as u64 / 4;

/// The ARM7 cycles in one of the player's frames, as a fraction: its frames are the Game
/// Boy's.
const FRAME_CYCLES_NUM: u64 = CPU_CLOCK as u64 * gb_core::CYCLES_PER_FRAME as u64;
const FRAME_CYCLES_DEN: u64 = gb_core::CPU_CLOCK as u64;

/// The volume the SDK's library works out for 0 to 127, in 0.1 dB.
fn decibels(volume: u8) -> i32 {
    match volume {
        0 => SILENT as i32,
        v => (200.0 * (v.min(127) as f64 / 127.0).log10()).round() as i32,
    }
}

fn align(addr: u32) -> u32 {
    (addr + 31) & !31
}

impl Nitro {
    /// The driver of `rom`, which [`pack`] made, or `None` if it has no sound archive or
    /// its ARM7 program does not fit a DS.
    pub fn find(rom: &[u8]) -> Option<Nitro> {
        let pack = unpack(rom)?;
        let entry = le32(pack.header, 0x34)?;
        let load = le32(pack.header, 0x38)?;
        let end = load.checked_add(pack.arm7.len() as u32)?;
        let fits = (SONG_DATA + 0x10_0000..=MAIN_TOP).contains(&load) && end <= MAIN_TOP
            || (0x037F_8000..0x0381_0000).contains(&load) && end <= 0x0381_0000;
        if pack.arm7.is_empty() || !fits || !(load..end).contains(&entry) {
            return None;
        }
        let sdat = Sdat::new(pack.sdat)?;
        (sdat.count(SEQ) > 0).then_some(Nitro { load, entry })
    }

    /// The songs worth listing: the music. A game plays its music on players that may use
    /// most of the sixteen channels, and its sound effects and voices on players with a
    /// few. Its streams are music too; they are numbered from [`STREAM_ID`].
    pub fn music(&self, rom: &[u8]) -> Vec<NitroSong> {
        let Some(sdat) = unpack(rom).and_then(|p| Sdat::new(p.sdat)) else {
            return Vec::new();
        };
        let streams = (0..sdat.count(STREAM).min(STREAM_ID as usize)).filter_map(|i| {
            let (file, ..) = sdat.stream(i)?;
            StreamFile::new(sdat.file(file)?)?;
            Some(NitroSong {
                id: STREAM_ID + i as u16,
                name: sdat.name(STREAM, i).map(str::to_string),
            })
        });
        (0..sdat.count(SEQ).min(STREAM_ID as usize))
            .filter_map(|i| {
                let seq = sdat.seq(i)?;
                // An entry without its file is not a song.
                sdat.file(seq.file)?;
                let channels = match sdat.player_channels(seq.player as usize) {
                    Some(0) | None => 16,
                    Some(mask) => mask.count_ones(),
                };
                (channels >= MUSIC_CHANNELS).then(|| NitroSong {
                    id: i as u16,
                    name: sdat.name(SEQ, i).map(str::to_string),
                })
            })
            .chain(streams)
            .collect()
    }

    /// A DS as the firmware leaves it when it starts the game, with nothing playing yet.
    pub fn machine(&self, rom: &[u8], sample_rate: u32) -> Machine {
        let arm7 = unpack(rom).map_or(&[][..], |p| p.arm7);
        Machine::new(arm7, self.load, self.entry, sample_rate)
    }

    /// Start the ARM7 program on a machine just switched on, and song `id` once its sound
    /// driver answers: a sequence, or from [`STREAM_ID`] on a stream.
    pub fn start(&self, n: &mut Nds, id: u16) -> Result<(), Error> {
        let rom = n.rom.clone();
        let pack = unpack(&rom).ok_or(Error::Data)?;
        let sdat = Sdat::new(pack.sdat).ok_or(Error::Data)?;
        self.boot(n, pack.header)?;
        n.song = id;
        n.stream = None;
        n.voices = [Voice::default(); MAX_CHANNELS];
        n.last = [(0, 0, false); MAX_CHANNELS];
        if id >= STREAM_ID {
            return self.start_stream(n, sdat, id - STREAM_ID);
        }

        let seq = sdat.seq(id as usize).ok_or(Error::Data)?;
        let sseq = sdat.file(seq.file).ok_or(Error::Data)?;
        let score = le32(sseq, 0x18).filter(|&o| (o as usize) < sseq.len());
        let (bank_file, arcs) = sdat.bank(seq.bank as usize).ok_or(Error::Data)?;
        let sbnk = sdat.file(bank_file).filter(|f| f.len() >= 0x3C);
        let (Some(score), Some(sbnk)) = (score, sbnk) else {
            return Err(Error::Data);
        };

        // The files go into main memory one after another, as the library's heap has them.
        let top = if self.load >> 24 == 0x02 {
            self.load
        } else {
            MAIN_TOP
        };
        let ram = &mut n.machine.mem.ram;
        let mut next = SONG_DATA;
        let mut place = |ram: &mut Ram, file: &[u8]| -> Result<u32, Error> {
            let at = next;
            let end = at as u64 + file.len() as u64;
            if end > top as u64 {
                return Err(Error::Data);
            }
            ram.load(at, file);
            next = align(end as u32);
            Ok(at)
        };
        let seq_at = place(ram, sseq)?;
        let bank_at = place(ram, sbnk)?;
        // A bank is tied to each of its wave archives as SND_AssignWaveArc ties them: the
        // bank's link points at the archive and joins the list of the banks that use it.
        for (i, &arc) in arcs.iter().enumerate() {
            if arc == NONE {
                continue;
            }
            let swar = sdat
                .wave_arc(arc as usize)
                .and_then(|file| sdat.file(file))
                .filter(|f| f.len() >= 0x3C)
                .ok_or(Error::Data)?;
            let arc_at = place(ram, swar)?;
            let link = bank_at + 0x18 + i as u32 * 8;
            ram.write32(link, arc_at);
            ram.write32(link + 4, 0);
            ram.write32(arc_at + 0x18, link);
        }

        let title = title(&rom).unwrap_or_default();
        let reverb = reverb(&title, sdat.name(SEQ, id as usize));
        let mut commands = match &reverb {
            Some(r) => reverb_commands(place(ram, &[0; REVERB_BUFFER as usize])?, r.volume),
            None => Vec::new(),
        };
        // What NNS_SndArcPlayerStartSeq sends: the sequence made ready on a player, the
        // priority of its channels, the channels its player may use, its volume, and go.
        commands.extend([
            [CMD_PREPARE_SEQ, SLOT, seq_at + score, 0, bank_at],
            [
                CMD_PLAYER_PARAM,
                SLOT,
                PLAYER_PRIORITY,
                seq.channel_priority as u32,
                1,
            ],
        ]);
        let channels = match &reverb {
            Some(r) => Some(r.channels),
            None => sdat.player_channels(seq.player as usize),
        };
        match channels {
            Some(0) | None => {}
            Some(mask) => commands.push([CMD_ALLOCATABLE_CHANNEL, SLOT, 0xFFFF, mask as u32, 0]),
        }
        let volume = decibels(seq.volume).max(QUIETEST) as i16;
        commands.push([
            CMD_PLAYER_PARAM,
            SLOT,
            PLAYER_FADER,
            volume as u16 as u32,
            2,
        ]);
        commands.push([CMD_START_PREPARED_SEQ, SLOT, 0, 0, 0]);
        send(n, &commands)?;
        wait_for_answer(n)?;

        let tracks = track_numbers(sseq);
        n.tracks = tracks.len().min(MAX_CHANNELS);
        n.track_numbers = [0; MAX_CHANNELS];
        n.track_numbers[..n.tracks].copy_from_slice(&tracks[..n.tracks]);
        read_voices(n);
        Ok(())
    }

    /// Start stream `index` as the library's stream player does: its channels are taken
    /// from the driver and play a buffer each round and round, the left one to the left and
    /// the right one to the right, or the only one in the middle.
    fn start_stream(&self, n: &mut Nds, sdat: Sdat, index: u16) -> Result<(), Error> {
        let (file, volume, player) = sdat.stream(index as usize).ok_or(Error::Data)?;
        let file = sdat
            .file(file)
            .and_then(StreamFile::new)
            .ok_or(Error::Data)?;
        let channels = sdat.stream_channels(player as usize).unwrap_or([0, 1]);
        let mut stream = Stream {
            index,
            count: file.channels,
            channels,
            buffers: [SONG_DATA, SONG_DATA + STREAM_BUFFER * 2],
            timer: file.timer,
            set_timer: file.timer,
            volume: volume.min(127),
            set_volume: [volume.min(127); 2],
            filled: 0,
            played: 0,
            cursor: 0,
            ended: false,
        };
        fill_stream(&mut n.machine.mem.ram, &mut stream, &file);
        let mask = stream.mask();
        let mut commands = vec![[CMD_LOCK_CHANNEL, mask, 0, 0, 0]];
        for i in 0..stream.count {
            let pan = match (stream.count, i) {
                (1, _) => 64,
                (_, 0) => 0,
                _ => 127,
            };
            commands.push(setup_channel(
                stream.channels[i],
                stream.timer,
                stream.buffers[i],
                STREAM_BUFFER / 2,
                stream.volume,
                pan,
            ));
        }
        commands.push([CMD_START_TIMER, mask, 0, 0, 0]);
        send(n, &commands)?;
        wait_for_answer(n)?;
        n.stream = Some(stream);
        n.tracks = stream.count;
        n.track_numbers = [0; MAX_CHANNELS];
        Ok(())
    }

    /// Run the ARM7 program from power-on until its sound driver answers a command list,
    /// doing what the ARM9's start-up code does meanwhile.
    fn boot(&self, n: &mut Nds, header: &[u8]) -> Result<(), Error> {
        let ram = &mut n.machine.mem.ram;
        ram.load(SHARED_HEADER, &header[..0x170]);
        ram.write16(LOCK_OWNER, LOCK_FREE);
        ram.write32(ARM9_LISTENS, 0xFFFF_FFFF);
        let end = n.machine.now() + BOOT_CYCLES;
        let mut asked = false;
        let mut start_up = StartUp::default();
        while n.machine.now() < end {
            n.machine.run(BOOT_SLICE)?;
            serve(n);
            start_up.step(&mut n.machine.mem.ram);
            let ram = &n.machine.mem.ram;
            if !asked && ram.read32(ARM7_LISTENS) & (1 << TAG_SOUND) != 0 {
                // The driver's first commands: the work it shares, and where its own is.
                asked = true;
                send(
                    n,
                    &[
                        [CMD_SHARED_WORK, SHARED_WORK, 0, 0, 0],
                        [CMD_READ_DRIVER_INFO, DRIVER_INFO, 0, 0, 0],
                    ],
                )?;
            } else if asked && ram.read32(SHARED_WORK) == n.sent {
                let work = ram.read32(DRIVER_INFO + INFO_WORK_POINTER);
                if !Ram::contains(work) {
                    return Err(Error::NoDriver);
                }
                n.work = work;
                return Ok(());
            }
        }
        Err(Error::NoDriver)
    }

    /// Play one of the player's frames at `tempo`/256 of the song's own tempo.
    pub fn run_frame(&self, n: &mut Nds, tempo: u16) -> Result<(), Error> {
        if n.stream.is_some() {
            return run_stream_frame(n, tempo);
        }
        apply_controls(n, tempo)?;
        let total = n.fraction + FRAME_CYCLES_NUM;
        n.fraction = total % FRAME_CYCLES_DEN;
        let end = n.machine.now() + total / FRAME_CYCLES_DEN;
        while n.machine.now() < end {
            let slice = (end - n.machine.now()).min(CYCLES_PER_LINE as u64);
            n.machine.run(slice)?;
            serve(n);
        }
        read_voices(n);
        Ok(())
    }

    /// Find the loop structure of the song started on `n` by following where each track is
    /// in its score. A track has looped once it reaches a place (command address, calls,
    /// loop counters) it was at before; it has ended once it stops. A track that stays at
    /// one place while the others play their loop through takes no part in it: some scores
    /// park a track that way.
    ///
    /// The song is played `speed` times as fast, by the driver's tempo factor, which moves
    /// the tracks through the score that much faster and changes nothing else. The lengths
    /// found are then right to within `speed` frames.
    pub fn analyze(&self, n: &mut Nds, max_frames: u32, speed: u16) -> Result<SongLength, Error> {
        if let Some(stream) = n.stream {
            return stream_length(n, &stream);
        }
        let speed = speed.clamp(1, 16) as u32;
        let mut prev = positions(n);
        let mut seen: Vec<HashMap<TrackKey, u32>> = vec![HashMap::new(); prev.len()];
        let mut state = [TrackLoop::Unused; 16];
        let mut moved = [0; 16];
        // Frames of the song at its own tempo, `speed` of them to one that is run.
        for frame in (0..max_frames).step_by(speed as usize) {
            if frame > 0 {
                self.run_frame(n, TEMPO_OWN * speed as u16)?;
            }
            let keys = positions(n);
            for (i, key) in keys.iter().enumerate() {
                let searching = match state[i] {
                    TrackLoop::Searching => *key != prev[i],
                    // A track starts when the score opens it, which may be later on.
                    TrackLoop::Unused => key.is_some(),
                    _ => false,
                };
                if !searching {
                    continue;
                }
                moved[i] = frame;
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
            let longest = state.iter().fold(0, |longest, s| match s {
                TrackLoop::Loops { period, .. } => longest.max(*period),
                _ => longest,
            });
            let playing = (0..16).any(|i| {
                let parked = longest > 0 && frame - moved[i] > longest.max(PARKED_FRAMES);
                matches!(state[i], TrackLoop::Searching) && !parked
            });
            if frame > 0 && !playing {
                // What is still searching is parked.
                for s in &mut state {
                    if matches!(s, TrackLoop::Searching) {
                        *s = TrackLoop::Unused;
                    }
                }
                break;
            }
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

impl Stream {
    /// Its sound channels, as bits.
    fn mask(&self) -> u32 {
        (0..self.count).fold(0, |mask, i| mask | 1 << self.channels[i])
    }
}

/// Put in a stream's buffers what it plays next, up to just behind where its channels are.
fn fill_stream(ram: &mut Ram, stream: &mut Stream, file: &StreamFile) {
    while stream.filled + STREAM_GUARD < stream.played + STREAM_BUFFER as u64 {
        let at = (stream.filled % STREAM_BUFFER as u64) as u32 * 2;
        let from = file.played(stream.filled);
        for (i, buffer) in stream.buffers.iter().enumerate().take(stream.count) {
            let sample = from.map_or(0, |s| file.sample(i, s));
            ram.write16(buffer + at, sample as u16);
        }
        stream.filled += 1;
    }
}

/// One of the player's frames of a stream. Its channels' timer follows the tempo, which
/// changes its pitch too, and their volumes are the listener's; then the channels play on,
/// and their buffers are filled behind them.
fn run_stream_frame(n: &mut Nds, tempo: u16) -> Result<(), Error> {
    let Some(mut stream) = n.stream else {
        return Ok(());
    };
    let rom = n.rom.clone();
    let file = unpack(&rom)
        .and_then(|p| Sdat::new(p.sdat))
        .and_then(|sdat| sdat.file(sdat.stream(stream.index as usize)?.0))
        .and_then(StreamFile::new)
        .ok_or(Error::Data)?;
    let mut commands = Vec::new();
    if !stream.ended {
        let timer = (stream.timer as u32 * TEMPO_OWN as u32 / tempo.max(1) as u32).clamp(1, 0xFFFF);
        if timer as u16 != stream.set_timer {
            stream.set_timer = timer as u16;
            commands.push([CMD_CHANNEL_TIMER, stream.mask(), timer, 0, 0]);
        }
        for i in 0..stream.count {
            let gain = if n.mute[i] {
                0.0
            } else {
                n.gain[i].clamp(0.0, 1.0)
            };
            let volume = (stream.volume as f32 * gain).round() as u8;
            if volume != stream.set_volume[i] {
                stream.set_volume[i] = volume;
                let channel = 1 << stream.channels[i];
                commands.push([CMD_CHANNEL_VOLUME, channel, volume as u32, 0, 0]);
            }
        }
    }
    if !commands.is_empty() {
        send(n, &commands)?;
    }

    let total = n.fraction + FRAME_CYCLES_NUM;
    n.fraction = total % FRAME_CYCLES_DEN;
    let end = n.machine.now() + total / FRAME_CYCLES_DEN;
    while n.machine.now() < end {
        let slice = (end - n.machine.now()).min(CYCLES_PER_LINE as u64);
        n.machine.run(slice)?;
        serve(n);
    }

    if !stream.ended {
        let cursor = n.machine.mem.sound.position(stream.channels[0] as usize) % STREAM_BUFFER;
        stream.played += ((cursor + STREAM_BUFFER - stream.cursor) % STREAM_BUFFER) as u64;
        stream.cursor = cursor;
        fill_stream(&mut n.machine.mem.ram, &mut stream, &file);
        if file.played(stream.played).is_none() {
            stream.ended = true;
            send(n, &[[CMD_STOP_TIMER, stream.mask(), 0, 0, 0]])?;
        }
    }
    n.stream = Some(stream);
    Ok(())
}

/// How long a stream is, in the player's frames: its samples at its rate.
fn stream_length(n: &Nds, stream: &Stream) -> Result<SongLength, Error> {
    let file = unpack(&n.rom)
        .and_then(|p| Sdat::new(p.sdat))
        .and_then(|sdat| sdat.file(sdat.stream(stream.index as usize)?.0))
        .and_then(StreamFile::new)
        .ok_or(Error::Data)?;
    // A sample is `timer` ticks of the sound clock, two ARM7 cycles each.
    let frames = |samples: u32| {
        let cycles = samples as u128 * stream.timer as u128 * 2;
        let frames = cycles * FRAME_CYCLES_DEN as u128 / FRAME_CYCLES_NUM as u128;
        frames.min(u32::MAX as u128) as u32
    };
    Ok(if file.looped {
        SongLength::Loops {
            intro: frames(file.loop_start),
            period: frames(file.samples - file.loop_start).max(1),
        }
    } else {
        SongLength::Ends {
            at: frames(file.samples),
        }
    })
}

/// What the ARM9's start-up code of the later SDK (as in the DSi's time) does with the
/// ARM7's through main memory, besides the IPCSYNC handshake every SDK has.
#[derive(Default)]
struct StartUp {
    phase: u8,
    count: u8,
    sum: u32,
}

// Each processor's counter that tells the other it runs, and the four bytes the two
// synchronize their locks with: one side's count, the other's echo of it, "enough" from the
// echoing side and the counting side's answer.
const ARM9_RUNS: u32 = 0x027F_FC24;
const ARM7_RUNS: u32 = 0x027F_FC26;
const LOCK_SYNC: u32 = 0x027F_FFF0;
/// The echoing side has enough when the counts it echoed add up to this.
const LOCK_SYNC_ENOUGH: u32 = 0x300;

impl StartUp {
    fn step(&mut self, ram: &mut Ram) {
        // The very first thing either side does is wait for the other's counter to move.
        ram.write16(ARM9_RUNS, ram.read16(ARM9_RUNS).wrapping_add(1));
        // An earlier SDK's ARM7 has no counter, and none of the rest.
        if ram.read16(ARM7_RUNS) == 0 {
            return;
        }
        let [count, echo, enough, answer] = ram.read32(LOCK_SYNC).to_le_bytes();
        match self.phase {
            // The ARM9 counts first, until the ARM7 has enough.
            0 if enough != 0 => {
                ram.write8(LOCK_SYNC + 3, 1);
                self.phase = 1;
            }
            0 if count == echo => {
                self.count = self.count.wrapping_add(1);
                ram.write8(LOCK_SYNC, 0x80 | (self.count & 15));
            }
            // Then the ARM7 counts, which it starts by taking its "enough" back.
            1 if enough == 0 => self.phase = 2,
            2 => {
                if count != echo {
                    ram.write8(LOCK_SYNC + 1, count);
                    self.sum += count as u32;
                }
                if self.sum >= LOCK_SYNC_ENOUGH {
                    ram.write8(LOCK_SYNC + 3, 0);
                    ram.write8(LOCK_SYNC + 2, 1);
                    self.phase = 3;
                }
            }
            3 if answer != 0 => self.phase = 4,
            _ => {}
        }
    }
}

/// The ARM9's part while the ARM7 runs: it takes what the ARM7 sends, shows the ARM7 its
/// own IPCSYNC bits back as the start-up handshake asks, and once the ARM7's cartridge code
/// listens, gives it the buffer it waits for.
fn serve(n: &mut Nds) {
    let m = &mut n.machine;
    while m.ipc_receive().is_some() {}
    m.take_ipc_irq();
    m.set_ipc_sync(m.ipc_sync(), false);
    if !n.cartridge && m.mem.ram.read32(ARM7_LISTENS) & (1 << TAG_CARTRIDGE) != 0 {
        let buffer = (CARTRIDGE_WORK - 0x0200_0000) >> 5;
        n.cartridge = m.ipc_send(TAG_CARTRIDGE | (1 | buffer << 6) << DATA_SHIFT);
    }
}

/// Give the driver a list of commands, each an id and four arguments: the list goes into
/// main memory and its address through the FIFO, with a second word that has the driver
/// work through it at once.
fn send(n: &mut Nds, commands: &[[u32; 5]]) -> Result<(), Error> {
    let size = commands.len() as u32 * COMMAND_SIZE;
    if n.commands < COMMANDS || n.commands + size > COMMANDS_END {
        n.commands = COMMANDS;
    }
    let at = n.commands;
    n.commands += size;
    let ram = &mut n.machine.mem.ram;
    for (i, command) in commands.iter().enumerate() {
        let a = at + i as u32 * COMMAND_SIZE;
        let last = i + 1 == commands.len();
        ram.write32(a, if last { 0 } else { a + COMMAND_SIZE });
        for (j, &word) in command.iter().enumerate() {
            ram.write32(a + 4 + j as u32 * 4, word);
        }
    }
    n.sent = n.sent.wrapping_add(1);
    let m = &mut n.machine;
    if m.ipc_send(TAG_SOUND | at << DATA_SHIFT) && m.ipc_send(TAG_SOUND) {
        Ok(())
    } else {
        Err(Error::NoDriver)
    }
}

/// Run until the driver has worked through every list sent: it counts them in the work it
/// shares.
fn wait_for_answer(n: &mut Nds) -> Result<(), Error> {
    let end = n.machine.now() + ANSWER_CYCLES;
    while n.machine.mem.ram.read32(SHARED_WORK) != n.sent {
        if n.machine.now() >= end {
            return Err(Error::NoDriver);
        }
        n.machine.run(CYCLES_PER_LINE as u64)?;
        serve(n);
    }
    Ok(())
}

/// Where the song's player is, and track `number` of its score if the player has it.
fn track(n: &Nds, number: u8) -> Option<u32> {
    let ram = &n.machine.mem.ram;
    let player = n.work + WORK_PLAYERS;
    if ram.read8(player) & PLAYER_ACTIVE == 0 {
        return None;
    }
    let index = ram.read8(player + PLAYER_TRACKS + number as u32);
    let t = n.work + WORK_TRACKS + index as u32 * TRACK_SIZE;
    (index < MAX_TRACKS && ram.read8(t) & TRACK_ACTIVE != 0).then_some(t)
}

/// Set the song's player to the tempo and its tracks to the listener's volumes, with the
/// commands the SDK's library sends for them. Nothing is sent while they already match.
fn apply_controls(n: &mut Nds, tempo: u16) -> Result<(), Error> {
    let mut commands = Vec::new();
    let player = n.work + WORK_PLAYERS;
    let ram = &n.machine.mem.ram;
    if ram.read8(player) & PLAYER_ACTIVE != 0 && ram.read16(player + PLAYER_TEMPO_RATIO) != tempo {
        commands.push([CMD_PLAYER_PARAM, SLOT, PLAYER_TEMPO_RATIO, tempo as u32, 2]);
    }
    for i in 0..n.tracks {
        let number = n.track_numbers[i];
        let Some(t) = track(n, number) else { continue };
        let want = if n.mute[i] || n.gain[i] <= 0.0 {
            SILENT
        } else {
            ((200.0 * n.gain[i].log10()).round() as i32).clamp(QUIETEST, 0) as i16
        };
        if n.machine.mem.ram.read16(t + TRACK_FADER) != want as u16 {
            commands.push([
                CMD_TRACK_PARAM,
                SLOT | 2 << 24,
                1 << number,
                TRACK_FADER,
                want as u16 as u32,
            ]);
        }
    }
    if commands.is_empty() {
        Ok(())
    } else {
        send(n, &commands)
    }
}

/// What each track plays now: the key of its newest note that is not dying away, how loud
/// that is by its velocity and the track's volume (not the listener's), and a new key-on
/// where it plays another key or on another channel, or after a silence.
fn read_voices(n: &mut Nds) {
    for i in 0..n.tracks {
        let mut found = None;
        let mut loudness = 0;
        if let Some(t) = track(n, n.track_numbers[i]) {
            let ram = &n.machine.mem.ram;
            let mut channel = ram.read32(t + TRACK_CHANNELS);
            for _ in 0..16 {
                if !Ram::contains(channel) {
                    break;
                }
                if ram.read8(channel + CHANNEL_FLAGS) & 1 != 0
                    && ram.read8(channel + CHANNEL_ENVELOPE) != ENVELOPE_RELEASE
                {
                    found = Some((channel, ram.read8(channel + CHANNEL_KEY).min(127)));
                    loudness = ram.read8(channel + CHANNEL_VELOCITY).min(127) as u32
                        * ram.read8(t + TRACK_VOLUME).min(127) as u32
                        * ram.read8(t + TRACK_EXPRESSION).min(127) as u32;
                    break;
                }
                channel = ram.read32(channel + CHANNEL_NEXT);
            }
        }
        let (last_note, last_channel, last_on) = n.last[i];
        let v = &mut n.voices[i];
        match found {
            Some((channel, note)) => {
                if !last_on || last_channel != channel || last_note != note {
                    v.triggers = v.triggers.wrapping_add(1);
                }
                v.note = note;
                v.volume = (loudness * 15 / (127 * 127 * 127)).clamp(1, 15) as u8;
                n.last[i] = (note, channel, true);
            }
            None => {
                v.volume = 0;
                n.last[i].2 = false;
            }
        }
    }
}

/// Where each of the sixteen tracks a score can have is in it, or `None` for a track that
/// does not play.
fn positions(n: &Nds) -> Vec<Option<TrackKey>> {
    (0..16)
        .map(|number| {
            let t = track(n, number)?;
            let ram = &n.machine.mem.ram;
            let depth = ram.read8(t + TRACK_CALL_DEPTH).min(3);
            let mut key = TrackKey {
                cursor: ram.read32(t + TRACK_CURSOR),
                depth,
                ..TrackKey::default()
            };
            for j in 0..depth as usize {
                key.stack[j] = ram.read32(t + TRACK_CALL_STACK + j as u32 * 4);
                key.loops[j] = ram.read8(t + TRACK_LOOP_COUNTS + j as u32);
            }
            Some(key)
        })
        .collect()
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
struct TrackKey {
    cursor: u32,
    stack: [u32; 3],
    loops: [u8; 3],
    depth: u8,
}

#[derive(Clone, Copy)]
enum TrackLoop {
    Searching,
    Unused,
    Loops { intro: u32, period: u32 },
    Ended { at: u32 },
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_library_volume_table() {
        assert_eq!(decibels(127), 0);
        assert_eq!(decibels(64), -60);
        assert_eq!(decibels(1), -421);
        assert_eq!(decibels(0), -32768);
    }

    #[test]
    fn a_score_names_its_tracks() {
        let mut sseq = vec![0; 0x1C];
        sseq[0x18] = 0x1C;
        sseq.extend_from_slice(&[0xFE, 0x23, 0x00]);
        assert_eq!(track_numbers(&sseq), [0, 1, 5]);
        sseq[0x1C] = 0x81;
        assert_eq!(track_numbers(&sseq), [0]);
    }

    #[test]
    fn broken_packs_are_not_games() {
        assert_eq!(Nitro::find(b"NDSMUSIC"), None);
        let mut rom = MAGIC.to_vec();
        rom.extend_from_slice(&[0xFF; 8]);
        rom.resize(PACK_HEADER + 64, 0);
        assert_eq!(Nitro::find(&rom), None);
        assert_eq!(title(&rom), None);
    }
}
