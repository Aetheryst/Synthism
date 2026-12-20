use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{channel, Receiver, Sender, TryRecvError};
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::Result;
use chrono::Timelike;
use eframe::egui::{
    self, Align, Align2, Color32, FontId, Layout, Rect, Response, RichText, Rounding, ScrollArea,
    Sense, Shape, Stroke, TextureHandle, Ui, Vec2,
};

use crate::art::{ArtRequest, ArtResult};
use crate::db::{AlbumSummary, ArtistSummary, Library, PlaylistSummary, Stats, Track};
use crate::discord::{self, DiscordCmd, PresenceState};
use crate::downloader::{
    self, AudioFormat, DownloadEvent, DownloadItem, DownloadSource, DownloadStatus, EngineStatus,
    GenreSuggestionReport, LookupResult,
};
use crate::lyrics::{self, Lyrics, LyricsOutcome, LyricsRequest};
use crate::player::{Cmd, Player, QueueItem, RepeatMode, Status, EQ_BAND_LABELS};
use crate::romanize::{self, RomanizeRequest, RomanizeResult, Script};
use crate::settings::{Settings, EQ_PRESETS};
use crate::smtc::{self, MediaEvent, MediaUpdate};
use crate::spotify::{self, ImportMatch, SpotifyImport};
use crate::theme::Theme;
use crate::util::format_duration;

const SIDEBAR_WIDTH: f32 = 268.0;
const PLAYER_HEIGHT: f32 = 92.0;
const ROW_HEIGHT: f32 = 56.0;

#[derive(Clone, PartialEq, Eq)]
enum View {
    Home,
    Search,
    Download,
    Albums,
    Artists,
    Tracks,
    Album { album: String, artist: String },
    Playlist { id: i64, name: String },
    Queue,
    Lyrics,
}

#[derive(Clone)]
enum LyricsState {
    Loading,
    Found(Lyrics),
    NotFound,
    Error(String),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum CardAction {
    None,
    Open,
    Play,
}

/// Tracks an in-progress "download missing tracks" Spotify import so each
/// finished download lands at its original Spotify position in the playlist.
struct ImportSession {
    playlist_id: i64,
    name: String,
    matches: Vec<ImportMatch>,
    /// Download id -> index in `matches` for entries still being fetched.
    pending: HashMap<u64, usize>,
    failed: usize,
}

impl ImportSession {
    fn ordered_track_ids(&self) -> Vec<i64> {
        self.matches
            .iter()
            .filter_map(|entry| entry.local.as_ref().map(|track| track.id))
            .collect()
    }
}

pub struct SynthismApp {
    lib: Library,
    db_path: PathBuf,

    player: Option<Player>,
    player_error: Option<String>,
    status: Option<Status>,
    last_poll: Instant,
    volume: f32,
    seek_preview: Option<f64>,
    refresh_at: Option<Instant>,

    view: View,
    history: Vec<View>,
    history_pos: usize,
    search: String,
    search_cache: String,
    search_results: Vec<Track>,

    tracks: Vec<Track>,
    albums: Vec<AlbumSummary>,
    artists: Vec<ArtistSummary>,
    recent: Vec<AlbumSummary>,
    album_tracks: Vec<Track>,
    queue_cache: Vec<QueueItem>,
    stats: Option<Stats>,

    theme: Theme,
    theme_dirty: bool,
    theme_open: bool,
    theme_save_at: Option<Instant>,
    bg_texture: Option<TextureHandle>,

    settings: Settings,
    settings_save_at: Option<Instant>,
    profile_open: bool,
    avatar_texture: Option<TextureHandle>,
    app_logo_texture: TextureHandle,
    device_list: Vec<String>,
    device_list_at: Option<Instant>,
    status_at: Instant,

    art_tx: Sender<ArtRequest>,
    art_rx: Receiver<ArtResult>,
    art: HashMap<String, TextureHandle>,
    art_order: Vec<String>,
    art_pending: HashSet<String>,
    art_missing: HashSet<String>,

    lyrics_tx: Sender<LyricsRequest>,
    lyrics_rx: Receiver<(String, LyricsOutcome)>,
    lyrics: HashMap<String, LyricsState>,
    lyrics_key: Option<String>,
    last_lyric_line: usize,

    romaji_tx: Sender<RomanizeRequest>,
    romaji_rx: Receiver<RomanizeResult>,
    romaji: HashMap<String, String>,
    romaji_sent: HashSet<String>,

    scan_rx: Option<Receiver<Result<String, String>>>,
    scanning: bool,
    toast: Option<(String, Instant)>,
    last_error_seen: Option<String>,

    dl_query: String,
    dl_format: AudioFormat,
    dl_source: DownloadSource,
    dl_output_dir: PathBuf,
    dl_auto_import: bool,
    dl_looking_up: bool,
    dl_lookup_error: Option<String>,
    dl_results: Vec<LookupResult>,
    dl_queue: Vec<DownloadItem>,
    dl_next_id: u64,
    dl_engine: EngineStatus,
    dl_installing_engine: bool,
    dl_installing_ffmpeg: bool,
    dl_tx: Sender<DownloadEvent>,
    dl_rx: Receiver<DownloadEvent>,
    last_titlebar_colors: Option<(Color32, Color32)>,

    playlists: Vec<PlaylistSummary>,
    playlist_tracks: Vec<Track>,
    new_playlist_open: bool,
    new_playlist_name: String,
    playlist_add_filter: String,
    pl_suggest_loading: Option<i64>,
    pl_suggest_error: Option<String>,
    pl_suggestions: HashMap<i64, GenreSuggestionReport>,

    spotify_open: bool,
    spotify_input: String,
    spotify_loading: bool,
    spotify_error: Option<String>,
    spotify_import: Option<SpotifyImport>,
    spotify_download_missing: bool,
    spotify_rx: Option<Receiver<Result<SpotifyImport, String>>>,
    spotify_session: Option<ImportSession>,

    discord_tx: Sender<DiscordCmd>,
    last_discord_state: Option<(i64, bool)>,
    media_controls: Option<smtc::MediaControls>,
    media_last_track: Option<i64>,
    media_last_state: Option<MediaState>,
    media_last_position_ms: Option<u64>,
    media_last_position_at: Option<Instant>,
    body_scroll_y: f32,
    canvas_open: bool,
    active_playlist_name: Option<String>,
    lyrics_hover_at: Option<Instant>,
    last_pointer_pos: Option<egui::Pos2>,
}

/// What the Windows media session is currently showing.
#[derive(Clone, Copy, PartialEq, Eq)]
enum MediaState {
    Stopped,
    Paused,
    Playing,
}

impl SynthismApp {
    pub fn new(cc: &eframe::CreationContext<'_>, db_path: PathBuf) -> Result<Self> {
        let lib = Library::open(&db_path)?;
        let theme = Theme::load(&crate::config::theme_path()).unwrap_or_default();
        let settings = Settings::load(&crate::config::settings_path());

        crate::fonts::install(&cc.egui_ctx);
        theme.apply(&cc.egui_ctx);

        let (player, player_error) =
            match Player::spawn_with(settings.output_device.clone(), settings.eq()) {
                Ok(player) => (Some(player), None),
                Err(err) => (None, Some(format!("{err:#}"))),
            };
        let (art_tx, art_rx) = crate::art::spawn_worker();
        let (lyrics_tx, lyrics_rx) = lyrics::spawn_worker();
        let (romaji_tx, romaji_rx) = romanize::spawn_worker();
        let (dl_tx, dl_rx) = channel();
        let discord_tx = discord::spawn_worker(settings.discord_rpc);
        let dl_engine = EngineStatus::detect();
        let dl_output_dir = settings
            .library_roots()
            .into_iter()
            .next()
            .unwrap_or_else(downloader::default_download_dir);
        let avatar_texture = settings
            .avatar
            .as_deref()
            .and_then(|path| load_avatar_texture(&cc.egui_ctx, path));
        let app_logo_texture = load_app_logo_texture(&cc.egui_ctx);
        let bg_texture = theme
            .bg_image
            .as_deref()
            .and_then(|path| load_bg_texture(&cc.egui_ctx, path));

        let mut app = Self {
            lib,
            db_path,
            player,
            player_error,
            status: None,
            last_poll: Instant::now() - Duration::from_secs(1),
            volume: 0.8,
            seek_preview: None,
            refresh_at: None,
            view: View::Home,
            history: vec![View::Home],
            history_pos: 0,
            search: String::new(),
            search_cache: String::new(),
            search_results: Vec::new(),
            tracks: Vec::new(),
            albums: Vec::new(),
            artists: Vec::new(),
            recent: Vec::new(),
            album_tracks: Vec::new(),
            queue_cache: Vec::new(),
            stats: None,
            theme,
            theme_dirty: false,
            theme_open: false,
            theme_save_at: None,
            bg_texture,
            settings,
            settings_save_at: None,
            profile_open: false,
            avatar_texture,
            app_logo_texture,
            device_list: Vec::new(),
            device_list_at: None,
            status_at: Instant::now(),
            art_tx,
            art_rx,
            art: HashMap::new(),
            art_order: Vec::new(),
            art_pending: HashSet::new(),
            art_missing: HashSet::new(),
            lyrics_tx,
            lyrics_rx,
            lyrics: HashMap::new(),
            lyrics_key: None,
            last_lyric_line: usize::MAX,
            romaji_tx,
            romaji_rx,
            romaji: HashMap::new(),
            romaji_sent: HashSet::new(),
            scan_rx: None,
            scanning: false,
            toast: None,
            last_error_seen: None,
            dl_query: String::new(),
            dl_format: AudioFormat::Flac,
            dl_source: DownloadSource::Auto,
            dl_output_dir,
            dl_auto_import: true,
            dl_looking_up: false,
            dl_lookup_error: None,
            dl_results: Vec::new(),
            dl_queue: Vec::new(),
            dl_next_id: 1,
            dl_engine,
            dl_installing_engine: false,
            dl_installing_ffmpeg: false,
            dl_tx,
            dl_rx,
            last_titlebar_colors: None,
            playlists: Vec::new(),
            playlist_tracks: Vec::new(),
            new_playlist_open: false,
            new_playlist_name: String::new(),
            playlist_add_filter: String::new(),
            pl_suggest_loading: None,
            pl_suggest_error: None,
            pl_suggestions: HashMap::new(),
            spotify_open: false,
            spotify_input: String::new(),
            spotify_loading: false,
            spotify_error: None,
            spotify_import: None,
            spotify_download_missing: false,
            spotify_rx: None,
            spotify_session: None,
            discord_tx,
            last_discord_state: None,
            media_controls: smtc::spawn_for(cc, {
                let ctx = cc.egui_ctx.clone();
                move || ctx.request_repaint()
            }),
            media_last_track: None,
            media_last_state: None,
            media_last_position_ms: None,
            media_last_position_at: None,
            body_scroll_y: 0.0,
            canvas_open: true,
            active_playlist_name: None,
            lyrics_hover_at: None,
            last_pointer_pos: None,
        };
        app.reload();
        Ok(app)
    }

    fn reload(&mut self) {
        self.stats = self.lib.stats().ok();
        self.albums = self.lib.albums().unwrap_or_default();
        self.artists = self.lib.artists().unwrap_or_default();
        self.recent = self.lib.recent_albums(40).unwrap_or_default();
        self.tracks = self.lib.all(250_000).unwrap_or_default();
        self.playlists = self.lib.playlists().unwrap_or_default();
        self.search_cache.clear();

        if let View::Album { album, artist } = self.view.clone() {
            self.album_tracks = self
                .lib
                .album_tracks(&album, &artist, 5_000)
                .unwrap_or_default();
        }
        if let View::Playlist { id, .. } = self.view.clone() {
            self.playlist_tracks = self.lib.playlist_tracks(id).unwrap_or_default();
        }
        self.refresh_queue();
    }

    fn notify(&mut self, message: impl Into<String>) {
        self.toast = Some((message.into(), Instant::now()));
    }

    fn current_id(&self) -> Option<i64> {
        self.status
            .as_ref()
            .and_then(|status| status.current.as_ref())
            .map(|item| item.id)
    }

    fn current_item(&self) -> Option<QueueItem> {
        self.status
            .as_ref()
            .and_then(|status| status.current.clone())
    }

    fn is_playing(&self) -> bool {
        self.status
            .as_ref()
            .map(|status| !status.paused && !status.finished)
            .unwrap_or(false)
    }

    fn repeat_mode(&self) -> RepeatMode {
        self.status
            .as_ref()
            .map(|status| status.repeat)
            .unwrap_or_default()
    }

    /// Playback time for smooth lyrics: the polled position plus the time
    /// elapsed since that poll while audio is running.
    fn playback_position(&self) -> f64 {
        let Some(status) = &self.status else {
            return 0.0;
        };
        let base = status.elapsed.as_secs_f64();
        if status.paused || status.finished {
            return base;
        }
        let limit = status
            .current
            .as_ref()
            .map(|item| item.duration.as_secs_f64())
            .unwrap_or(f64::MAX);
        (base + self.status_at.elapsed().as_secs_f64()).min(limit)
    }

    fn save_settings_soon(&mut self) {
        self.settings_save_at = Some(Instant::now() + Duration::from_millis(400));
    }

    fn apply_playback_settings(&mut self) {
        let eq = self.settings.eq();
        let output = self.settings.output_device.clone();
        if let Some(player) = &self.player {
            let _ = player.send(Cmd::SetEq(eq));
            let _ = player.send(Cmd::SetOutput(output));
        }
    }

    fn poll_romanize(&mut self) {
        while let Ok(result) = self.romaji_rx.try_recv() {
            self.romaji.extend(result.romanized);
        }
    }

    fn request_romanize(&mut self, lines: &[String], key: &str) {
        if !self.settings.romaji {
            return;
        }
        let texts: Vec<String> = lines
            .iter()
            .filter(|line| !line.trim().is_empty())
            .filter(|line| {
                !self.romaji.contains_key(*line) && !self.romaji_sent.contains(*line)
            })
            .cloned()
            .collect();
        if texts.is_empty() {
            return;
        }
        for line in &texts {
            self.romaji_sent.insert(line.clone());
        }
        let _ = self.romaji_tx.send(RomanizeRequest {
            key: key.to_string(),
            lines: texts,
        });
    }

    fn ensure_romanize_for_current(&mut self) {
        let Some(key) = self.lyrics_key.clone() else {
            return;
        };
        let lines = match self.lyrics.get(&key) {
            Some(LyricsState::Found(lyrics)) => {
                let mut lines: Vec<String> =
                    lyrics.lines.iter().map(|line| line.text.clone()).collect();
                lines.extend(lyrics.plain.iter().cloned());
                lines
            }
            _ => return,
        };
        self.request_romanize(&lines, &key);
    }

    fn pick_avatar(&mut self, ctx: &egui::Context) {
        let Some(path) = rfd::FileDialog::new()
            .set_title("Choose a profile picture")
            .add_filter("Image", &["png", "jpg", "jpeg"])
            .pick_file()
        else {
            return;
        };
        let bytes = match std::fs::read(&path) {
            Ok(bytes) => bytes,
            Err(err) => {
                self.notify(format!("Could not read the image: {err}"));
                return;
            }
        };
        let image = match image::load_from_memory(&bytes) {
            Ok(image) => image.thumbnail(256, 256),
            Err(err) => {
                self.notify(format!("Could not decode that image: {err}"));
                return;
            }
        };
        let target = crate::config::avatar_path();
        if let Some(parent) = target.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        if let Err(err) = image.save(&target) {
            self.notify(format!("Could not save the avatar: {err}"));
            return;
        }
        self.avatar_texture = load_avatar_texture(ctx, &target);
        self.settings.avatar = Some(target);
        self.save_settings_soon();
        self.notify("Profile picture updated");
    }

    fn set_view(&mut self, view: View) {
        if self.view == view {
            return;
        }
        self.history.truncate(self.history_pos + 1);
        self.history.push(view.clone());
        if self.history.len() > 60 {
            self.history.remove(0);
        }
        self.history_pos = self.history.len() - 1;
        self.view = view;
        self.body_scroll_y = 0.0;
        self.load_view_data();
    }

    fn go_back(&mut self) {
        if self.history_pos > 0 {
            self.history_pos -= 1;
            self.view = self.history[self.history_pos].clone();
            self.load_view_data();
        }
    }

    fn go_forward(&mut self) {
        if self.history_pos + 1 < self.history.len() {
            self.history_pos += 1;
            self.view = self.history[self.history_pos].clone();
            self.load_view_data();
        }
    }

    fn load_view_data(&mut self) {
        if let View::Album { album, artist } = self.view.clone() {
            self.album_tracks = self
                .lib
                .album_tracks(&album, &artist, 5_000)
                .unwrap_or_default();
        }
        if let View::Playlist { id, .. } = self.view.clone() {
            self.playlist_tracks = self.lib.playlist_tracks(id).unwrap_or_default();
        }
        if matches!(self.view, View::Queue) {
            self.refresh_queue();
        }
        if matches!(self.view, View::Lyrics) {
            self.last_lyric_line = usize::MAX;
        }
    }

    fn open_album(&mut self, album: &AlbumSummary) {
        self.album_tracks = self
            .lib
            .album_tracks(&album.album, &album.artist, 5_000)
            .unwrap_or_default();
        self.set_view(View::Album {
            album: album.album.clone(),
            artist: album.artist.clone(),
        });
    }

    fn refresh_queue(&mut self) {
        let queue = self.player.as_ref().and_then(|player| player.queue().ok());
        if let Some(queue) = queue {
            self.queue_cache = queue;
        }
    }

    fn poll_player(&mut self) {
        if self.last_poll.elapsed() < Duration::from_millis(180) {
            return;
        }
        self.last_poll = Instant::now();

        let result = match &self.player {
            Some(player) => Some(player.status()),
            None => None,
        };

        match result {
            Some(Ok(status)) => {
                let changed = self.current_id() != status.current.as_ref().map(|item| item.id);
                if changed {
                    self.seek_preview = None;
                }
                let total_changed = self.status.as_ref().map(|s| s.total) != Some(status.total);
                if let Some(error) = status.error.clone() {
                    if self.last_error_seen.as_deref() != Some(error.as_str()) {
                        self.last_error_seen = Some(error.clone());
                        self.notify(format!("Skipped a file: {error}"));
                    }
                }
                self.status = Some(status);
                self.status_at = Instant::now();
                self.sync_discord(false);
                if total_changed {
                    self.refresh_queue();
                }
            }
            Some(Err(err)) => {
                self.player_error = Some(format!("{err:#}"));
                self.player = None;
                self.status = None;
            }
            None => {}
        }
    }

    fn sync_discord(&mut self, force: bool) {
        let Some(status) = &self.status else {
            if self.last_discord_state.take().is_some() {
                let _ = self.discord_tx.send(DiscordCmd::Clear);
            }
            return;
        };
        let Some(item) = &status.current else {
            if self.last_discord_state.take().is_some() {
                let _ = self.discord_tx.send(DiscordCmd::Clear);
            }
            return;
        };
        if status.finished {
            if self.last_discord_state.take().is_some() {
                let _ = self.discord_tx.send(DiscordCmd::Clear);
            }
            return;
        }

        let key = (item.id, status.paused);
        if !force && self.last_discord_state == Some(key) {
            return;
        }
        self.last_discord_state = Some(key);

        let _ = self.discord_tx.send(DiscordCmd::Update(PresenceState {
            title: item.title.clone(),
            artist: item.artist.clone(),
            album: item.album.clone(),
            paused: status.paused,
            elapsed_secs: status.elapsed.as_secs(),
            duration_secs: item.duration.as_secs(),
        }));
    }

    /// Drains transport commands coming from the Windows media flyout and
    /// media keys. Returns `true` when the player was given a command so the
    /// UI can repaint as soon as the new state is available.
    fn poll_media_events(&mut self) -> bool {
        let events: Vec<MediaEvent> = match &self.media_controls {
            Some(controls) => controls.events().collect(),
            None => return false,
        };
        if events.is_empty() {
            return false;
        }
        for event in events {
            match event {
                MediaEvent::Play => self.cmd(Cmd::Play),
                MediaEvent::Pause => self.cmd(Cmd::Pause),
                MediaEvent::Toggle => self.toggle(),
                MediaEvent::Next => self.cmd(Cmd::Next),
                MediaEvent::Previous => self.cmd(Cmd::Prev),
                MediaEvent::SeekMs(ms) => {
                    self.cmd(Cmd::Seek(Duration::from_millis(ms)));
                    if let Some(status) = &mut self.status {
                        status.elapsed = Duration::from_millis(ms);
                        status.finished = false;
                    }
                    self.seek_preview = None;
                    self.media_last_position_ms = Some(ms);
                    self.media_last_position_at = Some(Instant::now());
                    if let Some(controls) = &self.media_controls {
                        let duration_ms = self
                            .status
                            .as_ref()
                            .and_then(|status| status.current.as_ref())
                            .map(|item| item.duration.as_millis() as u64)
                            .unwrap_or(0);
                        controls.send(MediaUpdate::Timeline {
                            position_ms: ms,
                            duration_ms,
                        });
                    }
                }
            }
        }
        // Make the next poll read the player state shortly instead of waiting
        // for the regular polling interval, without racing the player thread
        // that is still applying the command.
        self.last_poll = Instant::now()
            .checked_sub(Duration::from_millis(160))
            .unwrap_or_else(Instant::now);
        true
    }

    /// Pushes the current track, playback state and timeline to the Windows
    /// media session (media flyout + hardware media keys).
    fn sync_media_controls(&mut self) {
        let Some(controls) = &self.media_controls else {
            return;
        };

        let current = self.status.as_ref().and_then(|status| {
            let item = status.current.as_ref()?;
            let state = if status.finished {
                MediaState::Stopped
            } else if status.paused {
                MediaState::Paused
            } else {
                MediaState::Playing
            };
            Some((status, item, state))
        });

        let Some((_status, item, state)) = current else {
            if self.media_last_track.take().is_some() {
                controls.send(MediaUpdate::Clear);
                self.media_last_state = None;
                self.media_last_position_ms = None;
                self.media_last_position_at = None;
            }
            return;
        };

        let duration_ms = item.duration.as_millis() as u64;
        let position_ms = (self.playback_position() * 1000.0).max(0.0) as u64;
        let now = Instant::now();

        if self.media_last_track != Some(item.id) {
            self.media_last_track = Some(item.id);
            self.media_last_state = Some(state);
            self.media_last_position_ms = Some(position_ms);
            self.media_last_position_at = Some(now);
            controls.send(MediaUpdate::NowPlaying {
                title: item.title.clone(),
                artist: item.artist.clone(),
                album: item.album.clone(),
                path: item.path.clone(),
                playing: state == MediaState::Playing,
                duration_ms,
                position_ms,
            });
            return;
        }

        if self.media_last_state != Some(state) {
            self.media_last_state = Some(state);
            self.media_last_position_at = Some(now);
            controls.send(MediaUpdate::Playback {
                playing: state == MediaState::Playing,
            });
        }

        // The flyout only needs a timeline refresh about once a second; while
        // paused, send it only if the position actually jumped (seeking).
        let elapsed = self
            .media_last_position_at
            .map(|at| now.duration_since(at))
            .unwrap_or_default();
        let moved = self
            .media_last_position_ms
            .map(|previous| previous.abs_diff(position_ms))
            .unwrap_or(u64::MAX);
        let due = if state == MediaState::Playing {
            elapsed >= Duration::from_secs(1)
        } else {
            moved >= 500
        };
        if due || moved >= 2000 {
            self.media_last_position_ms = Some(position_ms);
            self.media_last_position_at = Some(now);
            controls.send(MediaUpdate::Timeline {
                position_ms,
                duration_ms,
            });
        }
    }

    fn poll_art(&mut self, ctx: &egui::Context) {
        while let Ok(result) = self.art_rx.try_recv() {
            self.art_pending.remove(&result.key);
            match result.image {
                Some(image) => {
                    let texture = ctx.load_texture(
                        format!("cover:{}", result.key),
                        image,
                        egui::TextureOptions::LINEAR,
                    );
                    self.art.insert(result.key.clone(), texture);
                    self.art_order.push(result.key);
                }
                None => {
                    self.art_missing.insert(result.key);
                }
            }
        }

        // Keep the texture cache bounded without flickering the current view:
        // only evict when it grows well past a screenful of covers.
        while self.art.len() > 400 {
            let Some(oldest) = self.art_order.first().cloned() else {
                break;
            };
            self.art_order.remove(0);
            if self.art_order.iter().any(|key| key == &oldest) {
                continue;
            }
            self.art.remove(&oldest);
        }
    }

    fn poll_lyrics(&mut self) {
        let mut found = Vec::new();
        while let Ok((key, outcome)) = self.lyrics_rx.try_recv() {
            let state = match outcome {
                LyricsOutcome::Found(lyrics) => {
                    found.push(key.clone());
                    LyricsState::Found(lyrics)
                }
                LyricsOutcome::NotFound => LyricsState::NotFound,
                LyricsOutcome::Error(err) => LyricsState::Error(err),
            };
            self.lyrics.insert(key, state);
        }
        if found
            .iter()
            .any(|key| self.lyrics_key.as_deref() == Some(key.as_str()))
        {
            self.ensure_romanize_for_current();
        }
    }

    fn sync_lyrics(&mut self) {
        let Some(item) = self.current_item() else {
            return;
        };
        let key = lyrics::cache_key(&item.title, &item.artist, &item.album, item.duration);
        if self.lyrics_key.as_deref() == Some(key.as_str()) {
            return;
        }
        self.lyrics_key = Some(key.clone());
        self.last_lyric_line = usize::MAX;
        if self.lyrics.contains_key(&key) {
            self.ensure_romanize_for_current();
            return;
        }

        self.lyrics.insert(key.clone(), LyricsState::Loading);
        let _ = self.lyrics_tx.send(LyricsRequest {
            key,
            title: item.title,
            artist: item.artist,
            album: item.album,
            duration: item.duration,
            force: false,
            allow_network: self.settings.lyrics_online,
        });
    }

    fn retry_lyrics(&mut self) {
        let Some(item) = self.current_item() else {
            return;
        };
        let key = self
            .lyrics_key
            .clone()
            .unwrap_or_else(|| lyrics::cache_key(&item.title, &item.artist, &item.album, item.duration));
        self.lyrics.insert(key.clone(), LyricsState::Loading);
        self.last_lyric_line = usize::MAX;
        let _ = self.lyrics_tx.send(LyricsRequest {
            key,
            title: item.title,
            artist: item.artist,
            album: item.album,
            duration: item.duration,
            force: true,
            allow_network: self.settings.lyrics_online,
        });
    }

