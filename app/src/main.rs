#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

mod actions;
mod batch;
mod core;
mod events;
mod folder_watch;
mod intake_watch;
mod file_history;
mod marks;
mod native;
#[cfg(target_os = "macos")]
mod macos;
mod animated_preview;
mod preview_buffer;
mod search_index;
mod task_journal;
mod thumbnails;
mod updater;
mod transfer;
mod video;
mod ui;
mod util;

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use gimage_cache::ThumbnailCache;
use gimage_catalog::Catalog;
use gimage_core::{EngineOptions, Settings, paths};
use gimage_engine::RustImageEngine;
use slint::ComponentHandle;

use crate::core::AppCore;

slint::include_modules!();

#[cfg(all(test, debug_assertions))]
mod ui_tests;

fn init_logging() {
    use tracing_subscriber::EnvFilter;
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info"));
    let _ = tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_target(false)
        .try_init();
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    util::init_local_offset();
    #[cfg(target_os = "macos")]
    if let Some(result) = updater::apply_from_args() {
        return result.map_err(Into::into);
    }
    init_logging();
    tracing::info!("starting GImage");
    #[cfg(windows)]
    let _apartment = native::UiApartment::new()?;
    #[cfg(all(windows, target_env = "msvc"))]
    if std::env::var_os("SLINT_BACKEND").is_none() {
        slint::BackendSelector::new()
            .backend_name("winit".into())
            .renderer_name("skia".into())
            .select()?;
    }

    let settings_path = paths::settings_path();
    let (settings, settings_warning) = Settings::load_or_default(&settings_path);
    paths::ensure_dir(&paths::app_data_dir())?;
    paths::ensure_dir(&paths::thumbnail_cache_dir())?;
    paths::ensure_dir(&paths::log_dir())?;

    let db_path = paths::catalog_db_path();
    let (catalog, catalog_reader) = match Catalog::open(&db_path) {
        Ok(catalog) => {
            let reader = Catalog::open_reader(&db_path)
                .map_err(|error| tracing::warn!(%error, "could not open read-only catalog connection"))
                .ok();
            (catalog, reader)
        }
        Err(error) => {
            tracing::error!(%error, "failed to open catalog, using in-memory index");
            (Catalog::open_in_memory()?, None)
        }
    };

    let engine = Arc::new(RustImageEngine::new(EngineOptions {
        max_decode_pixels: settings.max_decode_pixels,
    }));
    let cache = Arc::new(ThumbnailCache::new(
        paths::thumbnail_cache_dir(),
        settings.thumbnail_memory_bytes(),
    )?);
    {
        let cache = Arc::clone(&cache);
        let disk_budget = settings.disk_cache_bytes();
        let _ = std::thread::Builder::new()
            .name("gimage-cache-prune".into())
            .spawn(move || {
                if let Ok(freed) = cache.set_disk_budget(disk_budget)
                    && freed > 0
                {
                    tracing::info!(freed, "pruned thumbnail cache");
                }
            });
    }

    let (event_tx, event_rx) = crossbeam_channel::unbounded::<events::AppEvent>();
    let thumb_workers = settings.concurrency.clamp(2, 6) as usize;
    let (thumb_tx, thumb_rx) = crossbeam_channel::bounded::<()>(thumb_workers);
    let (render_tx, render_rx) = crossbeam_channel::unbounded();
    let (probe_tx, probe_rx) = crossbeam_channel::unbounded::<(i64, std::path::PathBuf)>();

    let mut core = AppCore::new(
        engine,
        cache,
        catalog,
        settings.clone(),
        event_tx,
        event_rx,
        thumb_tx,
        render_tx,
        probe_tx,
        paths::app_data_dir(),
    );
    if let Some(reader) = catalog_reader {
        core = core.with_catalog_reader(reader);
    }
    let core = Arc::new(core);
    core.restore_interrupted_tasks();

    let ui = MainWindow::new()?;
    native::set_owner(ui.window());
    {
        let app = ui.global::<App>();
        app.set_browser_left_width(f32::from(settings.browser_sidebar_widths[0]));
        app.set_browser_right_width(f32::from(settings.browser_sidebar_widths[1]));
        let [recent, inbox, library, formats] = settings.browser_sidebar_collapsed;
        app.set_recent_collapsed(recent);
        app.set_inbox_collapsed(inbox);
        app.set_library_collapsed(library);
        app.set_formats_collapsed(formats);
    }
    #[cfg(target_os = "macos")]
    macos::register_file_open();
    {
        let weak = ui.as_weak();
        ui.on_minimize_window(move || {
            if let Some(ui) = weak.upgrade() {
                ui.window().set_minimized(true);
            }
        });
    }
    {
        let weak = ui.as_weak();
        #[cfg(windows)]
        let restore_maximized = std::cell::Cell::new(false);
        ui.on_toggle_fullscreen(move || {
            if let Some(ui) = weak.upgrade() {
                let fullscreen = !ui.window().is_fullscreen();
                let app = ui.global::<App>();
                #[cfg(windows)]
                {
                    if fullscreen {
                        // Winit retains the maximized flag and saved work-area
                        // placement when entering borderless fullscreen. Restore
                        // before applying the fullscreen window style, then
                        // restore the previous state after exiting.
                        let was_maximized = ui.window().is_maximized();
                        restore_maximized.set(was_maximized);
                        if was_maximized {
                            ui.window().set_maximized(false);
                            ui.set_window_maximized(false);
                        }
                        native::set_window_shadow(ui.window(), false);
                        ui.window().set_fullscreen(true);
                    } else {
                        ui.window().set_fullscreen(false);
                        native::set_window_shadow(ui.window(), true);
                        if restore_maximized.replace(false) {
                            ui.window().set_maximized(true);
                            ui.set_window_maximized(true);
                        }
                    }
                }
                #[cfg(not(windows))]
                {
                    ui.window().set_fullscreen(fullscreen);
                    native::set_window_shadow(ui.window(), !fullscreen);
                }
                app.set_fullscreen(fullscreen);
                app.set_preview_chrome(true);
            }
        });
    }
    {
        let weak = ui.as_weak();
        ui.on_toggle_maximize(move || {
            if let Some(ui) = weak.upgrade() {
                let maximized = !ui.window().is_maximized();
                ui.window().set_maximized(maximized);
                ui.set_window_maximized(maximized);
            }
        });
    }
    let state = Rc::new(RefCell::new(ui::UiState::new(Arc::clone(&core), &ui)));
    {
        let state = Rc::downgrade(&state);
        ui.window().on_close_requested(move || {
            use slint::CloseRequestResponse::*;
            if let Some(state) = state.upgrade()
                && let Ok(mut state) = state.try_borrow_mut()
                && state.can_exit()
            {
                return HideWindow;
            }
            KeepWindowShown
        });
    }
    let queue: ui::ActionQueue = Rc::new(RefCell::new(std::collections::VecDeque::new()));
    ui::wire(&ui, Rc::clone(&queue));
    let drag_input = ui::drop_files::wire(&ui, Rc::clone(&queue));
    let mut arguments = std::env::args_os().skip(1);
    let first = arguments.next();
    let (startup_path, workbench) = match first.as_deref().and_then(std::ffi::OsStr::to_str) {
        Some("--gimage-browse") => (arguments.next(), None),
        Some("--gimage-convert") => (arguments.next(), Some(5)),
        Some("--gimage-rename") => (arguments.next(), Some(6)),
        _ => (first, None),
    };
    {
        let mut state = state.borrow_mut();
        ui::setup_initial_library(&mut state, startup_path.map(std::path::PathBuf::from), workbench);
        state.tick();
    }

    thumbnails::spawn_thumbnail_workers(Arc::clone(&core), thumb_rx, thumb_workers);
    thumbnails::spawn_render_worker(Arc::clone(&core), render_rx);
    preview_buffer::spawn_prefetch_worker(Arc::clone(&core));
    thumbnails::spawn_probe_worker(Arc::clone(&core), probe_rx);

    // Callbacks enqueue actions (Slint can invoke them re-entrantly during model
    // updates); background workers send AppEvents. Both trigger a coalesced
    // event-loop wakeup, and a single-shot deadline timer sleeps completely
    // whenever there are no active animations, debounces, or playback timers.
    thread_local! {
        static UI_PUMP: RefCell<Option<Rc<dyn Fn()>>> = const { RefCell::new(None) };
    }
    let timer = Rc::new(slint::Timer::default());
    let pump: Rc<dyn Fn()> = {
        let core = Arc::clone(&core);
        let state = Rc::clone(&state);
        let queue = Rc::clone(&queue);
        let window = ui.as_weak();
        let drag_input = Rc::clone(&drag_input);
        let timer = Rc::clone(&timer);
        Rc::new(move || {
            if state.try_borrow_mut().is_err() {
                return;
            }
            core.clear_ui_wake();
            let mut ran_ui_action = false;
            loop {
                let action = queue.borrow_mut().pop_front();
                let Some(action) = action else { break };
                action(&mut state.borrow_mut());
                ran_ui_action = true;
            }
            let (drag, from_inbox, next_delay) = {
                let mut state = state.borrow_mut();
                state.tick();
                #[cfg(target_os = "macos")]
                {
                    state.open_system_files();
                    state.handle_macos_menu_actions();
                }
                if ran_ui_action { state.sync_settings_window(); }
                let (drag, from_inbox) = state.take_drag_paths();
                let next_delay = state.next_tick_delay(std::time::Instant::now());
                (drag, from_inbox, next_delay)
            };
            if let Some(ui) = window.upgrade() {
                let outside_drag = {
                    let mut input = drag_input.borrow_mut();
                    input.begin(&ui, drag, from_inbox);
                    input.take_external(&ui)
                };
                if let Some((paths, from_inbox)) = outside_drag {
                    ui::drop_files::drag_out(&ui, &queue, paths, from_inbox);
                }
                let app = ui.global::<App>();
                let scale = ui.window().scale_factor();
                if app.get_dpi_scale() != scale {
                    app.set_dpi_scale(scale);
                }
                let maximized = ui.window().is_maximized();
                if ui.get_window_maximized() != maximized {
                    ui.set_window_maximized(maximized);
                }
            }
            if !queue.borrow().is_empty() || core.has_pending_events() {
                core.wake_ui();
            }
            if let Some(delay) = next_delay {
                timer.start(
                    slint::TimerMode::SingleShot,
                    delay.max(Duration::from_millis(4)),
                    move || {
                        UI_PUMP.with(|cell| {
                            let pump = cell.borrow().clone();
                            if let Some(pump) = pump {
                                pump();
                            }
                        });
                    },
                );
            } else {
                timer.stop();
            }
        })
    };
    UI_PUMP.with(|cell| *cell.borrow_mut() = Some(Rc::clone(&pump)));
    let waker: Arc<dyn Fn() + Send + Sync> = Arc::new(|| {
        let _ = slint::invoke_from_event_loop(|| {
            UI_PUMP.with(|cell| {
                let pump = cell.borrow().clone();
                if let Some(pump) = pump {
                    pump();
                }
            });
        });
    });
    core.set_ui_waker(Arc::clone(&waker));
    {
        let core = Arc::clone(&core);
        ui::set_action_waker(Some(Arc::new(move || core.wake_ui())));
    }
    pump();

    if let Some(warning) = settings_warning {
        core.toast(format!("设置读取失败，已使用默认值：{warning}"), true);
    }

    #[cfg(windows)]
    {
        use slint::winit_030::{WinitWindowAccessor, winit::platform::windows::WindowExtWindows};

        let weak = ui.as_weak();
        let _ = slint::spawn_local(async move {
            if let Some(ui) = weak.upgrade()
                && let Ok(window) = ui.window().winit_window().await
            {
                window.set_undecorated_shadow(!ui.window().is_fullscreen());
            }
        });
    }
    ui.run()?;
    ui::set_action_waker(None);
    UI_PUMP.with(|cell| *cell.borrow_mut() = None);

    // Keep the preferred widths, not the space-constrained widths of a small window.
    let mut settings = state.borrow().core.settings_snapshot();
    let app = ui.global::<App>();
    settings.browser_sidebar_widths = [
        app.get_browser_left_width().round() as u16,
        app.get_browser_right_width().round() as u16,
    ];
    settings.browser_sidebar_collapsed = [
        app.get_recent_collapsed(), app.get_inbox_collapsed(),
        app.get_library_collapsed(), app.get_formats_collapsed(),
    ];
    if let Err(error) = settings.save(&settings_path) {
        tracing::warn!(%error, "failed to save settings on exit");
    }
    tracing::info!("GImage closed");
    Ok(())
}
