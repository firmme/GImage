use std::path::{Path, PathBuf};

pub const APP_NAME: &str = "GImage";

fn env_path(name: &str) -> Option<PathBuf> {
    std::env::var_os(name)
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
}

/// Roaming profile data: settings, database index.
pub fn app_data_dir() -> PathBuf {
    #[cfg(target_os = "windows")]
    {
        if let Some(appdata) = env_path("APPDATA") {
            return appdata.join(APP_NAME);
        }
    }
    #[cfg(target_os = "macos")]
    {
        if let Some(home) = env_path("HOME") {
            return home.join("Library").join("Application Support").join(APP_NAME);
        }
    }
    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    {
        if let Some(xdg) = env_path("XDG_DATA_HOME") {
            return xdg.join(APP_NAME);
        }
        if let Some(home) = env_path("HOME") {
            return home.join(".local").join("share").join(APP_NAME);
        }
    }
    PathBuf::from(".").join(APP_NAME)
}

/// Local cache data (thumbnails, logs).
pub fn local_data_dir() -> PathBuf {
    #[cfg(target_os = "windows")]
    {
        if let Some(local) = env_path("LOCALAPPDATA") {
            return local.join(APP_NAME);
        }
    }
    #[cfg(target_os = "macos")]
    {
        if let Some(home) = env_path("HOME") {
            return home.join("Library").join("Caches").join(APP_NAME);
        }
    }
    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    {
        if let Some(xdg) = env_path("XDG_CACHE_HOME") {
            return xdg.join(APP_NAME);
        }
        if let Some(home) = env_path("HOME") {
            return home.join(".cache").join(APP_NAME);
        }
    }
    app_data_dir().join("cache")
}

pub fn settings_path() -> PathBuf {
    app_data_dir().join("settings.json")
}

pub fn catalog_db_path() -> PathBuf {
    app_data_dir().join("catalog.sqlite3")
}

pub fn thumbnail_cache_dir() -> PathBuf {
    local_data_dir().join("thumbs")
}

pub fn log_dir() -> PathBuf {
    local_data_dir().join("logs")
}

pub fn ensure_dir(path: &Path) -> std::io::Result<()> {
    if path.as_os_str().is_empty() {
        return Ok(());
    }
    std::fs::create_dir_all(path)
}

/// Volume/system bookkeeping directories that never contain user media.
const SYSTEM_JUNK_DIRS: &[&str] = &[
    "$RECYCLE.BIN",
    "System Volume Information",
    "$WinREAgent",
    "$SysReset",
    "Config.Msi",
];

/// Returns `true` if a directory name is an OS/volume bookkeeping directory that
/// should be excluded from scans, watchers, and folder listings.
pub fn is_system_junk_dir(name: &str) -> bool {
    SYSTEM_JUNK_DIRS
        .iter()
        .any(|junk| name.eq_ignore_ascii_case(junk))
}

/// Returns `true` if a file or directory is hidden: either its name starts
/// with `.` or its OS metadata carries the hidden attribute
/// (`FILE_ATTRIBUTE_HIDDEN` on Windows, `UF_HIDDEN` on macOS).
pub fn is_hidden_entry(name: &str, metadata: Option<&std::fs::Metadata>) -> bool {
    if name.starts_with('.') {
        return true;
    }
    let Some(metadata) = metadata else {
        return false;
    };
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_HIDDEN: u32 = 0x2;
        if metadata.file_attributes() & FILE_ATTRIBUTE_HIDDEN != 0 {
            return true;
        }
    }
    #[cfg(target_os = "macos")]
    {
        use std::os::macos::fs::MetadataExt;
        const UF_HIDDEN: u32 = 0x8000;
        if metadata.st_flags() & UF_HIDDEN != 0 {
            return true;
        }
    }
    let _ = metadata;
    false
}

/// Human-readable size, e.g. "1.4 MB". Used by the UI for file sizes.
pub fn format_bytes(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit < UNITS.len() - 1 {
        value /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{bytes} B")
    } else if value >= 100.0 {
        format!("{value:.0} {}", UNITS[unit])
    } else {
        format!("{value:.1} {}", UNITS[unit])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn byte_formatting() {
        assert_eq!(format_bytes(512), "512 B");
        assert_eq!(format_bytes(1536), "1.5 KB");
        assert_eq!(format_bytes(5 * 1024 * 1024), "5.0 MB");
    }
}