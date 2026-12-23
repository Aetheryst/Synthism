# Synthism

A local-first music player for the files you already own, written in Rust.

Synthism indexes your library — FLAC, MP3, Ogg Vorbis, WAV, M4A/AAC, AIFF and ALAC —
into a small SQLite database, then plays it through your default audio device. It ships
as a native desktop window with a Spotify-style dark interface, and as a scriptable
console client. No account, no DRM, no telemetry. Synthism only goes online when a
feature calls for it: key-free lyrics lookup on [LRCLIB](https://lrclib.net), track
search and cover lookup on the public iTunes Search API, reading public Spotify and
YouTube Music playlists for import, checking GitHub Releases for app updates, and
downloading tracks with yt-dlp/FFmpeg when you ask it to.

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

## Features (v0.4.2)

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
  the Tracks page. The queue and lyrics buttons toggle: clicking the active one again
  returns to the previous view
- **Your profile** (click the avatar in the top-right corner): display name and photo,
  audio output device, a 5-band equalizer with presets, lyric toggles, Discord Rich
  Presence, and the list of music sources
- Repeat modes that actually work: **Repeat all** wraps around the queue at the end;
  **Repeat one** restarts the same track when it finishes naturally, while Next/Prev still
  move through the queue
- Playlists stored in the library database: create and delete playlists, add or remove
  tracks, play the whole playlist, and use genre suggestions (from public iTunes metadata)
  to find matching tracks already in your library
- Online synced lyrics: automatically looked up by scrubbed track metadata from the free,
  key-free LRCLIB API when a track changes, with synced LRC highlighted line by line and
  auto-scrolled as the song plays. Titles/artists are normalized first (bracketed
  qualifiers, `feat.`/`prod.` credits, ` - Remastered`/` - Live` suffixes, `Artist - Topic`
  artists, collaborations) and the lookup falls back from LRCLIB's exact `/api/get` to
  field searches (cleaned title + artist, primary artist, title only, raw title) and a
  free-text `q` search, ranking candidates by title/artist similarity, synced availability
  and duration. Click any line to seek to it. Falls back to plain lyrics or an
  instrumental notice; gives clear loading / not-found / error states and a retry button.
  Results are cached on disk so repeat listens are offline. Foreign-language lines can
  show romaji/transliteration underneath, and the active line can glow word by word (both
  toggles live in your profile)
- Now Playing Canvas: a right-hand side panel with 1:1 cover art, track info and a live
  lyrics card; toggle it from the player bar
- Multiple music folders ("sources"): add as many folders as you like with **Add folder**
  or from your profile; their tracks are merged into one library. Removing a source only
  drops its indexed tracks (files on disk stay untouched), **Rescan all** refreshes every
  folder, and a pre-0.4 single `library_folder` setting is migrated automatically
- Downloads via yt-dlp + FFmpeg: the Download view searches by song/artist or accepts a
  Spotify or direct audio link, saves FLAC, MP3, M4A or Opus, and can auto-import finished
  files into the library. The **Source** picker searches **iTunes**, **Deezer**,
  **YouTube** and **SoundCloud** (Auto uses iTunes with a Deezer fallback); Spotify links,
  direct audio URLs and generic media URLs keep working. Tidal and Qobuz are not included
  because their catalogs/streams require paid accounts and DRM, with no free public API.
  Missing engines are installed on demand into Synthism's data folder, and finished
  downloads are tracked in a queue
- Playlist import (Spotify and YouTube Music): paste a public playlist link and Synthism
  reads it, matches every entry against your library in the background and shows what
  matched and what is missing. Spotify links use the public embed page (up to 100 tracks);
  YouTube Music / YouTube links are read with yt-dlp (public playlists, including album
  and mix links, with no track cap). You decide whether the missing tracks should be
  downloaded; the local playlist is created in playlist order and is re-ordered
  automatically as downloaded tracks arrive
- In-app updates: Synthism checks GitHub Releases (`Aetheryst/Synthism`) a few seconds
  after launch (toggleable in **Your profile → Updates**, where **Check now** also lives)
  and prompts when a newer version exists. **Download & install** fetches the release's
  `Synthism-<version>-x64-Setup.exe` into Synthism's data folder with progress, then hands
  off to the setup in `--auto-update` mode: the app closes, the installer upgrades the
  existing install in place and relaunches Synthism. Release notes are shown in the prompt,
  with a **Later** button and a link to the release page
- Optional Discord Rich Presence: shows the current track (and cover art when available)
  in your Discord status while Synthism is open; toggle it in your profile. Synthism keeps
  the connection alive in the background, retries if Discord starts after playback has
  begun, and reconnects if Discord restarts mid-track
- Windows media integration (SMTC): the current track appears on the Windows media
  card / quick-settings flyout (or media keys overlay) labelled **Synthism** with its
  title, artist and cover art, and its previous / play-pause / next / seek controls drive
  Synthism. Hardware media keys and the keyboard's play/pause key work too. The app
  claims an explicit AppUserModelID and keeps a matching per-user Start Menu shortcut
  (plus an embedded Windows version resource) so the shell shows **Synthism** instead of
  "Unknown app"
- Keyboard: `Space` play/pause, `Ctrl+Left` / `Ctrl+Right` previous/next, `L` toggle lyrics
  (hardware play/pause, next and previous media keys are handled through SMTC on Windows)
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

## Installer and updates

`installer/build-installer.ps1` builds the release app and packages the standalone
Windows setup executable in `dist/`. The setup detects an existing Synthism install
(including 0.3.0) from its `HKCU\...\Uninstall\Synthism` entry and updates that copy in
place instead of creating a second one: it closes a running Synthism first, keeps the
same install folder and Apps entry, preserves the previous shortcut choices, and leaves
your library, playlists, settings, lyrics cache and downloads untouched. If no previous
install is found, it performs a normal first-time install.

The installer also accepts `--auto-update` (or `--silent`), which the in-app updater passes
when it launches a downloaded setup: the install runs immediately with your existing folder
and shortcuts, relaunches Synthism, and closes the setup window by itself. Errors stay on
screen with a manual retry button. Released setup files are attached to GitHub Releases on
`Aetheryst/Synthism` as `Synthism-<version>-x64-Setup.exe`; the updater looks for the
highest version tag newer than the running build (GitHub's "pre-release" checkbox is
ignored, but semver tags such as `-beta.1` are not offered to stable builds).

## Using the GUI

1. Launch `synthism.exe`.
2. Click **Add folder** (top bar or library card) and pick a music folder. Synthism walks
   it, reads tags and durations, and fills the library while showing a toast when done.
   Repeat for any other folders you keep music in; they are all merged into one library.
   Remove a source or run **Rescan all** from **Your profile → Music sources** (removing a
   source never deletes files on disk).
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
   line seeks there. Click the mic button again (or press `L`) to go back. The queue icon
   opens the full queue and clicking it a second time closes it, back to the view you
   came from. From the Canvas card, **Expand** opens the full lyrics view (no transition)
   and the close (X) button on the floating lyrics pill returns straight to the previous
   view; opening lyrics from the mic button or `L` behaves the same way.
7. Open **Download** in the sidebar to search for a song by title/artist or paste a
   Spotify or direct audio link. Pick a free **Source** (Auto, iTunes, Deezer, YouTube,
   SoundCloud), choose FLAC/MP3/M4A/Opus, and download it (yt-dlp and FFmpeg are installed
   on demand). **Import playlist** in that view (or the
   download icon next to **Playlists** in the sidebar) opens the playlist importer: paste
   a public `https://open.spotify.com/playlist/...` or
   `https://music.youtube.com/playlist?list=...` link, press **Check playlist**, review
   the matched/missing counts, then untick **Download the missing track(s)** if you only
   want the tracks you already own, or keep it ticked to fetch the gaps before creating
   the playlist. YouTube Music playlists need yt-dlp (the importer offers to install it).
8. Click **Theme** in the top bar to change the palette, text size or contrast. Your
   choice is written to `theme.json` and restored next launch. Click your avatar in the
   top-right corner for **Your profile**: display name and photo, output device,
   equalizer, lyrics options (romaji, word-by-word glow, online lookup), Discord Rich
   Presence, your music sources and **Updates** (automatic launch checks, **Check now**,
   install/download status). When a newer release is published, a prompt shows its notes
   and offers **Download & install** or **Later**; the sidebar footer also shows
   **Update available** until you install it.

The home page greeting follows your computer's local clock (Good morning / afternoon /
evening). Playback and online lyrics stay unchanged: lyrics come from the free LRCLIB API
with no key or account. Synthism scrubs common noise from tags before searching (for
example
`Ai no Sukima [~umu. ver~]` by `MIMI feat. umu.` is matched as `Ai no Sukima` by `MIMI`),
prefers synced results near the track's duration, and caches them under the platform
cache directory (`%LOCALAPPDATA%\Synthism\Synthism\cache\lyrics` on Windows). No audio,
account data or listening history is uploaded — only the track title, artist and
duration.

