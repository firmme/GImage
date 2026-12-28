use std::path::{Path, PathBuf};

use gimage_core::{ImageMeta, RgbaImage, SortDirection, SortKey, SortSpec};

/// Convert straight-alpha RGBA into a Slint image.
pub fn to_slint_image(image: &RgbaImage) -> slint::Image {
    if image.is_empty() {
        return slint::Image::default();
    }
    slint::Image::from_rgba8(pixel_buffer(image))
}

pub fn pixel_buffer(image: &RgbaImage) -> slint::SharedPixelBuffer<slint::Rgba8Pixel> {
    slint::SharedPixelBuffer::clone_from_slice(
        &image.pixels,
        image.width,
        image.height,
    )
}

/// Format a UNIX-nanosecond timestamp in local time.
pub fn format_time_ns(ns: i64) -> String {
    let secs = ns.div_euclid(1_000_000_000);
    let Ok(dt) = time::OffsetDateTime::from_unix_timestamp(secs) else {
        return "—".to_string();
    };
    format_file_date(dt)
}

static LOCAL_OFFSET: std::sync::OnceLock<Option<time::UtcOffset>> = std::sync::OnceLock::new();

/// Capture the local UTC offset while the process is still single-threaded so
/// macOS/Linux timestamp formatting does not degrade to UTC later.
pub fn init_local_offset() {
    let _ = LOCAL_OFFSET.get_or_init(|| time::UtcOffset::current_local_offset().ok());
}

fn format_file_date(dt: time::OffsetDateTime) -> String {
    let offset = time::UtcOffset::local_offset_at(dt)
        .ok()
        .or_else(|| LOCAL_OFFSET.get().copied().flatten());
    let local = offset.map(|offset| dt.to_offset(offset)).unwrap_or(dt);
    format!(
        "{:04}-{:02}-{:02} {:02}:{:02}",
        local.year(),
        local.month() as u8,
        local.day(),
        local.hour(),
        local.minute()
    )
}

pub fn file_name_of(path: &Path) -> String {
    path.file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.to_string_lossy().into_owned())
}

pub fn dir_display(meta: &ImageMeta) -> String {
    display_path(&meta.dir)
}

pub fn oriented_dimensions(meta: &ImageMeta) -> (u32, u32) {
    let (w, h) = (meta.width.unwrap_or(0), meta.height.unwrap_or(0));
    if (5..=8).contains(&meta.orientation) { (h, w) } else { (w, h) }
}

pub type FileVersion = (u64, std::time::SystemTime);

pub fn file_version(path: &Path) -> std::io::Result<FileVersion> {
    let meta = std::fs::metadata(path)?;
    Ok((meta.len(), meta.modified()?))
}

#[derive(Debug)]
pub struct AssetDetails {
    pub video_dimensions: Option<(u32, u32)>,
    pub description: Vec<crate::ImageDescription>,
    pub created: String,
    pub accessed: String,
    pub encoding: String,
    pub dpi: String,
    pub depth: String,
    pub exif: String,
}

