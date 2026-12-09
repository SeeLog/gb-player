English | [日本語](README.ja.md)

![GB Player](docs/social-preview.png)

# GB Player

[![Rust](https://github.com/SeeLog/gb-player/actions/workflows/rust.yml/badge.svg)](https://github.com/SeeLog/gb-player/actions/workflows/rust.yml)
[![Frontend](https://github.com/SeeLog/gb-player/actions/workflows/frontend.yml/badge.svg)](https://github.com/SeeLog/gb-player/actions/workflows/frontend.yml)
[![License: MIT](https://img.shields.io/badge/license-MIT-blue.svg)](LICENSE)

GB Player plays the music in Game Boy, Game Boy Color, Game Boy Advance and Nintendo DS ROMs by running each game's own sound engine on a small emulator. Open a ROM, pick a song, and let it loop forever or fade out after a set number of loops.

| Prism theme, piano roll | Nebula theme, waveform |
| --- | --- |
| ![The full window in the Prism theme, playing with the piano roll](docs/screenshots/en-prism-notes.gif) | ![The full window in the Nebula theme, playing with the waveform](docs/screenshots/en-nebula-wave.gif) |

| Mini player, clear purple | Mini player, classic style |
| --- | --- |
| ![The mini player in clear purple, playing with the piano roll](docs/screenshots/en-mini-gbc-notes.gif) | ![The mini player in the classic style, playing with the waveform](docs/screenshots/en-mini-dmg-wave.gif) |

- Game Boy-style mini player with buttons that work
- Piano roll and waveform, with a mute and level meter per channel
- Effects that recreate a real GBC's speaker and headphone jack
- Tempo from 50% to 200% at the same pitch
- WAV export, per channel too
- Playlists across ROMs, favourites, history and shuffle
- Editable [themes](themes/README.md), with background images
- Also plays GBS files and audio files (MP3, FLAC and others)

## How it works

GB Player uses no recordings or converted music data. It finds the sound engine in the ROM by its machine code and calls it once per frame, as the game does. The engine runs on an emulated CPU and writes to an emulated sound chip, which makes the waveform as it plays. The game's graphics and logic don't run, only its music.

You can listen to that output directly, or through effects that recreate a real GBC's speaker or headphone jack and its noise, measured from recordings of the hardware.

## Supported games

| Sound engine | Games |
| --- | --- |
| Generation 1 | Pokémon Red, Blue, Yellow; Japanese Red, Green, Blue, Pikachu |
| Generation 2 | Pokémon Gold, Silver, Crystal |
| MusicPlayer2000 (GBA) | Pokémon Ruby, Sapphire, Emerald, FireRed, LeafGreen |
| Nitro SDK sound driver (DS) | Pokémon Diamond, Pearl, Platinum, HeartGold, SoulSilver, Black, White, Black 2, White 2 |

These are the only games that work out of the box. GB Player finds their engine by its machine code, so other languages and revisions should work too. Any other game needs the addresses of its sound driver routines in a `songs.toml` ([format](songdb/README.md)), and you have to find those yourself. GBS files need none of this, but their songs have no names.

A GBA game runs on its own emulated hardware, not the Game Boy's: an ARM7TDMI, the GBA's PSG and Direct Sound, mixed with the SOUNDBIAS level and resolution as the PWM output plays it. Its channels are the song's tracks, which can be muted and shown in the piano roll one by one; there are no stems, and it plays from the line out, as the GBC speaker and headphone effects are a Game Boy Color's.

A DS game runs on an emulated DS, on the side its sound lives on. A DS has two processors: the game runs on the ARM9, and the sound chip and the sound driver belong to the ARM7. GB Player runs the game's own ARM7 program on an emulated ARM7 with its timers, interrupts and the sixteen-channel sound chip (PCM, ADPCM, PSG and noise), and does only the ARM9's part of the conversation itself: it puts a song's sequence, bank and waves from the game's sound archive (SDAT) into memory and sends the driver the commands that start it. Songs are listed by the names the archive has for them. As on a GBA, the channels are the song's tracks, there are no stems, and it plays from the line out. Two things the ARM9 adds in these games are played as well: the streamed title music of Black 2 and White 2, which is listed after the sequences (its tempo changes its pitch too), and the reverb Diamond, Pearl and Platinum put on their opening, title screen and credits, which the emulated capture units make as on the console.

ROMs and GBS files are not included. You need to provide your own.

## Download

Get the latest version from [Releases](https://github.com/SeeLog/gb-player/releases/latest).

| System | File |
| --- | --- |
| Windows (64-bit) | `gb-player-<version>-windows-x64-setup.exe` (installer) or `gb-player-<version>-windows-x64.zip` (no install) |
| macOS (Apple Silicon and Intel) | `gb-player-<version>-macos-universal.dmg` |

- **Windows:** the app isn't signed, so SmartScreen may show "Windows protected your PC". To run it anyway, click **More info**, then **Run anyway**. The zip needs the [WebView2 Runtime](https://developer.microsoft.com/microsoft-edge/webview2/), which Windows 11 already includes.
- **macOS:** open the `.dmg` and drag GB Player to Applications.
- **Linux:** there is no download, so build it yourself.

The app has been checked by hand on Windows and on macOS 27 (Apple Silicon). On Linux it is only built and tested in CI.

## Build

You need [Rust](https://rustup.rs/) and [bun](https://bun.sh/).

```sh
bun install
bun run tauri build --no-bundle   # target/release/gb-player(.exe)
bun run tauri build               # also makes an installer on Windows, a .dmg on macOS
bun run tauri dev                 # run for development
```

- **Windows:** use the MSVC toolchain. The GNU one fails with `dlltool.exe: program not found`.
- **Linux:** install `libasound2-dev libwebkit2gtk-4.1-dev libsoup-3.0-dev librsvg2-dev` (Debian/Ubuntu names).
- **macOS:** needs no extra packages.

## Usage

Run `gb-player` and drop a ROM, GBS file or music folder on the window. From the command line:

```sh
gb-player pokemon.gb                         # open a ROM
gb-player --info pokemon.gb                  # list the songs and their loop lengths
gb-player --wav pokemon.gb 1 out.wav 2       # song 1, two loops and a fade, to WAV
gb-player --wav pokemon.gb 1 out.wav 2 gbc-speaker stems   # through the speaker, plus one file per channel
gb-player --lang en pokemon.gb               # choose the language
```

| Key | Action |
| --- | --- |
| Space | Play or pause |
| ← → | Previous or next song |
| Ctrl/Cmd+O / Ctrl/Cmd+F | Open a ROM / search |
| Ctrl/Cmd+M | Switch to the mini player |
| Ctrl/Cmd+, | Settings |
| F | Fill the window with the piano roll and waveform |

Media keys and headset buttons work while the window is in the background.

Settings, playlists and themes are stored in `%APPDATA%\gb-player` (`~/.config/gb-player` on Linux and macOS).

## Song names

ROMs don't contain song names, so they come from [`songdb/`](songdb/README.md). They are the official titles where a soundtrack lists the song, and describe the place or scene otherwise. Corrections and translations are welcome as pull requests.

## Development

```
crates/gb-core   emulation core (CPU, memory map, MBC, APU)
crates/gb-music  driver detection, song lists, playback, loop analysis
app              Tauri backend, audio output, CLI
ui               React + TypeScript + Tailwind CSS frontend
songdb           song database
```

Run the tests with `cargo test --workspace`. To also check the CPU against [SingleStepTests/sm83](https://github.com/SingleStepTests/sm83), point `SM83_TESTS_DIR` at its `v1/` folder.

## Credits

- [pret](https://github.com/pret)'s disassemblies (pokered, pokeyellow, pokegold, pokecrystal), the basis of the engine detection and the song database
- The [Pokémon Game Sound Library](https://soundlibrary.pokemon.co.jp/) and the HeartGold & SoulSilver soundtrack, for the official song titles
- [SingleStepTests/sm83](https://github.com/SingleStepTests/sm83), for checking the CPU
- [Tauri](https://tauri.app/), [Symphonia](https://github.com/pdeljanov/Symphonia), [cpal](https://github.com/RustAudio/cpal) and [React](https://react.dev/), among other libraries

## License

[MIT](LICENSE).

GB Player is an unofficial project with no ties to Nintendo, The Pokémon Company, GAME FREAK or Creatures, and includes no ROMs or game music. Pokémon and Game Boy are trademarks of their respective owners.
