//! Plays the music of Game Boy, GBA and DS games by running their own sound engine on an
//! emulated machine, GBS-style: the game's "play song" routine is called once, then its
//! per-frame update routine is called 59.7 times per second while the sound chip renders
//! the result.

pub mod analysis;
pub mod config;
pub mod console;
pub mod driver;
pub mod effects;
pub mod gbs;
pub mod length;
pub mod mp2k;
pub mod nitro;
pub mod pattern;
pub mod playback;
pub mod player;
pub mod probe;
pub mod songdb;
pub mod track;

pub use analysis::{analyze, ANALYSIS_FRAMES};
pub use console::{CallError, Channels, Console, Voice, MAX_CHANNELS};
pub use driver::{Driver, Engine, Song};
pub use effects::Profile;
pub use gb_core::midi_note;
pub use length::{frames_to_secs, SongLength, FRAME_RATE};
pub use player::{Failure, LoadError, PlayState, Player, Seek, DEFAULT_FADE_SECS, TEMPO_RANGE};
pub use track::{is_audio, Track};

/// Read a ROM file (Game Boy, GBS, GBA or DS) without reading more than the largest GBA
/// ROM; a bigger file comes back one byte longer than that, too big for any console. Of a DS
/// ROM, which is larger still, only what its music needs is read ([`nitro::pack`]).
pub fn read_rom(path: &std::path::Path) -> std::io::Result<Vec<u8>> {
    use std::io::Read;
    let mut file = std::fs::File::open(path)?;
    let mut rom = Vec::new();
    (&mut file).take(0x200).read_to_end(&mut rom)?;
    if nitro::is_nds_header(&rom) {
        return nitro::pack(&mut file, &rom);
    }
    let rest = gba_core::MAX_ROM_SIZE as u64 + 1 - rom.len() as u64;
    file.take(rest).read_to_end(&mut rom)?;
    Ok(rom)
}
