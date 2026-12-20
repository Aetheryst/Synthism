//! Spotify playlist importer.
//!
//! Public Spotify playlists expose their track list on the embed page
//! (`open.spotify.com/embed/playlist/<id>`) as a `__NEXT_DATA__` JSON blob.
//! No Spotify account, API key or browser is needed. The embed feed is capped
//! at 100 tracks, which [`SpotifyPlaylist::capped`] reports to the UI.
//!
//! Imported entries are matched against the local library by normalized
//! title/artist (with duration as a tie-breaker), so a playlist can be
//! recreated from the files the user already owns and the gaps can be offered
//! for download.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::mpsc::Sender;
use std::time::Duration;

use anyhow::{anyhow, bail, Context, Result};
use serde_json::Value;

use crate::db::Track;
use crate::downloader::LookupResult;

/// Spotify's public embed page only includes the first 100 entries.
pub const MAX_EMBED_TRACKS: usize = 100;

const MATCH_THRESHOLD: f32 = 0.68;
const EMBED_USER_AGENT: &str =
    "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/126.0 Safari/537.36";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SpotifyTrack {
    pub title: String,
    pub artist: String,
    pub duration_ms: u64,
    pub uri: String,
}

impl SpotifyTrack {
    /// Builds the downloader lookup used to fetch a missing track via yt-dlp.
    pub fn as_lookup(&self) -> LookupResult {
        LookupResult {
            title: self.title.clone(),
            artist: self.artist.clone(),
            album: String::new(),
            genre: None,
            duration_secs: (self.duration_ms > 0).then(|| self.duration_ms / 1000),
            cover_url: None,
            source_url: self.uri.clone(),
            source_label: "Spotify".into(),
            is_direct_audio: false,
        }
    }
}

#[derive(Clone, Debug)]
pub struct SpotifyPlaylist {
    pub id: String,
    pub name: String,
    pub owner: String,
    pub cover_url: Option<String>,
    pub tracks: Vec<SpotifyTrack>,
    /// `true` when Spotify's embed page stopped at [`MAX_EMBED_TRACKS`].
    pub capped: bool,
}

impl SpotifyPlaylist {
    pub fn cover_url(&self) -> Option<&str> {
        self.cover_url.as_deref()
    }
}

/// One Spotify entry paired with the best local match (if any).
#[derive(Clone, Debug)]
pub struct ImportMatch {
    pub spotify: SpotifyTrack,
    pub local: Option<Track>,
    pub score: f32,
}

impl ImportMatch {
    pub fn is_missing(&self) -> bool {
        self.local.is_none()
    }
}

#[derive(Clone, Debug)]
pub struct SpotifyImport {
    pub playlist: SpotifyPlaylist,
    pub matches: Vec<ImportMatch>,
}

impl SpotifyImport {
    pub fn matched_count(&self) -> usize {
        self.matches.iter().filter(|m| m.local.is_some()).count()
    }

    pub fn missing(&self) -> impl Iterator<Item = &ImportMatch> {
        self.matches.iter().filter(|m| m.local.is_none())
    }

    pub fn missing_count(&self) -> usize {
        self.matches.len() - self.matched_count()
    }
}

/// Fetches a playlist and matches it against the library on a worker thread.
pub fn spawn_import(
    input: String,
    db_path: PathBuf,
    tx: Sender<Result<SpotifyImport, String>>,
) {
    std::thread::spawn(move || {
        let result = build_import(&input, &db_path).map_err(|err| format!("{err:#}"));
        let _ = tx.send(result);
    });
}

fn build_import(input: &str, db_path: &Path) -> Result<SpotifyImport> {
    let id = playlist_id_from_input(input).ok_or_else(|| {
        anyhow!(
            "That doesn't look like a Spotify playlist link. Copy a link like \
             https://open.spotify.com/playlist/… and try again."
        )
    })?;
    let playlist = fetch_playlist(&id)?;
    let library = crate::db::Library::open(db_path)?;
    let local = library.all(500_000)?;
    let matches = match_tracks(&playlist.tracks, &local);
    Ok(SpotifyImport { playlist, matches })
}

