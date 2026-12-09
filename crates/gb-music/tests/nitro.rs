//! Plays a song of a real DS game. Set NDS_ROM to the path of a ROM with the SDK's sound
//! driver (any Pokémon Diamond, Pearl, Platinum, HeartGold, SoulSilver, Black or White);
//! without it the tests do nothing.

use gb_music::nitro::STREAM_ID;
use gb_music::{analyze, Console, PlayState, Player, SongLength};

fn player() -> Option<Player> {
    let Ok(path) = std::env::var("NDS_ROM") else {
        eprintln!("NDS_ROM is not set; skipped");
        return None;
    };
    let rom = gb_music::read_rom(path.as_ref()).unwrap();
    Some(Player::new(rom, 48_000).expect("no sound archive"))
}

/// The first song with a few tracks: games start their lists with dummies.
fn song(p: &Player) -> usize {
    let (rom, driver) = (p.rom().unwrap(), p.driver().unwrap());
    (0..driver.songs.len())
        .find(|&i| {
            let mut console = driver.console(&rom, 48_000).unwrap();
            driver.play(&mut console, &driver.songs[i]).is_ok() && console.channels().count() >= 4
        })
        .expect("no song with four tracks")
}

#[test]
fn a_song_of_a_real_game_makes_sound() {
    let Some(mut p) = player() else { return };
    assert!(p.songs().len() > 50, "{} songs", p.songs().len());
    let index = song(&p);
    p.play(index);
    let mut out = vec![0.0; 48_000 * 2 * 5];
    p.render(&mut out);
    assert_eq!(p.state(), PlayState::Playing);
    let rms = (out.iter().map(|s| s * s).sum::<f32>() / out.len() as f32).sqrt();
    assert!(rms > 0.005, "rms {rms}");
}

#[test]
fn a_song_of_a_real_game_loops() {
    let Some(p) = player() else { return };
    let (rom, driver) = (p.rom().unwrap(), p.driver().unwrap());
    // The list may start with songs that end: an opening, a fanfare.
    let lengths: Vec<SongLength> = driver
        .songs
        .iter()
        .skip(song(&p))
        .take(12)
        .map(|s| analyze(&rom, driver, s, 36_000).unwrap())
        .collect();
    assert!(
        lengths
            .iter()
            .any(|l| matches!(l, SongLength::Loops { period, .. } if *period > 600)),
        "{lengths:?}"
    );
}

/// The frame at which the tracks have keyed on `count` times at `tempo`, within 30 seconds.
fn frame_of_key_on(p: &mut Player, index: usize, tempo: u32, count: u32) -> Option<usize> {
    p.set_tempo(tempo);
    p.notes_ahead = false;
    p.play(index);
    let samples = 48_000.0 / 59.7275;
    let mut out = vec![0.0; (60.0 * samples) as usize * 2];
    let (mut ons, mut frame) = (0, 0);
    let mut last: Option<Vec<gb_music::Voice>> = None;
    for _ in 0..30 {
        p.render(&mut out);
        for voices in p.take_notes() {
            if let Some(last) = &last {
                for (a, b) in last.iter().zip(&voices) {
                    ons += b.triggers.wrapping_sub(a.triggers) as u32;
                }
            }
            if ons >= count {
                return Some(frame);
            }
            frame += 1;
            last = Some(voices);
        }
    }
    None
}

#[test]
fn the_tracks_play_notes_and_the_tempo_speeds_them_up() {
    let Some(mut p) = player() else { return };
    let index = song(&p);
    let normal = frame_of_key_on(&mut p, index, 100, 40).expect("fewer than 40 key-ons");
    let fast = frame_of_key_on(&mut p, index, 200, 40).expect("fewer than 40 key-ons");
    let ratio = normal as f64 / fast.max(1) as f64;
    assert!(
        (1.7..2.3).contains(&ratio),
        "the 40th key-on at frame {normal} at 100%, {fast} at 200%"
    );
}

#[test]
fn a_muted_track_is_silent() {
    let Some(mut p) = player() else { return };
    let index = song(&p);
    p.play(index);
    let tracks = p.channels().map_or(0, |c| c.count());
    for t in 0..tracks {
        p.set_muted(t, true);
    }
    // The tracks the score opens on its first tick are muted from the next frame on.
    let mut out = vec![0.0; 48_000 * 2];
    p.render(&mut out);
    p.render(&mut out);
    let rms = (out.iter().map(|s| s * s).sum::<f32>() / out.len() as f32).sqrt();
    assert!(rms < 0.001, "rms {rms}");
}

/// Black 2 and White 2 have their title music as a stream.
#[test]
fn a_stream_of_a_real_game_plays_to_its_end() {
    let Some(mut p) = player() else { return };
    let (rom, driver) = (p.rom().unwrap(), p.driver().unwrap().clone());
    let Some(index) = driver.songs.iter().position(|s| s.id >= STREAM_ID) else {
        eprintln!("the game has no stream; skipped");
        return;
    };
    let length = analyze(&rom, &driver, &driver.songs[index], 36_000).unwrap();
    assert!(
        matches!(length, SongLength::Ends { at } if at > 600),
        "{length:?}"
    );
    p.play(index);
    let mut out = vec![0.0; 48_000 * 2 * 3];
    p.render(&mut out);
    assert_eq!(p.state(), PlayState::Playing);
    let rms = (out.iter().map(|s| s * s).sum::<f32>() / out.len() as f32).sqrt();
    assert!(rms > 0.005, "rms {rms}");
}

/// Diamond, Pearl and Platinum put a reverb on their title screen's music (sequence 1173)
/// with the capture units, and on no town's.
#[test]
fn the_title_screen_of_the_fourth_generation_has_its_reverb() {
    let Some(p) = player() else { return };
    if !matches!(p.title(), Some("POKEMON D" | "POKEMON P" | "POKEMON PL")) {
        eprintln!("not Diamond, Pearl or Platinum; skipped");
        return;
    }
    let (rom, driver) = (p.rom().unwrap(), p.driver().unwrap());
    let capturing = |id: u16| {
        let song = driver.songs.iter().find(|s| s.id == id).unwrap();
        let mut console = driver.console(&rom, 48_000).unwrap();
        driver.play(&mut console, song).unwrap();
        let Console::Nds(n) = console else {
            panic!("not a DS")
        };
        let sound = &n.machine.mem.sound;
        sound.read8(0x508) & sound.read8(0x509) & 0x80 != 0
    };
    assert!(capturing(1173));
    assert!(!capturing(1004));
}