The update check is one anonymous request to
`https://api.github.com/repos/Aetheryst/Synthism/releases` (no account, token or telemetry);
GitHub's unauthenticated API allows 60 checks per hour per address, which a launch check
and the occasional **Check now** never approach. If GitHub cannot be reached or has no
releases yet, Synthism keeps working and shows the result under **Your profile → Updates**.
The setup is downloaded only after you press **Download & install** and is saved under
`%APPDATA%\Synthism\Synthism\data\updates`.

The Spotify importer only reads a public playlist page (no Spotify login, audio or DRM is
involved); the tracks it downloads come from yt-dlp using each entry's title and artist,
and the embed page exposes at most the first 100 entries. The YouTube Music importer runs
`yt-dlp --flat-playlist` on the public playlist, so it needs no API key or sign-in, turns
video titles such as `Artist - Song (Official Video)` into clean title/artist pairs, and
downloads missing tracks from the exact video URL; private playlists and a personal
"Liked music" list cannot be read anonymously. Imported playlists live in your local
library database.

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

The library database, settings and theme live in the platform config directories:

| Platform | Library | Settings & theme |
| --- | --- | --- |
| Windows | `%APPDATA%\Synthism\Synthism\data\library.db` | `%APPDATA%\Synthism\Synthism\config\` (`settings.json`, `theme.json`) |
| Linux | `~/.local/share/synthism/library.db` | `~/.config/synthism/` |
| macOS | `~/Library/Application Support/dev.Synthism.Synthism/library.db` | same folder as the library |

Downloaded cover thumbnails, lyrics cache and the managed yt-dlp/FFmpeg binaries live
under the data/cache directories next to the library. The GUI also accepts an optional
database path as its first argument.

Override the database with `--db <path>` (both binaries) or `SYNTHISM_DB`.

## How it fits together

| File | Role |
| --- | --- |
| `src/main.rs` | GUI entry point (`eframe::run_native`) |
| `src/app.rs` | Spotify-style window layout, views, playlists, profile/theme/import windows, Canvas, queue UI, lyrics view |
| `src/lyrics.rs` | LRCLIB lookup, matching, LRC parsing, disk cache, worker thread |
| `src/theme.rs` | Theme model, presets, egui `Visuals`, JSON persistence and schema versioning |
| `src/fonts.rs` | System font loading and heading family |
| `src/art.rs` | Cover-art decode worker and texture cache |
| `src/bin/synthism-cli.rs` | Console entry point |
| `src/cli.rs` | Clap command surface |
| `src/library.rs` | Folder walk, tag reading, incremental scan |
| `src/db.rs` | SQLite schema, upserts, search, albums, stats |
| `src/player.rs` | Audio thread (rodio), queue, seek/volume, EQ, status |
| `src/settings.rs` | Profile, multi-folder sources, EQ/output and lyric/Discord preferences (`settings.json`) |
| `src/downloader.rs` | yt-dlp/FFmpeg detection and install, lookups, downloads, genre suggestions |
| `src/playlist_import.rs` | Playlist import worker, Spotify embed fetch/parsing, library matching |
| `src/youtube_music.rs` | YouTube Music playlist links, yt-dlp flat playlist dump, title/artist cleanup |
| `src/updater.rs` | GitHub Releases update check, installer download, launching the setup in auto-update mode |
| `src/discord.rs` | Optional Discord Rich Presence worker |
| `src/smtc.rs` | Windows System Media Transport Controls session (media card, hardware media keys) |
| `src/app_identity.rs` | Windows AppUserModelID + Start Menu shortcut so the media flyout names the app |
| `src/romanize.rs` | Transliteration worker for romaji lyric lines |
| `src/repl.rs` | Interactive console |
| `src/util.rs` | Formatting and shuffle helpers |

The audio engine owns the output stream on its own thread and is driven by a command
channel. The GUI only sends commands and asks for `Status`/`Queue` snapshots, so the
window never blocks on decoding or the device. Cover art is decoded off-thread too.

## Roadmap

- Gapless playback and crossfade
- ReplayGain / EBU R128 loudness normalization
- Smart playlists and filters (genre, year, bitrate)
- MPRIS media controls on Linux
- Watch folders / filesystem notifications
- Optional resampling and exclusive-mode output

## Tests

```powershell
cargo test
```

The scanner test generates a tiny WAV in a temp folder, so it runs without any music on
the machine. The repeat-one integration test generates its own short tone and skips
silently if no audio output device is available. Lyrics tests cover LRC parsing, matching
and cache keys without any network access. Settings, database and library tests cover
multi-folder sources, ordered playlist updates and legacy-setting migration. Playlist
importer tests parse captured Spotify embed pages, YouTube Music link shapes and yt-dlp
playlist dumps, and exercise track matching offline. Updater tests cover version
comparison, release selection from GitHub's list JSON, installer asset choice, and
downloading/validating an installer from a local test server. Downloader tests cover
Deezer/YouTube/SoundCloud response parsing without network access. Discord worker tests
cover progress-bar timestamp math. The live playlist
fetch, GitHub release API, LRCLIB metadata and free-source search tests are opt-in:

```powershell
cargo test --lib fetches_a_live_public_playlist -- --ignored
cargo test --lib reaches_the_github_release_api -- --ignored
cargo test --lib live_lookup_recovers_messy_metadata -- --ignored
cargo test --lib live_lookup_free_sources -- --ignored
```