/// Extracts a playlist id from a share URL, URI, or bare id.
pub fn playlist_id_from_input(input: &str) -> Option<String> {
    let input = input.trim();
    if input.is_empty() {
        return None;
    }
    if let Some(rest) = input
        .strip_prefix("spotify:playlist:")
        .or_else(|| input.strip_prefix("spotify:user:").and_then(|rest| {
            // spotify:user:<name>:playlist:<id>
            rest.split_once(":playlist:").map(|(_, id)| id)
        }))
    {
        return valid_id(rest.split(':').next()?);
    }
    let lower = input.to_ascii_lowercase();
    if let Some(pos) = lower.find("playlist/") {
        let rest = &input[pos + "playlist/".len()..];
        let id: String = rest.chars().take_while(|c| c.is_ascii_alphanumeric()).collect();
        return valid_id(&id);
    }
    if let Some(pos) = lower.find("playlist:") {
        let rest = &input[pos + "playlist:".len()..];
        let id: String = rest.chars().take_while(|c| c.is_ascii_alphanumeric()).collect();
        return valid_id(&id);
    }
    // Allow a bare id pasted on its own.
    valid_id(input)
}

fn valid_id(id: &str) -> Option<String> {
    let id = id.trim();
    if (10..=64).contains(&id.len()) && id.chars().all(|c| c.is_ascii_alphanumeric()) {
        Some(id.to_string())
    } else {
        None
    }
}

/// Downloads and parses the public embed page for playlist `id`.
pub fn fetch_playlist(id: &str) -> Result<SpotifyPlaylist> {
    if valid_id(id).as_deref() != Some(id) {
        bail!("Invalid Spotify playlist id.");
    }
    let url = format!("https://open.spotify.com/embed/playlist/{id}");
    let agent = ureq::AgentBuilder::new()
        .timeout_connect(Duration::from_secs(10))
        .timeout_read(Duration::from_secs(25))
        .user_agent(EMBED_USER_AGENT)
        .build();
    let response = agent.get(&url).call().map_err(|err| match err {
        ureq::Error::Status(404, _) => {
            anyhow!("Spotify could not find that playlist. Check that the link is correct.")
        }
        other => anyhow!("Could not reach Spotify: {other}"),
    })?;
    let html = response
        .into_string()
        .context("could not read Spotify's response")?;
    parse_embed_html(&html, id)
}

/// Parses an embed page's `__NEXT_DATA__` blob. Kept public for tests.
pub fn parse_embed_html(html: &str, id: &str) -> Result<SpotifyPlaylist> {
    let json_text = extract_next_data(html)
        .ok_or_else(|| anyhow!("Spotify returned an unexpected page. Please try again."))?;
    let root: Value =
        serde_json::from_str(json_text).context("could not read Spotify's playlist data")?;
    let entity = root
        .pointer("/props/pageProps/state/data/entity")
        .filter(|value| value.is_object())
        .ok_or_else(|| {
            anyhow!(
                "That playlist is private or unavailable. Only public Spotify playlists can be imported."
            )
        })?;

    let kind = entity.get("type").and_then(Value::as_str).unwrap_or("");
    if !kind.is_empty() && kind != "playlist" {
        bail!("That link is not a playlist. Paste a public Spotify playlist link.");
    }

    let name = entity
        .get("name")
        .and_then(Value::as_str)
        .or_else(|| entity.get("title").and_then(Value::as_str))
        .unwrap_or("Spotify Playlist")
        .trim()
        .to_string();
    let owner = entity
        .get("subtitle")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .unwrap_or("Spotify")
        .to_string();
    let cover_url = entity
        .pointer("/coverArt/sources/0/url")
        .and_then(Value::as_str)
        .map(str::to_string);

    let mut tracks = Vec::new();
    let mut capped = false;
    if let Some(list) = entity.get("trackList").and_then(Value::as_array) {
        // The embed endpoint returns at most 100 entries, so a full list of
        // 100 means more tracks may exist behind the cap.
        capped = list.len() >= MAX_EMBED_TRACKS;
        for item in list {
            let entry_type = item
                .get("entityType")
                .and_then(Value::as_str)
                .unwrap_or("track");
            if entry_type != "track" {
                continue;
            }
            let title = item
                .get("title")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim()
                .to_string();
            if title.is_empty() {
                continue;
            }
            let artist = item
                .get("subtitle")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .unwrap_or("Unknown Artist")
                .to_string();
            let duration_ms = item.get("duration").and_then(Value::as_u64).unwrap_or(0);
            let uri = item
                .get("uri")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            tracks.push(SpotifyTrack {
                title,
                artist,
                duration_ms,
                uri,
            });
        }
    }
    if tracks.is_empty() {
        bail!("This playlist has no playable tracks.");
    }
    if tracks.len() >= MAX_EMBED_TRACKS {
        capped = true;
    }

    Ok(SpotifyPlaylist {
        id: id.to_string(),
        name,
        owner,
        cover_url,
        tracks,
        capped,
    })
}

