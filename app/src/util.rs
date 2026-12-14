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

fn format_file_date(dt: time::OffsetDateTime) -> String {
    let local = time::UtcOffset::local_offset_at(dt)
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
    let exif = (!video).then(|| {
        let file = std::fs::File::open(path).ok()?;
        exif::Reader::new().read_from_container(&mut std::io::BufReader::new(file)).ok()
    }).flatten();
    let video_details = video.then(|| crate::video::metadata(path)).flatten();
    let encoding = if video {
        video_details.as_ref().map(|details| details.encoding.clone())
    } else {
        gimage_engine::image_encoding(path)
    }.filter(|encoding| !encoding.is_empty()).unwrap_or_else(|| "—".into());
    let dpi = exif.as_ref().and_then(exif_dpi).or(image.dpi);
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
            exif.as_ref().map(exif_text).filter(|text| !text.is_empty()).unwrap_or_else(|| "未找到 EXIF 信息".into())
        },
    }
}

fn exif_dpi(data: &exif::Exif) -> Option<(f64, f64)> {
    use exif::{In, Tag, Value};
    let unit = data.get_field(Tag::ResolutionUnit, In::PRIMARY)
        .and_then(|field| field.value.get_uint(0)).unwrap_or(2);
    let scale = match unit {
        2 => 1.0,
        3 => 2.54,
        _ => return None,
    };
    let axis = |tag| {
        let Value::Rational(values) = &data.get_field(tag, In::PRIMARY)?.value else { return None };
        let dpi = values.first()?.to_f64() * scale;
        (dpi.is_finite() && dpi > 0.0).then_some(dpi)
    };
    Some((axis(Tag::XResolution)?, axis(Tag::YResolution)?))
}

