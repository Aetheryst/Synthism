//! Online lyrics for local files.
//!
//! [LRCLIB](https://lrclib.net) is a free, key-less database of synced and
//! plain lyrics. Tracks are matched by title and artist, so local files with
//! reasonable tags work without any account or API key. Requests run on a
//! worker thread and successful results are cached on disk.

use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::mpsc::{channel, Receiver, Sender};
use std::time::Duration;

use serde::{Deserialize, Serialize};

const USER_AGENT: &str = "Synthism/0.4 (local music player; https://lrclib.net)";
const ENDPOINT_SEARCH: &str = "https://lrclib.net/api/search";
const ENDPOINT_GET: &str = "https://lrclib.net/api/get";

/// A single timed line of lyrics.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LyricLine {
    pub at_ms: u64,
    pub text: String,
}

/// Lyrics for one track, either word-timed or plain text.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Lyrics {
    pub title: String,
    pub artist: String,
    pub duration: f64,
    pub instrumental: bool,
    pub synced: bool,
    pub lines: Vec<LyricLine>,
    pub plain: Vec<String>,
    pub source: String,
}

impl Lyrics {
    pub fn has_content(&self) -> bool {
        self.instrumental || !self.lines.is_empty() || !self.plain.is_empty()
    }
}

#[derive(Debug, Clone)]
pub enum LyricsOutcome {
    Found(Lyrics),
    NotFound,
    Error(String),
}

/// What the UI asked the worker for. `key` is the cache identity.
#[derive(Debug, Clone)]
pub struct LyricsRequest {
    pub key: String,
    pub title: String,
    pub artist: String,
    pub album: String,
    pub duration: Duration,
    /// Bypass the in-memory miss cache (used by the "try again" button).
    pub force: bool,
    /// When false, only the on-disk cache is consulted.
    pub allow_network: bool,
}

/// Stable cache key for one track. The path is deliberately not included so
/// moving a file does not lose its lyrics.
pub fn cache_key(title: &str, artist: &str, album: &str, duration: Duration) -> String {
    format!(
        "{}\u{1f}{}\u{1f}{}\u{1f}{}",
        title,
        artist,
        album,
        duration.as_millis()
    )
}

/// Starts the background lyrics worker.
pub fn spawn_worker() -> (Sender<LyricsRequest>, Receiver<(String, LyricsOutcome)>) {
    let (request_tx, request_rx) = channel::<LyricsRequest>();
    let (result_tx, result_rx) = channel::<(String, LyricsOutcome)>();

    std::thread::Builder::new()
        .name("synthism-lyrics".into())
        .spawn(move || {
            let agent = ureq::AgentBuilder::new()
                .timeout_connect(Duration::from_secs(6))
                .timeout_read(Duration::from_secs(10))
                .user_agent(USER_AGENT)
                .build();
            let mut misses: HashSet<String> = HashSet::new();

            while let Ok(request) = request_rx.recv() {
                let outcome = if let Some(cached) = read_cache(&request.key) {
                    LyricsOutcome::Found(cached)
                } else if !request.allow_network {
                    LyricsOutcome::NotFound
                } else if !request.force && misses.contains(&request.key) {
                    LyricsOutcome::NotFound
                } else {
                    match lookup(&agent, &request) {
                        Ok(Some(lyrics)) => {
                            write_cache(&request.key, &lyrics);
                            LyricsOutcome::Found(lyrics)
                        }
                        Ok(None) => {
                            misses.insert(request.key.clone());
                            LyricsOutcome::NotFound
                        }
                        Err(err) => LyricsOutcome::Error(err),
                    }
                };

                if result_tx.send((request.key, outcome)).is_err() {
                    break;
                }
            }
        })
        .ok();

    (request_tx, result_rx)
}

