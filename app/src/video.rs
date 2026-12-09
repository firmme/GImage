#[derive(Debug)]
pub struct VideoMetadata {
    pub encoding: String,
    pub summary: String,
    pub dimensions: Option<(u32, u32)>,
    pub duration_ms: Option<i64>,
}

#[cfg(windows)]
mod win {
    use std::path::Path;
    use std::sync::{
        Arc, OnceLock,
        atomic::{AtomicBool, AtomicI32, Ordering},
    };
    use std::time::{Duration, Instant};
    use windows::Win32::{
        Foundation::{HWND, LPARAM, LRESULT, WPARAM},
        Graphics::Gdi::{BeginPaint, EndPaint, PAINTSTRUCT},
        Media::MediaFoundation::*,
        System::{
            Com::StructuredStorage::{PROPVARIANT, PropVariantClear, PropVariantToInt64},
            LibraryLoader::{GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW},
            Variant::VT_I8,
        },
        UI::{
            Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass},
            WindowsAndMessaging::*,
        },
    };
    use windows::core::{BOOL, HRESULT, Interface, PCWSTR, implement, s, w};

    type CreatePlayer = unsafe extern "system" fn(
        PCWSTR,
        BOOL,
        MFP_CREATION_OPTIONS,
        *mut std::ffi::c_void,
        HWND,
        *mut *mut std::ffi::c_void,
    ) -> HRESULT;

    fn create_player_entry() -> anyhow::Result<CreatePlayer> {
        static ENTRY: OnceLock<Option<CreatePlayer>> = OnceLock::new();
        // Windows editions without Media Foundation can still browse images.
        ENTRY
            .get_or_init(|| unsafe {
                let module =
                    LoadLibraryExW(w!("mfplay.dll"), None, LOAD_LIBRARY_SEARCH_SYSTEM32).ok()?;
                let address = GetProcAddress(module, s!("MFPCreateMediaPlayer"))?;
                Some(std::mem::transmute::<_, CreatePlayer>(address))
            })
            .ok_or_else(|| anyhow::anyhow!("Windows 媒体功能不可用"))
    }

    pub fn metadata(path: &Path) -> Option<super::VideoMetadata> {
        use windows::core::GUID;

        type Startup = unsafe extern "system" fn(u32, u32) -> HRESULT;
        type Shutdown = unsafe extern "system" fn() -> HRESULT;
        type SourceReader = unsafe extern "system" fn(
            PCWSTR,
            *mut std::ffi::c_void,
            *mut *mut std::ffi::c_void,
        ) -> HRESULT;
        static API: OnceLock<Option<(Startup, Shutdown, SourceReader)>> = OnceLock::new();

        fn codec(subtype: GUID) -> Option<String> {
            let names = [
                (MFVideoFormat_H264, "H.264 / AVC"),
                (MFVideoFormat_HEVC, "H.265 / HEVC"),
                (MFVideoFormat_AV1, "AV1"),
                (MFVideoFormat_VP80, "VP8"),
                (MFVideoFormat_VP90, "VP9"),
                (MFVideoFormat_MJPG, "Motion JPEG"),
                (MFVideoFormat_MPEG2, "MPEG-2"),
                (MFAudioFormat_AAC, "AAC"),
                (MFAudioFormat_MP3, "MP3"),
                (MFAudioFormat_PCM, "PCM"),
                (MFAudioFormat_Float, "PCM（浮点）"),
                (MFAudioFormat_FLAC, "FLAC"),
                (MFAudioFormat_Opus, "Opus"),
            ];
            if let Some((_, name)) = names.into_iter().find(|(id, _)| *id == subtype) {
                return Some(name.into());
            }
            let code = subtype.data1.to_le_bytes();
            (subtype.data2 == 0
                && subtype.data3 == 0x10
                && code
                    .iter()
                    .all(|byte| byte.is_ascii_graphic() || *byte == b' '))
            .then(|| String::from_utf8_lossy(&code).trim().to_owned())
        }

        let _apartment = crate::native::UiApartment::new().ok()?;
        let &(startup, shutdown, read) = API
            .get_or_init(|| unsafe {
                let platform =
                    LoadLibraryExW(w!("mfplat.dll"), None, LOAD_LIBRARY_SEARCH_SYSTEM32).ok()?;
                let reader =
                    LoadLibraryExW(w!("mfreadwrite.dll"), None, LOAD_LIBRARY_SEARCH_SYSTEM32)
                        .ok()?;
                Some((
                    std::mem::transmute::<_, Startup>(GetProcAddress(platform, s!("MFStartup"))?),
                    std::mem::transmute::<_, Shutdown>(GetProcAddress(platform, s!("MFShutdown"))?),
                    std::mem::transmute::<_, SourceReader>(GetProcAddress(
                        reader,
                        s!("MFCreateSourceReaderFromURL"),
                    )?),
                ))
            })
            .as_ref()?;
        unsafe {
            startup(MF_VERSION, MFSTARTUP_LITE).ok().ok()?;
        }
        struct Platform(Shutdown);
        impl Drop for Platform {
            fn drop(&mut self) {
                unsafe {
                    let _ = (self.0)();
                }
            }
        }
        let _platform = Platform(shutdown);
        let container = path
            .extension()
            .map(|ext| ext.to_string_lossy().to_uppercase());
        let path = crate::transfer::wide_path(path);
        let mut raw = std::ptr::null_mut();
        unsafe {
            read(PCWSTR(path.as_ptr()), std::ptr::null_mut(), &mut raw)
                .ok()
                .ok()?;
        }
        if raw.is_null() {
            return None;
        }
        let source = unsafe { IMFSourceReader::from_raw(raw) };
        let video =
            unsafe { source.GetNativeMediaType(MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32, 0) }
                .ok()?;
        let audio =
            unsafe { source.GetNativeMediaType(MF_SOURCE_READER_FIRST_AUDIO_STREAM.0 as u32, 0) }
                .ok();
        let encoding = unsafe { video.GetGUID(&MF_MT_SUBTYPE) }
            .ok()
            .and_then(codec)
            .unwrap_or_default();
        let pair = |key: &GUID| {
            unsafe { video.GetUINT64(key) }
                .ok()
                .map(|packed| ((packed >> 32) as u32, packed as u32))
                .filter(|(a, b)| *a > 0 && *b > 0)
        };
        let duration_ms = unsafe {
            source.GetPresentationAttribute(MF_SOURCE_READER_MEDIASOURCE.0 as u32, &MF_PD_DURATION)
        }
        .ok()
        .map(seconds)
        .filter(|seconds| *seconds > 0.0)
        .map(|seconds| (f64::from(seconds) * 1000.0).round() as i64);
        let dimensions = pair(&MF_MT_FRAME_SIZE);
        let duration = duration_ms.map(|millis| {
            format!(
                "{:02}:{:02}:{:02}.{:03}",
                millis / 3_600_000,
                millis / 60_000 % 60,
                millis / 1_000 % 60,
                millis % 1_000
            )
        });
        let audio_value = |key: &GUID| {
            unsafe { audio.as_ref()?.GetUINT32(key) }
                .ok()
                .filter(|n| *n > 0)
        };
        let rows = [
            ("封装格式", container),
            ("时长", duration),
            (
                "分辨率",
                dimensions.map(|(width, height)| format!("{width} × {height}")),
            ),
            (
                "帧率",
                pair(&MF_MT_FRAME_RATE).map(|(frames, period)| {
                    format!("{:.2} fps", f64::from(frames) / f64::from(period))
                }),
            ),
            (
                "视频码率",
                unsafe { video.GetUINT32(&MF_MT_AVG_BITRATE) }
                    .ok()
                    .filter(|rate| *rate > 0)
                    .map(|rate| format!("{:.0} kb/s", f64::from(rate) / 1000.0)),
            ),
            (
                "音频编码",
                audio
                    .as_ref()
                    .and_then(|track| unsafe { track.GetGUID(&MF_MT_SUBTYPE) }.ok())
                    .and_then(codec),
            ),
            (
                "音频声道",
                audio_value(&MF_MT_AUDIO_NUM_CHANNELS).map(|count| count.to_string()),
            ),
            (
                "采样率",
                audio_value(&MF_MT_AUDIO_SAMPLES_PER_SECOND).map(|rate| format!("{rate} Hz")),
            ),
            (
                "音频码率",
                audio_value(&MF_MT_AUDIO_AVG_BYTES_PER_SECOND)
                    .map(|rate| format!("{:.0} kb/s", f64::from(rate) * 0.008)),
            ),
        ];
        let summary = rows
            .into_iter()
            .filter_map(|(label, value)| value.map(|value| format!("{label}  {value}")))
            .collect::<Vec<_>>()
            .join("\n");
        Some(super::VideoMetadata { encoding, summary, dimensions, duration_ms })
    }

    #[implement(IMFPMediaPlayerCallback)]
    struct MediaEvents(Arc<PlaybackStatus>);

    #[derive(Default)]
    struct PlaybackStatus {
        error: AtomicI32,
        ready: AtomicBool,
    }

    // MFPlay supplies the complete event structure, with its header at offset zero.
    unsafe fn handle_media_event(event: *const MFP_EVENT_HEADER) -> windows::core::Result<bool> {
        let Some(header) = (unsafe { event.as_ref() }) else { return Ok(false) };
        header.hrEvent.ok()?;
        match header.eEventType {
            MFP_EVENT_TYPE_MEDIAITEM_CREATED => unsafe {
                let event = &*event.cast::<MFP_MEDIAITEM_CREATED_EVENT>();
                let item = event.pMediaItem.as_ref().ok_or_else(|| {
                    windows::core::Error::from_hresult(MF_E_INVALIDMEDIATYPE)
                })?;
                let mut selected = BOOL(0);
                item.HasVideo(None, Some(&mut selected))?;
                if !selected.as_bool() {
                    return Err(windows::core::Error::from_hresult(MF_E_INVALIDMEDIATYPE));
                }
                if let Some(player) = header.pMediaPlayer.as_ref() {
                    player.SetMediaItem(item)?;
                }
            },
            MFP_EVENT_TYPE_MEDIAITEM_SET => unsafe {
                if let Some(player) = header.pMediaPlayer.as_ref() {
                    player.Play()?;
                }
            },
            _ => {}
        }
        Ok(header.eEventType == MFP_EVENT_TYPE_PLAY)
    }

    impl IMFPMediaPlayerCallback_Impl for MediaEvents_Impl {
        fn OnMediaPlayerEvent(&self, event: *const MFP_EVENT_HEADER) {
            match unsafe { handle_media_event(event) } {
                Ok(true) => self.0.ready.store(true, Ordering::Release),
                Ok(false) => {}
                Err(error) => self.0.error.store(error.code().0, Ordering::Release),
            }
        }
    }

    pub struct Player {
        window: HWND,
        player: Box<IMFPMediaPlayer>,
        status: Arc<PlaybackStatus>,
        open_deadline: Instant,
        rect: [i32; 4],
        next_poll: Instant,
        hidden: bool,
    }

    unsafe extern "system" fn video_window(
        hwnd: HWND,
        message: u32,
        wparam: WPARAM,
        lparam: LPARAM,
        _: usize,
        reference: usize,
    ) -> LRESULT {
        if message == WM_PAINT {
            let mut paint = PAINTSTRUCT::default();
            unsafe {
                BeginPaint(hwnd, &mut paint);
                let player = &*(reference as *const IMFPMediaPlayer);
                let _ = player.UpdateVideo();
                let _ = EndPaint(hwnd, &paint);
            }
            return LRESULT(0);
        }
        unsafe { DefSubclassProc(hwnd, message, wparam, lparam) }
    }

    fn seconds(mut value: PROPVARIANT) -> f32 {
        unsafe {
            let result = PropVariantToInt64(&value).unwrap_or(0) as f32 / 10_000_000.0;
            let _ = PropVariantClear(&mut value);
            result
        }
    }

    pub fn thumbnail(path: &Path, px: u32) -> Option<gimage_core::RgbaImage> {
        use windows::Win32::{
            Foundation::SIZE,
            Graphics::Gdi::*,
            UI::Shell::{
                IShellItemImageFactory, SHCreateItemFromParsingName, SIIGBF_THUMBNAILONLY,
            },
        };
        let _apartment = crate::native::UiApartment::new().ok()?;
        let path = crate::transfer::wide_path(path);
        unsafe {
            let factory: IShellItemImageFactory =
                SHCreateItemFromParsingName(PCWSTR(path.as_ptr()), None).ok()?;
            let bitmap = factory
                .GetImage(
                    SIZE {
                        cx: px as i32,
                        cy: px as i32,
                    },
                    SIIGBF_THUMBNAILONLY,
                )
                .ok()?;
            let object = HGDIOBJ(bitmap.0);
            let mut info = BITMAP::default();
            let result = if GetObjectW(
                object,
                std::mem::size_of::<BITMAP>() as i32,
                Some((&mut info as *mut BITMAP).cast()),
            ) != 0
                && (1..=4096).contains(&info.bmWidth)
                && (1..=4096).contains(&info.bmHeight)
            {
                let width = info.bmWidth as u32;
                let height = info.bmHeight as u32;
                let mut pixels = vec![0u8; width as usize * height as usize * 4];
                let mut format = BITMAPINFO {
                    bmiHeader: BITMAPINFOHEADER {
                        biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                        biWidth: info.bmWidth,
                        biHeight: -info.bmHeight,
                        biPlanes: 1,
                        biBitCount: 32,
                        biCompression: BI_RGB.0,
                        ..Default::default()
                    },
                    ..Default::default()
                };
                let dc = GetDC(None);
                let lines = GetDIBits(
                    dc,
                    bitmap,
                    0,
                    height,
                    Some(pixels.as_mut_ptr().cast()),
                    &mut format,
                    DIB_RGB_COLORS,
                );
                ReleaseDC(None, dc);
                (lines == info.bmHeight).then(|| {
                    for pixel in pixels.chunks_exact_mut(4) {
                        pixel.swap(0, 2);
                        pixel[3] = 255;
                    }
                    gimage_core::RgbaImage::new(width, height, pixels)
                })
            } else {
                None
            };
            let _ = DeleteObject(object);
            result
        }
    }

    impl Player {
        pub fn open(window: &slint::Window, path: &Path) -> Result<Self, String> {
            let run = || -> anyhow::Result<Self> {
                let create_player = create_player_entry()?;
                let parent = crate::transfer::window_hwnd(window)
                    .ok_or_else(|| anyhow::anyhow!("无法连接到播放窗口"))?;
                let child = unsafe {
                    CreateWindowExW(
                        WINDOW_EX_STYLE(0),
                        w!("STATIC"),
                        PCWSTR::null(),
                        WS_CHILD | WS_DISABLED,
                        0,
                        0,
                        1,
                        1,
                        Some(parent),
                        None,
                        None,
                        None,
                    )?
                };
                let status = Arc::new(PlaybackStatus::default());
                let events: IMFPMediaPlayerCallback = MediaEvents(status.clone()).into();
                let mut player: Option<IMFPMediaPlayer> = None;
                let loaded = unsafe {
                    create_player(
                        PCWSTR::null(),
                        false.into(),
                        MFP_CREATION_OPTIONS(0),
                        events.as_raw(),
                        child,
                        (&mut player as *mut Option<IMFPMediaPlayer>).cast(),
                    )
                    .ok()
                };
                match (loaded, player) {
                    (Ok(()), Some(player)) => {
                        let player = Box::new(player);
                        let _ = unsafe {
                            SetWindowSubclass(
                                child,
                                Some(video_window),
                                1,
                                (&*player as *const IMFPMediaPlayer) as usize,
                            )
                        };
                        let player = Self {
                            window: child,
                            player,
                            status,
                            open_deadline: Instant::now() + Duration::from_secs(15),
                            rect: [0; 4],
                            next_poll: Instant::now(),
                            hidden: true,
                        };
                        let path = crate::transfer::wide_path(path);
                        unsafe {
                            player.player.CreateMediaItemFromURL(PCWSTR(path.as_ptr()), false, 0, None)?;
                        }
                        Ok(player)
                    }
                    (result, _) => {
                        let _ = unsafe { DestroyWindow(child) };
                        result?;
                        anyhow::bail!("无法创建播放组件")
                    }
                }
            };
            run().map_err(|error| error.to_string())
        }

        pub fn update(&mut self, app: &crate::App<'_>, scale: f32) -> Result<(), String> {
            HRESULT(self.status.error.load(Ordering::Acquire))
                .ok()
                .map_err(|error| error.to_string())?;
            if !self.status.ready.load(Ordering::Acquire) {
                return if Instant::now() >= self.open_deadline {
                    Err("视频加载超时".into())
                } else {
                    Ok(())
                };
            }
            if app.get_preview_loading() {
                app.set_preview_loading(false);
            }
            let rect = [
                app.get_video_x(),
                app.get_video_y(),
                app.get_video_width(),
                app.get_video_height(),
            ]
            .map(|value| (value * scale).round() as i32);
            let hidden = rect[2] <= 1
                || rect[3] <= 1
                || app.get_transfer_open()
                || app.get_confirm_open()
                || app.get_export_open()
                || app.get_toolbar_menu_open()
                || app.get_video_menu_open();
            unsafe {
                if hidden {
                    if !self.hidden {
                        let _ = ShowWindow(self.window, SW_HIDE);
                    }
                } else if self.hidden || rect != self.rect {
                    let _ = SetWindowPos(
                        self.window,
                        None,
                        rect[0],
                        rect[1],
                        rect[2],
                        rect[3],
                        SWP_NOZORDER | SWP_NOACTIVATE | SWP_SHOWWINDOW,
                    );
                    let _ = self.player.UpdateVideo();
                }
                self.rect = rect;
                self.hidden = hidden;
                if Instant::now() >= self.next_poll {
                    self.next_poll = Instant::now() + Duration::from_millis(100);
                    if let Ok(state) = self.player.GetState() {
                        app.set_video_playing(state == MFP_MEDIAPLAYER_STATE_PLAYING);
                    }
                    if let Ok(value) = self.player.GetDuration(&MFP_POSITIONTYPE_100NS) {
                        app.set_video_duration(seconds(value));
                    }
                    if let Ok(value) = self.player.GetPosition(&MFP_POSITIONTYPE_100NS) {
                        app.set_video_time(seconds(value));
                    }
                }
            }
            Ok(())
        }

        pub fn command(&self, command: &str, value: f32) -> Result<(), String> {
            if !self.status.ready.load(Ordering::Acquire) {
                return Ok(());
            }
            let run = || unsafe {
                match command {
                    "toggle" if self.player.GetState()? == MFP_MEDIAPLAYER_STATE_PLAYING => {
                        self.player.Pause()
                    }
                    "toggle" => self.player.Play(),
                    "seek" if value.is_finite() && value >= 0.0 => {
                        let mut position = PROPVARIANT::default();
                        let variant = &mut *position.Anonymous.Anonymous;
                        variant.vt = VT_I8;
                        variant.Anonymous.hVal = (value * 10_000_000.0) as i64;
                        self.player.SetPosition(&MFP_POSITIONTYPE_100NS, &position)
                    }
                    _ => Ok(()),
                }
            };
            run().map_err(|error| format!("播放操作失败：{error}"))
        }
    }

    impl Drop for Player {
        fn drop(&mut self) {
            unsafe {
                let _ = RemoveWindowSubclass(self.window, Some(video_window), 1);
                let _ = self.player.Shutdown();
                let _ = DestroyWindow(self.window);
            }
        }
    }
}

