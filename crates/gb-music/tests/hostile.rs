//! Property tests with hostile input: random ROM bytes, random song database entries,
//! random GBS files and DS ROMs with a random sound archive must never make the player
//! panic or run without end. Each case runs
//! the emulated machine for a bounded number of frames; the cycle budgets keep every frame
//! short however the code behaves.

use gb_music::{analyze, songdb, Driver, Player};
use proptest::prelude::*;

/// Code shapes the detectors look for, with `??` as wildcards. Planting them into random
/// bytes (also right at the end of a bank) drives the detectors past their first checks.
const PATTERNS: &[&str] = &[
    "47 EA ?? ?? AF EA ?? ?? 79 EA ?? ?? EA ?? ?? 78",
    "FE ?? 20 05 CD ?? ?? 18 ?? FE ?? 20",
    "3E ?? CD ?? ?? CD ?? ?? 3E ?? CD ?? ?? CD ?? ??",
    "6F 5F 26 00 54 29 19 11 ?? ?? 19",
    "E5 D5 C5 F5 F0 ?? F5 3E ?? E0 ?? EA 00 20 7B A7 28 05 CD ?? ?? 18 03 CD ?? ??",
    "E5 D5 C5 F5 F0 ?? F5 3E ?? E0 ?? EA 00 20 CD ?? ?? F1 E0 ?? EA 00 20 F1 C1 D1 E1 C9",
    "CD ?? ?? 21 ?? ?? 73 23 72 21 ?? ??",
];

fn plant(rom: &mut [u8], pattern: &str, pos: usize, fill: u8) {
    for (i, t) in pattern.split_whitespace().enumerate() {
        if let Some(b) = rom.get_mut(pos + i) {
            *b = u8::from_str_radix(t, 16).unwrap_or(fill.wrapping_add(i as u8));
        }
    }
}

/// Random bytes with a cartridge header the emulator accepts, and detector patterns planted
/// at random places.
fn rom() -> impl Strategy<Value = Vec<u8>> {
    (
        2usize..=4,
        prop::collection::vec(any::<u8>(), 0x200),
        prop::sample::select(vec![0x00u8, 0x01, 0x03, 0x05, 0x13, 0x19]),
        prop::collection::vec((0..PATTERNS.len(), 0usize..0x10000, any::<u8>()), 0..12),
    )
        .prop_map(|(banks, seed, cart_type, planted)| {
            let mut rom: Vec<u8> = seed.iter().copied().cycle().take(banks * 0x4000).collect();
            for (i, b) in rom.iter_mut().enumerate() {
                *b ^= (i / 0x200) as u8;
            }
            rom[0x134..0x13B].copy_from_slice(b"HOSTILE");
            rom[0x143] = 0;
            rom[0x147] = cart_type;
            for (p, pos, fill) in planted {
                let pos = pos % rom.len();
                plant(&mut rom, PATTERNS[p], pos, fill);
                // Also right against the end of the bank it landed in.
                let end = (pos / 0x4000 + 1) * 0x4000;
                plant(
                    &mut rom,
                    PATTERNS[p],
                    end.saturating_sub(1 + fill as usize % 8),
                    fill,
                );
            }
            rom
        })
}

fn value() -> impl Strategy<Value = String> {
    prop_oneof![
        any::<u16>().prop_map(|v| v.to_string()),
        (0u16..0x100).prop_map(|v| v.to_string()),
        Just("\"song\"".to_string()),
        Just("\"song_bank\"".to_string()),
        any::<u16>().prop_map(|a| format!("{{ ram = {a} }}")),
        Just("\"bogus\"".to_string()),
    ]
}

fn addr() -> impl Strategy<Value = u16> {
    prop_oneof![any::<u16>(), 0u16..0x8000, 0xFE90u16..0xFF10]
}

