//! SpotiFLAC-style track lookup and audio downloader.
//!
//! Supports:
//! - Spotify track/album/playlist URL metadata lookup (via Spotify oEmbed + iTunes enrichment)
//! - Free text search (via iTunes Search API, no API key required)
//! - Direct audio URL downloads (`.flac`, `.mp3`, `.wav`, `.ogg`, `.m4a`, `.opus`, `.aac`)
//! - Track downloading via `yt-dlp` (system PATH or local app-managed binary)

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::mpsc::Sender;
use std::time::Duration;

use anyhow::{anyhow, Context as _, Result};
use lofty::config::WriteOptions;
use lofty::file::{AudioFile, TaggedFileExt};
use lofty::picture::{MimeType, Picture, PictureType};
use lofty::tag::{Accessor, Tag};
use serde::{Deserialize, Serialize};

const USER_AGENT: &str = "Synthism/0.4 (local music player)";
const YTDLP_WIN_URL: &str =
    "https://github.com/yt-dlp/yt-dlp/releases/latest/download/yt-dlp.exe";
const FFMPEG_WIN_ZIP_URL: &str =
    "https://github.com/yt-dlp/FFmpeg-Builds/releases/latest/download/ffmpeg-master-latest-win64-gpl.zip";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum AudioFormat {
    Flac,
    Mp3,
    M4a,
    Opus,
}

/// Where a text search looks for tracks. Tidal and Qobuz have no free,
/// key-less API (their catalogs/streams need paid accounts and DRM), so the
/// source list is limited to public, free-to-query catalogs and search engines.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum DownloadSource {
    /// Spotify/direct URLs first, otherwise iTunes with a Deezer fallback.
    #[default]
    Auto,
    ITunes,
    Deezer,
    YouTube,
    SoundCloud,
}

impl DownloadSource {
    pub const ALL: [Self; 5] = [
        Self::Auto,
        Self::ITunes,
        Self::Deezer,
        Self::YouTube,
        Self::SoundCloud,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::Auto => "Auto",
            Self::ITunes => "iTunes",
            Self::Deezer => "Deezer",
            Self::YouTube => "YouTube",
            Self::SoundCloud => "SoundCloud",
        }
    }
}

impl Default for AudioFormat {
    fn default() -> Self {
        Self::Flac
    }
}

impl AudioFormat {
    pub const ALL: [Self; 4] = [Self::Flac, Self::Mp3, Self::M4a, Self::Opus];

    pub fn label(self) -> &'static str {
        match self {
            Self::Flac => "FLAC (Lossless)",
            Self::Mp3 => "MP3 (320 kbps)",
            Self::M4a => "M4A (AAC)",
            Self::Opus => "Opus",
        }
    }

    pub fn ext(self) -> &'static str {
        match self {
            Self::Flac => "flac",
            Self::Mp3 => "mp3",
            Self::M4a => "m4a",
            Self::Opus => "opus",
        }
    }

    pub fn ytdlp_arg(self) -> &'static str {
        self.ext()
    }
}

#[derive(Clone, Debug)]
pub struct LookupResult {
    pub title: String,
    pub artist: String,
    pub album: String,
    pub genre: Option<String>,
    pub duration_secs: Option<u64>,
    pub cover_url: Option<String>,
    pub source_url: String,
    pub source_label: String,
    pub is_direct_audio: bool,
}

#[derive(Clone, Debug)]
pub struct GenreSuggestion {
    pub lookup: LookupResult,
    pub genre: String,
    pub reason: String,
    pub score: u32,
}