/// One-shot lookup for tools that are not using the background worker.
pub fn fetch_now(
    title: &str,
    artist: &str,
    album: &str,
    duration: Duration,
) -> LyricsOutcome {
    let key = cache_key(title, artist, album, duration);
    if let Some(cached) = read_cache(&key) {
        return LyricsOutcome::Found(cached);
    }

    let agent = ureq::AgentBuilder::new()
        .timeout_connect(Duration::from_secs(6))
        .timeout_read(Duration::from_secs(10))
        .user_agent(USER_AGENT)
        .build();
    let request = LyricsRequest {
        key: key.clone(),
        title: title.to_string(),
        artist: artist.to_string(),
        album: album.to_string(),
        duration,
        force: true,
        allow_network: true,
    };

    match lookup(&agent, &request) {
        Ok(Some(lyrics)) => {
            write_cache(&key, &lyrics);
            LyricsOutcome::Found(lyrics)
        }
        Ok(None) => LyricsOutcome::NotFound,
        Err(err) => LyricsOutcome::Error(err),
    }
}

#[derive(Clone, PartialEq, Eq)]
enum Query {
    /// `/api/search?track_name=...&artist_name=...`
    Fields {
        track: String,
        artist: Option<String>,
    },
    /// `/api/search?q=...` free-text fallback across title/artist/album.
    Free(String),
}

fn lookup(agent: &ureq::Agent, request: &LyricsRequest) -> Result<Option<Lyrics>, String> {
    let raw_title = request.title.trim();
    let raw_artist = request.artist.trim();
    let raw_album = request.album.trim();
    let cleaned_title = clean_title(raw_title);
    let cleaned_artist = clean_artist(raw_artist);
    let primary = primary_artist(&cleaned_artist);
    let duration_secs = request.duration.as_secs_f64();
    let valid_duration = (1.0..=3600.0).contains(&duration_secs);

    // 1. Exact lookup. LRCLIB's /api/get matches title, artist, album and
    // duration (±2 s) and returns the single best record.
    if valid_duration && !cleaned_artist.is_empty() {
        let album = (!raw_album.is_empty()).then_some(raw_album);
        let exact = fetch_get(
            agent,
            &cleaned_title,
            &cleaned_artist,
            album,
            duration_secs.round() as u64,
        )
        .ok()
        .flatten();
        if let Some(lyrics) = exact {
            if lyrics.has_content()
                && score(
                    &lyrics,
                    &cleaned_title,
                    Some(&cleaned_artist),
                    request.duration,
                ) > 0
            {
                return Ok(Some(lyrics));
            }
        }
    }

    // 2. Search fallbacks: cleaned fields, primary artist, title only, raw
    // title, a free-text query, and "Artist - Title" tag orders.
    let mut queries: Vec<Query> = Vec::new();
    let mut push = |query: Query| {
        if !queries.contains(&query) {
            queries.push(query);
        }
    };
    push(Query::Fields {
        track: cleaned_title.clone(),
        artist: Some(cleaned_artist.clone()),
    });
    if primary != cleaned_artist {
        push(Query::Fields {
            track: cleaned_title.clone(),
            artist: Some(primary),
        });
    }
    push(Query::Fields {
        track: cleaned_title.clone(),
        artist: None,
    });
    if !cleaned_artist.is_empty() {
        push(Query::Free(format!("{cleaned_title} {cleaned_artist}")));
    }
    if raw_title != cleaned_title {
        push(Query::Fields {
            track: raw_title.to_string(),
            artist: Some(cleaned_artist.clone()),
        });
    }
    if let Some((left, right)) = raw_title.split_once(" - ") {
        let (left, right) = (left.trim(), right.trim());
        if !left.is_empty() && !right.is_empty() {
            push(Query::Fields {
                track: right.to_string(),
                artist: Some(left.to_string()),
            });
            push(Query::Fields {
                track: left.to_string(),
                artist: Some(right.to_string()),
            });
        }
    }

    let mut best: Option<(i64, Lyrics)> = None;
    let mut sent = 0usize;
    for query in queries {
        if sent > 0 {
            // LRCLIB asks clients to space out sequential requests.
            std::thread::sleep(Duration::from_millis(160));
        }
        sent += 1;

        let entries = match search(agent, &query) {
            Ok(entries) => entries,
            Err(err) => {
                if best.is_some() {
                    break;
                }
                return Err(err);
            }
        };
        let (want_title, want_artist) = match &query {
            Query::Fields { track, artist } => (track.as_str(), artist.as_deref()),
            Query::Free(_) => (
                cleaned_title.as_str(),
                (!cleaned_artist.is_empty()).then_some(cleaned_artist.as_str()),
            ),
        };
        for entry in entries {
            let Some(lyrics) = entry.into_lyrics() else {
                continue;
            };
            if !lyrics.has_content() {
                continue;
            }
            let value = score(&lyrics, want_title, want_artist, request.duration);
            if value > 0 && best.as_ref().map(|(top, _)| value > *top).unwrap_or(true) {
                best = Some((value, lyrics));
            }
        }
        // A strong synced hit is worth stopping for; plain fallbacks keep the
        // loop going in case another query finds a timed version.
        if best
            .as_ref()
            .map(|(value, lyrics)| lyrics.synced && *value >= 180)
            .unwrap_or(false)
        {
            break;
        }
    }

    Ok(best.map(|(_, lyrics)| lyrics))
}

