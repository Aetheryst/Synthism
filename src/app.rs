use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::mpsc::{channel, Receiver, Sender, TryRecvError};
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::Result;
use eframe::egui::{
    self, Align, Align2, Color32, FontId, Layout, Rect, Response, RichText, Rounding, ScrollArea,
    Sense, Shape, Stroke, TextureHandle, Ui, Vec2,
};

use crate::art::{ArtRequest, ArtResult};
use crate::db::{AlbumSummary, ArtistSummary, Library, Stats, Track};
use crate::lyrics::{self, Lyrics, LyricsOutcome, LyricsRequest};
use crate::player::{Cmd, Player, QueueItem, RepeatMode, Status, EQ_BAND_LABELS};
use crate::romanize::{self, RomanizeRequest, RomanizeResult, Script};
use crate::settings::{Settings, EQ_PRESETS};
use crate::theme::Theme;
use crate::util::format_duration;

const SIDEBAR_WIDTH: f32 = 268.0;
const PLAYER_HEIGHT: f32 = 92.0;
const ROW_HEIGHT: f32 = 56.0;

#[derive(Clone, PartialEq, Eq)]
enum View {
    Home,
    Search,
    Albums,
    Artists,
    Tracks,
    Album { album: String, artist: String },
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
        let avatar_texture = settings
            .avatar
            .as_deref()
            .and_then(|path| load_avatar_texture(&cc.egui_ctx, path));
        let app_logo_texture = load_app_logo_texture(&cc.egui_ctx);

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
        self.search_cache.clear();