#[derive(Clone, Debug)]
pub struct GenreSuggestionReport {
    pub playlist_id: i64,
    pub detected_genres: Vec<String>,
    pub suggestions: Vec<GenreSuggestion>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DownloadStatus {
    Queued,
    Downloading,
    Completed(PathBuf),
    Failed(String),
}

#[derive(Clone, Debug)]
pub struct DownloadItem {
    pub id: u64,
    pub title: String,
    pub artist: String,
    pub album: String,
    pub format: AudioFormat,
    pub output_dir: PathBuf,
    pub status: DownloadStatus,
}

#[derive(Clone, Debug)]
pub enum DownloadEvent {
    LookupFinished(Result<Vec<LookupResult>, String>),
    Progress {
        id: u64,
        status: DownloadStatus,
        auto_import: bool,
        target_playlist_id: Option<i64>,
    },
    EngineInstalled(Result<PathBuf, String>),
    FfmpegInstalled(Result<PathBuf, String>),
    PlaylistSuggestionsFinished {
        playlist_id: i64,
        result: Result<GenreSuggestionReport, String>,
    },
}

#[derive(Clone, Debug)]
pub struct EngineStatus {
    pub ytdlp_path: Option<PathBuf>,
    pub ffmpeg_available: bool,
}

impl EngineStatus {
    pub fn detect() -> Self {
        Self {
            ytdlp_path: find_ytdlp(),
            ffmpeg_available: find_ffmpeg().is_some(),
        }
    }
}

pub fn default_download_dir() -> PathBuf {
    directories::UserDirs::new()
        .and_then(|u| u.audio_dir().map(|p| p.join("Synthism Downloads")))
        .or_else(|| {
            directories::UserDirs::new().map(|u| u.home_dir().join("Music").join("Synthism"))
        })
        .unwrap_or_else(|| PathBuf::from("downloads"))
}

pub fn managed_bin_dir() -> PathBuf {
    directories::ProjectDirs::from("dev", "Synthism", "Synthism")
        .map(|dirs| dirs.data_dir().join("bin"))
        .unwrap_or_else(|| PathBuf::from("bin"))
}

pub fn find_ytdlp() -> Option<PathBuf> {
    let managed = managed_bin_dir().join(if cfg!(windows) {
        "yt-dlp.exe"
    } else {
        "yt-dlp"
    });
    if managed.is_file() {
        return Some(managed);
    }
    find_in_path("yt-dlp")
}

pub fn find_ffmpeg() -> Option<PathBuf> {
    let managed = managed_bin_dir().join(if cfg!(windows) {
        "ffmpeg.exe"
    } else {
        "ffmpeg"
    });
    if managed.is_file() {
        return Some(managed);
    }
    find_in_path("ffmpeg")
}

fn find_in_path(name: &str) -> Option<PathBuf> {
    let exe = if cfg!(windows) && !name.ends_with(".exe") {
        format!("{name}.exe")
    } else {
        name.to_string()
    };
    let path_var = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path_var) {
        let candidate = dir.join(&exe);
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    None
}

fn http_agent() -> ureq::Agent {
    ureq::AgentBuilder::new()
        .timeout_connect(Duration::from_secs(10))
        .timeout_read(Duration::from_secs(30))
        .user_agent(USER_AGENT)
        .build()
}

/// Spawn a background lookup for a Spotify URL, direct audio URL, or search query.
pub fn spawn_lookup(query: String, source: DownloadSource, tx: Sender<DownloadEvent>) {
    std::thread::spawn(move || {
        let res = lookup_sync(&query, source).map_err(|e| format!("{e:#}"));
        let _ = tx.send(DownloadEvent::LookupFinished(res));
    });
}

/// Spawn a background download for a single `LookupResult`.
pub fn spawn_download(
    id: u64,
    item: LookupResult,
    format: AudioFormat,
    output_dir: PathBuf,
    auto_import: bool,
    target_playlist_id: Option<i64>,
    tx: Sender<DownloadEvent>,
) {
    std::thread::spawn(move || {
        let _ = tx.send(DownloadEvent::Progress {
            id,
            status: DownloadStatus::Downloading,
            auto_import: false,
            target_playlist_id: None,
        });

        let status = match download_sync(&item, format, &output_dir) {
            Ok(path) => DownloadStatus::Completed(path),
            Err(err) => DownloadStatus::Failed(format!("{err:#}")),
        };

        let _ = tx.send(DownloadEvent::Progress {
            id,
            status,
            auto_import,
            target_playlist_id,
        });
    });
}

/// Analyze playlist tracks online and suggest genre-matched tracks via iTunes metadata.
pub fn spawn_playlist_genre_suggestions(
    playlist_id: i64,
    playlist_name: String,
    seed_tracks: Vec<(String, String, Option<String>)>,
    tx: Sender<DownloadEvent>,
) {
    std::thread::spawn(move || {
        let result = suggest_by_genre_sync(playlist_id, &playlist_name, &seed_tracks)
            .map_err(|e| format!("{e:#}"));
        let _ = tx.send(DownloadEvent::PlaylistSuggestionsFinished {
            playlist_id,
            result,
        });
    });
}

/// Download `yt-dlp.exe` into Synthism's managed `bin` directory on Windows.
pub fn spawn_install_ytdlp(tx: Sender<DownloadEvent>) {
    std::thread::spawn(move || {
        let res = install_ytdlp_sync().map_err(|e| format!("{e:#}"));
        let _ = tx.send(DownloadEvent::EngineInstalled(res));
    });
}

/// Download `ffmpeg.exe` and `ffprobe.exe` into Synthism's managed `bin` directory on Windows.
pub fn spawn_install_ffmpeg(tx: Sender<DownloadEvent>) {
    std::thread::spawn(move || {
        let res = install_ffmpeg_sync().map_err(|e| format!("{e:#}"));
        let _ = tx.send(DownloadEvent::FfmpegInstalled(res));
    });
}

fn install_ffmpeg_sync() -> Result<PathBuf> {
    if !cfg!(windows) {
        return Err(anyhow!(
            "Automatic ffmpeg install is only supported on Windows. Please install ffmpeg via your package manager."
        ));
    }
    let bin_dir = managed_bin_dir();
    fs::create_dir_all(&bin_dir)
        .with_context(|| format!("cannot create {}", bin_dir.display()))?;

    let zip_path = bin_dir.join("ffmpeg.zip");
    let extract_dir = bin_dir.join("ffmpeg_tmp");
    let _ = fs::remove_dir_all(&extract_dir);

    let agent = ureq::AgentBuilder::new()
        .timeout_connect(Duration::from_secs(15))
        .timeout_read(Duration::from_secs(180))
        .user_agent(USER_AGENT)
        .build();
    let resp = agent
        .get(FFMPEG_WIN_ZIP_URL)
        .call()
        .context("failed to download ffmpeg archive from GitHub")?;
    let mut reader = resp.into_reader();
    let mut file = fs::File::create(&zip_path).context("cannot create temporary ffmpeg.zip")?;
    io::copy(&mut reader, &mut file).context("failed while writing ffmpeg.zip")?;
    drop(file);

    let ps_cmd = format!(
        "Expand-Archive -Path '{}' -DestinationPath '{}' -Force",
        zip_path.display().to_string().replace('\'', "''"),
        extract_dir.display().to_string().replace('\'', "''"),
    );
    let mut cmd = Command::new("powershell");
    cmd.args(["-NoProfile", "-WindowStyle", "Hidden", "-Command", &ps_cmd]);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000);
    }
    let status = cmd.status().context("failed to run Expand-Archive")?;
    let _ = fs::remove_file(&zip_path);
    if !status.success() {
        let _ = fs::remove_dir_all(&extract_dir);
        return Err(anyhow!("failed to extract ffmpeg.zip"));
    }

    let mut found_ffmpeg: Option<PathBuf> = None;
    let mut found_ffprobe: Option<PathBuf> = None;
    find_bins_recursive(&extract_dir, &mut found_ffmpeg, &mut found_ffprobe);

    let src_ffmpeg = found_ffmpeg.ok_or_else(|| anyhow!("ffmpeg.exe not found in archive"))?;
    let dest_ffmpeg = bin_dir.join("ffmpeg.exe");
    fs::copy(&src_ffmpeg, &dest_ffmpeg).context("cannot copy ffmpeg.exe")?;

    if let Some(src_ffprobe) = found_ffprobe {
        let _ = fs::copy(&src_ffprobe, bin_dir.join("ffprobe.exe"));
    }
    let _ = fs::remove_dir_all(&extract_dir);

    Ok(dest_ffmpeg)
}