fn fetch_get(
    agent: &ureq::Agent,
    track_name: &str,
    artist_name: &str,
    album_name: Option<&str>,
    duration_secs: u64,
) -> Result<Option<Lyrics>, String> {
    let mut url = format!(
        "{ENDPOINT_GET}?track_name={}&artist_name={}",
        encode(track_name),
        encode(artist_name)
    );
    if let Some(album) = album_name.filter(|album| !album.trim().is_empty()) {
        url.push_str("&album_name=");
        url.push_str(&encode(album));
    }
    if (1..=3600).contains(&duration_secs) {
        url.push_str(&format!("&duration={duration_secs}"));
    }

    let response = match agent.get(&url).call() {
        Ok(response) => response,
        Err(ureq::Error::Status(400 | 404, _)) => return Ok(None),
        Err(ureq::Error::Status(code, _)) => {
            return Err(format!("lyrics service answered with HTTP {code}"));
        }
        Err(err) => return Err(format!("could not reach the lyrics service: {err}")),
    };

    let body = response
        .into_string()
        .map_err(|err| format!("could not read the lyrics response: {err}"))?;
    let track: ApiTrack = serde_json::from_str(&body)
        .map_err(|err| format!("unexpected lyrics response: {err}"))?;
    Ok(track.into_lyrics())
}

fn search(agent: &ureq::Agent, query: &Query) -> Result<Vec<ApiTrack>, String> {
    let url = match query {
        Query::Fields { track, artist } => {
            let mut url = format!("{ENDPOINT_SEARCH}?track_name={}", encode(track));
            if let Some(artist) = artist
                .as_ref()
                .filter(|artist| !artist.trim().is_empty())
            {
                url.push_str("&artist_name=");
                url.push_str(&encode(artist.as_str()));
            }
            url
        }
        Query::Free(text) => format!("{ENDPOINT_SEARCH}?q={}", encode(text)),
    };

    let response = match agent.get(&url).call() {
        Ok(response) => response,
        Err(ureq::Error::Status(400 | 404, _)) => return Ok(Vec::new()),
        Err(ureq::Error::Status(code, _)) => {
            return Err(format!("lyrics service answered with HTTP {code}"));
        }
        Err(err) => return Err(format!("could not reach the lyrics service: {err}")),
    };

    let body = response
        .into_string()
        .map_err(|err| format!("could not read the lyrics response: {err}"))?;
    serde_json::from_str(&body).map_err(|err| format!("unexpected lyrics response: {err}"))
}

#[derive(Debug, Deserialize)]
struct ApiTrack {
    #[serde(rename = "trackName", default)]
    track_name: String,
    #[serde(rename = "artistName", default)]
    artist_name: String,
    #[serde(default)]
    duration: f64,
    #[serde(default)]
    instrumental: bool,
    #[serde(rename = "syncedLyrics", default)]
    synced_lyrics: Option<String>,
    #[serde(rename = "plainLyrics", default)]
    plain_lyrics: Option<String>,
}

