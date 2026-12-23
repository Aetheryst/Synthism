//! Discord Rich Presence integration for Synthism.
//!
//! Runs on a dedicated background thread so Discord IPC connection/reconnect
//! and iTunes album-cover URL lookups never block the UI or audio threads.
//! The worker retries on its own, so playback that starts before Discord (or
//! keeps going while Discord restarts) still shows up once Discord is there.

use std::collections::HashMap;
use std::sync::mpsc::{channel, Receiver, RecvTimeoutError, Sender};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use discord_rich_presence::{
    activity::{Activity, ActivityType, Assets, Timestamps},
    DiscordIpc, DiscordIpcClient,
};
use serde::Deserialize;

const DISCORD_APP_ID: &str = "1583109320189542572";
const FALLBACK_ASSET: &str = "synthism_logo";
const USER_AGENT: &str = "Synthism/0.4.2 (Discord RPC)";
const PAUSE_CLEAR_AFTER: Duration = Duration::from_secs(180);
/// How often a disconnected worker retries the Discord IPC pipe.
const CONNECT_RETRY: Duration = Duration::from_secs(5);
/// How often a connected worker re-sends the current activity. This also
/// notices when Discord closed or restarted and reconnects on the next try.
const KEEPALIVE: Duration = Duration::from_secs(30);

#[derive(Clone, Debug)]
pub struct PresenceState {
    pub title: String,
    pub artist: String,
    pub album: String,
    pub paused: bool,
    pub elapsed_secs: u64,
    pub duration_secs: u64,
}

#[derive(Clone, Debug)]
pub enum DiscordCmd {
    Update(PresenceState),
    Clear,
    SetEnabled(bool),
}

/// The activity currently being shown, with its playback timestamps frozen
/// when the track was reported so keepalive re-sends never shift the
/// progress bar.
#[derive(Clone, Debug)]
struct ActivePresence {
    state: PresenceState,
    timestamps: Option<(i64, i64)>,
}

pub fn spawn_worker(initial_enabled: bool) -> Sender<DiscordCmd> {
    let (tx, rx) = channel();
    std::thread::Builder::new()
        .name("synthism-discord".into())
        .spawn(move || run_worker(rx, initial_enabled))
        .ok();
    tx
}

fn run_worker(rx: Receiver<DiscordCmd>, mut enabled: bool) {
    let mut client: Option<DiscordIpcClient> = None;
    let mut cover_cache: HashMap<String, Option<String>> = HashMap::new();
    let mut active: Option<ActivePresence> = None;
    let mut paused_since: Option<Instant> = None;
    let mut cleared_for_pause = false;
    let mut last_sync: Option<Instant> = None;

    loop {
        let timeout = if paused_since.is_some() && !cleared_for_pause {
            Duration::from_secs(2)
        } else {
            CONNECT_RETRY
        };

        let cmd = match rx.recv_timeout(timeout) {
            Ok(cmd) => Some(cmd),
            Err(RecvTimeoutError::Timeout) => None,
            Err(RecvTimeoutError::Disconnected) => break,
        };

        if let Some(first) = cmd {
            // Handle every queued command in order. For example, toggling
            // Discord RPC on while a track is playing queues SetEnabled(true)
            // followed by Update, and both need to run.
            let mut pending = vec![first];
            while let Ok(next) = rx.try_recv() {
                pending.push(next);
            }

            for cmd in pending {
                match cmd {
                    DiscordCmd::SetEnabled(on) => {
                        enabled = on;
                        if !enabled {
                            if let Some(c) = client.as_mut() {
                                let _ = c.clear_activity();
                                let _ = c.close();
                            }
                            client = None;
                        } else if let Some(presence) = active.as_ref() {
                            if !cleared_for_pause {
                                apply_presence(&mut client, &mut cover_cache, presence);
                                last_sync = Some(Instant::now());
                            }
                        }
                    }
                    DiscordCmd::Clear => {
                        active = None;
                        paused_since = None;
                        cleared_for_pause = false;
                        if let Some(c) = client.as_mut() {
                            let _ = c.clear_activity();
                        }
                    }
                    DiscordCmd::Update(state) => {
                        if state.paused {
                            if paused_since.is_none() {
                                paused_since = Some(Instant::now());
                            }
                        } else {
                            paused_since = None;
                            cleared_for_pause = false;
                        }
                        let timestamps = playback_timestamps(&state, unix_now());
                        active = Some(ActivePresence { state, timestamps });
                        if enabled && !cleared_for_pause {
                            if let Some(presence) = active.as_ref() {
                                apply_presence(&mut client, &mut cover_cache, presence);
                                last_sync = Some(Instant::now());
                            }
                        }
                    }
                }
            }
        }

        if let Some(since) = paused_since {
            if !cleared_for_pause && since.elapsed() >= PAUSE_CLEAR_AFTER {
                cleared_for_pause = true;
                if let Some(c) = client.as_mut() {
                    let _ = c.clear_activity();
                }
            }
        }

        // Keep the presence alive, and reconnect when Discord starts after
        // playback began or restarts while a track is playing.
        if enabled && !cleared_for_pause {
            if let Some(presence) = active.as_ref() {
                let interval = if client.is_none() {
                    CONNECT_RETRY
                } else {
                    KEEPALIVE
                };
                let due = last_sync.map_or(true, |at| at.elapsed() >= interval);
                if due {
                    apply_presence(&mut client, &mut cover_cache, presence);
                    last_sync = Some(Instant::now());
                }
            }
        }
    }

    if let Some(mut c) = client {
        let _ = c.clear_activity();
        let _ = c.close();
    }
}

