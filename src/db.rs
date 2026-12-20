use std::collections::HashMap;
use std::path::{Path, PathBuf};

use anyhow::Result;
use rusqlite::types::Value;
use rusqlite::{params, params_from_iter, Connection, OptionalExtension, Row};

use crate::library::ScannedTrack;

/// A track as stored in the library.
#[derive(Debug, Clone)]
pub struct Track {
    pub id: i64,
    pub path: PathBuf,
    pub title: String,
    pub artist: String,
    pub album: String,
    pub album_artist: Option<String>,
    pub track_no: Option<u32>,
    pub disc_no: Option<u32>,
    pub year: Option<i32>,
    pub genre: Option<String>,
    pub duration_ms: u64,
    pub sample_rate: Option<u32>,
    pub bitrate: Option<u32>,
    pub channels: Option<u8>,
    pub size: u64,
}

impl Track {
    fn from_row(row: &Row<'_>) -> rusqlite::Result<Self> {
        Ok(Self {
            id: row.get("id")?,
            path: PathBuf::from(row.get::<_, String>("path")?),
            title: row.get("title")?,
            artist: row.get("artist")?,
            album: row.get("album")?,
            album_artist: row.get("album_artist")?,
            track_no: row.get::<_, Option<i64>>("track_no")?.map(|v| v as u32),
            disc_no: row.get::<_, Option<i64>>("disc_no")?.map(|v| v as u32),
            year: row.get::<_, Option<i64>>("year")?.map(|v| v as i32),
            genre: row.get("genre")?,
            duration_ms: row.get::<_, i64>("duration_ms")? as u64,
            sample_rate: row.get::<_, Option<i64>>("sample_rate")?.map(|v| v as u32),
            bitrate: row.get::<_, Option<i64>>("bitrate")?.map(|v| v as u32),
            channels: row.get::<_, Option<i64>>("channels")?.map(|v| v as u8),
            size: row.get::<_, i64>("size")? as u64,
        })
    }
}

#[derive(Debug, Default, Clone)]
pub struct Stats {
    pub tracks: i64,
    pub artists: i64,
    pub albums: i64,
    pub total_ms: i64,
    pub bytes: i64,
}

/// An album as shown in the grid and on the album page.
#[derive(Debug, Clone)]
pub struct AlbumSummary {
    pub album: String,
    pub artist: String,
    pub tracks: i64,
    pub duration_ms: i64,
    pub year: Option<i32>,
    pub cover_path: Option<PathBuf>,
}

#[derive(Debug, Clone)]
pub struct ArtistSummary {
    pub name: String,
    pub tracks: i64,
}

#[derive(Debug, Clone)]
pub struct PlaylistSummary {
    pub id: i64,
    pub name: String,
    pub tracks: i64,
    pub duration_ms: i64,
    pub cover_path: Option<PathBuf>,
}

const SCHEMA: &str = "
PRAGMA journal_mode = WAL;
PRAGMA busy_timeout = 5000;