impl ApiTrack {
    fn into_lyrics(self) -> Option<Lyrics> {
        let lines = self
            .synced_lyrics
            .as_deref()
            .map(parse_lrc)
            .unwrap_or_default();
        let plain = self
            .plain_lyrics
            .as_deref()
            .map(plain_lines)
            .unwrap_or_default();

        if !self.instrumental && lines.is_empty() && plain.is_empty() {
            return None;
        }

        Some(Lyrics {
            title: self.track_name,
            artist: self.artist_name,
            duration: self.duration,
            instrumental: self.instrumental,
            synced: !lines.is_empty(),
            lines,
            plain,
            source: "LRCLIB".to_string(),
        })
    }
}

fn score(
    lyrics: &Lyrics,
    want_title: &str,
    want_artist: Option<&str>,
    want_duration: Duration,
) -> i64 {
    let found_title = normalize(&lyrics.title);
    let wanted_title = normalize(want_title);
    if wanted_title.is_empty() || found_title.is_empty() {
        return 0;
    }

    let mut score = if found_title == wanted_title {
        60
    } else if found_title.contains(&wanted_title) || wanted_title.contains(&found_title) {
        22
    } else {
        // A loose word overlap still counts a little, e.g. "Ai no Sukima" vs
        // "Ai no Sukima (Umu ver.)" after bracket stripping.
        let words: Vec<&str> = wanted_title.split(' ').filter(|word| !word.is_empty()).collect();
        let hits = words
            .iter()
            .filter(|word| found_title.contains(**word))
            .count();
        if words.is_empty() || hits * 2 < words.len() {
            return 0;
        }
        10
    };

    if let Some(artist) = want_artist {
        let found_artist = normalize(&clean_artist(&lyrics.artist));
        let wanted_artist = normalize(&clean_artist(artist));
        if !wanted_artist.is_empty() {
            if found_artist == wanted_artist {
                score += 40;
            } else if found_artist.contains(&wanted_artist)
                || wanted_artist.contains(&found_artist)
            {
                score += 18;
            } else {
                let found_primary = normalize(&primary_artist(&clean_artist(&lyrics.artist)));
                let wanted_primary = normalize(&primary_artist(&clean_artist(artist)));
                if !found_primary.is_empty()
                    && !wanted_primary.is_empty()
                    && (found_primary == wanted_primary
                        || found_primary.contains(&wanted_primary)
                        || wanted_primary.contains(&found_primary))
                {
                    score += 8;
                } else {
                    score -= 20;
                }
            }
        }
    }

    if lyrics.synced {
        score += 100;
    }

    let want = want_duration.as_secs_f64();
    if want > 1.0 && lyrics.duration > 0.0 {
        let diff = (want - lyrics.duration).abs();
        score += if diff <= 2.0 {
            70
        } else if diff <= 6.0 {
            30
        } else if diff <= 15.0 {
            0
        } else {
            -40
        };
    }

    score
}

/// Parses LRC (and the `mm:ss:xx` variant some editors emit).
pub fn parse_lrc(text: &str) -> Vec<LyricLine> {
    let mut offset_ms: i64 = 0;
    let mut lines = Vec::new();

    for raw in text.lines() {
        let raw = raw.trim_end_matches('\r');
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            continue;
        }
        if let Some(value) = trimmed
            .strip_prefix("[offset:")
            .and_then(|rest| rest.strip_suffix(']'))
        {
            offset_ms = value.trim().parse().unwrap_or(0);
            continue;
        }

        let mut rest = raw;
        let mut stamps = Vec::new();
        while let Some(after) = rest.strip_prefix('[') {
            let Some(end) = after.find(']') else {
                break;
            };
            let tag = &after[..end];
            match parse_timestamp(tag) {
                Some(ms) => {
                    stamps.push(ms);
                    rest = &after[end + 1..];
                }
                None => break,
            }
        }
        if stamps.is_empty() {
            continue;
        }

        let text = rest.trim().to_string();
        for ms in stamps {
            let at = (ms as i64 + offset_ms).max(0) as u64;
            lines.push(LyricLine {
                at_ms: at,
                text: text.clone(),
            });
        }
    }

    lines.sort_by_key(|line| line.at_ms);
    lines
}

