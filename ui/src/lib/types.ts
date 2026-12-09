// Mirrors of the views sent by app/src/gui/mod.rs.

export type Length =
  | { kind: "loops"; intro: number; period: number }
  | { kind: "ends"; at: number }
  | { kind: "unknown" };

export interface SongView {
  index: number;
  title: string;
  /** `null` while the song is still being analysed. */
  length: Length | null;
  favorite: boolean;
}

/** An open ROM, or a folder of audio files. */
export interface RomView {
  /** The hash of the file (or of the folder's path), the same between runs. */
  id: string;
  /** Whether it is a folder of audio files: its songs have no channels of their own. */
  folder: boolean;
  /** The console it plays on. A GBA or DS game's songs play on their own tracks, from the
   *  line out only. */
  console: "gb" | "gba" | "nds";
  game: string;
  title: string;
  path: string;
  songs: SongView[];
}

/** What Next plays: the next song, a random one of the ROM (or the playlist being played), or a
 * random one of any open ROM (or of the playlist being played). */
export type Shuffle = "off" | "list" | "all";
/** Where the sound comes out: the line out, or a console's speaker. */
export type Profile = "line" | "gbcSpeaker" | "gbcHeadphones";

export interface Theme {
  id: string;
  name: string;
  /** The built-in palette the colours are laid over. */
  base: string;
  /** Token (CSS custom property without `--`) to colour. */
  colors: Record<string, string>;
  background: Background | null;
  /** The console the mini player is drawn as. */
  console: Console;
  /** `null` takes the base's. */
  sheen: Sheen | null;
  custom: boolean;
}

/** A sheen laid over what the accent fills: a gradient through the colours at an angle (degrees).
 * No colours: none, whatever the base has. */
export interface Sheen {
  colors: string[];
  angle: number;
}

/** The first model, or the colour one. */
export type Console = "dmg" | "gbc";

/** An image drawn behind the window, under the `bg` colour. */
export interface Background {
  /** A path inside the themes folder, such as `images/sky.png`. */
  image: string;
  fit: "cover" | "contain" | "tile";
  /** Blur radius in pixels, 0 to 40. */
  blur: number;
  /** How much to darken the image, 0 to 1. */
  dim: number;
}

/** A song of a playlist, from any ROM. */
export interface EntryView {
  game: string;
  title: string;
  length: Length | null;
  /** The ROM file. */
  path: string;
  /** Whether the ROM file is not there any more. */
  missing: boolean;
  favorite: boolean;
}

/** A playlist the user made, or one of the two the app keeps (first in the list): they cannot be
 * renamed or deleted, and the history cannot be reordered. */
export type PlaylistKind = "playlist" | "favorites" | "history";

export interface PlaylistView {
  id: string;
  kind: PlaylistKind;
  name: string;
  entries: EntryView[];
}

export interface Library {
  language: string;
  languages: { code: string; name: string }[];
  text: Record<string, string>;
  /** In the order they were opened. */
  roms: RomView[];
  /** The ROM whose songs were last shown. */
  shownRom: string | null;
  loopCount: number | null;
  /** How long the fade-out after the last loop takes, in seconds. */
  fadeSecs: number;
  /** Whether the files open when the app closes are opened again on startup. */
  reopen: boolean;
  /** How many songs the history keeps, and the choices. */
  historyLen: number;
  historyLens: number[];
  /** How many times a second the playback state comes, 0 for as often as the monitor refreshes
   * (`displayRate`), and the choices. */
  fps: number;
  displayRate: number;
  fpsChoices: number[];
  autoNext: boolean;
  shuffle: Shuffle;
  volume: number;
  /** The tempo games' songs play at, in percent of their own. */
  tempo: number;
  profile: Profile;
  /** Whether the speaker plays the console's own noise too. */
  speakerNoise: boolean;
  /** The volume of each Game Boy channel, from 0 to 1. */
  channelVolumes: [number, number, number, number];
  muted: [boolean, boolean, boolean, boolean];
  /** The same for the tracks of the GBA song playing, which start afresh with each song. */
  trackVolumes: number[];
  trackMuted: boolean[];
  /** The id of the chosen theme. */
  theme: string;
  themes: Theme[];
  playlists: PlaylistView[];
  /** The playlist shown when the app was last closed. */
  openPlaylist: string | null;
  /** Whether the window is the mini player. */
  mini: boolean;
  /** Whether the mini player stays above other windows. */
  miniOnTop: boolean;
  /** Whether the mini player's screen shows the notes instead of the oscilloscope. */
  miniNotes: boolean;
  /** Whether the main window's screen shows the notes instead of the oscilloscope. */
  notes: boolean;
  error: string | null;
}

/** A folder of the user's own files (`Folder` in app/src/gui/prefs.rs). */
export type Folder = "themes" | "songNames" | "playlists";

export type PlayState = "none" | "stopped" | "playing" | "paused" | "finished" | "failed";

export interface Tick {
  /** The ROM the current song is from. */
  rom: string | null;
  current: number | null;
  /** The playlist being played and the position in it. */
  queue: { playlist: string; position: number } | null;
  state: PlayState;
  failure: string | null;
  /** Seconds since the song started, as the song counts them: at another tempo they go by
   * faster or slower, as do the lengths. */
  position: number;
  length: Length;
  /** The tempo the song plays at, in percent of its own; 100 for audio files. */
  tempo: number;
  /** The song's channels: the Game Boy's four, or a GBA song's tracks (`tracks`). */
  channels: number;
  tracks: boolean;
  levels: number[];
  scope: number[];
  /** What the channels played in each frame since the last tick, oldest first: the MIDI note
   * (for the Game Boy's noise, that of its clock), the volume (0 silent to 15) and whether it was
   * keyed on. Empty for audio files. */
  notes: [number, number, boolean][][];
  /** How many frames the last of `notes` is ahead of the music. */
  notesAhead: number;
}

/** How pointing a playlist entry at a file went (see app/src/gui/commands.rs). */
export type Relink =
  | { kind: "done" }
  | { kind: "cancelled" }
  | { kind: "failed"; message: string }
  /** A different ROM than the entry's: taken only once the user agrees. */
  | { kind: "mismatch"; message: string; path: string };

/** What to export (see app/src/gui/export.rs): songs of an open ROM or entries of a playlist,
 * all of them for `null`. */
export type ExportTarget =
  | { kind: "rom"; rom: string; songs: number[] | null }
  | { kind: "playlist"; id: string; positions: number[] | null };

/** What the export dialog starts with. */
export interface ExportPlan {
  songs: number;
  /** How many of them have channels to write stems of (not audio files). */
  withChannels: number;
  /** The player's loop count; `null` loops forever. */
  loopCount: number | null;
  loops: number;
  profile: Profile;
  noise: boolean;
  /** The folder of the last export, if it is still there. */
  dir: string | null;
}

/** The progress of an export, sent as it goes. */
export type ExportProgress =
  | { state: "running"; done: number; total: number; title: string; fraction: number }
  | {
      state: "ended";
      written: number;
      total: number;
      cancelled: boolean;
      errors: string[];
      dir: string;
    };