#[cfg(windows)]
pub use win::{Player, metadata, thumbnail};

#[cfg(target_os = "macos")]
pub use crate::macos::{Player, metadata, thumbnail};

#[cfg(not(any(windows, target_os = "macos")))]
pub fn metadata(_: &std::path::Path) -> Option<VideoMetadata> {
    None
}

#[cfg(not(any(windows, target_os = "macos")))]
pub fn thumbnail(_: &std::path::Path, _: u32) -> Option<gimage_core::RgbaImage> {
    None
}

#[cfg(not(any(windows, target_os = "macos")))]
pub struct Player;

#[cfg(not(any(windows, target_os = "macos")))]
impl Player {
    pub fn open(_: &slint::Window, _: &std::path::Path) -> Result<Self, String> {
        Err("内置视频播放需要 Windows。".into())
    }

    pub fn update(&mut self, _: &crate::App<'_>, _: f32) -> Result<(), String> {
        Ok(())
    }
    pub fn command(&self, _: &str, _: f32) -> Result<(), String> {
        Ok(())
    }
}


#[cfg(all(test, windows))]
mod tests {
    #[test]
    fn reads_native_video_and_audio_metadata() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("video.mp4");
        std::fs::write(&path, include_bytes!("../tests/fixtures/probe-av.mp4")).unwrap();
        let details = super::metadata(&path).expect("Media Foundation must read the test MP4");
        assert_eq!(details.encoding, "H.264 / AVC");
        assert_eq!(details.dimensions, Some((64, 32)));
        assert!(details.duration_ms.is_some_and(|duration| duration > 0));
        for text in ["MP4", "64 × 32", "25.00 fps", "AAC", "44100 Hz"] {
            assert!(details.summary.contains(text), "missing {text}: {}", details.summary);
        }
    }
}
