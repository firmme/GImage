use std::ffi::{CStr, CString, c_char, c_void};
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use gimage_core::RgbaImage;
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use slint::winit_030::WinitWindowAccessor;

unsafe extern "C" {
    fn gi_clipboard_change() -> libc::c_long;
    fn gi_color(initial: *const f32, selected: *mut f32) -> bool;
    fn gi_properties(path: *const c_char);
    fn gi_open_with(path: *const c_char) -> bool;
    fn gi_associate() -> bool;
    fn gi_register_file_open();
    fn gi_navigation(view: *mut c_void, mask: u32);
    fn gi_take_open_files(
        append: unsafe extern "C" fn(*mut c_void, i32, *const c_char),
        ctx: *mut c_void,
    );
    fn gi_take_menu_actions(append: unsafe extern "C" fn(*mut c_void, i32), ctx: *mut c_void);
    fn gi_print(pixels: *const u8, width: i32, height: i32, title: *const c_char) -> i32;
    fn gi_wallpaper(pixels: *const u8, width: i32, height: i32, path: *const c_char) -> bool;
    #[cfg_attr(test, allow(dead_code))]
    fn gi_left_mouse_pressed() -> bool;
    fn gi_drag(view: *mut c_void, paths: *const *const c_char, len: usize) -> bool;
    fn gi_video_open(view: *mut c_void, path: *const c_char) -> *mut c_void;
    fn gi_mount_smb(
        address: *const c_char,
        allow_mount: bool,
        receive: unsafe extern "C" fn(*mut c_void, *const c_char),
        context: *mut c_void,
    ) -> i32;
    fn gi_drop_point(view: *mut c_void, x: *mut f32, y: *mut f32) -> bool;
    fn gi_library_volume(path: *const c_char) -> i32;
    fn gi_search_properties(path: *const c_char,
        receive: unsafe extern "C" fn(*mut c_void, *const c_char, *const c_char, i32), ctx: *mut c_void);
    fn gi_video_close(view: *mut c_void);
    fn gi_video_update(
        view: *mut c_void,
        rect: *const f32,
        hidden: bool,
        show_play: bool,
        duration: *mut f32,
        time: *mut f32,
        playing: *mut bool,
    ) -> i32;
    fn gi_video_toggle(view: *mut c_void);
    fn gi_video_seek(view: *mut c_void, time: f32);
    fn gi_video_metadata(
        path: *const c_char,
        receive: unsafe extern "C" fn(*mut c_void, *const c_char, *const c_char, u32, u32, f64),
        ctx: *mut c_void,
    );
    fn gi_video_thumbnail(
        path: *const c_char,
        edge: u32,
        receive: unsafe extern "C" fn(*mut c_void, u32, u32, *const u8),
        ctx: *mut c_void,
    );
}

fn file_path(path: &Path) -> Result<CString, String> {
    let path = std::path::absolute(path).map_err(|error| error.to_string())?;
    CString::new(path.as_os_str().as_bytes()).map_err(|error| error.to_string())
}

pub fn ns_view(window: &slint::Window) -> Option<*mut c_void> {
    window
        .with_winit_window(|native| {
            let RawWindowHandle::AppKit(handle) = native.window_handle().ok()?.as_raw() else {
                return None;
            };
            Some(handle.ns_view.as_ptr())
        })
        .flatten()
}

pub fn choose_color(initial: slint::Color) -> Option<slint::Color> {
    let input = [
        initial.red(),
        initial.green(),
        initial.blue(),
        initial.alpha(),
    ]
    .map(|v| f32::from(v) / 255.0);
    let mut output = [0.0; 4];
    // The AppKit call is synchronous on the UI thread and borrows both arrays.
    unsafe { gi_color(input.as_ptr(), output.as_mut_ptr()) }.then(|| {
        let [r, g, b, a] = output;
        slint::Color::from_argb_f32(a, r, g, b)
    })
}

pub fn file_properties(path: &Path) -> Result<(), String> {
    let path = file_path(path)?;
    unsafe { gi_properties(path.as_ptr()) };
    Ok(())
}

pub fn open_with(path: &Path) -> Result<(), String> {
    let path = file_path(path)?;
    unsafe { gi_open_with(path.as_ptr()) }
        .then_some(())
        .ok_or_else(|| "没有可打开该文件的应用".into())
}

pub fn file_associations() -> Result<(), String> {
    unsafe { gi_associate() }
        .then_some(())
        .ok_or_else(|| "文件关联需要 macOS 12 或更新版本，并从 GImage.app 启动。".into())
}

