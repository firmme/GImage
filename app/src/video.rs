#[cfg(windows)]
mod win {
    use std::path::Path;
    use std::sync::{
        Arc, OnceLock,
        atomic::{AtomicI32, Ordering},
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

    #[implement(IMFPMediaPlayerCallback)]
    struct MediaEvents(Arc<AtomicI32>);

    impl IMFPMediaPlayerCallback_Impl for MediaEvents_Impl {
        fn OnMediaPlayerEvent(&self, header: *const MFP_EVENT_HEADER) {
            if let Some(header) = unsafe { header.as_ref() }
                && header.hrEvent.is_err()
            {
                self.0.store(header.hrEvent.0, Ordering::Release);
            }
        }
    }

    pub struct Player {
        window: HWND,
        player: Box<IMFPMediaPlayer>,
        error: Arc<AtomicI32>,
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
                let error = Arc::new(AtomicI32::new(0));
                let events: IMFPMediaPlayerCallback = MediaEvents(error.clone()).into();
                let path = crate::transfer::wide_path(path);
                let mut player: Option<IMFPMediaPlayer> = None;
                let loaded = unsafe {
                    create_player(
                        PCWSTR(path.as_ptr()),
                        true.into(),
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
                        Ok(Self {
                            window: child,
                            player,
                            error,
                            rect: [0; 4],
                            next_poll: Instant::now(),
                            hidden: true,
                        })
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
            HRESULT(self.error.load(Ordering::Acquire))
                .ok()
                .map_err(|error| error.to_string())?;
            let rect = [
                app.get_video_x(),
                app.get_video_y(),
                app.get_video_width(),
                app.get_video_height(),
            ]
            .map(|value| (value * scale).round() as i32);
            let hidden = rect[2] <= 1 || rect[3] <= 1 || app.get_confirm_open()
                || app.get_export_open() || app.get_toolbar_menu_open();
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
pub use win::{Player, thumbnail};

#[cfg(not(windows))]
pub fn thumbnail(_: &std::path::Path, _: u32) -> Option<gimage_core::RgbaImage> {
    None
}

#[cfg(not(windows))]
pub struct Player;

#[cfg(not(windows))]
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
