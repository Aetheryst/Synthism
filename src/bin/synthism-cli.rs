use anyhow::{bail, Context, Result};
use clap::Parser;
use synthism::cli::{Cli, Command};
use synthism::db::Library;
use synthism::player::{Cmd, Player, QueueItem, RepeatMode};
use synthism::{config, library, repl, util};

fn main() -> Result<()> {
    let cli = Cli::parse();
    let db_path = cli.db.unwrap_or_else(config::default_db_path);
    let lib = Library::open(&db_path)
        .with_context(|| format!("could not open the library at {}", db_path.display()))?;

    match cli.command {
        Command::Scan { paths, prune } => {
            let roots = if paths.is_empty() {
                vec![std::env::current_dir().context("could not determine the current folder")?]
            } else {
                paths
            };
            let report = library::scan(&lib, &roots, prune)?;
            println!("{}", report.summary());
            for message in &report.messages {
                println!("  ! {message}");
            }
            if report.seen == 0 {
                println!("no supported audio files found (flac, mp3, ogg, wav, m4a, aac, aiff, alac)");
            }
        }

        Command::List {
            artist,
            album,
            limit,
        } => {
            let tracks = lib.list(artist.as_deref(), album.as_deref(), limit)?;
            util::print_tracks(&tracks);
        }

        Command::Search { query, limit } => {
            let tracks = lib.search(&query, limit)?;
            util::print_tracks(&tracks);
        }

        Command::Stats => {
            let stats = lib.stats()?;
            println!("Tracks:    {}", stats.tracks);
            println!("Artists:   {}", stats.artists);
            println!("Albums:    {}", stats.albums);
            println!("Play time: {}", util::human_play_time(stats.total_ms));
            println!("On disk:   {}", util::human_bytes(stats.bytes));
        }

        Command::Play {
            query,
            shuffle,
            repeat,
            limit,
        } => {
            let mut tracks = match query.as_deref() {
                Some(text) if !text.is_empty() && text.chars().all(|c| c.is_ascii_digit()) => {
                    let id: i64 = text.parse().context("not a valid track id")?;
                    lib.by_id(id)?.into_iter().collect::<Vec<_>>()
                }
                Some(text) if !text.is_empty() => lib.search(text, limit)?,
                _ => lib.all(limit)?,
            };

            if tracks.is_empty() {
                match &query {
                    Some(text) if !text.is_empty() => bail!("no tracks match `{text}`"),
                    _ => bail!("the library is empty - run `synthism-cli scan <folder>` first"),
                }
            }

            if shuffle {
                util::shuffle(&mut tracks);
            }

            let items: Vec<QueueItem> = tracks.iter().map(QueueItem::from).collect();
            let player = Player::spawn()?;
            let mode = match repeat.as_str() {
                "all" => RepeatMode::All,
                "one" => RepeatMode::One,
                _ => RepeatMode::Off,
            };
            player.send(Cmd::SetRepeat(mode))?;
            let count = player.load(items)?;
            println!("queued {count} track(s), repeat {}", mode.label());
            repl::run(&player, &lib)?;
        }

        Command::Lyrics {
            query,
            plain,
            romaji,
        } => {
            let track = if !query.is_empty() && query.chars().all(|c| c.is_ascii_digit()) {
                let id: i64 = query.parse().context("not a valid track id")?;
                lib.by_id(id)?
            } else {
                lib.search(&query, 1)?.into_iter().next()
            };
            let Some(track) = track else {
                bail!("no track matches `{query}` - run `synthism-cli list` first");
            };
            println!("{} - {}", track.title, track.artist);
            match synthism::lyrics::fetch_now(
                &track.title,
                &track.artist,
                &track.album,
                std::time::Duration::from_millis(track.duration_ms),
            ) {
                synthism::lyrics::LyricsOutcome::Found(lyrics) => {
                    let show_synced = lyrics.synced && !plain;
                    let lines: Vec<String> = if show_synced {
                        lyrics.lines.iter().map(|line| line.text.clone()).collect()
                    } else {
                        lyrics.plain.clone()
                    };
                    let romanized = if romaji {
                        synthism::romanize::romanize_lines(&lines)
                    } else {
                        std::collections::HashMap::new()
                    };

                    if lyrics.instrumental {
                        println!("(instrumental)");
                    } else if show_synced {
                        println!("synced · {} lines", lyrics.lines.len());
                        for line in &lyrics.lines {
                            if line.text.is_empty() {
                                continue;
                            }
                            let minutes = line.at_ms / 60_000;
                            let seconds = (line.at_ms % 60_000) / 1000;
                            let centis = (line.at_ms % 1000) / 10;
                            println!("[{minutes:02}:{seconds:02}.{centis:02}] {}", line.text);
                            if let Some(romaji) = romanized.get(&line.text) {
                                println!("             {romaji}");
                            }
                        }
                    } else {
                        println!("plain · {} lines", lyrics.plain.len());
                        for line in &lyrics.plain {
                            println!("{line}");
                            if let Some(romaji) = romanized.get(line) {
                                println!("  {romaji}");
                            }
                        }
                    }
                    println!("\nSource: {}", lyrics.source);
                }
                synthism::lyrics::LyricsOutcome::NotFound => {
                    println!("no lyrics found");
                    std::process::exit(2);
                }
                synthism::lyrics::LyricsOutcome::Error(err) => {
                    bail!("lyrics lookup failed: {err}");
                }
            }
        }
    }

    Ok(())
}
