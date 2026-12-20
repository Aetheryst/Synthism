use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use anyhow::{Context, Result};
use lofty::file::{AudioFile, TaggedFileExt};
use lofty::tag::{Accessor, ItemKey};
use walkdir::WalkDir;

use crate::db::Library;

pub const AUDIO_EXTENSIONS: &[&str] = &[
    "flac", "mp3", "ogg", "oga", "wav", "m4a", "aac", "aif", "aiff", "alac",
];

/// Metadata read from one audio file, ready to be indexed.
#[derive(Debug, Clone)]
pub struct ScannedTrack {
    pub path: PathBuf,
    pub root: PathBuf,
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
    pub mtime: i64,
}

#[derive(Debug, Default)]
pub struct ScanReport {
    pub seen: usize,
    pub added: usize,
    pub updated: usize,
    pub unchanged: usize,
    pub removed: usize,
    pub errors: usize,
    pub roots: Vec<PathBuf>,
    /// Human-readable notes for files that could not be read (capped).
    pub messages: Vec<String>,
}

impl ScanReport {
    pub fn summary(&self) -> String {
        let mut text = format!(
            "scanned {} file(s) in {} folder(s): {} added, {} updated, {} unchanged, {} removed",
            self.seen,
            self.roots.len(),
            self.added,
            self.updated,
            self.unchanged,
            self.removed
        );
        if self.errors > 0 {
            text.push_str(&format!(", {} unreadable", self.errors));
        }
        text
    }
}

/// Walks `roots`, reads tags, and upserts everything into the library.
///
/// Files whose size and mtime are unchanged are only marked as seen, so
/// rescanning a large collection stays cheap. With `prune`, tracks under a
/// scanned root that were not seen this time are deleted.
pub fn scan(lib: &Library, roots: &[PathBuf], prune: bool) -> Result<ScanReport> {
    let generation = lib.next_generation()?;
    let mut known = lib.file_state()?;
    let mut report = ScanReport::default();

    for root in roots {
        let root = normalize_root(root);
        report.roots.push(root.clone());

        let root_key = path_key(&root);
        let entries = WalkDir::new(&root).into_iter().filter_map(|entry| entry.ok());

        for entry in entries {
            if !entry.file_type().is_file() || !is_audio(entry.path()) {
                continue;
            }
            let path = entry.path();
            report.seen += 1;
            let key = path_key(path);

            match read_track(path, &root) {
                Ok(track) => {
                    let unchanged = matches!(
                        known.get(&key),
                        Some((size, mtime)) if *size == track.size as i64 && *mtime == track.mtime
                    );
                    if unchanged {
                        lib.mark_seen(&key, generation)?;
                        report.unchanged += 1;
                    } else {
                        let existed = known.contains_key(&key);
                        lib.upsert(&track, generation)?;
                        known.insert(key, (track.size as i64, track.mtime));
                        if existed {
                            report.updated += 1;
                        } else {
                            report.added += 1;
                        }
                    }
                }
                Err(err) => {
                    report.errors += 1;
                    // Keep a few notes for the caller; do not flood a GUI with
                    // hundreds of broken files.
                    if report.messages.len() < 10 {
                        report
                            .messages
                            .push(format!("{}: {err:#}", path.display()));
                    }
                }
            }
        }

        if prune {
            report.removed += lib.prune_root(&root_key, generation)?;
        }
    }

    Ok(report)
}

fn read_track(path: &Path, root: &Path) -> Result<ScannedTrack> {
    let metadata = std::fs::metadata(path).with_context(|| "could not read file metadata")?;
    let mtime = metadata
        .modified()
        .ok()
        .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
        .map(|delta| delta.as_millis() as i64)
        .unwrap_or(0);

    let tagged = lofty::read_from_path(path).with_context(|| "could not parse audio tags")?;
    let properties = tagged.properties();
    let tag = tagged.primary_tag().or_else(|| tagged.first_tag());

    let title = tag
        .and_then(|tag| tag.title())
        .map(|title| title.into_owned())
        .filter(|title| !title.trim().is_empty())
        .unwrap_or_else(|| fallback_title(path));
    let artist = non_empty(tag.and_then(|tag| tag.artist()), "Unknown Artist");
    let album = non_empty(tag.and_then(|tag| tag.album()), "Unknown Album");

    Ok(ScannedTrack {
        path: path.to_path_buf(),
        root: root.to_path_buf(),
        title,
        artist,
        album,
        album_artist: tag
            .and_then(|tag| tag.get_string(&ItemKey::AlbumArtist))
            .map(ToOwned::to_owned),
        track_no: tag.and_then(|tag| tag.track()),
        disc_no: tag.and_then(|tag| tag.disk()),
        year: tag.and_then(|tag| tag.year()).map(|year| year as i32),
        genre: tag.and_then(|tag| tag.genre()).map(|v| v.into_owned()),
        duration_ms: properties.duration().as_millis() as u64,
        sample_rate: properties.sample_rate(),
        bitrate: properties.audio_bitrate(),
        channels: properties.channels(),
        size: metadata.len(),
        mtime,
    })
}

