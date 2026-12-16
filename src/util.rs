use std::time::Duration;

use rand::seq::SliceRandom;

use crate::db::Track;

pub fn format_duration(duration: Duration) -> String {
    let total = duration.as_secs();
    if total >= 3600 {
        format!("{}:{:02}:{:02}", total / 3600, (total % 3600) / 60, total % 60)
    } else {
        format!("{:02}:{:02}", total / 60, total % 60)
    }
}

pub fn human_play_time(milliseconds: i64) -> String {
    let minutes = milliseconds / 60_000;
    if minutes == 0 {
        return if milliseconds > 0 {
            "<1m".to_string()
        } else {
            "0m".to_string()
        };
    }
    if minutes >= 60 {
        format!("{}h {:02}m", minutes / 60, minutes % 60)
    } else {
        format!("{minutes}m")
    }
}

pub fn human_bytes(bytes: i64) -> String {
    const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    let mut value = bytes.max(0) as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit + 1 < UNITS.len() {
        value /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{} {}", bytes.max(0), UNITS[unit])
    } else {
        format!("{value:.1} {}", UNITS[unit])
    }
}

/// Truncates by characters (not bytes) so tagged non-ASCII text stays intact.
pub fn shorten(text: &str, width: usize) -> String {
    if text.chars().count() <= width {
        return text.to_string();
    }
    let mut shortened: String = text.chars().take(width.saturating_sub(1)).collect();
    shortened.push('~');
    shortened
}

pub fn print_tracks(tracks: &[Track]) {
    if tracks.is_empty() {
        println!("(no tracks)");
        return;
    }
    println!(
        "{:>6}  {:<40}  {:<26}  {:<28}  {:>7}",
        "ID", "Title", "Artist", "Album", "Time"
    );
    for track in tracks {
        println!(
            "{:>6}  {:<40}  {:<26}  {:<28}  {:>7}",
            track.id,
            shorten(&track.title, 40),
            shorten(&track.artist, 26),
            shorten(&track.album, 28),
            format_duration(Duration::from_millis(track.duration_ms)),
        );
    }
}

pub fn shuffle(tracks: &mut [Track]) {
    tracks.shuffle(&mut rand::thread_rng());
}