fn unix_now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs() as i64
}

/// Discord shows elapsed time from `start` and remaining time from `end`.
/// Returns `None` while paused or when the duration is unknown.
fn playback_timestamps(state: &PresenceState, now: i64) -> Option<(i64, i64)> {
    if state.paused || state.duration_secs == 0 {
        return None;
    }
    let elapsed = state.elapsed_secs.min(state.duration_secs) as i64;
    let start = now - elapsed;
    let end = start + state.duration_secs as i64;
    Some((start, end))
}

fn apply_presence(
    client: &mut Option<DiscordIpcClient>,
    cover_cache: &mut HashMap<String, Option<String>>,
    presence: &ActivePresence,
) {
    let state = &presence.state;
    let cover_key = format!(
        "{}::{}::{}",
        state.artist.trim().to_ascii_lowercase(),
        state.title.trim().to_ascii_lowercase(),
        state.album.trim().to_ascii_lowercase()
    );
    let cover_url = cover_cache
        .entry(cover_key)
        .or_insert_with(|| lookup_cover_url(&state.artist, &state.title))
        .clone();

    let details = if state.title.trim().is_empty() {
        "Synthism".to_string()
    } else {
        state.title.clone()
    };
    let artist = if state.artist.trim().is_empty() {
        "Local Music".to_string()
    } else if state.paused {
        format!("{} · Paused", state.artist)
    } else {
        state.artist.clone()
    };
    let large_text = if state.album.trim().is_empty() {
        "Synthism"
    } else {
        state.album.as_str()
    };

    // Try once to connect/send, and if the pipe is dead (Discord may have
    // restarted) drop the client and retry once with a fresh connection.
    for attempt in 0..2 {
        if client.is_none() {
            match DiscordIpcClient::new(DISCORD_APP_ID) {
                Ok(mut c) => {
                    if c.connect().is_ok() {
                        *client = Some(c);
                    } else {
                        return;
                    }
                }
                Err(_) => return,
            }
        }

        let mut assets = Assets::new()
            .large_image(cover_url.as_deref().unwrap_or(FALLBACK_ASSET))
            .large_text(large_text);
        if state.paused {
            assets = assets.small_text("Paused");
        }
        let mut activity = Activity::new()
            .activity_type(ActivityType::Listening)
            .details(&details)
            .state(&artist)
            .assets(assets);
        if let Some((start, end)) = presence.timestamps {
            activity = activity.timestamps(Timestamps::new().start(start).end(end));
        }

        let result = match client.as_mut() {
            Some(c) => c.set_activity(activity),
            None => return,
        };
        if result.is_ok() {
            return;
        }
        if let Some(mut dead) = client.take() {
            let _ = dead.close();
        }
        if attempt == 1 {
            return;
        }
    }
}

#[derive(Deserialize)]
struct ITunesSearchResp {
    results: Vec<ITunesArtworkItem>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ITunesArtworkItem {
    artwork_url100: Option<String>,
}

fn lookup_cover_url(artist: &str, title: &str) -> Option<String> {
    let term = format!("{artist} {title}").trim().to_string();
    if term.is_empty() {
        return None;
    }
    let agent = ureq::AgentBuilder::new()
        .timeout_connect(Duration::from_secs(5))
        .timeout_read(Duration::from_secs(8))
        .user_agent(USER_AGENT)
        .build();
    let resp = agent
        .get("https://itunes.apple.com/search")
        .query("term", &term)
        .query("entity", "song")
        .query("limit", "1")
        .call()
        .ok()?;
    let parsed: ITunesSearchResp = serde_json::from_reader(resp.into_reader()).ok()?;
    parsed
        .results
        .into_iter()
        .next()
        .and_then(|item| item.artwork_url100)
        .map(|u| u.replace("100x100bb", "600x600bb"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn state(paused: bool, elapsed_secs: u64, duration_secs: u64) -> PresenceState {
        PresenceState {
            title: "Track".into(),
            artist: "Artist".into(),
            album: "Album".into(),
            paused,
            elapsed_secs,
            duration_secs,
        }
    }

    #[test]
    fn timestamps_count_down_from_the_current_position() {
        let now = 1_000_000;
        assert_eq!(
            playback_timestamps(&state(false, 30, 180), now),
            Some((now - 30, now + 150))
        );
    }

    #[test]
    fn paused_or_unknown_duration_has_no_timestamps() {
        assert_eq!(playback_timestamps(&state(true, 30, 180), 1_000_000), None);
        assert_eq!(playback_timestamps(&state(false, 30, 0), 1_000_000), None);
    }

    #[test]
    fn elapsed_is_clamped_to_the_track_duration() {
        let now = 1_000_000;
        assert_eq!(
            playback_timestamps(&state(false, 999, 180), now),
            Some((now - 180, now))
        );
    }
}
