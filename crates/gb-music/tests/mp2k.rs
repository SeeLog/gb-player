//! Plays a song of a real GBA game. Set GBA_ROM to the path of a ROM that uses MP2K
//! (any Pokémon Ruby, Sapphire, Emerald, FireRed or LeafGreen); without it the tests do
//! nothing.

use gb_music::{analyze, PlayState, Player, SongLength};

fn player() -> Option<Player> {
    let Ok(path) = std::env::var("GBA_ROM") else {
        eprintln!("GBA_ROM is not set; skipped");
        return None;
    };
    let rom = gb_music::read_rom(path.as_ref()).unwrap();
    Some(Player::new(rom, 48_000).expect("no MP2K engine"))
}

#[test]
fn a_song_of_a_real_game_makes_sound() {
    let Some(mut p) = player() else { return };
    assert!(p.songs().len() > 50, "{} songs", p.songs().len());
    p.play(0);
    let mut out = vec![0.0; 48_000 * 2 * 5];
    p.render(&mut out);
    assert_eq!(p.state(), PlayState::Playing);
    let rms = (out.iter().map(|s| s * s).sum::<f32>() / out.len() as f32).sqrt();
    assert!(rms > 0.02, "rms {rms}");
}

#[test]
fn a_song_of_a_real_game_loops() {
    let Some(p) = player() else { return };
    let (rom, driver) = (p.rom().unwrap(), p.driver().unwrap());
    let length = analyze(&rom, driver, &driver.songs[0], 36_000).unwrap();
    assert!(
        matches!(length, SongLength::Loops { period, .. } if period > 600),
        "{length:?}"
    );
}

/// Key-ons of every track over `frames` frames at `tempo`.
fn key_ons(p: &mut Player, tempo: u32, frames: usize) -> u32 {
    p.set_tempo(tempo);
    p.notes_ahead = false;
    p.play(0);
    let samples = 48_000.0 / 59.7275;
    let mut out = vec![0.0; (frames as f64 * samples) as usize * 2];
    p.render(&mut out);
    let notes = p.take_notes();
    let mut ons = 0;
    for pair in notes.windows(2) {
        for (a, b) in pair[0].iter().zip(&pair[1]) {
            if b.triggers != a.triggers {
                ons += 1;
            }
        }
    }
    ons
}

#[test]
fn the_tracks_play_notes_and_the_tempo_speeds_them_up() {
    let Some(mut p) = player() else { return };
    p.play(0);
    let tracks = p.channels().unwrap().count();
    assert!((4..=16).contains(&tracks), "{tracks} tracks");
    let normal = key_ons(&mut p, 100, 240);
    let fast = key_ons(&mut p, 200, 240);
    assert!(normal > 20, "{normal} key-ons");
    let ratio = fast as f64 / normal as f64;
    assert!(
        (1.6..2.4).contains(&ratio),
        "{normal} at 100%, {fast} at 200%"
    );
}

#[test]
fn a_muted_track_falls_silent() {
    let Some(mut p) = player() else { return };
    let loudness = |p: &mut Player| {
        p.play(0);
        let mut out = vec![0.0; 48_000 * 2 * 4];
        p.render(&mut out);
        (out.iter().map(|s| s * s).sum::<f32>() / out.len() as f32).sqrt()
    };
    let all = loudness(&mut p);
    p.play(0);
    for t in 0..p.channels().unwrap().count() {
        p.set_muted(t, true);
    }
    let none = loudness(&mut p);
    assert!(none < all * 0.05, "{none} muted, {all} not");
}