pub fn register_file_open() {
    unsafe { gi_register_file_open() };
}

pub fn take_open_files() -> Vec<(i32, PathBuf)> {
    unsafe extern "C" fn append(context: *mut c_void, action: i32, path: *const c_char) {
        if path.is_null() {
            return;
        }
        let paths = unsafe { &mut *context.cast::<Vec<(i32, PathBuf)>>() };
        let bytes = unsafe { CStr::from_ptr(path) }.to_bytes();
        paths.push((action, std::ffi::OsString::from_vec(bytes.to_vec()).into()));
    }
    let mut paths = Vec::new();
    unsafe { gi_take_open_files(append, (&mut paths as *mut Vec<(i32, PathBuf)>).cast()) };
    paths
}

pub fn sync_navigation(window: &crate::MainWindow) {
    use slint::ComponentHandle;
    let app = window.global::<crate::App>();
    let mask = if crate::ui::drop_files::navigation_ready(window) {
        u32::from(app.get_can_go_back())
            | (u32::from(app.get_can_go_forward()) << 1)
            | (u32::from(app.get_can_go_up()) << 2)
    } else {
        0
    };
    if let Some(view) = ns_view(window.window()) {
        // AppKit stores only a weak reference to the owning window.
        unsafe { gi_navigation(view, mask) };
    }
}

pub fn take_menu_actions() -> Vec<i32> {
    unsafe extern "C" fn append(context: *mut c_void, tag: i32) {
        let actions = unsafe { &mut *context.cast::<Vec<i32>>() };
        actions.push(tag);
    }
    let mut actions = Vec::new();
    unsafe { gi_take_menu_actions(append, (&mut actions as *mut Vec<i32>).cast()) };
    actions
}

pub fn print(image: &RgbaImage, title: &str, _: usize) -> Result<bool, String> {
    let title = CString::new(title).map_err(|error| error.to_string())?;
    let (width, height) = dimensions(image)?;
    // The worker retains the buffer until the AppKit print operation completes.
    match unsafe { gi_print(image.pixels.as_ptr(), width, height, title.as_ptr()) } {
        1 => Ok(true),
        0 => Ok(false),
        _ => Err("无法创建待打印图像".into()),
    }
}

pub fn wallpaper(_: &crate::core::AppCore, image: &RgbaImage) -> Result<bool, String> {
    let directory = gimage_core::paths::app_data_dir().join("wallpaper");
    std::fs::create_dir_all(&directory).map_err(|error| error.to_string())?;
    let file = tempfile::Builder::new()
        .suffix(".png")
        .tempfile_in(&directory)
        .map_err(|error| error.to_string())?;
    let path = file_path(file.path())?;
    let (width, height) = dimensions(image)?;
    if !unsafe { gi_wallpaper(image.pixels.as_ptr(), width, height, path.as_ptr()) } {
        return Err("macOS 无法设置桌面背景".into());
    }
    let (_, kept) = file.keep().map_err(|error| error.to_string())?;
    // Prune older generated wallpaper PNGs so the data directory does not grow unboundedly.
    if let Ok(entries) = std::fs::read_dir(&directory) {
        for entry in entries.flatten() {
            if entry.path() != kept {
                let _ = std::fs::remove_file(entry.path());
            }
        }
    }
    Ok(true)
}

fn dimensions(image: &RgbaImage) -> Result<(i32, i32), String> {
    if image.width == 0 || image.height == 0 {
        return Err("图像尺寸无效".into());
    }
    let expected = (image.width as usize)
        .checked_mul(image.height as usize)
        .and_then(|pixels| pixels.checked_mul(4))
        .ok_or_else(|| "图像尺寸溢出".to_string())?;
    if image.pixels.len() != expected {
        return Err("图像像素数据不完整".into());
    }
    let width = i32::try_from(image.width).map_err(|error| error.to_string())?;
    let height = i32::try_from(image.height).map_err(|error| error.to_string())?;
    Ok((width, height))
}

#[cfg_attr(test, allow(dead_code))]
pub fn left_mouse_pressed() -> bool {
    unsafe { gi_left_mouse_pressed() }
}

pub fn drag(window: &slint::Window, paths: &[PathBuf]) -> Result<(), String> {
    let view = ns_view(window).ok_or("找不到原生窗口")?;
    let paths = paths
        .iter()
        .map(|path| file_path(path))
        .collect::<Result<Vec<_>, _>>()?;
    let pointers: Vec<_> = paths.iter().map(|path| path.as_ptr()).collect();
    // AppKit converts the paths to file URLs before returning from the call.
    unsafe { gi_drag(view, pointers.as_ptr(), pointers.len()) }
        .then_some(())
        .ok_or_else(|| "无法开始拖拽".into())
}