fn find_bins_recursive(
    dir: &Path,
    ffmpeg: &mut Option<PathBuf>,
    ffprobe: &mut Option<PathBuf>,
) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            find_bins_recursive(&path, ffmpeg, ffprobe);
        } else if let Some(name) = path.file_name().and_then(|n| n.to_str()) {
            if name.eq_ignore_ascii_case("ffmpeg.exe") {
                *ffmpeg = Some(path);
            } else if name.eq_ignore_ascii_case("ffprobe.exe") {
                *ffprobe = Some(path);
            }
        }
    }
}

fn install_ytdlp_sync() -> Result<PathBuf> {
    if !cfg!(windows) {
        return Err(anyhow!(
            "Automatic yt-dlp install is only supported on Windows. Please install yt-dlp via your package manager."
        ));
    }
    let bin_dir = managed_bin_dir();
    fs::create_dir_all(&bin_dir)
        .with_context(|| format!("cannot create {}", bin_dir.display()))?;
    let dest = bin_dir.join("yt-dlp.exe");
    let tmp = bin_dir.join("yt-dlp.exe.part");

    let resp = http_agent()
        .get(YTDLP_WIN_URL)
        .call()
        .context("failed to download yt-dlp.exe from GitHub")?;
    let mut reader = resp.into_reader();
    let mut file = fs::File::create(&tmp).context("cannot create temporary yt-dlp.exe")?;
    io::copy(&mut reader, &mut file).context("failed while writing yt-dlp.exe")?;
    drop(file);
    fs::rename(&tmp, &dest).context("cannot finalize yt-dlp.exe")?;
    Ok(dest)
}

fn lookup_sync(raw: &str, source: DownloadSource) -> Result<Vec<LookupResult>> {
    let query = raw.trim();
    if query.is_empty() {
        return Err(anyhow!("Enter a Spotify URL, audio URL, or song name."));
    }

    if is_direct_audio_url(query) {
        let filename = query
            .split('?')
            .next()
            .unwrap_or(query)
            .rsplit('/')
            .next()
            .unwrap_or("Downloaded Track");
        let stem = Path::new(filename)
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("Downloaded Track")
            .replace(['_', '-'], " ");
        return Ok(vec![LookupResult {
            title: stem,
            artist: "Direct URL".into(),
            album: String::new(),
            genre: None,
            duration_secs: None,
            cover_url: None,
            source_url: query.to_string(),
            source_label: "Direct URL".into(),
            is_direct_audio: true,
        }]);
    }

    if is_spotify_url(query) {
        return lookup_spotify(query);
    }

    if query.starts_with("http://") || query.starts_with("https://") {
        // Generic supported URL (YouTube, SoundCloud, Bandcamp, etc.)
        return Ok(vec![LookupResult {
            title: query.to_string(),
            artist: "Web URL".into(),
            album: String::new(),
            genre: None,
            duration_secs: None,
            cover_url: None,
            source_url: query.to_string(),
            source_label: "URL".into(),
            is_direct_audio: false,
        }]);
    }

    match source {
        DownloadSource::Auto => match lookup_itunes(query) {
            Ok(results) if !results.is_empty() => Ok(results),
            Ok(_) => lookup_deezer(query),
            Err(itunes_err) => lookup_deezer(query).map_err(|_| itunes_err),
        },
        DownloadSource::ITunes => lookup_itunes(query),
        DownloadSource::Deezer => lookup_deezer(query),
        DownloadSource::YouTube => lookup_ytdlp_search(query, "ytsearch10:", "YouTube", true),
        DownloadSource::SoundCloud => {
            lookup_ytdlp_search(query, "scsearch10:", "SoundCloud", false)
        }
    }
}

fn is_direct_audio_url(s: &str) -> bool {
    let lower = s.to_ascii_lowercase();
    if !(lower.starts_with("http://") || lower.starts_with("https://")) {
        return false;
    }
    let path_part = lower.split('?').next().unwrap_or(&lower);
    [".flac", ".mp3", ".wav", ".ogg", ".m4a", ".opus", ".aac"]
        .iter()
        .any(|ext| path_part.ends_with(ext))
}