fn parse_timestamp(tag: &str) -> Option<u64> {
    let (minutes, rest) = tag.split_once(':')?;
    let minutes: u64 = minutes.trim().parse().ok()?;
    let (seconds, fraction) = if let Some((seconds, fraction)) = rest.split_once('.') {
        (seconds, Some(fraction))
    } else if let Some((seconds, fraction)) = rest.split_once(':') {
        (seconds, Some(fraction))
    } else {
        (rest, None)
    };
    let seconds: u64 = seconds.trim().parse().ok()?;

    let millis = match fraction {
        Some(fraction) => {
            let digits: String = fraction.trim().chars().take(3).collect();
            if digits.is_empty() {
                0
            } else {
                let value: u64 = digits.parse().ok()?;
                match digits.len() {
                    1 => value * 100,
                    2 => value * 10,
                    _ => value,
                }
            }
        }
        None => 0,
    };

    Some((minutes * 60 + seconds) * 1000 + millis)
}

fn plain_lines(text: &str) -> Vec<String> {
    text.lines()
        .map(|line| line.trim_end_matches('\r').trim().to_string())
        .filter(|line| !line.is_empty())
        .collect()
}

/// Strips metadata noise from a title before it is sent to LRCLIB:
/// bracketed qualifiers (`[~umu. ver~]`, `(Remastered 2011)`, `[Official Video]`),
/// trailing ` - Live` / ` - Remaster` style suffixes, and inline features or
/// producer credits (`Song feat. Someone`, `Song prod. by Someone`).
pub fn clean_title(title: &str) -> String {
    let mut text = String::with_capacity(title.len());
    let mut depth = 0usize;
    for ch in title.chars() {
        match ch {
            '(' | '[' | '【' | '（' | '〈' | '{' | '｛' => {
                if depth == 0 && !text.is_empty() && !text.ends_with(' ') {
                    text.push(' ');
                }
                depth += 1;
            }
            ')' | ']' | '】' | '）' | '〉' | '}' | '｝' => {
                depth = depth.saturating_sub(1);
            }
            _ if depth == 0 => text.push(ch),
            _ => {}
        }
    }

    let mut cleaned = collapse_whitespace(&text);
    loop {
        let Some((base, suffix)) = cleaned.rsplit_once(" - ") else {
            break;
        };
        let suffix = suffix.trim();
        if !is_qualifier_suffix(suffix) {
            break;
        }
        let base = base.trim();
        if base.is_empty() {
            break;
        }
        cleaned = base.to_string();
    }

    cleaned = strip_inline_credits(&cleaned);
    cleaned = cleaned
        .trim_matches(|ch: char| {
            ch.is_whitespace() || matches!(ch, '-' | '–' | '—' | ',' | ';' | '|')
        })
        .to_string();

    if cleaned.is_empty() {
        title.trim().to_string()
    } else {
        cleaned
    }
}

/// True when the part after " - " is a version/edition qualifier rather than
/// part of the song title (so "Song - Live at Home" is stripped, while
/// "Song - Ghost Town" is kept).
fn is_qualifier_suffix(suffix: &str) -> bool {
    let lower = suffix.to_ascii_lowercase();
    let tokens: Vec<String> = lower
        .split(|ch: char| !ch.is_alphanumeric())
        .filter(|token| !token.is_empty())
        .map(str::to_string)
        .collect();
    let Some(first) = tokens.first().map(String::as_str) else {
        return false;
    };
    const LEADING: &[&str] = &[
        "live",
        "remaster",
        "remastered",
        "remix",
        "edit",
        "version",
        "ver",
        "instrumental",
        "acoustic",
        "demo",
        "mono",
        "stereo",
        "slowed",
        "sped",
        "nightcore",
        "reverb",
        "official",
        "from",
        "radio",
        "single",
        "extended",
        "short",
        "bonus",
        "club",
        "ost",
        "soundtrack",
        "lyrics",
        "lyric",
        "visualizer",
        "feat",
        "ft",
        "featuring",
        "prod",
        "mix",
        "tv",
    ];
    if LEADING.contains(&first) {
        return true;
    }
    // "2011 Remaster", "2020 Mix", etc.
    if first.chars().all(|ch| ch.is_ascii_digit()) && tokens.len() > 1 {
        return tokens[1..].iter().any(|token| {
            matches!(
                token.as_str(),
                "remaster" | "remastered" | "mix" | "version" | "ver" | "edit"
            )
        });
    }
    false
}