pub struct Player {
    view: *mut c_void,
    deadline: Instant,
}

impl Player {
    pub fn open(window: &slint::Window, path: &Path) -> Result<Self, String> {
        let parent = ns_view(window).ok_or("原生窗口尚未就绪")?;
        let path = file_path(path)?;
        let view = unsafe { gi_video_open(parent, path.as_ptr()) };
        if view.is_null() {
            return Err("无法创建 AppKit 视频视图".into());
        }
        Ok(Self {
            view,
            deadline: Instant::now() + Duration::from_secs(15),
        })
    }

    pub fn update(&mut self, app: &crate::App<'_>, _: f32) -> Result<(), String> {
        let rect = [
            app.get_video_x(),
            app.get_video_y(),
            app.get_video_width(),
            app.get_video_height(),
        ];
        let hidden = rect[2] <= 1.0
            || rect[3] <= 1.0
            || crate::video::overlay_obscures_video(app);
        let (mut duration, mut time, mut playing) = (0.0, 0.0, false);
        match unsafe {
            gi_video_update(
                self.view,
                rect.as_ptr(),
                hidden,
                app.get_video_play_overlay(),
                &mut duration,
                &mut time,
                &mut playing,
            )
        } {
            1 => {
                if app.get_preview_loading() {
                    tracing::debug!(duration, "AVFoundation preview ready");
                }
                app.set_preview_loading(false);
                app.set_video_duration(duration);
                app.set_video_time(time);
                app.set_video_playing(playing);
                Ok(())
            }
            0 if Instant::now() < self.deadline => Ok(()),
            0 => Err("视频加载超时".into()),
            _ => Err("AVFoundation 无法读取视频".into()),
        }
    }

    pub fn command(&self, command: &str, value: f32) -> Result<(), String> {
        unsafe {
            match command {
                "toggle" => gi_video_toggle(self.view),
                "seek" if value.is_finite() && value >= 0.0 => gi_video_seek(self.view, value),
                _ => {}
            }
        }
        Ok(())
    }
}

impl Drop for Player {
    fn drop(&mut self) {
        unsafe { gi_video_close(self.view) };
    }
}

pub fn drop_point(window: &slint::Window) -> Option<(f32, f32)> {
    let view = ns_view(window)?;
    let (mut x, mut y) = (0.0, 0.0);
    unsafe { gi_drop_point(view, &mut x, &mut y) }.then_some((x, y))
}

fn smb_mount_path(address: &str, allow_mount: bool) -> (i32, PathBuf) {
    unsafe extern "C" fn receive(context: *mut c_void, path: *const c_char) {
        if path.is_null() {
            return;
        }
        let path = unsafe { CStr::from_ptr(path) };
        let result = unsafe { &mut *context.cast::<PathBuf>() };
        *result = PathBuf::from(std::ffi::OsStr::from_bytes(path.to_bytes()));
    }
    let mut path = PathBuf::new();
    let Ok(address) = CString::new(address.trim()) else { return (-libc::EINVAL, path); };
    let status = unsafe { gi_mount_smb(address.as_ptr(), allow_mount, receive, (&raw mut path).cast()) };
    (status, path)
}

pub fn mounted_smb_item(address: &str) -> Option<PathBuf> {
    let (status, path) = smb_mount_path(address, false);
    (status == 0).then_some(path)
}

pub fn mount_smb(address: &str) -> Result<PathBuf, String> {
    let (status, path) = smb_mount_path(address, true);
    match status {
        0 => path.canonicalize().ok().filter(|path| path.is_dir())
            .ok_or_else(|| "共享已连接，但无法访问指定目录。".into()),
        code if code == -libc::EINVAL =>
            Err("请输入 smb://服务器/共享名，也可以在共享名后加子目录。".into()),
        -128 => Err("已取消 SMB 连接。".into()),
        libc::EACCES | libc::EAUTH =>
            Err(format!("SMB 登录失败（系统错误 {status}）。请检查共享账号和访问权限。")),
        libc::ETIMEDOUT | libc::EHOSTUNREACH | libc::ENETUNREACH | libc::ECONNREFUSED =>
            Err(format!("无法连接 SMB 服务器（系统错误 {status}）。请检查局域网连接和服务器地址。")),
        libc::EEXIST =>
            Err("系统报告该 SMB 共享已挂载。可以在资源库中选择 Finder 已挂载的共享目录。".into()),
        code => Err(format!("无法连接 SMB 共享（系统错误 {code}）。请检查地址、网络和访问权限。")),
    }
}

