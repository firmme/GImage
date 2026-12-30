use super::*;

impl UiState {
    pub(super) fn fill_settings(app: &App<'_>, settings: &Settings) {
        app.set_settings_dark(matches!(settings.theme, gimage_core::Theme::Dark));
        app.set_settings_thumb_px(settings.thumbnail_px as i32);
        app.set_settings_concurrency(settings.concurrency as i32);
        app.set_settings_mem_mb(settings.memory_cache_mb as i32);
        app.set_settings_disk_mb(settings.disk_cache_mb as i32);
        app.set_settings_external_drop(settings.external_drop_action.index());
        app.set_settings_preview_zoom(settings.preview_zoom_mode.index());
        app.set_settings_preview_legacy_touchpad(settings.preview_legacy_touchpad);
        app.set_settings_recursive(settings.recursive_scan);
        app.set_settings_hidden(settings.include_hidden);
        app.set_settings_low_power(settings.low_power);
        app.set_settings_check_updates(settings.check_updates_on_startup);
        app.set_settings_clipboard_path_previews(settings.clipboard_path_previews);
        app.set_settings_explorer_menu(settings.explorer_menu_enabled);
        let [browse, convert, rename] = settings.file_menu_positions.map(i32::from);
        app.set_settings_context_browse(browse);
        app.set_settings_context_convert(convert);
        app.set_settings_context_rename(rename);
    }

    pub(super) fn engine_detail(caps: &gimage_core::CodecCapabilities) -> String {
        format!(
            "图像引擎：{} {}\n可读：{}\n可写：{}\n编辑、导出按单帧处理：{}\n预览可播放 GIF、动态 WebP 和 APNG",
            caps.engine_name,
            caps.engine_version,
            caps.readable
                .iter()
                .map(|f| f.label())
                .collect::<Vec<_>>()
                .join(" / "),
            caps.writable
                .iter()
                .map(|f| f.label())
                .collect::<Vec<_>>()
                .join(" / "),
            caps.single_frame_only
                .iter()
                .map(|f| f.label())
                .collect::<Vec<_>>()
                .join(" / ")
        )
    }

    pub(super) fn settings_apply(&mut self) {
        let app = self.app();
        let draft = self
            .settings_window
            .as_ref()
            .map(|window| window.global::<App>())
            .unwrap_or_else(|| self.ui.global::<App>());
        let previous = self.core.settings_snapshot();
        let mut settings = previous.clone();
        settings.theme = if draft.get_settings_dark() {
            gimage_core::Theme::Dark
        } else {
            gimage_core::Theme::Light
        };
        settings.thumbnail_px = draft.get_settings_thumb_px().max(1) as u32;
        if !Settings::THUMBNAIL_SIZES.contains(&settings.thumbnail_px) {
            settings.thumbnail_px = 320;
        }
        settings.concurrency = draft.get_settings_concurrency().max(1) as u32;
        settings.memory_cache_mb = draft.get_settings_mem_mb().max(16) as u32;
        settings.disk_cache_mb = draft.get_settings_disk_mb().max(32) as u32;
        settings.external_drop_action =
            gimage_core::settings::ExternalDropAction::from_index(draft.get_settings_external_drop());
        settings.preview_zoom_mode =
            gimage_core::settings::PreviewZoomMode::from_index(draft.get_settings_preview_zoom());
        settings.preview_legacy_touchpad = draft.get_settings_preview_legacy_touchpad();
        settings.recursive_scan = draft.get_settings_recursive();
        settings.include_hidden = draft.get_settings_hidden();
        settings.low_power = draft.get_settings_low_power();
        settings.check_updates_on_startup = draft.get_settings_check_updates();
        settings.clipboard_path_previews = draft.get_settings_clipboard_path_previews();
        settings.file_menu_positions = [
            draft.get_settings_context_browse(),
            draft.get_settings_context_convert(),
            draft.get_settings_context_rename(),
        ]
        .map(|position| position.clamp(0, 2) as u8);
        settings.explorer_menu_enabled = draft.get_settings_explorer_menu();
        let settings = settings.normalized();
        let update_explorer_menu = cfg!(windows)
            && (settings.explorer_menu_enabled != previous.explorer_menu_enabled
                || (settings.explorer_menu_enabled
                    && settings.file_menu_positions != previous.file_menu_positions));
        if update_explorer_menu
            && let Err(error) =
                crate::native::explorer_menu(settings.explorer_menu_enabled, settings.file_menu_positions)
        {
            tracing::warn!(%error, "could not update Explorer context menu");
            let _ = crate::native::explorer_menu(
                previous.explorer_menu_enabled,
                previous.file_menu_positions,
            );
            Self::fill_settings(&draft, &previous);
            self.update_toast(format!("无法更新资源管理器菜单：{error}"), true);
            return;
        }
        if let Err(error) = settings.save(&gimage_core::paths::settings_path()) {
            if update_explorer_menu {
                let _ = crate::native::explorer_menu(
                    previous.explorer_menu_enabled,
                    previous.file_menu_positions,
                );
            }
            Self::fill_settings(&draft, &previous);
            self.update_toast(format!("保存设置失败：{error}"), true);
            return;
        }
        self.core.update_settings(settings.clone());

        let theme = self.ui.global::<Theme>();
        let [browse, convert, rename] = settings.file_menu_positions.map(i32::from);
        app.set_context_browse(browse);
        app.set_context_convert(convert);
        app.set_context_rename(rename);
        app.set_settings_external_drop(settings.external_drop_action.index());
        app.set_settings_preview_zoom(settings.preview_zoom_mode.index());
        app.set_settings_preview_legacy_touchpad(settings.preview_legacy_touchpad);
        app.set_settings_clipboard_path_previews(settings.clipboard_path_previews);
        app.set_scan_depth_limit(i32::from(settings.effective_browser_depth()));
        theme.set_dark(matches!(settings.theme, gimage_core::Theme::Dark));
        theme.set_low_power(settings.low_power);
        self.core
            .cache
            .set_memory_budget(settings.thumbnail_memory_bytes());
        if settings.disk_cache_mb != previous.disk_cache_mb {
            self.maintain_cache(false);
        }
        if !settings.clipboard_path_previews {
            self.clear_clipboard_previews();
        }
        if settings.thumbnail_px != previous.thumbnail_px {
            self.reset_thumbnails();
        }
        if settings.include_hidden != previous.include_hidden {
            self.rebuild_library();
            self.configure_inbox();
            self.refresh();
        } else if settings.effective_scan_depth() != previous.effective_scan_depth() {
            self.query_view();
        }
        self.sync_settings_window();
    }