    fn poll_scan(&mut self) {
        let result = self.scan_rx.as_ref().map(|rx| rx.try_recv());
        match result {
            Some(Ok(Ok(summary))) => {
                self.scan_rx = None;
                self.scanning = false;
                self.reload();
                self.notify(format!("Scan finished: {summary}"));
            }
            Some(Ok(Err(err))) => {
                self.scan_rx = None;
                self.scanning = false;
                self.notify(format!("Scan failed: {err}"));
            }
            Some(Err(TryRecvError::Disconnected)) => {
                self.scan_rx = None;
                self.scanning = false;
            }
            _ => {}
        }
    }

    fn ensure_art(&mut self, key: &str, path: &PathBuf) {
        if self.art.contains_key(key)
            || self.art_pending.contains(key)
            || self.art_missing.contains(key)
        {
            return;
        }
        let request = ArtRequest {
            key: key.to_owned(),
            path: path.clone(),
        };
        if self.art_tx.send(request).is_ok() {
            self.art_pending.insert(key.to_owned());
        }
    }

    fn request_art(&mut self, requests: Vec<(String, PathBuf)>) {
        for (key, path) in requests {
            self.ensure_art(&key, &path);
        }
    }

    fn art_texture(&self, key: &str) -> Option<TextureHandle> {
        self.art.get(key).cloned()
    }

    fn cmd(&mut self, command: Cmd) {
        if let Some(player) = &self.player {
            if let Err(err) = player.send(command) {
                self.notify(format!("{err:#}"));
                return;
            }
            self.refresh_at = Some(Instant::now() + Duration::from_millis(700));
        }
    }

    fn load_queue(&mut self, items: Vec<QueueItem>, start: usize) {
        self.active_playlist_name = None;
        self.load_queue_inner(items, start);
    }

    fn load_playlist_queue(
        &mut self,
        items: Vec<QueueItem>,
        start: usize,
        playlist_name: &str,
    ) {
        self.active_playlist_name = Some(playlist_name.to_string());
        self.load_queue_inner(items, start);
    }

    fn load_queue_inner(&mut self, items: Vec<QueueItem>, start: usize) {
        let result = self
            .player
            .as_ref()
            .map(|player| player.load_at(items, start));
        match result {
            Some(Ok(_)) => self.refresh_queue(),
            Some(Err(err)) => self.notify(format!("Playback failed: {err:#}")),
            None => {
                let message = self
                    .player_error
                    .clone()
                    .unwrap_or_else(|| "No audio output is available".to_string());
                self.notify(message);
            }
        }
    }

    fn play_list(&mut self, tracks: &[Track], start: usize) {
        let items: Vec<QueueItem> = tracks.iter().map(QueueItem::from).collect();
        self.load_queue(items, start);
    }

    fn play_queue(&mut self, index: usize) {
        let items = self.queue_cache.clone();
        self.load_queue(items, index);
    }

    fn toggle(&mut self) {
        self.cmd(Cmd::Toggle);
    }

    fn pick_folder(&mut self) {
        if let Some(folder) = rfd::FileDialog::new()
            .set_title("Add a music folder")
            .pick_folder()
        {
            self.add_library_folder(folder);
        }
    }

    /// Adds another music folder to the sources and rescans everything so
    /// tracks from every folder live in one library.
    fn add_library_folder(&mut self, folder: PathBuf) {
        if !self.settings.add_library_folder(folder.clone()) {
            self.notify("That folder is already one of your music sources");
            return;
        }
        let _ = self.settings.save(&crate::config::settings_path());
        self.notify(format!("Added music folder: {}", folder.display()));
        self.start_scan_all();
    }

    /// Removes a music source and its indexed tracks. Audio files on disk are
    /// left untouched.
    fn remove_library_folder(&mut self, folder: PathBuf) {
        if !self.settings.remove_library_folder(&folder) {
            return;
        }
        let root = crate::library::normalize_root(&folder);
        match self.lib.remove_root(&root.to_string_lossy()) {
            Ok(removed) => {
                let _ = self.settings.save(&crate::config::settings_path());
                self.reload();
                self.notify(format!(
                    "Removed source {} ({} indexed track(s)); files on disk were kept",
                    folder.display(),
                    removed
                ));
            }
            Err(err) => self.notify(format!("Could not remove that folder: {err:#}")),
        }
    }

    /// Rescans every configured music folder, pruning tracks that disappeared.
    fn start_scan_all(&mut self) {
        if self.scanning {
            self.notify("A scan is already running");
            return;
        }
        let roots = self.settings.library_roots();
        if roots.is_empty() {
            self.notify("Add a music folder first");
            return;
        }
        let _ = self.settings.save(&crate::config::settings_path());
        let db_path = self.db_path.clone();
        let (tx, rx) = channel();
        self.scan_rx = Some(rx);
        self.scanning = true;

        std::thread::spawn(move || {
            let result = Library::open(&db_path)
                .and_then(|lib| crate::library::scan(&lib, &roots, true))
                .map(|report| report.summary())
                .map_err(|err| format!("{err:#}"));
            let _ = tx.send(result);
        });
    }

    fn handle_keys(&mut self, ctx: &egui::Context) {
        if ctx.memory(|memory| memory.focused().is_some()) {
            return;
        }
        if ctx.input(|input| input.key_pressed(egui::Key::Space)) {
            self.toggle();
        }
        if ctx.input(|input| input.modifiers.ctrl && input.key_pressed(egui::Key::ArrowRight)) {
            self.cmd(Cmd::Next);
        }
        if ctx.input(|input| input.modifiers.ctrl && input.key_pressed(egui::Key::ArrowLeft)) {
            self.cmd(Cmd::Prev);
        }
        if ctx.input(|input| input.key_pressed(egui::Key::L)) {
            if matches!(self.view, View::Lyrics) {
                self.go_back();
            } else {
                self.set_view(View::Lyrics);
            }
        }
    }

