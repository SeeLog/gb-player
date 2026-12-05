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