CREATE TABLE IF NOT EXISTS tracks (
    id              INTEGER PRIMARY KEY,
    path            TEXT    NOT NULL UNIQUE,
    root            TEXT    NOT NULL,
    title           TEXT    NOT NULL,
    artist          TEXT    NOT NULL,
    album           TEXT    NOT NULL,
    album_artist    TEXT,
    track_no        INTEGER,
    disc_no         INTEGER,
    year            INTEGER,
    genre           TEXT,
    duration_ms     INTEGER NOT NULL DEFAULT 0,
    sample_rate     INTEGER,
    bitrate         INTEGER,
    channels        INTEGER,
    size            INTEGER NOT NULL DEFAULT 0,
    mtime           INTEGER NOT NULL DEFAULT 0,
    seen_generation INTEGER NOT NULL DEFAULT 0,
    added_at        INTEGER NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_tracks_artist ON tracks(artist COLLATE NOCASE);
CREATE INDEX IF NOT EXISTS idx_tracks_album  ON tracks(album COLLATE NOCASE);
CREATE INDEX IF NOT EXISTS idx_tracks_root    ON tracks(root);

CREATE TABLE IF NOT EXISTS meta (
    key   TEXT PRIMARY KEY,
    value TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS playlists (
    id         INTEGER PRIMARY KEY,
    name       TEXT    NOT NULL,
    created_at INTEGER NOT NULL
);

CREATE TABLE IF NOT EXISTS playlist_tracks (
    playlist_id INTEGER NOT NULL,
    track_id    INTEGER NOT NULL,
    position    INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY (playlist_id, track_id)
);
";

pub struct Library {
    conn: Connection,
}

impl Library {
    pub fn open(path: &Path) -> Result<Self> {
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent)?;
            }
        }
        let library = Self { conn: Connection::open(path)? };
        library.init()?;
        Ok(library)
    }

    #[cfg(test)]
    pub fn open_in_memory() -> Result<Self> {
        let library = Self { conn: Connection::open_in_memory()? };
        library.init()?;
        Ok(library)
    }

    fn init(&self) -> Result<()> {
        self.conn.execute_batch(SCHEMA)?;
        let version: Option<String> = self
            .conn
            .query_row("SELECT value FROM meta WHERE key = 'schema_version'", [], |row| row.get(0))
            .optional()?;
        if version.is_none() {
            self.conn
                .execute("INSERT INTO meta (key, value) VALUES ('schema_version', '1')", [])?;
        }
        Ok(())
    }

    /// Files already known to the library, with size and mtime in milliseconds.
    pub fn file_state(&self) -> Result<HashMap<String, (i64, i64)>> {
        let mut stmt = self.conn.prepare("SELECT path, size, mtime FROM tracks")?;
        let rows = stmt.query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                (row.get::<_, i64>(1)?, row.get::<_, i64>(2)?),
            ))
        })?;
        let mut state = HashMap::new();
        for row in rows {
            let (path, meta) = row?;
            state.insert(path, meta);
        }
        Ok(state)
    }

    /// A generation number that is newer than every track currently stored.
    pub fn next_generation(&self) -> Result<i64> {
        let max: i64 = self.conn.query_row(
            "SELECT COALESCE(MAX(seen_generation), 0) FROM tracks",
            [],
            |row| row.get(0),
        )?;
        Ok(max + 1)
    }

    pub fn upsert(&self, track: &ScannedTrack, generation: i64) -> Result<()> {
        let added_at = unix_seconds();
        self.conn.execute(
            "INSERT INTO tracks (
                 path, root, title, artist, album, album_artist,
                 track_no, disc_no, year, genre, duration_ms, sample_rate,
                 bitrate, channels, size, mtime, seen_generation, added_at
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18)
             ON CONFLICT(path) DO UPDATE SET
                 root            = excluded.root,
                 title           = excluded.title,
                 artist          = excluded.artist,
                 album           = excluded.album,
                 album_artist    = excluded.album_artist,
                 track_no        = excluded.track_no,
                 disc_no         = excluded.disc_no,
                 year            = excluded.year,
                 genre           = excluded.genre,
                 duration_ms     = excluded.duration_ms,
                 sample_rate     = excluded.sample_rate,
                 bitrate         = excluded.bitrate,
                 channels        = excluded.channels,
                 size            = excluded.size,
                 mtime           = excluded.mtime,
                 seen_generation = excluded.seen_generation",
            params![
                track.path.to_string_lossy(),
                track.root.to_string_lossy(),
                track.title,
                track.artist,
                track.album,
                track.album_artist,
                track.track_no,
                track.disc_no,
                track.year,
                track.genre,
                track.duration_ms as i64,
                track.sample_rate,
                track.bitrate,
                track.channels,
                track.size as i64,
                track.mtime,
                generation,
                added_at,
            ],
        )?;
        Ok(())
    }

    /// Marks a known, unchanged file as seen in this scan generation.
    pub fn mark_seen(&self, path: &str, generation: i64) -> Result<()> {
        self.conn.execute(
            "UPDATE tracks SET seen_generation = ?1 WHERE path = ?2",
            params![generation, path],
        )?;
        Ok(())
    }

    /// Deletes tracks under `root` that were not seen by this scan.
    pub fn prune_root(&self, root: &str, generation: i64) -> Result<usize> {
        self.conn.execute(
            "DELETE FROM playlist_tracks WHERE track_id IN
                (SELECT id FROM tracks WHERE root = ?1 AND seen_generation <> ?2)",
            params![root, generation],
        )?;
        let removed = self.conn.execute(
            "DELETE FROM tracks WHERE root = ?1 AND seen_generation <> ?2",
            params![root, generation],
        )?;
        Ok(removed)
    }

    /// Deletes every indexed track that came from `root` (used when a music
    /// folder is removed from the sources; the files on disk are untouched).
    pub fn remove_root(&self, root: &str) -> Result<usize> {
        self.conn.execute(
            "DELETE FROM playlist_tracks WHERE track_id IN
                (SELECT id FROM tracks WHERE root = ?1)",
            [root],
        )?;
        let removed = self
            .conn
            .execute("DELETE FROM tracks WHERE root = ?1", [root])?;
        Ok(removed)
    }

    pub fn list(
        &self,
        artist: Option<&str>,
        album: Option<&str>,
        limit: usize,
    ) -> Result<Vec<Track>> {
        let mut sql = String::from("SELECT * FROM tracks WHERE 1 = 1");
        let mut args: Vec<Value> = Vec::new();
        if let Some(artist) = artist {
            sql.push_str(" AND artist = ?");
            args.push(Value::Text(artist.to_string()));
        }
        if let Some(album) = album {
            sql.push_str(" AND album = ?");
            args.push(Value::Text(album.to_string()));
        }
        sql.push_str(
            " ORDER BY artist COLLATE NOCASE, album COLLATE NOCASE, disc_no, track_no, title COLLATE NOCASE",
        );
        sql.push_str(" LIMIT ?");
        args.push(Value::Integer(limit as i64));
        self.query(&sql, args)
    }

    pub fn all(&self, limit: usize) -> Result<Vec<Track>> {
        self.list(None, None, limit)
    }

    pub fn search(&self, query: &str, limit: usize) -> Result<Vec<Track>> {
        let escaped = escape_like(query);
        let contains = format!("%{escaped}%");
        let prefix = format!("{escaped}%");
        let sql = "SELECT * FROM tracks
                   WHERE title LIKE ?1 ESCAPE '\\'
                      OR artist LIKE ?1 ESCAPE '\\'
                      OR album LIKE ?1 ESCAPE '\\'
                      OR album_artist LIKE ?1 ESCAPE '\\'
                   ORDER BY CASE WHEN title LIKE ?2 ESCAPE '\\' THEN 0 ELSE 1 END,
                            artist COLLATE NOCASE, album COLLATE NOCASE,
                            disc_no, track_no, title COLLATE NOCASE
                   LIMIT ?3";
        let mut stmt = self.conn.prepare(sql)?;
        let rows = stmt.query_map(
            params![contains, prefix, limit as i64],
            Track::from_row,
        )?;
        let mut tracks = Vec::new();
        for row in rows {
            tracks.push(row?);
        }
        Ok(tracks)
    }

    pub fn by_id(&self, id: i64) -> Result<Option<Track>> {
        Ok(self
            .conn
            .query_row("SELECT * FROM tracks WHERE id = ?1", params![id], Track::from_row)
            .optional()?)
    }

    pub fn stats(&self) -> Result<Stats> {
        let stats = self.conn.query_row(
            "SELECT COUNT(*),
                    COUNT(DISTINCT artist),
                    COUNT(DISTINCT COALESCE(album_artist, artist) || char(31) || album),
                    COALESCE(SUM(duration_ms), 0),
                    COALESCE(SUM(size), 0)
             FROM tracks",
            [],
            |row| {
                Ok(Stats {
                    tracks: row.get(0)?,
                    artists: row.get(1)?,
                    albums: row.get(2)?,
                    total_ms: row.get(3)?,
                    bytes: row.get(4)?,
                })
            },
        )?;
        Ok(stats)
    }

    pub fn albums(&self) -> Result<Vec<AlbumSummary>> {
        let mut stmt = self.conn.prepare(
            "SELECT album,
                    COALESCE(album_artist, artist) AS performer,
                    COUNT(*) AS track_count,
                    COALESCE(SUM(duration_ms), 0) AS total_ms,
                    MIN(year) AS release_year,
                    MIN(path) AS cover_path
             FROM tracks
             GROUP BY album, performer
             ORDER BY performer COLLATE NOCASE, album COLLATE NOCASE",
        )?;
        let rows = stmt.query_map([], album_from_row)?;
        let mut albums = Vec::new();
        for row in rows {
            albums.push(row?);
        }
        Ok(albums)
    }

    pub fn recent_albums(&self, limit: usize) -> Result<Vec<AlbumSummary>> {
        let mut stmt = self.conn.prepare(
            "SELECT album,
                    COALESCE(album_artist, artist) AS performer,
                    COUNT(*) AS track_count,
                    COALESCE(SUM(duration_ms), 0) AS total_ms,
                    MIN(year) AS release_year,
                    MIN(path) AS cover_path
             FROM tracks
             GROUP BY album, performer
             ORDER BY MAX(added_at) DESC, album COLLATE NOCASE
             LIMIT ?1",
        )?;
        let rows = stmt.query_map(params![limit as i64], album_from_row)?;
        let mut albums = Vec::new();
        for row in rows {
            albums.push(row?);
        }
        Ok(albums)
    }

    pub fn album_tracks(&self, album: &str, artist: &str, limit: usize) -> Result<Vec<Track>> {
        let mut stmt = self.conn.prepare(
            "SELECT * FROM tracks
             WHERE album = ?1 AND COALESCE(album_artist, artist) = ?2
             ORDER BY disc_no, track_no, title COLLATE NOCASE
             LIMIT ?3",
        )?;
        let rows = stmt.query_map(
            params![album, artist, limit as i64],
            Track::from_row,
        )?;
        let mut tracks = Vec::new();
        for row in rows {
            tracks.push(row?);
        }
        Ok(tracks)
    }

    pub fn artists(&self) -> Result<Vec<ArtistSummary>> {
        let mut stmt = self.conn.prepare(
            "SELECT COALESCE(album_artist, artist) AS name, COUNT(*) AS track_count
             FROM tracks
             GROUP BY name
             ORDER BY name COLLATE NOCASE",
        )?;
        let rows = stmt.query_map([], |row| {
            Ok(ArtistSummary {
                name: row.get(0)?,
                tracks: row.get(1)?,
            })
        })?;
        let mut artists = Vec::new();
        for row in rows {
            artists.push(row?);
        }
        Ok(artists)
    }

    pub fn create_playlist(&self, name: &str) -> Result<i64> {
        let trimmed = name.trim();
        let final_name = if trimmed.is_empty() {
            "New Playlist"
        } else {
            trimmed
        };
        self.conn.execute(
            "INSERT INTO playlists (name, created_at) VALUES (?1, ?2)",
            params![final_name, unix_seconds()],
        )?;
        Ok(self.conn.last_insert_rowid())
    }

    pub fn delete_playlist(&self, playlist_id: i64) -> Result<()> {
        self.conn.execute(
            "DELETE FROM playlist_tracks WHERE playlist_id = ?1",
            [playlist_id],
        )?;
        self.conn
            .execute("DELETE FROM playlists WHERE id = ?1", [playlist_id])?;
        Ok(())
    }

    pub fn playlists(&self) -> Result<Vec<PlaylistSummary>> {
        let mut stmt = self.conn.prepare(
            "SELECT p.id, p.name, COUNT(t.id), COALESCE(SUM(t.duration_ms), 0), MIN(t.path)
             FROM playlists p
             LEFT JOIN playlist_tracks pt ON pt.playlist_id = p.id
             LEFT JOIN tracks t ON t.id = pt.track_id
             GROUP BY p.id
             ORDER BY p.created_at DESC, p.id DESC",
        )?;
        let rows = stmt.query_map([], |row| {
            Ok(PlaylistSummary {
                id: row.get(0)?,
                name: row.get(1)?,
                tracks: row.get(2)?,
                duration_ms: row.get(3)?,
                cover_path: row.get::<_, Option<String>>(4)?.map(PathBuf::from),
            })
        })?;
        let mut list = Vec::new();
        for row in rows {
            list.push(row?);
        }
        Ok(list)
    }

    pub fn playlist_tracks(&self, playlist_id: i64) -> Result<Vec<Track>> {
        self.query(
            "SELECT t.* FROM tracks t
             INNER JOIN playlist_tracks pt ON pt.track_id = t.id
             WHERE pt.playlist_id = ?1
             ORDER BY pt.position ASC, t.id ASC",
            vec![Value::Integer(playlist_id)],
        )
    }

    pub fn add_track_to_playlist(&self, playlist_id: i64, track_id: i64) -> Result<()> {
        let next_pos: i64 = self
            .conn
            .query_row(
                "SELECT COALESCE(MAX(position), -1) + 1 FROM playlist_tracks WHERE playlist_id = ?1",
                [playlist_id],
                |r| r.get(0),
            )
            .unwrap_or(0);
        self.conn.execute(
            "INSERT OR IGNORE INTO playlist_tracks (playlist_id, track_id, position) VALUES (?1, ?2, ?3)",
            params![playlist_id, track_id, next_pos],
        )?;
        Ok(())
    }

    /// Replaces a playlist's contents with `track_ids`, preserving order and
    /// dropping duplicate ids. Used by ordered imports (for example Spotify).
    pub fn set_playlist_tracks(&self, playlist_id: i64, track_ids: &[i64]) -> Result<()> {
        let tx = self.conn.unchecked_transaction()?;
        tx.execute(
            "DELETE FROM playlist_tracks WHERE playlist_id = ?1",
            [playlist_id],
        )?;
        let mut seen = std::collections::HashSet::new();
        let mut position = 0i64;
        for track_id in track_ids {
            if !seen.insert(*track_id) {
                continue;
            }
            tx.execute(
                "INSERT OR IGNORE INTO playlist_tracks (playlist_id, track_id, position)
                 VALUES (?1, ?2, ?3)",
                params![playlist_id, track_id, position],
            )?;
            position += 1;
        }
        tx.commit()?;
        Ok(())
    }

    pub fn remove_track_from_playlist(&self, playlist_id: i64, track_id: i64) -> Result<()> {
        self.conn.execute(
            "DELETE FROM playlist_tracks WHERE playlist_id = ?1 AND track_id = ?2",
            params![playlist_id, track_id],
        )?;
        Ok(())
    }

    fn query(&self, sql: &str, args: Vec<Value>) -> Result<Vec<Track>> {
        let mut stmt = self.conn.prepare(sql)?;
        let rows = stmt.query_map(params_from_iter(args.iter()), Track::from_row)?;
        let mut tracks = Vec::new();
        for row in rows {
            tracks.push(row?);
        }
        Ok(tracks)
    }
}