    fn top_bar(&mut self, ctx: &egui::Context) {
        let theme = self.theme.clone();
        egui::TopBottomPanel::top("top_bar")
            .exact_height(64.0)
            .frame(
                egui::Frame::none()
                    .fill(theme.bg())
                    .inner_margin(egui::Margin::symmetric(32.0, 14.0)),
            )
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    let can_back = self.history_pos > 0;
                    let can_forward = self.history_pos + 1 < self.history.len();

                    if circle_icon_button(ui, &theme, Icon::ChevronLeft, 32.0, can_back, "Back")
                        .clicked()
                        && can_back
                    {
                        self.go_back();
                    }
                    if circle_icon_button(
                        ui,
                        &theme,
                        Icon::ChevronRight,
                        32.0,
                        can_forward,
                        "Forward",
                    )
                    .clicked()
                        && can_forward
                    {
                        self.go_forward();
                    }

                    ui.add_space(12.0);

                    let search_frame = egui::Frame::none()
                        .fill(theme.surface_alt())
                        .rounding(Rounding::same(999.0))
                        .inner_margin(egui::Margin::symmetric(14.0, 0.0))
                        .show(ui, |ui| {
                            ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                                ui.set_height(36.0);
                                let (rect, _) =
                                    ui.allocate_exact_size(Vec2::new(18.0, 18.0), Sense::hover());
                                paint_icon(
                                    ui.painter(),
                                    rect,
                                    Icon::Search,
                                    theme.muted_color(),
                                );
                                ui.add_space(4.0);
                                let response = ui.add_sized(
                                    [268.0, 24.0],
                                    egui::TextEdit::singleline(&mut self.search)
                                        .hint_text("What do you want to play?")
                                        .vertical_align(Align::Center)
                                        .frame(false),
                                );
                                if response.changed() {
                                    self.set_view(View::Search);
                                }
                            });
                        });
                    if theme.is_liquid_glass() {
                        paint_glass_rim(
                            ui.painter(),
                            search_frame.response.rect,
                            18.0,
                            theme.is_light(),
                        );
                    }

                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        let (rect, response) =
                            ui.allocate_exact_size(Vec2::splat(34.0), Sense::click());
                        let center = rect.center();
                        match &self.avatar_texture {
                            Some(texture) => {
                                let image_rect = Rect::from_center_size(center, Vec2::splat(32.0));
                                ui.put(
                                    image_rect,
                                    egui::Image::new(texture)
                                        .fit_to_exact_size(Vec2::splat(32.0))
                                        .rounding(Rounding::same(16.0)),
                                );
                            }
                            None => {
                                ui.painter()
                                    .circle_filled(center, 16.0, theme.surface_alt());
                                ui.painter().text(
                                    center,
                                    Align2::CENTER_CENTER,
                                    "S",
                                    FontId::new(
                                        theme.scale(13.0),
                                        crate::fonts::heading_family(),
                                    ),
                                    theme.text_color(),
                                );
                            }
                        }
                        if response.hovered() {
                            ui.painter()
                                .circle_stroke(center, 16.5, Stroke::new(1.4_f32, theme.accent()));
                        }
                        let response = response.on_hover_text("Profile & settings");
                        if response.clicked() {
                            self.profile_open = true;
                        }
                        ui.add_space(8.0);
                        if pill_button(ui, &theme, "Theme", false).clicked() {
                            self.theme_open = true;
                        }
                        ui.add_space(4.0);
                        if pill_button(ui, &theme, "Add folder", true).clicked() {
                            self.pick_folder();
                        }
                        if self.scanning {
                            ui.spinner();
                        }
                    });
                });
            });
    }

    fn canvas_panel(&mut self, ctx: &egui::Context) {
        if !self.canvas_open {
            return;
        }
        let Some(item) = self.current_item() else {
            return;
        };

        let theme = self.theme.clone();
        let art_key = item.path.to_string_lossy().into_owned();
        self.ensure_art(&art_key, &item.path);
        let texture = self.art_texture(&art_key);

        let header_title = if let Some(pl) = &self.active_playlist_name {
            pl.clone()
        } else if !item.album.trim().is_empty() {
            item.album.clone()
        } else {
            "Now Playing".to_string()
        };

        let elapsed_ms = self
            .status
            .as_ref()
            .map(|s| s.elapsed.as_millis() as u64)
            .unwrap_or(0);
        let lyrics_state = self
            .lyrics_key
            .as_ref()
            .and_then(|k| self.lyrics.get(k))
            .cloned();

        egui::SidePanel::right("canvas_panel")
            .exact_width(304.0)
            .resizable(false)
            .frame(
                egui::Frame::none()
                    .fill(theme.panel())
                    .inner_margin(egui::Margin::symmetric(14.0, 12.0)),
            )
            .show(ctx, |ui| {
                // Header: current playlist / album + close button
                ui.horizontal(|ui| {
                    ui.add(
                        egui::Label::new(strong(
                            &header_title,
                            theme.scale(14.0),
                            theme.text_color(),
                        ))
                        .truncate(),
                    );
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        let (rect, resp) =
                            ui.allocate_exact_size(Vec2::splat(24.0), Sense::click());
                        let col = if resp.hovered() {
                            theme.text_color()
                        } else {
                            theme.muted_color()
                        };
                        ui.painter().text(
                            rect.center(),
                            Align2::CENTER_CENTER,
                            "×",
                            FontId::proportional(theme.scale(16.0)),
                            col,
                        );
                        if resp
                            .on_hover_text("Close Canvas")
                            .on_hover_cursor(egui::CursorIcon::PointingHand)
                            .clicked()
                        {
                            self.canvas_open = false;
                        }
                    });
                });

                ui.add_space(10.0);

                ScrollArea::vertical()
                    .id_salt("canvas_scroll")
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        // 1:1 Album cover
                        let cover_size = ui.available_width().min(272.0);
                        let (cover_rect, _) =
                            ui.allocate_exact_size(Vec2::splat(cover_size), Sense::hover());
                        if let Some(tex) = &texture {
                            ui.put(
                                cover_rect,
                                egui::Image::new(tex)
                                    .fit_to_exact_size(Vec2::splat(cover_size))
                                    .rounding(Rounding::same(12.0)),
                            );
                        } else {
                            ui.painter().rect_filled(
                                cover_rect,
                                Rounding::same(12.0),
                                placeholder_color(&theme, &item.album),
                            );
                            ui.painter().text(
                                cover_rect.center(),
                                Align2::CENTER_CENTER,
                                item.title
                                    .chars()
                                    .next()
                                    .unwrap_or('S')
                                    .to_uppercase()
                                    .to_string(),
                                FontId::new(
                                    theme.scale(42.0),
                                    crate::fonts::heading_family(),
                                ),
                                theme.text_color(),
                            );
                        }

                        ui.add_space(12.0);
                        ui.label(strong(&item.title, theme.scale(17.0), theme.text_color()));
                        ui.add_space(2.0);
                        ui.label(
                            RichText::new(&item.artist)
                                .size(theme.scale(12.5))
                                .color(theme.muted_color()),
                        );
                        if let Some(pl) = &self.active_playlist_name {
                            ui.add_space(2.0);
                            ui.label(
                                RichText::new(format!("Playing from {pl}"))
                                    .size(theme.scale(11.0))
                                    .color(theme.accent()),
                            );
                        }

                        ui.add_space(14.0);

                        // Lyrics card matching current theme
                        let is_full_lyrics = matches!(self.view, View::Lyrics);
                        let mut expand_clicked = false;
                        let mut minimize_clicked = false;

                        let lyrics_card = egui::Frame::none()
                            .fill(theme.surface())
                            .rounding(Rounding::same(12.0))
                            .inner_margin(egui::Margin::same(14.0))
                            .show(ui, |ui| {
                                ui.horizontal(|ui| {
                                    ui.label(strong(
                                        "Lyrics",
                                        theme.scale(13.5),
                                        theme.text_color(),
                                    ));
                                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                        if is_full_lyrics {
                                            if small_action(ui, &theme, "Minimize").clicked() {
                                                minimize_clicked = true;
                                            }
                                        } else if small_action(ui, &theme, "Expand").clicked() {
                                            expand_clicked = true;
                                        }
                                    });
                                });

                                if is_full_lyrics {
                                    return;
                                }
                                ui.add_space(8.0);

                                match &lyrics_state {
                                    Some(LyricsState::Found(lyrics)) => {
                                        if lyrics.instrumental {
                                            ui.label(
                                                RichText::new("Instrumental")
                                                    .size(theme.scale(13.0))
                                                    .color(theme.muted_color()),
                                            );
                                        } else if lyrics.synced && !lyrics.lines.is_empty() {
                                            let active_idx = lyrics
                                                .lines
                                                .iter()
                                                .rposition(|l| l.at_ms <= elapsed_ms)
                                                .unwrap_or(0);
                                            let start = active_idx.saturating_sub(1);
                                            let end = (active_idx + 5).min(lyrics.lines.len());
                                            for (i, line) in
                                                lyrics.lines[start..end].iter().enumerate()
                                            {
                                                let idx = start + i;
                                                let is_active = idx == active_idx;
                                                let color = if is_active {
                                                    theme.text_color()
                                                } else {
                                                    theme.muted_color()
                                                };
                                                let mut text = RichText::new(&line.text)
                                                    .size(theme.scale(if is_active {
                                                        14.5
                                                    } else {
                                                        12.5
                                                    }))
                                                    .color(color);
                                                if is_active {
                                                    text = text.strong();
                                                }
                                                ui.label(text);
                                                if is_active && self.settings.romaji {
                                                    if let Some(rom) = self.romaji.get(&line.text) {
                                                        if !rom.trim().is_empty() {
                                                            ui.label(
                                                                RichText::new(rom)
                                                                    .size(theme.scale(11.5))
                                                                    .color(theme.accent()),
                                                            );
                                                        }
                                                    }
                                                }
                                                ui.add_space(4.0);
                                            }
                                        } else if !lyrics.plain.is_empty() {
                                            for line in lyrics.plain.iter().take(12) {
                                                ui.label(
                                                    RichText::new(line)
                                                        .size(theme.scale(12.5))
                                                        .color(theme.text_color()),
                                                );
                                                ui.add_space(2.0);
                                            }
                                        } else {
                                            ui.label(
                                                RichText::new("No lyrics available.")
                                                    .size(theme.scale(12.0))
                                                    .color(theme.muted_color()),
                                            );
                                        }
                                    }
                                    Some(LyricsState::Loading) => {
                                        ui.label(
                                            RichText::new("Searching for lyrics...")
                                                .size(theme.scale(12.0))
                                                .color(theme.muted_color()),
                                        );
                                    }
                                    _ => {
                                        ui.label(
                                            RichText::new("No lyrics available for this track.")
                                                .size(theme.scale(12.0))
                                                .color(theme.muted_color()),
                                        );
                                    }
                                }
                            });
                        if expand_clicked {
                            self.expand_lyrics_from_canvas();
                        }
                        if minimize_clicked {
                            self.minimize_lyrics_to_canvas();
                        }
                        if theme.is_liquid_glass() {
                            paint_glass_rim(
                                ui.painter(),
                                lyrics_card.response.rect,
                                12.0,
                                theme.is_light(),
                            );
                        }
                        ui.add_space(12.0);
                    });
            });
    }

    fn side_bar(&mut self, ctx: &egui::Context) {
        let theme = self.theme.clone();
        egui::SidePanel::left("sidebar")
            .exact_width(SIDEBAR_WIDTH)
            .resizable(false)
            .frame(
                egui::Frame::none()
                    .fill(theme.panel())
                    .inner_margin(egui::Margin::symmetric(8.0, 8.0)),
            )
            .show(ctx, |ui| {
                let nav_card = egui::Frame::none()
                    .fill(theme.surface())
                    .rounding(Rounding::same(14.0))
                    .inner_margin(egui::Margin::symmetric(10.0, 10.0))
                    .show(ui, |ui| {
                        ui.horizontal(|ui| {
                            let (rect, _) = ui
                                .allocate_exact_size(Vec2::splat(24.0), Sense::hover());
                            ui.put(
                                Rect::from_center_size(rect.center(), Vec2::splat(24.0)),
                                egui::Image::new(&self.app_logo_texture)
                                    .fit_to_exact_size(Vec2::splat(24.0))
                                    .rounding(Rounding::same(5.0)),
                            );
                            ui.add_space(6.0);
                            ui.label(strong(
                                "Synthism",
                                theme.scale(17.0),
                                theme.text_color(),
                            ));
                        });
                        ui.add_space(8.0);
                        if nav_row(
                            ui,
                            &theme,
                            Icon::Home,
                            "Home",
                            matches!(self.view, View::Home),
                            None,
                        ) {
                            self.set_view(View::Home);
                        }
                        if nav_row(
                            ui,
                            &theme,
                            Icon::Search,
                            "Search",
                            matches!(self.view, View::Search),
                            None,
                        ) {
                            self.set_view(View::Search);
                        }
                        if nav_row(
                            ui,
                            &theme,
                            Icon::Download,
                            "Download",
                            matches!(self.view, View::Download),
                            None,
                        ) {
                            self.set_view(View::Download);
                        }
                    });
                if theme.is_liquid_glass() {
                    paint_glass_rim(ui.painter(), nav_card.response.rect, 14.0, theme.is_light());
                }

                ui.add_space(8.0);

                let nav_card = egui::Frame::none()
                    .fill(theme.surface())
                    .rounding(Rounding::same(14.0))
                    .inner_margin(egui::Margin::symmetric(10.0, 10.0))
                    .show(ui, |ui| {
                        ui.set_min_height((ui.available_height() - 4.0).max(0.0));
                        ui.horizontal(|ui| {
                            let (rect, _) =
                                ui.allocate_exact_size(Vec2::splat(18.0), Sense::hover());
                            paint_icon(
                                ui.painter(),
                                rect,
                                Icon::Library,
                                theme.muted_color(),
                            );
                            ui.add_space(2.0);
                            ui.label(strong(
                                "Your Library",
                                theme.scale(15.0),
                                theme.text_color(),
                            ));
                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                if icon_button(
                                    ui,
                                    &theme,
                                    Icon::Plus,
                                    26.0,
                                    false,
                                    "Scan a folder",
                                )
                                .clicked()
                                {
                                    self.pick_folder();
                                }
                            });
                        });
                        ui.add_space(6.0);

                        let footer = 58.0;
                        let list_height = (ui.available_height() - footer).max(120.0);
                        ScrollArea::vertical()
                            .id_salt("library_scroll")
                            .max_height(list_height)
                            .auto_shrink([false, false])
                            .show(ui, |ui| {
                                egui::Frame::none()
                                    .inner_margin(egui::Margin {
                                        right: 14.0,
                                        ..Default::default()
                                    })
                                    .show(ui, |ui| {
                                let album_count = self.albums.len().to_string();
                                let artist_count = self.artists.len().to_string();
                                let track_count = self.tracks.len().to_string();
                                let queue_count = self.queue_cache.len().to_string();

                                if nav_row(
                                    ui,
                                    &theme,
                                    Icon::Music,
                                    "Albums",
                                    matches!(self.view, View::Albums),
                                    Some(album_count),
                                ) {
                                    self.set_view(View::Albums);
                                }
                                if nav_row(
                                    ui,
                                    &theme,
                                    Icon::Mic,
                                    "Artists",
                                    matches!(self.view, View::Artists),
                                    Some(artist_count),
                                ) {
                                    self.set_view(View::Artists);
                                }
                                if nav_row(
                                    ui,
                                    &theme,
                                    Icon::List,
                                    "Tracks",
                                    matches!(self.view, View::Tracks),
                                    Some(track_count),
                                ) {
                                    self.set_view(View::Tracks);
                                }
                                if nav_row(
                                    ui,
                                    &theme,
                                    Icon::Queue,
                                    "Queue",
                                    matches!(self.view, View::Queue),
                                    Some(queue_count),
                                ) {
                                    self.set_view(View::Queue);
                                }

                                ui.add_space(8.0);
                                divider(ui, &theme);
                                ui.add_space(8.0);
                                ui.horizontal(|ui| {
                                    ui.label(
                                        RichText::new("PLAYLISTS")
                                            .size(theme.scale(10.0))
                                            .color(theme.muted_color()),
                                    );
                                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                        if icon_button(
                                            ui,
                                            &theme,
                                            Icon::Plus,
                                            22.0,
                                            false,
                                            "Create playlist",
                                        )
                                        .clicked()
                                        {
                                            self.new_playlist_open = !self.new_playlist_open;
                                            self.new_playlist_name.clear();
                                        }
                                        ui.add_space(2.0);
                                        if icon_button(
                                            ui,
                                            &theme,
                                            Icon::Download,
                                            22.0,
                                            false,
                                            "Import Spotify playlist",
                                        )
                                        .clicked()
                                        {
                                            self.spotify_open = true;
                                        }
                                    });
                                });

                                if self.new_playlist_open {
                                    ui.add_space(4.0);
                                    let mut create_now = false;
                                    ui.horizontal(|ui| {
                                        let w = (ui.available_width() - 52.0).max(90.0);
                                        let resp = ui.add(
                                            egui::TextEdit::singleline(&mut self.new_playlist_name)
                                                .desired_width(w)
                                                .hint_text("Playlist name..."),
                                        );
                                        if resp.lost_focus()
                                            && ui.input(|i| i.key_pressed(egui::Key::Enter))
                                        {
                                            create_now = true;
                                        }
                                        if pill_button(ui, &theme, "Add", true).clicked() {
                                            create_now = true;
                                        }
                                    });
                                    if create_now {
                                        let name = self.new_playlist_name.trim().to_string();
                                        if let Ok(id) = self.lib.create_playlist(&name) {
                                            let final_name = if name.is_empty() {
                                                "New Playlist".to_string()
                                            } else {
                                                name
                                            };
                                            self.new_playlist_open = false;
                                            self.new_playlist_name.clear();
                                            self.reload();
                                            self.set_view(View::Playlist {
                                                id,
                                                name: final_name,
                                            });
                                        }
                                    }
                                }

                                ui.add_space(4.0);
                                let playlists = self.playlists.clone();
                                for pl in &playlists {
                                    let active = matches!(
                                        &self.view,
                                        View::Playlist { id, .. } if *id == pl.id
                                    );
                                    if nav_row(
                                        ui,
                                        &theme,
                                        Icon::List,
                                        &pl.name,
                                        active,
                                        Some(pl.tracks.to_string()),
                                    ) {
                                        self.set_view(View::Playlist {
                                            id: pl.id,
                                            name: pl.name.clone(),
                                        });
                                    }
                                }
                                if playlists.is_empty() && !self.new_playlist_open {
                                    ui.label(
                                        RichText::new("Click + to create a playlist.")
                                            .small()
                                            .color(theme.muted_color()),
                                    );
                                }

                                ui.add_space(8.0);
                                divider(ui, &theme);
                                ui.add_space(8.0);
                                ui.label(
                                    RichText::new("RECENTLY ADDED")
                                        .size(theme.scale(10.0))
                                        .color(theme.muted_color()),
                                );
                                ui.add_space(4.0);

                                let recent = self.recent.clone();
                                for album in &recent {
                                    if self.library_album_row(ui, album) {
                                        self.open_album(album);
                                    }
                                }
                                if recent.is_empty() {
                                    ui.label(
                                        RichText::new("Scan a folder to fill your library.")
                                            .small()
                                            .color(theme.muted_color()),
                                    );
                                }
                                    });
                            });

                        ui.with_layout(Layout::bottom_up(Align::LEFT), |ui| {
                            if let Some(stats) = &self.stats {
                                ui.label(
                                    RichText::new(format!(
                                        "{} songs · {} albums · {} artists",
                                        stats.tracks, stats.albums, stats.artists
                                    ))
                                    .size(theme.scale(10.5))
                                    .color(theme.muted_color()),
                                );
                            }
                            ui.add_space(2.0);
                            ui.label(
                                RichText::new(concat!("Synthism ", env!("CARGO_PKG_VERSION")))
                                    .size(theme.scale(10.5))
                                    .color(theme.muted_color()),
                            );
                        });
                    });
            });
    }

    fn player_bar(&mut self, ctx: &egui::Context) {
        let theme = self.theme.clone();
        let status = self.status.clone();

        egui::TopBottomPanel::bottom("player_bar")
            .exact_height(PLAYER_HEIGHT)
            .frame(
                egui::Frame::none()
                    .fill(theme.panel())
                    .inner_margin(egui::Margin::symmetric(16.0, 10.0)),
            )
            .show(ctx, |ui| {
                let current = status.as_ref().and_then(|s| s.current.clone());
                let elapsed = status
                    .as_ref()
                    .map(|s| s.elapsed.as_secs_f64())
                    .unwrap_or(0.0);
                let duration = current
                    .as_ref()
                    .map(|item| item.duration.as_secs_f64())
                    .unwrap_or(0.0);
                let playing = status
                    .as_ref()
                    .map(|s| !s.paused && !s.finished)
                    .unwrap_or(false);
                let repeat = status.as_ref().map(|s| s.repeat).unwrap_or_default();
                let shuffle = status.as_ref().map(|s| s.shuffle).unwrap_or(false);

                let bar_rect = ui.available_rect_before_wrap();
                let total_width = bar_rect.width();
                let left_width = (total_width * 0.27).clamp(200.0, 380.0);
                let right_width = (total_width * 0.22).clamp(170.0, 260.0);
                let mid_width = (total_width - left_width - right_width - 24.0)
                    .clamp(200.0, 560.0);
                let inner_height = PLAYER_HEIGHT - 20.0;
                let mid_center = bar_rect.center().x;

                let left_rect = Rect::from_min_size(
                    bar_rect.min,
                    Vec2::new(left_width, inner_height),
                );
                let mid_rect = Rect::from_center_size(
                    egui::pos2(mid_center, bar_rect.min.y + inner_height / 2.0),
                    Vec2::new(mid_width, inner_height),
                );
                let right_rect = Rect::from_min_size(
                    egui::pos2(bar_rect.right() - right_width, bar_rect.min.y),
                    Vec2::new(right_width, inner_height),
                );

                {
                    ui.allocate_new_ui(
                        egui::UiBuilder::new()
                            .max_rect(left_rect)
                            .layout(Layout::left_to_right(Align::Center)),
                        |ui| {
                            let mut texture = None;
                            let mut seed = String::from("Synthism");
                            if let Some(item) = &current {
                                let key = item.path.to_string_lossy().into_owned();
                                self.ensure_art(&key, &item.path);
                                texture = self.art_texture(&key);
                                seed = item.title.clone();
                            }

                            let (cover_rect, _) =
                                ui.allocate_exact_size(Vec2::splat(54.0), Sense::hover());
                            draw_cover(
                                ui,
                                &theme,
                                cover_rect,
                                &seed,
                                texture.as_ref(),
                                Rounding::same(4.0),
                            );
                            ui.add_space(10.0);
                            ui.allocate_ui_with_layout(
                                Vec2::new((left_width - 78.0).max(0.0), 46.0),
                                Layout::top_down(Align::LEFT),
                                |ui| match &current {
                                    Some(item) => {
                                        ui.add(
                                            egui::Label::new(
                                                RichText::new(&item.title)
                                                    .size(theme.scale(14.0))
                                                    .color(theme.text_color()),
                                            )
                                            .truncate(),
                                        );
                                        ui.add(
                                            egui::Label::new(
                                                RichText::new(&item.artist)
                                                    .size(theme.scale(11.5))
                                                    .color(theme.muted_color()),
                                            )
                                            .truncate(),
                                        );
                                    }
                                    None => {
                                        ui.label(
                                            RichText::new("Nothing playing")
                                                .size(theme.scale(13.5))
                                                .color(theme.text_color()),
                                        );
                                        ui.label(
                                            RichText::new("Pick a track to start")
                                                .size(theme.scale(11.0))
                                                .color(theme.muted_color()),
                                        );
                                    }
                                },
                            );
                        },
                    );

                    ui.allocate_new_ui(
                        egui::UiBuilder::new()
                            .max_rect(mid_rect)
                            .layout(Layout::top_down(Align::Center)),
                        |ui| {
                            // 30 (shuffle) + 10 + 34 (prev) + 10 + 40 (play) + 10 + 34 (next) + 10 + 30 (repeat) = 208
                            let controls_w = 208.0_f32;
                            ui.horizontal(|ui| {
                                ui.spacing_mut().item_spacing.x = 0.0;
                                ui.add_space(((mid_width - controls_w) / 2.0).max(0.0));
                                if shuffle_button(ui, &theme, shuffle).clicked() {
                                    self.cmd(Cmd::ToggleShuffle);
                                }
                                ui.add_space(10.0);
                                if step_button(ui, &theme, false).clicked() {
                                    self.cmd(Cmd::Prev);
                                }
                                ui.add_space(10.0);
                                if play_circle(ui, &theme, playing, 40.0).clicked() {
                                    self.cmd(Cmd::Toggle);
                                }
                                ui.add_space(10.0);
                                if step_button(ui, &theme, true).clicked() {
                                    self.cmd(Cmd::Next);
                                }
                                ui.add_space(10.0);
                                if repeat_button(ui, &theme, repeat).clicked() {
                                    self.cmd(Cmd::CycleRepeat);
                                }
                            });
                            ui.add_space(2.0);
                            ui.horizontal(|ui| {
                                ui.spacing_mut().item_spacing.x = 0.0;
                                time_label(
                                    ui,
                                    &theme,
                                    format_duration(Duration::from_secs_f64(
                                        elapsed.clamp(0.0, duration.max(0.0)),
                                    )),
                                );
                                ui.add_space(8.0);
                                let width = (mid_width - 104.0).max(90.0);
                                if let Some(target) = seek_bar(
                                    ui,
                                    &theme,
                                    width,
                                    elapsed,
                                    duration,
                                    &mut self.seek_preview,
                                ) {
                                    self.cmd(Cmd::Seek(Duration::from_secs_f64(target)));
                                    if let Some(st) = &mut self.status {
                                        st.elapsed = Duration::from_secs_f64(target);
                                    }
                                    self.last_poll = Instant::now();
                                    self.sync_discord(true);
                                }
                                ui.add_space(8.0);
                                time_label(
                                    ui,
                                    &theme,
                                    format_duration(Duration::from_secs_f64(duration.max(0.0))),
                                );
                            });
                        },
                    );

                    ui.allocate_new_ui(
                        egui::UiBuilder::new()
                            .max_rect(right_rect)
                            .layout(Layout::right_to_left(Align::Center)),
                        |ui| {
                            let fullscreen =
                                ctx.input(|input| input.viewport().fullscreen.unwrap_or(false));
                            if icon_button(
                                ui,
                                &theme,
                                Icon::Fullscreen,
                                26.0,
                                fullscreen,
                                "Fullscreen",
                            )
                            .clicked()
                            {
                                ctx.send_viewport_cmd(egui::ViewportCommand::Fullscreen(
                                    !fullscreen,
                                ));
                            }
                            ui.add_space(6.0);

                            if let Some(value) =
                                volume_bar(ui, &theme, 92.0, self.volume)
                            {
                                self.volume = value;
                                self.cmd(Cmd::Volume(value));
                            }
                            ui.add_space(2.0);
                            let muted = self.volume <= 0.001;
                            if icon_button(
                                ui,
                                &theme,
                                if muted {
                                    Icon::VolumeMuted
                                } else {
                                    Icon::Volume
                                },
                                26.0,
                                false,
                                if muted { "Unmute" } else { "Mute" },
                            )
                            .clicked()
                            {
                                let value = if muted { 0.8 } else { 0.0 };
                                self.volume = value;
                                self.cmd(Cmd::Volume(value));
                            }
                            ui.add_space(4.0);
                            if icon_button(
                                ui,
                                &theme,
                                Icon::Queue,
                                26.0,
                                matches!(self.view, View::Queue),
                                "Queue",
                            )
                            .clicked()
                            {
                                self.set_view(View::Queue);
                            }
                            ui.add_space(4.0);
                            if icon_button(
                                ui,
                                &theme,
                                Icon::Canvas,
                                26.0,
                                self.canvas_open,
                                "Now Playing Canvas",
                            )
                            .clicked()
                            {
                                self.canvas_open = !self.canvas_open;
                            }
                            ui.add_space(4.0);
                            if icon_button(
                                ui,
                                &theme,
                                Icon::Mic,
                                26.0,
                                matches!(self.view, View::Lyrics),
                                "Lyrics",
                            )
                            .clicked()
                            {
                                if matches!(self.view, View::Lyrics) {
                                    self.go_back();
                                } else {
                                    self.set_view(View::Lyrics);
                                }
                            }
                        },
                    );
                }
            });
    }

    fn body(&mut self, ui: &mut Ui) {
        // The page frame reserves a 32px gutter on the right. Floating
        // scrollbars default to the content edge, where they overlap cards;
        // offset them into that gutter instead (without shrinking content).
        ui.spacing_mut().scroll.bar_outer_margin = -18.0;
        match self.view.clone() {
            View::Home => self.home_view(ui),
            View::Search => self.search_view(ui),
            View::Download => self.download_view(ui),
            View::Albums => self.albums_view(ui),
            View::Artists => self.artists_view(ui),
            View::Tracks => self.tracks_view(ui),
            View::Album { album, artist } => self.album_view(ui, &album, &artist),
            View::Playlist { id, name } => self.playlist_view(ui, id, &name),
            View::Queue => self.queue_view(ui),
            View::Lyrics => self.lyrics_view(ui),
        }
    }

    fn library_album_row(&mut self, ui: &mut Ui, album: &AlbumSummary) -> bool {
        let theme = self.theme.clone();
        let key = album
            .cover_path
            .as_ref()
            .map(|path| path.to_string_lossy().into_owned());
        if let (Some(key), Some(path)) = (&key, &album.cover_path) {
            self.ensure_art(key, path);
        }
        let texture = key.as_ref().and_then(|key| self.art_texture(key));
        library_album_row(ui, &theme, album, texture.as_ref())
    }

    fn home_view(&mut self, ui: &mut Ui) {
        let out = ScrollArea::vertical()
            .id_salt("home_scroll")
            .auto_shrink([false, false])
            .show(ui, |ui| self.home_content(ui));
        self.body_scroll_y = out.state.offset.y;
    }

    fn home_content(&mut self, ui: &mut Ui) {
        let theme = self.theme.clone();
        paint_gradient(
            ui,
            300.0,
            blend(theme.bg(), theme.accent(), 0.12),
            theme.bg(),
        );
        ui.add_space(2.0);
        let greeting = greeting_for_hour(chrono::Local::now().hour());
        ui.label(strong(
            match self.settings.greeting_name() {
                Some(name) => format!("{greeting}, {name}"),
                None => greeting.to_string(),
            },
            theme.scale(30.0),
            theme.text_color(),
        ));
        if let Some(stats) = &self.stats {
            ui.add_space(2.0);
            ui.label(
                RichText::new(format!(
                    "{} songs · {} albums · {} artists",
                    stats.tracks, stats.albums, stats.artists
                ))
                .size(theme.scale(12.0))
                .color(theme.muted_color()),
            );
        }
        ui.add_space(18.0);

        if self.tracks.is_empty() {
            empty_card(
                ui,
                &theme,
                "Your library is empty",
                "Choose a folder and Synthism will index every FLAC, MP3, Ogg, WAV and M4A file it finds.",
            );
            ui.add_space(14.0);
            if pill_button(ui, &theme, "Scan a folder", true).clicked() {
                self.pick_folder();
            }
            return;
        }

        let recent = self.recent.clone();
        self.quick_picks(ui, &recent);
        ui.add_space(26.0);

        ui.horizontal(|ui| {
            ui.label(strong(
                "Recently added",
                theme.scale(22.0),
                theme.text_color(),
            ));
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if ui
                    .link(
                        RichText::new("Show all")
                            .size(theme.scale(11.5))
                            .color(theme.muted_color()),
                    )
                    .clicked()
                {
                    self.set_view(View::Albums);
                }
            });
        });
        ui.add_space(10.0);
        self.album_grid(ui, &recent, 156.0);

        ui.add_space(26.0);
        ui.horizontal(|ui| {
            ui.label(strong(
                "Your tracks",
                theme.scale(22.0),
                theme.text_color(),
            ));
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if ui
                    .link(
                        RichText::new("Show all")
                            .size(theme.scale(11.5))
                            .color(theme.muted_color()),
                    )
                    .clicked()
                {
                    self.set_view(View::Tracks);
                }
            });
        });
        ui.add_space(6.0);

        let preview: Vec<Track> = self.tracks.iter().take(6).cloned().collect();
        let current_id = self.current_id();
        let playing = self.is_playing();
        let time = ui.input(|input| input.time);
        track_header(ui, &theme, false);
        let mut requests = Vec::new();
        let mut clicked = None;
        for (index, track) in preview.iter().enumerate() {
            let key = track.path.to_string_lossy();
            let texture = self.art.get(key.as_ref());
            if track_row(
                ui,
                &theme,
                track,
                index,
                Some(track.id) == current_id,
                playing,
                time,
                texture,
                ROW_HEIGHT,
                false,
                &mut requests,
            ) {
                clicked = Some(index);
            }
        }
        self.request_art(requests);
        if let Some(index) = clicked {
            self.play_list(&preview, index);
        }
        ui.add_space(28.0);
    }

    fn quick_picks(&mut self, ui: &mut Ui, albums: &[AlbumSummary]) {
        let picks: Vec<AlbumSummary> = albums.iter().take(6).cloned().collect();
        if picks.is_empty() {
            return;
        }
        let avail = ui.available_width();
        let cols = if avail >= 1000.0 {
            3
        } else if avail >= 640.0 {
            2
        } else {
            1
        };
        let gap = 10.0;
        let width = ((avail - gap * (cols as f32 - 1.0)) / cols as f32).max(170.0);

        let mut actions = Vec::new();
        for chunk in picks.chunks(cols) {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = gap;
                for album in chunk {
                    let action = self.quick_tile(ui, album, width);
                    if action != CardAction::None {
                        actions.push((album.clone(), action));
                    }
                }
            });
            ui.add_space(gap);
        }

        for (album, action) in actions {
            match action {
                CardAction::Open => self.open_album(&album),
                CardAction::Play => self.play_album(&album),
                CardAction::None => {}
            }
        }
    }

    fn quick_tile(&mut self, ui: &mut Ui, album: &AlbumSummary, width: f32) -> CardAction {
        let theme = self.theme.clone();
        let (rect, response) =
            ui.allocate_exact_size(Vec2::new(width, 64.0), Sense::click());
        let fill = if response.hovered() {
            theme.surface_alt()
        } else {
            theme.surface()
        };
        ui.painter()
            .rect_filled(rect, Rounding::same(6.0), fill);

        let cover_rect = Rect::from_min_size(rect.min + egui::vec2(4.0, 4.0), Vec2::splat(56.0));
        let key = album
            .cover_path
            .as_ref()
            .map(|path| path.to_string_lossy().into_owned());
        if ui.is_rect_visible(rect) {
            if let (Some(key), Some(path)) = (&key, &album.cover_path) {
                self.ensure_art(key, path);
            }
        }
        let texture = key.as_ref().and_then(|key| self.art_texture(key));
        draw_cover(
            ui,
            &theme,
            cover_rect,
            &album.album,
            texture.as_ref(),
            Rounding::same(4.0),
        );

        let text_x = cover_rect.right() + 12.0;
        let clip = Rect::from_min_max(
            egui::pos2(text_x, rect.top()),
            egui::pos2(rect.right() - 10.0, rect.bottom()),
        );
        ui.painter().with_clip_rect(clip).text(
            egui::pos2(text_x, rect.center().y),
            Align2::LEFT_CENTER,
            &album.album,
            FontId::new(theme.scale(14.0), crate::fonts::heading_family()),
            theme.text_color(),
        );

        if response.clicked() {
            CardAction::Open
        } else {
            CardAction::None
        }
    }

    fn album_grid(&mut self, ui: &mut Ui, albums: &[AlbumSummary], min_width: f32) {
        if albums.is_empty() {
            return;
        }
        let avail = ui.available_width();
        let gap = 16.0;
        let cols = (((avail + gap) / (min_width + gap)).floor() as usize).max(1);
        let card_width = ((avail - gap * (cols as f32 - 1.0)) / cols as f32).max(120.0);

        let mut actions = Vec::new();
        for chunk in albums.chunks(cols) {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = gap;
                for album in chunk {
                    let action = self.album_card(ui, album, card_width);
                    if action != CardAction::None {
                        actions.push((album.clone(), action));
                    }
                }
            });
            ui.add_space(gap);
        }

        for (album, action) in actions {
            match action {
                CardAction::Open => self.open_album(&album),
                CardAction::Play => self.play_album(&album),
                CardAction::None => {}
            }
        }
    }

    fn play_album(&mut self, album: &AlbumSummary) {
        if let Ok(tracks) = self.lib.album_tracks(&album.album, &album.artist, 5_000) {
            self.play_list(&tracks, 0);
        }
    }

    fn album_card(&mut self, ui: &mut Ui, album: &AlbumSummary, width: f32) -> CardAction {
        let theme = self.theme.clone();
        let height = width + 46.0;
        let (rect, response) = ui.allocate_exact_size(Vec2::new(width, height), Sense::click());
        // Test the pointer against the card rect rather than `response.hovered()`:
        // once the overlay Play button is registered on top, egui no longer
        // reports the card itself as hovered, which used to hide the button
        // (and drop its click) exactly when the pointer reached it.
        let hovered = ui.rect_contains_pointer(rect) || response.hovered();
        let fill = if hovered {
            theme.surface_alt()
        } else {
            theme.surface()
        };
        ui.painter().rect_filled(rect, Rounding::same(8.0), fill);

        let pad = 14.0;
        let cover_size = (width - pad * 2.0).max(20.0);
        let cover_rect =
            Rect::from_min_size(rect.min + egui::vec2(pad, pad), Vec2::splat(cover_size));
        let key = album
            .cover_path
            .as_ref()
            .map(|path| path.to_string_lossy().into_owned());
        if ui.is_rect_visible(rect) {
            if let (Some(key), Some(path)) = (&key, &album.cover_path) {
                self.ensure_art(key, path);
            }
        }
        let texture = key.as_ref().and_then(|key| self.art_texture(key));
        draw_cover(
            ui,
            &theme,
            cover_rect,
            &album.album,
            texture.as_ref(),
            Rounding::same(6.0),
        );

        let title_rect = Rect::from_min_max(
            egui::pos2(rect.left() + pad, cover_rect.bottom() + 9.0),
            egui::pos2(rect.right() - pad, rect.bottom() - 2.0),
        );
        let painter = ui.painter();
        painter.with_clip_rect(title_rect).text(
            egui::pos2(title_rect.left(), title_rect.top()),
            Align2::LEFT_TOP,
            &album.album,
            FontId::new(theme.scale(14.0), crate::fonts::heading_family()),
            theme.text_color(),
        );
        painter.with_clip_rect(title_rect).text(
            egui::pos2(title_rect.left(), title_rect.top() + 20.0),
            Align2::LEFT_TOP,
            &album.artist,
            FontId::proportional(theme.scale(11.5)),
            theme.muted_color(),
        );

        let mut action = CardAction::None;
        if hovered {
            let play_rect = Rect::from_center_size(
                cover_rect.right_bottom() + egui::vec2(-20.0, -20.0),
                Vec2::splat(40.0),
            );
            let play = ui.interact(
                play_rect,
                ui.make_persistent_id(("album-play", &album.album, &album.artist)),
                Sense::click(),
            );
            ui.painter()
                .circle_filled(play_rect.center(), 20.0, theme.accent());
            paint_play_triangle(
                ui.painter(),
                play_rect.center(),
                8.0,
                theme.accent_text_color(),
            );
            if play.clicked() {
                action = CardAction::Play;
            }
        }
        if action == CardAction::None && response.clicked() {
            action = CardAction::Open;
        }

        response.on_hover_cursor(egui::CursorIcon::PointingHand);
        action
    }

    fn albums_view(&mut self, ui: &mut Ui) {
        let theme = self.theme.clone();
        let out = ScrollArea::vertical()
            .id_salt("albums_scroll")
            .auto_shrink([false, false])
            .show(ui, |ui| {
                paint_gradient(
                    ui,
                    210.0,
                    blend(theme.bg(), theme.accent(), 0.10),
                    theme.bg(),
                );
                ui.add_space(2.0);
                ui.label(strong("Albums", theme.scale(34.0), theme.text_color()));
                ui.add_space(2.0);
                ui.label(
                    RichText::new(format!("{} albums in your library", self.albums.len()))
                        .size(theme.scale(12.0))
                        .color(theme.muted_color()),
                );
                ui.add_space(20.0);

                if self.albums.is_empty() {
                    empty_card(
                        ui,
                        &theme,
                        "No albums yet",
                        "Scan a folder to build your album wall.",
                    );
                    ui.add_space(12.0);
                    if pill_button(ui, &theme, "Scan a folder", true).clicked() {
                        self.pick_folder();
                    }
                    return;
                }

                let albums = self.albums.clone();
                self.album_grid(ui, &albums, 156.0);
                ui.add_space(26.0);
            });
        self.body_scroll_y = out.state.offset.y;
    }

    fn artists_view(&mut self, ui: &mut Ui) {
        let theme = self.theme.clone();
        let out = ScrollArea::vertical()
            .id_salt("artists_scroll")
            .auto_shrink([false, false])
            .show(ui, |ui| {
                paint_gradient(
                    ui,
                    210.0,
                    blend(theme.bg(), theme.accent(), 0.10),
                    theme.bg(),
                );
                ui.add_space(2.0);
                ui.label(strong("Artists", theme.scale(34.0), theme.text_color()));
                ui.add_space(2.0);
                ui.label(
                    RichText::new(format!("{} artists in your library", self.artists.len()))
                        .size(theme.scale(12.0))
                        .color(theme.muted_color()),
                );
                ui.add_space(20.0);

                if self.artists.is_empty() {
                    empty_card(
                        ui,
                        &theme,
                        "No artists yet",
                        "Scan a folder to see who is in your library.",
                    );
                    return;
                }

                let artists = self.artists.clone();
                let avail = ui.available_width();
                let gap = 16.0;
                let cols = (((avail + gap) / (150.0 + gap)).floor() as usize).max(1);
                let card_width = ((avail - gap * (cols as f32 - 1.0)) / cols as f32).max(110.0);
                let mut chosen = None;
                for chunk in artists.chunks(cols) {
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = gap;
                        for artist in chunk {
                            if artist_card(ui, &theme, artist, card_width) {
                                chosen = Some(artist.name.clone());
                            }
                        }
                    });
                    ui.add_space(gap);
                }
                if let Some(name) = chosen {
                    self.search = name;
                    self.set_view(View::Search);
                }
                ui.add_space(24.0);
            });
        self.body_scroll_y = out.state.offset.y;
    }

    fn tracks_view(&mut self, ui: &mut Ui) {
        let theme = self.theme.clone();
        let current_id = self.current_id();
        let playing = self.is_playing();
        let total_ms: i64 = self
            .tracks
            .iter()
            .map(|track| track.duration_ms as i64)
            .sum();

        paint_gradient(
            ui,
            280.0,
            blend(theme.bg(), theme.accent(), 0.12),
            theme.bg(),
        );
        ui.add_space(2.0);
        ui.label(
            RichText::new("PLAYLIST")
                .size(theme.scale(10.0))
                .color(theme.muted_color()),
        );
        ui.label(strong(
            "All tracks",
            theme.scale(42.0),
            theme.text_color(),
        ));
        ui.add_space(2.0);
        ui.label(
            RichText::new(format!(
                "{} songs · {}",
                self.tracks.len(),
                crate::util::human_play_time(total_ms)
            ))
            .size(theme.scale(11.5))
            .color(theme.muted_color()),
        );
        ui.add_space(12.0);

        let mut play_now = false;
        let mut shuffle_now = false;
        ui.horizontal(|ui| {
            if play_circle(ui, &theme, false, 52.0).clicked() {
                play_now = true;
            }
            ui.add_space(8.0);
            if pill_button(ui, &theme, "Shuffle all", false).clicked() {
                shuffle_now = true;
            }
        });
        ui.add_space(14.0);

        if play_now {
            let items: Vec<QueueItem> = self.tracks.iter().map(QueueItem::from).collect();
            self.load_queue(items, 0);
        }
        if shuffle_now {
            let mut tracks = self.tracks.clone();
            crate::util::shuffle(&mut tracks);
            self.play_list(&tracks, 0);
        }

        let (clicked, requests) = track_table(
            ui,
            &theme,
            &self.tracks,
            true,
            current_id,
            playing,
            &self.art,
            "tracks_table",
            ROW_HEIGHT,
        );
        self.request_art(requests);
        if let Some(index) = clicked {
            let items: Vec<QueueItem> = self.tracks.iter().map(QueueItem::from).collect();
            self.load_queue(items, index);
        }
    }

    fn album_view(&mut self, ui: &mut Ui, album: &str, artist: &str) {
        self.album_header(ui, album, artist);

        let theme = self.theme.clone();
        let current_id = self.current_id();
        let playing = self.is_playing();
        let (clicked, requests) = track_table(
            ui,
            &theme,
            &self.album_tracks,
            false,
            current_id,
            playing,
            &self.art,
            "album_table",
            ROW_HEIGHT,
        );
        self.request_art(requests);
        if let Some(index) = clicked {
            let items: Vec<QueueItem> =
                self.album_tracks.iter().map(QueueItem::from).collect();
            self.load_queue(items, index);
        }
    }

    fn album_header(&mut self, ui: &mut Ui, album: &str, artist: &str) {
        let theme = self.theme.clone();
        let summary = self
            .albums
            .iter()
            .find(|entry| entry.album == album && entry.artist == artist)
            .cloned();
        let cover_path = summary.as_ref().and_then(|entry| entry.cover_path.clone());
        let key = cover_path
            .as_ref()
            .map(|path| path.to_string_lossy().into_owned());
        if let (Some(key), Some(path)) = (&key, &cover_path) {
            self.ensure_art(key, path);
        }
        let texture = key.as_ref().and_then(|key| self.art_texture(key));

        let track_count = summary
            .as_ref()
            .map(|entry| entry.tracks)
            .unwrap_or(self.album_tracks.len() as i64);
        let duration_ms = summary
            .as_ref()
            .map(|entry| entry.duration_ms)
            .unwrap_or_else(|| {
                self.album_tracks
                    .iter()
                    .map(|track| track.duration_ms as i64)
                    .sum()
            });
        let year = summary.as_ref().and_then(|entry| entry.year);

        paint_gradient(
            ui,
            320.0,
            blend(theme.surface_alt(), theme.accent(), 0.18),
            theme.bg(),
        );
        ui.add_space(6.0);

        let mut play = false;
        ui.horizontal(|ui| {
            let (cover_rect, _) =
                ui.allocate_exact_size(Vec2::splat(190.0), Sense::hover());
            draw_cover(
                ui,
                &theme,
                cover_rect,
                album,
                texture.as_ref(),
                Rounding::same(6.0),
            );
            ui.add_space(20.0);
            ui.vertical(|ui| {
                ui.label(
                    RichText::new("ALBUM")
                        .size(theme.scale(10.5))
                        .color(theme.muted_color()),
                );
                ui.add_space(2.0);
                ui.add(
                    egui::Label::new(strong(album, theme.scale(40.0), theme.text_color()))
                        .truncate(),
                );
                ui.add_space(4.0);
                ui.add(
                    egui::Label::new(strong(artist, theme.scale(15.0), theme.text_color()))
                        .truncate(),
                );
                let mut meta = format!(
                    "{track_count} songs · {}",
                    crate::util::human_play_time(duration_ms)
                );
                if let Some(year) = year {
                    meta = format!("{year} · {meta}");
                }
                ui.add_space(2.0);
                ui.label(
                    RichText::new(meta)
                        .size(theme.scale(11.5))
                        .color(theme.muted_color()),
                );
                ui.add_space(14.0);
                if play_circle(ui, &theme, false, 52.0).clicked() {
                    play = true;
                }
            });
        });
        ui.add_space(18.0);

        if play {
            let items: Vec<QueueItem> =
                self.album_tracks.iter().map(QueueItem::from).collect();
            self.load_queue(items, 0);
        }
    }

    fn search_view(&mut self, ui: &mut Ui) {
        let theme = self.theme.clone();
        let query = self.search.trim().to_string();

        if query.is_empty() {
            let out = ScrollArea::vertical()
                .id_salt("search_browse")
                .auto_shrink([false, false])
                .show(ui, |ui| {
                    paint_gradient(
                        ui,
                        220.0,
                        blend(theme.bg(), theme.accent(), 0.10),
                        theme.bg(),
                    );
                    ui.add_space(2.0);
                    ui.label(strong("Search", theme.scale(34.0), theme.text_color()));
                    ui.add_space(2.0);
                    ui.label(
                        RichText::new("Find tracks, artists and albums in your library.")
                            .size(theme.scale(12.0))
                            .color(theme.muted_color()),
                    );
                    ui.add_space(22.0);
                    let albums = self.albums.clone();
                    self.album_grid(ui, &albums, 156.0);
                    ui.add_space(24.0);
                });
            self.body_scroll_y = out.state.offset.y;
            return;
        }

        if query != self.search_cache {
            self.search_results = self.lib.search(&query, 1_000).unwrap_or_default();
            self.search_cache = query.clone();
        }

        ui.add_space(2.0);
        ui.label(strong(
            format!("Results for \"{query}\""),
            theme.scale(27.0),
            theme.text_color(),
        ));
        ui.add_space(2.0);
        ui.label(
            RichText::new(format!("{} match(es)", self.search_results.len()))
                .size(theme.scale(11.5))
                .color(theme.muted_color()),
        );
        ui.add_space(10.0);

        let current_id = self.current_id();
        let playing = self.is_playing();
        let (clicked, requests) = track_table(
            ui,
            &theme,
            &self.search_results,
            true,
            current_id,
            playing,
            &self.art,
            "search_table",
            ROW_HEIGHT,
        );
        self.request_art(requests);
        if let Some(index) = clicked {
            let items: Vec<QueueItem> = self
                .search_results
                .iter()
                .map(QueueItem::from)
                .collect();
            self.load_queue(items, index);
        }
    }

    fn poll_downloads(&mut self) {
        while let Ok(ev) = self.dl_rx.try_recv() {
            match ev {
                DownloadEvent::LookupFinished(Ok(results)) => {
                    self.dl_looking_up = false;
                    self.dl_lookup_error = None;
                    if results.is_empty() {
                        self.dl_lookup_error = Some("No matching tracks found.".into());
                    }
                    self.dl_results = results;
                }
                DownloadEvent::LookupFinished(Err(err)) => {
                    self.dl_looking_up = false;
                    self.dl_lookup_error = Some(err);
                }
                DownloadEvent::Progress {
                    id,
                    status,
                    auto_import,
                    target_playlist_id,
                } => {
                    let mut imported_dir: Option<PathBuf> = None;
                    let mut completed_path: Option<PathBuf> = None;
                    let mut completed_title: Option<String> = None;
                    let mut failed_msg: Option<String> = None;

                    if let Some(item) = self.dl_queue.iter_mut().find(|d| d.id == id) {
                        item.status = status.clone();
                        match &status {
                            DownloadStatus::Completed(path) => {
                                completed_title = Some(item.title.clone());
                                completed_path = Some(path.clone());
                                if auto_import || target_playlist_id.is_some() {
                                    imported_dir = path.parent().map(PathBuf::from);
                                }
                            }
                            DownloadStatus::Failed(err) => {
                                failed_msg = Some(err.clone());
                            }
                            _ => {}
                        }
                    }

                    if let Some(dir) = imported_dir {
                        if let Ok(lib) = Library::open(&self.db_path) {
                            let _ = crate::library::scan(&lib, &[dir], true);
                            self.reload();
                        }
                    }
                    let mut import_message: Option<String> = None;
                    if let Some(pid) = target_playlist_id {
                        let track = completed_path
                            .as_ref()
                            .and_then(|path| self.tracks.iter().find(|t| &t.path == path).cloned());
                        let session_owns = self.spotify_session.as_ref().is_some_and(|session| {
                            session.playlist_id == pid && session.pending.contains_key(&id)
                        });
                        if session_owns {
                            import_message = self.spotify_download_finished(id, pid, track);
                        } else if let Some(track) = track {
                            let _ = self.lib.add_track_to_playlist(pid, track.id);
                            self.reload();
                        }
                    }
                    if let Some(title) = completed_title {
                        self.notify(if target_playlist_id.is_some() {
                            format!("Downloaded & added to playlist: {title}")
                        } else if auto_import {
                            format!("Downloaded & added to library: {title}")
                        } else {
                            format!("Downloaded: {title}")
                        });
                    } else if let Some(err) = failed_msg {
                        self.notify(format!("Download failed: {err}"));
                    }
                    if let Some(message) = import_message {
                        self.notify(message);
                    }
                }
                DownloadEvent::EngineInstalled(Ok(_path)) => {
                    self.dl_installing_engine = false;
                    self.dl_engine = EngineStatus::detect();
                    self.notify("yt-dlp installed and ready!");
                }
                DownloadEvent::EngineInstalled(Err(err)) => {
                    self.dl_installing_engine = false;
                    self.notify(format!("Failed to install yt-dlp: {err}"));
                }
                DownloadEvent::FfmpegInstalled(Ok(_path)) => {
                    self.dl_installing_ffmpeg = false;
                    self.dl_engine = EngineStatus::detect();
                    self.notify("ffmpeg installed and ready!");
                }
                DownloadEvent::FfmpegInstalled(Err(err)) => {
                    self.dl_installing_ffmpeg = false;
                    self.notify(format!("Failed to install ffmpeg: {err}"));
                }
                DownloadEvent::PlaylistSuggestionsFinished {
                    playlist_id,
                    result,
                } => {
                    if self.pl_suggest_loading == Some(playlist_id) {
                        self.pl_suggest_loading = None;
                    }
                    match result {
                        Ok(report) => {
                            self.pl_suggest_error = None;
                            self.pl_suggestions.insert(playlist_id, report);
                        }
                        Err(err) => {
                            self.pl_suggest_error = Some(err);
                        }
                    }
                }
            }
        }
    }

    fn enqueue_download(&mut self, item: &LookupResult, target_playlist_id: Option<i64>) -> u64 {
        let id = self.dl_next_id;
        self.dl_next_id += 1;
        let format = self.dl_format;
        let output_dir = self.dl_output_dir.clone();
        let auto_import = self.dl_auto_import || target_playlist_id.is_some();

        self.dl_queue.insert(
            0,
            DownloadItem {
                id,
                title: item.title.clone(),
                artist: item.artist.clone(),
                album: item.album.clone(),
                format,
                output_dir: output_dir.clone(),
                status: DownloadStatus::Queued,
            },
        );

        downloader::spawn_download(
            id,
            item.clone(),
            format,
            output_dir,
            auto_import,
            target_playlist_id,
            self.dl_tx.clone(),
        );
        id
    }

    /// Reorders a Spotify-import playlist after a download finishes and
    /// returns a completion message once no downloads remain pending.
    fn spotify_download_finished(
        &mut self,
        download_id: u64,
        playlist_id: i64,
        track: Option<Track>,
    ) -> Option<String> {
        let mut reorder: Option<Vec<i64>> = None;
        let mut message: Option<String> = None;
        let mut finished = false;
        if let Some(session) = self.spotify_session.as_mut() {
            if session.playlist_id != playlist_id {
                return None;
            }
            match track {
                Some(track) => {
                    if let Some(index) = session.pending.remove(&download_id) {
                        if let Some(entry) = session.matches.get_mut(index) {
                            entry.local = Some(track);
                            entry.score = 1.0;
                        }
                    }
                }
                None => {
                    if session.pending.remove(&download_id).is_some() {
                        session.failed += 1;
                    }
                }
            }
            reorder = Some(session.ordered_track_ids());
            if session.pending.is_empty() {
                message = Some(if session.failed == 0 {
                    format!("Spotify import \"{}\" is complete", session.name)
                } else {
                    format!(
                        "Spotify import \"{}\" finished ({} download(s) failed)",
                        session.name, session.failed
                    )
                });
                finished = true;
            }
        }
        let ids = reorder?;
        let _ = self.lib.set_playlist_tracks(playlist_id, &ids);
        if finished {
            self.spotify_session = None;
        }
        self.reload();
        message
    }

    /// Background result of reading a Spotify playlist and matching it.
    fn poll_spotify(&mut self) {
        let result = self.spotify_rx.as_ref().map(|rx| rx.try_recv());
        match result {
            Some(Ok(Ok(import))) => {
                self.spotify_rx = None;
                self.spotify_loading = false;
                self.spotify_error = None;
                self.spotify_download_missing = import.missing_count() > 0;
                self.spotify_import = Some(import);
            }
            Some(Ok(Err(err))) => {
                self.spotify_rx = None;
                self.spotify_loading = false;
                self.spotify_error = Some(err);
                self.spotify_import = None;
            }
            Some(Err(TryRecvError::Disconnected)) => {
                self.spotify_rx = None;
                self.spotify_loading = false;
                self.spotify_error = Some("The playlist lookup stopped unexpectedly.".into());
            }
            _ => {}
        }
    }

    fn start_spotify_import(&mut self) {
        if self.spotify_loading {
            return;
        }
        let input = self.spotify_input.trim().to_string();
        if input.is_empty() {
            self.spotify_error = Some("Paste a Spotify playlist link first.".into());
            return;
        }
        self.spotify_import = None;
        self.spotify_error = None;
        self.spotify_loading = true;
        let (tx, rx) = channel();
        self.spotify_rx = Some(rx);
        spotify::spawn_import(input, self.db_path.clone(), tx);
    }

    /// Creates the local playlist from matched tracks and, when requested,
    /// queues the missing ones for download.
    fn create_spotify_playlist(&mut self, download_missing: bool) {
        let Some(import) = self.spotify_import.clone() else {
            return;
        };
        let name = import.playlist.name.trim();
        let playlist_name = if name.is_empty() {
            "Spotify Playlist".to_string()
        } else {
            name.to_string()
        };
        let playlist_id = match self.lib.create_playlist(&playlist_name) {
            Ok(id) => id,
            Err(err) => {
                self.spotify_error = Some(format!("Could not create the playlist: {err:#}"));
                return;
            }
        };
        let ordered: Vec<i64> = import
            .matches
            .iter()
            .filter_map(|entry| entry.local.as_ref().map(|track| track.id))
            .collect();
        if let Err(err) = self.lib.set_playlist_tracks(playlist_id, &ordered) {
            self.spotify_error = Some(format!("Could not fill the playlist: {err:#}"));
            let _ = self.lib.delete_playlist(playlist_id);
            return;
        }

        let mut pending = HashMap::new();
        if download_missing {
            for (index, entry) in import.matches.iter().enumerate() {
                if entry.local.is_some() {
                    continue;
                }
                let download_id =
                    self.enqueue_download(&entry.spotify.as_lookup(), Some(playlist_id));
                pending.insert(download_id, index);
            }
        }
        let queued = pending.len();
        let matched = ordered.len();
        if queued > 0 {
            self.spotify_session = Some(ImportSession {
                playlist_id,
                name: playlist_name.clone(),
                matches: import.matches.clone(),
                pending,
                failed: 0,
            });
        }
        self.spotify_import = None;
        self.spotify_open = false;
        self.spotify_error = None;
        self.reload();
        self.set_view(View::Playlist {
            id: playlist_id,
            name: playlist_name.clone(),
        });
        if queued > 0 {
            self.notify(format!(
                "Created \"{playlist_name}\" with {matched} track(s); downloading {queued} missing track(s)…"
            ));
        } else {
            self.notify(format!(
                "Imported \"{playlist_name}\" with {matched} track(s)"
            ));
        }
    }

    /// Modal that reads a Spotify playlist, shows what matches the library
    /// and asks whether to download the missing tracks.
    fn spotify_window(&mut self, ctx: &egui::Context) {
        if !self.spotify_open {
            return;
        }
        let theme = self.theme.clone();
        let loading = self.spotify_loading;
        let error = self.spotify_error.clone();
        let import = self.spotify_import.clone();
        let ytdlp_ready = self.dl_engine.ytdlp_path.is_some();
        let installing_engine = self.dl_installing_engine;
        let mut download_missing = self.spotify_download_missing;
        let mut open = self.spotify_open;
        let mut start_import = false;
        let mut reset = false;
        let mut create = false;
        let mut install_engine = false;

        egui::Window::new("Import Spotify playlist")
            .open(&mut open)
            .collapsible(false)
            .resizable(false)
            .max_height(660.0)
            .max_width(540.0)
            .default_size(egui::vec2(500.0, 190.0))
            .anchor(Align2::CENTER_CENTER, [0.0, -10.0])
            .frame(
                egui::Frame::window(&ctx.style())
                    .fill(blend(theme.bg(), theme.surface(), 0.9)),
            )
            .show(ctx, |ui| {
                // Pin a content width: inside an auto-sized window
                // `available_width` is otherwise unbounded and the text
                // field would stretch the modal to the screen edge.
                ui.set_width(480.0);
                let muted = |text: String| {
                    RichText::new(text)
                        .size(theme.scale(11.0))
                        .color(theme.muted_color())
                };
                ui.label(
                    RichText::new(
                        "Paste a public Spotify playlist link. Synthism matches it against your library and asks before downloading anything missing.",
                    )
                    .size(theme.scale(11.5))
                    .color(theme.muted_color()),
                );
                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    let width = (ui.available_width() - 118.0).max(180.0);
                    let response = ui.add(
                        egui::TextEdit::singleline(&mut self.spotify_input)
                            .desired_width(width)
                            .hint_text("https://open.spotify.com/playlist/..."),
                    );
                    if response.lost_focus()
                        && ui.input(|input| input.key_pressed(egui::Key::Enter))
                    {
                        start_import = true;
                    }
                    let label = if loading { "Checking…" } else { "Check playlist" };
                    let enabled = !loading && !self.spotify_input.trim().is_empty();
                    if ui.add_enabled(enabled, egui::Button::new(label)).clicked() {
                        start_import = true;
                    }
                });

                if loading {
                    ui.add_space(6.0);
                    ui.horizontal(|ui| {
                        ui.spinner();
                        ui.label(muted("Reading the playlist from Spotify…".into()));
                    });
                }
                if let Some(message) = &error {
                    ui.add_space(6.0);
                    ui.label(
                        RichText::new(message)
                            .size(theme.scale(11.0))
                            .color(Color32::from_rgb(238, 112, 112)),
                    );
                }

                if let Some(import) = &import {
                    let matched = import.matched_count();
                    let missing = import.missing_count();
                    ui.add_space(10.0);
                    ui.separator();
                    ui.add_space(8.0);
                    ui.label(strong(
                        &import.playlist.name,
                        theme.scale(17.0),
                        theme.text_color(),
                    ));
                    let cap_note = if import.playlist.capped {
                        " · first 100 tracks (public embed limit)"
                    } else {
                        ""
                    };
                    ui.label(muted(format!(
                        "{} · {} track(s){}",
                        import.playlist.owner,
                        import.matches.len(),
                        cap_note
                    )));
                    ui.add_space(6.0);
                    ui.horizontal_wrapped(|ui| {
                        ui.label(
                            RichText::new(format!("{matched} in your library"))
                                .size(theme.scale(12.0))
                                .color(theme.accent()),
                        );
                        ui.label(muted("·".into()));
                        ui.label(
                            RichText::new(format!("{missing} missing"))
                                .size(theme.scale(12.0))
                                .color(if missing > 0 {
                                    Color32::from_rgb(240, 170, 90)
                                } else {
                                    theme.muted_color()
                                }),
                        );
                    });

                    if missing > 0 {
                        ui.add_space(6.0);
                        egui::ScrollArea::vertical()
                            .id_salt("spotify_missing_tracks")
                            .max_height(140.0)
                            .show(ui, |ui| {
                                for entry in import.matches.iter().filter(|m| m.is_missing()) {
                                    ui.label(
                                        RichText::new(format!(
                                            "{} — {}",
                                            entry.spotify.title, entry.spotify.artist
                                        ))
                                        .size(theme.scale(11.0))
                                        .color(theme.text_color()),
                                    );
                                }
                            });
                        ui.add_space(6.0);
                        ui.checkbox(
                            &mut download_missing,
                            RichText::new(format!(
                                "Download the {missing} missing track(s) and add them to this playlist"
                            ))
                            .size(theme.scale(12.0)),
                        );
                        if download_missing && !ytdlp_ready {
                            ui.add_space(4.0);
                            ui.label(
                                RichText::new(
                                    "yt-dlp is needed to download missing tracks and is not installed yet.",
                                )
                                .size(theme.scale(11.0))
                                .color(Color32::from_rgb(240, 170, 90)),
                            );
                            if installing_engine {
                                ui.horizontal(|ui| {
                                    ui.spinner();
                                    ui.label(muted("Installing yt-dlp…".into()));
                                });
                            } else if small_action(ui, &theme, "Install yt-dlp").clicked() {
                                install_engine = true;
                            }
                        }
                    } else {
                        ui.add_space(4.0);
                        ui.label(muted("Every track is already in your library.".into()));
                    }

                    ui.add_space(10.0);
                    let can_create = matched > 0
                        || (download_missing && missing > 0 && ytdlp_ready);
                    let create_label = if download_missing && missing > 0 && ytdlp_ready {
                        if matched > 0 {
                            format!("Create playlist + download {missing}")
                        } else {
                            format!("Download {missing} into a new playlist")
                        }
                    } else {
                        format!("Create playlist with {matched} track(s)")
                    };
                    ui.horizontal(|ui| {
                        if ui
                            .add_enabled(can_create, egui::Button::new(create_label))
                            .clicked()
                        {
                            create = true;
                        }
                        if ui.button("Paste another link").clicked() {
                            reset = true;
                        }
                    });
                    if download_missing && missing > 0 && !ytdlp_ready && matched > 0 {
                        ui.add_space(4.0);
                        ui.label(muted(
                            "Without yt-dlp, only the matched tracks can be added right now."
                                .into(),
                        ));
                    }
                }
            });

        self.spotify_open = open;
        self.spotify_download_missing = download_missing;
        if start_import {
            self.start_spotify_import();
        }
        if install_engine && !self.dl_installing_engine {
            self.dl_installing_engine = true;
            downloader::spawn_install_ytdlp(self.dl_tx.clone());
        }
        if reset {
            self.spotify_import = None;
            self.spotify_error = None;
            self.spotify_loading = false;
            self.spotify_rx = None;
        } else if create {
            self.create_spotify_playlist(download_missing);
        }
    }

    fn download_view(&mut self, ui: &mut Ui) {
        let theme = self.theme.clone();
        let out = ScrollArea::vertical()
            .id_salt("download_scroll")
            .auto_shrink([false, false])
            .show(ui, |ui| {
                paint_gradient(
                    ui,
                    240.0,
                    blend(theme.bg(), theme.accent(), 0.14),
                    theme.bg(),
                );
                ui.add_space(2.0);
                ui.label(strong("Download", theme.scale(34.0), theme.text_color()));
                ui.add_space(2.0);
                ui.label(
                    RichText::new(
                        "Paste a Spotify link, direct audio URL, or search by song/artist across free catalogs to save FLAC or MP3 into your library.",
                    )
                    .size(theme.scale(12.0))
                    .color(theme.muted_color()),
                );
                ui.add_space(10.0);
                egui::Frame::none()
                    .fill(theme.surface())
                    .rounding(Rounding::same(10.0))
                    .inner_margin(egui::Margin::symmetric(14.0, 10.0))
                    .show(ui, |ui| {
                        ui.horizontal_wrapped(|ui| {
                            ui.label(
                                RichText::new(
                                    "Import a public Spotify playlist: Synthism recreates it as a playlist, keeps what you already own, and offers to download anything missing.",
                                )
                                .size(theme.scale(11.5))
                                .color(theme.muted_color()),
                            );
                            if pill_button(ui, &theme, "Import Spotify playlist", false).clicked() {
                                self.spotify_open = true;
                            }
                        });
                    });
                ui.add_space(14.0);

                // Engine status bar
                egui::Frame::none()
                    .fill(theme.surface())
                    .rounding(Rounding::same(10.0))
                    .inner_margin(egui::Margin::symmetric(14.0, 10.0))
                    .show(ui, |ui| {
                        ui.horizontal_wrapped(|ui| {
                            let ytdlp_ready = self.dl_engine.ytdlp_path.is_some();
                            let ffmpeg_ready = self.dl_engine.ffmpeg_available;
                            let all_ready = ytdlp_ready && ffmpeg_ready;
                            let dot_color = if all_ready {
                                theme.accent()
                            } else {
                                Color32::from_rgb(235, 175, 65)
                            };
                            let (dot_rect, _) =
                                ui.allocate_exact_size(Vec2::splat(10.0), Sense::hover());
                            ui.painter().circle_filled(dot_rect.center(), 4.5, dot_color);
                            ui.add_space(4.0);

                            if all_ready {
                                ui.label(
                                    RichText::new("Engine: yt-dlp + ffmpeg ready")
                                        .size(theme.scale(11.5))
                                        .color(theme.text_color()),
                                );
                            } else {
                                let status_text = match (ytdlp_ready, ffmpeg_ready) {
                                    (true, false) => "Engine: yt-dlp ready · ffmpeg missing (needed for FLAC/MP3 conversion)",
                                    (false, true) => "Engine: ffmpeg ready · yt-dlp not found (direct URLs still work)",
                                    (false, false) => "Engine: yt-dlp & ffmpeg not found (direct URLs still work)",
                                    (true, true) => unreachable!(),
                                };
                                ui.label(
                                    RichText::new(status_text)
                                        .size(theme.scale(11.5))
                                        .color(theme.text_color()),
                                );
                                if !ytdlp_ready {
                                    ui.add_space(6.0);
                                    let label = if self.dl_installing_engine {
                                        "Installing yt-dlp..."
                                    } else {
                                        "Install yt-dlp"
                                    };
                                    if pill_button(ui, &theme, label, true).clicked()
                                        && !self.dl_installing_engine
                                    {
                                        self.dl_installing_engine = true;
                                        downloader::spawn_install_ytdlp(self.dl_tx.clone());
                                    }
                                }
                                if !ffmpeg_ready {
                                    ui.add_space(6.0);
                                    let label = if self.dl_installing_ffmpeg {
                                        "Installing ffmpeg..."
                                    } else {
                                        "Install ffmpeg"
                                    };
                                    if pill_button(ui, &theme, label, true).clicked()
                                        && !self.dl_installing_ffmpeg
                                    {
                                        self.dl_installing_ffmpeg = true;
                                        downloader::spawn_install_ffmpeg(self.dl_tx.clone());
                                    }
                                }
                            }
                        });
                    });

                ui.add_space(12.0);

                // Search / URL input + options card
                egui::Frame::none()
                    .fill(theme.surface())
                    .rounding(Rounding::same(12.0))
                    .inner_margin(egui::Margin::same(16.0))
                    .show(ui, |ui| {
                        let mut trigger_lookup = false;
                        ui.horizontal(|ui| {
                            let input_w = (ui.available_width() - 120.0).max(160.0);
                            let edit = egui::TextEdit::singleline(&mut self.dl_query)
                                .desired_width(input_w)
                                .hint_text("Paste a URL, or type song & artist to search...");
                            let resp = ui.add(edit);
                            if resp.lost_focus()
                                && ui.input(|i| i.key_pressed(egui::Key::Enter))
                            {
                                trigger_lookup = true;
                            }
                            ui.add_space(6.0);
                            let btn_label = if self.dl_looking_up {
                                "Searching..."
                            } else {
                                "Fetch"
                            };
                            if pill_button(ui, &theme, btn_label, true).clicked() {
                                trigger_lookup = true;
                            }
                        });

                        if trigger_lookup && !self.dl_looking_up {
                            let q = self.dl_query.trim().to_string();
                            if !q.is_empty() {
                                self.dl_looking_up = true;
                                self.dl_lookup_error = None;
                                downloader::spawn_lookup(
                                    q,
                                    self.dl_source,
                                    self.dl_tx.clone(),
                                );
                            }
                        }

                        ui.add_space(12.0);

                        // Search source selector (free catalogs / search engines)
                        ui.horizontal_wrapped(|ui| {
                            ui.label(
                                RichText::new("Source:")
                                    .size(theme.scale(11.5))
                                    .color(theme.muted_color()),
                            );
                            for source in DownloadSource::ALL {
                                let selected = self.dl_source == source;
                                if pill_button(ui, &theme, source.label(), selected).clicked() {
                                    self.dl_source = source;
                                }
                            }
                        });

                        ui.add_space(8.0);

                        // Format selector
                        ui.horizontal_wrapped(|ui| {
                            ui.label(
                                RichText::new("Format:")
                                    .size(theme.scale(11.5))
                                    .color(theme.muted_color()),
                            );
                            for fmt in AudioFormat::ALL {
                                let selected = self.dl_format == fmt;
                                if pill_button(ui, &theme, fmt.label(), selected).clicked() {
                                    self.dl_format = fmt;
                                }
                            }
                        });

                        ui.add_space(10.0);

                        // Output folder & auto-import
                        ui.horizontal_wrapped(|ui| {
                            ui.label(
                                RichText::new("Save to:")
                                    .size(theme.scale(11.5))
                                    .color(theme.muted_color()),
                            );
                            ui.label(
                                RichText::new(self.dl_output_dir.display().to_string())
                                    .size(theme.scale(11.5))
                                    .color(theme.text_color()),
                            );
                            if pill_button(ui, &theme, "Browse...", false).clicked() {
                                if let Some(folder) = rfd::FileDialog::new().pick_folder() {
                                    self.dl_output_dir = folder;
                                }
                            }
                            ui.add_space(8.0);
                            ui.checkbox(&mut self.dl_auto_import, "Auto-import to Library");
                        });
                    });

                if let Some(err) = &self.dl_lookup_error {
                    ui.add_space(10.0);
                    ui.label(
                        RichText::new(err)
                            .size(theme.scale(12.0))
                            .color(Color32::from_rgb(240, 105, 105)),
                    );
                }

                // Lookup results
                if !self.dl_results.is_empty() {
                    ui.add_space(18.0);
                    ui.horizontal(|ui| {
                        ui.label(strong(
                            format!("Results ({})", self.dl_results.len()),
                            theme.scale(18.0),
                            theme.text_color(),
                        ));
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            if self.dl_results.len() > 1
                                && pill_button(ui, &theme, "Download All", true).clicked()
                            {
                                let all = self.dl_results.clone();
                                for item in &all {
                                    self.enqueue_download(item, None);
                                }
                            }
                        });
                    });
                    ui.add_space(8.0);

                    let results = self.dl_results.clone();
                    for item in &results {
                        egui::Frame::none()
                            .fill(theme.surface())
                            .rounding(Rounding::same(10.0))
                            .inner_margin(egui::Margin::symmetric(14.0, 10.0))
                            .show(ui, |ui| {
                                ui.horizontal(|ui| {
                                    ui.vertical(|ui| {
                                        ui.label(strong(
                                            &item.title,
                                            theme.scale(13.5),
                                            theme.text_color(),
                                        ));
                                        let mut meta = item.artist.clone();
                                        if !item.album.is_empty() {
                                            meta.push_str(&format!(" · {}", item.album));
                                        }
                                        if let Some(secs) = item.duration_secs {
                                            meta.push_str(&format!(
                                                " · {}",
                                                format_duration(Duration::from_secs(secs))
                                            ));
                                        }
                                        ui.label(
                                            RichText::new(meta)
                                                .size(theme.scale(11.5))
                                                .color(theme.muted_color()),
                                        );
                                    });

                                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                        if pill_button(ui, &theme, "Download", true).clicked() {
                                            self.enqueue_download(item, None);
                                        }
                                        ui.add_space(6.0);
                                        ui.label(
                                            RichText::new(&item.source_label)
                                                .size(theme.scale(10.5))
                                                .color(theme.accent()),
                                        );
                                    });
                                });
                            });
                        ui.add_space(6.0);
                    }
                }

                // Download queue
                ui.add_space(18.0);
                ui.horizontal(|ui| {
                    ui.label(strong(
                        format!("Download Queue ({})", self.dl_queue.len()),
                        theme.scale(18.0),
                        theme.text_color(),
                    ));
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if !self.dl_queue.is_empty()
                            && pill_button(ui, &theme, "Clear Finished", false).clicked()
                        {
                            self.dl_queue.retain(|d| {
                                matches!(
                                    d.status,
                                    DownloadStatus::Queued | DownloadStatus::Downloading
                                )
                            });
                        }
                    });
                });
                ui.add_space(8.0);

                if self.dl_queue.is_empty() {
                    empty_card(
                        ui,
                        &theme,
                        "No downloads yet",
                        "Search for a track or paste a Spotify / audio URL above to start downloading.",
                    );
                } else {
                    for dl in &self.dl_queue {
                        egui::Frame::none()
                            .fill(theme.surface())
                            .rounding(Rounding::same(10.0))
                            .inner_margin(egui::Margin::symmetric(14.0, 10.0))
                            .show(ui, |ui| {
                                ui.horizontal(|ui| {
                                    ui.vertical(|ui| {
                                        ui.label(strong(
                                            &dl.title,
                                            theme.scale(13.0),
                                            theme.text_color(),
                                        ));
                                        ui.label(
                                            RichText::new(format!(
                                                "{} · {}",
                                                dl.artist,
                                                dl.format.ext().to_uppercase()
                                            ))
                                            .size(theme.scale(11.0))
                                            .color(theme.muted_color()),
                                        );
                                    });

                                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                        let (badge, color) = match &dl.status {
                                            DownloadStatus::Queued => {
                                                ("Queued".to_string(), theme.muted_color())
                                            }
                                            DownloadStatus::Downloading => {
                                                ("Downloading...".to_string(), theme.accent())
                                            }
                                            DownloadStatus::Completed(_) => (
                                                "Completed".to_string(),
                                                Color32::from_rgb(100, 210, 140),
                                            ),
                                            DownloadStatus::Failed(err) => (
                                                format!("Failed: {err}"),
                                                Color32::from_rgb(240, 105, 105),
                                            ),
                                        };
                                        ui.label(
                                            RichText::new(badge)
                                                .size(theme.scale(11.5))
                                                .color(color),
                                        );
                                    });
                                });
                            });
                        ui.add_space(6.0);
                    }
                }
                ui.add_space(24.0);
            });
        self.body_scroll_y = out.state.offset.y;
    }

    fn playlist_view(&mut self, ui: &mut Ui, playlist_id: i64, playlist_name: &str) {
        let theme = self.theme.clone();
        let out = ScrollArea::vertical()
            .id_salt(("playlist_scroll", playlist_id))
            .auto_shrink([false, false])
            .show(ui, |ui| {
                paint_gradient(
                    ui,
                    240.0,
                    blend(theme.bg(), theme.accent(), 0.14),
                    theme.bg(),
                );
                ui.add_space(2.0);
                ui.label(
                    RichText::new("PLAYLIST")
                        .size(theme.scale(10.0))
                        .color(theme.accent()),
                );
                ui.label(strong(playlist_name, theme.scale(34.0), theme.text_color()));
                ui.add_space(2.0);
                let total_ms: u64 = self.playlist_tracks.iter().map(|t| t.duration_ms).sum();
                ui.label(
                    RichText::new(format!(
                        "{} track(s) · {}",
                        self.playlist_tracks.len(),
                        format_duration(Duration::from_millis(total_ms))
                    ))
                    .size(theme.scale(12.0))
                    .color(theme.muted_color()),
                );
                ui.add_space(12.0);

                // Action buttons
                ui.horizontal_wrapped(|ui| {
                    if !self.playlist_tracks.is_empty()
                        && pill_button(ui, &theme, "Play All", true).clicked()
                    {
                        let items: Vec<QueueItem> = self
                            .playlist_tracks
                            .iter()
                            .map(QueueItem::from)
                            .collect();
                        self.load_playlist_queue(items, 0, playlist_name);
                    }
                    let suggest_busy = self.pl_suggest_loading == Some(playlist_id);
                    let suggest_label = if suggest_busy {
                        "Analyzing Genres Online..."
                    } else {
                        "AI Genre Match (Online)"
                    };
                    if pill_button(ui, &theme, suggest_label, true).clicked() && !suggest_busy {
                        self.pl_suggest_loading = Some(playlist_id);
                        self.pl_suggest_error = None;
                        let seeds: Vec<(String, String, Option<String>)> = self
                            .playlist_tracks
                            .iter()
                            .map(|t| (t.title.clone(), t.artist.clone(), t.genre.clone()))
                            .collect();
                        downloader::spawn_playlist_genre_suggestions(
                            playlist_id,
                            playlist_name.to_string(),
                            seeds,
                            self.dl_tx.clone(),
                        );
                    }
                    if pill_button(ui, &theme, "Delete Playlist", false).clicked() {
                        let _ = self.lib.delete_playlist(playlist_id);
                        self.reload();
                        self.set_view(View::Home);
                        return;
                    }
                });

                ui.add_space(14.0);

                // Playlist tracks
                if self.playlist_tracks.is_empty() {
                    empty_card(
                        ui,
                        &theme,
                        "This playlist is empty",
                        "Add songs from your library below, or use AI Genre Match to discover and download matching tracks.",
                    );
                } else {
                    let tracks = self.playlist_tracks.clone();
                    for (idx, track) in tracks.iter().enumerate() {
                        egui::Frame::none()
                            .fill(theme.surface())
                            .rounding(Rounding::same(10.0))
                            .inner_margin(egui::Margin::symmetric(14.0, 8.0))
                            .show(ui, |ui| {
                                ui.horizontal(|ui| {
                                    ui.vertical(|ui| {
                                        ui.label(strong(
                                            &track.title,
                                            theme.scale(13.0),
                                            theme.text_color(),
                                        ));
                                        ui.label(
                                            RichText::new(format!(
                                                "{} · {}",
                                                track.artist, track.album
                                            ))
                                            .size(theme.scale(11.0))
                                            .color(theme.muted_color()),
                                        );
                                    });
                                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                        if pill_button(ui, &theme, "Remove", false).clicked() {
                                            let _ = self
                                                .lib
                                                .remove_track_from_playlist(playlist_id, track.id);
                                            self.reload();
                                        }
                                        ui.add_space(4.0);
                                        if pill_button(ui, &theme, "Play", true).clicked() {
                                            let items: Vec<QueueItem> =
                                                tracks.iter().map(QueueItem::from).collect();
                                            self.load_playlist_queue(items, idx, playlist_name);
                                        }
                                    });
                                });
                            });
                        ui.add_space(6.0);
                    }
                }

                // AI Genre Match (Online) section
                ui.add_space(18.0);
                ui.label(strong(
                    "AI-Suggested Genre Matches",
                    theme.scale(18.0),
                    theme.text_color(),
                ));
                ui.add_space(2.0);
                ui.label(
                    RichText::new(
                        "Uses online metadata to detect your playlist's genres and recommend matching tracks.",
                    )
                    .size(theme.scale(11.5))
                    .color(theme.muted_color()),
                );
                ui.add_space(8.0);

                if let Some(err) = &self.pl_suggest_error {
                    ui.label(
                        RichText::new(format!("Online lookup error: {err}"))
                            .size(theme.scale(11.5))
                            .color(Color32::from_rgb(240, 105, 105)),
                    );
                    ui.add_space(6.0);
                }

                if let Some(report) = self.pl_suggestions.get(&playlist_id).cloned() {
                    if !report.detected_genres.is_empty() {
                        ui.label(
                            RichText::new(format!(
                                "Detected genres: {}",
                                report.detected_genres.join(" · ")
                            ))
                            .size(theme.scale(11.5))
                            .color(theme.accent()),
                        );
                        ui.add_space(8.0);
                    }
                    for sug in &report.suggestions {
                        let in_lib = self.tracks.iter().find(|t| {
                            t.title.eq_ignore_ascii_case(&sug.lookup.title)
                                && t.artist.eq_ignore_ascii_case(&sug.lookup.artist)
                        }).cloned();

                        egui::Frame::none()
                            .fill(theme.surface())
                            .rounding(Rounding::same(10.0))
                            .inner_margin(egui::Margin::symmetric(14.0, 8.0))
                            .show(ui, |ui| {
                                ui.horizontal(|ui| {
                                    ui.vertical(|ui| {
                                        ui.label(strong(
                                            &sug.lookup.title,
                                            theme.scale(13.0),
                                            theme.text_color(),
                                        ));
                                        ui.label(
                                            RichText::new(format!(
                                                "{} · {} · {}",
                                                sug.lookup.artist, sug.genre, sug.reason
                                            ))
                                            .size(theme.scale(11.0))
                                            .color(theme.muted_color()),
                                        );
                                    });
                                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                        if let Some(local_track) = &in_lib {
                                            if pill_button(ui, &theme, "+ Add", true).clicked() {
                                                let _ = self.lib.add_track_to_playlist(
                                                    playlist_id,
                                                    local_track.id,
                                                );
                                                self.reload();
                                                self.notify(format!(
                                                    "Added {} to {playlist_name}",
                                                    local_track.title
                                                ));
                                            }
                                        } else if pill_button(ui, &theme, "Download & Add", true)
                                            .clicked()
                                        {
                                            self.enqueue_download(&sug.lookup, Some(playlist_id));
                                            self.notify(format!(
                                                "Downloading {} for {playlist_name}...",
                                                sug.lookup.title
                                            ));
                                        }
                                    });
                                });
                            });
                        ui.add_space(6.0);
                    }
                }

                // Quick add from local library
                ui.add_space(18.0);
                ui.label(strong(
                    "Add from Your Library",
                    theme.scale(18.0),
                    theme.text_color(),
                ));
                ui.add_space(6.0);
                ui.add(
                    egui::TextEdit::singleline(&mut self.playlist_add_filter)
                        .desired_width(320.0)
                        .hint_text("Filter library songs..."),
                );
                ui.add_space(8.0);

                let filter = self.playlist_add_filter.trim().to_ascii_lowercase();
                let existing_ids: HashSet<i64> =
                    self.playlist_tracks.iter().map(|t| t.id).collect();
                let available: Vec<Track> = self
                    .tracks
                    .iter()
                    .filter(|t| !existing_ids.contains(&t.id))
                    .filter(|t| {
                        filter.is_empty()
                            || t.title.to_ascii_lowercase().contains(&filter)
                            || t.artist.to_ascii_lowercase().contains(&filter)
                            || t.album.to_ascii_lowercase().contains(&filter)
                    })
                    .take(25)
                    .cloned()
                    .collect();

                for track in &available {
                    egui::Frame::none()
                        .fill(theme.surface())
                        .rounding(Rounding::same(10.0))
                        .inner_margin(egui::Margin::symmetric(14.0, 8.0))
                        .show(ui, |ui| {
                            ui.horizontal(|ui| {
                                ui.vertical(|ui| {
                                    ui.label(strong(
                                        &track.title,
                                        theme.scale(12.5),
                                        theme.text_color(),
                                    ));
                                    ui.label(
                                        RichText::new(format!(
                                            "{} · {}",
                                            track.artist, track.album
                                        ))
                                        .size(theme.scale(11.0))
                                        .color(theme.muted_color()),
                                    );
                                });
                                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                    if pill_button(ui, &theme, "+ Add", false).clicked() {
                                        let _ = self
                                            .lib
                                            .add_track_to_playlist(playlist_id, track.id);
                                        self.reload();
                                    }
                                });
                            });
                        });
                    ui.add_space(4.0);
                }

                ui.add_space(24.0);
            });
        self.body_scroll_y = out.state.offset.y;
    }

    fn queue_view(&mut self, ui: &mut Ui) {
        let theme = self.theme.clone();
        paint_gradient(
            ui,
            240.0,
            blend(theme.bg(), theme.accent(), 0.10),
            theme.bg(),
        );
        ui.add_space(2.0);
        ui.label(
            RichText::new("UP NEXT")
                .size(theme.scale(10.0))
                .color(theme.muted_color()),
        );
        ui.label(strong("Queue", theme.scale(36.0), theme.text_color()));
        ui.add_space(2.0);
        ui.label(
            RichText::new(format!(
                "{} tracks · repeat {}",
                self.queue_cache.len(),
                self.repeat_mode().label()
            ))
            .size(theme.scale(11.5))
            .color(theme.muted_color()),
        );
        ui.add_space(12.0);

        if self.queue_cache.is_empty() {
            empty_card(
                ui,
                &theme,
                "The queue is empty",
                "Play an album or a track and it will show up here.",
            );
            return;
        }

        let queue = self.queue_cache.clone();
        let current_id = self.current_id();
        let playing = self.is_playing();
        let time = ui.input(|input| input.time);
        let mut clicked = None;
        let mut requests = Vec::new();
        {
            let art = &self.art;
            ScrollArea::vertical()
                .id_salt("queue_scroll")
                .auto_shrink([false, false])
                .show_rows(ui, ROW_HEIGHT, queue.len(), |ui, range| {
                    ui.spacing_mut().item_spacing.y = 0.0;
                    for index in range {
                        let item = &queue[index];
                        let key = item.path.to_string_lossy();
                        let texture = art.get(key.as_ref());
                        if queue_row(
                            ui,
                            &theme,
                            item,
                            index,
                            Some(item.id) == current_id,
                            playing,
                            time,
                            texture,
                            ROW_HEIGHT,
                            &mut requests,
                        ) {
                            clicked = Some(index);
                        }
                    }
                });
        }
        self.request_art(requests);
        if let Some(index) = clicked {
            self.play_queue(index);
        }
    }

    fn expand_lyrics_from_canvas(&mut self) {
        self.lyrics_hover_at = Some(Instant::now());
        self.set_view(View::Lyrics);
    }

    fn minimize_lyrics_to_canvas(&mut self) {
        if self.history_pos > 0 {
            self.go_back();
        } else {
            self.set_view(View::Home);
        }
    }

    fn lyrics_view(&mut self, ui: &mut Ui) {
        let theme = self.theme.clone();
        let Some(item) = self.current_item() else {
            ui.add_space(30.0);
            empty_card(
                ui,
                &theme,
                "Nothing playing",
                "Start a track and its lyrics will appear here.",
            );
            return;
        };

        // Track cursor movement to show/hide the floating pill toolbar
        let pointer_pos = ui.ctx().input(|i| i.pointer.latest_pos());
        if pointer_pos != self.last_pointer_pos {
            self.last_pointer_pos = pointer_pos;
            if pointer_pos.is_some() {
                self.lyrics_hover_at = Some(Instant::now());
            }
        }

        let key = self.lyrics_key.clone();
        let state = key.as_ref().and_then(|key| self.lyrics.get(key).cloned());
        let art_key = item.path.to_string_lossy().into_owned();
        self.ensure_art(&art_key, &item.path);
        let texture = self.art_texture(&art_key);

        let full_rect = ui.max_rect();
        let mut retry = false;
        let mut seek: Option<u64> = None;
        let mut minimize_now = false;

        ui.add_space(16.0);
        let avail_w = ui.available_width();
        let two_col = avail_w >= 680.0;
        let left_w = if two_col {
            (avail_w * 0.34).clamp(220.0, 290.0)
        } else {
            avail_w
        };

        if two_col {
            ui.horizontal_top(|ui| {
                // Left column: large 1:1 album cover + title + artist
                ui.vertical(|ui| {
                    ui.set_width(left_w);
                    ui.add_space(28.0);
                    let cover_size = (left_w - 20.0).clamp(180.0, 260.0);
                    let (cover_rect, _) =
                        ui.allocate_exact_size(Vec2::splat(cover_size), Sense::hover());
                    draw_cover(
                        ui,
                        &theme,
                        cover_rect,
                        &item.title,
                        texture.as_ref(),
                        Rounding::same(12.0),
                    );
                    ui.add_space(14.0);
                    ui.add(
                        egui::Label::new(strong(
                            &item.title,
                            theme.scale(20.0),
                            theme.text_color(),
                        ))
                        .wrap(),
                    );
                    ui.add_space(3.0);
                    ui.label(
                        RichText::new(&item.artist)
                            .size(theme.scale(13.0))
                            .color(theme.muted_color()),
                    );
                });

                ui.add_space(28.0);

                // Right column: scrollable lyrics
                ui.vertical(|ui| {
                    let right_w = ui.available_width().max(260.0);
                    ui.set_width(right_w);
                    self.lyrics_scroll_body(ui, &theme, state.as_ref(), &mut retry, &mut seek);
                });
            });
        } else {
            ui.vertical(|ui| {
                ui.horizontal(|ui| {
                    let (cover_rect, _) =
                        ui.allocate_exact_size(Vec2::splat(72.0), Sense::hover());
                    draw_cover(
                        ui,
                        &theme,
                        cover_rect,
                        &item.title,
                        texture.as_ref(),
                        Rounding::same(8.0),
                    );
                    ui.add_space(12.0);
                    ui.vertical(|ui| {
                        ui.label(strong(&item.title, theme.scale(20.0), theme.text_color()));
                        ui.label(
                            RichText::new(&item.artist)
                                .size(theme.scale(12.5))
                                .color(theme.muted_color()),
                        );
                    });
                });
                ui.add_space(12.0);
                self.lyrics_scroll_body(ui, &theme, state.as_ref(), &mut retry, &mut seek);
            });
        }

        // Floating hover pill toolbar (top-center, auto-hides after 2.2s idle)
        let hover_elapsed = self
            .lyrics_hover_at
            .map(|t| t.elapsed().as_secs_f32())
            .unwrap_or(99.0);
        let pill_alpha = if hover_elapsed < 1.8 {
            1.0_f32
        } else if hover_elapsed < 2.3 {
            1.0 - (hover_elapsed - 1.8) / 0.5
        } else {
            0.0_f32
        };

        if pill_alpha > 0.02 {
            let pill_center_x = full_rect.center().x;
            let pill_top = full_rect.top() + 8.0;
            egui::Area::new(egui::Id::new("lyrics_floating_pill"))
                .order(egui::Order::Foreground)
                .fixed_pos(egui::pos2(pill_center_x - 86.0, pill_top))
                .show(ui.ctx(), |ui| {
                    let bg = theme.surface();
                    let border = theme.border_color();
                    let pill_frame = egui::Frame::none()
                        .fill(Color32::from_rgba_unmultiplied(
                            bg.r(),
                            bg.g(),
                            bg.b(),
                            (225.0 * pill_alpha) as u8,
                        ))
                        .stroke(Stroke::new(
                            1.0_f32,
                            Color32::from_rgba_unmultiplied(
                                border.r(),
                                border.g(),
                                border.b(),
                                (180.0 * pill_alpha) as u8,
                            ),
                        ))
                        .rounding(Rounding::same(999.0))
                        .inner_margin(egui::Margin::symmetric(10.0, 5.0))
                        .show(ui, |ui| {
                            ui.horizontal(|ui| {
                                ui.spacing_mut().item_spacing.x = 6.0;
                                let romaji = self.settings.romaji;
                                if pill_icon_toggle(ui, &theme, "Ā", romaji, "Toggle Romaji")
                                    .clicked()
                                {
                                    self.settings.romaji = !romaji;
                                    self.save_settings_soon();
                                    if self.settings.romaji {
                                        self.ensure_romanize_for_current();
                                    }
                                    self.lyrics_hover_at = Some(Instant::now());
                                }
                                let glow = self.settings.word_glow;
                                if pill_icon_toggle(ui, &theme, "✦", glow, "Toggle Word Glow")
                                    .clicked()
                                {
                                    self.settings.word_glow = !glow;
                                    self.save_settings_soon();
                                    self.lyrics_hover_at = Some(Instant::now());
                                }
                                if pill_icon_toggle(
                                    ui,
                                    &theme,
                                    "×",
                                    false,
                                    "Minimize back to Canvas",
                                )
                                .clicked()
                                {
                                    minimize_now = true;
                                }
                            });
                        });
                    if pill_frame.response.hovered() {
                        self.lyrics_hover_at = Some(Instant::now());
                    }
                });
        }

        if retry {
            self.retry_lyrics();
        }
        if let Some(ms) = seek {
            self.cmd(Cmd::Seek(Duration::from_millis(ms)));
            if let Some(st) = &mut self.status {
                st.elapsed = Duration::from_millis(ms);
            }
            self.last_poll = Instant::now();
        }
        if minimize_now {
            self.minimize_lyrics_to_canvas();
        }
    }

    fn lyrics_scroll_body(
        &mut self,
        ui: &mut Ui,
        theme: &Theme,
        state: Option<&LyricsState>,
        retry: &mut bool,
        seek: &mut Option<u64>,
    ) {
        ScrollArea::vertical()
            .id_salt("lyrics_scroll")
            .auto_shrink([false, false])
            .show(ui, |ui| {
                ui.add_space(16.0);
                match state {
                    None if !self.settings.lyrics_online => {
                        ui.add_space(24.0);
                        ui.label(
                            RichText::new("Online lyrics are off")
                                .size(theme.scale(20.0))
                                .color(theme.text_color()),
                        );
                        ui.add_space(4.0);
                        ui.label(
                            RichText::new(
                                "Turn them on to fetch synced lyrics from LRCLIB for local files.",
                            )
                            .size(theme.scale(12.0))
                            .color(theme.muted_color()),
                        );
                        ui.add_space(12.0);
                        if pill_button(ui, theme, "Enable online lyrics", true).clicked() {
                            self.settings.lyrics_online = true;
                            self.save_settings_soon();
                            *retry = true;
                        }
                    }
                    None | Some(LyricsState::Loading) => {
                        ui.add_space(24.0);
                        ui.horizontal(|ui| {
                            ui.spinner();
                            ui.add_space(8.0);
                            ui.label(
                                RichText::new("Looking up lyrics for this track…")
                                    .size(theme.scale(14.0))
                                    .color(theme.muted_color()),
                            );
                        });
                    }
                    Some(LyricsState::Error(err)) => {
                        ui.add_space(20.0);
                        ui.label(
                            RichText::new("Lyrics could not be loaded")
                                .size(theme.scale(20.0))
                                .color(theme.text_color()),
                        );
                        ui.add_space(4.0);
                        ui.label(
                            RichText::new(err)
                                .size(theme.scale(12.0))
                                .color(theme.muted_color()),
                        );
                        ui.add_space(12.0);
                        if pill_button(ui, theme, "Try again", false).clicked() {
                            *retry = true;
                        }
                    }
                    Some(LyricsState::NotFound) => {
                        ui.add_space(20.0);
                        ui.label(
                            RichText::new("No lyrics found for this track")
                                .size(theme.scale(20.0))
                                .color(theme.text_color()),
                        );
                        ui.add_space(4.0);
                        ui.label(
                            RichText::new(
                                "LRCLIB matches titles and artists, so unusual tags can miss.",
                            )
                            .size(theme.scale(12.0))
                            .color(theme.muted_color()),
                        );
                        ui.add_space(12.0);
                        if pill_button(ui, theme, "Search again", false).clicked() {
                            *retry = true;
                        }
                    }
                    Some(LyricsState::Found(lyrics)) => {
                        if lyrics.instrumental {
                            ui.add_space(24.0);
                            ui.label(
                                RichText::new("Instrumental")
                                    .size(theme.scale(22.0))
                                    .color(theme.text_color()),
                            );
                            ui.add_space(4.0);
                            ui.label(
                                RichText::new("This track has no lyrics.")
                                    .size(theme.scale(12.0))
                                    .color(theme.muted_color()),
                            );
                        } else if lyrics.synced {
                            let elapsed = self.playback_position();
                            let elapsed_ms = (elapsed * 1000.0) as u64;
                            let active = lyrics
                                .lines
                                .iter()
                                .rposition(|line| line.at_ms <= elapsed_ms);
                            let mut active_rect = None;

                            for (index, line) in lyrics.lines.iter().enumerate() {
                                if line.text.is_empty() {
                                    ui.add_space(10.0);
                                    continue;
                                }
                                let is_active = Some(index) == active;
                                let is_past = active.map(|a| index < a).unwrap_or(false);
                                let next_at = lyrics
                                    .lines
                                    .iter()
                                    .skip(index + 1)
                                    .find(|next| !next.text.is_empty())
                                    .map(|next| next.at_ms)
                                    .unwrap_or(line.at_ms + 6_000);
                                let progress = if is_active {
                                    Some(line_progress(
                                        &line.text,
                                        line.at_ms,
                                        next_at,
                                        elapsed,
                                    ))
                                } else {
                                    None
                                };
                                let size = if is_active {
                                    theme.scale(26.0)
                                } else {
                                    theme.scale(20.0)
                                };
                                let base = if is_active {
                                    theme.muted_color()
                                } else if is_past {
                                    dim(theme.muted_color(), 0.55)
                                } else {
                                    dim(theme.muted_color(), 0.85)
                                };
                                let romaji = if self.settings.romaji {
                                    self.romaji.get(&line.text).map(|text| text.as_str())
                                } else {
                                    None
                                };
                                let (response, rect) = lyric_line(
                                    ui,
                                    theme,
                                    &line.text,
                                    size,
                                    is_active,
                                    base,
                                    romaji,
                                    progress,
                                    self.settings.word_glow,
                                );
                                if is_active {
                                    active_rect = Some(rect);
                                }
                                if response.clicked() {
                                    *seek = Some(line.at_ms);
                                }
                                ui.add_space(if is_active { 10.0 } else { 7.0 });
                            }

                            if let Some(rect) = active_rect {
                                if self.last_lyric_line != active.unwrap_or(usize::MAX) {
                                    ui.scroll_to_rect(rect, Some(Align::Center));
                                }
                            }
                            self.last_lyric_line = active.unwrap_or(usize::MAX);

                            ui.add_space(18.0);
                            ui.label(
                                RichText::new("Synced lyrics · click a line to jump to it")
                                    .size(theme.scale(10.5))
                                    .color(theme.muted_color()),
                            );
                        } else if !lyrics.plain.is_empty() {
                            for line in &lyrics.plain {
                                if line.trim().is_empty() {
                                    ui.add_space(6.0);
                                    continue;
                                }
                                let romaji = if self.settings.romaji {
                                    self.romaji.get(line).map(|text| text.as_str())
                                } else {
                                    None
                                };
                                lyric_line(
                                    ui,
                                    theme,
                                    line,
                                    theme.scale(18.0),
                                    false,
                                    dim(theme.muted_color(), 0.9),
                                    romaji,
                                    None,
                                    false,
                                );
                                ui.add_space(4.0);
                            }
                            ui.add_space(16.0);
                            ui.label(
                                RichText::new("Plain lyrics · timed lyrics unavailable")
                                    .size(theme.scale(10.5))
                                    .color(theme.muted_color()),
                            );
                        } else {
                            ui.add_space(24.0);
                            ui.label(
                                RichText::new("No lyrics found for this track")
                                    .size(theme.scale(20.0))
                                    .color(theme.text_color()),
                            );
                        }

                        ui.add_space(10.0);
                        ui.label(
                            RichText::new(format!("Lyrics from {}", lyrics.source))
                                .size(theme.scale(10.0))
                                .color(theme.muted_color()),
                        );
                    }
                }
                ui.add_space(32.0);
            });
    }
}

