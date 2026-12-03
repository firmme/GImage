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
    let local = time::UtcOffset::current_local_offset()
        .map(|offset| dt.to_offset(offset))
        .unwrap_or(dt);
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

pub fn exif_text(path: &Path) -> String {
    use exif::{In, Tag};
    let parsed = std::fs::File::open(path).ok().and_then(|file| {
        exif::Reader::new().read_from_container(&mut std::io::BufReader::new(file)).ok()
    });
    let Some(data) = parsed else { return "未找到 EXIF 信息".to_owned(); };
    let fields = [
        ("厂商", Tag::Make),
        ("相机", Tag::Model),
        ("镜头", Tag::LensModel),
        ("拍摄时间", Tag::DateTimeOriginal),
        ("曝光时间", Tag::ExposureTime),
        ("光圈", Tag::FNumber),
        ("ISO", Tag::PhotographicSensitivity),
        ("焦距", Tag::FocalLength),
        ("曝光补偿", Tag::ExposureBiasValue),
        ("方向", Tag::Orientation),
        ("软件", Tag::Software),
    ];
    let lines: Vec<_> = fields.iter().filter_map(|(label, tag)| {
        let value = data.get_field(*tag, In::PRIMARY)?.display_value().with_unit(&data).to_string();
        Some(format!("{label}  {}", value.trim_matches('"')))
    }).collect();
    if lines.is_empty() { "未找到常用 EXIF 字段".to_owned() } else { lines.join("\n") }
}

pub fn display_path(path: &Path) -> String {
    let text = path.to_string_lossy();
    if let Some(share) = text.strip_prefix(r"\\?\UNC\") {
        format!(r"\\{share}")
    } else if let Some(drive) = text.strip_prefix(r"\\?\").filter(|path| path.as_bytes().get(1) == Some(&b':')) {
        drive.to_owned()
    } else {
        text.into_owned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn displays_dos_and_unc_paths_without_changing_device_paths() {
        assert_eq!(display_path(Path::new(r"\\?\E:\相册\示例.png")), r"E:\相册\示例.png");
        assert_eq!(display_path(Path::new(r"\\?\UNC\server\share\a.png")), r"\\server\share\a.png");
        assert_eq!(display_path(Path::new(r"\\?\Volume{id}\a.png")), r"\\?\Volume{id}\a.png");
    }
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
        let arg = format!("/select,{}", display_path(path));
        let _ = std::process::Command::new("explorer.exe").arg(arg).spawn();
    }
    #[cfg(target_os = "macos")]
    {
        let _ = std::process::Command::new("open").arg("-R").arg(path).spawn();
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
        let _ = std::process::Command::new("explorer.exe").arg(display_path(path)).spawn();
    }
    #[cfg(target_os = "macos")]
    {
        let _ = std::process::Command::new("open").arg(path).spawn();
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
        .filter(move |entry| show_hidden || !entry.file_name().to_string_lossy().starts_with('.'))
}

fn is_child_directory(entry: &std::fs::DirEntry, kind: std::fs::FileType) -> bool {
    if !kind.is_dir() || kind.is_symlink() {
        return false;
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if entry.metadata().is_ok_and(|meta| meta.file_attributes() & 0x400 != 0) {
            return false;
        }
    }
    let name = entry.file_name();
    let name = name.to_string_lossy();
    !["$RECYCLE.BIN", "System Volume Information", "$WinREAgent", "$SysReset", "Config.Msi"]
        .iter().any(|excluded| name.eq_ignore_ascii_case(excluded))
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

pub fn child_folder_info(
    path: PathBuf, settings: &gimage_core::Settings, show_hidden_assets: bool,
    cancel: &gimage_core::CancellationToken,
) -> crate::events::ChildFolderInfo {
    const MAX_COVERS: usize = 4;
    let mut media = 0i32;
    let preferred = settings.folder_cover_paths.get(&path);
    let mut covers: Vec<((bool, String), gimage_catalog::ScannedFile)> = Vec::new();
    let canonical = path.canonicalize().ok();
    let options = gimage_catalog::ScanOptions {
        include_hidden: settings.include_hidden,
        max_depth: usize::from(settings.effective_scan_depth().max(1)),
        ..Default::default()
    };
    let scan = gimage_catalog::scan_folder(&path, &options, cancel, |_| {});
    for mut file in scan.into_iter().flat_map(|output| output.files) {
        // Preserve the card's path spelling, including on Windows UNC paths.
        if let Some(canonical) = &canonical
            && let Ok(relative) = file.path.strip_prefix(canonical)
        {
            file.path = path.join(relative);
        }
        let source = &file.path;
        if !show_hidden_assets && settings.hidden_assets.contains(source) { continue; }
        media = media.saturating_add(1);
        let name = (preferred != Some(source), file_name_of(source).to_lowercase());
        let compare = |other: &((bool, String), gimage_catalog::ScannedFile)| {
            (&other.0, &other.1.path).cmp(&(&name, source))
        };
        let index = covers.binary_search_by(compare).unwrap_or_else(|index| index);
        if index >= MAX_COVERS { continue; }
        covers.insert(index, (name, file));
        covers.truncate(MAX_COVERS);
    }
    if covers.first().is_some_and(|(_, file)| preferred == Some(&file.path)) {
        covers.truncate(1);
    }
    crate::events::ChildFolderInfo {
        color_index: i32::from(settings.folder_colors.get(&path).copied().unwrap_or(0)),
        pinned: settings.pinned_folders.contains(&path),
        path,
        media,
        covers: covers.into_iter().map(|(_, file)| file).collect(),
    }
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