fn step() -> impl Strategy<Value = String> {
    let reg = prop::sample::select(vec!["a", "b", "c", "d", "e", "h", "l", "bc", "de", "hl"]);
    prop_oneof![
        (addr(), value()).prop_map(|(a, v)| format!("{{ write = {a}, value = {v} }}")),
        value().prop_map(|v| format!("{{ bank = {v} }}")),
        (addr(), prop::collection::vec((reg, value()), 0..3)).prop_map(|(a, regs)| {
            let regs: String = regs.iter().map(|(r, v)| format!(", {r} = {v}")).collect();
            format!("{{ call = {a}{regs} }}")
        }),
        (
            addr(),
            prop::collection::vec((any::<u8>(), addr()), 0..4),
            addr()
        )
            .prop_map(|(ram, cases, default)| {
                let cases: Vec<String> = cases.iter().map(|(v, a)| format!("[{v}, {a}]")).collect();
                format!(
                    "{{ call_by = {ram}, cases = [{}], default = {default} }}",
                    cases.join(", ")
                )
            }),
        (0u16..3).prop_map(|n| format!("{{ frames = {n} }}")),
        (addr(), addr()).prop_map(|(a, b)| format!("{{ write = {a}, call = {b} }}")),
    ]
}

fn steps(max: usize) -> impl Strategy<Value = String> {
    prop::collection::vec(step(), 0..max).prop_map(|s| format!("[{}]", s.join(", ")))
}

/// A song database entry for the "HOSTILE" ROMs, mostly well-formed but with random
/// addresses and values.
fn game() -> impl Strategy<Value = String> {
    (
        prop_oneof![
            Just("\"vblank\"".to_string()),
            (any::<u8>(), any::<u8>())
                .prop_map(|(tac, tma)| format!("{{ timer = {{ tac = {tac}, tma = {tma} }} }}")),
        ],
        steps(4),
        steps(4),
        steps(3),
        (0u16..4, 0u16..8),
        prop::option::of((addr(), any::<u16>(), any::<u8>())),
    )
        .prop_map(|(rate, setup, start, update, (first, len), probe)| {
            let mut text = format!(
                "[[game]]\nid = \"hostile\"\ntitles = [\"HOSTILE\"]\n\
                 song_range = {{ first = {first}, last = {} }}\n\
                 [game.playback]\nrate = {rate}\nsetup = {setup}\nstart = {start}\nupdate = {update}\n",
                first + len
            );
            if let Some((at, step, mask)) = probe {
                let f = format!("{{ at = {at}, step = {step}, mask = {mask} }}");
                let w = format!("{{ at = {at}, step = {step}, size = 2 }}");
                text += &format!(
                    "[game.probe]\nactive = {f}\naddress = {w}\nreturn = {w}\nloop = {f}\n\
                     flags = {f}\ntimer = {f}\ncheck = {{ song_id = {w}, all = true }}\n"
                );
            }
            text
        })
}

/// An ARM7 program that answers command lists as the SDK's sound driver does, and no more:
/// it says it listens to the sound tag, gives `work` as the place of its work, and counts
/// in the shared work each word of the FIFO that tells it to go through its lists.
fn arm7_stub(work: u32) -> Vec<u8> {
    let code: [u32; 25] = [
        0xE59F_0048, // ldr   r0, =0x04000180
        0xE3A0_1902, // mov   r1, #0x8000
        0xE1C0_10B4, // strh  r1, [r0, #4]      ; the FIFO on
        0xE59F_2040, // ldr   r2, =0x027FFF8C
        0xE3A0_3080, // mov   r3, #0x80
        0xE582_3000, // str   r3, [r2]          ; listens to tag 7
        0xE3A0_4402, // mov   r4, #0x02000000   ; the shared work
        0xE59F_5034, // ldr   r5, =0x020021C0
        0xE59F_6034, // ldr   r6, =work
        0xE585_6000, // str   r6, [r5]
        0xE1D0_10B4, // ldrh  r1, [r0, #4]      ; loop:
        0xE311_0C01, // tst   r1, #0x100
        0x1AFF_FFFC, // bne   loop              ; nothing received
        0xE59F_7024, // ldr   r7, =0x04100000
        0xE597_7000, // ldr   r7, [r7]
        0xE357_0007, // cmp   r7, #7
        0x0594_1000, // ldreq r1, [r4]
        0x0281_1001, // addeq r1, r1, #1
        0x0584_1000, // streq r1, [r4]
        0xEAFF_FFF5, // b     loop
        0x0400_0180,
        0x027F_FF8C,
        0x0200_21C0,
        work,
        0x0410_0000,
    ];
    code.iter().flat_map(|w| w.to_le_bytes()).collect()
}