fn extract_next_data(html: &str) -> Option<&str> {
    let marker = html.find("__NEXT_DATA__")?;
    let open = html[marker..].find('>')? + marker + 1;
    let close = html[open..].find("</script>")? + open;
    Some(html[open..close].trim())
}

// ---------------------------------------------------------------------------
// Library matching
// ---------------------------------------------------------------------------

/// Pairs each Spotify entry with the best matching local track, in playlist
/// order. Entries with no confident match stay `local: None` (missing).
pub fn match_tracks(spotify: &[SpotifyTrack], local: &[Track]) -> Vec<ImportMatch> {
    let prepared: Vec<Prepared> = local
        .iter()
        .map(|track| Prepared::new(&track.title, &track.artist, track.duration_ms))
        .collect();

    spotify
        .iter()
        .map(|entry| {
            let wanted = Prepared::new(&entry.title, &entry.artist, entry.duration_ms);
            let mut best: Option<(usize, f32)> = None;
            for (index, candidate) in prepared.iter().enumerate() {
                let score = match_score(&wanted, candidate);
                if score >= MATCH_THRESHOLD && best.map_or(true, |(_, top)| score > top) {
                    best = Some((index, score));
                }
            }
            match best {
                Some((index, score)) => ImportMatch {
                    spotify: entry.clone(),
                    local: Some(local[index].clone()),
                    score,
                },
                None => ImportMatch {
                    spotify: entry.clone(),
                    local: None,
                    score: 0.0,
                },
            }
        })
        .collect()
}

/// Normalized text used on both sides of matching.
struct Prepared {
    title_full: String,
    title_stripped: String,
    artist_full: String,
    artist_primary: String,
    duration_ms: u64,
}

impl Prepared {
    fn new(title: &str, artist: &str, duration_ms: u64) -> Self {
        let title_stripped_raw = strip_feat(&strip_brackets(title));
        let artist_primary_raw = primary_artist(artist);
        Self {
            title_full: fold_text(title),
            title_stripped: fold_text(&title_stripped_raw),
            artist_full: fold_text(artist),
            artist_primary: fold_text(&artist_primary_raw),
            duration_ms,
        }
    }
}

fn match_score(wanted: &Prepared, candidate: &Prepared) -> f32 {
    let title = text_similarity(
        &wanted.title_full,
        &wanted.title_stripped,
        &candidate.title_full,
        &candidate.title_stripped,
    );
    if title < 0.6 {
        return 0.0;
    }
    let artist = text_similarity(
        &wanted.artist_full,
        &wanted.artist_primary,
        &candidate.artist_full,
        &candidate.artist_primary,
    );
    // A different/remixed song with a generic shared title should only match
    // when the artist agrees or the duration is nearly identical.
    if title < 0.99 && artist < 0.2 {
        return 0.0;
    }
    let mut score = 0.66 * title + 0.34 * artist;
    if wanted.duration_ms > 0 && candidate.duration_ms > 0 {
        let diff = wanted.duration_ms.abs_diff(candidate.duration_ms);
        if diff <= 2_000 {
            score += 0.08;
        } else if diff <= 6_000 {
            score += 0.04;
        } else if diff > 20_000 {
            score -= 0.10;
        }
    }
    score.clamp(0.0, 1.0)
}