#[cfg(windows)]
fn apply_windows_titlebar_theme(bg: Color32, text: Color32) {
    use std::ffi::c_void;

    type Bool = i32;
    type Dword = u32;
    type Hwnd = isize;
    type Lparam = isize;

    #[link(name = "kernel32")]
    extern "system" {
        fn GetCurrentThreadId() -> Dword;
    }

    #[link(name = "user32")]
    extern "system" {
        fn EnumThreadWindows(
            dw_thread_id: Dword,
            lpfn: unsafe extern "system" fn(Hwnd, Lparam) -> Bool,
            l_param: Lparam,
        ) -> Bool;
    }

    #[link(name = "dwmapi")]
    extern "system" {
        fn DwmSetWindowAttribute(
            hwnd: Hwnd,
            dw_attribute: Dword,
            pv_attribute: *const c_void,
            cb_attribute: Dword,
        ) -> i32;
    }

    struct Params {
        dark: i32,
        caption_color: u32,
        text_color: u32,
    }

    unsafe extern "system" fn enum_cb(hwnd: Hwnd, l_param: Lparam) -> Bool {
        let params = &*(l_param as *const Params);
        const DWMWA_USE_IMMERSIVE_DARK_MODE: Dword = 20;
        const DWMWA_CAPTION_COLOR: Dword = 35;
        const DWMWA_TEXT_COLOR: Dword = 36;

        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_USE_IMMERSIVE_DARK_MODE,
            &params.dark as *const i32 as *const c_void,
            std::mem::size_of::<i32>() as Dword,
        );
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_CAPTION_COLOR,
            &params.caption_color as *const u32 as *const c_void,
            std::mem::size_of::<u32>() as Dword,
        );
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_TEXT_COLOR,
            &params.text_color as *const u32 as *const c_void,
            std::mem::size_of::<u32>() as Dword,
        );
        1
    }

    let is_dark = ((bg.r() as u32) * 299 + (bg.g() as u32) * 587 + (bg.b() as u32) * 114) / 1000 < 128;
    let params = Params {
        dark: if is_dark { 1 } else { 0 },
        caption_color: ((bg.b() as u32) << 16) | ((bg.g() as u32) << 8) | (bg.r() as u32),
        text_color: ((text.b() as u32) << 16) | ((text.g() as u32) << 8) | (text.r() as u32),
    };

    unsafe {
        let tid = GetCurrentThreadId();
        let _ = EnumThreadWindows(tid, enum_cb, &params as *const Params as Lparam);
    }
}