fn strip_inline_credits(title: &str) -> String {
    let lower = title.to_ascii_lowercase();
    let mut cut = title.len();
    for marker in [
        " feat. ",
        " feat ",
        " ft. ",
        " ft ",
        " featuring ",
        " prod. ",
        " prod by ",
    ] {
        if let Some(index) = lower.find(marker) {
            cut = cut.min(index);
        }
    }
    let head = title[..cut].trim();
    if head.is_empty() {
        title.trim().to_string()
    } else {
        head.to_string()
    }
}

fn collapse_whitespace(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Cuts featured artists and auto-generated "- Topic" suffixes so
/// `MIMI feat. umu.` becomes `MIMI`.
pub fn clean_artist(artist: &str) -> String {
    let mut text = artist.trim().to_string();
    if text.to_ascii_lowercase().ends_with(" - topic") {
        text.truncate(text.len() - " - topic".len());
        text = text.trim().to_string();
    }
    let lower = text.to_ascii_lowercase();
    let mut cut: Option<usize> = None;
    for marker in [" feat. ", " feat ", " ft. ", " ft ", " featuring "] {
        if let Some(index) = lower.find(marker) {
            cut = Some(cut.map_or(index, |current: usize| current.min(index)));
        }
    }
    if let Some(index) = cut {
        let head = text[..index].trim();
        if !head.is_empty() {
            return head.to_string();
        }
    }
    text
}

/// First artist in a collaboration credit (`A & B`, `A, B`, `A / B`). Used only
/// as a search fallback, so group names keep their full credit on the first try.
fn primary_artist(artist: &str) -> String {
    let text = clean_artist(artist);
    let lower = text.to_ascii_lowercase();
    let mut cut = text.len();
    for marker in [" & ", " and ", ", ", " x ", " / ", " ; ", " vs. ", " vs "] {
        if let Some(index) = lower.find(marker) {
            cut = cut.min(index);
        }
    }
    let head = text[..cut].trim();
    if head.is_empty() {
        text
    } else {
        head.to_string()
    }
}

fn normalize(text: &str) -> String {
    text.chars()
        .flat_map(|ch| ch.to_lowercase())
        .filter(|ch| ch.is_alphanumeric())
        .collect()
}

fn encode(input: &str) -> String {
    let mut encoded = String::with_capacity(input.len() * 3);
    for byte in input.as_bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                encoded.push(*byte as char)
            }
            b' ' => encoded.push('+'),
            _ => encoded.push_str(&format!("%{byte:02X}")),
        }
    }
    encoded
}

fn cache_path(key: &str) -> PathBuf {
    crate::config::lyrics_cache_dir().join(format!("{:016x}.json", fnv(key)))
}

fn read_cache(key: &str) -> Option<Lyrics> {
    let text = std::fs::read_to_string(cache_path(key)).ok()?;
    let lyrics: Lyrics = serde_json::from_str(&text).ok()?;
    if lyrics.has_content() {
        Some(lyrics)
    } else {
        None
    }
}

fn write_cache(key: &str, lyrics: &Lyrics) {
    let path = cache_path(key);
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    if let Ok(json) = serde_json::to_vec(lyrics) {
        let _ = std::fs::write(path, json);
    }
}