fn text_similarity(a_full: &str, a_alt: &str, b_full: &str, b_alt: &str) -> f32 {
    [
        (a_full, b_full),
        (a_full, b_alt),
        (a_alt, b_full),
        (a_alt, b_alt),
    ]
    .iter()
    .map(|(a, b)| string_similarity(a, b))
    .fold(0.0_f32, f32::max)
}

fn string_similarity(a: &str, b: &str) -> f32 {
    if a.is_empty() || b.is_empty() {
        return 0.0;
    }
    if a == b {
        return 1.0;
    }
    let (short, long) = if a.len() <= b.len() { (a, b) } else { (b, a) };
    if short.len() >= 6 && contains_phrase(long, short) {
        return 0.86;
    }
    token_jaccard(a, b)
}

fn contains_phrase(long: &str, short: &str) -> bool {
    let Some(index) = long.find(short) else {
        return false;
    };
    // ASCII titles need word boundaries so "Love" does not match "Lovely".
    // CJK text has no spaces, so a direct substring hit is meaningful there.
    if short.is_ascii() {
        let before_ok = long[..index]
            .chars()
            .next_back()
            .map_or(true, |c| !c.is_alphanumeric());
        let end = index + short.len();
        let after_ok = long[end..]
            .chars()
            .next()
            .map_or(true, |c| !c.is_alphanumeric());
        before_ok && after_ok
    } else {
        true
    }
}

fn token_jaccard(a: &str, b: &str) -> f32 {
    let a_tokens: HashSet<&str> = a.split_whitespace().collect();
    let b_tokens: HashSet<&str> = b.split_whitespace().collect();
    if a_tokens.is_empty() || b_tokens.is_empty() {
        return 0.0;
    }
    let common = a_tokens.intersection(&b_tokens).count();
    let union = a_tokens.len() + b_tokens.len() - common;
    common as f32 / union.max(1) as f32
}