pub fn asset_details(path: &Path, video: bool) -> AssetDetails {
    let metadata = std::fs::metadata(path).ok();
    let date = |time: Option<std::time::SystemTime>| {
        time.map(|time| format_file_date(time.into())).unwrap_or_else(|| "—".into())
    };
    let image = if video { Default::default() } else { gimage_engine::image_properties(path) };
    let exif = (!video).then(|| gimage_engine::read_exif(path)).flatten();
    let video_details = video.then(|| crate::video::metadata(path)).flatten();
    let encoding = if video {
        video_details.as_ref().map(|details| details.encoding.clone())
    } else {
        gimage_engine::image_encoding(path)
    }.filter(|encoding| !encoding.is_empty()).unwrap_or_else(|| "—".into());
    let dpi = exif.as_ref().and_then(|details| details.dpi).or(image.dpi);
    let axis = |dpi: f64| format!("{dpi:.2}").trim_end_matches('0').trim_end_matches('.').to_owned();
    let dpi = dpi.map(|(x, y)| {
        let (x, y) = (axis(x), axis(y));
        if x == y { x } else { format!("{x} × {y}") }
    }).unwrap_or_else(|| "—".into());
    AssetDetails {
        video_dimensions: video_details.as_ref().and_then(|details| details.dimensions)
            .filter(|&(width, height)| width > 0 && height > 0),
        description: if video { Vec::new() } else { crate::native::image_description(path) },
        created: date(metadata.as_ref().and_then(|meta| meta.created().ok())),
        accessed: date(metadata.as_ref().and_then(|meta| meta.accessed().ok())),
        encoding,
        dpi,
        depth: image.bits_per_pixel.map(|bits| format!("{bits} 位/像素")).unwrap_or_else(|| "—".into()),
        exif: if video {
            video_details.map(|details| details.summary).unwrap_or_else(|| "未找到可读取的视频元数据".into())
        } else {
            exif.map(|details| details.summary).filter(|text| !text.is_empty()).unwrap_or_else(|| "未找到 EXIF 信息".into())
        },
    }
}

