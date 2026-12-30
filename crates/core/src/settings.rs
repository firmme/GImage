use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::errors::SettingsError;
use crate::types::{SortDirection, SortKey, SortSpec};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Theme {
    #[default]
    Dark,
    Light,
}

impl Theme {
    pub fn label(self) -> &'static str {
        match self {
            Self::Dark => "深色",
            Self::Light => "浅色",
        }
    }
}

fn default_thumbnail_px() -> u32 {
    320
}
fn default_memory_mb() -> u32 {
    24
}
fn default_disk_mb() -> u32 {
    128
}
fn default_concurrency() -> u32 {
    2
}
fn default_max_decode() -> u64 {
    180_000_000
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum FolderSort {
    #[default]
    NameAscending,
    NameDescending,
    ModifiedDescending,
    ModifiedAscending,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum PreviewZoomMode {
    #[default]
    Fit,
    Actual,
}

impl PreviewZoomMode {
    pub fn from_index(index: i32) -> Self {
        match index {
            1 => Self::Actual,
            _ => Self::Fit,
        }
    }

    pub fn index(self) -> i32 {
        match self {
            Self::Fit => 0,
            Self::Actual => 1,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum ExternalDropAction {
    #[default]
    Ask,
    Copy,
    Move,
}

impl ExternalDropAction {
    pub fn from_index(index: i32) -> Self {
        match index {
            1 => Self::Copy,
            2 => Self::Move,
            _ => Self::Ask,
        }
    }

    pub fn index(self) -> i32 {
        match self {
            Self::Ask => 0,
            Self::Copy => 1,
            Self::Move => 2,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WatchDirectory {
    pub path: PathBuf,
    pub recursive: bool,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum BrowserLayout {
    #[default]
    Grid,
    Masonry,
    Justified,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub theme: Theme,
    /// Maximum long edge of generated thumbnails in pixels: 160 / 320 / 640.
    pub thumbnail_px: u32,
    /// Soft cap for the in-memory thumbnail LRU.
    pub memory_cache_mb: u32,
    /// Soft cap for the on-disk thumbnail cache.
    pub disk_cache_mb: u32,
    /// Number of heavy image jobs running at once.
    pub concurrency: u32,
    pub recursive_scan: bool,
    pub scan_depth: u8,
    pub include_hidden: bool,
    /// Disables non-essential animations for slow machines.
    pub low_power: bool,
    pub check_updates_on_startup: bool,
    pub clipboard_path_previews: bool,
    /// Refuse to decode images above this pixel count (decompression bombs).
    pub max_decode_pixels: u64,
    pub hide_filenames: bool,
    pub compact_layout: bool,
    pub card_size_level: u8,
    pub browser_layout: BrowserLayout,
    pub sort: SortSpec,
    pub last_folder: Option<PathBuf>,
    pub hidden_recent_folders: Vec<PathBuf>,
    pub library_roots: Vec<PathBuf>,
    pub folder_colors: BTreeMap<PathBuf, u8>,
    pub pinned_folders: BTreeSet<PathBuf>,
    pub library_root_sort: FolderSort,
    pub folder_sorts: BTreeMap<PathBuf, FolderSort>,
    pub watch_directories: Vec<WatchDirectory>,
    pub folder_cover_paths: BTreeMap<PathBuf, PathBuf>,
    pub hidden_assets: BTreeSet<PathBuf>,
    pub file_menu_positions: [u8; 3],
    pub explorer_menu_enabled: bool,
    pub external_drop_action: ExternalDropAction,
    pub preview_zoom_mode: PreviewZoomMode,
    #[serde(default)]
    pub preview_legacy_touchpad: bool,
    pub favorite_formats: Vec<String>,
    /// Preferred logical widths of the browser/preview sidebars, left then right.
    pub browser_sidebar_widths: [u16; 2],
    /// Recent, inbox, library and format sections, in sidebar order.
    pub browser_sidebar_collapsed: [bool; 4],
    /// Independent recursive media panel, enabled for existing configurations too.
    pub subassets_enabled: bool,
    pub subassets_height: u16,
    pub subassets_all_depths: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            theme: Theme::Dark,
            thumbnail_px: default_thumbnail_px(),
            memory_cache_mb: default_memory_mb(),
            disk_cache_mb: default_disk_mb(),
            concurrency: default_concurrency(),
            recursive_scan: true,
            scan_depth: 5,
            include_hidden: false,
            low_power: false,
            check_updates_on_startup: true,
            clipboard_path_previews: true,
            max_decode_pixels: default_max_decode(),
            hide_filenames: false,
            compact_layout: false,
            card_size_level: 4,
            browser_layout: BrowserLayout::Grid,
            sort: SortSpec { key: SortKey::Name, direction: SortDirection::Ascending },
            last_folder: None,
            hidden_recent_folders: Vec::new(),
            library_roots: Vec::new(),
            folder_colors: BTreeMap::new(),
            pinned_folders: BTreeSet::new(),
            library_root_sort: FolderSort::default(),
            folder_sorts: BTreeMap::new(),
            watch_directories: Vec::new(),
            folder_cover_paths: BTreeMap::new(),
            hidden_assets: BTreeSet::new(),
            file_menu_positions: [0, 0, 1],
            explorer_menu_enabled: false,
            external_drop_action: ExternalDropAction::Ask,
            preview_zoom_mode: PreviewZoomMode::Fit,
            preview_legacy_touchpad: false,
            favorite_formats: Vec::new(),
            browser_sidebar_widths: [234, 276],
            browser_sidebar_collapsed: [false; 4],
            subassets_enabled: true,
            subassets_height: 260,
            subassets_all_depths: true,
        }
    }
}

impl Settings {
    pub const THUMBNAIL_SIZES: [u32; 3] = [160, 320, 640];

    pub fn normalized(&self) -> Self {
        let mut out = self.clone();
        out.browser_sidebar_widths = [
            out.browser_sidebar_widths[0].clamp(180, 480),
            out.browser_sidebar_widths[1].clamp(205, 520),
        ];
        out.card_size_level = out.card_size_level.min(12);
        if !Self::THUMBNAIL_SIZES.contains(&out.thumbnail_px) {
            out.thumbnail_px = default_thumbnail_px();
        }
        out.memory_cache_mb = out.memory_cache_mb.clamp(16, 512);
        out.disk_cache_mb = out.disk_cache_mb.clamp(32, 10_240);
        out.concurrency = out.concurrency.clamp(1, 8);
        out.max_decode_pixels = out.max_decode_pixels.clamp(1_000_000, 2_000_000_000);
        out.scan_depth = out.scan_depth.clamp(1, 5);
        out.subassets_height = out.subassets_height.clamp(120, 1600);
        out.folder_colors.retain(|_, color| (1..=8).contains(color));
        out.file_menu_positions = out.file_menu_positions.map(|position| position.min(2));
        out
    }

    /// The original 1–5 layer display preferences still work. Default
    /// recursive browsing is unlimited; scanning already indexes all levels.
    pub fn effective_browser_depth(&self) -> u8 {
        if self.recursive_scan && self.scan_depth == 5 && self.subassets_all_depths { u8::MAX }
        else { self.effective_scan_depth() }
    }

    pub fn effective_scan_depth(&self) -> u8 {
        if self.recursive_scan { self.scan_depth.clamp(1, 5) } else { 0 }
    }

    /// Missing file yields defaults; a corrupt file yields defaults plus a
    /// warning instead of blocking startup.
    pub fn load_or_default(path: &Path) -> (Self, Option<SettingsError>) {
        match fs::read_to_string(path) {
            Ok(text) => match serde_json::from_str::<Settings>(&text) {
                Ok(settings) => (settings.normalized(), None),
                Err(err) => (Self::default(), Some(SettingsError::Invalid(err.to_string()))),
            },
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => (Self::default(), None),
            Err(err) => (Self::default(), Some(SettingsError::Read { path: path.to_path_buf(), source: err })),
        }
    }

    /// Atomic save: write a unique temp file in the same directory, sync, then rename over target.
    pub fn save(&self, path: &Path) -> Result<(), SettingsError> {
        use std::sync::atomic::{AtomicU64, Ordering};
        static SAVE_SEQ: AtomicU64 = AtomicU64::new(0);

        let parent = path
            .parent()
            .filter(|dir| !dir.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        fs::create_dir_all(parent)
            .map_err(|source| SettingsError::Write { path: path.to_path_buf(), source })?;
        let json = serde_json::to_string_pretty(&self.normalized())
            .map_err(|err| SettingsError::Invalid(err.to_string()))?;
        let file_name = path
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("settings.json");
        let seq = SAVE_SEQ.fetch_add(1, Ordering::Relaxed);
        let tmp = parent.join(format!(".{file_name}.{}.{seq}.tmp", std::process::id()));
        let write_result = (|| -> std::io::Result<()> {
            let mut file = fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&tmp)?;
            file.write_all(json.as_bytes())?;
            file.sync_all()?;
            Ok(())
        })();
        if let Err(source) = write_result {
            let _ = fs::remove_file(&tmp);
            return Err(SettingsError::Write { path: tmp, source });
        }
        if let Err(source) = fs::rename(&tmp, path) {
            let _ = fs::remove_file(&tmp);
            return Err(SettingsError::Write { path: path.to_path_buf(), source });
        }
        Ok(())
    }

    pub fn thumbnail_memory_bytes(&self) -> usize {
        self.memory_cache_mb as usize * 1024 * 1024
    }

    pub fn disk_cache_bytes(&self) -> u64 {
        self.disk_cache_mb as u64 * 1024 * 1024
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sidebar_widths_default_for_old_settings_and_round_trip() {
        let old: Settings = serde_json::from_str("{}").unwrap();
        assert_eq!(old.browser_sidebar_widths, [234, 276]);
        assert_eq!(old.browser_sidebar_collapsed, [false; 4]);
        let saved = Settings {
            browser_sidebar_widths: [0, 5000],
            browser_sidebar_collapsed: [true, false, true, true],
            ..old
        }.normalized();
        let json = serde_json::to_string(&saved).unwrap();
        let restored: Settings = serde_json::from_str(&json).unwrap();
        assert_eq!(restored.browser_sidebar_widths, [180, 520]);
        assert_eq!(restored.browser_sidebar_collapsed, [true, false, true, true]);
    }

    #[test]
    fn browser_layout_defaults_to_grid_and_round_trips() {
        let mut settings: Settings = serde_json::from_str("{}").unwrap();
        assert_eq!(settings.browser_layout, BrowserLayout::Grid);
        assert_eq!(settings.card_size_level, 4);
        assert!(!settings.hide_filenames && !settings.compact_layout);
        settings.hide_filenames = true;
        settings.compact_layout = true;
        settings.card_size_level = 12;
        for layout in [BrowserLayout::Masonry, BrowserLayout::Justified] {
            settings.browser_layout = layout;
            let json = serde_json::to_string(&settings.normalized()).unwrap();
            assert_eq!(serde_json::from_str::<Settings>(&json).unwrap(), settings);
        }
    }

    #[test]
    fn normalization_clamps_extremes() {
        let settings = Settings { thumbnail_px: 999, concurrency: 99, memory_cache_mb: 1, ..Default::default() }
            .normalized();
        assert_eq!(settings.thumbnail_px, 320);
        assert_eq!(settings.concurrency, 8);
        assert_eq!(settings.memory_cache_mb, 16);
    }

    #[test]
    fn startup_update_check_defaults_on_and_preserves_opt_out() {
        let older: Settings = serde_json::from_str("{}").unwrap();
        let opted_out: Settings = serde_json::from_str(r#"{"check_updates_on_startup":false}"#).unwrap();
        assert!(Settings::default().check_updates_on_startup);
        assert!(older.check_updates_on_startup);
        assert!(!opted_out.check_updates_on_startup);
    }

    #[test]
    fn save_then_load_round_trip() {
        let dir = std::env::temp_dir().join("gimage-settings-test");
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("settings.json");
        let child = dir.join("subfolder");
        let mut settings = Settings {
            theme: Theme::Light,
            thumbnail_px: 160,
            check_updates_on_startup: true,
            clipboard_path_previews: false,
            library_root_sort: FolderSort::ModifiedDescending,
            watch_directories: vec![WatchDirectory { path: dir.clone(), recursive: false }],
            ..Default::default()
        };
        settings.save(&path).unwrap();
        settings.folder_colors.insert(child.clone(), 5);
        settings.folder_sorts.insert(child.clone(), FolderSort::NameDescending);
        settings.pinned_folders.insert(child);
        settings.save(&path).unwrap();
        let (loaded, err) = Settings::load_or_default(&path);
        assert!(err.is_none());
        assert_eq!(loaded, settings.normalized());
        let _ = fs::remove_file(&path);
    }
}
