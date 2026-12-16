use std::io::{self, Write};
use std::time::Duration;

use anyhow::Result;

use crate::db::Library;
use crate::player::{Cmd, Player, QueueItem, RepeatMode, Status};
use crate::util::format_duration;

pub fn run(player: &Player, lib: &Library) -> Result<()> {
    println!("type `help` for commands, `q` to quit");
    let mut announced: Option<i64> = None;

    loop {
        // Pick up track changes that happened while we were waiting for input.
        if let Ok(status) = player.status() {
            let id = status.current.as_ref().map(|item| item.id);
            if id != announced {
                announced = id;
                match &status.current {
                    Some(item) => println!(
                        "> now playing: {}  [{} / {}]",
                        item.display,
                        status.index + 1,
                        status.total
                    ),
                    None if status.finished && status.total > 0 => println!("> queue finished"),
                    None => {}
                }
            }
        }

        print!("synthism> ");
        io::stdout().flush()?;

        let mut line = String::new();
        if io::stdin().read_line(&mut line)? == 0 {
            println!();
            break;
        }
        let line = line.trim();
        if line.is_empty() {
            continue;
        }

        let (command, argument) = split_command(line);
        match command.as_str() {
            "q" | "quit" | "exit" => break,
            "help" | "h" | "?" => print_help(),
            "play" => match argument {
                Some(query) => play_query(player, lib, query)?,
                None => println!("usage: play <text|track id>"),
            },
            "pause" | "resume" | "toggle" | "t" => player.send(Cmd::Toggle)?,
            "next" | "n" => player.send(Cmd::Next)?,
            "prev" | "back" | "b" => player.send(Cmd::Prev)?,
            "repeat" => match argument.and_then(parse_repeat) {
                Some(mode) => {
                    player.send(Cmd::SetRepeat(mode))?;
                    println!("repeat {}", mode.label());
                }
                None if argument.is_none() => {
                    player.send(Cmd::CycleRepeat)?;
                }
                None => println!("usage: repeat <off|all|one>"),
            },
            "stop" => player.send(Cmd::Stop)?,
            "status" => print_status(&player.status()?),
            "vol" | "volume" => match argument.and_then(parse_volume) {
                Some(volume) => {
                    player.send(Cmd::Volume(volume))?;
                    println!("volume {}%", (volume * 100.0).round() as i32);
                }
                None => println!("usage: vol <0-100>"),
            },
            "seek" => match argument.and_then(parse_time) {
                Some(position) => player.send(Cmd::Seek(position))?,
                None => println!("usage: seek <mm:ss>"),
            },
            other => println!("unknown command `{other}` - try `help`"),
        }
    }

    println!("bye");
    Ok(())
}

fn play_query(player: &Player, lib: &Library, query: &str) -> Result<()> {
    // A bare number is treated as a track id from `list`/`search`.
    let tracks = if !query.is_empty() && query.chars().all(|c| c.is_ascii_digit()) {
        let id: i64 = query.parse()?;
        lib.by_id(id)?.into_iter().collect::<Vec<_>>()
    } else {
        lib.search(query, 500)?
    };

    if tracks.is_empty() {
        println!("no matches for `{query}`");
        return Ok(());
    }

    let items: Vec<QueueItem> = tracks.iter().map(QueueItem::from).collect();
    let count = player.load(items)?;
    println!("queued {count} track(s)");
    Ok(())
}

fn print_status(status: &Status) {
    let Some(item) = &status.current else {
        println!("nothing playing");
        return;
    };
    let state = if status.finished {
        "finished"
    } else if status.paused {
        "paused"
    } else {
        "playing"
    };
    println!(
        "{} / {}  vol {:>3}%  {:<8} [{} / {}]  repeat {}  {}",
        format_duration(status.elapsed),
        format_duration(item.duration),
        (status.volume * 100.0).round() as i32,
        state,
        status.index + 1,
        status.total,
        status.repeat.label(),
        item.display,
    );
    if let Some(error) = &status.error {
        println!("last problem: {error}");
    }
}

fn print_help() {
    println!(
        "\
commands:
  play <text|id>   queue everything matching, or one track by id
  pause            toggle pause/play (aliases: resume, toggle)
  next, prev       change track (aliases: n, b)
  repeat [mode]    cycle repeat, or set off / all / one
  stop             stop playback and clear the queue
  seek <mm:ss>     jump within the current track
  vol <0-100>      set volume
  status           show what is playing
  help             this list
  q                quit"
    );
}

fn split_command(line: &str) -> (String, Option<&str>) {
    let mut parts = line.splitn(2, char::is_whitespace);
    let command = parts.next().unwrap_or("").to_ascii_lowercase();
    let argument = parts.next().map(str::trim).filter(|arg| !arg.is_empty());
    (command, argument)
}

fn parse_volume(input: &str) -> Option<f32> {
    let clean = input.trim().trim_end_matches('%').trim();
    let value: f32 = clean.parse().ok()?;
    if !(0.0..=100.0).contains(&value) {
        return None;
    }
    Some(value / 100.0)
}

fn parse_repeat(input: &str) -> Option<RepeatMode> {
    match input.trim().to_ascii_lowercase().as_str() {
        "off" | "none" | "0" => Some(RepeatMode::Off),
        "all" | "queue" | "1" => Some(RepeatMode::All),
        "one" | "track" | "song" | "2" => Some(RepeatMode::One),
        _ => None,
    }
}

fn parse_time(input: &str) -> Option<Duration> {
    let mut seconds = 0u64;
    for part in input.split(':') {
        seconds = seconds.checked_mul(60)? + part.trim().parse::<u64>().ok()?;
    }
    Some(Duration::from_secs(seconds))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_times_and_volumes() {
        assert_eq!(parse_time("1:23"), Some(Duration::from_secs(83)));
        assert_eq!(parse_time("1:02:03"), Some(Duration::from_secs(3723)));
        assert_eq!(parse_time("90"), Some(Duration::from_secs(90)));
        assert_eq!(parse_time("nope"), None);
        assert_eq!(parse_volume("80%"), Some(0.8));
        assert_eq!(parse_volume("101"), None);
        assert_eq!(parse_repeat("one"), Some(RepeatMode::One));
        assert_eq!(parse_repeat("ALL"), Some(RepeatMode::All));
        assert_eq!(parse_repeat("sometimes"), None);
    }

    #[test]
    fn splits_commands() {
        assert_eq!(split_command("PLAY  blue hour"), ("play".into(), Some("blue hour")));
        assert_eq!(split_command("status"), ("status".into(), None));
    }
}