#[cfg(not(windows))]
fn apply_windows_titlebar_theme(_bg: Color32, _text: Color32) {}

impl eframe::App for SynthismApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.poll_media_events();
        self.handle_keys(ctx);
        self.poll_player();
        self.sync_media_controls();
        self.poll_scan();
        self.poll_art(ctx);
        self.poll_lyrics();
        self.poll_romanize();
        self.poll_downloads();
        self.poll_spotify();
        self.sync_lyrics();

        if self.theme_dirty {
            self.theme.apply(ctx);
            self.theme_dirty = false;
        }

        let titlebar_colors = (self.theme.bg(), self.theme.text_color());
        if self.last_titlebar_colors != Some(titlebar_colors) {
            apply_windows_titlebar_theme(titlebar_colors.0, titlebar_colors.1);
            self.last_titlebar_colors = Some(titlebar_colors);
        }

        self.player_bar(ctx);
        self.side_bar(ctx);
        self.canvas_panel(ctx);
        self.top_bar(ctx);

        let theme = self.theme.clone();
        let scroll_y = self.body_scroll_y;
        egui::CentralPanel::default()
            .frame(egui::Frame::none().fill(theme.bg()))
            .show(ctx, |ui| {
                let panel_rect = ui.max_rect();
                if let Some(bg_tex) = &self.bg_texture {
                    paint_fading_background_image(
                        ui.painter(),
                        panel_rect,
                        bg_tex,
                        theme.bg(),
                        scroll_y,
                    );
                } else if theme.is_liquid_glass() {
                    paint_liquid_glass_backdrop(
                        ui.painter(),
                        panel_rect,
                        theme.bg(),
                        theme.accent(),
                        theme.is_light(),
                        scroll_y,
                    );
                }
                egui::Frame::none()
                    .inner_margin(egui::Margin {
                        left: 32.0,
                        right: 32.0,
                        top: 18.0,
                        bottom: 12.0,
                    })
                    .show(ui, |ui| self.body(ui));
            });

        self.theme_window(ctx);
        self.profile_window(ctx);
        self.spotify_window(ctx);
        self.show_toast(ctx);

        if let Some(at) = self.theme_save_at {
            if at.elapsed() > Duration::from_millis(600) {
                let _ = self.theme.save(&crate::config::theme_path());
                self.theme_save_at = None;
            }
        }
        if let Some(at) = self.settings_save_at {
            if Instant::now() >= at {
                let _ = self.settings.save(&crate::config::settings_path());
                self.settings_save_at = None;
            }
        }

        let playing = self.is_playing();
        let lyrics_view = matches!(self.view, View::Lyrics);
        let lyrics_loading = self
            .lyrics
            .values()
            .any(|state| matches!(state, LyricsState::Loading));
        if (lyrics_view || self.canvas_open) && playing {
            // Smooth word-by-word glow while the lyrics page or canvas is open.
            ctx.request_repaint_after(Duration::from_millis(33));
        } else if playing
            || self.scanning
            || self.theme_open
            || self.profile_open
            || self.spotify_open
            || self.spotify_loading
            || lyrics_view
            || !self.art_pending.is_empty()
            || lyrics_loading
        {
            ctx.request_repaint_after(Duration::from_millis(200));
        } else if self
            .refresh_at
            .map(|at| Instant::now() < at)
            .unwrap_or(false)
        {
            ctx.request_repaint_after(Duration::from_millis(250));
        } else {
            ctx.request_repaint_after(Duration::from_millis(800));
        }
    }
}