fn is_spotify_url(s: &str) -> bool {
    let lower = s.to_ascii_lowercase();
    lower.contains("open.spotify.com/") || lower.starts_with("spotify:")
}

#[derive(Deserialize)]
struct SpotifyOEmbed {
    title: Option<String>,
    thumbnail_url: Option<String>,
}

fn lookup_spotify(url: &str) -> Result<Vec<LookupResult>> {
    let normalized = if let Some(rest) = url.strip_prefix("spotify:") {
        let parts: Vec<&str> = rest.split(':').collect();
        if parts.len() >= 2 {
            format!("https://open.spotify.com/{}/{}", parts[0], parts[1])
        } else {
            url.to_string()
        }
    } else {
        url.to_string()
    };

    let agent = http_agent();
    let oembed_resp = agent
        .get("https://open.spotify.com/oembed")
        .query("url", &normalized)
        .call()
        .context("failed to fetch Spotify metadata")?;
    let oembed: SpotifyOEmbed = serde_json::from_reader(oembed_resp.into_reader())
        .context("invalid Spotify oEmbed response")?;

    let raw_title = oembed.title.unwrap_or_else(|| "Spotify Track".to_string());
    let (mut title, mut artist) = split_spotify_title(&raw_title);
    let mut album = String::new();
    let mut duration_secs = None;
    let cover_url = oembed.thumbnail_url;

    // Try enriching artist/album/duration from Spotify page meta tags if artist is missing.
    if artist.is_empty() {
        if let Ok(resp) = agent.get(&normalized).call() {
            if let Ok(html) = resp.into_string() {
                if let Some(desc) = extract_meta_content(&html, "og:description") {
                    // Format is typically "Artist · Song · Year" or "Listen to X on Spotify. Artist · Song · Year"
                    if let Some(parsed_artist) = desc.split('·').next() {
                        let candidate = parsed_artist
                            .trim()
                            .trim_start_matches("Listen to ")
                            .trim();
                        if !candidate.is_empty() && !candidate.eq_ignore_ascii_case(&title) {
                            artist = candidate.to_string();
                        }
                    }
                }
            }
        }
    }

    // Enrich with iTunes metadata if possible for album & duration.
    let search_term = if artist.is_empty() {
        title.clone()
    } else {
        format!("{artist} {title}")
    };
    if let Ok(itunes) = lookup_itunes(&search_term) {
        if let Some(first) = itunes.into_iter().next() {
            if artist.is_empty() {
                artist = first.artist;
            }
            if title.is_empty() {
                title = first.title;
            }
            album = first.album;
            duration_secs = first.duration_secs;
        }
    }

    if artist.is_empty() {
        artist = "Spotify".to_string();
    }

    Ok(vec![LookupResult {
        title,
        artist,
        album,
        genre: None,
        duration_secs,
        cover_url,
        source_url: normalized,
        source_label: "Spotify".into(),
        is_direct_audio: false,
    }])
}

fn split_spotify_title(raw: &str) -> (String, String) {
    if let Some((left, right)) = raw.split_once(" - ") {
        (left.trim().to_string(), right.trim().to_string())
    } else {
        (raw.trim().to_string(), String::new())
    }
}

fn extract_meta_content(html: &str, property: &str) -> Option<String> {
    let needle = format!("property=\"{property}\"");
    let pos = html.find(&needle)?;
    let slice = &html[pos..html.len().min(pos + 500)];
    let content_key = "content=\"";
    let start = slice.find(content_key)? + content_key.len();
    let rest = &slice[start..];
    let end = rest.find('"')?;
    Some(rest[..end].to_string())
}

