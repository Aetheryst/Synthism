//! Discord Rich Presence integration for Synthism.
//!
//! Runs on a dedicated background thread so Discord IPC connection/reconnect
//! and iTunes album-cover URL lookups never block the UI or audio threads.

use std::collections::HashMap;
use std::sync::mpsc::{channel, Receiver, Sender};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use discord_rich_presence::{
    activity::{Activity, ActivityType, Assets, Timestamps},
    DiscordIpc, DiscordIpcClient,
};
use serde::Deserialize;

const DISCORD_APP_ID: &str = "1583109320189542572";
const FALLBACK_ASSET: &str = "synthism_logo";
const USER_AGENT: &str = "Synthism/0.3 (Discord RPC)";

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
    let mut last_state: Option<PresenceState> = None;

    while let Ok(cmd) = rx.recv() {
        // Coalesce bursty updates so we always process the latest command.
        let mut latest = cmd;
        while let Ok(next) = rx.try_recv() {
            latest = next;
        }

        match latest {
            DiscordCmd::SetEnabled(on) => {
                enabled = on;
                if !enabled {
                    if let Some(c) = client.as_mut() {
                        let _ = c.clear_activity();
                        let _ = c.close();
                    }
                    client = None;
                } else if let Some(state) = last_state.clone() {
                    apply_presence(&mut client, &mut cover_cache, &state);
                }
            }
            DiscordCmd::Clear => {
                last_state = None;
                if let Some(c) = client.as_mut() {
                    let _ = c.clear_activity();
                }
            }
            DiscordCmd::Update(state) => {
                last_state = Some(state.clone());
                if enabled {
                    apply_presence(&mut client, &mut cover_cache, &state);
                }
            }
        }
    }

    if let Some(mut c) = client {
        let _ = c.clear_activity();
        let _ = c.close();
    }
}

fn apply_presence(
    client: &mut Option<DiscordIpcClient>,
    cover_cache: &mut HashMap<String, Option<String>>,
    state: &PresenceState,
) {
    if client.is_none() {
        if let Ok(mut c) = DiscordIpcClient::new(DISCORD_APP_ID) {
            if c.connect().is_ok() {
                *client = Some(c);
            }
        }
    }

    let Some(c) = client.as_mut() else {
        return;
    };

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

    let mut assets = Assets::new()
        .large_image(cover_url.as_deref().unwrap_or(FALLBACK_ASSET))
        .large_text(if state.album.trim().is_empty() {
            "Synthism"
        } else {
            state.album.as_str()
        });

    if state.paused {
        assets = assets.small_text("Paused");
    }

    let mut activity = Activity::new()
        .activity_type(ActivityType::Listening)
        .details(&details)
        .state(&artist)
        .assets(assets);

    if !state.paused && state.duration_secs > 0 {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs() as i64;
        let elapsed = state.elapsed_secs.min(state.duration_secs) as i64;
        let start = now - elapsed;
        let end = start + state.duration_secs as i64;
        activity = activity.timestamps(Timestamps::new().start(start).end(end));
    }

    if c.set_activity(activity).is_err() {
        // Discord may have restarted; drop client and reconnect once.
        let _ = c.close();
        *client = None;
        if let Ok(mut reconnected) = DiscordIpcClient::new(DISCORD_APP_ID) {
            if reconnected.connect().is_ok() {
                let mut retry_assets = Assets::new()
                    .large_image(cover_url.as_deref().unwrap_or(FALLBACK_ASSET))
                    .large_text(if state.album.trim().is_empty() {
                        "Synthism"
                    } else {
                        state.album.as_str()
                    });
                if state.paused {
                    retry_assets = retry_assets.small_text("Paused");
                }
                let mut retry_activity = Activity::new()
                    .activity_type(ActivityType::Listening)
                    .details(&details)
                    .state(&artist)
                    .assets(retry_assets);
                if !state.paused && state.duration_secs > 0 {
                    let now = SystemTime::now()
                        .duration_since(UNIX_EPOCH)
                        .unwrap_or_default()
                        .as_secs() as i64;
                    let elapsed = state.elapsed_secs.min(state.duration_secs) as i64;
                    let start = now - elapsed;
                    let end = start + state.duration_secs as i64;
                    retry_activity =
                        retry_activity.timestamps(Timestamps::new().start(start).end(end));
                }
                let _ = reconnected.set_activity(retry_activity);
                *client = Some(reconnected);
            }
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