    fn refresh_settings_stats(&mut self) {
        let core = Arc::clone(&self.core);
        let _ = std::thread::Builder::new()
            .name("gimage-settings-stats".into())
            .spawn(move || {
                let cache = actions::cache_stats_text(&core);
                let stats = core
                    .read_catalog()
                    .db_stats()
                    .map(|stats| {
                        format!(
                            "{} 张图片 · {} 个文件夹 · {} 收藏\n数据库 {}（含索引）",
                            stats.images,
                            stats.folders,
                            stats.favorites,
                            size_text(stats.db_bytes)
                        )
                    })
                    .unwrap_or_else(|error| format!("索引不可用：{error}"));
                let engine = Self::engine_detail(&core.capabilities);
                core.emit(AppEvent::SettingsStats {
                    cache,
                    catalog: stats,
                    engine,
                });
            });
    }

    pub(super) fn show_settings(&mut self) {
        if self.settings_window.is_none() {
            let window = match SettingsWindow::new() {
                Ok(window) => window,
                Err(error) => {
                    self.toast(format!("无法打开设置：{error}"), true);
                    return;
                }
            };
            let app = window.global::<App>();
            app.set_macos(cfg!(target_os = "macos"));
            app.set_windows(cfg!(windows));
            app.set_updater_available(updater::available());
            let weak = window.as_weak();
            let main = self.ui.as_weak();
            window.on_dismiss(move || {
                if let Some(window) = weak.upgrade() {
                    let _ = window.hide();
                }
                if let Some(main) = main.upgrade() {
                    let app = main.global::<App>();
                    app.set_confirm_in_settings(false);
                    app.set_toast_in_settings(false);
                }
            });
            let main = self.ui.as_weak();
            window.window().on_close_requested(move || {
                if let Some(main) = main.upgrade() {
                    let app = main.global::<App>();
                    app.set_confirm_in_settings(false);
                    app.set_toast_in_settings(false);
                }
                slint::CloseRequestResponse::HideWindow
            });
            macro_rules! forward {
                ($on:ident, $invoke:ident $(, $argument:ident)*) => {{
                    let main = self.ui.as_weak();
                    app.$on(move |$($argument),*| {
                        if let Some(main) = main.upgrade() {
                            main.global::<App>().$invoke($($argument),*);
                        }
                    });
                }};
            }
            forward!(on_settings_apply, invoke_settings_apply);
            forward!(on_cache_clear, invoke_cache_clear);
            forward!(on_check_updates, invoke_check_updates);
            forward!(on_open_data_folder, invoke_open_data_folder);
            forward!(on_add_library, invoke_add_library);
            forward!(on_add_watch_directory, invoke_add_watch_directory);
            forward!(on_remove_watch_directory, invoke_remove_watch_directory, path);
            forward!(on_set_watch_recursive, invoke_set_watch_recursive, path, enabled);
            forward!(on_remove_library, invoke_remove_library, path);
            forward!(on_folder_action, invoke_folder_action, path, action);
            forward!(on_theme_toggled, invoke_theme_toggled, dark);
            forward!(on_confirm_accepted, invoke_confirm_accepted);
            forward!(on_confirm_discarded, invoke_confirm_discarded);
            forward!(on_confirm_canceled, invoke_confirm_canceled);
            use slint::winit_030::{EventResult, WinitWindowAccessor};
            let weak = window.as_weak();
            let size_timer = slint::Timer::default();
            window.window().on_winit_window_event(move |_, event| {
                if let Some(window) = weak.upgrade() {
                    crate::native::guard_size(
                        &window,
                        &size_timer,
                        event,
                        (window.get_minimum_w(), window.get_minimum_h()),
                    );
                }
                EventResult::Propagate
            });
            self.settings_window = Some(window);
        }
        let window = self.settings_window.as_ref().unwrap();
        if !window.window().is_visible() {
            let app = window.global::<App>();
            let settings = self.core.settings_snapshot();
            Self::fill_settings(&app, &settings);
        }
        if let Err(error) = window.show() {
            self.toast(format!("无法显示设置：{error}"), true);
        } else {
            use slint::winit_030::WinitWindowAccessor;
            crate::native::set_window_shadow(window.window(), true);
            window.window().set_minimized(false);
            let _ = window.window().with_winit_window(|native| native.focus_window());
            self.sync_settings_window();
            self.refresh_settings_stats();
        }
    }

