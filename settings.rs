//! User profile and playback preferences, stored next to `theme.json`.

use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result};
use serde::{Deserialize, Serialize};

use crate::player::EqConfig;

/// Named equalizer presets. Values are dB per band.
pub const EQ_PRESETS: [(&str, [f32; 5]); 6] = [
    ("Flat", [0.0, 0.0, 0.0, 0.0, 0.0]),
    ("Bass boost", [7.0, 4.0, 1.0, 0.0, 0.5]),
    ("Vocal", [-2.0, -1.0, 2.5, 4.0, 2.0]),
    ("Rock", [5.0, 2.0, -1.0, 3.0, 4.5]),
    ("Bright", [0.0, 0.0, 1.5, 4.0, 6.0]),
    ("Night", [-3.0, -2.0, 1.0, 2.0, -3.0]),
];

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub display_name: String,
    /// Absolute path of the chosen profile picture (a PNG copied into the
    /// config folder, so the original can move freely).
    pub avatar: Option<PathBuf>,
    /// Last folder scanned, shown in Settings and used by "Rescan now".
    pub library_folder: Option<PathBuf>,
    /// `None` means the system default output device.
    pub output_device: Option<String>,
    pub eq_enabled: bool,
    pub eq_gains: [f32; 5],
    /// Show romaji/transliteration below foreign lyric lines.
    pub romaji: bool,
    /// Word-by-word glow on the active lyric line.
    pub word_glow: bool,
    /// Allow LRCLIB lookups for lyrics.
    pub lyrics_online: bool,
    /// Sync now-playing track info and album cover to Discord Rich Presence.
    pub discord_rpc: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            display_name: String::new(),
            avatar: None,
            library_folder: None,
            output_device: None,
            eq_enabled: false,
            eq_gains: [0.0; 5],
            romaji: true,
            word_glow: true,
            lyrics_online: true,
            discord_rpc: true,
        }
    }
}

impl Settings {
    pub fn load(path: &Path) -> Self {
        let Ok(text) = std::fs::read_to_string(path) else {
            return Self::default();
        };
        serde_json::from_str(&text).unwrap_or_default()
    }

    pub fn save(&self, path: &Path) -> Result<()> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)
                .with_context(|| format!("cannot create {}", parent.display()))?;
        }
        let text = serde_json::to_string_pretty(self)?;
        std::fs::write(path, text).with_context(|| format!("cannot write {}", path.display()))
    }

    pub fn eq(&self) -> EqConfig {
        EqConfig {
            enabled: self.eq_enabled,
            gains: self.eq_gains,
        }
    }

    pub fn greeting_name(&self) -> Option<&str> {
        let name = self.display_name.trim();
        if name.is_empty() {
            None
        } else {
            Some(name)
        }
    }

    /// Returns the active preset's name when the gains match one exactly.
    pub fn eq_preset(&self) -> Option<&'static str> {
        EQ_PRESETS
            .iter()
            .find(|(_, gains)| {
                gains
                    .iter()
                    .zip(self.eq_gains.iter())
                    .all(|(a, b)| (a - b).abs() < 0.05)
            })
            .map(|(name, _)| *name)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_round_trip() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        let mut settings = Settings::default();
        settings.display_name = "Ren".into();
        settings.eq_enabled = true;
        settings.eq_gains = [1.0, 2.0, 3.0, 4.0, 5.0];
        settings.save(&path).unwrap();

        let loaded = Settings::load(&path);
        assert_eq!(loaded.display_name, "Ren");
        assert!(loaded.eq_enabled);
        assert_eq!(loaded.eq_gains, [1.0, 2.0, 3.0, 4.0, 5.0]);
    }

    #[test]
    fn missing_file_and_bad_json_fall_back_to_defaults() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        assert_eq!(Settings::load(&path), Settings::default());

        std::fs::write(&path, "{ not json").unwrap();
        assert_eq!(Settings::load(&path), Settings::default());
    }

    #[test]
    fn detects_matching_preset() {
        let mut settings = Settings::default();
        assert_eq!(settings.eq_preset(), Some("Flat"));
        settings.eq_gains = EQ_PRESETS[3].1;
        assert_eq!(settings.eq_preset(), Some("Rock"));
        settings.eq_gains[2] += 0.5;
        assert_eq!(settings.eq_preset(), None);
    }
}