fn fnv(text: &str) -> u64 {
    let mut hash = 0xcbf2_9ce4_8422_2325u64;
    for byte in text.bytes() {
        hash ^= byte as u64;
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_synced_lyrics_with_offsets() {
        let lrc = "[ar:Someone]\n[offset:+250]\n[00:01.50] first\n[00:02.005]second\n[00:03:20] third\n";
        let lines = parse_lrc(lrc);
        assert_eq!(lines.len(), 3);
        assert_eq!(lines[0].at_ms, 1750);
        assert_eq!(lines[0].text, "first");
        assert_eq!(lines[1].at_ms, 2255);
        assert_eq!(lines[1].text, "second");
        assert_eq!(lines[2].at_ms, 3450);
        assert_eq!(lines[2].text, "third");
    }

    #[test]
    fn cleans_titles_and_artists_for_matching() {
        assert_eq!(clean_title("Ai no Sukima [~umu. ver~]"), "Ai no Sukima");
        assert_eq!(clean_title("Blue Hour (Remastered 2011)"), "Blue Hour");
        assert_eq!(clean_title("Song - Live at Home"), "Song");
        assert_eq!(clean_title("Plain title"), "Plain title");
        assert_eq!(clean_title("Ghost Town (feat. PARTYNEXTDOOR)"), "Ghost Town");
        assert_eq!(clean_title("Song feat. Someone"), "Song");
        assert_eq!(clean_title("Song [Official Video]"), "Song");
        assert_eq!(clean_title("Song - 2011 Remaster"), "Song");
        assert_eq!(clean_title("Song - Live - Remastered"), "Song");
        assert_eq!(clean_title("Song prod. by Someone"), "Song");
        assert_eq!(clean_title("Song (Prod. by Someone)"), "Song");
        assert_eq!(clean_title("Artist - Ghost Town"), "Artist - Ghost Town");
        assert_eq!(clean_title("Artist - Video Games"), "Artist - Video Games");
        assert_eq!(clean_artist("MIMI feat. umu."), "MIMI");
        assert_eq!(clean_artist("Kite ft. Aoi"), "Kite");
        assert_eq!(clean_artist("Kite - Topic"), "Kite");
        assert_eq!(clean_artist("Kite"), "Kite");
        assert_eq!(primary_artist("A & B"), "A");
        assert_eq!(primary_artist("A, B & C"), "A");
    }

    #[test]
    fn greeting_follows_local_time_of_day() {
        assert_eq!(crate::app::greeting_for_hour(8), "Good morning");
        assert_eq!(crate::app::greeting_for_hour(13), "Good afternoon");
        assert_eq!(crate::app::greeting_for_hour(19), "Good evening");
    }

    #[test]
    fn matching_prefers_synced_and_close_durations() {
        let synced = Lyrics {
            title: "Ai no Sukima".into(),
            artist: "Mimi".into(),
            duration: 219.0,
            instrumental: false,
            synced: true,
            lines: vec![LyricLine {
                at_ms: 0,
                text: "line".into(),
            }],
            plain: Vec::new(),
            source: "LRCLIB".into(),
        };
        let plain = Lyrics {
            synced: false,
            lines: Vec::new(),
            duration: 219.0,
            ..synced.clone()
        };
        let want = Duration::from_secs(219);
        assert!(
            score(&synced, "Ai no Sukima", Some("MIMI"), want)
                > score(&plain, "Ai no Sukima", Some("MIMI"), want)
        );
        assert_eq!(score(&synced, "Something Else", Some("Nobody"), want), 0);
    }

    #[test]
    #[ignore = "hits the live LRCLIB API"]
    fn live_lookup_recovers_messy_metadata() {
        let messy = fetch_now(
            "Ghost Town (feat. PARTYNEXTDOOR)",
            "Kanye West",
            "ye",
            Duration::from_secs(272),
        );
        assert!(matches!(messy, LyricsOutcome::Found(_)), "got {messy:?}");

        let japanese = fetch_now(
            "Ai no Sukima [~umu. ver~]",
            "MIMI feat. umu.",
            "",
            Duration::from_secs(219),
        );
        assert!(matches!(japanese, LyricsOutcome::Found(_)), "got {japanese:?}");
    }

    #[test]
    fn cache_keys_differ_by_track_identity() {
        assert_ne!(
            cache_key("A", "B", "C", Duration::from_secs(1)),
            cache_key("A", "B", "C", Duration::from_secs(2))
        );
    }
}