fn album_from_row(row: &Row<'_>) -> rusqlite::Result<AlbumSummary> {
    Ok(AlbumSummary {
        album: row.get(0)?,
        artist: row.get(1)?,
        tracks: row.get(2)?,
        duration_ms: row.get(3)?,
        year: row.get::<_, Option<i64>>(4)?.map(|year| year as i32),
        cover_path: row.get::<_, Option<String>>(5)?.map(PathBuf::from),
    })
}

fn escape_like(input: &str) -> String {
    input
        .replace('\\', "\\\\")
        .replace('%', "\\%")
        .replace('_', "\\_")
}

fn unix_seconds() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn scanned(path: &str, title: &str, artist: &str, album: &str) -> ScannedTrack {
        ScannedTrack {
            path: PathBuf::from(path),
            root: PathBuf::from("C:\\music"),
            title: title.into(),
            artist: artist.into(),
            album: album.into(),
            album_artist: None,
            track_no: Some(1),
            disc_no: Some(1),
            year: Some(2024),
            genre: None,
            duration_ms: 180_000,
            sample_rate: Some(44_100),
            bitrate: Some(1_411),
            channels: Some(2),
            size: 1024,
            mtime: 1,
        }
    }

    #[test]
    fn insert_find_and_prune() {
        let lib = Library::open_in_memory().unwrap();
        let gen1 = lib.next_generation().unwrap();
        lib.upsert(&scanned("C:\\music\\a.flac", "Blue Hour", "Kite", "Dusk"), gen1)
            .unwrap();
        lib.upsert(&scanned("C:\\music\\b.flac", "Red Shift", "Kite", "Dawn"), gen1)
            .unwrap();

        assert_eq!(lib.search("blue", 10).unwrap().len(), 1);
        assert_eq!(lib.search("kite", 10).unwrap().len(), 2);
        assert_eq!(lib.by_id(1).unwrap().unwrap().title, "Blue Hour");

        let gen2 = lib.next_generation().unwrap();
        assert_eq!(gen2, gen1 + 1);
        lib.mark_seen("C:\\music\\a.flac", gen2).unwrap();
        assert_eq!(lib.prune_root("C:\\music", gen2).unwrap(), 1);
        assert_eq!(lib.list(None, None, 10).unwrap().len(), 1);
    }

    #[test]
    fn wildcards_are_escaped() {
        assert_eq!(escape_like("100%_real"), "100\\%\\_real");
    }
}