#[derive(Deserialize)]
struct ITunesResponse {
    results: Vec<ITunesTrack>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ITunesTrack {
    track_name: Option<String>,
    artist_name: Option<String>,
    collection_name: Option<String>,
    primary_genre_name: Option<String>,
    track_time_millis: Option<u64>,
    artwork_url100: Option<String>,
    track_view_url: Option<String>,
}

fn lookup_itunes(query: &str) -> Result<Vec<LookupResult>> {
    let resp = http_agent()
        .get("https://itunes.apple.com/search")
        .query("term", query)
        .query("entity", "song")
        .query("limit", "10")
        .call()
        .context("search request failed")?;
    let parsed: ITunesResponse =
        serde_json::from_reader(resp.into_reader()).context("invalid search response")?;

    let results = parsed
        .results
        .into_iter()
        .filter_map(|t| {
            let title = t.track_name?;
            let artist = t.artist_name.unwrap_or_else(|| "Unknown Artist".into());
            let album = t.collection_name.unwrap_or_default();
            let genre = t.primary_genre_name;
            let duration_secs = t.track_time_millis.map(|ms| ms / 1000);
            let cover_url = t
                .artwork_url100
                .map(|u| u.replace("100x100bb", "600x600bb"));
            let source_url = t.track_view_url.unwrap_or_default();
            Some(LookupResult {
                title,
                artist,
                album,
                genre,
                duration_secs,
                cover_url,
                source_url,
                source_label: "Catalog".into(),
                is_direct_audio: false,
            })
        })
        .collect::<Vec<_>>();

    Ok(results)
}

#[derive(Deserialize)]
struct DeezerSearch {
    #[serde(default)]
    data: Vec<DeezerTrack>,
}

#[derive(Deserialize)]
struct DeezerTrack {
    #[serde(default)]
    title: String,
    #[serde(default)]
    duration: Option<u64>,
    #[serde(default)]
    link: Option<String>,
    #[serde(default)]
    artist: Option<DeezerNamed>,
    #[serde(default)]
    album: Option<DeezerAlbum>,
}

#[derive(Deserialize)]
struct DeezerNamed {
    #[serde(default)]
    name: String,
}

#[derive(Deserialize)]
struct DeezerAlbum {
    #[serde(default)]
    title: String,
    #[serde(default)]
    cover_xl: Option<String>,
    #[serde(default)]
    cover_big: Option<String>,
    #[serde(default)]
    cover_medium: Option<String>,
}

fn lookup_deezer(query: &str) -> Result<Vec<LookupResult>> {
    let resp = http_agent()
        .get("https://api.deezer.com/search")
        .query("q", query)
        .query("limit", "10")
        .call()
        .context("Deezer search request failed")?;
    let parsed: DeezerSearch =
        serde_json::from_reader(resp.into_reader()).context("invalid Deezer search response")?;

    Ok(parsed
        .data
        .into_iter()
        .filter_map(|track| {
            let title = track.title.trim().to_string();
            if title.is_empty() {
                return None;
            }
            let artist = track
                .artist
                .map(|artist| artist.name.trim().to_string())
                .filter(|name| !name.is_empty())
                .unwrap_or_else(|| "Unknown Artist".into());
            let album = track.album.as_ref().map(|album| album.title.clone()).unwrap_or_default();
            let cover_url = track.album.and_then(|album| {
                album
                    .cover_xl
                    .or(album.cover_big)
                    .or(album.cover_medium)
            });
            Some(LookupResult {
                title,
                artist,
                album,
                genre: None,
                duration_secs: track.duration,
                cover_url,
                source_url: track.link.unwrap_or_default(),
                source_label: "Deezer".into(),
                is_direct_audio: false,
            })
        })
        .collect())
}

#[derive(Deserialize)]
struct YtSearchResult {
    #[serde(default)]
    entries: Vec<YtSearchEntry>,
}

#[derive(Deserialize)]
struct YtSearchEntry {
    #[serde(default)]
    id: String,
    #[serde(default)]
    title: String,
    #[serde(default)]
    uploader: Option<String>,
    #[serde(default)]
    channel: Option<String>,
    #[serde(default)]
    duration: Option<f64>,
    #[serde(default)]
    url: Option<String>,
    #[serde(default)]
    webpage_url: Option<String>,
    #[serde(default)]
    thumbnails: Vec<YtThumbnail>,
}

#[derive(Deserialize)]
struct YtThumbnail {
    url: String,
}

/// Runs yt-dlp's flat search (`ytsearch10:` / `scsearch10:`) and turns the
/// entries into selectable results that keep their exact media URL.
fn lookup_ytdlp_search(
    query: &str,
    prefix: &str,
    label: &str,
    youtube: bool,
) -> Result<Vec<LookupResult>> {
    let ytdlp = find_ytdlp().ok_or_else(|| {
        anyhow!("yt-dlp is not installed. Click 'Install yt-dlp' in the Download tab first.")
    })?;
    let target = format!("{prefix}{query}");
    let mut cmd = Command::new(&ytdlp);
    cmd.args([
        "--flat-playlist",
        "--dump-single-json",
        "--no-warnings",
        &target,
    ]);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }

    let output = cmd.output().context("failed to launch yt-dlp")?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let msg = stderr
            .lines()
            .rev()
            .find(|line| !line.trim().is_empty())
            .unwrap_or("yt-dlp search failed");
        return Err(anyhow!("{msg}"));
    }
    let parsed: YtSearchResult =
        serde_json::from_slice(&output.stdout).context("invalid yt-dlp search response")?;
    Ok(parse_ytdlp_entries(parsed.entries, label, youtube))
}

fn parse_ytdlp_entries(
    entries: Vec<YtSearchEntry>,
    label: &str,
    youtube: bool,
) -> Vec<LookupResult> {
    let mut results = Vec::new();
    for entry in entries {
        let raw_title = entry.title.trim();
        if raw_title.is_empty() {
            continue;
        }
        let source_url = if youtube {
            entry
                .url
                .filter(|url| url.starts_with("http"))
                .or_else(|| {
                    (!entry.id.is_empty())
                        .then(|| format!("https://www.youtube.com/watch?v={}", entry.id))
                })
        } else {
            entry
                .webpage_url
                .or(entry.url)
                .filter(|url| url.starts_with("http"))
        };
        let Some(source_url) = source_url else {
            continue;
        };

        let artist = entry
            .uploader
            .or(entry.channel)
            .map(|artist| crate::lyrics::clean_artist(&artist))
            .unwrap_or_default();
        let mut title = crate::lyrics::clean_title(raw_title);
        if !artist.is_empty() {
            // Many music uploads are titled "Artist - Song" or "Song - Artist".
            let lower_title = title.to_ascii_lowercase();
            let lower_artist = artist.to_ascii_lowercase();
            let prefix = format!("{lower_artist} - ");
            let suffix = format!(" - {lower_artist}");
            if lower_title.starts_with(&prefix) {
                let cut = title.len() - (lower_title.len() - prefix.len());
                let stripped = title[cut..].trim().to_string();
                if !stripped.is_empty() {
                    title = stripped;
                }
            } else if lower_title.ends_with(&suffix) {
                let cut = title.len() - suffix.len();
                let stripped = title[..cut].trim().to_string();
                if !stripped.is_empty() {
                    title = stripped;
                }
            }
        }

        let cover_url = entry
            .thumbnails
            .last()
            .map(|thumb| thumb.url.clone())
            .or_else(|| {
                youtube.then(|| {
                    format!("https://i.ytimg.com/vi/{}/hqdefault.jpg", entry.id)
                })
            });

        results.push(LookupResult {
            title,
            artist,
            album: String::new(),
            genre: None,
            duration_secs: entry.duration.map(|secs| secs.round().max(0.0) as u64),
            cover_url,
            source_url,
            source_label: label.to_string(),
            is_direct_audio: false,
        });
    }
    results
}