fn exif_text(data: &exif::Exif) -> String {
    use exif::{In, Tag, Value};
    let get = |tag| data.get_field(tag, In::PRIMARY);
    let text = |tag| {
        let Value::Ascii(values) = &get(tag)?.value else { return None; };
        let value = String::from_utf8_lossy(values.first()?).trim_matches(|ch: char| ch == '\0' || ch.is_whitespace()).to_owned();
        (!value.is_empty()).then_some(value)
    };
    let number = |tag| {
        let value = match &get(tag)?.value {
            Value::Rational(values) => values.first()?.to_f64(),
            Value::SRational(values) => values.first()?.to_f64(),
            other => f64::from(other.get_uint(0)?),
        };
        value.is_finite().then_some(value)
    };
    let display = |value: f64| format!("{value:.2}").trim_end_matches('0').trim_end_matches('.').to_owned();
    let choice = |tag, values: &[&str]| {
        let index = get(tag)?.value.get_uint(0)? as usize;
        values.get(index).filter(|value| !value.is_empty()).map(|value| value.to_string())
    };
    let timestamp = text(Tag::DateTimeOriginal).or_else(|| text(Tag::DateTimeDigitized)).or_else(|| text(Tag::DateTime))
        .map(|date| date.replacen(':', "-", 2));
    let shutter = number(Tag::ExposureTime).filter(|seconds| *seconds > 0.0).map(|seconds| {
        if seconds < 1.0 { format!("1/{} 秒", display(1.0 / seconds)) } else { format!("{} 秒", display(seconds)) }
    });
    let rows = [
        ("厂商", text(Tag::Make)),
        ("相机", text(Tag::Model)),
        ("镜头", text(Tag::LensModel)),
        ("拍摄时间", timestamp),
        ("快门速度", shutter),
        ("光圈", number(Tag::FNumber).map(|f| format!("f/{}", display(f)))),
        ("感光度", number(Tag::PhotographicSensitivity).map(|iso| format!("ISO {iso:.0}"))),
        ("焦距", number(Tag::FocalLength).map(|mm| format!("{} mm", display(mm)))),
        ("35 mm 等效焦距", number(Tag::FocalLengthIn35mmFilm).filter(|mm| *mm > 0.0).map(|mm| format!("{mm:.0} mm"))),
        ("曝光补偿", number(Tag::ExposureBiasValue).map(|ev| format!("{ev:+.2} EV"))),
        ("曝光模式", choice(Tag::ExposureMode, &["自动曝光", "手动曝光", "自动包围曝光"])),
        ("白平衡", choice(Tag::WhiteBalance, &["自动", "手动"])),
        ("闪光灯", get(Tag::Flash).and_then(|field| field.value.get_uint(0)).map(|value| if value & 1 == 0 { "未闪光" } else { "已闪光" }.into())),
        ("方向", choice(Tag::Orientation, &["", "正常", "水平翻转", "旋转 180°", "垂直翻转", "转置", "顺时针旋转 90°", "反转置", "逆时针旋转 90°"])),
        ("色彩空间", get(Tag::ColorSpace).and_then(|field| match field.value.get_uint(0)? { 1 => Some("sRGB".into()), 2 => Some("Adobe RGB".into()), _ => None })),
        ("软件", text(Tag::Software)),
    ];
    rows.into_iter().filter_map(|(label, value)| value.map(|value| format!("{label}  {value}"))).collect::<Vec<_>>().join("
")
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
        let mut descriptor = [0u32; 256];
        let mut bytes = 0;
        let result = unsafe {
            DeviceIoControl(handle.as_raw_handle(), IOCTL_STORAGE_QUERY_PROPERTY, (&raw const query).cast(),
                std::mem::size_of_val(&query) as u32, descriptor.as_mut_ptr().cast(),
                std::mem::size_of_val(&descriptor) as u32, &mut bytes, std::ptr::null_mut())
        };
        if result != 0 && bytes as usize >= std::mem::offset_of!(STORAGE_DEVICE_DESCRIPTOR, RawPropertiesLength) {
            let descriptor = unsafe { &*descriptor.as_ptr().cast::<STORAGE_DEVICE_DESCRIPTOR>() };
            if descriptor.BusType == BusTypeUsb {
                return if descriptor.RemovableMedia { Removable } else { External };
            }
        }
        return Local;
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

    #[test]
    fn exif_turns_camera_values_into_readable_units() {
        use exif::{Field, In, Tag, Value, experimental::Writer};
        let fields = [
            Field { tag: Tag::ExposureTime, ifd_num: In::PRIMARY, value: Value::Rational(vec![(1, 125).into()]) },
            Field { tag: Tag::FNumber, ifd_num: In::PRIMARY, value: Value::Rational(vec![(28, 10).into()]) },
            Field { tag: Tag::Orientation, ifd_num: In::PRIMARY, value: Value::Short(vec![6]) },
            Field { tag: Tag::DateTimeOriginal, ifd_num: In::PRIMARY, value: Value::Ascii(vec![b"2026:12:04 11:20:30".to_vec()]) },
        ];
        let mut writer = Writer::new();
        for field in &fields { writer.push_field(field); }
        let mut bytes = std::io::Cursor::new(Vec::new());
        writer.write(&mut bytes, true).unwrap();
        let parsed = exif::Reader::new().read_raw(bytes.into_inner()).unwrap();
        let readable = exif_text(&parsed);
        for expected in ["1/125 秒", "f/2.8", "顺时针旋转 90°", "2026-12-04 11:20:30"] {
            assert!(readable.contains(expected), "{readable}");
        }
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
        let path_norm = display_path(path);
        let root_norm = display_path(root);
        let root_trimmed = root_norm.trim_end_matches(['\\', '/']);
        let path_lower = path_norm.to_lowercase();
        let root_lower = root_trimmed.to_lowercase();
        if path_lower.starts_with(&root_lower) {
            let rest = &path_norm[root_trimmed.len()..];
            if let Some(rest) = rest.strip_prefix('\\').or_else(|| rest.strip_prefix('/')) {
                return Some(PathBuf::from(rest));
            }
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
        covers: Vec::new(),
    }).collect();
    let indexes: std::collections::HashMap<_, _> = folders.iter().enumerate()
        .filter_map(|(index, folder)| Some((folder_name_key(folder.path.file_name()?), index)))
        .collect();
    let remote = is_remote_directory(root);
    let mut descendant_covers = if remote { vec![Vec::new(); folders.len()] } else { Vec::new() };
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
        // Prefer direct files. A network folder that just groups other
        // directories may use a few already indexed descendants as fallback.
        if rest.components().count() == 1 {
            folder.covers.push(gimage_catalog::ScannedFile { path, ..file.clone() });
        } else if remote && descendant_covers[index].len() < 8 {
            descendant_covers[index].push(gimage_catalog::ScannedFile { path, ..file.clone() });
        }
    }
    for (index, folder) in folders.iter_mut().enumerate() {
        let preferred = settings.folder_cover_paths.get(&folder.path);
        folder.covers.sort_by_cached_key(|file| {
            (preferred != Some(&file.path), file_name_of(&file.path).to_lowercase())
        });
        if let Some(fallback) = descendant_covers.get_mut(index) {
            folder.covers.append(fallback);
        }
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