pub fn display_path(path: &Path) -> String {
    let text = path.to_string_lossy();
    if let Some(share) = text.get(8..).filter(|_| text[..8].eq_ignore_ascii_case(r"\\?\UNC\")) {
        format!(r"\\{share}").trim_end_matches('\\').to_owned()
    } else if let Some(drive) = text.strip_prefix(r"\\?\").filter(|path| path.as_bytes().get(1) == Some(&b':')) {
        drive.to_owned()
    } else {
        text.into_owned()
    }
}

/// Clipboard text for multiple files: one complete, display-normalized path per line.
pub fn copied_paths_text(paths: &[PathBuf]) -> String {
    let mut lines: Vec<_> = paths.iter().map(|path| display_path(path)).collect();
    lines.sort_unstable();
    lines.dedup();
    lines.join("\n")
}

#[cfg(windows)]
pub fn smb_path(address: &str) -> Option<PathBuf> {
    let address = address.trim();
    let windows_path = address.replace('/', "\\");
    let unc = if address.get(..6).is_some_and(|prefix| prefix.eq_ignore_ascii_case("smb://")) {
        format!(r"\\{}", &windows_path[6..])
    } else if windows_path.starts_with(r"\\") {
        display_path(Path::new(&windows_path))
    } else {
        return None;
    };
    let parts: Vec<_> = unc.split('\\').filter(|part| !part.is_empty()).collect();
    if parts.len() < 2 || parts.iter().any(|part| {
        matches!(*part, "." | "..") || part.contains(['?', '*', ':', '@', '"', '<', '>', '|'])
    }) {
        return None;
    }
    Some(PathBuf::from(format!(r"\\{}", parts.join("\\"))))
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum StorageKind {
    Local,
    Network,
    Removable,
    External,
    Unknown,
}

pub fn library_icon(path: &Path) -> &'static str {
    match storage_kind(path) {
        StorageKind::Local | StorageKind::Unknown => "library",
        StorageKind::Network => "network-drive",
        StorageKind::Removable => "usb-drive",
        StorageKind::External => "external-drive",
    }
}

pub fn storage_kind(path: &Path) -> StorageKind {
    use StorageKind::*;
    #[cfg(windows)]
    {
        use std::os::windows::{fs::OpenOptionsExt, io::AsRawHandle};
        use std::path::{Component, Prefix};
        use windows_sys::Win32::{
            Storage::FileSystem::{BusTypeUsb, GetDriveTypeW},
            System::{
                IO::DeviceIoControl,
                Ioctl::{IOCTL_STORAGE_QUERY_PROPERTY, PropertyStandardQuery,
                    STORAGE_DEVICE_DESCRIPTOR, STORAGE_PROPERTY_QUERY, StorageDeviceProperty},
            },
        };
        let Some(Component::Prefix(prefix)) = path.components().next() else { return Unknown; };
        let letter = match prefix.kind() {
            Prefix::UNC(..) | Prefix::VerbatimUNC(..) => return Network,
            Prefix::Disk(letter) | Prefix::VerbatimDisk(letter) => letter,
            _ => return Unknown,
        };
        let drive = char::from(letter);
        let root = crate::transfer::wide_path(Path::new(&format!("{drive}:\\")));
        match unsafe { GetDriveTypeW(root.as_ptr()) } {
            4 => return Network,
            2 => return Removable,
            3 => {}
            _ => return Unknown,
        }
        let volume = format!(r"\\.\{drive}:");
        let Ok(handle) = std::fs::OpenOptions::new()
            .access_mode(0)
            .open(volume)
        else { return Local; };
        let query = STORAGE_PROPERTY_QUERY {
            PropertyId: StorageDeviceProperty, QueryType: PropertyStandardQuery, AdditionalParameters: [0],
        };
        let mut descriptor = [0u8; 1024];
        let mut bytes = 0;
        let result = unsafe {
            DeviceIoControl(handle.as_raw_handle(), IOCTL_STORAGE_QUERY_PROPERTY, (&raw const query).cast(),
                std::mem::size_of_val(&query) as u32, descriptor.as_mut_ptr().cast(),
                std::mem::size_of_val(&descriptor) as u32, &mut bytes, std::ptr::null_mut())
        };
        let min_len = std::mem::offset_of!(STORAGE_DEVICE_DESCRIPTOR, RawPropertiesLength);
        if result != 0 && bytes as usize >= min_len {
            let bus_off = std::mem::offset_of!(STORAGE_DEVICE_DESCRIPTOR, BusType);
            let rem_off = std::mem::offset_of!(STORAGE_DEVICE_DESCRIPTOR, RemovableMedia);
            let bus_type = i32::from_ne_bytes([
                descriptor[bus_off],
                descriptor[bus_off + 1],
                descriptor[bus_off + 2],
                descriptor[bus_off + 3],
            ]);
            let removable = descriptor[rem_off] != 0;
            if bus_type == BusTypeUsb {
                return if removable { Removable } else { External };
            }
        }
        Local
    }
    #[cfg(target_os = "macos")]
    match crate::macos::library_volume(path) {
        1 => return Network,
        2 => return Removable,
        3 => return External,
        0 => return Local,
        _ => return Unknown,
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    { let _ = path; Unknown }
}

pub fn is_remote_directory(path: &Path) -> bool {
    #[cfg(windows)]
    {
        use std::path::{Component, Prefix};
        use windows_sys::Win32::Storage::FileSystem::GetDriveTypeW;
        match path.components().next() {
            Some(Component::Prefix(prefix)) => match prefix.kind() {
                Prefix::UNC(..) | Prefix::VerbatimUNC(..) => true,
                Prefix::Disk(letter) | Prefix::VerbatimDisk(letter) => {
                    let root = format!("{}:\\", char::from(letter));
                    let root = crate::transfer::wide_path(Path::new(&root));
                    unsafe { GetDriveTypeW(root.as_ptr()) == 4 }
                }
                _ => false,
            },
            _ => false,
        }
    }
    #[cfg(target_os = "macos")]
    { crate::macos::library_volume(path) == 1 }
    #[cfg(not(any(windows, target_os = "macos")))]
    { let _ = path; false }
}

pub fn size_text(bytes: u64) -> String {
    gimage_core::paths::format_bytes(bytes)
}

pub fn sort_key_from_index(index: i32) -> SortKey {
    match index {
        1 => SortKey::Modified,
        2 => SortKey::Size,
        _ => SortKey::Name,
    }
}

pub fn sort_index_from_key(key: SortKey) -> i32 {
    match key {
        SortKey::Modified => 1,
        SortKey::Size => 2,
        _ => 0,
    }
}

pub fn sort_spec(index: i32, descending: bool) -> SortSpec {
    SortSpec {
        key: sort_key_from_index(index),
        direction: if descending {
            SortDirection::Descending
        } else {
            SortDirection::Ascending
        },
    }
}

/// Compose the export destination for a source image: same folder, `-export`
/// suffix, target extension. The engine handles collision policies.
pub fn export_destination(source: &Path, options: &gimage_core::ExportOptions) -> std::path::PathBuf {
    let stem = source
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| "image".to_string());
    let extension = options.format.extension();
    let name = if options.prefix.is_empty() {
        format!("{stem}-export.{extension}")
    } else {
        format!("{}{stem}.{extension}", options.prefix)
    };
    match options.directory.as_deref().or_else(|| source.parent()) {
        Some(parent) => parent.join(name),
        None => std::path::PathBuf::from(name),
    }
}

pub fn reveal_in_explorer(path: &Path) {
    #[cfg(target_os = "windows")]
    {
        use std::os::windows::ffi::OsStrExt;
        use windows_sys::Win32::UI::Shell::{ILCreateFromPathW, ILFree, SHOpenFolderAndSelectItems};
        let wide: Vec<u16> = std::ffi::OsStr::new(&display_path(path))
            .encode_wide()
            .chain(Some(0))
            .collect();
        let pidl = unsafe { ILCreateFromPathW(wide.as_ptr()) };
        if !pidl.is_null() {
            let _ = unsafe { SHOpenFolderAndSelectItems(pidl, 0, std::ptr::null(), 0) };
            unsafe { ILFree(pidl) };
        }
    }
    #[cfg(target_os = "macos")]
    {
        let _ = std::process::Command::new("/usr/bin/open").arg("-R").arg(path).spawn();
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        if let Some(parent) = path.parent() {
            let _ = std::process::Command::new("xdg-open").arg(parent).spawn();
        }
    }
}

pub fn open_folder_in_shell(path: &Path) {
    #[cfg(target_os = "windows")]
    {
        use std::os::windows::ffi::OsStrExt;
        use windows_sys::Win32::UI::Shell::ShellExecuteW;
        let verb: Vec<u16> = "explore\0".encode_utf16().collect();
        let target: Vec<u16> = std::ffi::OsStr::new(&display_path(path))
            .encode_wide()
            .chain(Some(0))
            .collect();
        unsafe {
            ShellExecuteW(
                std::ptr::null_mut(),
                verb.as_ptr(),
                target.as_ptr(),
                std::ptr::null(),
                std::ptr::null(),
                1,
            );
        }
    }
    #[cfg(target_os = "macos")]
    {
        let _ = std::process::Command::new("/usr/bin/open").arg(path).spawn();
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        let _ = std::process::Command::new("xdg-open").arg(path).spawn();
    }
}

fn visible_entries(path: &Path, show_hidden: bool) -> impl Iterator<Item = std::fs::DirEntry> {
    std::fs::read_dir(path)
        .into_iter()
        .flatten()
        .filter_map(Result::ok)
        .filter(move |entry| {
            show_hidden
                || !gimage_core::paths::is_hidden_entry(
                    &entry.file_name().to_string_lossy(),
                    entry.metadata().ok().as_ref(),
                )
        })
}

fn is_child_directory(entry: &std::fs::DirEntry, kind: std::fs::FileType) -> bool {
    if !kind.is_dir() || kind.is_symlink() {
        return false;
    }
    let name = entry.file_name();
    let name = name.to_string_lossy();
    !gimage_core::paths::is_system_junk_dir(&name)
}

pub fn has_child_directories(path: &Path, show_hidden: bool) -> bool {
    visible_entries(path, show_hidden)
        .any(|entry| entry.file_type().is_ok_and(|kind| is_child_directory(&entry, kind)))
}

pub fn child_directories(path: &Path, show_hidden: bool) -> Vec<PathBuf> {
    visible_entries(path, show_hidden)
        .filter(|entry| entry.file_type().is_ok_and(|kind| is_child_directory(entry, kind)))
        .map(|entry| entry.path())
        .collect()
}

pub fn sort_directories(paths: &mut [PathBuf], sort: gimage_core::FolderSort) {
    use gimage_core::FolderSort::*;
    let by_time = matches!(sort, ModifiedDescending | ModifiedAscending);
    let mut keys: Vec<_> = paths.iter().map(|path| {
        let modified = if by_time { path.metadata().and_then(|metadata| metadata.modified()).ok() } else { None };
        (path.clone(), file_name_of(path).to_lowercase(), modified)
    }).collect();
    keys.sort_unstable_by(|(a, a_name, a_time), (b, b_name, b_time)| {
        let time_order = match (a_time, b_time) {
            (Some(a), Some(b)) if sort == ModifiedDescending => b.cmp(a),
            (Some(a), Some(b)) => a.cmp(b),
            _ => b_time.is_some().cmp(&a_time.is_some()),
        };
        let name_order = if sort == NameDescending { b_name.cmp(a_name) } else { a_name.cmp(b_name) };
        time_order.then(name_order).then_with(|| a.cmp(b))
    });
    for (path, (sorted, _, _)) in paths.iter_mut().zip(keys) {
        *path = sorted;
    }
}

/// Sort the browser's folder cards using the same toolbar sort as its files.
/// The size is the sum of indexed visible media, not the directory inode size.
pub fn sort_browser_folders<T>(
    folders: &mut [T], sort: &SortSpec, details: impl Fn(&T) -> (&Path, u64),
) {
    use std::cmp::Reverse;
    use std::time::SystemTime;
    #[derive(PartialEq, Eq, PartialOrd, Ord)]
    enum Primary {
        NameAscending(String),
        NameDescending(Reverse<String>),
        DateAscending(bool, Option<SystemTime>),
        DateDescending(bool, Reverse<Option<SystemTime>>),
        SizeAscending(u64),
        SizeDescending(Reverse<u64>),
    }
    let descending = sort.direction == SortDirection::Descending;
    folders.sort_by_cached_key(|item| {
        let (path, bytes) = details(item);
        let name = file_name_of(path).to_lowercase();
        let primary = match sort.key {
            SortKey::Modified => {
                let date = path.metadata().and_then(|meta| meta.modified()).ok();
                if descending { Primary::DateDescending(date.is_none(), Reverse(date)) }
                else { Primary::DateAscending(date.is_none(), date) }
            }
            SortKey::Size if descending => Primary::SizeDescending(Reverse(bytes)),
            SortKey::Size => Primary::SizeAscending(bytes),
            _ if descending => Primary::NameDescending(Reverse(name.clone())),
            _ => Primary::NameAscending(name.clone()),
        };
        (primary, name, path.to_owned())
    });
}

fn folder_name_key(name: &std::ffi::OsStr) -> String {
    let text = name.to_string_lossy();
    #[cfg(windows)]
    {
        text.to_lowercase()
    }
    #[cfg(not(windows))]
    {
        text.into_owned()
    }
}

pub(super) fn strip_root_relative(path: &Path, root: &Path) -> Option<PathBuf> {
    if let Ok(relative) = path.strip_prefix(root) {
        // A canonical Windows UNC share root can lack its trailing separator.
        // strip_prefix then leaves a RootDir component in the suffix, unlike
        // an ordinary subdirectory. The first *name* must be the child folder.
        if relative.has_root() {
            let parts = relative.components().skip_while(|c| matches!(c, std::path::Component::RootDir));
            return Some(parts.collect());
        }
        return Some(relative.to_path_buf());
    }
    #[cfg(windows)]
    {
        let path_norm = PathBuf::from(display_path(path));
        let root_norm = PathBuf::from(display_path(root));
        let mut path_components = path_norm.components();
        for root_comp in root_norm.components() {
            let path_comp = path_components.next()?;
            if path_comp.as_os_str().to_string_lossy().to_lowercase()
                != root_comp.as_os_str().to_string_lossy().to_lowercase()
            {
                return None;
            }
        }
        let rest: PathBuf = path_components
            .skip_while(|c| matches!(c, std::path::Component::RootDir))
            .collect();
        if !rest.as_os_str().is_empty() {
            return Some(rest);
        }
    }
    None
}

pub fn child_folder_infos(
    root: &Path,
    children: Vec<PathBuf>,
    files: &[gimage_catalog::ScannedFile],
    settings: &gimage_core::Settings,
    show_hidden_assets: bool,
) -> Vec<crate::events::ChildFolderInfo> {
    let mut folders: Vec<_> = children.into_iter().map(|path| crate::events::ChildFolderInfo {
        color_index: i32::from(settings.folder_colors.get(&path).copied().unwrap_or(0)),
        pinned: settings.pinned_folders.contains(&path),
        path,
        media: 0,
        media_bytes: 0,
        covers: Vec::new(),
    }).collect();
    let indexes: std::collections::HashMap<_, _> = folders.iter().enumerate()
        .filter_map(|(index, folder)| Some((folder_name_key(folder.path.file_name()?), index)))
        .collect();
    const MAX_DESCENDANT_COVERS: usize = 8;
    let mut descendant_covers = vec![Vec::new(); folders.len()];
    for file in files {
        let Some(relative) = strip_root_relative(&file.path, root) else { continue };
        let mut components = relative.components();
        let Some(name) = components.next() else { continue };
        let rest = components.as_path();
        if rest.as_os_str().is_empty() { continue; }
        let Some(&index) = indexes.get(&folder_name_key(name.as_os_str())) else { continue };
        let folder = &mut folders[index];
        let path = folder.path.join(rest);
        if !show_hidden_assets && settings.hidden_assets.contains(&path) { continue; }

        folder.media = folder.media.saturating_add(1);
        folder.media_bytes = folder.media_bytes.saturating_add(file.size_bytes);
        // Prefer direct files. Reuse a few indexed descendants as fallback
        // without scanning or decoding additional files here.
        if rest.components().count() == 1 {
            folder.covers.push(gimage_catalog::ScannedFile { path, ..file.clone() });
        } else if descendant_covers[index].len() < MAX_DESCENDANT_COVERS {
            descendant_covers[index].push(gimage_catalog::ScannedFile { path, ..file.clone() });
        }
    }
    for (index, folder) in folders.iter_mut().enumerate() {
        let preferred = settings.folder_cover_paths.get(&folder.path);
        folder.covers.sort_by_cached_key(|file| {
            (preferred != Some(&file.path), file_name_of(&file.path).to_lowercase())
        });
        folder.covers.append(&mut descendant_covers[index]);
    }
    folders
}

#[cfg(test)]
pub fn scan_child_folder_info(
    path: PathBuf, settings: &gimage_core::Settings, show_hidden_assets: bool,
) -> crate::events::ChildFolderInfo {
    let parent = path.parent().unwrap().canonicalize().unwrap();
    let scan = gimage_catalog::scan_folder(&path, &gimage_catalog::ScanOptions {
        include_hidden: settings.include_hidden,
        max_depth: usize::MAX,
        ..Default::default()
    }, &Default::default(), |_| {}).unwrap();
    child_folder_infos(&parent, vec![path], &scan.files, settings, show_hidden_assets)
        .pop().unwrap()
}

pub fn directory_stats(path: &Path) -> Result<crate::events::DirectoryStats, String> {
    let mut result = crate::events::DirectoryStats::default();
    let mut types = std::collections::BTreeMap::<String, (u64, u64)>::new();
    let entries = std::fs::read_dir(path).map_err(|error| format!("无法读取目录信息：{error}"))?;
    for entry in entries {
        let Ok(entry) = entry else {
            result.partial = true;
            continue;
        };
        let Ok(kind) = entry.file_type() else {
            result.partial = true;
            continue;
        };
        if kind.is_dir() {
            result.directories += 1;
        } else if kind.is_file() {
            let extension = entry.path().extension()
                .map(|ext| ext.to_string_lossy().to_lowercase())
                .filter(|ext| !ext.is_empty())
                .unwrap_or_else(|| "无扩展名".into());
            let bytes = match entry.metadata() {
                Ok(metadata) => metadata.len(),
                Err(_) => {
                    result.partial = true;
                    0
                }
            };
            result.files += 1;
            result.bytes = result.bytes.saturating_add(bytes);
            let (count, size) = types.entry(extension).or_default();
            *count += 1;
            *size = size.saturating_add(bytes);
        }
    }
    result.types = types.into_iter().map(|(name, (count, bytes))| (name, count, bytes)).collect();
    result.types.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(windows)]
    #[test]
    fn smb_share_has_a_friendly_name_and_preserves_its_address() {
        let unc = r"\\server\固态盘";
        let extended = Path::new(r"\\?\UNC\server\固态盘\");
        assert_eq!(display_path(extended), unc);
        assert_eq!(crate::actions::folder_display_name(extended), "固态盘");
        assert_eq!(library_icon(extended), "network-drive");
        for input in [unc, r"\\\server\固态盘", "smb://server/固态盘", r"\\?\unc\server\固态盘\"] {
            assert_eq!(smb_path(input).as_deref(), Some(Path::new(unc)));
        }
        assert!(smb_path("smb://server").is_none());
        assert!(smb_path("smb://server/资源/../其他共享").is_none());
    }

    #[cfg(windows)]
    #[test]
    fn strip_root_relative_handles_unicode_case_expansion_safely() {
        // Turkish capital dotted I ('İ') expands from 2 UTF-8 bytes to 3 when lowercased.
        let root = Path::new(r"\\?\C:\İ");
        let path = Path::new("C:\\i\u{307}\\child\\photo.png");
        assert_eq!(strip_root_relative(path, root), Some(PathBuf::from(r"child\photo.png")));
        assert_eq!(strip_root_relative(Path::new(r"C:\İextra\a.png"), root), None);
    }

    #[test]
    fn reads_file_times_and_image_properties() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("sample.bmp");
        let mut bmp = [0u8; 58];
        bmp[..2].copy_from_slice(b"BM");
        bmp[2..6].copy_from_slice(&58u32.to_le_bytes());
        bmp[10..14].copy_from_slice(&54u32.to_le_bytes());
        bmp[14..18].copy_from_slice(&40u32.to_le_bytes());
        bmp[18..22].copy_from_slice(&1i32.to_le_bytes());
        bmp[22..26].copy_from_slice(&1i32.to_le_bytes());
        bmp[26..28].copy_from_slice(&1u16.to_le_bytes());
        bmp[28..30].copy_from_slice(&24u16.to_le_bytes());
        bmp[34..38].copy_from_slice(&4u32.to_le_bytes());
        bmp[38..42].copy_from_slice(&11811i32.to_le_bytes());
        bmp[42..46].copy_from_slice(&7874i32.to_le_bytes());
        std::fs::write(&path, bmp).unwrap();

        let details = asset_details(&path, false);
        let metadata = std::fs::metadata(&path).unwrap();
        if metadata.created().is_ok() { assert_ne!(details.created, "—"); }
        if metadata.accessed().is_ok() { assert_ne!(details.accessed, "—"); }
        assert_eq!(details.depth, "24 位/像素");
        #[cfg(windows)]
        assert_eq!(details.dpi, "300 × 200");
        assert_eq!(details.exif, "未找到 EXIF 信息");
        assert_eq!(details.encoding, "BMP");
    }

    #[test]
    fn displays_dos_and_unc_paths_without_changing_device_paths() {
        assert_eq!(display_path(Path::new(r"\\?\E:\相册\示例.png")), r"E:\相册\示例.png");
        assert_eq!(display_path(Path::new(r"\\?\UNC\server\share\a.png")), r"\\server\share\a.png");
        assert_eq!(display_path(Path::new(r"\\?\Volume{id}\a.png")), r"\\?\Volume{id}\a.png");
    }
}