fn suggest_by_genre_sync(
    playlist_id: i64,
    playlist_name: &str,
    seed_tracks: &[(String, String, Option<String>)],
) -> Result<GenreSuggestionReport> {
    use std::collections::{HashMap, HashSet};

    let mut genre_counts: HashMap<String, u32> = HashMap::new();
    let mut existing_keys: HashSet<String> = HashSet::new();
    let mut seed_artists: Vec<String> = Vec::new();

    for (title, artist, local_genre) in seed_tracks {
        existing_keys.insert(format!(
            "{}::{}",
            title.trim().to_ascii_lowercase(),
            artist.trim().to_ascii_lowercase()
        ));
        if !artist.trim().is_empty() && !seed_artists.iter().any(|a| a.eq_ignore_ascii_case(artist)) {
            seed_artists.push(artist.clone());
        }
        if let Some(g) = local_genre {
            let trimmed = g.trim();
            if !trimmed.is_empty() {
                *genre_counts.entry(trimmed.to_string()).or_insert(0) += 2;
            }
        }
    }

    // Online metadata enrichment for up to 4 seed tracks to detect accurate genres.
    for (title, artist, _) in seed_tracks.iter().take(4) {
        let q = if artist.trim().is_empty() {
            title.clone()
        } else {
            format!("{artist} {title}")
        };
        if let Ok(found) = lookup_itunes(&q) {
            if let Some(first) = found.into_iter().next() {
                if let Some(g) = first.genre {
                    let trimmed = g.trim().to_string();
                    if !trimmed.is_empty() {
                        *genre_counts.entry(trimmed).or_insert(0) += 3;
                    }
                }
            }
        }
    }

    // Fallback when playlist is empty: use playlist name as the seed mood/genre.
    if genre_counts.is_empty() && !playlist_name.trim().is_empty() {
        if let Ok(found) = lookup_itunes(playlist_name.trim()) {
            for item in found.iter().take(5) {
                if let Some(g) = &item.genre {
                    *genre_counts.entry(g.clone()).or_insert(0) += 1;
                }
            }
        }
    }

    let mut ranked_genres: Vec<(String, u32)> = genre_counts.into_iter().collect();
    ranked_genres.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));

    let detected_genres: Vec<String> = ranked_genres
        .iter()
        .take(3)
        .map(|(g, _)| g.clone())
        .collect();

    let mut queries: Vec<String> = Vec::new();
    for g in &detected_genres {
        queries.push(g.clone());
    }
    if let (Some(g), Some(a)) = (detected_genres.first(), seed_artists.first()) {
        queries.push(format!("{a} {g}"));
    }
    if queries.is_empty() {
        queries.push(if playlist_name.trim().is_empty() {
            "Electronic".to_string()
        } else {
            playlist_name.trim().to_string()
        });
    }

    let mut seen_candidates: HashSet<String> = existing_keys;
    let mut suggestions: Vec<GenreSuggestion> = Vec::new();

    for q in queries.into_iter().take(3) {
        let Ok(items) = lookup_itunes(&q) else {
            continue;
        };
        for item in items {
            let key = format!(
                "{}::{}",
                item.title.trim().to_ascii_lowercase(),
                item.artist.trim().to_ascii_lowercase()
            );
            if !seen_candidates.insert(key) {
                continue;
            }
            let item_genre = item.genre.clone().unwrap_or_else(|| "Music".into());
            let mut score = 20u32;
            let mut reasons: Vec<String> = Vec::new();

            if let Some(top) = detected_genres.first() {
                if item_genre.eq_ignore_ascii_case(top) {
                    score += 50;
                    reasons.push(format!("Matches {top}"));
                } else if detected_genres
                    .iter()
                    .any(|g| item_genre.eq_ignore_ascii_case(g))
                {
                    score += 30;
                    reasons.push(format!("Related genre: {item_genre}"));
                }
            }

            if !seed_artists
                .iter()
                .any(|a| a.eq_ignore_ascii_case(&item.artist))
            {
                score += 15;
                if reasons.is_empty() {
                    reasons.push(format!("Discovery · {item_genre}"));
                }
            } else {
                reasons.push("Same artist".into());
            }

            suggestions.push(GenreSuggestion {
                lookup: item,
                genre: item_genre,
                reason: reasons.join(" · "),
                score,
            });
        }
    }

    suggestions.sort_by(|a, b| b.score.cmp(&a.score));
    suggestions.truncate(12);

    Ok(GenreSuggestionReport {
        playlist_id,
        detected_genres,
        suggestions,
    })
}