        if let View::Album { album, artist } = self.view.clone() {
            self.album_tracks = self
                .lib
                .album_tracks(&album, &artist, 5_000)
                .unwrap_or_default();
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

    fn start_scan(&mut self, folder: PathBuf) {
        if self.scanning {
            self.notify("A scan is already running");
            return;
        }
        self.settings.library_folder = Some(folder.clone());
        let _ = self.settings.save(&crate::config::settings_path());
        let db_path = self.db_path.clone();
        let (tx, rx) = channel();
        self.scan_rx = Some(rx);
        self.scanning = true;

        std::thread::spawn(move || {
            let result = Library::open(&db_path)
                .and_then(|lib| crate::library::scan(&lib, &[folder], true))
                .map(|report| report.summary())
                .map_err(|err| format!("{err:#}"));
            let _ = tx.send(result);
        });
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
            .set_title("Choose a music folder")
            .pick_folder()
        {
            self.start_scan(folder);
        }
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
                    .inner_margin(egui::Margin::symmetric(24.0, 14.0)),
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

                    egui::Frame::none()
                        .fill(theme.surface_alt())
                        .rounding(Rounding::same(999.0))
                        .inner_margin(egui::Margin::symmetric(14.0, 0.0))
                        .show(ui, |ui| {
                            ui.horizontal(|ui| {
                                let (rect, _) =
                                    ui.allocate_exact_size(Vec2::new(18.0, 18.0), Sense::hover());
                                paint_icon(
                                    ui.painter(),
                                    rect,
                                    Icon::Search,
                                    theme.muted_color(),
                                );
                                ui.add_space(2.0);
                                let response = ui.add_sized(
                                    [268.0, 36.0],
                                    egui::TextEdit::singleline(&mut self.search)
                                        .hint_text("What do you want to play?")
                                        .frame(false),
                                );
                                if response.changed() {
                                    self.set_view(View::Search);
                                }
                            });
                        });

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
                        if pill_button(ui, &theme, "Scan folder", true).clicked() {
                            self.pick_folder();
                        }
                        if self.scanning {
                            ui.spinner();
                        }
                    });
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
                egui::Frame::none()
                    .fill(theme.surface())
                    .rounding(Rounding::same(10.0))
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
                    });

                ui.add_space(8.0);

                egui::Frame::none()
                    .fill(theme.surface())
                    .rounding(Rounding::same(10.0))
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
                                RichText::new("Synthism 0.3")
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
                            ui.horizontal(|ui| {
                                ui.spacing_mut().item_spacing.x = 0.0;
                                ui.add_space(((mid_width - 164.0) / 2.0).max(0.0));
                                if repeat_button(ui, &theme, repeat).clicked() {
                                    self.cmd(Cmd::CycleRepeat);
                                }
                                ui.add_space(10.0);
                                if step_button(ui, &theme, false).clicked() {
                                    self.cmd(Cmd::Prev);
                                }
                                ui.add_space(8.0);
                                if play_circle(ui, &theme, playing, 40.0).clicked() {
                                    self.cmd(Cmd::Toggle);
                                }
                                ui.add_space(8.0);
                                if step_button(ui, &theme, true).clicked() {
                                    self.cmd(Cmd::Next);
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
        match self.view.clone() {
            View::Home => self.home_view(ui),
            View::Search => self.search_view(ui),
            View::Albums => self.albums_view(ui),
            View::Artists => self.artists_view(ui),
            View::Tracks => self.tracks_view(ui),
            View::Album { album, artist } => self.album_view(ui, &album, &artist),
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
        ScrollArea::vertical()
            .id_salt("home_scroll")
            .auto_shrink([false, false])
            .show(ui, |ui| self.home_content(ui));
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
        ui.label(strong(
            match self.settings.greeting_name() {
                Some(name) => format!("Good evening, {name}"),
                None => "Good evening".to_string(),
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
        let hovered = response.hovered();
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
        ScrollArea::vertical()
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
    }

    fn artists_view(&mut self, ui: &mut Ui) {
        let theme = self.theme.clone();
        ScrollArea::vertical()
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
            ScrollArea::vertical()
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

        let key = self.lyrics_key.clone();
        let state = key.as_ref().and_then(|key| self.lyrics.get(key).cloned());
        let art_key = item.path.to_string_lossy().into_owned();
        self.ensure_art(&art_key, &item.path);
        let texture = self.art_texture(&art_key);

        paint_gradient(
            ui,
            280.0,
            blend(theme.bg(), theme.accent(), 0.14),
            theme.bg(),
        );
        ui.add_space(2.0);
        ui.horizontal(|ui| {
            let (cover_rect, _) =
                ui.allocate_exact_size(Vec2::splat(76.0), Sense::hover());
            draw_cover(
                ui,
                &theme,
                cover_rect,
                &item.title,
                texture.as_ref(),
                Rounding::same(5.0),
            );
            ui.add_space(14.0);
            ui.vertical(|ui| {
                ui.label(
                    RichText::new("LYRICS")
                        .size(theme.scale(10.0))
                        .color(theme.muted_color()),
                );
                ui.add(
                    egui::Label::new(strong(
                        &item.title,
                        theme.scale(26.0),
                        theme.text_color(),
                    ))
                    .truncate(),
                );
                ui.label(
                    RichText::new(&item.artist)
                        .size(theme.scale(13.0))
                        .color(theme.muted_color()),
                );
            });
        });
        ui.add_space(10.0);
        divider(ui, &theme);
        ui.add_space(6.0);

        ui.horizontal(|ui| {
            let romaji = self.settings.romaji;
            if toggle_chip(ui, &theme, "Romaji", romaji).clicked() {
                self.settings.romaji = !romaji;
                self.save_settings_soon();
                if self.settings.romaji {
                    self.ensure_romanize_for_current();
                }
            }
            ui.add_space(6.0);
            let glow = self.settings.word_glow;
            if toggle_chip(ui, &theme, "Word glow", glow).clicked() {
                self.settings.word_glow = !glow;
                self.save_settings_soon();
            }
            ui.add_space(8.0);
            ui.label(
                RichText::new("romaji appears under foreign lines")
                    .size(theme.scale(10.0))
                    .color(theme.muted_color()),
            );
        });
        ui.add_space(4.0);

        let mut retry = false;
        let mut seek: Option<u64> = None;

        ScrollArea::vertical()
            .id_salt("lyrics_scroll")
            .auto_shrink([false, false])
            .show(ui, |ui| {
                let indent = ((ui.available_width() - 800.0) / 2.0).max(0.0);
                ui.horizontal(|ui| {
                    ui.add_space(indent);
                    ui.vertical(|ui| {
                        ui.set_max_width(800.0);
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
                                if pill_button(ui, &theme, "Enable online lyrics", true)
                                    .clicked()
                                {
                                    self.settings.lyrics_online = true;
                                    self.save_settings_soon();
                                    retry = true;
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
                                if pill_button(ui, &theme, "Try again", false).clicked() {
                                    retry = true;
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
                                if pill_button(ui, &theme, "Search again", false).clicked() {
                                    retry = true;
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
                                            theme.scale(23.0)
                                        } else {
                                            theme.scale(18.0)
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
                                            &theme,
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
                                            seek = Some(line.at_ms);
                                        }
                                        ui.add_space(if is_active { 8.0 } else { 6.0 });
                                    }

                                    if let Some(rect) = active_rect {
                                        if self.last_lyric_line != active.unwrap_or(usize::MAX) {
                                            ui.scroll_to_rect(rect, Some(Align::Center));
                                        }
                                    }
                                    self.last_lyric_line = active.unwrap_or(usize::MAX);

                                    ui.add_space(16.0);
                                    ui.label(
                                        RichText::new(
                                            "Synced lyrics · click a line to jump to it",
                                        )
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
                                            &theme,
                                            line,
                                            theme.scale(17.0),
                                            false,
                                            dim(theme.muted_color(), 0.9),
                                            romaji,
                                            None,
                                            false,
                                        );
                                        ui.add_space(3.0);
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
                    });
                });
            });

        if retry {
            self.retry_lyrics();
        }
        if let Some(ms) = seek {
            self.cmd(Cmd::Seek(Duration::from_millis(ms)));
        }
    }
}

impl eframe::App for SynthismApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.handle_keys(ctx);
        self.poll_player();
        self.poll_scan();
        self.poll_art(ctx);
        self.poll_lyrics();
        self.poll_romanize();
        self.sync_lyrics();

        if self.theme_dirty {
            self.theme.apply(ctx);
            self.theme_dirty = false;
        }

        self.player_bar(ctx);
        self.side_bar(ctx);
        self.top_bar(ctx);

        let theme = self.theme.clone();
        egui::CentralPanel::default()
            .frame(
                egui::Frame::none()
                    .fill(theme.bg())
                    .inner_margin(egui::Margin::symmetric(26.0, 0.0)),
            )
            .show(ctx, |ui| self.body(ui));

        self.theme_window(ctx);
        self.profile_window(ctx);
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
        if lyrics_view && playing {
            // Smooth word-by-word glow while the lyrics page is open.
            ctx.request_repaint_after(Duration::from_millis(33));
        } else if playing
            || self.scanning
            || self.theme_open
            || self.profile_open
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
        ui.allocate_exact_size(Vec2::new(width.max(60.0), 12.0), Sense::click_and_drag());
    let line = Rect::from_center_size(rect.center(), Vec2::new(rect.width(), 3.0));
    let painter = ui.painter();

    painter.rect_filled(line, Rounding::same(2.0), theme.border_color());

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
            5.0,
            theme.text_color(),
        );
    }

    if duration > 0.0 {
        if let Some(pointer) = response.interact_pointer_pos() {
            if response.dragged() || response.clicked() {
                let value = ((pointer.x - line.left()) / line.width()).clamp(0.0, 1.0) as f64;
                *preview = Some(value * duration);
            }
        }
    }

    if response.drag_stopped() || response.clicked() {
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

fn paint_gradient(ui: &Ui, height: f32, top: Color32, bottom: Color32) {
    let width = ui.available_width();
    let origin = ui.next_widget_position();
    let rect = Rect::from_min_size(origin, Vec2::new(width, height));
    let painter = ui.painter();
    let bands = 28;
    for index in 0..bands {
        let t0 = index as f32 / bands as f32;
        let t1 = (index + 1) as f32 / bands as f32;
        let band = Rect::from_min_max(
            egui::pos2(rect.left(), rect.top() + rect.height() * t0),
            egui::pos2(rect.right(), rect.top() + rect.height() * t1),
        );
        painter.rect_filled(band, Rounding::same(0.0), blend(top, bottom, t1));
    }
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

                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    if ui.button("Reset").clicked() {
                        updated = Theme::default();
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
        section_header(ui, theme, "MUSIC SOURCE");

        let folder = self.settings.library_folder.clone();
        match &folder {
            Some(path) => {
                ui.add(
                    egui::Label::new(
                        RichText::new(path.display().to_string())
                            .size(theme.scale(11.0))
                            .color(theme.text_color()),
                    )
                    .truncate(),
                );
            }
            None => {
                ui.label(
                    RichText::new("No folder has been scanned yet")
                        .size(theme.scale(11.0))
                        .color(theme.muted_color()),
                );
            }
        }

        let mut change_folder = false;
        let mut rescan = false;
        ui.horizontal(|ui| {
            if small_action(ui, theme, "Change folder…").clicked() {
                change_folder = true;
            }
            if folder.is_some() {
                ui.add_space(4.0);
                if small_action(ui, theme, "Rescan now").clicked() {
                    rescan = true;
                }
            }
            if self.scanning {
                ui.add_space(6.0);
                ui.spinner();
            }
        });
        if change_folder {
            self.pick_folder();
        }
        if rescan {
            if let Some(path) = folder {
                self.start_scan(path);
            }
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