/// A sound archive with one entry of each kind (sequence, bank, wave archive, player,
/// stream), whose files are `files`, and with `damage` written over it: (where, what) pairs.
fn sdat(files: &[Vec<u8>], info: &[u8], damage: &[(usize, u8)]) -> Vec<u8> {
    let w = |v: u32| v.to_le_bytes();
    // INFO: eight tables, each with its one entry, taken from `info` 12 bytes at a time.
    let mut block = b"INFO".to_vec();
    block.extend(w(0));
    let tables = 8 + 8 * 4;
    for kind in 0..8u32 {
        block.extend(w(tables + kind * 20));
    }
    for kind in 0..8usize {
        block.extend(w(1));
        block.extend(w(tables + kind as u32 * 20 + 8));
        block.extend(&info[kind * 12..kind * 12 + 12]);
    }
    let mut fat = b"FAT ".to_vec();
    fat.extend(w(0));
    fat.extend(w(files.len() as u32));
    let mut at = 0x40 + block.len() + 12 + files.len() * 16;
    for f in files {
        fat.extend(w(at as u32));
        fat.extend(w(f.len() as u32));
        fat.extend([0; 8]);
        at += f.len();
    }
    let mut out = b"SDAT".to_vec();
    out.resize(0x10, 0);
    for (o, n) in [(0, 0), (0x40, block.len()), (0x40 + block.len(), fat.len())] {
        out.extend(w(o as u32));
        out.extend(w(n as u32));
    }
    out.resize(0x40, 0);
    out.extend(block);
    out.extend(fat);
    for f in files {
        out.extend(f);
    }
    for &(pos, v) in damage {
        let len = out.len();
        out[4 + pos % (len - 4)] = v;
    }
    out
}

/// A stream file with `head` as the twelve words that describe its data, which follows.
fn strm(head: [u32; 12], data: &[u8]) -> Vec<u8> {
    let mut out = b"STRM".to_vec();
    out.resize(0x10, 0);
    out.extend(b"HEAD");
    out.extend(0x50u32.to_le_bytes());
    for word in head {
        out.extend(word.to_le_bytes());
    }
    out.resize(0x60, 0);
    out.extend(b"DATA");
    out.extend((data.len() as u32 + 8).to_le_bytes());
    out.extend(data);
    out
}

/// A DS ROM with `arm7` as its ARM7 program and `sdat` as its only file.
fn nds_rom(arm7: &[u8], sdat: &[u8]) -> Vec<u8> {
    let mut rom = vec![0; 0x200];
    rom[..7].copy_from_slice(b"HOSTILE");
    rom[0x15C..0x15E].copy_from_slice(&[0x56, 0xCF]);
    let fat = 0x200 + arm7.len();
    let file = fat + 8;
    for (o, v) in [
        (0x30, 0x200),
        (0x34, 0x0238_0000),
        (0x38, 0x0238_0000),
        (0x3C, arm7.len()),
        (0x48, fat),
        (0x4C, 8),
    ] {
        rom[o..o + 4].copy_from_slice(&(v as u32).to_le_bytes());
    }
    rom.extend(arm7);
    rom.extend((file as u32).to_le_bytes());
    rom.extend(((file + sdat.len()) as u32).to_le_bytes());
    rom.extend(sdat);
    rom
}

/// Play the first songs a little and analyse them briefly.
fn exercise(rom: Vec<u8>, driver: Driver) {
    let Ok(mut player) = Player::with_driver(rom.clone(), 8_000, driver.clone()) else {
        return;
    };
    let mut buf = vec![0.0f32; 1600];
    for index in 0..driver.songs.len().min(2) {
        player.play(index);
        player.loop_count = Some(1);
        player.render(&mut buf);
        let _ = analyze(&rom.clone().into(), &driver, &driver.songs[index], 8);
    }
}