fn download_sync(item: &LookupResult, format: AudioFormat, output_dir: &Path) -> Result<PathBuf> {
    fs::create_dir_all(output_dir)
        .with_context(|| format!("cannot create {}", output_dir.display()))?;

    if item.is_direct_audio {
        return download_direct_audio(&item.source_url, &item.title, output_dir);
    }

    let ytdlp = find_ytdlp().ok_or_else(|| {
        anyhow!("yt-dlp is not installed. Click 'Install yt-dlp' in the Download tab first.")
    })?;

    let base_name = sanitize_filename(&if item.artist.is_empty()
        || item.artist == "Web URL"
        || item.artist == "Spotify"
    {
        item.title.clone()
    } else {
        format!("{} - {}", item.artist, item.title)
    });

    let target_url_or_query = if matches!(
        item.source_label.as_str(),
        "URL" | "YouTube" | "SoundCloud"
    ) {
        item.source_url.clone()
    } else if item.artist.is_empty() || item.artist == "Spotify" {
        format!("ytsearch1:{}", item.title)
    } else {
        format!("ytsearch1:{} - {}", item.artist, item.title)
    };

    let out_template = output_dir.join(format!("{base_name}.%(ext)s"));
    let expected_path = output_dir.join(format!("{base_name}.{}", format.ext()));

    let mut cmd = Command::new(&ytdlp);
    if let Some(ffmpeg_path) = find_ffmpeg() {
        if let Some(ffmpeg_dir) = ffmpeg_path.parent() {
            cmd.arg("--ffmpeg-location").arg(ffmpeg_dir);
        }
    }
    cmd.arg("-x")
        .arg("--audio-format")
        .arg(format.ytdlp_arg())
        .arg("--audio-quality")
        .arg("0")
        .arg("--no-playlist")
        .arg("--embed-thumbnail")
        .arg("--add-metadata")
        .arg("-o")
        .arg(&out_template)
        .arg(&target_url_or_query);

    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }

    let output = cmd.output().context("failed to launch yt-dlp")?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let msg = stderr
            .lines()
            .rev()
            .find(|l| !l.trim().is_empty())
            .unwrap_or("yt-dlp failed");
        return Err(anyhow!("{msg}"));
    }

    let final_path = if expected_path.is_file() {
        expected_path
    } else if let Some(found) = fs::read_dir(output_dir).ok().and_then(|entries| {
        entries.flatten().map(|e| e.path()).find(|p| {
            p.is_file()
                && p.file_stem()
                    .and_then(|s| s.to_str())
                    .is_some_and(|stem| stem == base_name)
        })
    }) {
        found
    } else {
        expected_path
    };

    if final_path.is_file() {
        let mut tagged_item = item.clone();
        if tagged_item.album.is_empty() && tagged_item.source_label == "URL" {
            if let Ok(Some((t, a, alb, cov))) = enrich_from_file_or_itunes(&final_path) {
                tagged_item.title = t;
                tagged_item.artist = a;
                tagged_item.album = alb;
                if tagged_item.cover_url.is_none() {
                    tagged_item.cover_url = cov;
                }
                tagged_item.source_label = "Catalog".into();
            }
        }
        let _ = apply_metadata_tags(&final_path, &tagged_item);
    }

    Ok(final_path)
}

fn enrich_from_file_or_itunes(path: &Path) -> Result<Option<(String, String, String, Option<String>)>> {
    let Ok(tagged) = lofty::read_from_path(path) else {
        return Ok(None);
    };
    let raw_title = tagged
        .primary_tag()
        .or_else(|| tagged.first_tag())
        .and_then(|t| t.title().map(|s| s.into_owned()))
        .unwrap_or_default();
    if raw_title.is_empty() {
        return Ok(None);
    }
    let cleaned = raw_title
        .replace("(Lyrics)", "")
        .replace("(Official Audio)", "")
        .replace("(Official Video)", "")
        .replace("[Official Video]", "")
        .replace("[Lyrics]", "");
    if let Ok(results) = lookup_itunes(cleaned.trim()) {
        if let Some(first) = results.into_iter().next() {
            return Ok(Some((first.title, first.artist, first.album, first.cover_url)));
        }
    }
    Ok(None)
}

fn apply_metadata_tags(path: &Path, item: &LookupResult) -> Result<()> {
    if item.is_direct_audio {
        return Ok(());
    }
    let mut tagged = lofty::read_from_path(path).context("cannot read downloaded audio tags")?;
    let tag_type = tagged.primary_tag_type();
    if tagged.primary_tag().is_none() {
        tagged.insert_tag(Tag::new(tag_type));
    }

    let cover_bytes = item.cover_url.as_deref().and_then(fetch_square_cover_jpeg);

    if let Some(tag) = tagged.primary_tag_mut() {
        if !item.title.is_empty() && item.source_label != "URL" {
            tag.set_title(item.title.clone());
        }
        if !item.artist.is_empty()
            && item.artist != "Web URL"
            && item.artist != "Spotify"
        {
            tag.set_artist(item.artist.clone());
        }
        if !item.album.is_empty() {
            tag.set_album(item.album.clone());
        }
        if let Some(bytes) = cover_bytes {
            while !tag.pictures().is_empty() {
                let _ = tag.remove_picture(0);
            }
            tag.push_picture(Picture::new_unchecked(
                PictureType::CoverFront,
                Some(MimeType::Jpeg),
                None,
                bytes,
            ));
        }
    }
    tagged
        .save_to_path(path, WriteOptions::default())
        .context("cannot save audio tags")?;
    Ok(())
}

