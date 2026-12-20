use std::path::PathBuf;

pub fn default_db_path() -> PathBuf {
    directories::ProjectDirs::from("dev", "Synthism", "Synthism")
        .map(|dirs| dirs.data_dir().join("library.db"))
        .unwrap_or_else(|| PathBuf::from("synthism-library.db"))
}

pub fn theme_path() -> PathBuf {
    directories::ProjectDirs::from("dev", "Synthism", "Synthism")
        .map(|dirs| dirs.config_dir().join("theme.json"))
        .unwrap_or_else(|| PathBuf::from("synthism-theme.json"))
}

pub fn lyrics_cache_dir() -> PathBuf {
    directories::ProjectDirs::from("dev", "Synthism", "Synthism")
        .map(|dirs| dirs.cache_dir().join("lyrics"))
        .unwrap_or_else(|| PathBuf::from("synthism-lyrics"))
}

pub fn settings_path() -> PathBuf {
    directories::ProjectDirs::from("dev", "Synthism", "Synthism")
        .map(|dirs| dirs.config_dir().join("settings.json"))
        .unwrap_or_else(|| PathBuf::from("synthism-settings.json"))
}

/// Copied profile picture. Keeping our own copy means moving or deleting the
/// original image does not break the avatar.
pub fn avatar_path() -> PathBuf {
    directories::ProjectDirs::from("dev", "Synthism", "Synthism")
        .map(|dirs| dirs.config_dir().join("profile").join("avatar.png"))
        .unwrap_or_else(|| PathBuf::from("synthism-avatar.png"))
}

/// Copied theme background image.
pub fn bg_image_path() -> PathBuf {
    directories::ProjectDirs::from("dev", "Synthism", "Synthism")
        .map(|dirs| dirs.config_dir().join("profile").join("bg.png"))
        .unwrap_or_else(|| PathBuf::from("synthism-bg.png"))
}