/// The hostile DS ROMs get as far as playing: with whole files and tables, the stand-in
/// driver takes the song.
#[test]
fn the_stub_ds_driver_takes_a_song() {
    let mut files = [vec![0; 0x20], vec![0; 0x3C], vec![0; 0x3C]];
    files[0][0x18] = 0x1C;
    files[0][0x1C..].copy_from_slice(&[0xFE, 0x07, 0x00, 0xFF]);
    let mut info = vec![0; 96];
    info[24..32].copy_from_slice(&[1, 0, 0, 0, 0, 0, 0xFF, 0xFF]);
    info[36] = 2;
    let rom = nds_rom(&arm7_stub(0x0210_0000), &sdat(&files, &info, &[]));
    let path = std::env::temp_dir().join(format!("gb-player-stub-{}.nds", std::process::id()));
    std::fs::write(&path, &rom).unwrap();
    let packed = gb_music::read_rom(&path).unwrap();
    std::fs::remove_file(&path).unwrap();
    let mut player = Player::new(packed, 8_000).unwrap();
    assert_eq!(player.title(), Some("HOSTILE"));
    player.play(0);
    let mut buf = vec![0.0f32; 1600];
    player.render(&mut buf);
    assert_eq!(player.state(), gb_music::PlayState::Playing);
    assert_eq!(player.channels().map(|c| c.count()), Some(3));
}