// ---------------------------------------------------------------------------
// Small building blocks
// ---------------------------------------------------------------------------

fn strong(text: impl Into<String>, size: f32, color: Color32) -> RichText {
    RichText::new(text)
        .font(FontId::new(size, crate::fonts::heading_family()))
        .color(color)
}

fn time_label(ui: &mut Ui, theme: &Theme, text: String) {
    let (rect, _) = ui.allocate_exact_size(Vec2::new(44.0, 14.0), Sense::hover());
    ui.painter().text(
        rect.center(),
        Align2::CENTER_CENTER,
        text,
        FontId::proportional(theme.scale(10.5)),
        theme.muted_color(),
    );
}

fn toggle_chip(ui: &mut Ui, theme: &Theme, label: &str, on: bool) -> Response {
    let text = RichText::new(label)
        .size(theme.scale(11.0))
        .color(if on {
            theme.accent_text_color()
        } else {
            theme.muted_color()
        });
    let button = egui::Button::new(text)
        .rounding(Rounding::same(999.0))
        .min_size(egui::vec2(0.0, 24.0))
        .fill(if on {
            theme.accent()
        } else {
            Color32::TRANSPARENT
        })
        .stroke(Stroke::new(
            1.0_f32,
            if on {
                theme.accent()
            } else {
                theme.border_color()
            },
        ));
    ui.add(button)
        .on_hover_cursor(egui::CursorIcon::PointingHand)
}

fn dim(color: Color32, factor: f32) -> Color32 {
    Color32::from_rgba_unmultiplied(
        color.r(),
        color.g(),
        color.b(),
        (color.a() as f32 * factor.clamp(0.0, 1.0)) as u8,
    )
}

fn lerp_color(a: Color32, b: Color32, t: f32) -> Color32 {
    let t = t.clamp(0.0, 1.0);
    let mix = |x: u8, y: u8| (x as f32 + (y as f32 - x as f32) * t) as u8;
    Color32::from_rgba_unmultiplied(
        mix(a.r(), b.r()),
        mix(a.g(), b.g()),
        mix(a.b(), b.b()),
        mix(a.a(), b.a()),
    )
}

/// Time-of-day greeting using the user's local clock.
pub(crate) fn greeting_for_hour(hour: u32) -> &'static str {
    match hour {
        5..=11 => "Good morning",
        12..=16 => "Good afternoon",
        _ => "Good evening",
    }
}

