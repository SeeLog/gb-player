//! Play a song of a DS game through [`Player`] into a WAV file.
//!
//! `cargo run --release -p gb-music --example nitro_wav -- ROM` lists the songs;
//! `... -- ROM loops [SONG]` also finds their loops; `... -- ROM SONG SECONDS OUT.wav [TEMPO% [TRACK]]`
//! renders song number SONG, or only one of its tracks.

use std::io::Write;
use std::time::Instant;

use gb_music::{analyze, songdb::Names, Player, ANALYSIS_FRAMES};

const RATE: u32 = 48_000;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let started = Instant::now();
    let rom = gb_music::read_rom(args[0].as_ref())?;
    let mut player = Player::new(rom, RATE)?;
    let driver = player.driver().ok_or("not a game")?.clone();
    if !driver.is_nds() {
        return Err("not a DS game".into());
    }
    println!(
        "{}: {} songs, loaded in {:.2}s",
        player.title().unwrap_or_default(),
        driver.songs.len(),
        started.elapsed().as_secs_f64()
    );
    if args.len() < 4 {
        let rom = player.rom().unwrap();
        let (names, _) = Names::new(&driver, "en");
        let loops = args.get(1).is_some_and(|a| a == "loops");
        let started = Instant::now();
        let only: Option<u16> = args.get(2).and_then(|a| a.parse().ok());
        for song in driver
            .songs
            .iter()
            .filter(|s| only.is_none_or(|id| s.id == id))
        {
            if loops {
                let length = analyze(&rom, &driver, song, ANALYSIS_FRAMES);
                println!("{:4} {} {length:?}", song.id, names.song(song.index));
            } else {
                println!("{:4} {}", song.id, names.song(song.index));
            }
        }
        if loops {
            println!("analysed in {:.1}s", started.elapsed().as_secs_f64());
        }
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
    if let Some(solo) = args.get(5) {
        let solo: usize = solo.parse()?;
        for t in (0..player.channels().map_or(0, |c| c.count())).filter(|&t| t != solo) {
            player.set_muted(t, true);
        }
    }
    let mut samples = vec![0.0; (secs * RATE as f64) as usize * 2];
    let started = Instant::now();
    player.render(&mut samples);
    let rms = (samples.iter().map(|s| s * s).sum::<f32>() / samples.len() as f32).sqrt();
    let peak = samples.iter().fold(0f32, |a, s| a.max(s.abs()));
    println!(
        "{:.1}s rendered at {:.0}x real time, {:?}, {:?} tracks, rms {rms:.4} peak {peak:.3}",
        secs,
        secs / started.elapsed().as_secs_f64(),
        player.state(),
        player.channels().map_or(0, |c| c.count()),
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
