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
    /// Every music folder indexed into the library. A user can keep several
    /// collections (for example local rips, downloads and a NAS folder) in
    /// separate places and still browse them as one library.
    pub library_folders: Vec<PathBuf>,
    /// Single-folder setting from 0.3 and earlier. Migrated into
    /// `library_folders` by [`Settings::load`] and never written back.
    #[serde(default, skip_serializing_if = "Option::is_none")]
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
            library_folders: Vec::new(),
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
        let mut settings: Self = serde_json::from_str(&text).unwrap_or_default();
        settings.migrate();
        settings
    }

    /// Folds the pre-0.4 single `library_folder` into `library_folders`.
    fn migrate(&mut self) {
        if self.library_folders.is_empty() {
            if let Some(folder) = self.library_folder.take() {
                if !folder.as_os_str().is_empty() {
                    self.library_folders.push(folder);
                }
            }
        }
        self.library_folder = None;
    }

    /// All configured music folders, with duplicates and empties removed.
    pub fn library_roots(&self) -> Vec<PathBuf> {
        let mut roots: Vec<PathBuf> = Vec::new();
        for folder in &self.library_folders {
            if folder.as_os_str().is_empty() {
                continue;
            }
            if roots.iter().any(|root| same_folder(root, folder)) {
                continue;
            }
            roots.push(folder.clone());
        }
        roots
    }

    /// Adds a music folder. Returns `false` when it was already configured.
    pub fn add_library_folder(&mut self, folder: PathBuf) -> bool {
        if folder.as_os_str().is_empty()
            || self
                .library_folders
                .iter()
                .any(|existing| same_folder(existing, &folder))
        {
            return false;
        }
        self.library_folders.push(folder);
        true
    }

    /// Removes a music folder. Returns `false` when it was not configured.
    pub fn remove_library_folder(&mut self, folder: &Path) -> bool {
        let before = self.library_folders.len();
        self.library_folders
            .retain(|existing| !same_folder(existing, folder));
        self.library_folders.len() != before
    }

    /// `true` when at least one music folder is configured.
    pub fn has_library_folders(&self) -> bool {
        self.library_folders
            .iter()
            .any(|folder| !folder.as_os_str().is_empty())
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

/// Case-insensitive, trailing-separator-insensitive folder comparison so
/// `C:\Music`, `c:\music\` and `C:\Music\.` count as the same source.
fn same_folder(a: &Path, b: &Path) -> bool {
    fn key(path: &Path) -> String {
        let absolute = std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf());
        let mut text = absolute.to_string_lossy().replace('/', "\\");
        while text.len() > 3 && text.ends_with('\\') {
            text.pop();
        }
        if cfg!(windows) {
            text.to_lowercase()
        } else {
            text
        }
    }
    key(a) == key(b)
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

    #[test]
    fn migrates_legacy_single_folder() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        std::fs::write(
            &path,
            r#"{"display_name":"Ren","library_folder":"C:\\Music\\Library"}"#,
        )
        .unwrap();

        let loaded = Settings::load(&path);
        assert_eq!(loaded.library_folders, vec![PathBuf::from(r"C:\Music\Library")]);
        assert_eq!(loaded.library_folder, None);
        assert_eq!(loaded.display_name, "Ren");

        // Saving does not write the legacy key back.
        loaded.save(&path).unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(!text.contains("\"library_folder\":"));
        assert!(text.contains("library_folders"));
        assert_eq!(Settings::load(&path).library_folders, loaded.library_folders);
    }

    #[test]
    fn adds_and_removes_multiple_folders_without_duplicates() {
        let mut settings = Settings::default();
        assert!(settings.add_library_folder(PathBuf::from(r"C:\Music\Albums")));
        assert!(settings.add_library_folder(PathBuf::from(r"D:\Downloads\Music")));

        // Same folder with different casing/trailing separator is rejected.
        assert!(!settings.add_library_folder(PathBuf::from(r"c:\music\albums\")));
        assert_eq!(settings.library_folders.len(), 2);
        assert_eq!(
            settings.library_roots(),
            vec![
                PathBuf::from(r"C:\Music\Albums"),
                PathBuf::from(r"D:\Downloads\Music")
            ]
        );

        assert!(settings.remove_library_folder(Path::new(r"d:/downloads/music")));
        assert!(!settings.remove_library_folder(Path::new(r"D:\Downloads\Music")));
        assert_eq!(settings.library_folders.len(), 1);
        assert!(settings.has_library_folders());
    }

    #[test]
    fn multiple_folders_round_trip() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        let mut settings = Settings::default();
        settings.add_library_folder(PathBuf::from(r"C:\Music\One"));
        settings.add_library_folder(PathBuf::from(r"E:\Music\Two"));
        settings.save(&path).unwrap();

        let loaded = Settings::load(&path);
        assert_eq!(
            loaded.library_folders,
            vec![PathBuf::from(r"C:\Music\One"), PathBuf::from(r"E:\Music\Two")]
        );
        assert_eq!(loaded.library_folder, None);
    }
}