/// A stream is a song after the sequences, and as long as its samples.
#[test]
fn the_stub_ds_driver_takes_a_stream() {
    let mut files = vec![vec![0; 0x20], vec![0; 0x3C], vec![0; 0x3C]];
    files[0][0x18] = 0x1C;
    // 16-bit stereo, 32728 Hz (timer 16 * 32), 0x8000 samples in one block.
    let head = [
        0x0002_0001,
        16 << 16 | 32728,
        0,
        0x8000,
        0x68,
        1,
        0x1_0000,
        0x8000,
        0x1_0000,
        0x8000,
        0,
        0,
    ];
    files.push(strm(head, &vec![0x11; 0x2_0000]));
    let mut info = vec![0; 96];
    info[24..32].copy_from_slice(&[1, 0, 0, 0, 0, 0, 0xFF, 0xFF]);
    info[36] = 2;
    info[72..75].copy_from_slice(&[2, 4, 5]);
    info[84..91].copy_from_slice(&[3, 0, 0, 0, 127, 64, 0]);
    let rom = nds_rom(&arm7_stub(0x0210_0000), &sdat(&files, &info, &[]));
    let path = std::env::temp_dir().join(format!("gb-player-strm-{}.nds", std::process::id()));
    std::fs::write(&path, &rom).unwrap();
    let packed: std::sync::Arc<[u8]> = gb_music::read_rom(&path).unwrap().into();
    std::fs::remove_file(&path).unwrap();
    let driver = Driver::detect(&packed).unwrap();
    let stream = driver
        .songs
        .iter()
        .find(|s| s.id == gb_music::nitro::STREAM_ID)
        .expect("the stream is not listed");
    // A second of sound.
    let length = analyze(&packed, &driver, stream, 600).unwrap();
    assert!(
        matches!(length, gb_music::SongLength::Ends { at: 59..=60 }),
        "{length:?}"
    );
    let mut console = driver.console(&packed, 8_000).unwrap();
    driver.play(&mut console, stream).unwrap();
    assert_eq!(console.channels().count(), 2);
    let mut phase = 0;
    for _ in 0..4 {
        driver.run_frame(&mut console, &mut phase).unwrap();
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(64))]

    #[test]
    fn hostile_ds_streams_play_safely(
        head in prop::array::uniform12(prop_oneof![0u32..0x400, any::<u32>()]),
        format in 0u32..4,
        channels in 0u32..4,
        data in prop::collection::vec(any::<u8>(), 0..0x400),
        info in prop::collection::vec(any::<u8>(), 96),
    ) {
        let mut head = head;
        head[0] = head[0] & 0xFF00_FF00 | channels << 16 | format;
        let mut info = info;
        // The first stream is the only file.
        info[84] = 0;
        info[85] = 0;
        let rom = nds_rom(&arm7_stub(0x0210_0000), &sdat(&[strm(head, &data)], &info, &[]));
        let path = std::env::temp_dir().join(format!("gb-player-hostile-strm-{}.nds", std::process::id()));
        std::fs::write(&path, &rom).unwrap();
        let packed = gb_music::read_rom(&path);
        std::fs::remove_file(&path).unwrap();
        let packed = packed.unwrap();
        if let Some(driver) = Driver::detect(&packed) {
            for song in driver.songs.iter().filter(|s| s.id >= gb_music::nitro::STREAM_ID).take(1) {
                let rom: std::sync::Arc<[u8]> = packed.clone().into();
                let _ = analyze(&rom, &driver, song, 8);
                if let Ok(mut console) = driver.console(&rom, 8_000) {
                    if driver.play(&mut console, song).is_ok() {
                        let mut phase = 0;
                        for _ in 0..3 {
                            let _ = driver.run_frame(&mut console, &mut phase);
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn random_bytes_are_never_detected_with_a_panic(bytes in prop::collection::vec(any::<u8>(), 0..0x9000)) {
        let _ = Driver::detect(&bytes);
        let _ = Player::new(bytes, 8_000);
    }

    #[test]
    fn hostile_roms_play_safely(rom in rom()) {
        if let Some(driver) = Driver::detect(&rom) {
            exercise(rom, driver);
        }
    }

    #[test]
    fn hostile_song_database_entries_play_safely(rom in rom(), text in game()) {
        let Ok(series) = toml::from_str::<songdb::Series>(&text) else {
            return Ok(());
        };
        for game in &series.games {
            if let Some(driver) = Driver::from_game("hostile", game) {
                exercise(rom.clone(), driver);
            }
        }
    }

    #[test]
    fn garbage_song_databases_do_not_panic(text in "[\\[\\]a-z_=.{},\" 0-9x\n]{0,400}") {
        if let Ok(series) = toml::from_str::<songdb::Series>(&text) {
            for game in &series.games {
                let _ = game.validate();
                let _ = Driver::from_game("garbage", game);
            }
        }
    }

    #[test]
    fn hostile_ds_sound_archives_play_safely(
        files in prop::array::uniform3(prop::collection::vec(any::<u8>(), 0..0x300)),
        well_formed in any::<bool>(),
        info in prop::collection::vec(any::<u8>(), 96),
        damage in prop::collection::vec((any::<usize>(), any::<u8>()), 0..4),
        work in prop_oneof![0x0200_0000u32..0x0240_0000, 0x037F_8000u32..0x0381_0000, any::<u32>()],
        random_arm7 in prop::option::of(prop::collection::vec(any::<u8>(), 4..0x400)),
    ) {
        let mut files = files;
        let mut info = info;
        if well_formed {
            // Files with their marks and a table of entries that name them.
            for (f, (mark, min)) in files.iter_mut().zip([(b"SSEQ", 0x20), (b"SBNK", 0x3C), (b"SWAR", 0x3C)]) {
                if f.len() < min {
                    f.resize(min, 0);
                }
                f[..4].copy_from_slice(mark);
            }
            files[0][0x18..0x1C].copy_from_slice(&0x1Cu32.to_le_bytes());
            info[..6].copy_from_slice(&[0, 0, 0, 0, 0, 0]);
            info[9] = 0;
            info[24..32].copy_from_slice(&[1, 0, 0, 0, 0, 0, 0xFF, 0xFF]);
            info[36..40].copy_from_slice(&[2, 0, 0, 0]);
        }
        let arm7 = random_arm7.unwrap_or_else(|| arm7_stub(work));
        let rom = nds_rom(&arm7, &sdat(&files, &info, &damage));
        let path = std::env::temp_dir().join(format!("gb-player-hostile-{}.nds", std::process::id()));
        std::fs::write(&path, &rom).unwrap();
        let packed = gb_music::read_rom(&path).unwrap();
        std::fs::remove_file(&path).unwrap();
        if let Some(driver) = Driver::detect(&packed) {
            prop_assert!(driver.is_nds());
            exercise(packed, driver);
        }
    }

    #[test]
    fn hostile_gbs_files_play_safely(
        header in prop::collection::vec(any::<u8>(), 0x70),
        body in prop::collection::vec(any::<u8>(), 0..0x800),
        load in 0x0400u16..0x7800,
        init in addr(),
        play in addr(),
        tac in any::<u8>(),
        count in 1u8..4,
    ) {
        let mut gbs = header;
        gbs[0..4].copy_from_slice(b"GBS\x01");
        gbs[4] = count;
        gbs[6..8].copy_from_slice(&load.to_le_bytes());
        gbs[8..10].copy_from_slice(&init.to_le_bytes());
        gbs[10..12].copy_from_slice(&play.to_le_bytes());
        gbs[0x0F] = tac;
        gbs.extend(body);
        if let Ok((image, driver)) = gb_music::gbs::load(&gbs) {
            exercise(image, driver);
        }
        let _ = Player::new(gbs, 8_000);
    }
}
