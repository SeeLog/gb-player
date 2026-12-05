//! Play a song of a GBA game through [`Player`] into a WAV file.
//!
//! `cargo run --release -p gb-music --example mp2k_wav -- ROM` lists the songs and their
//! loops; `... -- ROM SONG SECONDS OUT.wav [TEMPO%]` renders song number SONG.

use std::io::Write;
use std::time::Instant;

use gb_music::{analyze, Engine, Player, ANALYSIS_FRAMES};

const RATE: u32 = 48_000;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let rom = gb_music::read_rom(args[0].as_ref())?;
    let mut player = Player::new(rom, RATE)?;
    let driver = player.driver().ok_or("not a game")?.clone();
    let Engine::Mp2k(e) = driver.engine else {
        return Err("not an MP2K game".into());
    };
    println!(
        "{} {}: init {:08X} main {:08X} vsync {:08X} start {:08X} songs {:08X} players {:08X}",
        player.title().unwrap_or_default(),
        gba_core::game_code(&player.rom().unwrap()).unwrap_or_default(),
        e.init,
        e.main,
        e.vsync,
        e.song_num_start,
        e.song_table,
        e.player_table,
    );
    if args.len() < 4 {
        let rom = player.rom().unwrap();
        let started = Instant::now();
        for song in &driver.songs {
            let length = analyze(&rom, &driver, song, ANALYSIS_FRAMES);
            println!("{:4} {length:?}", song.id);
        }
        println!("analysed in {:.1}s", started.elapsed().as_secs_f64());
        return Ok(());
    }
    let id: u16 = args[1].parse()?;
    let index = driver
        .songs
        .iter()
        .position(|s| s.id == id)
        .ok_or("no such song")?;
    let secs: f64 = args[2].parse()?;
    if let Some(t) = args.get(4) {
        player.set_tempo(t.parse()?);
    }
    player.play(index);
    let mut samples = vec![0.0; (secs * RATE as f64) as usize * 2];
    let started = Instant::now();
    player.render(&mut samples);
    println!(
        "{:.1}s rendered at {:.0}x real time, {:?}",
        secs,
        secs / started.elapsed().as_secs_f64(),
        player.state()
    );
    let mut f = std::io::BufWriter::new(std::fs::File::create(&args[3])?);
    let data = samples.len() as u32 * 2;
    f.write_all(b"RIFF")?;
    f.write_all(&(36 + data).to_le_bytes())?;
    f.write_all(b"WAVEfmt ")?;
    for v in [16u32, 1 | 2 << 16, RATE, RATE * 4, 4 | 16 << 16] {
        f.write_all(&v.to_le_bytes())?;
    }
    f.write_all(b"data")?;
    f.write_all(&data.to_le_bytes())?;
    for s in samples {
        f.write_all(&((s.clamp(-1.0, 1.0) * 32767.0) as i16).to_le_bytes())?;
    }
    Ok(())
}
