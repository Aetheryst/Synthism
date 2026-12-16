use std::path::PathBuf;

use clap::{Parser, Subcommand};

#[derive(Debug, Parser)]
#[command(
    name = "synthism-cli",
    version,
    about = "Local-first music player for your own files"
)]
pub struct Cli {
    /// Library database location (defaults to the user data directory)
    #[arg(long, global = true, env = "SYNTHISM_DB", value_name = "PATH")]
    pub db: Option<PathBuf>,

    #[command(subcommand)]
    pub command: Command,
}

#[derive(Debug, Subcommand)]
pub enum Command {
    /// Index audio files into the library
    Scan {
        /// Folders to scan (defaults to the current directory)
        paths: Vec<PathBuf>,

        /// Remove entries for files that no longer exist
        #[arg(long)]
        prune: bool,
    },

    /// List tracks in the library
    List {
        /// Only tracks by this exact artist
        #[arg(long)]
        artist: Option<String>,

        /// Only tracks from this exact album
        #[arg(long)]
        album: Option<String>,

        #[arg(long, default_value_t = 50, value_name = "N")]
        limit: usize,
    },

    /// Search titles, artists and albums
    Search {
        query: String,

        #[arg(long, default_value_t = 50, value_name = "N")]
        limit: usize,
    },

    /// Play matching tracks, or the whole library, then open the console
    Play {
        /// Search text, or a track id printed by `list`/`search`
        query: Option<String>,

        /// Shuffle the queue
        #[arg(long)]
        shuffle: bool,

        /// Repeat mode for the queue
        #[arg(long, default_value = "off", value_parser = ["off", "all", "one"])]
        repeat: String,

        /// Maximum number of tracks to queue
        #[arg(long, default_value_t = 500, value_name = "N")]
        limit: usize,
    },

    /// Look up synced or plain lyrics for a track from LRCLIB
    Lyrics {
        /// Search text, or a track id printed by `list`/`search`
        query: String,

        /// Print the untimed plain lyrics when both versions exist
        #[arg(long)]
        plain: bool,

        /// Print romaji/transliteration under foreign (Japanese, Korean, etc.) lines
        #[arg(long)]
        romaji: bool,
    },

    /// Show library statistics
    Stats,
}