fn fetch_square_cover_jpeg(url: &str) -> Option<Vec<u8>> {
    use std::io::Read as _;
    let resp = http_agent().get(url).call().ok()?;
    let mut raw = Vec::new();
    resp.into_reader().take(8 * 1024 * 1024).read_to_end(&mut raw).ok()?;
    let img = image::load_from_memory(&raw).ok()?;
    let (w, h) = (img.width(), img.height());
    let square = if w != h {
        let side = w.min(h);
        img.crop_imm((w - side) / 2, (h - side) / 2, side, side)
    } else {
        img
    };
    let mut out = std::io::Cursor::new(Vec::new());
    square
        .write_to(&mut out, image::ImageFormat::Jpeg)
        .ok()?;
    Some(out.into_inner())
}

fn download_direct_audio(url: &str, title: &str, output_dir: &Path) -> Result<PathBuf> {
    let ext = url
        .split('?')
        .next()
        .unwrap_or(url)
        .rsplit('.')
        .next()
        .unwrap_or("flac")
        .to_ascii_lowercase();
    let filename = format!("{}.{}", sanitize_filename(title), ext);
    let dest = output_dir.join(filename);
    let tmp = output_dir.join(format!(".{}.part", sanitize_filename(title)));

    let resp = http_agent()
        .get(url)
        .call()
        .with_context(|| format!("failed to download {url}"))?;
    let mut reader = resp.into_reader();
    let mut file = fs::File::create(&tmp).context("cannot create output file")?;
    io::copy(&mut reader, &mut file).context("download interrupted")?;
    drop(file);
    fs::rename(&tmp, &dest).context("cannot finalize downloaded file")?;
    Ok(dest)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_deezer_search_response() {
        let json = r#"{"data":[{"title":"Ghost Town","duration":272,"link":"https://www.deezer.com/track/1","artist":{"name":"Kanye West"},"album":{"title":"ye","cover_xl":"https://img/xl.jpg"}}]}"#;
        let parsed: DeezerSearch = serde_json::from_str(json).unwrap();
        let track = &parsed.data[0];
        assert_eq!(track.title, "Ghost Town");
        assert_eq!(track.duration, Some(272));
        assert_eq!(track.artist.as_ref().unwrap().name, "Kanye West");
        assert_eq!(track.album.as_ref().unwrap().title, "ye");
    }

    #[test]
    fn parses_ytdlp_search_entries() {
        let json = r#"{"entries":[
            {"id":"abc","title":"Kanye West - Ghost Town (Official Video)","uploader":"Kanye West","duration":272,"url":"https://www.youtube.com/watch?v=abc"},
            {"id":"def","title":"Ghost Town (Lyrics)","uploader":"Beyond Lyric","duration":310.4,"url":"https://www.youtube.com/watch?v=def"}
        ]}"#;
        let parsed: YtSearchResult = serde_json::from_str(json).unwrap();
        let results = parse_ytdlp_entries(parsed.entries, "YouTube", true);
        assert_eq!(results.len(), 2);
        assert_eq!(results[0].title, "Ghost Town");
        assert_eq!(results[0].artist, "Kanye West");
        assert_eq!(results[0].duration_secs, Some(272));
        assert_eq!(results[0].source_label, "YouTube");
        assert_eq!(results[0].source_url, "https://www.youtube.com/watch?v=abc");
        assert_eq!(results[0].cover_url.as_deref(), Some("https://i.ytimg.com/vi/abc/hqdefault.jpg"));
        assert_eq!(results[1].title, "Ghost Town");
    }

    #[test]
    fn parses_soundcloud_entries_with_page_url() {
        let json = r#"{"entries":[
            {"id":"1","title":"Ghost Town","uploader":"Someone","duration":273.2,"url":"https://api.soundcloud.com/tracks/1","webpage_url":"https://soundcloud.com/someone/ghost-town"}
        ]}"#;
        let parsed: YtSearchResult = serde_json::from_str(json).unwrap();
        let results = parse_ytdlp_entries(parsed.entries, "SoundCloud", false);
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].source_url, "https://soundcloud.com/someone/ghost-town");
        assert_eq!(results[0].duration_secs, Some(273));
        assert_eq!(results[0].source_label, "SoundCloud");
    }

    #[test]
    #[ignore = "hits the live Deezer API and yt-dlp search"]
    fn live_lookup_free_sources() {
        let deezer = lookup_sync("Ghost Town Kanye West", DownloadSource::Deezer).unwrap();
        assert!(
            deezer
                .iter()
                .any(|r| r.source_label == "Deezer"
                    && r.title.to_lowercase().contains("ghost town")),
            "no Deezer hit: {deezer:?}"
        );

        let youtube = lookup_sync("ghost town kanye west", DownloadSource::YouTube).unwrap();
        assert!(
            youtube
                .iter()
                .any(|r| r.source_label == "YouTube"
                    && r.source_url.starts_with("https://www.youtube.com/watch?v=")),
            "no YouTube hit: {youtube:?}"
        );

        let soundcloud =
            lookup_sync("ghost town kanye west", DownloadSource::SoundCloud).unwrap();
        assert!(
            soundcloud
                .iter()
                .any(|r| r.source_label == "SoundCloud"
                    && r.source_url.starts_with("https://soundcloud.com/")),
            "no SoundCloud hit: {soundcloud:?}"
        );
    }
}

fn sanitize_filename(name: &str) -> String {
    let cleaned: String = name
        .chars()
        .map(|c| match c {
            '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*' => '_',
            c if c.is_control() => '_',
            c => c,
        })
        .collect();
    let trimmed = cleaned.trim().trim_matches('.');
    if trimmed.is_empty() {
        "track".to_string()
    } else {
        trimmed.chars().take(120).collect()
    }
}