    pub fn sync_settings_window(&self) {
        let source = self.ui.global::<App>();
        let Some(window) = self
            .settings_window
            .as_ref()
            .filter(|window| window.window().is_visible())
        else {
            source.set_confirm_in_settings(false);
            source.set_toast_in_settings(false);
            return;
        };
        let owns_confirm = source.get_confirm_open()
            && matches!(
                self.pending_confirm,
                Some(PendingConfirm::Update(_) | PendingConfirm::RemoveLibrary(_))
            );
        source.set_confirm_in_settings(owns_confirm);
        let settings = window.global::<App>();
        let theme = self.ui.global::<Theme>();
        let window_theme = window.global::<Theme>();
        window_theme.set_dark(theme.get_dark());
        window_theme.set_low_power(theme.get_low_power());
        window_theme.set_font(theme.get_font());
        macro_rules! sync {
            ($($get:ident => $set:ident),* $(,)?) => { $(settings.$set(source.$get());)* };
        }
        sync!(
            get_native_window_icon => set_native_window_icon,
            get_libraries => set_libraries,
            get_watch_directories => set_watch_directories,
            get_cache_stats => set_cache_stats,
            get_cache_busy => set_cache_busy,
            get_db_stats => set_db_stats,
            get_engine_detail => set_engine_detail,
            get_version_info => set_version_info,
            get_update_busy => set_update_busy,
            get_update_status => set_update_status,
            get_toast_message => set_toast_message,
            get_toast_error => set_toast_error,
            get_confirm_title => set_confirm_title,
            get_confirm_body => set_confirm_body,
            get_confirm_label => set_confirm_label,
            get_confirm_danger => set_confirm_danger,
            get_confirm_discard => set_confirm_discard,
        );
        settings.set_confirm_open(owns_confirm);
    }

    pub(super) fn maintain_cache(&self, clear: bool) {
        let app = self.ui.global::<App>();
        if app.get_cache_busy() {
            return;
        }
        let core = Arc::clone(&self.core);
        let budget = core.settings.read().disk_cache_bytes();
        app.set_cache_busy(true);
        self.sync_settings_window();
        let started = std::thread::Builder::new()
            .name("gimage-cache-maintenance".into())
            .spawn(move || {
                let result = if clear {
                    core.cache.clear()
                } else {
                    core.cache.set_disk_budget(budget).map(|_| ())
                }
                .map(|_| actions::cache_stats_text(&core))
                .map_err(|err| err.to_string());
                core.emit(AppEvent::CacheMaintained {
                    cleared: clear,
                    budget,
                    result,
                });
            });
        if let Err(error) = started {
            self.core.emit(AppEvent::CacheMaintained {
                cleared: clear,
                budget,
                result: Err(error.to_string()),
            });
        }
    }

    pub(super) fn set_theme(&mut self, dark: bool) {
        self.ui.global::<Theme>().set_dark(dark);
        if let Some(window) = &self.settings_window {
            window.global::<App>().set_settings_dark(dark);
        }
        let mut settings = self.core.settings_snapshot();
        settings.theme = if dark {
            gimage_core::Theme::Dark
        } else {
            gimage_core::Theme::Light
        };
        self.core.update_settings(settings.clone());
        let _ = settings.save(&gimage_core::paths::settings_path());
    }

    pub(super) fn open_data_folder(&mut self) {
        let dir = self.core.data_dir().to_path_buf();
        let _ = gimage_core::paths::ensure_dir(&dir);
        reveal_in_explorer(&dir);
    }
}