pub fn library_volume(path: &Path) -> i32 {
    file_path(path).map_or(-1, |path| unsafe { gi_library_volume(path.as_ptr()) })
}

pub fn search_properties(path: &Path, metadata: &mut gimage_catalog::SearchMetadata) -> bool {
    struct ProbeState<'a> {
        metadata: &'a mut gimage_catalog::SearchMetadata,
        ok: bool,
    }
    unsafe extern "C" fn receive(ctx: *mut c_void, tags: *const c_char, note: *const c_char, rating: i32) {
        let text = |value: *const c_char| {
            (!value.is_null())
                .then(|| unsafe { CStr::from_ptr(value) }.to_string_lossy().into_owned())
                .filter(|value| !value.is_empty())
        };
        let state = unsafe { &mut *ctx.cast::<ProbeState<'_>>() };
        state.metadata.tags = text(tags);
        state.metadata.note = text(note);
        state.metadata.rating = (1..=5).contains(&rating).then_some(i64::from(rating));
        state.ok = true;
    }
    let Ok(path) = file_path(path) else {
        return false;
    };
    let mut state = ProbeState { metadata, ok: false };
    unsafe { gi_search_properties(path.as_ptr(), receive, std::ptr::from_mut(&mut state).cast()); }
    state.ok
}

pub fn metadata(path: &Path) -> Option<crate::video::VideoMetadata> {
    use crate::video::VideoMetadata;
    unsafe extern "C" fn receive(
        ctx: *mut c_void,
        encoding: *const c_char,
        summary: *const c_char,
        width: u32,
        height: u32,
        duration: f64,
    ) {
        let encoding = if encoding.is_null() {
            String::new()
        } else {
            unsafe { CStr::from_ptr(encoding) }.to_string_lossy().into_owned()
        };
        let summary = if summary.is_null() {
            String::new()
        } else {
            unsafe { CStr::from_ptr(summary) }.to_string_lossy().into_owned()
        };
        let dimensions = (width > 0 && height > 0).then_some((width, height));
        let duration_ms = (duration.is_finite() && duration > 0.0).then(|| (duration * 1000.0).round() as i64);
        unsafe { *ctx.cast::<Option<VideoMetadata>>() = Some(VideoMetadata { encoding, summary, dimensions, duration_ms }) };
    }
    let path = file_path(path).ok()?;
    let mut output = None;
    unsafe {
        gi_video_metadata(
            path.as_ptr(),
            receive,
            (&mut output as *mut Option<VideoMetadata>).cast(),
        )
    };
    output
}

pub fn thumbnail(path: &Path, edge: u32) -> Option<RgbaImage> {
    unsafe extern "C" fn receive(ctx: *mut c_void, width: u32, height: u32, pixels: *const u8) {
        if pixels.is_null() || width == 0 || height == 0 {
            return;
        }
        let Some(len) = (width as usize)
            .checked_mul(height as usize)
            .and_then(|count| count.checked_mul(4))
        else {
            return;
        };
        let pixels = unsafe { std::slice::from_raw_parts(pixels, len) }.to_vec();
        unsafe { *ctx.cast::<Option<RgbaImage>>() = Some(RgbaImage::new(width, height, pixels)) };
    }
    let path = file_path(path).ok()?;
    let mut output = None;
    unsafe {
        gi_video_thumbnail(
            path.as_ptr(),
            edge,
            receive,
            (&mut output as *mut Option<RgbaImage>).cast(),
        )
    };
    output
}

pub fn clipboard_change() -> libc::c_long {
    unsafe { gi_clipboard_change() }
}

#[cfg(test)]
mod tests {
    #[test]
    fn reads_native_video_metadata_and_decodes_a_thumbnail() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("视频.mp4");
        std::fs::write(&path, include_bytes!("../tests/fixtures/probe-av.mp4")).unwrap();
        let metadata = super::metadata(&path).expect("AVFoundation should read the MP4 fixture");
        assert_eq!(metadata.encoding, "H.264 / AVC");
        for text in ["64 × 32", "25.00 fps", "AAC", "44100 Hz"] {
            assert!(
                metadata.summary.contains(text),
                "missing {text}: {}",
                metadata.summary
            );
        }
        let image =
            super::thumbnail(&path, 48).expect("AVFoundation should decode the first frame");
        assert_eq!((image.width, image.height), (48, 24));
        assert!(image.pixels.chunks_exact(4).all(|pixel| pixel[3] == 255));
    }
}
