# Synthism

A local-first music player for the files you already own, written in Rust.

Synthism indexes your library — FLAC, MP3, Ogg Vorbis, WAV, M4A/AAC, AIFF and ALAC —
into a small SQLite database, then plays it through your default audio device. It ships
as a native desktop window with a Spotify-style dark interface, and as a scriptable
console client. No account, no DRM. The only network call it ever makes is an optional,
key-free lyrics lookup against [LRCLIB](https://lrclib.net) while playing a track.

## Why not a Spotify client?

Spotify's audio is DRM-protected and its playback/Connect APIs are Premium-only, so a
third-party client cannot legally stream it for free accounts. Synthism takes the other
road: it is a fast, themeable player for a library you already have.

## Two binaries

| Binary | What it is |
| --- | --- |
| `synthism.exe` | The GUI. Opens a window; everything else is mouse/keyboard. |
| `synthism-cli.exe` | The console client for scanning, browsing and scripting. |

Both share the same library, audio engine and metadata code.

## Features (v0.3)

- Native `eframe`/`egui` window laid out like Spotify: black navigation sidebar with
  Home/Search and a "Your Library" card, 64 px top bar with back/forward history and a
  search pill, and a full-width 92 px player bar along the bottom
- Theme engine: six presets (Spotify default, Obsidian, Carbon, Ember, Violet, Ice),
  per-element color pickers, text-size scaling, high-contrast text toggle; changes apply
  live and are saved to `theme.json` (older theme files are upgraded to the current schema)
- Home with quick-pick tiles, recently-added album cards (hover to play) and a track
  preview, plus Albums, Artists (circular cards), Tracks, Search and Queue views
- Album pages with embedded cover art, play-the-album, and per-track playback; 56 px
  track rows with 40 px thumbnails and an animated now-playing indicator
- Bottom player bar: cover, title/artist, centered transport, three-state repeat button
  (off → repeat all → repeat one, green when active, tooltip shows the mode), seek bar,
  volume with mute, lyrics/queue/theme/fullscreen buttons, and a "Shuffle all" button on
  the Tracks page
- Repeat modes that actually work: **Repeat all** wraps around the queue at the end;
  **Repeat one** restarts the same track when it finishes naturally, while Next/Prev still
  move through the queue
- Online synced lyrics: automatically looked up by cleaned track title and artist from the
  free, key-free LRCLIB API when a track changes, with synced LRC highlighted line by line
  and auto-scrolled as the song plays. Click any line to seek to it. Falls back to plain
  lyrics or an instrumental notice; gives clear loading / not-found / error states and a
  retry button. Results are cached on disk so repeat listens are offline
- Keyboard: `Space` play/pause, `Ctrl+Left` / `Ctrl+Right` previous/next, `L` toggle lyrics
- Recursive folder scanning with FLAC / MP3 / Ogg Vorbis / WAV / M4A / AAC / AIFF /
  ALAC support
- Tags read via [lofty](https://github.com/Serial-ATA/lofty-rs), playback decoded by
  [symphonia](https://github.com/pdeljanov/Symphonia) through [rodio](https://github.com/RustAudio/rodio)
- Incremental rescans: unchanged files (size + mtime) are skipped, not re-tagged
- Scanning runs on a worker thread, so the window stays responsive
- `--prune` removes entries for files that were deleted
- Search across titles, artists, albums and album artists
- Queue with next/prev, seek, volume, and shuffle-all from the library
- Track ids so scripts can address an exact track
- Library stats (tracks, artists, albums, play time, disk usage)

## Build

Requires a Rust toolchain (1.79+) and a C compiler for the bundled SQLite. On Windows
that means Rust's MSVC toolchain plus Visual Studio Build Tools with the C++ workload
and the Windows SDK.

```powershell
cargo build --release
.\target\release\synthism.exe
.\target\release\synthism-cli.exe --help
```

## Using the GUI

1. Launch `synthism.exe`.
2. Click **Scan folder** (top bar or sidebar) and pick your music folder. Synthism walks
   it, reads tags and durations, and fills the library while showing a toast when done.
3. Browse **Home**, **Albums**, **Artists** or **Tracks** in the sidebar. Click an album
   card to open it (or hover and press the green play button to play it immediately);
   click any row to play from there. Use the back/forward arrows in the top bar to move
   through your history.
4. Use the search pill in the top bar to filter your library instantly.
5. The bottom bar controls playback: previous/play/next, repeat, seek and volume (plus
   queue, lyrics, theme and fullscreen on the right). Click the repeat icon to cycle
   **off → all → one** — it turns green when active and the tooltip names the current mode;
   repeat-one shows a small "1" on the icon.
6. Click the mic icon in the player bar (or press `L`) to open the **Lyrics** view for
   the current track. Synced lyrics highlight and scroll with playback, and clicking a
   line seeks there. The queue icon opens the full queue.
7. Click **Theme** in the top bar to change the palette, text size or contrast. Your
   choice is written to `theme.json` and restored next launch.

Lyrics come from the free LRCLIB API with no key or account. Synthism cleans common
noise from tags before searching (for example `Ai no Sukima [~umu. ver~]` by
`MIMI feat. umu.` is matched as `Ai no Sukima` by `MIMI`), prefers synced results near
the track's duration, and caches them under the platform cache directory
(`%LOCALAPPDATA%\Synthism\Synthism\cache\lyrics` on Windows). No audio, account data or
listening history is uploaded — only the track title, artist and duration.

If the audio device cannot be opened, the player bar shows `no audio device` and the
tooltip explains why; browsing and scanning still work.

## Using the console client

Scan one or more folders (defaults to the current directory):

```powershell
synthism-cli scan D:\Music
synthism-cli scan D:\Music\Albums E:\Lossless --prune
```

Browse and search:

```powershell
synthism-cli list
synthism-cli list --artist "Nils Frahm" --limit 100
synthism-cli search "blue"
synthism-cli stats
```

Play everything, a search result, or one track by id, optionally choosing a repeat mode:

```powershell
synthism-cli play
synthism-cli play "blue hour"
synthism-cli play 42 --shuffle
synthism-cli play 42 --repeat one
synthism-cli play --repeat all --limit 100
```

Look up synced or plain lyrics for a track (by search text or track id):

```powershell
synthism-cli lyrics "Ai no Sukima"
synthism-cli lyrics 42
synthism-cli lyrics 42 --plain
```

`lyrics` prints timestamped `[mm:ss.xx]` lines when a synced version exists and exits
with status `2` when nothing matches, so it can be scripted.

`play` drops into a small console:

```
synthism> status
01:12 / 04:33  vol  80%  playing  [3 / 57]  repeat off  Blue Hour - Kite
synthism> seek 3:00
synthism> vol 65
synthism> repeat one
synthism> next
```

Commands: `play <text|id>`, `pause`, `next`, `prev`, `stop`, `seek <mm:ss>`,
`vol <0-100>`, `repeat [off|all|one]` (no argument cycles the mode), `status`, `help`, `q`.

## Where is the library?

The database and theme live in the platform config directories:

| Platform | Library | Theme |
| --- | --- | --- |
| Windows | `%APPDATA%\Synthism\Synthism\data\library.db` | `%APPDATA%\Synthism\Synthism\config\theme.json` |
| Linux | `~/.local/share/synthism/library.db` | `~/.config/synthism/theme.json` |
| macOS | `~/Library/Application Support/dev.Synthism.Synthism/library.db` | same folder as the library |

Override the database with `--db <path>` (both binaries) or `SYNTHISM_DB`.

## How it fits together

| File | Role |
| --- | --- |
| `src/main.rs` | GUI entry point (`eframe::run_native`) |
| `src/app.rs` | Spotify-style window layout, views, lyrics view, queue UI, theme window |
| `src/lyrics.rs` | LRCLIB lookup, matching, LRC parsing, disk cache, worker thread |
| `src/theme.rs` | Theme model, presets, egui `Visuals`, JSON persistence and schema versioning |
| `src/fonts.rs` | System font loading and heading family |
| `src/art.rs` | Cover-art decode worker and texture cache |
| `src/bin/synthism-cli.rs` | Console entry point |
| `src/cli.rs` | Clap command surface |
| `src/library.rs` | Folder walk, tag reading, incremental scan |
| `src/db.rs` | SQLite schema, upserts, search, albums, stats |
| `src/player.rs` | Audio thread (rodio), queue, seek/volume, status |
| `src/repl.rs` | Interactive console |
| `src/util.rs` | Formatting and shuffle helpers |

The audio engine owns the output stream on its own thread and is driven by a command
channel. The GUI only sends commands and asks for `Status`/`Queue` snapshots, so the
window never blocks on decoding or the device. Cover art is decoded off-thread too.

## Roadmap

- Gapless playback and crossfade
- ReplayGain / EBU R128 loudness normalization
- Saved playlists and smart filters (genre, year, bitrate)
- Media key integration (SMTC on Windows, MPRIS on Linux)
- Watch folders / filesystem notifications
- Optional resampling and exclusive-mode output

## Tests

```powershell
cargo test
```

The scanner test generates a tiny WAV in a temp folder, so it runs without any music on
the machine. The repeat-one integration test generates its own short tone and skips
silently if no audio output device is available. Lyrics tests cover LRC parsing, matching
and cache keys without any network access.