fn non_empty(value: Option<std::borrow::Cow<'_, str>>, fallback: &str) -> String {
    match value {
        Some(value) if !value.trim().is_empty() => value.into_owned(),
        _ => fallback.to_string(),
    }
}

fn fallback_title(path: &Path) -> String {
    path.file_stem()
        .map(|stem| stem.to_string_lossy().into_owned())
        .filter(|stem| !stem.is_empty())
        .unwrap_or_else(|| "Untitled".to_string())
}

fn is_audio(path: &Path) -> bool {
    path.extension()
        .and_then(|ext| ext.to_str())
        .map(|ext| {
            let ext = ext.to_ascii_lowercase();
            AUDIO_EXTENSIONS.iter().any(|candidate| *candidate == ext)
        })
        .unwrap_or(false)
}

/// Normalizes a music-folder path the same way for scanning and removal.
pub fn normalize_root(root: &Path) -> PathBuf {
    std::path::absolute(root).unwrap_or_else(|_| root.to_path_buf())
}

fn path_key(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::Library;

    /// Writes a tiny mono 8 kHz PCM WAV; good enough for tag/property tests.
    fn write_wav(path: &Path, seconds: f32) {
        let sample_rate = 8_000u32;
        let frames = (sample_rate as f32 * seconds) as u32;
        let data_len = frames * 2;
        let mut bytes = Vec::with_capacity(44 + data_len as usize);
        bytes.extend_from_slice(b"RIFF");
        bytes.extend_from_slice(&(36 + data_len).to_le_bytes());
        bytes.extend_from_slice(b"WAVEfmt ");
        bytes.extend_from_slice(&16u32.to_le_bytes());
        bytes.extend_from_slice(&1u16.to_le_bytes());
        bytes.extend_from_slice(&1u16.to_le_bytes());
        bytes.extend_from_slice(&sample_rate.to_le_bytes());
        bytes.extend_from_slice(&(sample_rate * 2).to_le_bytes());
        bytes.extend_from_slice(&2u16.to_le_bytes());
        bytes.extend_from_slice(&16u16.to_le_bytes());
        bytes.extend_from_slice(b"data");
        bytes.extend_from_slice(&data_len.to_le_bytes());
        for frame in 0..frames {
            let phase = frame as f32 / sample_rate as f32 * 440.0 * std::f32::consts::TAU;
            let sample = (phase.sin() * 0.2 * i16::MAX as f32) as i16;
            bytes.extend_from_slice(&sample.to_le_bytes());
        }
        std::fs::write(path, bytes).unwrap();
    }

    #[test]
    fn scans_and_prunes() {
        let dir = tempfile::tempdir().unwrap();
        write_wav(&dir.path().join("tone.wav"), 0.5);

        let lib = Library::open_in_memory().unwrap();
        let report = scan(&lib, &[dir.path().to_path_buf()], true).unwrap();
        assert_eq!(report.seen, 1);
        assert_eq!(report.added, 1);
        assert_eq!(report.errors, 0);

        let tracks = lib.list(None, None, 10).unwrap();
        assert_eq!(tracks.len(), 1);
        assert_eq!(tracks[0].title, "tone");
        assert!(
            (400..=600).contains(&tracks[0].duration_ms),
            "unexpected duration {}",
            tracks[0].duration_ms
        );

        // A second scan of an unchanged folder does not rewrite the row.
        let second = scan(&lib, &[dir.path().to_path_buf()], true).unwrap();
        assert_eq!(second.unchanged, 1);
        assert_eq!(second.added, 0);

        // Deleting the file and rescanning with prune removes the entry.
        std::fs::remove_file(dir.path().join("tone.wav")).unwrap();
        let third = scan(&lib, &[dir.path().to_path_buf()], true).unwrap();
        assert_eq!(third.removed, 1);
        assert!(lib.list(None, None, 10).unwrap().is_empty());
    }

    #[test]
    fn scans_several_roots_and_removes_one_source() {
        let one = tempfile::tempdir().unwrap();
        let two = tempfile::tempdir().unwrap();
        write_wav(&one.path().join("first.wav"), 0.4);
        write_wav(&two.path().join("second.wav"), 0.4);

        let lib = Library::open_in_memory().unwrap();
        let roots = vec![one.path().to_path_buf(), two.path().to_path_buf()];
        let report = scan(&lib, &roots, true).unwrap();
        assert_eq!(report.seen, 2);
        assert_eq!(report.added, 2);
        assert_eq!(report.roots.len(), 2);
        assert_eq!(lib.list(None, None, 10).unwrap().len(), 2);

        // Unchanged rescan across both roots keeps everything.
        let again = scan(&lib, &roots, true).unwrap();
        assert_eq!(again.unchanged, 2);
        assert_eq!(again.removed, 0);

        // Removing a source drops only that root's indexed tracks.
        let removed = lib.remove_root(&path_key(&normalize_root(one.path()))).unwrap();
        assert_eq!(removed, 1);
        let remaining = lib.list(None, None, 10).unwrap();
        assert_eq!(remaining.len(), 1);
        assert_eq!(remaining[0].title, "second");
    }
}