fn smoothstep(t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

/// Estimated sweep progress for one lyric line. LRCLIB only has line timings,
/// so the sung duration is estimated from the character count and clamped to
/// the gap before the next line.
fn line_progress(text: &str, at_ms: u64, next_ms: u64, elapsed: f64) -> f32 {
    let visible = text.chars().filter(|ch| !ch.is_whitespace()).count().max(1);
    let singing = (0.16 * visible as f64 + 0.7).clamp(1.4, 8.0);
    let gap = next_ms.saturating_sub(at_ms) as f64 / 1000.0;
    let span = if gap > 0.0 {
        singing.min(gap).max(0.9)
    } else {
        singing
    };
    let start = at_ms as f64 / 1000.0;
    ((elapsed - start) / span).clamp(0.0, 1.0) as f32
}

fn split_lyric_words(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut word = String::new();
    for ch in text.chars() {
        if ch.is_whitespace() {
            if !word.is_empty() {
                push_lyric_chunks(std::mem::take(&mut word), &mut out);
            }
            out.push(ch.to_string());
        } else {
            word.push(ch);
        }
    }
    if !word.is_empty() {
        push_lyric_chunks(word, &mut out);
    }
    if out.is_empty() {
        out.push(text.to_string());
    }
    out
}

/// Japanese and Korean lyrics usually have no spaces, so gliding over a whole
/// line would lose the word-by-word effect. Two-character chunks approximate
/// sung words without inserting visible spaces.
fn push_lyric_chunks(word: String, out: &mut Vec<String>) {
    let script = romanize::detect(&word);
    let chars: Vec<char> = word.chars().collect();
    if matches!(script, Script::Japanese | Script::Korean) && chars.len() > 3 {
        for chunk in chars.chunks(2) {
            out.push(chunk.iter().collect());
        }
    } else {
        out.push(word);
    }
}

/// Paints one lyric line with an optional word-by-word glow and an optional
/// romanization row underneath. Returns the click response and total rect.
#[allow(clippy::too_many_arguments)]
fn lyric_line(
    ui: &mut Ui,
    theme: &Theme,
    text: &str,
    size: f32,
    strong_font: bool,
    base_color: Color32,
    romaji: Option<&str>,
    progress: Option<f32>,
    glow: bool,
) -> (Response, Rect) {
    let tokens = split_lyric_words(text);
    let font = FontId::new(
        size,
        if strong_font {
            crate::fonts::heading_family()
        } else {
            egui::FontFamily::Proportional
        },
    );
    let max_width = ui.available_width().min(800.0).max(240.0);
    let row_height = size * 1.42;
    let romaji_size = (size * 0.54).clamp(9.0, 12.5);

    let (galleys, positions, content_height, romaji_galley) = {
        let painter = ui.painter();
        let galleys: Vec<Arc<egui::Galley>> = tokens
            .iter()
            .map(|token| {
                painter.layout_no_wrap(token.clone(), font.clone(), Color32::WHITE)
            })
            .collect();

        let mut positions: Vec<(usize, egui::Pos2)> = Vec::new();
        let mut x = 0.0f32;
        let mut y = 0.0f32;
        for (index, galley) in galleys.iter().enumerate() {
            let width = galley.size().x;
            if tokens[index].trim().is_empty() {
                if x > 0.0 {
                    x += width;
                }
                continue;
            }
            if x > 0.0 && x + width > max_width {
                x = 0.0;
                y += row_height;
            }
            positions.push((index, egui::pos2(x, y)));
            x += width;
        }

        let romaji_galley = romaji.map(|value| {
            painter.layout(
                value.to_string(),
                FontId::proportional(romaji_size),
                Color32::WHITE,
                max_width,
            )
        });

        (galleys, positions, y + row_height, romaji_galley)
    };

    let romaji_height = romaji_galley
        .as_ref()
        .map(|galley| galley.size().y + 3.0)
        .unwrap_or(0.0);
    let (rect, response) = ui.allocate_exact_size(
        egui::vec2(max_width, content_height + romaji_height),
        Sense::click(),
    );

    let painter = ui.painter();
    let weights: Vec<f32> = tokens
        .iter()
        .map(|token| token.chars().filter(|ch| !ch.is_whitespace()).count() as f32)
        .collect();
    let total_weight = weights.iter().sum::<f32>().max(1.0);
    let mut cumulative = 0.0f32;

    for (index, offset) in &positions {
        let weight = weights[*index];
        let start = cumulative / total_weight;
        cumulative += weight;
        let end = cumulative / total_weight;
        let lit = match progress {
            Some(value) => smoothstep(
                ((value - start) / (end - start).max(0.000_1)).clamp(0.0, 1.0),
            ),
            None => 0.0,
        };

        if glow && progress.is_some() && lit > 0.01 {
            let strength = if lit >= 0.999 {
                0.16
            } else {
                (lit * (1.0 - lit) * 4.0).clamp(0.0, 1.0).sqrt()
            };
            if strength > 0.04 {
                let alpha = (120.0 * strength) as u8;
                let accent = Color32::from_rgba_unmultiplied(
                    theme.accent().r(),
                    theme.accent().g(),
                    theme.accent().b(),
                    alpha,
                );
                let radius = 1.2 + 3.4 * strength;
                for (dx, dy) in [
                    (-1.0, 0.0),
                    (1.0, 0.0),
                    (0.0, -1.0),
                    (0.0, 1.0),
                    (-0.7, -0.7),
                    (0.7, 0.7),
                    (0.7, -0.7),
                    (-0.7, 0.7),
                ] {
                    painter.galley_with_override_text_color(
                        rect.min + offset.to_vec2() + egui::vec2(dx * radius, dy * radius),
                        galleys[*index].clone(),
                        accent,
                    );
                }
            }
        }

        let color = lerp_color(base_color, theme.text_color(), lit);
        painter.galley_with_override_text_color(
            rect.min + offset.to_vec2(),
            galleys[*index].clone(),
            color,
        );
    }

    if let Some(galley) = romaji_galley {
        let color = if progress.is_some() {
            dim(theme.text_color(), 0.52)
        } else {
            dim(theme.muted_color(), 0.72)
        };
        painter.galley_with_override_text_color(
            rect.min + egui::vec2(0.0, content_height),
            galley,
            color,
        );
    }

    (response, rect)
}

fn load_avatar_texture(
    ctx: &egui::Context,
    path: &std::path::Path,
) -> Option<TextureHandle> {
    let bytes = std::fs::read(path).ok()?;
    let image = image::load_from_memory(&bytes).ok()?.thumbnail(256, 256);
    let image = image.to_rgba8();
    let size = [image.width() as usize, image.height() as usize];
    let color = egui::ColorImage::from_rgba_unmultiplied(size, image.as_raw());
    Some(ctx.load_texture(
        "profile-avatar",
        color,
        egui::TextureOptions::LINEAR,
    ))
}

fn load_app_logo_texture(ctx: &egui::Context) -> TextureHandle {
    let bytes = include_bytes!("../assets/logo-rounded.png");
    let image = image::load_from_memory(bytes)
        .expect("bundled app logo must be a valid image")
        .to_rgba8();
    let size = [image.width() as usize, image.height() as usize];
    let color = egui::ColorImage::from_rgba_unmultiplied(size, image.as_raw());
    ctx.load_texture(
        "app-logo",
        color,
        egui::TextureOptions::LINEAR,
    )
}

fn pill_button(ui: &mut Ui, theme: &Theme, label: &str, filled: bool) -> Response {
    let text = RichText::new(label)
        .size(theme.scale(12.0))
        .color(if filled {
            theme.accent_text_color()
        } else {
            theme.text_color()
        });
    let mut button = egui::Button::new(text)
        .rounding(Rounding::same(999.0))
        .min_size(egui::vec2(0.0, theme.scale(32.0)));
    button = if filled {
        button.fill(theme.accent())
    } else {
        button
            .fill(Color32::TRANSPARENT)
            .stroke(Stroke::new(1.0_f32, theme.border_color()))
    };
    ui.add(button)
        .on_hover_cursor(egui::CursorIcon::PointingHand)
}

fn small_action(ui: &mut Ui, theme: &Theme, label: &str) -> Response {
    ui.add(
        egui::Button::new(
            RichText::new(label)
                .size(theme.scale(11.0))
                .color(theme.text_color()),
        )
        .rounding(Rounding::same(6.0))
        .fill(theme.surface_alt())
        .min_size(egui::vec2(0.0, 26.0)),
    )
    .on_hover_cursor(egui::CursorIcon::PointingHand)
}

fn pill_icon_toggle(
    ui: &mut Ui,
    theme: &Theme,
    glyph: &str,
    active: bool,
    tooltip: &str,
) -> Response {
    let (rect, response) = ui.allocate_exact_size(Vec2::splat(28.0), Sense::click());
    let bg = if active {
        theme.accent()
    } else if response.hovered() {
        theme.surface_alt()
    } else {
        Color32::TRANSPARENT
    };
    if bg != Color32::TRANSPARENT {
        ui.painter()
            .circle_filled(rect.center(), rect.width() * 0.5, bg);
    }
    let fg = if active {
        theme.accent_text_color()
    } else if response.hovered() {
        theme.text_color()
    } else {
        theme.muted_color()
    };
    ui.painter().text(
        rect.center(),
        Align2::CENTER_CENTER,
        glyph,
        FontId::new(theme.scale(13.5), crate::fonts::heading_family()),
        fg,
    );
    response
        .on_hover_text(tooltip)
        .on_hover_cursor(egui::CursorIcon::PointingHand)
}

fn section_header(ui: &mut Ui, theme: &Theme, label: &str) {
    ui.add_space(2.0);
    ui.label(
        RichText::new(label)
            .size(theme.scale(9.5))
            .color(theme.muted_color()),
    );
    ui.add_space(2.0);
}

fn nav_row(
    ui: &mut Ui,
    theme: &Theme,
    icon: Icon,
    label: &str,
    active: bool,
    trailing: Option<String>,
) -> bool {
    let (rect, response) = ui.allocate_exact_size(
        Vec2::new(ui.available_width(), theme.scale(38.0)),
        Sense::click(),
    );
    if active || response.hovered() {
        ui.painter()
            .rect_filled(rect, Rounding::same(6.0), theme.surface_alt());
    }
    let color = if active {
        theme.text_color()
    } else {
        theme.muted_color()
    };
    let icon_rect = Rect::from_center_size(
        egui::pos2(rect.left() + 20.0, rect.center().y),
        Vec2::splat(18.0),
    );
    paint_icon(ui.painter(), icon_rect, icon, color);
    let painter = ui.painter();
    painter.text(
        egui::pos2(rect.left() + 40.0, rect.center().y),
        Align2::LEFT_CENTER,
        label,
        FontId::new(theme.scale(13.0), crate::fonts::heading_family()),
        color,
    );
    if let Some(trailing) = trailing {
        painter.text(
            egui::pos2(rect.right() - 10.0, rect.center().y),
            Align2::RIGHT_CENTER,
            trailing,
            FontId::proportional(theme.scale(10.5)),
            theme.muted_color(),
        );
    }
    response
        .on_hover_cursor(egui::CursorIcon::PointingHand)
        .clicked()
}

fn library_album_row(
    ui: &mut Ui,
    theme: &Theme,
    album: &AlbumSummary,
    cover: Option<&TextureHandle>,
) -> bool {
    let (rect, response) = ui.allocate_exact_size(
        Vec2::new(ui.available_width(), 54.0),
        Sense::click(),
    );
    if response.hovered() {
        ui.painter()
            .rect_filled(rect, Rounding::same(6.0), theme.surface_alt());
    }

    let cover_rect = Rect::from_center_size(
        egui::pos2(rect.left() + 22.0, rect.center().y),
        Vec2::splat(40.0),
    );
    draw_cover(
        ui,
        theme,
        cover_rect,
        &album.album,
        cover,
        Rounding::same(4.0),
    );

    let text_x = cover_rect.right() + 10.0;
    let clip = Rect::from_min_max(
        egui::pos2(text_x, rect.top() + 8.0),
        egui::pos2(rect.right() - 8.0, rect.bottom() - 6.0),
    );
    let painter = ui.painter();
    painter.with_clip_rect(clip).text(
        egui::pos2(text_x, rect.center().y - 8.0),
        Align2::LEFT_CENTER,
        &album.album,
        FontId::new(theme.scale(12.5), crate::fonts::heading_family()),
        theme.text_color(),
    );
    painter.with_clip_rect(clip).text(
        egui::pos2(text_x, rect.center().y + 9.0),
        Align2::LEFT_CENTER,
        &album.artist,
        FontId::proportional(theme.scale(10.5)),
        theme.muted_color(),
    );

    response
        .on_hover_cursor(egui::CursorIcon::PointingHand)
        .clicked()
}

fn artist_card(ui: &mut Ui, theme: &Theme, artist: &ArtistSummary, width: f32) -> bool {
    let height = width + 42.0;
    let (rect, response) =
        ui.allocate_exact_size(Vec2::new(width, height), Sense::click());
    let diameter = (width - 24.0).max(40.0);
    let circle_rect = Rect::from_center_size(
        egui::pos2(rect.center().x, rect.top() + 10.0 + diameter / 2.0),
        Vec2::splat(diameter),
    );
    let painter = ui.painter();
    painter.circle_filled(
        circle_rect.center(),
        diameter / 2.0,
        placeholder_color(theme, &artist.name),
    );
    painter.text(
        circle_rect.center(),
        Align2::CENTER_CENTER,
        initials(&artist.name),
        FontId::new(
            (diameter * 0.28).max(12.0),
            crate::fonts::heading_family(),
        ),
        theme.text_color().gamma_multiply(0.9),
    );

    let clip = Rect::from_min_max(
        egui::pos2(rect.left() + 8.0, circle_rect.bottom() + 8.0),
        egui::pos2(rect.right() - 6.0, rect.bottom()),
    );
    painter.with_clip_rect(clip).text(
        egui::pos2(rect.left() + 8.0, circle_rect.bottom() + 9.0),
        Align2::LEFT_TOP,
        &artist.name,
        FontId::new(theme.scale(14.0), crate::fonts::heading_family()),
        theme.text_color(),
    );
    painter.with_clip_rect(clip).text(
        egui::pos2(rect.left() + 8.0, circle_rect.bottom() + 29.0),
        Align2::LEFT_TOP,
        format!("{} tracks", artist.tracks),
        FontId::proportional(theme.scale(10.5)),
        theme.muted_color(),
    );

    response
        .on_hover_cursor(egui::CursorIcon::PointingHand)
        .clicked()
}

fn track_header(ui: &mut Ui, theme: &Theme, show_album: bool) {
    let (rect, _) = ui.allocate_exact_size(
        Vec2::new(ui.available_width(), 30.0),
        Sense::hover(),
    );
    let color = theme.muted_color();
    let font = FontId::proportional(theme.scale(10.0));
    let painter = ui.painter();
    painter.text(
        egui::pos2(rect.left() + 17.0, rect.center().y),
        Align2::CENTER_CENTER,
        "#",
        font.clone(),
        color,
    );
    painter.text(
        egui::pos2(rect.left() + 82.0, rect.center().y),
        Align2::LEFT_CENTER,
        "TITLE",
        font.clone(),
        color,
    );
    if show_album {
        painter.text(
            egui::pos2(rect.left() + rect.width() * 0.62, rect.center().y),
            Align2::LEFT_CENTER,
            "ALBUM",
            font.clone(),
            color,
        );
    }
    painter.text(
        egui::pos2(rect.right() - 18.0, rect.center().y),
        Align2::RIGHT_CENTER,
        "TIME",
        font,
        color,
    );
    painter.line_segment(
        [
            egui::pos2(rect.left(), rect.bottom() - 1.0),
            egui::pos2(rect.right(), rect.bottom() - 1.0),
        ],
        Stroke::new(1.0_f32, theme.border_color()),
    );
}

fn track_table(
    ui: &mut Ui,
    theme: &Theme,
    tracks: &[Track],
    show_album: bool,
    current_id: Option<i64>,
    playing: bool,
    art: &HashMap<String, TextureHandle>,
    salt: &str,
    row_height: f32,
) -> (Option<usize>, Vec<(String, PathBuf)>) {
    if tracks.is_empty() {
        ui.add_space(22.0);
        ui.label(
            RichText::new("No tracks here yet.")
                .size(theme.scale(13.0))
                .color(theme.muted_color()),
        );
        return (None, Vec::new());
    }

    track_header(ui, theme, show_album);
    let time = ui.input(|input| input.time);
    let mut clicked = None;
    let mut requests = Vec::new();

    ScrollArea::vertical()
        .id_salt(salt)
        .auto_shrink([false, false])
        .show_rows(ui, row_height, tracks.len(), |ui, range| {
            ui.spacing_mut().item_spacing.y = 0.0;
            for index in range {
                let track = &tracks[index];
                let key = track.path.to_string_lossy();
                let texture = art.get(key.as_ref());
                if track_row(
                    ui,
                    theme,
                    track,
                    index,
                    Some(track.id) == current_id,
                    playing,
                    time,
                    texture,
                    row_height,
                    show_album,
                    &mut requests,
                ) {
                    clicked = Some(index);
                }
            }
        });

    (clicked, requests)
}

#[allow(clippy::too_many_arguments)]
fn track_row(
    ui: &mut Ui,
    theme: &Theme,
    track: &Track,
    index: usize,
    current: bool,
    playing: bool,
    time: f64,
    texture: Option<&TextureHandle>,
    row_height: f32,
    show_album: bool,
    requests: &mut Vec<(String, PathBuf)>,
) -> bool {
    let (rect, response) =
        ui.allocate_exact_size(Vec2::new(ui.available_width(), row_height), Sense::click());
    let hovered = response.hovered();

    if hovered || current {
        let fill = if current {
            blend(theme.surface(), theme.accent(), 0.08)
        } else {
            theme.surface_alt()
        };
        ui.painter()
            .rect_filled(rect, Rounding::same(4.0), fill);
    }

    let key = track.path.to_string_lossy();
    if texture.is_none() && ui.is_rect_visible(rect) {
        requests.push((key.clone().into_owned(), track.path.clone()));
    }

    let center_y = rect.center().y;
    let number_center = egui::pos2(rect.left() + 17.0, center_y);
    if hovered {
        paint_play_triangle(ui.painter(), number_center, 5.5, theme.accent());
    } else if current {
        for bar in 0..3 {
            let phase = (time * 5.0 + bar as f64 * 1.1) as f32;
            let height = if playing {
                4.0 + 7.0 * (phase.sin() * 0.5 + 0.5)
            } else {
                7.0
            };
            let bar_center =
                number_center + egui::vec2((bar as f32 - 1.0) * 4.0, 0.0);
            ui.painter().rect_filled(
                Rect::from_center_size(bar_center, egui::vec2(2.0, height)),
                Rounding::same(1.0),
                theme.accent(),
            );
        }
    } else {
        ui.painter().text(
            number_center,
            Align2::CENTER_CENTER,
            format!("{}", index + 1),
            FontId::proportional(theme.scale(11.0)),
            theme.muted_color(),
        );
    }

    let cover_rect = Rect::from_center_size(
        egui::pos2(rect.left() + 54.0, center_y),
        Vec2::splat(40.0),
    );
    draw_cover(
        ui,
        theme,
        cover_rect,
        &track.title,
        texture,
        Rounding::same(3.0),
    );

    let title_x = cover_rect.right() + 10.0;
    let album_x = rect.left() + rect.width() * 0.62;
    let title_right = if show_album {
        album_x - 12.0
    } else {
        rect.right() - 70.0
    };
    let title_clip = Rect::from_min_max(
        egui::pos2(title_x, rect.top() + 6.0),
        egui::pos2(title_right.max(title_x + 10.0), rect.bottom() - 4.0),
    );
    let painter = ui.painter();
    painter.with_clip_rect(title_clip).text(
        egui::pos2(title_x, center_y - 8.0),
        Align2::LEFT_CENTER,
        &track.title,
        FontId::proportional(theme.scale(13.5)),
        if current {
            theme.accent()
        } else {
            theme.text_color()
        },
    );
    painter.with_clip_rect(title_clip).text(
        egui::pos2(title_x, center_y + 9.0),
        Align2::LEFT_CENTER,
        &track.artist,
        FontId::proportional(theme.scale(11.0)),
        theme.muted_color(),
    );

    if show_album {
        let album_clip = Rect::from_min_max(
            egui::pos2(album_x, rect.top() + 6.0),
            egui::pos2(rect.right() - 70.0, rect.bottom() - 4.0),
        );
        painter.with_clip_rect(album_clip).text(
            egui::pos2(album_x, center_y),
            Align2::LEFT_CENTER,
            &track.album,
            FontId::proportional(theme.scale(11.5)),
            theme.muted_color(),
        );
    }

    painter.text(
        egui::pos2(rect.right() - 18.0, center_y),
        Align2::RIGHT_CENTER,
        format_duration(Duration::from_millis(track.duration_ms)),
        FontId::proportional(theme.scale(11.0)),
        theme.muted_color(),
    );

    response
        .on_hover_cursor(egui::CursorIcon::PointingHand)
        .clicked()
}

#[allow(clippy::too_many_arguments)]
fn queue_row(
    ui: &mut Ui,
    theme: &Theme,
    item: &QueueItem,
    index: usize,
    current: bool,
    playing: bool,
    time: f64,
    texture: Option<&TextureHandle>,
    row_height: f32,
    requests: &mut Vec<(String, PathBuf)>,
) -> bool {
    let (rect, response) =
        ui.allocate_exact_size(Vec2::new(ui.available_width(), row_height), Sense::click());
    let hovered = response.hovered();

    if hovered || current {
        let fill = if current {
            blend(theme.surface(), theme.accent(), 0.08)
        } else {
            theme.surface_alt()
        };
        ui.painter()
            .rect_filled(rect, Rounding::same(4.0), fill);
    }

    let key = item.path.to_string_lossy();
    if texture.is_none() && ui.is_rect_visible(rect) {
        requests.push((key.clone().into_owned(), item.path.clone()));
    }

    let center_y = rect.center().y;
    let number_center = egui::pos2(rect.left() + 17.0, center_y);
    if hovered {
        paint_play_triangle(ui.painter(), number_center, 5.5, theme.accent());
    } else if current {
        for bar in 0..3 {
            let phase = (time * 5.0 + bar as f64 * 1.1) as f32;
            let height = if playing {
                4.0 + 7.0 * (phase.sin() * 0.5 + 0.5)
            } else {
                7.0
            };
            let bar_center =
                number_center + egui::vec2((bar as f32 - 1.0) * 4.0, 0.0);
            ui.painter().rect_filled(
                Rect::from_center_size(bar_center, egui::vec2(2.0, height)),
                Rounding::same(1.0),
                theme.accent(),
            );
        }
    } else {
        ui.painter().text(
            number_center,
            Align2::CENTER_CENTER,
            format!("{}", index + 1),
            FontId::proportional(theme.scale(11.0)),
            theme.muted_color(),
        );
    }

    let cover_rect = Rect::from_center_size(
        egui::pos2(rect.left() + 54.0, center_y),
        Vec2::splat(40.0),
    );
    draw_cover(
        ui,
        theme,
        cover_rect,
        &item.title,
        texture,
        Rounding::same(3.0),
    );

    let title_x = cover_rect.right() + 10.0;
    let clip = Rect::from_min_max(
        egui::pos2(title_x, rect.top() + 6.0),
        egui::pos2(rect.right() - 70.0, rect.bottom() - 4.0),
    );
    let painter = ui.painter();
    painter.with_clip_rect(clip).text(
        egui::pos2(title_x, center_y - 8.0),
        Align2::LEFT_CENTER,
        &item.title,
        FontId::proportional(theme.scale(13.5)),
        if current {
            theme.accent()
        } else {
            theme.text_color()
        },
    );
    painter.with_clip_rect(clip).text(
        egui::pos2(title_x, center_y + 9.0),
        Align2::LEFT_CENTER,
        &item.artist,
        FontId::proportional(theme.scale(11.0)),
        theme.muted_color(),
    );
    painter.text(
        egui::pos2(rect.right() - 18.0, center_y),
        Align2::RIGHT_CENTER,
        format_duration(item.duration),
        FontId::proportional(theme.scale(11.0)),
        theme.muted_color(),
    );

    response
        .on_hover_cursor(egui::CursorIcon::PointingHand)
        .clicked()
}

// ---------------------------------------------------------------------------
// Painting helpers
// ---------------------------------------------------------------------------

fn draw_cover(
    ui: &mut Ui,
    theme: &Theme,
    rect: Rect,
    seed: &str,
    texture: Option<&TextureHandle>,
    rounding: Rounding,
) {
    match texture {
        Some(texture) => {
            let sized = egui::load::SizedTexture::new(texture.id(), rect.size());
            egui::Image::new(sized)
                .rounding(rounding)
                .paint_at(ui, rect);
        }
        None => {
            ui.painter()
                .rect_filled(rect, rounding, placeholder_color(theme, seed));
            ui.painter().text(
                rect.center(),
                Align2::CENTER_CENTER,
                initials(seed),
                FontId::new(
                    (rect.height() * 0.28).max(8.0),
                    crate::fonts::heading_family(),
                ),
                theme.text_color().gamma_multiply(0.85),
            );
        }
    }
}

fn paint_play_triangle(painter: &egui::Painter, center: egui::Pos2, size: f32, color: Color32) {
    painter.add(Shape::convex_polygon(
        vec![
            center + egui::vec2(-size * 0.42, -size),
            center + egui::vec2(-size * 0.42, size),
            center + egui::vec2(size * 0.78, 0.0),
        ],
        color,
        Stroke::NONE,
    ));
}

fn play_circle(ui: &mut Ui, theme: &Theme, playing: bool, size: f32) -> Response {
    let (rect, response) = ui.allocate_exact_size(Vec2::splat(size), Sense::click());
    let fill = theme.text_color();
    let fill = if response.hovered() {
        fill
    } else {
        fill.gamma_multiply(0.92)
    };
    ui.painter()
        .circle_filled(rect.center(), size / 2.0, fill);

    let ink = theme.bg();
    if playing {
        let bar = egui::vec2(size * 0.11, size * 0.34);
        ui.painter().rect_filled(
            Rect::from_center_size(
                rect.center() + egui::vec2(-bar.x * 0.85, 0.0),
                bar,
            ),
            Rounding::same(1.0),
            ink,
        );
        ui.painter().rect_filled(
            Rect::from_center_size(
                rect.center() + egui::vec2(bar.x * 0.85, 0.0),
                bar,
            ),
            Rounding::same(1.0),
            ink,
        );
    } else {
        paint_play_triangle(ui.painter(), rect.center() + egui::vec2(size * 0.03, 0.0), size * 0.2, ink);
    }

    response.on_hover_cursor(egui::CursorIcon::PointingHand)
}

fn step_button(ui: &mut Ui, theme: &Theme, forward: bool) -> Response {
    icon_button(
        ui,
        theme,
        if forward { Icon::Next } else { Icon::Prev },
        34.0,
        false,
        if forward { "Next" } else { "Previous" },
    )
}

fn shuffle_button(ui: &mut Ui, theme: &Theme, active: bool) -> Response {
    let (rect, response) = ui.allocate_exact_size(Vec2::splat(30.0), Sense::click());
    let color = if active {
        theme.accent()
    } else if response.hovered() {
        theme.text_color()
    } else {
        theme.muted_color()
    };
    paint_shuffle_icon(ui.painter(), rect, color);
    if active {
        ui.painter().circle_filled(
            egui::pos2(rect.center().x, rect.bottom() - 2.0),
            2.0,
            theme.accent(),
        );
    }
    response
        .on_hover_text(if active { "Shuffle on" } else { "Shuffle off" })
        .on_hover_cursor(egui::CursorIcon::PointingHand)
}

fn paint_shuffle_icon(painter: &egui::Painter, rect: Rect, color: Color32) {
    let c = rect.center();
    let s = rect.width() * 0.27;
    let stroke = Stroke::new(1.6_f32, color);
    // Crossing curves (two lines)
    painter.add(Shape::line(
        vec![
            c + egui::vec2(-s, -s * 0.6),
            c + egui::vec2(-s * 0.25, -s * 0.6),
            c + egui::vec2(s * 0.35, s * 0.6),
            c + egui::vec2(s, s * 0.6),
        ],
        stroke,
    ));
    painter.add(Shape::line(
        vec![
            c + egui::vec2(-s, s * 0.6),
            c + egui::vec2(-s * 0.25, s * 0.6),
            c + egui::vec2(s * 0.35, -s * 0.6),
            c + egui::vec2(s, -s * 0.6),
        ],
        stroke,
    ));
    // Arrowheads on the right
    for dy in [-s * 0.6, s * 0.6] {
        let tip = c + egui::vec2(s + 1.5, dy);
        painter.add(Shape::convex_polygon(
            vec![
                tip,
                tip + egui::vec2(-4.0, -2.8),
                tip + egui::vec2(-4.0, 2.8),
            ],
            color,
            Stroke::NONE,
        ));
    }
}

fn repeat_button(ui: &mut Ui, theme: &Theme, mode: RepeatMode) -> Response {
    let (rect, response) = ui.allocate_exact_size(Vec2::splat(30.0), Sense::click());
    let color = if mode != RepeatMode::Off {
        theme.accent()
    } else if response.hovered() {
        theme.text_color()
    } else {
        theme.muted_color()
    };
    paint_repeat_icon(ui.painter(), rect, color);
    if mode == RepeatMode::One {
        ui.painter().text(
            rect.center(),
            Align2::CENTER_CENTER,
            "1",
            FontId::new(theme.scale(8.0), crate::fonts::heading_family()),
            color,
        );
    }
    let tip = match mode {
        RepeatMode::Off => "Repeat off",
        RepeatMode::All => "Repeat all",
        RepeatMode::One => "Repeat one",
    };
    response
        .on_hover_text(tip)
        .on_hover_cursor(egui::CursorIcon::PointingHand)
}

fn paint_repeat_icon(painter: &egui::Painter, rect: Rect, color: Color32) {
    let center = rect.center();
    let radius = rect.width() * 0.27;
    let start = -0.85_f32;
    let end = std::f32::consts::TAU - 0.75;
    painter.add(Shape::line(
        arc_points(center, radius, start, end, 26),
        Stroke::new(1.5_f32, color),
    ));
    let tip = center + egui::vec2(end.cos(), end.sin()) * radius;
    let tangent = egui::vec2(-end.sin(), end.cos());
    let normal = egui::vec2(end.cos(), end.sin());
    painter.add(Shape::convex_polygon(
        vec![
            tip + tangent * 3.6,
            tip - normal * 3.0 + tangent * 0.4,
            tip + normal * 3.0 + tangent * 0.4,
        ],
        color,
        Stroke::NONE,
    ));
}

fn seek_bar(
    ui: &mut Ui,
    theme: &Theme,
    width: f32,
    elapsed: f64,
    duration: f64,
    preview: &mut Option<f64>,
) -> Option<f64> {
    let (rect, response) =
        ui.allocate_exact_size(Vec2::new(width.max(60.0), 20.0), Sense::click_and_drag());
    let line = Rect::from_center_size(rect.center(), Vec2::new(rect.width(), 4.0));
    let painter = ui.painter();

    painter.rect_filled(line, Rounding::same(2.0), theme.border_color());

    if duration > 0.0 {
        let pointer_pos = response
            .interact_pointer_pos()
            .or_else(|| {
                if response.clicked() || response.drag_stopped() {
                    ui.ctx().input(|i| i.pointer.latest_pos())
                } else {
                    None
                }
            });
        if let Some(pointer) = pointer_pos {
            if response.dragged() || response.clicked() || response.drag_stopped() {
                let value = ((pointer.x - line.left()) / line.width()).clamp(0.0, 1.0) as f64;
                *preview = Some(value * duration);
            }
        }
    }

    let shown = preview.unwrap_or(elapsed).clamp(0.0, duration.max(0.0));
    let fraction = if duration > 0.0 {
        (shown / duration) as f32
    } else {
        0.0
    };
    let filled = Rect::from_min_size(line.min, Vec2::new(line.width() * fraction, line.height()));
    painter.rect_filled(filled, Rounding::same(2.0), theme.accent());

    if response.hovered() || response.dragged() {
        let knob_x = line.left() + line.width() * fraction;
        painter.circle_filled(
            egui::pos2(knob_x, rect.center().y),
            6.0,
            theme.text_color(),
        );
    }

    let response = response.on_hover_cursor(egui::CursorIcon::PointingHand);
    if duration > 0.0 && (response.drag_stopped() || response.clicked()) {
        preview.take()
    } else {
        None
    }
}

fn volume_bar(ui: &mut Ui, theme: &Theme, width: f32, volume: f32) -> Option<f32> {
    let (rect, response) =
        ui.allocate_exact_size(Vec2::new(width.max(48.0), 14.0), Sense::click_and_drag());
    let line = Rect::from_center_size(rect.center(), Vec2::new(rect.width(), 3.0));
    let painter = ui.painter();

    painter.rect_filled(line, Rounding::same(2.0), theme.border_color());
    let fraction = volume.clamp(0.0, 1.0);
    let filled = Rect::from_min_size(line.min, Vec2::new(line.width() * fraction, line.height()));
    painter.rect_filled(filled, Rounding::same(2.0), theme.text_color());

    let mut result = None;
    if let Some(pointer) = response.interact_pointer_pos() {
        if response.dragged() || response.clicked() {
            let value = ((pointer.x - line.left()) / line.width()).clamp(0.0, 1.0);
            result = Some(value);
        }
    }

    if response.hovered() || response.dragged() {
        let shown = result.unwrap_or(fraction);
        painter.circle_filled(
            egui::pos2(line.left() + line.width() * shown, rect.center().y),
            4.0,
            theme.text_color(),
        );
    }

    result
}

fn divider(ui: &mut Ui, theme: &Theme) {
    let (rect, _) = ui.allocate_exact_size(
        Vec2::new(ui.available_width(), 1.0),
        Sense::hover(),
    );
    ui.painter()
        .rect_filled(rect, Rounding::same(0.5), theme.border_color());
}

fn empty_card(ui: &mut Ui, theme: &Theme, title: &str, body: &str) {
    egui::Frame::none()
        .fill(theme.surface())
        .rounding(Rounding::same(12.0))
        .inner_margin(egui::Margin::same(26.0))
        .show(ui, |ui| {
            ui.set_max_width(560.0);
            ui.label(strong(title, theme.scale(21.0), theme.text_color()));
            ui.add_space(6.0);
            ui.label(
                RichText::new(body)
                    .size(theme.scale(12.5))
                    .color(theme.muted_color()),
            );
        });
}

fn paint_gradient(_ui: &Ui, _height: f32, _top: Color32, _bottom: Color32) {
    // CentralPanel handles the full-bleed background & gradient fade.
}

fn paint_glass_rim(painter: &egui::Painter, rect: Rect, rounding: f32, is_light: bool) {
    // iOS 26 specular rim: bright upper-left bevel, softer sides, subtle lower-right catch-light
    let top_alpha = if is_light { 215 } else { 115 };
    let side_alpha = if is_light { 105 } else { 42 };
    let inset = rect.shrink(0.5);

    // Base subtle specular border
    painter.rect_stroke(
        inset,
        Rounding::same(rounding),
        Stroke::new(
            1.0_f32,
            Color32::from_rgba_unmultiplied(255, 255, 255, side_alpha),
        ),
    );
    // Top-edge luminous rim highlight (simulates light catching upper glass bevel)
    let r = rounding.min(inset.width() * 0.45).min(inset.height() * 0.45);
    painter.line_segment(
        [
            egui::pos2(inset.left() + r, inset.top()),
            egui::pos2(inset.right() - r, inset.top()),
        ],
        Stroke::new(
            1.25_f32,
            Color32::from_rgba_unmultiplied(255, 255, 255, top_alpha),
        ),
    );
    // Subtle lower-right catch-light
    painter.line_segment(
        [
            egui::pos2(inset.left() + r, inset.bottom()),
            egui::pos2(inset.right() - r, inset.bottom()),
        ],
        Stroke::new(
            0.9_f32,
            Color32::from_rgba_unmultiplied(255, 255, 255, top_alpha / 2),
        ),
    );
}

fn paint_liquid_glass_backdrop(
    painter: &egui::Painter,
    panel_rect: Rect,
    bg: Color32,
    accent: Color32,
    is_light: bool,
    scroll_y: f32,
) {
    let clipped = painter.with_clip_rect(panel_rect);
    let grad_h = (panel_rect.height() * 0.78).clamp(280.0, 560.0);
    let top_y = panel_rect.top() - scroll_y * 0.7;

    let (top, mid, bottom) = if is_light {
        (
            Color32::from_rgb(132, 192, 250),
            Color32::from_rgb(184, 218, 252),
            bg,
        )
    } else {
        (
            blend(bg, accent, 0.28),
            blend(bg, Color32::from_rgb(124, 92, 246), 0.14),
            bg,
        )
    };

    let bands = 36;
    for index in 0..bands {
        let t0 = index as f32 / bands as f32;
        let t1 = (index + 1) as f32 / bands as f32;
        let col = if t1 < 0.55 {
            blend(top, mid, t1 / 0.55)
        } else {
            blend(mid, bottom, (t1 - 0.55) / 0.45)
        };
        let band = Rect::from_min_max(
            egui::pos2(panel_rect.left(), top_y + grad_h * t0),
            egui::pos2(panel_rect.right(), top_y + grad_h * t1),
        );
        clipped.rect_filled(band, Rounding::same(0.0), col);
    }
}

fn paint_fading_background_image(
    painter: &egui::Painter,
    panel_rect: Rect,
    texture: &TextureHandle,
    bg: Color32,
    scroll_y: f32,
) {
    let clipped = painter.with_clip_rect(panel_rect);
    let banner_h = (panel_rect.height() * 0.62).clamp(240.0, 440.0);
    let top_y = panel_rect.top() - scroll_y * 0.7;
    if top_y + banner_h <= panel_rect.top() {
        return;
    }
    let banner_rect = Rect::from_min_size(
        egui::pos2(panel_rect.left(), top_y),
        Vec2::new(panel_rect.width(), banner_h),
    );

    // Aspect-fill UV calculation so the image never stretches
    let tex_size = texture.size_vec2();
    let tex_aspect = (tex_size.x / tex_size.y.max(1.0)).max(0.01);
    let rect_aspect = (banner_rect.width() / banner_rect.height().max(1.0)).max(0.01);
    let uv = if rect_aspect > tex_aspect {
        let h_frac = tex_aspect / rect_aspect;
        let pad = (1.0 - h_frac) * 0.5;
        Rect::from_min_max(egui::pos2(0.0, pad), egui::pos2(1.0, 1.0 - pad))
    } else {
        let w_frac = rect_aspect / tex_aspect;
        let pad = (1.0 - w_frac) * 0.5;
        Rect::from_min_max(egui::pos2(pad, 0.0), egui::pos2(1.0 - pad, 1.0))
    };

    clipped.image(
        texture.id(),
        banner_rect,
        uv,
        Color32::from_rgba_unmultiplied(255, 255, 255, 165),
    );

    // Smooth vertical gradient fade from subtle tint at top to 100% theme bg at bottom
    let bands = 36;
    for index in 0..bands {
        let t0 = index as f32 / bands as f32;
        let t1 = (index + 1) as f32 / bands as f32;
        // Ease-in-out curve for a silky fade into theme.bg()
        let eased = t1 * t1 * (3.0 - 2.0 * t1);
        let alpha = (35.0 + eased * 220.0).round().clamp(0.0, 255.0) as u8;
        let band = Rect::from_min_max(
            egui::pos2(banner_rect.left(), banner_rect.top() + banner_rect.height() * t0),
            egui::pos2(banner_rect.right(), banner_rect.top() + banner_rect.height() * t1),
        );
        clipped.rect_filled(
            band,
            Rounding::same(0.0),
            Color32::from_rgba_unmultiplied(bg.r(), bg.g(), bg.b(), alpha),
        );
    }
}

fn load_bg_texture(ctx: &egui::Context, path: &Path) -> Option<TextureHandle> {
    let bytes = std::fs::read(path).ok()?;
    let img = image::load_from_memory(&bytes).ok()?;
    let resized = img.resize(1600, 900, image::imageops::FilterType::Triangle);
    let rgba = resized.to_rgba8();
    let size = [rgba.width() as usize, rgba.height() as usize];
    let color_image = egui::ColorImage::from_rgba_unmultiplied(size, rgba.as_raw());
    Some(ctx.load_texture("theme_bg_image", color_image, egui::TextureOptions::LINEAR))
}

fn icon_button(
    ui: &mut Ui,
    theme: &Theme,
    icon: Icon,
    size: f32,
    active: bool,
    tooltip: &str,
) -> Response {
    let (rect, response) = ui.allocate_exact_size(Vec2::splat(size), Sense::click());
    let color = if active {
        theme.accent()
    } else if response.hovered() {
        theme.text_color()
    } else {
        theme.muted_color()
    };
    paint_icon(ui.painter(), rect.shrink(size * 0.16), icon, color);
    response
        .on_hover_text(tooltip)
        .on_hover_cursor(egui::CursorIcon::PointingHand)
}

fn circle_icon_button(
    ui: &mut Ui,
    theme: &Theme,
    icon: Icon,
    size: f32,
    enabled: bool,
    tooltip: &str,
) -> Response {
    let (rect, response) = ui.allocate_exact_size(Vec2::splat(size), Sense::click());
    let hovered = response.hovered() && enabled;
    if hovered {
        ui.painter()
            .circle_filled(rect.center(), size / 2.0, theme.surface_alt());
    }
    let color = if !enabled {
        theme.muted_color().gamma_multiply(0.4)
    } else if hovered {
        theme.text_color()
    } else {
        theme.muted_color()
    };
    paint_icon(ui.painter(), rect.shrink(size * 0.22), icon, color);
    response
        .on_hover_text(tooltip)
        .on_hover_cursor(egui::CursorIcon::PointingHand)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Icon {
    Home,
    Search,
    Download,
    Library,
    Plus,
    ChevronLeft,
    ChevronRight,
    Prev,
    Next,
    Queue,
    Mic,
    Volume,
    VolumeMuted,
    Fullscreen,
    Music,
    List,
    Canvas,
}

fn arc_points(
    center: egui::Pos2,
    radius: f32,
    start: f32,
    end: f32,
    segments: usize,
) -> Vec<egui::Pos2> {
    (0..=segments)
        .map(|index| {
            let t = index as f32 / segments as f32;
            let angle = start + (end - start) * t;
            center + egui::vec2(angle.cos(), angle.sin()) * radius
        })
        .collect()
}

fn paint_icon(painter: &egui::Painter, rect: Rect, icon: Icon, color: Color32) {
    let c = rect.center();
    let size = rect.width().min(rect.height());
    let s = size * 0.30;
    let stroke = Stroke::new((size * 0.08).max(1.3), color);

    match icon {
        Icon::ChevronLeft => {
            painter.add(Shape::line(
                vec![
                    c + egui::vec2(s * 0.5, -s * 0.9),
                    c + egui::vec2(-s * 0.6, 0.0),
                    c + egui::vec2(s * 0.5, s * 0.9),
                ],
                stroke,
            ));
        }
        Icon::ChevronRight => {
            painter.add(Shape::line(
                vec![
                    c + egui::vec2(-s * 0.5, -s * 0.9),
                    c + egui::vec2(s * 0.6, 0.0),
                    c + egui::vec2(-s * 0.5, s * 0.9),
                ],
                stroke,
            ));
        }
        Icon::Home => {
            painter.add(Shape::convex_polygon(
                vec![
                    c + egui::vec2(-s * 1.2, -s * 0.05),
                    c + egui::vec2(0.0, -s * 1.15),
                    c + egui::vec2(s * 1.2, -s * 0.05),
                ],
                color,
                Stroke::NONE,
            ));
            painter.rect_filled(
                Rect::from_min_max(
                    c + egui::vec2(-s * 0.95, -s * 0.05),
                    c + egui::vec2(s * 0.95, s * 1.05),
                ),
                Rounding::same(s * 0.15),
                color,
            );
        }
        Icon::Search => {
            painter.circle_stroke(c + egui::vec2(-s * 0.2, -s * 0.2), s * 0.75, stroke);
            painter.line_segment(
                [c + egui::vec2(s * 0.35, s * 0.35), c + egui::vec2(s * 1.15, s * 1.15)],
                stroke,
            );
        }
        Icon::Download => {
            // Downward arrow
            painter.line_segment(
                [c + egui::vec2(0.0, -s * 0.95), c + egui::vec2(0.0, s * 0.45)],
                stroke,
            );
            painter.add(Shape::line(
                vec![
                    c + egui::vec2(-s * 0.55, -s * 0.05),
                    c + egui::vec2(0.0, s * 0.50),
                    c + egui::vec2(s * 0.55, -s * 0.05),
                ],
                stroke,
            ));
            // Tray base
            painter.add(Shape::line(
                vec![
                    c + egui::vec2(-s * 0.95, s * 0.65),
                    c + egui::vec2(-s * 0.95, s * 1.0),
                    c + egui::vec2(s * 0.95, s * 1.0),
                    c + egui::vec2(s * 0.95, s * 0.65),
                ],
                stroke,
            ));
        }
        Icon::Library => {
            let bars = [
                (-0.62_f32, -1.0_f32, 0.9_f32),
                (0.0, -1.1, 1.1),
                (0.62, -0.6, 1.1),
            ];
            for (offset, top, bottom) in bars {
                painter.rect_filled(
                    Rect::from_center_size(
                        c + egui::vec2(offset * s, (top + bottom) * 0.5 * s),
                        egui::vec2(s * 0.3, (bottom - top) * s),
                    ),
                    Rounding::same(s * 0.12),
                    color,
                );
            }
        }
        Icon::Plus => {
            painter.line_segment(
                [c + egui::vec2(-s, 0.0), c + egui::vec2(s, 0.0)],
                stroke,
            );
            painter.line_segment(
                [c + egui::vec2(0.0, -s), c + egui::vec2(0.0, s)],
                stroke,
            );
        }
        Icon::Prev => {
            painter.rect_filled(
                Rect::from_center_size(
                    c + egui::vec2(-s * 1.05, 0.0),
                    egui::vec2(s * 0.3, s * 1.5),
                ),
                Rounding::same(s * 0.1),
                color,
            );
            painter.add(Shape::convex_polygon(
                vec![
                    c + egui::vec2(s * 0.85, -s * 0.85),
                    c + egui::vec2(s * 0.85, s * 0.85),
                    c + egui::vec2(-s * 0.65, 0.0),
                ],
                color,
                Stroke::NONE,
            ));
        }
        Icon::Next => {
            painter.rect_filled(
                Rect::from_center_size(
                    c + egui::vec2(s * 1.05, 0.0),
                    egui::vec2(s * 0.3, s * 1.5),
                ),
                Rounding::same(s * 0.1),
                color,
            );
            painter.add(Shape::convex_polygon(
                vec![
                    c + egui::vec2(-s * 0.85, -s * 0.85),
                    c + egui::vec2(-s * 0.85, s * 0.85),
                    c + egui::vec2(s * 0.65, 0.0),
                ],
                color,
                Stroke::NONE,
            ));
        }
        Icon::Queue => {
            for y in [-0.8_f32, 0.0, 0.8] {
                painter.line_segment(
                    [
                        c + egui::vec2(-s * 1.15, y * s),
                        c + egui::vec2(s * 0.35, y * s),
                    ],
                    stroke,
                );
            }
            painter.add(Shape::convex_polygon(
                vec![
                    c + egui::vec2(s * 0.6, -s * 0.45),
                    c + egui::vec2(s * 0.6, s * 0.45),
                    c + egui::vec2(s * 1.15, 0.0),
                ],
                color,
                Stroke::NONE,
            ));
        }
        Icon::Mic => {
            painter.rect_filled(
                Rect::from_center_size(
                    c + egui::vec2(0.0, -s * 0.35),
                    egui::vec2(s * 0.85, s * 1.35),
                ),
                Rounding::same(s * 0.45),
                color,
            );
            painter.add(Shape::line(
                arc_points(c, s * 0.78, 0.12, std::f32::consts::PI - 0.12, 16),
                stroke,
            ));
            painter.line_segment(
                [
                    c + egui::vec2(0.0, s * 0.78),
                    c + egui::vec2(0.0, s * 1.22),
                ],
                stroke,
            );
            painter.line_segment(
                [
                    c + egui::vec2(-s * 0.5, s * 1.22),
                    c + egui::vec2(s * 0.5, s * 1.22),
                ],
                stroke,
            );
        }
        Icon::Volume | Icon::VolumeMuted => {
            painter.add(Shape::convex_polygon(
                vec![
                    c + egui::vec2(-s * 1.05, -s * 0.3),
                    c + egui::vec2(-s * 0.4, -s * 0.3),
                    c + egui::vec2(s * 0.15, -s * 0.85),
                    c + egui::vec2(s * 0.15, s * 0.85),
                    c + egui::vec2(-s * 0.4, s * 0.3),
                    c + egui::vec2(-s * 1.05, s * 0.3),
                ],
                color,
                Stroke::NONE,
            ));
            if icon == Icon::Volume {
                painter.add(Shape::line(
                    arc_points(c + egui::vec2(s * 0.1, 0.0), s * 0.8, -0.9, 0.9, 12),
                    stroke,
                ));
                painter.add(Shape::line(
                    arc_points(c + egui::vec2(s * 0.1, 0.0), s * 1.35, -0.9, 0.9, 16),
                    stroke,
                ));
            } else {
                painter.line_segment(
                    [
                        c + egui::vec2(s * 0.55, -s * 0.55),
                        c + egui::vec2(s * 1.25, s * 0.55),
                    ],
                    stroke,
                );
                painter.line_segment(
                    [
                        c + egui::vec2(s * 1.25, -s * 0.55),
                        c + egui::vec2(s * 0.55, s * 0.55),
                    ],
                    stroke,
                );
            }
        }
        Icon::Fullscreen => {
            let corners = [
                [
                    c + egui::vec2(-s, -s * 0.45),
                    c + egui::vec2(-s, -s),
                    c + egui::vec2(-s * 0.45, -s),
                ],
                [
                    c + egui::vec2(s * 0.45, -s),
                    c + egui::vec2(s, -s),
                    c + egui::vec2(s, -s * 0.45),
                ],
                [
                    c + egui::vec2(-s, s * 0.45),
                    c + egui::vec2(-s, s),
                    c + egui::vec2(-s * 0.45, s),
                ],
                [
                    c + egui::vec2(s * 0.45, s),
                    c + egui::vec2(s, s),
                    c + egui::vec2(s, s * 0.45),
                ],
            ];
            for points in corners {
                painter.add(Shape::line(points.to_vec(), stroke));
            }
        }
        Icon::Music => {
            painter.circle_filled(c + egui::vec2(-s * 0.5, s * 0.72), s * 0.34, color);
            painter.line_segment(
                [
                    c + egui::vec2(-s * 0.17, s * 0.72),
                    c + egui::vec2(-s * 0.17, -s * 0.9),
                ],
                stroke,
            );
            painter.line_segment(
                [
                    c + egui::vec2(-s * 0.17, -s * 0.9),
                    c + egui::vec2(s * 0.6, -s * 0.65),
                ],
                stroke,
            );
        }
        Icon::List => {
            for y in [-0.75_f32, 0.0, 0.75] {
                painter.circle_filled(c + egui::vec2(-s * 1.15, y * s), s * 0.14, color);
                painter.line_segment(
                    [
                        c + egui::vec2(-s * 0.7, y * s),
                        c + egui::vec2(s * 1.15, y * s),
                    ],
                    stroke,
                );
            }
        }
        Icon::Canvas => {
            let outer = Rect::from_center_size(c, Vec2::new(s * 2.1, s * 1.6));
            painter.rect_stroke(outer, Rounding::same(s * 0.25), stroke);
            let split_x = outer.right() - outer.width() * 0.36;
            painter.line_segment(
                [
                    egui::pos2(split_x, outer.top()),
                    egui::pos2(split_x, outer.bottom()),
                ],
                stroke,
            );
        }
    }
}

fn blend(from: Color32, to: Color32, amount: f32) -> Color32 {
    let amount = amount.clamp(0.0, 1.0);
    Color32::from_rgb(
        (from.r() as f32 + (to.r() as f32 - from.r() as f32) * amount) as u8,
        (from.g() as f32 + (to.g() as f32 - from.g() as f32) * amount) as u8,
        (from.b() as f32 + (to.b() as f32 - from.b() as f32) * amount) as u8,
    )
}

fn placeholder_color(theme: &Theme, seed: &str) -> Color32 {
    let amount = 0.16 + 0.22 * ((fnv(seed) % 1000) as f32 / 1000.0);
    blend(theme.surface_alt(), theme.accent(), amount)
}

fn initials(seed: &str) -> String {
    let mut result: String = seed
        .split_whitespace()
        .filter_map(|word| word.chars().next())
        .take(2)
        .flat_map(|ch| ch.to_uppercase())
        .collect();
    if result.is_empty() {
        result.push('S');
    }
    result
}

fn fnv(text: &str) -> u64 {
    let mut hash = 0xcbf2_9ce4_8422_2325u64;
    for byte in text.bytes() {
        hash ^= byte as u64;
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

// ---------------------------------------------------------------------------
// Theme editor and toast
// ---------------------------------------------------------------------------

impl SynthismApp {
    fn theme_window(&mut self, ctx: &egui::Context) {
        if !self.theme_open {
            return;
        }

        let theme = self.theme.clone();
        let mut updated = self.theme.clone();
        let mut changed = false;
        let mut close_requested = false;
        let mut open = true;

        egui::Window::new("Theme")
            .open(&mut open)
            .anchor(Align2::RIGHT_TOP, egui::vec2(-18.0, 74.0))
            .resizable(false)
            .collapsible(false)
            .show(ctx, |ui| {
                ui.set_min_width(320.0);
                ui.label(
                    RichText::new("PRESETS")
                        .size(theme.scale(10.0))
                        .color(theme.muted_color()),
                );
                ui.horizontal_wrapped(|ui| {
                    for preset in Theme::presets() {
                        let selected = updated.name == preset.name;
                        if ui.selectable_label(selected, preset.name.as_str()).clicked() {
                            updated = preset;
                            changed = true;
                        }
                    }
                });

                ui.add_space(6.0);
                ui.separator();
                if color_row(ui, "Accent", &mut updated.accent) {
                    changed = true;
                }
                if color_row(ui, "Background", &mut updated.bg) {
                    changed = true;
                }
                if color_row(ui, "Sidebar", &mut updated.panel) {
                    changed = true;
                }
                if color_row(ui, "Surface", &mut updated.surface) {
                    changed = true;
                }
                if color_row(ui, "Hover", &mut updated.surface_alt) {
                    changed = true;
                }
                if color_row(ui, "Text", &mut updated.text) {
                    changed = true;
                }
                if color_row(ui, "Muted text", &mut updated.muted) {
                    changed = true;
                }
                if color_row(ui, "Border", &mut updated.border) {
                    changed = true;
                }

                ui.separator();
                ui.horizontal(|ui| {
                    ui.label("Text size");
                    let mut scale = updated.font_scale;
                    if ui
                        .add(egui::Slider::new(&mut scale, 0.85..=1.3).show_value(false))
                        .changed()
                    {
                        updated.font_scale = scale;
                        changed = true;
                    }
                    ui.label(
                        RichText::new(format!("{:.0}%", updated.font_scale * 100.0))
                            .small()
                            .color(theme.muted_color()),
                    );
                });
                if ui
                    .checkbox(&mut updated.high_contrast, "High contrast text")
                    .changed()
                {
                    changed = true;
                }

                ui.add_space(6.0);
                ui.separator();
                ui.label(
                    RichText::new("BACKGROUND IMAGE")
                        .size(theme.scale(10.0))
                        .color(theme.muted_color()),
                );
                ui.horizontal(|ui| {
                    if ui.button("Choose Image...").clicked() {
                        if let Some(picked) = rfd::FileDialog::new()
                            .add_filter("Images", &["png", "jpg", "jpeg", "webp"])
                            .pick_file()
                        {
                            let dest = crate::config::bg_image_path();
                            if let Some(parent) = dest.parent() {
                                let _ = std::fs::create_dir_all(parent);
                            }
                            if std::fs::copy(&picked, &dest).is_ok() {
                                self.bg_texture = load_bg_texture(ctx, &dest);
                                updated.bg_image = Some(dest);
                                changed = true;
                            }
                        }
                    }
                    if updated.bg_image.is_some() && ui.button("Clear").clicked() {
                        updated.bg_image = None;
                        self.bg_texture = None;
                        changed = true;
                    }
                });

                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    if ui.button("Reset").clicked() {
                        updated = Theme::default();
                        self.bg_texture = None;
                        changed = true;
                    }
                    if ui.button("Close").clicked() {
                        close_requested = true;
                    }
                });
            });

        if changed {
            self.theme = updated;
            self.theme_dirty = true;
            self.theme_save_at = Some(Instant::now());
        }
        if close_requested || !open {
            self.theme_open = false;
        }
    }

    fn show_toast(&mut self, ctx: &egui::Context) {
        let Some((message, at)) = &self.toast else {
            return;
        };
        if at.elapsed() > Duration::from_secs(6) {
            self.toast = None;
            return;
        }

        let theme = self.theme.clone();
        let message = message.clone();
        egui::Area::new(egui::Id::new("toast"))
            .anchor(Align2::CENTER_TOP, egui::vec2(0.0, 76.0))
            .order(egui::Order::Foreground)
            .show(ctx, |ui| {
                egui::Frame::none()
                    .fill(theme.surface_alt())
                    .stroke(Stroke::new(1.0_f32, theme.border_color()))
                    .rounding(Rounding::same(10.0))
                    .inner_margin(egui::Margin::symmetric(16.0, 10.0))
                    .show(ui, |ui| {
                        ui.label(
                            RichText::new(message)
                                .size(theme.scale(12.0))
                                .color(theme.text_color()),
                        );
                    });
            });
        ctx.request_repaint_after(Duration::from_millis(300));
    }

    fn profile_window(&mut self, ctx: &egui::Context) {
        if !self.profile_open {
            return;
        }
        if self
            .device_list_at
            .map(|at| at.elapsed() > Duration::from_secs(5))
            .unwrap_or(true)
        {
            self.device_list = crate::player::output_devices();
            self.device_list_at = Some(Instant::now());
        }

        let theme = self.theme.clone();
        let mut open = true;
        egui::Window::new("Your profile")
            .open(&mut open)
            .anchor(Align2::RIGHT_TOP, egui::vec2(-18.0, 74.0))
            .resizable(false)
            .collapsible(false)
            .vscroll(true)
            .max_height(700.0)
            .default_size(egui::vec2(380.0, 668.0))
            .show(ctx, |ui| {
                ui.set_width(380.0);
                self.profile_contents(ui, ctx, &theme);
            });

        if !open {
            self.profile_open = false;
        }
    }

    fn profile_contents(&mut self, ui: &mut Ui, ctx: &egui::Context, theme: &Theme) {
        ui.add_space(4.0);
        let mut pick_photo = false;

        ui.horizontal(|ui| {
            let (rect, response) = ui.allocate_exact_size(Vec2::splat(68.0), Sense::click());
            let center = rect.center();
            match &self.avatar_texture {
                Some(texture) => {
                    ui.put(
                        Rect::from_center_size(center, Vec2::splat(66.0)),
                        egui::Image::new(texture)
                            .fit_to_exact_size(Vec2::splat(66.0))
                            .rounding(Rounding::same(33.0)),
                    );
                }
                None => {
                    ui.painter()
                        .circle_filled(center, 33.0, theme.surface_alt());
                    ui.painter().text(
                        center,
                        Align2::CENTER_CENTER,
                        "S",
                        FontId::new(theme.scale(26.0), crate::fonts::heading_family()),
                        theme.text_color(),
                    );
                }
            }
            if response.hovered() {
                ui.painter()
                    .circle_stroke(center, 33.5, Stroke::new(1.4_f32, theme.accent()));
            }
            if response.on_hover_text("Change profile picture").clicked() {
                pick_photo = true;
            }

            ui.add_space(12.0);
            ui.vertical(|ui| {
                ui.label(
                    RichText::new("DISPLAY NAME")
                        .size(theme.scale(9.5))
                        .color(theme.muted_color()),
                );
                let edit = ui.add(
                    egui::TextEdit::singleline(&mut self.settings.display_name)
                        .hint_text("Add your name")
                        .desired_width(226.0),
                );
                if edit.changed() {
                    self.save_settings_soon();
                }
                ui.label(
                    RichText::new("Used to greet you on the home page")
                        .size(theme.scale(9.5))
                        .color(theme.muted_color()),
                );
            });
        });

        let mut remove_photo = false;
        ui.horizontal(|ui| {
            if small_action(ui, theme, "Change photo").clicked() {
                pick_photo = true;
            }
            if self.settings.avatar.is_some() {
                ui.add_space(4.0);
                if small_action(ui, theme, "Remove photo").clicked() {
                    remove_photo = true;
                }
            }
        });
        if pick_photo {
            self.pick_avatar(ctx);
        }
        if remove_photo {
            self.settings.avatar = None;
            self.avatar_texture = None;
            let _ = std::fs::remove_file(crate::config::avatar_path());
            self.save_settings_soon();
        }

        ui.add_space(10.0);
        section_header(ui, theme, "PLAYBACK");

        let selected_output = self
            .settings
            .output_device
            .clone()
            .unwrap_or_else(|| "System default".to_string());
        let devices = self.device_list.clone();
        let mut chosen_output: Option<Option<String>> = None;
        ui.horizontal(|ui| {
            ui.label(
                RichText::new("Output")
                    .size(theme.scale(12.0))
                    .color(theme.text_color()),
            );
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                egui::ComboBox::from_id_salt("profile-output")
                    .selected_text(RichText::new(selected_output).size(theme.scale(11.0)))
                    .width(202.0)
                    .show_ui(ui, |ui| {
                        if ui
                            .selectable_label(
                                self.settings.output_device.is_none(),
                                "System default",
                            )
                            .clicked()
                        {
                            chosen_output = Some(None);
                        }
                        for name in &devices {
                            let active =
                                self.settings.output_device.as_deref() == Some(name.as_str());
                            if ui.selectable_label(active, name).clicked() {
                                chosen_output = Some(Some(name.clone()));
                            }
                        }
                    });
            });
        });
        if let Some(device) = chosen_output {
            self.settings.output_device = device;
            self.apply_playback_settings();
            self.save_settings_soon();
        }

        let current_preset = self.settings.eq_preset().unwrap_or("Custom").to_string();
        let mut preset_choice: Option<&'static str> = None;
        let mut eq_toggle: Option<bool> = None;
        ui.horizontal(|ui| {
            let mut enabled = self.settings.eq_enabled;
            if ui.checkbox(&mut enabled, "").changed() {
                eq_toggle = Some(enabled);
            }
            ui.label(
                RichText::new("Equalizer")
                    .size(theme.scale(12.0))
                    .color(theme.text_color()),
            );
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                egui::ComboBox::from_id_salt("profile-eq-preset")
                    .selected_text(RichText::new(&current_preset).size(theme.scale(11.0)))
                    .width(120.0)
                    .show_ui(ui, |ui| {
                        for (name, _) in EQ_PRESETS {
                            if ui
                                .selectable_label(current_preset.as_str() == name, name)
                                .clicked()
                            {
                                preset_choice = Some(name);
                            }
                        }
                    });
            });
        });
        if let Some(enabled) = eq_toggle {
            self.settings.eq_enabled = enabled;
            self.apply_playback_settings();
            self.save_settings_soon();
        }
        if let Some(name) = preset_choice {
            if let Some((_, gains)) = EQ_PRESETS.iter().find(|(preset, _)| *preset == name) {
                self.settings.eq_gains = *gains;
                self.apply_playback_settings();
                self.save_settings_soon();
            }
        }

        let mut gains = self.settings.eq_gains;
        let mut gains_changed = false;
        ui.add_enabled_ui(self.settings.eq_enabled, |ui| {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 16.0;
                for index in 0..5 {
                    ui.vertical(|ui| {
                        let slider = egui::Slider::new(&mut gains[index], -12.0..=12.0)
                            .vertical()
                            .show_value(false);
                        if ui.add(slider).changed() {
                            gains_changed = true;
                        }
                        ui.label(
                            RichText::new(EQ_BAND_LABELS[index])
                                .size(theme.scale(9.5))
                                .color(theme.muted_color()),
                        );
                        ui.label(
                            RichText::new(format!("{:+.1}", gains[index]))
                                .size(theme.scale(9.0))
                                .color(theme.muted_color()),
                        );
                    });
                }
            });
        });
        if gains_changed {
            self.settings.eq_gains = gains;
            self.apply_playback_settings();
            self.save_settings_soon();
        }

        ui.add_space(10.0);
        section_header(ui, theme, "LYRICS");

        let mut romaji = self.settings.romaji;
        if ui
            .checkbox(
                &mut romaji,
                RichText::new("Romanization under foreign lines").size(theme.scale(12.0)),
            )
            .changed()
        {
            self.settings.romaji = romaji;
            self.save_settings_soon();
            if romaji {
                self.ensure_romanize_for_current();
            }
        }
        let mut glow = self.settings.word_glow;
        if ui
            .checkbox(
                &mut glow,
                RichText::new("Word-by-word glow on the active line").size(theme.scale(12.0)),
            )
            .changed()
        {
            self.settings.word_glow = glow;
            self.save_settings_soon();
        }
        let mut online = self.settings.lyrics_online;
        if ui
            .checkbox(
                &mut online,
                RichText::new("Fetch lyrics online (LRCLIB)").size(theme.scale(12.0)),
            )
            .changed()
        {
            self.settings.lyrics_online = online;
            self.save_settings_soon();
            if online {
                self.retry_lyrics();
            }
        }

        ui.add_space(10.0);
        section_header(ui, theme, "DISCORD");

        let mut discord_rpc = self.settings.discord_rpc;
        if ui
            .checkbox(
                &mut discord_rpc,
                RichText::new("Show playing track in Discord Rich Presence")
                    .size(theme.scale(12.0)),
            )
            .changed()
        {
            self.settings.discord_rpc = discord_rpc;
            let _ = self.discord_tx.send(DiscordCmd::SetEnabled(discord_rpc));
            if discord_rpc {
                self.sync_discord(true);
            }
            self.save_settings_soon();
        }

        ui.add_space(10.0);
        section_header(ui, theme, "MUSIC SOURCES");

        let folders = self.settings.library_roots();
        if folders.is_empty() {
            ui.label(
                RichText::new("No music folders yet. Add one or more folders; their tracks are indexed into one library.")
                    .size(theme.scale(11.0))
                    .color(theme.muted_color()),
            );
        } else {
            ui.label(
                RichText::new(format!(
                    "{} folder(s) indexed into one library. Removing a source only hides its tracks.",
                    folders.len()
                ))
                .size(theme.scale(11.0))
                .color(theme.muted_color()),
            );
            ui.add_space(4.0);
        }

        let mut add_folder = false;
        let mut rescan = false;
        let mut remove_folder: Option<PathBuf> = None;
        for folder in &folders {
            ui.horizontal(|ui| {
                ui.add(
                    egui::Label::new(
                        RichText::new(format!("• {}", folder.display()))
                            .size(theme.scale(11.0))
                            .color(theme.text_color()),
                    )
                    .truncate(),
                );
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if small_action(ui, theme, "Remove").clicked() {
                        remove_folder = Some(folder.clone());
                    }
                });
            });
        }

        ui.horizontal(|ui| {
            if small_action(ui, theme, "Add folder…").clicked() {
                add_folder = true;
            }
            if !folders.is_empty() {
                ui.add_space(4.0);
                if small_action(ui, theme, "Rescan all").clicked() {
                    rescan = true;
                }
            }
            if self.scanning {
                ui.add_space(6.0);
                ui.spinner();
            }
        });
        if add_folder {
            self.pick_folder();
        }
        if let Some(folder) = remove_folder {
            self.remove_library_folder(folder);
        } else if rescan {
            self.start_scan_all();
        }

        let scanned = self
            .stats
            .as_ref()
            .map(|stats| {
                format!(
                    "{} songs · {} albums · {} artists",
                    stats.tracks, stats.albums, stats.artists
                )
            })
            .unwrap_or_default();
        if !scanned.is_empty() {
            ui.label(
                RichText::new(scanned)
                    .size(theme.scale(10.0))
                    .color(theme.muted_color()),
            );
        }

        ui.add_space(10.0);
        divider(ui, theme);
        ui.add_space(6.0);
        ui.label(
            RichText::new(format!(
                "Synthism {} · local files only · no account needed",
                env!("CARGO_PKG_VERSION")
            ))
            .size(theme.scale(9.5))
            .color(dim(theme.muted_color(), 0.85)),
        );
    }
}

fn color_row(ui: &mut Ui, label: &str, value: &mut [u8; 4]) -> bool {
    let mut changed = false;
    ui.horizontal(|ui| {
        ui.label(label);
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            let mut color =
                Color32::from_rgba_unmultiplied(value[0], value[1], value[2], value[3]);
            if ui.color_edit_button_srgba(&mut color).changed() {
                *value = color.to_array();
                changed = true;
            }
        });
    });
    changed
}