/// Lowercases, turns `&` into "and" and collapses punctuation to spaces.
fn fold_text(input: &str) -> String {
    let lower = input.to_lowercase().replace('&', " and ");
    let mut out = String::with_capacity(lower.len());
    for ch in lower.chars() {
        if ch.is_alphanumeric() {
            out.push(ch);
        } else {
            out.push(' ');
        }
    }
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn strip_brackets(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut depth = 0i32;
    for ch in input.chars() {
        match ch {
            '(' | '[' | '{' | '【' | '（' | '［' => depth += 1,
            ')' | ']' | '}' | '】' | '）' | '］' => {
                if depth > 0 {
                    depth -= 1;
                }
            }
            _ if depth == 0 => out.push(ch),
            _ => {}
        }
    }
    out
}

fn strip_feat(input: &str) -> String {
    let lower = input.to_ascii_lowercase();
    let mut cut = input.len();
    for marker in [" feat. ", " feat ", " ft. ", " ft ", " featuring "] {
        if let Some(pos) = lower.find(marker) {
            cut = cut.min(pos);
        }
    }
    input[..cut].trim().to_string()
}

fn primary_artist(artist: &str) -> String {
    let lower = artist.to_ascii_lowercase();
    let mut cut = artist.len();
    for marker in [
        " feat. ", " feat ", " ft. ", " ft ", " featuring ", ", ", " & ", " x ", " with ",
        " vs. ", "、", "／",
    ] {
        if let Some(pos) = lower.find(marker) {
            cut = cut.min(pos);
        }
    }
    let trimmed = artist[..cut].trim();
    if trimmed.is_empty() {
        artist.to_string()
    } else {
        trimmed.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn local(id: i64, title: &str, artist: &str, duration_ms: u64) -> Track {
        Track {
            id,
            path: PathBuf::from(format!("C:\\Music\\{id}.flac")),
            title: title.to_string(),
            artist: artist.to_string(),
            album: "Album".to_string(),
            album_artist: None,
            track_no: None,
            disc_no: None,
            year: None,
            genre: None,
            duration_ms,
            sample_rate: None,
            bitrate: None,
            channels: None,
            size: 0,
        }
    }

    fn spotify(title: &str, artist: &str, duration_ms: u64) -> SpotifyTrack {
        SpotifyTrack {
            title: title.to_string(),
            artist: artist.to_string(),
            duration_ms,
            uri: "spotify:track:test".to_string(),
        }
    }

    #[test]
    fn parses_playlist_links_in_several_shapes() {
        let id = "37i9dQZF1DWXRqgorJj26U";
        assert_eq!(
            playlist_id_from_input(&format!("https://open.spotify.com/playlist/{id}?si=abc")).as_deref(),
            Some(id)
        );
        assert_eq!(
            playlist_id_from_input(&format!("https://open.spotify.com/intl-de/playlist/{id}")).as_deref(),
            Some(id)
        );
        assert_eq!(playlist_id_from_input(&format!("spotify:playlist:{id}")).as_deref(), Some(id));
        assert_eq!(
            playlist_id_from_input(&format!("spotify:user:someone:playlist:{id}")).as_deref(),
            Some(id)
        );
        assert_eq!(playlist_id_from_input(id).as_deref(), Some(id));
        assert_eq!(playlist_id_from_input("https://open.spotify.com/track/abc"), None);
        assert_eq!(playlist_id_from_input("not a link"), None);
    }

    #[test]
    fn parses_embed_json() {
        let html = r#"<!DOCTYPE html><html><body>
            <script id="__NEXT_DATA__" type="application/json">
            {"props":{"pageProps":{"state":{"data":{"entity":{
              "type":"playlist","name":"Road Trip","subtitle":"Alex",
              "coverArt":{"sources":[{"url":"https://i.scdn.co/image/cover"}]},
              "trackList":[
                {"uri":"spotify:track:1","title":"First Song","subtitle":"Artist One","duration":201000,"entityType":"track"},
                {"uri":"spotify:track:2","title":"Second Song","subtitle":"Artist Two, Guest","duration":185500,"entityType":"track"},
                {"uri":"spotify:episode:3","title":"An Episode","subtitle":"Podcast","duration":900000,"entityType":"episode"}
              ]
            }}}}}}
            </script></body></html>"#;
        let playlist = parse_embed_html(html, "abc123").unwrap();
        assert_eq!(playlist.name, "Road Trip");
        assert_eq!(playlist.owner, "Alex");
        assert_eq!(playlist.cover_url(), Some("https://i.scdn.co/image/cover"));
        assert_eq!(playlist.tracks.len(), 2);
        assert_eq!(playlist.tracks[0].title, "First Song");
        assert_eq!(playlist.tracks[1].artist, "Artist Two, Guest");
        assert_eq!(playlist.tracks[0].duration_ms, 201_000);
        assert!(!playlist.capped);

        let lookup = playlist.tracks[0].as_lookup();
        assert_eq!(lookup.title, "First Song");
        assert_eq!(lookup.source_label, "Spotify");
        assert_eq!(lookup.duration_secs, Some(201));
        assert!(!lookup.is_direct_audio);
    }

    #[test]
    fn private_or_broken_pages_report_errors() {
        let empty = parse_embed_html("<html>nope</html>", "abc123").unwrap_err();
        assert!(empty.to_string().contains("unexpected page"));

        let private = parse_embed_html(
            r#"<script id="__NEXT_DATA__">{"props":{"pageProps":{"state":{"data":{}}}}}</script>"#,
            "abc123",
        )
        .unwrap_err();
        assert!(private.to_string().contains("private or unavailable"));
    }

    #[test]
    fn marks_capped_playlists() {
        let items: Vec<String> = (0..MAX_EMBED_TRACKS)
            .map(|i| {
                format!(
                    r#"{{"uri":"spotify:track:{i}","title":"Song {i}","subtitle":"Artist","duration":180000,"entityType":"track"}}"#
                )
            })
            .collect();
        let html = format!(
            r#"<script id="__NEXT_DATA__">{{"props":{{"pageProps":{{"state":{{"data":{{"entity":{{"type":"playlist","name":"Long","trackList":[{}]}}}}}}}}}}}}</script>"#,
            items.join(",")
        );
        let playlist = parse_embed_html(&html, "abc123").unwrap();
        assert_eq!(playlist.tracks.len(), MAX_EMBED_TRACKS);
        assert!(playlist.capped);
    }

    #[test]
    fn matches_exact_titles_and_strips_versions() {
        let library = vec![
            local(1, "Ai no Sukima [~umu. ver~]", "MIMI feat. umu.", 219_000),
            local(2, "Blinding Lights (Remastered)", "The Weeknd", 200_000),
            local(3, "哀の隙間", "MIMI", 219_000),
        ];
        let entries = vec![
            spotify("Ai no Sukima", "MIMI, umu.", 219_040),
            spotify("Blinding Lights", "The Weeknd", 200_040),
            spotify("哀の隙間", "MIMI", 219_000),
        ];
        let matches = match_tracks(&entries, &library);
        assert_eq!(matches[0].local.as_ref().map(|t| t.id), Some(1));
        assert_eq!(matches[1].local.as_ref().map(|t| t.id), Some(2));
        assert_eq!(matches[2].local.as_ref().map(|t| t.id), Some(3));
        assert!(matches.iter().all(|m| !m.is_missing()));
        assert!(matches[0].score >= MATCH_THRESHOLD);
    }

    #[test]
    fn leaves_missing_tracks_unmatched() {
        let library = vec![
            local(1, "Hello", "Lionel Richie", 248_000),
            local(2, "Love", "Artist", 180_000),
        ];
        let entries = vec![
            // Same title, different artist and duration -> should not match.
            spotify("Hello", "Adele", 295_000),
            // "Love" must not match "Lovely" by containment.
            spotify("Lovely", "Billie Eilish", 200_000),
            spotify("Never Heard Of It", "Nobody", 200_000),
        ];
        let matches = match_tracks(&entries, &library);
        assert!(matches.iter().all(|m| m.is_missing()));

        let import = SpotifyImport {
            playlist: SpotifyPlaylist {
                id: "x".into(),
                name: "P".into(),
                owner: "O".into(),
                cover_url: None,
                tracks: entries,
                capped: false,
            },
            matches,
        };
        assert_eq!(import.matched_count(), 0);
        assert_eq!(import.missing_count(), 3);
        assert_eq!(import.missing().count(), 3);
    }

    #[test]
    fn mixed_playlist_reports_both_sides() {
        let library = vec![local(10, "Stay", "The Kid LAROI & Justin Bieber", 201_000)];
        let entries = vec![
            spotify("Stay", "The Kid LAROI, Justin Bieber", 201_464),
            spotify("Ghost", "Justin Bieber", 153_000),
        ];
        let matches = match_tracks(&entries, &library);
        assert_eq!(matches[0].local.as_ref().map(|t| t.id), Some(10));
        assert!(matches[1].is_missing());
    }

    #[test]
    #[ignore = "needs network access to Spotify"]
    fn fetches_a_live_public_playlist() {
        let playlist = fetch_playlist("37i9dQZF1DWXRqgorJj26U").unwrap();
        assert!(!playlist.name.is_empty());
        assert!(playlist.tracks.len() >= 50, "got {} tracks", playlist.tracks.len());
        assert!(playlist.tracks.iter().all(|t| !t.title.is_empty()));
    }
}
