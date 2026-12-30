use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::ops::Range;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use gimage_core::{
    Annotation, AnnotationKind, CropRect, EditParams, ExportFormat, ExportOptions, ImageFilter, ImageFormat, ImageMeta, MarkPoint, MarkTool,
    OutputPolicy, RenameOptions, Settings, SortSpec,
};
use slint::{ComponentHandle, Model, ModelRc, VecModel};

use crate::actions;
use crate::core::{AppCore, ExportEdits, TaskItem, ThumbRequest, ThumbTarget};
use crate::events::{AppEvent, RenderKind, TaskSnapshot};
use crate::folder_watch::FolderChanges;
use crate::marks::{self, Draft};
use crate::preview_buffer::PREVIEW_EDGE;
use crate::updater;
use crate::util::*;
use crate::{App, ChildFolder, FolderRow, FormatChip, GridRow, ImageCell, MainWindow, SettingsWindow, TaskRow, Theme};

#[path = "editor.rs"]
mod editor;
#[path = "settings_ui.rs"]
mod settings_ui;
#[path = "update_ui.rs"]
mod update_ui;
#[path = "task_ui.rs"]
mod task_ui;
#[path = "conversion.rs"]
mod conversion;
use conversion::ConversionState;
#[path = "drop_files.rs"]
pub(crate) mod drop_files;
#[path = "preview_gestures.rs"]
mod preview_gestures;
#[path = "rename_page.rs"]
pub(crate) mod rename_page;
use rename_page::RenameState;
#[path = "library.rs"]
mod library;
#[path = "clipboard_preview.rs"]
pub(crate) mod clipboard_preview;
#[path = "inbox.rs"]
pub(crate) mod inbox;
#[path = "browser.rs"]
mod browser;
#[path = "search_ui.rs"]
mod search_ui;
use browser::{BrowserState, Entry, FolderCovers, PreviewState, SelectionMode};

#[derive(Clone)]
struct EditState {
    id: i64,
    params: EditParams,
    history: Vec<EditParams>,
    cursor: usize,
    seq: u64,
    base_width: u32,
    base_height: u32,
    last_push: Instant,
    path: PathBuf,
    version: Option<FileVersion>,
}

impl EditState {
    fn export_edits(&self) -> ExportEdits {
        ExportEdits { params: self.params.clone(), source_version: self.version }
    }

    fn empty() -> Self {
        Self {
            id: -1,
            params: EditParams::default(),
            history: vec![EditParams::default()],
            cursor: 0,
            seq: 0,
            base_width: 0,
            base_height: 0,
            last_push: Instant::now() - Duration::from_secs(5),
            path: PathBuf::new(),
            version: None,
        }
    }
}

enum PendingConfirm {
    Recycle(Vec<PathBuf>),
    RemoveLibrary(String),
    Update(updater::Update),
    Export(Vec<TaskItem>, ExportOptions),
    Conversion(ExportOptions),
    Rename(Vec<TaskItem>, RenameOptions),
    SaveEdit,
    RetryOverwrite(u64),
    ExitBusy,
    Exit,
    LeaveEditor(EditorDestination),
}

enum EditorDestination {
    Page(i32),
    Preview(i64),
    Editor(i64),
    Folder(PathBuf, bool),
    Image(PathBuf),
    Drop(Vec<PathBuf>),
    Inbox(PathBuf),
    Exit,
}

const SCAN_TASK: u64 = u64::MAX;
const THUMBNAIL_TASK: u64 = u64::MAX - 1;
const UPDATE_CHECK_TASK: u64 = u64::MAX - 2;
const UPDATE_DOWNLOAD_TASK: u64 = u64::MAX - 3;

pub struct UiState {
    pub core: Arc<AppCore>,
    ui: MainWindow,
    browser: BrowserState,
    settings_window: Option<SettingsWindow>,
    task_model: Rc<VecModel<TaskRow>>,
    folder_model: Rc<VecModel<FolderRow>>,
    library: library::LibraryState,
    inbox: inbox::InboxState,
    video: Option<crate::video::Player>,
    video_pending: Option<PathBuf>,
    animated_preview: crate::animated_preview::AnimatedPreview,
    generation: u64,
    page: i32,
    drop_request: u64,
    conversion: ConversionState,
    rename: RenameState,
    workbench_file: Option<TaskItem>,
    edit: EditState,
    drafts: HashMap<i64, EditState>,
    saving: Option<i64>,
    save_destination: Option<EditorDestination>,
    tasks: Vec<TaskSnapshot>,
    thumbnail_progress: Option<crate::core::ThumbnailProgress>,
    task_check_until: Option<Instant>,
    important_task: Option<u64>,
    task_notice_until: Option<Instant>,
    pending_confirm: Option<PendingConfirm>,
    exit_after_work: bool,
    toast_until: Option<Instant>,
    pending_edit_render: Option<Instant>,
    clipboard: Option<arboard::Clipboard>,
    clipboard_preview: clipboard_preview::ClipboardPreview,
    mark_draft: Draft,
}

impl UiState {
    pub fn new(core: Arc<AppCore>, ui: &MainWindow) -> Self {
        let original_settings = core.settings_snapshot();
        let mut settings = original_settings.clone();
        let mut seen = HashSet::new();
        settings.library_roots.retain_mut(|path| {
            if let Ok(canonical) = path.canonicalize() {
                *path = canonical;
            }
            seen.insert(path.clone())
        });
        for directory in &mut settings.watch_directories {
            if let Ok(canonical) = directory.path.canonicalize() {
                directory.path = canonical;
            }
        }
        if settings != original_settings {
            core.update_settings(settings.clone());
        }
        let mut state = Self {
            core,
            ui: ui.clone_strong(),
            browser: BrowserState::new(settings.sort.clone()),
            settings_window: None,
            task_model: Rc::new(VecModel::from(Vec::<TaskRow>::new())),
            folder_model: Rc::new(VecModel::from(Vec::<FolderRow>::new())),
            library: library::LibraryState::default(),
            inbox: inbox::InboxState::default(),
            video: None,
            video_pending: None,
            animated_preview: Default::default(),
            generation: 0,
            page: 0,
            drop_request: 0,
            conversion: ConversionState::default(),
            rename: RenameState::default(),
            workbench_file: None,
            edit: EditState::empty(),
            drafts: HashMap::new(),
            saving: None,
            save_destination: None,
            tasks: Vec::new(),
            thumbnail_progress: None,
            task_check_until: None,
            important_task: None,
            task_notice_until: None,
            pending_confirm: None,
            exit_after_work: false,
            toast_until: None,
            pending_edit_render: None,
            clipboard: None,
            clipboard_preview: clipboard_preview::ClipboardPreview::default(),
            mark_draft: Draft::default(),
        };
        let wake_core = Arc::clone(&state.core);
        state
            .animated_preview
            .set_wake(Arc::new(move || wake_core.wake_ui()));
        state.install(ui);
        state.rebuild_library();
        state.configure_inbox();
        state
    }

    fn app(&self) -> App<'_> {
        self.ui.global::<App>()
    }

    fn open_confirm(
        &mut self,
        pending: PendingConfirm,
        title: impl Into<slint::SharedString>,
        body: impl Into<slint::SharedString>,
        label: impl Into<slint::SharedString>,
        danger: bool,
    ) {
        self.pending_confirm = Some(pending);
        let app = self.app();
        app.set_confirm_title(title.into());
        app.set_confirm_body(body.into());
        app.set_confirm_label(label.into());
        app.set_confirm_danger(danger);
        app.set_confirm_discard(false);
        app.set_confirm_wait(false);
        app.set_confirm_open(true);
    }

    fn install(&mut self, ui: &MainWindow) {
        let app = ui.global::<App>();
        app.set_macos(cfg!(target_os = "macos"));
        app.set_windows(cfg!(windows));
        if let Some(icon) = platform_window_icon() {
            app.set_native_window_icon(icon);
        }
        app.set_updater_available(updater::available());
        let settings = self.core.settings_snapshot();

        app.set_grid_rows(ModelRc::new(self.browser.rows.clone()));
        app.set_subasset_rows(ModelRc::new(self.browser.subasset_rows.clone()));
        app.set_subassets_enabled(settings.subassets_enabled);
        app.set_subassets_height(f32::from(settings.subassets_height.max(120)));
        app.set_child_folders(ModelRc::new(self.browser.child_folder_model.clone()));
        app.set_preview_items(ModelRc::new(self.browser.preview_items.clone()));
        app.set_resolution_presets(conversion::resolution_presets());
        app.set_preview_base_edge(PREVIEW_EDGE as i32);
        app.set_tasks(ModelRc::new(self.task_model.clone()));
        app.set_recent_folders(ModelRc::new(self.folder_model.clone()));
        app.set_format_chips(ModelRc::new(self.browser.format_model.clone()));

        let theme = ui.global::<Theme>();
        #[cfg(target_os = "macos")]
        theme.set_font("PingFang SC".into());
        #[cfg(windows)]
        if std::env::var_os("WINDIR").is_some_and(|root| {
            PathBuf::from(root).join("Fonts/NotoSansSC-VF.ttf").is_file()
        }) {
            theme.set_font("Noto Sans SC".into());
        }
        theme.set_dark(matches!(settings.theme, gimage_core::Theme::Dark));
        theme.set_low_power(settings.low_power);

        app.set_page(0);
        app.set_hide_filenames(settings.hide_filenames);
        app.set_compact_layout(settings.compact_layout);
        app.set_card_size_level(settings.card_size_level as i32);
        app.set_browser_layout(settings.browser_layout as i32);
        app.set_sort_index(sort_index_from_key(settings.sort.key));
        app.set_sort_descending(matches!(
            settings.sort.direction,
            gimage_core::SortDirection::Descending
        ));
        Self::fill_settings(&app, &settings);
        app.set_scan_depth_limit(i32::from(settings.effective_browser_depth()));
        let [browse, convert, rename] = settings.file_menu_positions.map(i32::from);
        app.set_context_browse(browse);
        app.set_context_convert(convert);
        app.set_context_rename(rename);

        let caps = &self.core.capabilities;
        let formats: Vec<ExportFormat> = ExportFormat::all()
            .iter()
            .copied()
            .filter(|format| caps.can_write(&ImageFormat::from_extension(format.extension()).unwrap_or(ImageFormat::Other(String::new()))))
            .collect();
        let format_labels: Vec<slint::SharedString> = formats
            .iter()
            .map(|format| format.label().into())
            .collect();
        app.set_export_formats(ModelRc::new(VecModel::from(format_labels)));
        app.set_export_quality(0.9);
        app.set_export_policy(0);

        app.set_engine_detail(Self::engine_detail(caps).into());
        app.set_version_info(format!("GImage {}", env!("CARGO_PKG_VERSION")).into());
        app.set_scan_status("选择一个文件夹开始浏览".into());
    }

    // -----------------------------------------------------------------------
    // Library actions
    // -----------------------------------------------------------------------
    fn open_folder_dialog(&mut self) {
        if self.saving.is_some() || self.pending_confirm.is_some() {
            return;
        }
        let picked = rfd::FileDialog::new()
            .set_title("选择图片文件夹")
            .pick_folder();
        if let Some(path) = picked {
            self.open_folder_at(path, true);
        }
    }

    fn open_image_dialog(&mut self) {
        if self.saving.is_some() || self.pending_confirm.is_some() {
            return;
        }
        let mut dialog = rfd::FileDialog::new()
            .set_title("打开素材")
            .add_filter("图片和视频", &[
                gimage_core::types::SCANNABLE_EXTENSIONS,
                gimage_core::types::VIDEO_EXTENSIONS,
            ].concat());
        if let Some(session) = self.core.current_session() {
            dialog = dialog.set_directory(session.path);
        }
        if let Some(path) = dialog.pick_file() {
            self.open_image_path(path);
        }
    }

    fn open_image_path(&mut self, path: PathBuf) {
        if self.saving.is_some() || self.confirm_editor_leave(EditorDestination::Image(path.clone())) {
            return;
        }
        self.open_indexed_image(path, None);
    }

    #[cfg(target_os = "macos")]
    pub fn open_system_files(&mut self) {
        if self.saving.is_some() || self.pending_confirm.is_some() {
            return;
        }
        let requests = crate::macos::take_open_files();
        let Some((action, _)) = requests.first() else { return };
        let action = *action;
        let paths: Vec<_> = requests.into_iter().filter_map(|(kind, path)| (kind == action).then_some(path)).collect();
        let page = match action { 5 | 6 => action, _ => 0 };
        self.set_page(page);
        if self.page == page {
            self.drop_paths(paths);
        }
    }

    #[cfg(target_os = "macos")]
    pub fn handle_macos_menu_actions(&mut self) {
        crate::macos::sync_navigation(&self.ui);
        let actions = crate::macos::take_menu_actions();
        if actions.is_empty() {
            return;
        }
        let app = self.ui.global::<App>();
        for tag in actions {
            match tag {
                1 => app.invoke_page_requested(4),
                2 => app.invoke_exit_requested(),
                3 => app.invoke_open_image(),
                4 => app.invoke_open_folder(),
                5 => app.invoke_refresh(),
                6 => {
                    if self.page == 2 { app.invoke_undo(); }
                    else { app.invoke_file_history_action("undo".into()); }
                }
                7 => {
                    if self.page == 2 { app.invoke_redo(); }
                    else { app.invoke_file_history_action("redo".into()); }
                }
                8 => app.invoke_browser_key("cut".into(), 0),
                9 => app.invoke_browser_key("copy".into(), 0),
                10 => app.invoke_browser_key("paste".into(), 0),
                11 => app.invoke_select_all(),
                12 => app.set_browser_left_open(!app.get_browser_left_open()),
                13 => app.set_browser_right_open(!app.get_browser_right_open()),
                14 => {
                    let dark = self.ui.global::<Theme>().get_dark();
                    app.invoke_theme_toggled(!dark);
                }
                15 => self.ui.invoke_toggle_fullscreen(),
                16 => app.invoke_check_updates(),
                20..=22 if drop_files::navigation_ready(&self.ui) => {
                    let command = match tag { 20 => "back", 21 => "forward", _ => "up" };
                    app.invoke_folder_navigation(command.into());
                }
                _ => {}
            }
        }
    }

    fn open_indexed_image(&mut self, path: PathBuf, workbench: Option<i32>) {
        let indexed = (|| -> anyhow::Result<(PathBuf, PathBuf, i64)> {
            let path = path.canonicalize()?;
            let folder = path.parent().ok_or_else(|| anyhow::anyhow!("无法定位文件目录"))?.to_owned();
            let format = ImageFormat::from_media_path(&path).ok_or_else(|| anyhow::anyhow!("无法识别素材格式"))?;
            let (size_bytes, modified) = file_version(&path)?;
            let mut catalog = self.core.catalog.lock();
            let folder_id = catalog.upsert_folder(&folder)?;
            catalog.sync_scan(folder_id, &gimage_catalog::ScanOutput {
                files: vec![gimage_catalog::ScannedFile {
                    path: path.clone(), size_bytes, format,
                    modified_ns: modified.duration_since(std::time::UNIX_EPOCH)
                        .map_or(0, |d| d.as_nanos().min(i64::MAX as u128) as i64),
                }],
                truncated: true,
                ..Default::default()
            })?;
            let id = catalog.image_at_path(&path)?.ok_or_else(|| anyhow::anyhow!("图片索引不可用"))?.id;
            Ok((folder, path, id))
        })();
        match indexed {
            Ok((folder, path, id)) => {
                self.open_folder(folder);
                if let Some(page) = workbench {
                    self.workbench_file = Some(TaskItem { id, path, edits: None, rename_target: None });
                    self.set_page(page);
                } else {
                    self.open_preview(id);
                }
            }
            Err(error) => self.toast(format!("无法打开图片：{error}"), true),
        }
    }

    fn open_folder(&mut self, path: PathBuf) {
        self.open_folder_at(path, false);
    }

    fn open_folder_at(&mut self, path: PathBuf, new_root: bool) {
        self.open_folder_visit(path, new_root, true);
    }

    fn open_folder_visit(&mut self, path: PathBuf, new_root: bool, record: bool) {
        if self.saving.is_some() || self.confirm_editor_leave(EditorDestination::Folder(path.clone(), new_root)) {
            return;
        }
        if self.ui.window().is_fullscreen() {
            self.ui.invoke_toggle_fullscreen();
        }
        if !path.is_dir() {
            self.toast("不是有效的文件夹".into(), true);
            return;
        }
        let path = path.canonicalize().unwrap_or(path);
        let restore_loaded = self.begin_directory_scroll(Some(&path));
        self.drop_request = self.drop_request.wrapping_add(1);
        if record { self.record_folder(&path, new_root); }
        else { self.locate_library(&path); self.sync_navigation(); }
        self.leave_conversion_if_open();
        self.leave_rename_if_open();
        self.set_marked(HashSet::new());
        self.browser.selection_anchor = None;
        let mut settings = self.core.settings_snapshot();
        settings.last_folder = Some(path.clone());
        if new_root {
            settings.hidden_recent_folders.retain(|hidden| hidden != &path);
        }
        if settings.sort.key != self.browser.sort.key
            || settings.sort.direction != self.browser.sort.direction
        {
            settings.sort = self.browser.sort.clone();
        }
        self.core.update_settings(settings.clone());
        let _ = settings.save(&gimage_core::paths::settings_path());

        self.browser.flow = Default::default();
        self.browser.entries.clear();
        self.browser.entry_by_id.clear();
        self.browser.loaded = 0;
        self.browser.total = 0;
        self.browser.loading_more = false;
        self.browser.rows.set_vec(Vec::new());
        self.browser.subassets_initialized = false;
        self.browser.subasset_rows.set_vec(Vec::new());
        self.browser.visible_subassets = 0..0;
        self.browser.main_count = 0;
        self.clear_selection();
        self.clear_preview_buffer();
        self.browser.preview = PreviewState { seq: 0, id: -1, width: 0, height: 0, detail_requested: false };
        self.park_editor();
        self.browser.filter = ImageFilter::default();
        self.browser.pending_reload = None;
        self.browser.reload_after_scan = false;
        self.browser.query_pending = false;
        self.browser.sort = settings.sort.clone();
        self.browser.format_model.set_vec(Vec::new());
        self.ui.global::<App>().set_active_format_count(0);

        self.browser.folder_covers.clear();
        self.browser.child_folder_model.set_vec(Vec::new());
        self.browser.visible_folders = 0..0;
        self.inbox.current_path = None;
        {
            let app = self.app();
            app.set_preview_id(-1);
            app.set_preview_w(0);
            app.set_preview_h(0);
            app.set_folder_name(actions::folder_display_name(&path).into());
            app.set_folder_path(display_path(&path).into());
            app.set_directory_stats(Default::default());
            app.set_directory_types(ModelRc::default());
            app.set_directory_slices(ModelRc::default());
            app.set_file_grid_prefix(0);
            app.set_selected_child_folder("".into());
            app.set_child_folder_scope("".into());
            app.set_show_descendants(false);
            app.set_split_subassets(false);
            app.set_main_asset_count(0);
            app.set_subasset_reveal_index(-1);
            app.set_subasset_reset_serial(app.get_subasset_reset_serial().wrapping_add(1));
            app.set_child_assets_collapsed(false);
            app.set_child_folders_collapsed(false);
            app.set_temporary_browser(false);
            app.set_inbox_path("".into());
            app.set_scan_in_place(false);
            app.set_scanning(true);
            app.set_scan_status("正在扫描文件夹…".into());
            search_ui::restore(&app, "");
            app.set_search_open(false);
            app.set_favorites_only(false);
            app.set_selected_id(-1);
            app.set_loaded_images(0);
            app.set_total_images(0);
            app.set_can_load_more(false);
        }
        self.generation = actions::begin_folder_scan(&self.core, path, self.browser.sort.clone(), self.browser.filter.clone(), self.ui.global::<App>().get_show_hidden_assets(), new_root, restore_loaded);
        self.start_scan_task();
        self.page = 0;
        self.app().set_page(0);
    }

    pub fn tick(&mut self) {
        self.update_video();
        self.refresh_inbox_browser();
        self.drain_events();
        if self.exit_after_work && !self.writes_pending() && !self.core.has_pending_events()
            && self.pending_confirm.is_none()
        {
            self.exit_after_work = false;
            self.request_exit();
        }
        let now = Instant::now();
        self.finish_directory_scroll_restore(now);
        self.tick_animated_preview(now);
        self.tick_conversion(now);
        self.tick_rename(now);
        self.tick_task_status(now);
        // Keep pending changes while the user is previewing or editing, or
        // while a scan is already reconciling the folder.
        if self.folder_refresh_allowed() {
            let changed = self.core.folder_watch.try_lock().and_then(|watch| {
                watch.as_ref().and_then(|watch| watch.take_due(self.generation, now))
            });
            if let Some(changed) = changed {
                self.refresh_after_changes(changed);
            }
        }
        if let Some(until) = self.toast_until
            && now >= until
        {
            self.toast_until = None;
            self.app().set_toast_message("".into());
            self.sync_settings_window();
        }
        if let Some(due) = self.browser.pending_reload
            && now >= due
        {
            self.browser.pending_reload = None;
            self.query_view();
        }
        if let Some(due) = self.pending_edit_render
            && now >= due
        {
            self.pending_edit_render = None;
            self.edit_render_now();
        }
        self.tick_flow(now);
        if let Some(due) = self.browser.pending_columns
            && now >= due
        {
            self.browser.pending_columns = None;
            if self.app().get_browser_layout() == 0 || !self.flow_geometry_matches() { self.rebuild_rows(); }
        }
    }

    fn folder_refresh_allowed(&self) -> bool {
        self.page == 0
            && !self.browser.query_pending
            && !self.browser.loading_more
            && self.browser.pending_reload.is_none()
            && !self.app().get_scanning()
            && !self.app().get_export_open()
            && !self.app().get_confirm_open()
    }

    pub fn next_tick_delay(&self, now: Instant) -> Option<Duration> {
        let mut earliest: Option<Instant> = None;
        let mut consider = |due: Option<Instant>| {
            if let Some(at) = due {
                earliest = Some(match earliest {
                    Some(current) => current.min(at),
                    None => at,
                });
            }
        };
        consider(self.toast_until);
        consider(self.task_check_until);
        consider(self.task_notice_until);
        consider(self.browser.pending_reload);
        consider(self.browser.pending_columns);
        if self.page == 0 {
            consider(self.browser.scroll_restore_due);
            consider(self.browser.flow.next_due());
            if !self.browser.query_pending
                && !self.browser.loading_more
                && self.browser.pending_reload.is_none()
            {
                let watch_due = self.core.folder_watch.try_lock().and_then(|watch| {
                    watch.as_ref().and_then(|watch| watch.next_due(self.generation))
                });
                // A due watch blocked by scanning or a modal must not
                // create an endless 4 ms deadline loop. UI-only modal
                // dismissals may not emit a Rust action, so retry gently.
                consider(watch_due.map(|due| if self.folder_refresh_allowed() {
                    due
                } else {
                    due.max(now + Duration::from_millis(250))
                }));
            }
        }
        if self.page == 1 {
            consider(self.animated_preview.next_frame_due(now));
            if self.video.is_some() || self.video_pending.is_some() {
                let interval = if self.ui.global::<App>().get_video_playing() {
                    Duration::from_millis(33)
                } else {
                    Duration::from_millis(100)
                };
                consider(Some(now + interval));
            }
        }
        if self.page == 2 {
            consider(self.pending_edit_render);
        }
        if self.page == 5 {
            consider(self.conversion.render_due);
        }
        if self.page == 6 {
            consider(self.rename.due);
        }
        if self.exit_after_work {
            consider(Some(now + Duration::from_millis(50)));
        }
        #[cfg(target_os = "macos")]
        consider(Some(now + Duration::from_millis(200)));

        earliest.map(|at| at.saturating_duration_since(now))
    }

    fn drain_events(&mut self) {
        let mut thumb_cache_hit = false;
        for event in self.core.drain_events(128) {
            if matches!(event, AppEvent::ThumbnailCacheHit) {
                thumb_cache_hit = true;
            } else {
                self.handle_event(event);
            }
        }
        if thumb_cache_hit {
            self.request_visible_thumbnails();
        }
    }

    fn handle_event(&mut self, event: AppEvent) {
        let settings_changed = matches!(&event, AppEvent::SettingsStats { .. } | AppEvent::CacheMaintained { .. }
            | AppEvent::LibraryUpdated { .. } | AppEvent::Toast { .. } | AppEvent::UpdateChecked { .. }
            | AppEvent::UpdateDownloaded(_));
        match event {
            AppEvent::ClipboardPaths(items) => self.clipboard_paths_ready(items),
            AppEvent::LibraryValidated { smb, result } => self.finish_library_validation(smb, result),
            AppEvent::LibraryTreeReady { serial, rows, paths, libraries } => {
                self.finish_library_tree(serial, rows, paths, libraries);
                self.sync_settings_window();
            }
            AppEvent::TreeBranchesReady { serial, branches } => self.finish_tree_group(serial, branches),
            AppEvent::WatchDirectoryValidated(result) => self.finish_add_watch_directory(result),
            AppEvent::InboxFolderMoveReady(result) => self.inbox_folder_move_ready(result),
            AppEvent::InboxTreeReady { serial, rows } => self.finish_inbox_tree(serial, rows),
            AppEvent::InboxChanged { revision, snapshot } => self.inbox_changed(revision, snapshot),
            AppEvent::InboxBrowserReady(ready) => self.inbox_browser_ready(ready),
            AppEvent::FileOperationFinished { generation, result, changes, intake, entry, replay, replayed_assets } => {
                let replay_label = replay.as_ref().map(|replay| replay.direction.label());
                let preserve_inbox = intake || replay.as_ref().is_some_and(|replay| replay.is_intake());
                self.complete_file_history(entry, replay, result.count > 0);
                if intake { self.inbox_move_finished(&result); }
                else if replay_label.is_some() { self.replay_inbox_paths(&result.moves, replayed_assets); }
                let refresh = result.count > 0 || result.error.is_some();
                let session = self.core.current_session();
                let active = session.as_ref().map(|session| session.path.clone());
                let relocated = session.as_ref().filter(|session| session.temporary_catalog.is_none())
                    .and_then(|session| result.moves.iter().find_map(|(old, new)| library::remap_under(&session.path, old, new)));
                let preview_moved = self.page == 1 && result.moves.iter().any(|(old, _)| {
                    let preview = PathBuf::from(self.ui.global::<App>().get_sel_path().as_str());
                    preview.starts_with(PathBuf::from(display_path(old)))
                });
                let renamed_current = result.error.is_none() && self.page <= 1
                    && active.as_ref().is_some_and(|path| {
                        !result.moves.is_empty() && result.moves.iter().all(|(old, new)| old.parent() == new.parent())
                            && result.moves.iter().any(|(old, _)| old.starts_with(path) || path.starts_with(old))
                    });
                self.remap_library_paths_batch(&result.moves, preserve_inbox);
                if !intake {
                    if let Some(error) = result.error {
                        self.toast(error, true);
                    } else if result.count > 0 {
                        self.toast(format!("已{} {} 个项目", replay_label.unwrap_or("处理"), result.count), false);
                    }
                }
                if renamed_current {
                    self.refresh_after_rename(&result.moves, changes, preview_moved);
                } else if self.page <= 1 && let Some(path) = relocated {
                    let previewing = self.page == 1;
                    self.invalidate_library_tree(changes);
                    self.open_folder_visit(path, false, false);
                    if previewing { self.restore_preview_after_scan(); }
                } else if refresh && self.page == 0 && generation == self.generation {
                    if self.browsing_inbox() && preserve_inbox {
                        self.invalidate_library_tree(changes);
                    } else if let Some(path) = active.filter(|path| !path.is_dir())
                        && let Some(parent) = path.ancestors().skip(1).find(|path| path.is_dir())
                    {
                        self.invalidate_library_tree(changes);
                        self.open_folder(parent.to_owned());
                    } else {
                        self.refresh_after_changes(changes);
                    }
                } else {
                    self.invalidate_library_tree(changes);
                    if preview_moved { self.show_current_history_preview(); }
                }
            }
            AppEvent::UpdateChecked { result, automatic } => self.update_checked(result, automatic),
            AppEvent::UpdateDownloaded(result) => self.update_downloaded(result),
            AppEvent::DroppedBrowser { request, generation, page, preview, result } => {
                self.dropped_browser_ready(request, generation, page, preview, result);
            }
            AppEvent::DroppedConversion { token, items } => self.conversion_dropped(token, items),
            AppEvent::BrowserAllSelected { generation, request, ids, include_folders } => {
                if self.page == 0 && !self.browser.query_pending && self.browser.pending_reload.is_none() && generation == self.generation && request == self.browser.mark_request {
                    match ids {
                        Ok(ids) => {
                            let count = if include_folders { self.ui.global::<App>().get_file_grid_prefix().max(0) as usize } else { 0 };
                            let folders = self.browser.folder_covers.iter().take(count).map(|folder| folder.path.clone()).collect();
                            self.set_grid_marks(ids.into_iter().collect(), folders);
                        }
                        Err(error) => self.toast(format!("无法全选：{error}"), true),
                    }
                }
            }
            AppEvent::RenameLoaded { token, entries } => self.rename_loaded(token, entries),
            AppEvent::RenamePreview { token, revision, order, targets } => self.rename_preview_ready(token, revision, order, targets),
            AppEvent::SettingsStats { cache, catalog, engine } => {
                let app = self.app();
                app.set_cache_stats(cache.into());
                app.set_db_stats(catalog.into());
                app.set_engine_detail(engine.into());
            }
            AppEvent::ConversionLoaded { token, items } => self.conversion_loaded(token, items),
            AppEvent::AssetDetailsReady { revision, details } => {
                self.finish_asset_details(revision, details);
            }
            AppEvent::EditSaved { id, path, result } => {
                self.saving = None;
                let destination = self.save_destination.take();
                self.app().set_edit_saving(false);
                match result {
                    Ok(saved) => {
                        self.drafts.remove(&id);
                        self.edit.params = EditParams::default();
                        self.edit.history = vec![EditParams::default()];
                        self.edit.cursor = 0;
                        self.core.preview_buffer.clear();
                        if let Some((new_version, info)) = saved {
                            let (oriented_w, oriented_h) = info.oriented_size();
                            self.edit.version = Some(new_version);
                            (self.edit.base_width, self.edit.base_height) = (oriented_w, oriented_h);
                            let modified_ns = gimage_catalog::scan::system_time_ns(Some(new_version.1));
                            let mut entry_idx = None;
                            if let Some((index, entry)) = self.browser.entries.iter_mut().enumerate().find(|(_, entry)| entry.meta.id == id && entry.meta.path == path) {
                                if self.ui.global::<App>().get_browser_layout() != 0
                                    && (entry.meta.width != Some(info.width) || entry.meta.height != Some(info.height)
                                        || entry.meta.orientation != info.orientation) {
                                    self.browser.flow.defer_reflow(index);
                                }
                                entry.meta.size_bytes = new_version.0;
                                entry.meta.modified_ns = modified_ns;
                                entry.meta.width = Some(info.width);
                                entry.meta.height = Some(info.height);
                                entry.meta.orientation = info.orientation;
                                entry.meta.format = info.format;
                                entry.meta.missing = false;
                                entry.thumb = None;
                                entry.thumb_px = 0;
                                entry.state = 0;
                                entry.ratio = None;
                                entry.error = None;
                                entry_idx = Some(index);
                            }
                            if let Some(index) = entry_idx {
                                self.refresh_row(index);
                                if self.browser.selected == Some(id) {
                                    self.select(id);
                                }
                            }
                            if self.browser.preview.id == id {
                                let app = self.app();
                                app.set_preview_source_w(oriented_w as i32);
                                app.set_preview_source_h(oriented_h as i32);
                            }
                            if self.page == 0 {
                                self.request_visible_thumbnails();
                            }
                        } else {
                            self.edit.version = file_version(&path).ok();
                            self.edit.base_width = 0;
                            self.edit.base_height = 0;
                            actions::request_probe(&self.core, id, path);
                        }
                        self.update_history_ui();
                        self.sync_params_ui();
                        self.toast("已保存".into(), false);
                        if let Some(destination) = destination {
                            self.complete_editor_leave(destination);
                        } else if self.page == 1 {
                            self.open_preview(id);
                        } else if self.page == 2 {
                            self.render_edit_immediately();
                        }
                    }
                    Err(error) => self.toast(format!("保存失败：{error}"), true),
                }
            }
            AppEvent::CopyImage(result) => match result {
                Ok(image) => self.copy_to_clipboard("已复制图片", |clipboard| clipboard.set_image(arboard::ImageData {
                    width: image.width as usize,
                    height: image.height as usize,
                    bytes: std::borrow::Cow::Owned(image.pixels),
                })),
                Err(error) => self.toast(format!("无法复制图片：{error}"), true),
            },
            AppEvent::ScanProgress { generation, scanned, found, current } => {
                if generation != self.generation {
                    return;
                }
                let status = format!("已扫描 {scanned} 个文件 · 找到 {found} 个素材");
                self.app().set_scan_status(status.as_str().into());
                self.background_task(SCAN_TASK, "扫描文件", &format!("{status}\n{current}"), 1, 0, 0, 0);
            }
            AppEvent::ScanFinished { generation, report } => {
                if generation != self.generation {
                    return;
                }
                self.rebuild_formats();
                {
                    let app = self.app();
                    app.set_scanning(false);
                    app.set_scan_in_place(false);
                    match &report {
                        Ok(report) => {
                            app.set_scan_depth_found(report.max_image_depth as i32);
                            app.set_scan_status(actions::scan_summary_text(report).into());
                        }
                        Err(error) => {
                            app.set_scan_depth_found(-1);
                            app.set_scan_status(error.clone().into());
                        }
                    }
                }
                if let Err(error) = &report {
                    self.toast(error.clone(), true);
                }
                if std::mem::take(&mut self.browser.reload_after_scan) {
                    self.query_view();
                }
                self.request_visible_thumbnails();
                let (state, detail) = match &report {
                    Ok(report) if report.canceled => (5, "扫描已取消".into()),
                    Ok(report) if report.truncated || report.errors > 0 => (3, actions::scan_summary_text(report)),
                    Ok(report) => (2, actions::scan_summary_text(report)),
                    Err(error) => (4, error.clone()),
                };
                self.background_task(SCAN_TASK, "扫描文件", &detail, state, 0, 0, 0);
                if self.page == 5 && let Some(scope) = self.conversion.waiting_for_scan.take() {
                    match report {
                        Ok(_) => self.load_conversion_scope(scope),
                        Err(error) => self.conversion_scan_failed(error),
                    }
                } else if self.page == 6 && let Some(scope) = self.rename.waiting_for_scan.take() {
                    match report {
                        Ok(_) => self.load_rename_scope(scope),
                        Err(error) => self.toast(format!("扫描失败：{error}"), true),
                    }
                }
            }
            AppEvent::DirectoryStats { generation, stats } => {
                if generation == self.generation {
                    self.show_directory_stats(stats);
                }
            }
            AppEvent::DirectoryContents { generation, children, descendants, split_subassets, sort } => {
                if generation != self.generation { return; }
                self.browser.folder_order_revision = self.browser.folder_order_revision.wrapping_add(1);
                let app = self.ui.global::<App>();
                if app.get_scanning() {
                    app.set_scan_in_place(true);
                    self.browser.refreshed_flow_anchor = self.flow_scroll_anchor().map(|anchor| (generation, anchor));
                }
                let mut previous: HashMap<_, _> = self.browser.folder_covers.drain(..)
                    .map(|cover| (cover.path.clone(), cover)).collect();
                let mut folders = Vec::with_capacity(children.len());
                let mut covers_rebuilt = false;
                for child in children {
                    let path = display_path(&child.path);
                    let mut cover = match previous.remove(&path).filter(|cover| cover.sources == child.covers) {
                        Some(reused) => reused,
                        None => {
                            covers_rebuilt = true;
                            FolderCovers::new(child.path.clone(), child.media, child.covers)
                        }
                    };
                    cover.media = child.media;
                    cover.media_bytes = child.media_bytes;
                    folders.push(ChildFolder {
                        name: actions::folder_display_name(&child.path).into(),
                        path: path.as_str().into(),
                        media: cover.media,
                        color_index: child.color_index,
                        pinned: child.pinned,
                        marked: self.browser.marked_folders.contains(&path),
                        covers: ModelRc::new(cover.images.clone()),
                    });
                    self.browser.folder_covers.push(cover);
                }
                let scope = app.get_child_folder_scope();
                if !scope.is_empty() && !folders.iter().any(|folder| folder.path == scope) {
                    app.set_selected_child_folder("".into());
                    app.set_child_folder_scope("".into());
                    self.browser.filter.directory_prefix = None;
                }
                if covers_rebuilt || !previous.is_empty() || !app.get_child_folders().iter().eq(folders.iter().cloned()) {
                    self.browser.child_folder_model.set_vec(folders);
                }
                app.set_show_descendants(descendants);
                app.set_split_subassets(split_subassets);
                if !self.browser.subassets_initialized {
                    app.set_child_assets_collapsed(split_subassets);
                    self.browser.subassets_initialized = true;
                }
                self.update_folder_card_preferences();
                self.queue_directory_scroll_restore();
                self.request_visible_thumbnails();
                if let Some(session) = self.core.current_session() {
                    let current_sort = self.browser.sort.clone();
                    if sort != current_sort {
                        self.sort_folder_cards(&session.path, current_sort);
                    }
                }
            }
            AppEvent::FolderCardOrder { revision, parent, paths } => self.finish_folder_card_sort(revision, &parent, paths),
            AppEvent::PageReady { generation, offset, total, items } => {
                if generation != self.generation {
                    return;
                }
                self.browser.query_pending = false;
                self.browser.loading_more = false;
                if offset != 0 && offset < self.browser.loaded {
                    return;
                }
                self.browser.total = total;
                self.browser.loaded = offset.saturating_add(items.len() as u32);
                let app = self.ui.global::<App>();
                if app.get_scanning() {
                    app.set_scan_in_place(true);
                }
                let prefix = if items.is_empty() || app.get_show_descendants() || app.get_search_active() {
                    0
                } else {
                    app.get_child_folders().row_count() as i32
                };
                let unchanged = offset == 0 && prefix == app.get_file_grid_prefix()
                    && self.browser.entries.iter().map(|entry| &entry.meta).eq(&items);
                let geometry_unchanged = offset == 0 && prefix == app.get_file_grid_prefix()
                    && self.browser.entries.len() == items.len()
                    && self.browser.entries.iter().zip(&items).all(|(entry, meta)| {
                        entry.meta.id == meta.id && entry.meta.path == meta.path
                            && entry.meta.modified_ns == meta.modified_ns && entry.meta.size_bytes == meta.size_bytes
                    });
                let refresh_anchor = if offset == 0 {
                    self.browser.refreshed_flow_anchor.take()
                        .filter(|(g, _)| *g == generation).map(|(_, anchor)| anchor)
                        .or_else(|| app.get_scan_in_place().then(|| self.flow_scroll_anchor()).flatten())
                } else { None };
                if unchanged {
                    self.restore_flow_anchor(refresh_anchor);
                    self.request_visible_thumbnails();
                } else {
                    let mut previous = HashMap::new();
                    if offset == 0 {
                        previous.extend(self.browser.entries.drain(..).map(|entry| (entry.meta.id, entry)));
                    }
                    for meta in items {
                        let (thumb, state, error, ratio, thumb_px) = previous.remove(&meta.id)
                            .filter(|entry| entry.meta.path == meta.path && entry.meta.modified_ns == meta.modified_ns
                                && entry.meta.size_bytes == meta.size_bytes && entry.meta.missing == meta.missing)
                            .map_or((None, 0, None, None, 0), |entry| (entry.thumb, entry.state, entry.error, entry.ratio, entry.thumb_px));
                        self.browser.entries.push(Entry { meta, thumb, thumb_px, ratio, state, error, row: 0, col: 0 });
                    }
                    if app.get_split_subassets() && !app.get_search_active() {
                        if let Some(session) = self.core.current_session() {
                            self.browser.entries.sort_by_key(|entry| entry.meta.path.parent() != Some(session.path.as_path()));
                        }
                        self.rebuild_rows();
                    } else if offset > 0 && prefix == app.get_file_grid_prefix() { self.append_rows(offset as usize); }
                    else if geometry_unchanged { self.rebuild_rows_preserving_flow(); }
                    else { self.rebuild_rows(); }
                    self.restore_flow_anchor(refresh_anchor);
                    if offset == 0 && self.page == 0
                        && let Some(id) = self.browser.selected
                    {
                        if self.entry_index(id).is_some() { self.select(id); }
                        else { self.clear_browser_selection(); }
                    }
                }
                if offset == 0 && self.page == 1 && self.browser.preview.id >= 0 {
                    self.browser.preview_items.set_vec(Vec::new());
                    let (position, preview_total) = self.preview_position_total(self.browser.preview.id);
                    {
                        let app = self.app();
                        app.set_preview_pos(position as i32);
                        app.set_preview_total(preview_total.min(i32::MAX as u64) as i32);
                    }
                    if let Some(meta) = actions::image_meta_for(&self.core, self.browser.preview.id)
                        && !meta.format.is_video()
                    {
                        self.set_preview_window(meta.id, meta.path);
                        if !self.app().get_preview_loading() {
                            self.core.preview_buffer.prefetch();
                        }
                    }
                    self.refresh_preview_items();
                }
                {
                    let app = self.app();
                    app.set_total_images(total.min(i32::MAX as u64) as i32);
                    app.set_loaded_images(self.browser.loaded as i32);
                    if offset == 0 { app.set_search_loading(app.get_search_active() && self.browser.pending_reload.is_some()); }
                    app.set_can_load_more((self.browser.loaded as u64) < total);
                    app.set_loading_more(false);
                }
                if offset == 0 {
                    self.queue_directory_scroll_restore();
                self.request_visible_thumbnails();
                    let id = self.ui.global::<App>().get_search_hit_id();
                    if id >= 0 { self.show_search_hits(id); }
                    self.restore_navigation_preview(generation);
                }
                if self.browser.loaded > offset { self.advance_keyboard_end(generation); } else { self.browser.pending_keyboard_end = None; }
            }
            AppEvent::PageFailed { generation, error } => {
                if generation != self.generation {
                    return;
                }
                if self.browser.query_pending {
                    self.clear_browser_results();
                }
                self.browser.loading_more = false;
                self.app().set_loading_more(false);
                self.browser.pending_keyboard_end = None;
                self.toast(format!("加载图片失败：{error}"), true);
            }
            AppEvent::ThumbnailCacheHit => self.request_visible_thumbnails(),
            AppEvent::Thumbnail { request, result } => {
                let targets = self.core.finish_thumbnail(&request, result.is_err());
                if request.generation != self.generation || request.cache_epoch != self.core.cache.epoch()
                {
                    return;
                }
                for target in targets {
                    let (id, index) = match target {
                        ThumbTarget::Asset { id, index } => (id, index),
                        ThumbTarget::Preview(id) => {
                            self.finish_preview_thumb(id, result.as_deref().ok());
                            continue;
                        }
                        ThumbTarget::Folder { path, slot } => {
                            self.finish_folder_cover(&path, slot, result.as_deref().ok());
                            continue;
                        }
                    };
                    let index = if self.browser.entries.get(index).is_some_and(|entry| entry.meta.id == id) { index }
                        else if let Some(index) = self.entry_index(id) { index } else { continue };
                    let Some(entry) = self.browser.entries.get(index) else { continue };
                    if entry.meta.id != id || entry.meta.path != request.path { continue; }
                    let selected = self.browser.selected == Some(id);
                    if let Ok(image) = &result
                        && self.browser.entries[index].remember_ratio(image.width(), image.height())
                        && self.ui.global::<App>().get_browser_layout() != 0 {
                        self.browser.flow.defer_reflow(index);
                    }
                    if self.page != 0 || (!selected && !self.thumbnail_visible(index)) {
                        continue;
                    }
                    let entry = &mut self.browser.entries[index];
                    if entry.thumb.is_some() && (entry.thumb_px >= request.px || result.is_err()) {
                        continue;
                    }
                    match &result {
                        Ok(image) => {
                            entry.thumb_px = request.px;
                            let image = to_slint_image(image);
                            entry.thumb = Some(image.clone());
                            entry.state = 1;
                            entry.error = None;
                            if selected { self.ui.global::<App>().set_sel_thumb(image); }
                        }
                        Err(error) => {
                            entry.state = 2;
                            entry.error = Some(error.clone());
                        }
                    }
                    self.refresh_row(index);
                }
            }
            AppEvent::ProbeReady { id, path, version, info } => {
                if self.edit.id == id && self.edit.path == path && self.edit.version == Some(version) {
                    (self.edit.base_width, self.edit.base_height) = info.oriented_size();
                    self.sync_edit_size_info();
                }
                if let Some(index) = self.entry_index(id) {
                    let entry = &mut self.browser.entries[index];
                    if entry.meta.path != path || entry.meta.size_bytes != version.0
                        || entry.meta.modified_ns != gimage_catalog::scan::system_time_ns(Some(version.1)) {
                        return;
                    }
                    if self.ui.global::<App>().get_browser_layout() != 0
                        && (entry.meta.width != Some(info.width) || entry.meta.height != Some(info.height)
                            || entry.meta.orientation != info.orientation) {
                        self.browser.flow.defer_reflow(index);
                    }
                    entry.meta.width = Some(info.width);
                    entry.meta.height = Some(info.height);
                    entry.meta.orientation = info.orientation;
                }
                if let Some(index) = self.entry_index(id) {
                    self.refresh_row(index);
                }
                if self.browser.selected == Some(id) && self.entry_index(id).is_some() {
                    self.select(id);
                }
                if self.browser.preview.id == id {
                    let app = self.app();
                    let (w, h) = info.oriented_size();
                    app.set_preview_source_w(w as i32);
                    app.set_preview_source_h(h as i32);
                }
            }
            AppEvent::RenderReady { seq, kind, id, image } => {
                let (width, height) = (image.width(), image.height());
                match kind {
                    RenderKind::Conversion => self.conversion_preview_ready(seq, image),
                    RenderKind::Preview => {
                        if self.page != 1 || seq != self.browser.preview.seq || self.animated_preview.active() {
                            return;
                        }
                        self.browser.preview.width = width;
                        self.browser.preview.height = height;
                        let app = self.app();
                        app.set_preview_tiles(slint::ModelRc::default());
                        app.set_preview_image(slint::Image::from_rgba8(image));
                        app.set_preview_w(width as i32);
                        app.set_preview_h(height as i32);
                        app.set_preview_loading(false);
                        app.set_preview_id(id as i32);
                        self.core.preview_buffer.prefetch();
                    }
                    RenderKind::Editor => {
                        if self.page != 2 || seq != self.edit.seq {
                            return;
                        }
                        let app = self.app();
                        if !self.mark_draft.pointer_down && self.mark_draft.points.is_empty() {
                            app.set_mark_draft("".into());
                        }
                        app.set_edit_image(slint::Image::from_rgba8(image));
                        app.set_edit_w(width as i32);
                        app.set_edit_h(height as i32);
                        app.set_edit_loading(false);
                    }
                }
            }
            AppEvent::PreviewTilesReady { seq, id, width, height, tiles } => {
                if self.page != 1 || seq != self.browser.preview.seq || self.animated_preview.active() {
                    return;
                }
                self.browser.preview.width = width;
                self.browser.preview.height = height;
                let app = self.app();
                let tiles = tiles.into_iter().map(|tile| crate::PreviewTile {
                    x: tile.x as i32, y: tile.y as i32,
                    w: tile.w as i32, h: tile.h as i32,
                    sample_x: tile.sample_x as i32, sample_y: tile.sample_y as i32,
                    sample_w: tile.image.width() as i32, sample_h: tile.image.height() as i32,
                    pixels: slint::Image::from_rgba8(tile.image),
                }).collect::<Vec<_>>();
                app.set_preview_w(width as i32);
                app.set_preview_h(height as i32);
                app.set_preview_tiles(slint::ModelRc::new(Rc::new(VecModel::from(tiles))));
                app.set_preview_image(slint::Image::default());
                app.set_preview_loading(false);
                app.set_preview_id(id as i32);
                self.core.preview_buffer.prefetch();
            }
            AppEvent::OpenFileFailed { generation, path, error, missing } => {
                if missing && generation == self.generation && self.page == 0 {
                    self.refresh();
                }
                self.report_open_failure(&path, &error, missing);
            }
            AppEvent::RenderFailed { seq, kind, path, error, missing } => {
                let current = match kind {
                    RenderKind::Conversion => {
                        self.conversion_preview_failed(seq, error);
                        return;
                    }
                    RenderKind::Preview => self.page == 1 && seq == self.browser.preview.seq && !self.animated_preview.active(),
                    RenderKind::Editor => seq == self.edit.seq,
                };
                if !current {
                    return;
                }
                if kind == RenderKind::Preview {
                    if missing {
                        self.close_browser_preview();
                        self.refresh();
                    } else {
                        self.core.preview_buffer.prefetch();
                    }
                }
                match kind {
                    RenderKind::Preview => self.app().set_preview_loading(false),
                    RenderKind::Editor => self.app().set_edit_loading(false),
                    RenderKind::Conversion => {}
                }
                self.report_open_failure(&path, &error, missing);
            }
            AppEvent::Task(snapshot) => self.update_task(snapshot, true),
            AppEvent::Toast { message, error } => {
                let app = self.app();
                app.set_toast_in_settings(false);
                app.set_toast_message(message.into());
                app.set_toast_error(error);
                self.toast_until = Some(Instant::now() + Duration::from_secs(4));
            }
            AppEvent::LibraryUpdated { folders, stats } => {
                let hidden = self.core.settings_snapshot().hidden_recent_folders;
                let rows: Vec<FolderRow> = folders
                    .iter()
                    .filter(|folder| !hidden.contains(&PathBuf::from(&folder.path)))
                    .take(5)
                    .map(|folder| FolderRow {
                        id: folder.id as i32,
                        name: folder.name.clone().into(),
                        path: display_path(std::path::Path::new(&folder.path)).into(),
                        count: folder.count as i32,
                    })
                    .collect();
                if !self.folder_model.iter().eq(rows.iter().cloned()) {
                    self.folder_model.set_vec(rows);
                }
                self.rebuild_library();
                self.app().set_db_stats(stats.into());
            }
            AppEvent::CacheMaintained { cleared, budget, result } => {
                let app = self.ui.global::<App>();
                app.set_cache_busy(false);
                if let Ok(text) = &result { app.set_cache_stats(text.as_str().into()); }
                if cleared { self.reset_thumbnails(); }
                match result {
                    Ok(_) if cleared => self.update_toast("缩略图缓存已清理".into(), false),
                    Err(error) => self.update_toast(format!("缓存操作失败：{error}"), true),
                    _ => {}
                }
                let latest = self.core.settings.read().disk_cache_bytes();
                if latest != budget { self.maintain_cache(false); }
            }
            AppEvent::BatchRenamed { moves, history } => self.batch_renamed(moves, history),
        }
        if settings_changed {
            self.sync_settings_window();
        }
    }

    // -----------------------------------------------------------------------
    // Export / rename
    // -----------------------------------------------------------------------
    fn open_export_copy(&mut self) {
        if self.saving.is_some() {
            return;
        }
        if self.browser.selected.is_none() {
            self.set_page(5);
            return;
        }
        self.app().set_export_open(true);
    }

    fn export_confirm(&mut self, format_label: &str, quality: i32, max_w: i32, max_h: i32, policy: i32) {
        let options = actions::export_options_from_ui(
            actions::export_format_from_label(format_label),
            quality as u8,
            max_w.max(0) as u32,
            max_h.max(0) as u32,
            actions::policy_from_index(policy),
        );
        self.app().set_export_open(false);
        let target_items = self.browser.selected
            .and_then(|id| actions::image_meta_for(&self.core, id)
                .map(|meta| TaskItem { id, path: meta.path, edits: self.draft_for(id).map(EditState::export_edits), rename_target: None }))
            .into_iter()
            .collect();
        if matches!(options.output, OutputPolicy::Overwrite) {
            self.open_confirm(
                PendingConfirm::Export(target_items, options),
                "覆盖已存在的文件？",
                "导出将替换目标位置同名文件，源图不会被修改。该操作无法撤销。",
                "覆盖并导出",
                true,
            );
            return;
        }
        actions::start_export(&self.core, target_items, options, "导出 1 张图片".into());
    }

    fn confirm_accepted(&mut self) {
        let app = self.app();
        app.set_confirm_open(false);
        app.set_confirm_wait(false);
        app.set_confirm_discard(false);
        let Some(pending) = self.pending_confirm.take() else {
            return;
        };
        match pending {
            PendingConfirm::Recycle(paths) => self.perform_file_operation(paths, None, false),
            PendingConfirm::RemoveLibrary(path) => {
                let mut settings = self.core.settings_snapshot();
                settings
                    .library_roots
                    .retain(|root| display_path(root) != path.as_str());
                if self.save_libraries(settings) {
                    self.clear_clipboard_previews();
                }
            }
            PendingConfirm::Update(update) => self.download_update(update),
            PendingConfirm::SaveEdit => self.save_edit(),
            PendingConfirm::Conversion(options) => self.start_conversion(options),
            PendingConfirm::Rename(items, options) => {
                actions::start_rename(&self.core, items, options);
                self.set_page(3);
            }
            PendingConfirm::LeaveEditor(destination) => {
                self.save_destination = Some(destination);
                self.save_edit();
            }
            PendingConfirm::RetryOverwrite(id) => self.run_retry(id),
            PendingConfirm::ExitBusy => self.wait_before_exit(true),
            PendingConfirm::Exit if self.writes_pending() => self.request_exit(),
            PendingConfirm::Exit => self.close_windows(),
            PendingConfirm::Export(items, options) => {
                actions::start_export(&self.core, items, options, "导出 1 张图片".into());
            }
        }
    }

    fn writes_pending(&self) -> bool {
        self.library.files_in_flight > 0 || self.inbox.is_moving() || self.core.batches_running()
            || self.tasks.iter().any(|task| task.cancelable)
    }

    fn wait_before_exit(&mut self, cancel: bool) {
        self.cancel_confirm();
        if cancel { self.core.cancel_batches(); }
        self.exit_after_work = true;
        self.toast("文件处理结束后将自动退出".into(), false);
    }

    pub fn can_exit(&mut self) -> bool {
        if self.pending_confirm.is_some() { return false; }
        if self.writes_pending() {
            self.exit_after_work = false;
            let wait = self.core.batches_running();
            self.open_confirm(
                PendingConfirm::ExitBusy,
                "文件仍在处理中",
                "退出前会等待正在写入的文件完成。",
                if wait { "取消批处理并退出" } else { "完成后退出" },
                wait,
            );
            self.app().set_confirm_wait(wait);
            return false;
        }
        if self.ui.global::<App>().get_update_busy() {
            self.toast("正在处理更新，请稍候".into(), false);
            return false;
        }
        if self.saving.is_some() {
            self.toast("正在保存，完成后即可关闭".into(), false);
            return false;
        }
        if self.confirm_editor_leave(EditorDestination::Exit) {
            return false;
        }
        let pending = usize::from(!self.edit.params.is_identity())
            + self.drafts.values().filter(|draft| !draft.params.is_identity()).count();
        if pending == 0 {
            if let Some(window) = &self.settings_window {
                let _ = window.hide();
            }
            return true;
        }
        self.open_confirm(
            PendingConfirm::Exit,
            "关闭并丢弃未保存的编辑？",
            format!("有 {pending} 张图片的草稿尚未保存。"),
            "丢弃并关闭",
            true,
        );
        false
    }

    fn request_exit(&mut self) {
        if self.can_exit() { self.close_windows(); }
    }

    fn close_windows(&mut self) {
        if let Some(window) = &self.settings_window {
            let _ = window.hide();
        }
        let _ = self.ui.hide();
    }

    fn open_rename(&mut self) {
        self.set_page(6);
    }

    // -----------------------------------------------------------------------
    // Helpers used by wiring
    // -----------------------------------------------------------------------
    fn set_page(&mut self, page: i32) {
        if page == 4 {
            self.show_settings();
            return;
        }
        if self.saving.is_some() {
            return;
        }
        if page != 2 && self.confirm_editor_leave(EditorDestination::Page(page)) {
            return;
        }
        if self.page == page && matches!(page, 5 | 6) { return; }
        if page != 5 { self.leave_conversion_if_open(); }
        if page != 6 { self.leave_rename_if_open(); }
        if page != 1 && self.ui.window().is_fullscreen() {
            self.ui.invoke_toggle_fullscreen();
        }
        if page != 2 && self.page == 2 && self.saving.is_none() {
            self.park_editor();
        }
        if page == 2 {
            self.jump_to_editor_for_selected();
            return;
        }
        if self.page == 1 && page != 1 {
            self.clear_preview_buffer();
            self.browser.preview_items.set_vec(Vec::new());
        }
        self.page = page;
        if page != 0 && page != 1 {
            self.evict_browser_thumbs();
        }
        self.app().set_page(page);
        match page {
            0 => {
                self.flow_viewport();
                self.request_visible_thumbnails();
            }
            1 => {
                if let Some(id) = self.browser.selected {
                    self.open_preview(id);
                }
            }
            3 => self.rebuild_task_model(),
            5 => self.load_conversion(),
            6 => self.load_rename(),
            _ => {}
        }
    }

    fn toast(&mut self, message: String, error: bool) {
        let app = self.app();
        app.set_toast_in_settings(false);
        app.set_toast_message(message.into());
        app.set_toast_error(error);
        self.toast_until = Some(Instant::now() + Duration::from_secs(4));
    }

    fn remove_recent_folder(&mut self, path: PathBuf) {
        let path = path.canonicalize().unwrap_or(path);
        let mut settings = self.core.settings_snapshot();
        if settings.last_folder.as_ref().and_then(|folder| folder.canonicalize().ok()).as_ref() == Some(&path) {
            settings.last_folder = None;
        }
        if !settings.hidden_recent_folders.contains(&path) {
            settings.hidden_recent_folders.push(path);
        }
        if let Err(error) = settings.save(&gimage_core::paths::settings_path()) {
            self.toast(format!("无法移除最近文件夹：{error}"), true);
            return;
        }
        self.core.update_settings(settings);
        let core = Arc::clone(&self.core);
        std::thread::spawn(move || actions::publish_library(&core));
    }
}


// ---------------------------------------------------------------------------
// Callback wiring
// ---------------------------------------------------------------------------
//
// Slint may invoke callbacks synchronously while a model update is in flight
// (row `init`, `changed columns`, ...). Calling back into `RefCell<UiState>`
// there would re-enter the borrow. Callbacks therefore only enqueue an action;
// the UI timer executes queued actions one at a time.

pub type ActionQueue = Rc<RefCell<std::collections::VecDeque<Box<dyn FnOnce(&mut UiState)>>>>;

thread_local! {
    static ACTION_WAKER: RefCell<Option<Arc<dyn Fn() + Send + Sync>>> = const { RefCell::new(None) };
}

pub fn set_action_waker(waker: Option<Arc<dyn Fn() + Send + Sync>>) {
    ACTION_WAKER.with(|cell| *cell.borrow_mut() = waker);
}

pub(super) fn wake_ui_action() {
    ACTION_WAKER.with(|cell| {
        if let Some(waker) = cell.borrow().as_ref() {
            waker();
        }
    });
}

fn push(queue: &ActionQueue, action: impl FnOnce(&mut UiState) + 'static) {
    if let Ok(mut queue) = queue.try_borrow_mut() {
        queue.push_back(Box::new(action));
    }
    wake_ui_action();
}

impl UiState {
    fn reveal(&mut self, id: i64) {
        if let Some(meta) = actions::image_meta_for(&self.core, id) {
            reveal_in_explorer(&meta.path);
        }
    }

    fn copy_to_clipboard(
        &mut self,
        message: &str,
        copy: impl FnOnce(&mut arboard::Clipboard) -> Result<(), arboard::Error>,
    ) {
        let result = (|| {
            if self.clipboard.is_none() {
                self.clipboard = Some(arboard::Clipboard::new()?);
            }
            copy(self.clipboard.as_mut().unwrap())
        })();
        match result {
            Ok(()) => {
                self.record_clipboard_write();
                self.toast(message.to_owned(), false);
            }
            Err(error) => self.toast(format!("无法写入剪贴板：{error}"), true),
        }
    }

    fn copy_text(&mut self, text: String) {
        self.copy_to_clipboard("已复制", |clipboard| clipboard.set_text(text));
    }

    fn copy_files_to_clipboard(&mut self, paths: &[PathBuf], cut: bool) {
        match crate::transfer::put_clipboard(paths, cut) {
            Ok(()) => {
                self.record_clipboard_write();
                self.ui.global::<App>().set_clipboard_has_files(true);
                self.toast(Self::clipboard_toast(paths, cut), false);
            }
            Err(error) => self.toast(error, true),
        }
    }

    pub(super) fn file_copy_path_text(&self, id: i64, path: &std::path::Path) -> Option<String> {
        // A browser context action on a marked item applies to the whole
        // selection. Preview/editor and a clicked unmarked item remain single-file.
        if self.page == 0 && self.browser.marked.contains(&id)
            && self.browser.marked.len() + self.browser.marked_folders.len() > 1
        {
            let paths = self.selection_paths_with_missing(Some(id), true);
            return (!paths.is_empty()).then(|| copied_paths_text(&paths));
        }
        Some(display_path(path))
    }

    fn file_action(&mut self, id: i64, action: &str) {
        let Some(meta) = actions::image_meta_for(&self.core, id) else {
            return;
        };
        match action {
            "context-convert" | "context-rename" => {
                if !self.browser.marked.contains(&id) {
                    self.workbench_file = Some(TaskItem { id, path: meta.path, edits: None, rename_target: None });
                }
                self.set_page(if action == "context-convert" { 5 } else { 6 });
                self.workbench_file = None;
            }
            "preview" => self.open_preview(id),
            "edit" => self.open_editor(id),
            "open" => self.open_default_app(meta.path),
            "fullscreen" => {
                self.open_preview(id);
                if self.page == 1 && !self.ui.window().is_fullscreen() { self.ui.invoke_toggle_fullscreen(); }
            }
            "rename" => {
                if self.page == 1 { self.set_page(0); }
                self.request_file_rename(meta.path);
            }
            "cover" => self.set_folder_cover(meta.path),
            "hide" => self.set_asset_visibility(meta.path),
            "recycle" => {
                if self.browser.query_pending || self.browser.pending_reload.is_some() { return; }
                if self.page == 1 { self.set_page(0); }
                self.confirm_recycle(self.selection_paths(Some(id)));
            }
            "open-with" => {
                if let Err(error) = crate::native::open_with(&meta.path) {
                    self.toast(error, true);
                }
            }
            "print" | "wallpaper" => {
                let wallpaper = action == "wallpaper";
                let owner = crate::native::owner();
                let core = Arc::clone(&self.core);
                std::thread::spawn(move || {
                    let result = core.engine.render(&meta.path, &EditParams::default(), None)
                        .map_err(|error| error.user_message())
                        .and_then(|image| if wallpaper {
                            crate::native::wallpaper(&core, &image)
                        } else {
                            crate::native::print(&image, &file_name_of(&meta.path), owner)
                        });
                    match result {
                        Ok(true) => core.toast(if wallpaper { "已设置桌面背景" } else { "已提交打印" }, false),
                        Ok(false) => {}
                        Err(error) => core.toast(error, true),
                    }
                });
            }
            "reveal" => reveal_in_explorer(&meta.path),
            "properties" => {
                if let Err(error) = crate::native::file_properties(&meta.path) {
                    self.toast(error, true);
                }
            }
            "copy-path" => {
                if let Some(text) = self.file_copy_path_text(id, &meta.path) {
                    self.copy_text(text);
                }
            }
            "copy-name" => self.copy_text(file_name_of(&meta.path)),
            "copy-file" | "cut-file" => {
                let cut = action == "cut-file";
                let paths = self.selection_paths(Some(id));
                if paths.is_empty() {
                    return;
                }
                self.copy_files_to_clipboard(&paths, cut);
            }
            "copy-image" => {
                let core = Arc::clone(&self.core);
                let params = if self.page == 2 {
                    self.draft_for(id).map(|draft| draft.params.clone()).unwrap_or_default()
                } else {
                    EditParams::default()
                };
                std::thread::spawn(move || {
                    let result = core
                        .engine
                        .render(&meta.path, &params, None)
                        .map_err(|error| error.user_message());
                    core.emit(AppEvent::CopyImage(result));
                });
            }
            "export" if meta.format.is_video() => {
                if let Some(destination) = rfd::FileDialog::new().set_title("导出素材到").pick_folder() {
                    self.transfer_to(vec![meta.path], destination, false);
                }
            }
            "export" => {
                self.select(id);
                self.open_export_copy();
            }
            _ => {}
        }
    }

    fn open_default_app(&mut self, path: PathBuf) {
        let core = Arc::clone(&self.core);
        let generation = self.generation;
        let name = file_name_of(&path);
        if let Err(error) = std::thread::Builder::new().name("gimage-open-file".into()).spawn(move || {
            if let Err(error) = crate::native::open_default(&path) {
                let missing = path.metadata().is_err_and(|error| error.kind() == std::io::ErrorKind::NotFound);
                core.emit(AppEvent::OpenFileFailed { generation, path, error, missing });
            }
        }) {
            self.toast(format!("无法打开「{name}」：{error}"), true);
        }
    }

    fn report_open_failure(&mut self, path: &std::path::Path, error: &str, missing: bool) {
        let name = file_name_of(path);
        let detail = if missing { "文件可能已改名、移动或删除。" } else { error };
        self.toast(format!("无法打开「{name}」：{detail}"), true);
    }

    fn cancel_confirm(&mut self) {
        self.pending_confirm = None;
        let app = self.app();
        app.set_confirm_open(false);
        app.set_confirm_wait(false);
        app.set_confirm_discard(false);
    }
}

fn platform_window_icon() -> Option<slint::Image> {
    #[cfg(windows)]
    const BYTES: &[u8] = include_bytes!("../../ui/assets/gimage-windows.png");
    #[cfg(not(windows))]
    const BYTES: &[u8] = include_bytes!("../../ui/assets/gimage.png");
    gimage_engine::decode_rgba_bytes(BYTES).map(|image| to_slint_image(&image))
}

pub fn wire(ui: &MainWindow, queue: ActionQueue) {
    library::wire(ui, Rc::clone(&queue));
    inbox::wire(ui, &queue);
    let app = ui.global::<App>();
    {
        let queue = Rc::clone(&queue);
        app.on_mark_tool_changed(move |tool| push(&queue, move |s| s.select_mark_tool(tool)));
    }
    {
        let queue = Rc::clone(&queue);
        app.on_mark_event(move |event, x, y, w, h, shift| {
            push(&queue, move |s| s.mark_event(event, x, y, w, h, shift))
        });
    }

    {
        let queue = Rc::clone(&queue);
        app.on_file_action(move |id, action| {
            push(&queue, move |s| {
                s.file_action(i64::from(id), action.as_str())
            })
        });
    }
    {
        let queue = Rc::clone(&queue);
        app.on_folder_action(move |path, action| {
            push(&queue, move |s| {
                let path = PathBuf::from(path.as_str());
                if action == "copy-path" {
                    s.copy_text(display_path(&path));
                }
                if action == "open" {
                    open_folder_in_shell(&path);
                }
                if action == "browse" {
                    s.open_folder_at(path.clone(), true);
                }
                if action == "remove" {
                    s.remove_recent_folder(path);
                }
            })
        });
    }
    {
        let queue = Rc::clone(&queue);
        app.on_copy_text(move |value| push(&queue, move |s| s.copy_text(value.to_string())));
    }

    macro_rules! simple {
        ($method:ident, |$state:ident| $body:expr) => {{
            let queue = Rc::clone(&queue);
            app.$method(move || {
                let queue = Rc::clone(&queue);
                push(&queue, |$state: &mut UiState| $body);
            });
        }};
    }

    simple!(on_open_folder, |s| s.open_folder_dialog());
    simple!(on_open_image, |s| s.open_image_dialog());
    simple!(on_save_edit, |s| s.confirm_save_edit());
    simple!(on_exit_requested, |s| s.request_exit());
    simple!(on_clipboard_path_preview, |s| s.clipboard_path_action(true));
    simple!(on_clipboard_path_dismissed, |s| s.clipboard_path_action(false));
    {
        let queue = Rc::clone(&queue);
        app.on_preview_detail_changed(move |detail| {
            push(&queue, move |s| s.set_preview_detail(detail));
        });
    }
    simple!(on_choose_mark_color, |s| {
        let app = s.ui.global::<App>();
        if let Some(color) = crate::native::choose_color(app.get_mark_ink()) {
            app.set_mark_ink(color);
            app.set_mark_color(-1);
        }
    });
    {
        let weak = ui.as_weak();
        app.on_refresh_clipboard(move || {
            if let Some(ui) = weak.upgrade() {
                ui.global::<App>().set_clipboard_has_files(crate::transfer::has_clipboard_files());
            }
        });
    }
    {
        let queue = Rc::clone(&queue);
        app.on_video_command(move |command, value| {
            push(&queue, move |s| {
                if let Some(video) = s.video.as_mut()
                    && let Err(error) = video.command(command.as_str(), value)
                {
                    s.toast(error, true);
                }
            });
        });
    }
    simple!(on_refresh, |s| s.refresh());
    simple!(on_load_more, |s| s.load_more());
    simple!(on_undo, |s| s.undo());
    simple!(on_redo, |s| s.redo());
    simple!(on_prev_image, |s| s.navigate(-1));
    simple!(on_next_image, |s| s.navigate(1));
    {
        let queue = Rc::clone(&queue);
        app.on_preview_edge(move |end| push(&queue, move |s| s.preview_edge(end)));
    }
    simple!(on_open_export, |s| s.open_export_copy());
    simple!(on_clear_all_filters, |s| s.clear_all_filters());
    simple!(on_open_batch_export, |s| s.set_page(5));
    simple!(on_select_all, |s| s.select_all_browser());
    simple!(on_clear_marked, |s| s.clear_browser_selection());
    {
        let queue = Rc::clone(&queue);
        app.on_scan_depth_changed(move |depth| push(&queue, move |s| s.change_scan_depth(depth)));
    }
    {
        let queue = Rc::clone(&queue);
        app.on_task_show_errors(move |id| push(&queue, move |s| s.show_task_errors(id)));
    }
    {
        let queue = Rc::clone(&queue);
        app.on_task_open_directory(move |id| push(&queue, move |s| s.open_task_directory(id)));
    }
    simple!(on_convert_add_files, |s| s.conversion_add_files());
    {
        let queue = Rc::clone(&queue);
        app.on_convert_scope_changed(move |scope| push(&queue, move |s| s.change_conversion_scope(scope)));
    }
    {
        let queue = Rc::clone(&queue);
        app.on_convert_remove(move |index| push(&queue, move |s| s.remove_conversion_file(index)));
    }
    simple!(on_convert_pick_folder, |s| s.choose_conversion_directory());
    simple!(on_convert_open_folder, |s| s.open_conversion_directory());
    simple!(on_convert_reset_folder, |s| s.reset_conversion_directory());
    simple!(on_convert_start, |s| s.confirm_conversion());
    simple!(on_convert_changed, |s| s.schedule_conversion_preview());
    {
        let queue = Rc::clone(&queue);
        app.on_convert_preset(move |index| push(&queue, move |s| s.select_conversion_preset(index)));
    }
    {
        let queue = Rc::clone(&queue);
        app.on_convert_select(move |index| {
            push(&queue, move |s| s.select_conversion(index));
        });
    }
    simple!(on_open_rename, |s| s.open_rename());
    simple!(on_rename_changed, |s| s.schedule_rename_preview());
    simple!(on_rename_add_files, |s| s.rename_add_files());
    {
        let queue = Rc::clone(&queue);
        app.on_rename_scope_changed(move |scope| push(&queue, move |s| s.change_rename_scope(scope)));
    }
    {
        let queue = Rc::clone(&queue);
        app.on_rename_remove(move |index| push(&queue, move |s| s.remove_rename_row(index)));
    }
    simple!(on_rename_reset_rules, |s| s.reset_rename_rules());
    simple!(on_rename_apply, |s| s.confirm_rename_plan());
    simple!(on_settings_apply, |s| s.settings_apply());
    simple!(on_check_updates, |s| s.check_updates(false));
    simple!(on_cache_clear, |s| s.maintain_cache(true));
    simple!(on_open_data_folder, |s| s.open_data_folder());
    simple!(on_file_associations, |s| {
        if let Err(error) = crate::native::file_associations() {
            s.toast(error, true);
        }
    });
    simple!(on_confirm_accepted, |s| s.confirm_accepted());
    simple!(on_confirm_discarded, |s| s.discard_edit_and_leave());
    simple!(on_confirm_export, |s| {
        if matches!(s.pending_confirm, Some(PendingConfirm::LeaveEditor(_))) {
            s.cancel_confirm();
            s.open_export_copy();
        }
    });
    simple!(on_confirm_canceled, |s| s.cancel_confirm());
    simple!(on_confirm_waiting, |s| {
        if matches!(s.pending_confirm, Some(PendingConfirm::ExitBusy)) { s.wait_before_exit(false); }
    });
    simple!(on_tasks_clear_finished, |s| s.clear_finished_tasks());
    simple!(on_rotate_cw, |s| s.apply_params(|params| params.rotation = params.rotation.rotate_cw()));
    simple!(on_rotate_ccw, |s| s.apply_params(|params| params.rotation = params.rotation.rotate_ccw()));
    simple!(on_flip_horizontal, |s| s.apply_params(|params| params.flip_horizontal = !params.flip_horizontal));
    simple!(on_flip_vertical, |s| s.apply_params(|params| params.flip_vertical = !params.flip_vertical));
    simple!(on_clear_crop, |s| s.apply_params(|params| params.crop = None));
    simple!(on_toggle_crop_mode, |s| s.toggle_crop_mode());
    simple!(on_reset_edits, |s| {
        if s.edit.id >= 0 && s.saving.is_none() {
            s.cancel_mark();
            s.edit.params = EditParams::default();
            s.push_history();
            s.sync_params_ui();
            s.schedule_edit_render();
        }
    });

    {
        let queue = Rc::clone(&queue);
        app.on_page_requested(move |page| {
            let queue = Rc::clone(&queue);
            push(&queue, move |s| {
                if page == 0 && s.page == 1 { s.close_browser_preview(); }
                else { s.set_page(page); }
            });
        });
    }
    {
        let queue = Rc::clone(&queue);
        app.on_select_child_folder(move |path| {
            push(&queue, move |s| s.select_child_folder(path.as_str()));
        });
    }
    {
        let queue = Rc::clone(&queue);
        app.on_folder_card_clicked(move |path, mode| {
            push(&queue, move |s| s.click_folder_card(path.as_str(), SelectionMode::card(mode)));
        });
    }
    {
        let queue = Rc::clone(&queue);
        app.on_open_folder_path(move |path| {
            let queue = Rc::clone(&queue);
            let path = PathBuf::from(path.to_string());
            push(&queue, move |s| {
                if s.browsing_inbox() && let Ok(path) = path.canonicalize() && s.inbox_config_for(&path).is_some() {
                    s.open_inbox_folder(path, None, false);
                } else { s.open_folder(path); }
            });
        });
    }
    {
        let queue = Rc::clone(&queue);
        app.on_subasset_viewport(move |first, end| {
            push(&queue, move |s| s.update_subasset_viewport(first.max(0) as usize..end.max(first).max(0) as usize));
        });
    }
    {
        let queue = Rc::clone(&queue);
        app.on_subassets_toggle(move || push(&queue, |s| s.toggle_subassets()));
    }
    {
        let queue = Rc::clone(&queue);
        app.on_subassets_fold(move |folded| {
            push(&queue, move |s| {
                s.app().set_child_assets_collapsed(folded);
                if folded {
                    if s.split_active() {
                        // Hidden descendants must not remain selected for a bulk action.
                        let main = s.main_entry_len();
                        let allowed: HashSet<_> = s.browser.entries[..main].iter().map(|entry| entry.meta.id).collect();
                        let marked = s.browser.marked.intersection(&allowed).copied().collect();
                        s.set_grid_marks(marked, s.browser.marked_folders.clone());
                        if s.browser.selected.is_some_and(|id| !allowed.contains(&id)) { s.clear_selection(); }
                        s.browser.selection_anchor = None;
                    }
                    s.update_subasset_viewport(0..0);
                }
                else { s.request_visible_thumbnails(); }
            });
        });
    }
    search_ui::wire(ui, Rc::clone(&queue));
    {
        let queue = Rc::clone(&queue);
        app.on_sort_changed(move |index, descending| {
            let queue = Rc::clone(&queue);
            push(&queue, move |s| s.update_sort(index, descending));
        });
    }
    {
        let queue = Rc::clone(&queue);
        app.on_favorites_filter_changed(move |only| {
            let queue = Rc::clone(&queue);
            push(&queue, move |s| s.set_favorites_filter(only));
        });
    }
    {
        let queue = Rc::clone(&queue);
        app.on_columns_changed(move |columns| {
            let queue = Rc::clone(&queue);
            push(&queue, move |s| s.on_columns(columns));
        });
    }
    {
        let queue = Rc::clone(&queue);
        app.on_format_chip_clicked(move |label| {
            let queue = Rc::clone(&queue);
            let label = label.to_string();
            push(&queue, move |s| s.toggle_format_filter(&label));
        });
    }
    {
        let queue = Rc::clone(&queue);
        let ui = ui.as_weak();
        app.on_folder_viewport(move |first, end| {
            let Some(ui) = ui.upgrade() else { return; };
            let visit = ui.global::<App>().get_browser_visit();
            push(&queue, move |s| {
                if s.ui.global::<App>().get_browser_visit() == visit {
                    s.set_folder_viewport(first.max(0) as usize..end.max(first).max(0) as usize);
                }
            });
        });
    }
    {
        let queue = Rc::clone(&queue);
        app.on_view_resized(move || push(&queue, |s| {
            if s.page == 0 && s.ui.global::<App>().get_card_size_level() > 8 {
                s.request_visible_thumbnails();
            }
        }));
    }
    {
        let queue = Rc::clone(&queue);
        app.on_view_changed(move || push(&queue, |s| s.change_view()));
    }
    {
        let queue = Rc::clone(&queue);
        app.on_layout_changed(move |index| push(&queue, move |s| s.change_layout(index)));
    }
    {
        let queue = Rc::clone(&queue);
        let queued = Rc::new(std::cell::Cell::new(false));
        app.on_flow_viewport(move || {
            if queued.replace(true) { return; }
            let queued = Rc::clone(&queued);
            push(&queue, move |s| {
                queued.set(false);
                s.flow_viewport();
            });
        });
    }
    {
        let queue = Rc::clone(&queue);
        let ui = ui.as_weak();
        app.on_browser_viewport(move |first, end| {
            let Some(ui) = ui.upgrade() else { return; };
            let visit = ui.global::<App>().get_browser_visit();
            push(&queue, move |s| {
                let app = s.ui.global::<App>();
                if s.page == 0 && app.get_browser_layout() == 0 && app.get_browser_visit() == visit {
                    s.update_thumbnail_viewport(first.max(0) as usize..end.max(first).max(0) as usize);
                }
            });
        });
    }
    {
        let queue = Rc::clone(&queue);
        app.on_cell_clicked(move |id, mode| {
            push(&queue, move |s| s.select_browser_cell(id as i64, SelectionMode::card(mode)));
        });
    }
    {
        let queue = Rc::clone(&queue);
        app.on_cell_double_clicked(move |id| {
            let queue = Rc::clone(&queue);
            push(&queue, move |s| {
                if !s.browser.query_pending && s.browser.pending_reload.is_none() {
                    s.open_preview(id as i64);
                }
            });
        });
    }
    {
        let queue = Rc::clone(&queue);
        app.on_star_clicked(move |id| {
            let queue = Rc::clone(&queue);
            push(&queue, move |s| s.toggle_favorite(id as i64));
        });
    }
    {
        let queue = Rc::clone(&queue);
        app.on_reveal_in_explorer(move |id| {
            let queue = Rc::clone(&queue);
            push(&queue, move |s| s.reveal(id as i64));
        });
    }
    {
        let queue = Rc::clone(&queue);
        app.on_edit_param_changed(move |field, value| {
            let queue = Rc::clone(&queue);
            let field = field.to_string();
            push(&queue, move |s| s.edit_param(&field, value));
        });
    }
    {
        let queue = Rc::clone(&queue);
        app.on_apply_crop(move |x, y, w, h| {
            let queue = Rc::clone(&queue);
            push(&queue, move |s| s.apply_crop_rect(x, y, w, h));
        });
    }
    {
        let queue = Rc::clone(&queue);
        app.on_crop_preset(move |preset| {
            let queue = Rc::clone(&queue);
            push(&queue, move |s| s.crop_preset(preset));
        });
    }
    {
        let queue = Rc::clone(&queue);
        app.on_export_confirm(move |format, quality, max_w, max_h, policy| {
            let queue = Rc::clone(&queue);
            let format = format.to_string();
            push(&queue, move |s| {
                s.export_confirm(&format, quality, max_w, max_h, policy)
            });
        });
    }
    {
        let queue = Rc::clone(&queue);
        app.on_task_cancel(move |id| {
            let queue = Rc::clone(&queue);
            push(&queue, move |s| s.cancel_task(id as i64));
        });
    }
    {
        let queue = Rc::clone(&queue);
        app.on_task_retry(move |id| {
            let queue = Rc::clone(&queue);
            push(&queue, move |s| s.retry_task(id as i64));
        });
    }
    {
        let queue = Rc::clone(&queue);
        app.on_theme_toggled(move |dark| {
            let queue = Rc::clone(&queue);
            push(&queue, move |s| s.set_theme(dark));
        });
    }
}

pub fn setup_initial_library(state: &mut UiState, startup_path: Option<PathBuf>, workbench: Option<i32>) {
    let core = Arc::clone(&state.core);
    let _ = std::thread::Builder::new()
        .name("gimage-library-init".into())
        .spawn(move || actions::publish_library(&core));
    if state.core.settings_snapshot().check_updates_on_startup { state.check_updates(true); }
    if workbench == Some(6) {
        state.set_page(6);
        if let Some(path) = startup_path {
            state.rename_open_path(path);
        }
        return;
    }
    if let Some(path) = startup_path.as_ref().filter(|path| path.is_file()) {
        state.open_indexed_image(path.clone(), workbench);
        return;
    }
    if let (Some(path), Some(page)) = (&startup_path, workbench) {
        if path.is_dir() {
            state.open_folder_at(path.clone(), true);
            state.set_page(page);
        } else {
            state.toast("找不到所选文件或文件夹".into(), true);
        }
        return;
    }
    if let Some(folder) = startup_path.filter(|folder| folder.is_dir()) {
        state.open_folder_at(folder, true);
    } else if let Some(folder) = state.core.settings_snapshot().last_folder.filter(|folder| folder.is_dir()) {
        state.open_folder(folder);
    }
}


#[cfg(test)]
mod update_dialog_tests {
    use super::*;
    use i_slint_backend_testing::ElementHandle;

    #[test]
    fn thumbnail_session_switch_discards_pending_and_late_results() {
        let temp = tempfile::tempdir().unwrap();
        let (events, event_rx) = crossbeam_channel::unbounded();
        let (thumbs, _thumb_rx) = crossbeam_channel::bounded(2);
        let (renders, _render_rx) = crossbeam_channel::unbounded();
        let (probes, _probe_rx) = crossbeam_channel::unbounded();
        let core = AppCore::new(
            Arc::new(gimage_engine::RustImageEngine::new(Default::default())),
            Arc::new(gimage_cache::ThumbnailCache::new(temp.path().join("cache"), 1024 * 1024).unwrap()),
            gimage_catalog::Catalog::open_in_memory().unwrap(), Settings::default(),
            events, event_rx, thumbs, renders, probes, temp.path().to_owned(),
        );
        let open = |generation, name: &str| {
            let path = temp.path().join(name);
            core.set_session(Some(crate::core::FolderSession {
                id: 1, generation, path: path.clone(), total: 2, temporary_catalog: None,
                sort: Default::default(), filter: Default::default(),
            }));
            ThumbRequest {
                generation, cache_epoch: core.cache.epoch(), px: core.settings_snapshot().thumbnail_px,
                path: path.join("same.png"), size_bytes: 8, mtime_ns: 0,
            }
        };
        let asset = ThumbTarget::Asset { id: 1, index: 0 };
        let old = open(1, "old");
        core.schedule_thumbnails(1, vec![
            (old.clone(), asset.clone()),
            (ThumbRequest { path: temp.path().join("old/queued.png"), ..old.clone() }, ThumbTarget::Preview(2)),
        ]);
        assert_eq!(core.take_thumbnail(), Some(old.clone()));
        let new = open(2, "new");
        assert!(core.take_thumbnail().is_none());
        core.schedule_thumbnails(2, vec![
            (new.clone(), asset),
            (new.clone(), ThumbTarget::Folder { path: "new".into(), slot: 0 }),
        ]);
        assert_eq!(core.take_thumbnail(), Some(new.clone()));
        assert!(core.take_thumbnail().is_none());
        assert!(core.finish_thumbnail(&old, true).is_empty());
        let progress = core.thumbnail_progress(2).unwrap();
        assert_eq!((progress.total, progress.running, progress.done, progress.failed), (1, 1, 0, 0));
        assert_eq!(core.finish_thumbnail(&new, false).len(), 2);
        assert_eq!(core.thumbnail_progress(2).unwrap().done, 1);
    }

    #[test]
    fn routine_tasks_disappear_after_finishing_and_actionable_results_remain() {
        i_slint_backend_testing::init_no_event_loop();
        let ui = MainWindow::new().unwrap();
        let temp = tempfile::tempdir().unwrap();
        let (events, event_rx) = crossbeam_channel::unbounded();
        let (thumbs, _thumb_rx) = crossbeam_channel::unbounded();
        let (renders, _render_rx) = crossbeam_channel::unbounded();
        let (probes, _probe_rx) = crossbeam_channel::unbounded();
        let core = Arc::new(AppCore::new(
            Arc::new(gimage_engine::RustImageEngine::new(Default::default())),
            Arc::new(gimage_cache::ThumbnailCache::new(temp.path().join("cache"), 1024 * 1024).unwrap()),
            gimage_catalog::Catalog::open_in_memory().unwrap(), Settings::default(),
            events, event_rx, thumbs, renders, probes, temp.path().to_owned(),
        ));
        let mut state = UiState::new(Arc::clone(&core), &ui);
        let app = ui.global::<App>();
        state.start_scan_task();
        assert_eq!(app.get_active_tasks(), 1);
        state.background_task(SCAN_TASK, "扫描文件", "", 2, 0, 0, 0);
        state.background_task(UPDATE_CHECK_TASK, "检查版本更新", "", 2, 0, 0, 0);
        assert_eq!(app.get_tasks().row_count(), 0);
        assert!(!app.get_task_completed());

        let epoch = core.cache.epoch();
        let px = core.settings_snapshot().thumbnail_px;
        core.schedule_thumbnails(state.generation, vec![(ThumbRequest {
            generation: state.generation, cache_epoch: epoch, px,
            path: temp.path().join("image.png"),
            size_bytes: 0, mtime_ns: 0,
        }, ThumbTarget::Asset { id: 1, index: 0 })]);
        state.tick_task_status(Instant::now());
        assert_eq!(app.get_active_tasks(), 1);
        let request = core.take_thumbnail().unwrap();
        core.finish_thumbnail(&request, true);
        state.tick_task_status(Instant::now());
        assert_eq!(app.get_tasks().row_count(), 0);
        assert!(!app.get_task_completed());

        state.background_task(SCAN_TASK, "扫描文件", "目录不可访问", 4, 0, 0, 0);
        state.update_task(TaskSnapshot {
            id: 1, title: "批量导出".into(), detail: "".into(), status: "已完成".into(),
            progress: 1.0, done: 5, total: 5, failed: 0, state: 2,
            cancelable: false, retryable: false,
        }, true);
        assert_eq!(app.get_active_tasks(), 0);
        assert_eq!(app.get_tasks().row_count(), 2);
        assert!(app.get_task_completed());
    }

    #[test]
    fn update_confirmation_and_status_are_shown_in_only_one_window() {
        i_slint_backend_testing::init_no_event_loop();
        let ui = MainWindow::new().unwrap();
        ui.show().unwrap();
        let temp = tempfile::tempdir().unwrap();
        let (events, event_rx) = crossbeam_channel::unbounded();
        let (thumbs, _thumb_rx) = crossbeam_channel::unbounded();
        let (renders, _render_rx) = crossbeam_channel::unbounded();
        let (probes, _probe_rx) = crossbeam_channel::unbounded();
        let settings = Settings {
            watch_directories: vec![gimage_core::WatchDirectory {
                path: PathBuf::from(display_path(temp.path())),
                recursive: true,
            }],
            ..Default::default()
        };
        let core = Arc::new(AppCore::new(
            Arc::new(gimage_engine::RustImageEngine::new(Default::default())),
            Arc::new(gimage_cache::ThumbnailCache::new(temp.path().join("cache"), 1024 * 1024).unwrap()),
            gimage_catalog::Catalog::open_in_memory().unwrap(), settings,
            events, event_rx, thumbs, renders, probes, temp.path().to_owned(),
        ));
        let mut state = UiState::new(core, &ui);
        assert_eq!(state.core.settings_snapshot().watch_directories[0].path, temp.path().canonicalize().unwrap());
        state.show_settings();
        let app = ui.global::<App>();
        state.update_checked(Ok(None), false);
        assert!(app.get_toast_in_settings());
        state.sync_settings_window();
        let settings = state.settings_window.as_ref().unwrap().clone_strong();
        assert_eq!(settings.global::<App>().get_toast_message(), "已是最新版本");
        let asset = format!("GImage-9.0.0-{}", updater::asset_suffix());
        let release = serde_json::json!({
            "tag_name": "v9.0.0", "draft": false, "prerelease": false,
            "assets": [{"name": asset,
                "browser_download_url": format!("https://github.com/firmme/GImage/releases/download/v9.0.0/{asset}"),
                "size": 1, "digest": format!("sha256:{}", "a".repeat(64))}]
        });
        let result = updater::release_from_json(&serde_json::to_vec(&release).unwrap(), "firmme/GImage", &semver::Version::new(0, 3, 4));
        state.handle_event(AppEvent::UpdateChecked { result, automatic: false });
        assert!(app.get_confirm_in_settings());
        assert!(ElementHandle::find_by_accessible_label(&ui, "下载并更新").next().is_none());
        assert!(ElementHandle::find_by_accessible_label(&settings, "下载并更新").next().is_some());
        settings.invoke_dismiss();
        assert!(!app.get_confirm_in_settings());
        assert!(ElementHandle::find_by_accessible_label(&ui, "下载并更新").next().is_some());
    }
    fn browser_fixture() -> (tempfile::TempDir, Arc<AppCore>, MainWindow, UiState, ActionQueue) {
        let temp = tempfile::tempdir().unwrap();
        let (events, event_rx) = crossbeam_channel::unbounded();
        let (thumbs, thumb_rx) = crossbeam_channel::bounded(8);
        let (renders, _render_rx) = crossbeam_channel::unbounded();
        let (probes, _probe_rx) = crossbeam_channel::unbounded();
        let core = Arc::new(AppCore::new(
            Arc::new(gimage_engine::RustImageEngine::new(Default::default())),
            Arc::new(gimage_cache::ThumbnailCache::new(temp.path().join("cache"), 24 << 20).unwrap()),
            gimage_catalog::Catalog::open_in_memory().unwrap(), Settings::default(),
            events, event_rx, thumbs, renders, probes, temp.path().to_owned(),
        ));
        i_slint_backend_testing::init_no_event_loop();
        let ui = MainWindow::new().unwrap();
        ui.window().set_size(slint::PhysicalSize::new(1200, 750));
        ui.show().unwrap();
        let state = UiState::new(Arc::clone(&core), &ui);
        let queue: ActionQueue = Default::default();
        wire(&ui, Rc::clone(&queue));
        crate::thumbnails::spawn_thumbnail_workers(Arc::clone(&core), thumb_rx, 2);
        (temp, core, ui, state, queue)
    }

    #[test]
    fn overdue_folder_watch_does_not_spin_while_modal_or_scan_blocks_refresh() {
        let (temp, core, ui, mut state, _queue) = browser_fixture();
        let app = ui.global::<App>();
        let watch = crate::folder_watch::FolderWatch::new(temp.path(), 1, state.generation).unwrap();
        let now = Instant::now();
        watch.mark_pending_at(now - Duration::from_secs(2));
        *core.folder_watch.lock() = Some(watch);
        state.page = 0;
        for blocked in [0, 1, 2] {
            app.set_scanning(blocked == 0);
            app.set_export_open(blocked == 1);
            app.set_confirm_open(blocked == 2);
            assert!(!state.folder_refresh_allowed());
            assert!(state.next_tick_delay(now).unwrap() >= Duration::from_millis(200));
        }
        app.set_scanning(false);
        app.set_export_open(false);
        app.set_confirm_open(false);
        assert_eq!(state.next_tick_delay(now), Some(Duration::ZERO));
    }

    #[test]
    fn unindexed_files_have_no_editor_draft_and_active_jobs_guard_exit() {
        let (_temp, core, ui, mut state, _queue) = browser_fixture();
        assert!(state.draft_for(-1).is_none());
        let (id, token) = core.register_task();
        assert!(!state.can_exit());
        assert!(ui.global::<App>().get_confirm_wait());
        state.confirm_accepted();
        assert!(token.is_cancelled());
        assert!(state.exit_after_work);
        core.tasks.lock().remove(&id);
    }

    #[test]
    fn dropped_conversion_retry_does_not_replace_a_successful_source() {
        let (temp, core, ui, mut state, queue) = browser_fixture();
        let first = temp.path().join("a.png");
        let protected = temp.path().join("a-export.png");
        for (path, red) in [(&first, 30), (&protected, 210)] {
            image::RgbaImage::from_pixel(2, 2, image::Rgba([red, 20, 40, 255])).save(path).unwrap();
        }
        let original = std::fs::read(&protected).unwrap();
        let app = ui.global::<App>();
        state.set_page(5);
        state.conversion_drop_paths(vec![first, protected.clone()]);
        browser_wait(&mut state, &queue, Duration::from_secs(5), |_| {
            !app.get_convert_loading() && app.get_convert_files().row_count() == 2
        });
        state.start_conversion(ExportOptions {
            format: ExportFormat::Png, output: OutputPolicy::Overwrite, ..Default::default()
        });
        browser_wait(&mut state, &queue, Duration::from_secs(5), |s| {
            s.tasks.iter().any(|task| task.state == 3 && task.failed == 1)
        });
        assert!(temp.path().join("a-export-export.png").is_file());
        let id = state.tasks.iter().find(|task| task.retryable).unwrap().id;
        state.retry_task(id as i64);
        assert!(app.get_confirm_open());
        state.confirm_accepted();
        browser_wait(&mut state, &queue, Duration::from_secs(5), |s| {
            s.tasks.iter().any(|task| task.id != id && task.state == 4 && task.failed == 1)
        });
        assert_eq!(std::fs::read(protected).unwrap(), original);
        state.clear_finished_tasks();
        assert!(core.tasks.lock().is_empty());
    }

    fn browser_wait(state: &mut UiState, queue: &ActionQueue, timeout: Duration, mut done: impl FnMut(&UiState) -> bool) {
        let deadline = Instant::now() + timeout;
        loop {
            for _ in 0..32 {
                let action = queue.borrow_mut().pop_front();
                if let Some(action) = action { action(state); } else { break; }
            }
            state.tick();
            i_slint_backend_testing::mock_elapsed_time(Duration::from_millis(16));
            if done(state) { return; }
            if Instant::now() >= deadline {
                let app = state.ui.global::<App>();
                panic!("browser timed out: folders={} with_sources={} with_cover={} folder_viewport={:?} entries={} thumb={} viewport={:?} scroll={}",
                    state.browser.folder_covers.len(), state.browser.folder_covers.iter().filter(|c|!c.sources.is_empty()).count(),
                    app.get_child_folders().iter().filter(|c| c.covers.iter().any(|cover| cover.size().width > 0)).count(),
                    state.browser.visible_folders, state.browser.entries.len(), state.browser.entries.iter().filter(|e|e.thumb.is_some()).count(),
                    state.browser.visible_rows, app.get_file_grid_scroll());
            }
            std::thread::sleep(Duration::from_millis(12));
        }
    }

    #[test]
    fn masonry_first_paint_and_scroll_reuse() {
        check_flow_first_paint_and_scroll(gimage_core::BrowserLayout::Masonry);
    }

    #[test]
    fn justified_first_paint_and_scroll_reuse() {
        check_flow_first_paint_and_scroll(gimage_core::BrowserLayout::Justified);
    }

    fn check_flow_first_paint_and_scroll(layout: gimage_core::BrowserLayout) {
        let (temp, core, ui, mut state, queue) = browser_fixture();
        let gallery = temp.path().join("gallery");
        std::fs::create_dir(&gallery).unwrap();
        let mut settings = core.settings_snapshot();
        settings.browser_layout = layout;
        core.update_settings(settings);
        let app = ui.global::<App>();
        app.set_browser_layout(layout as i32);
        let pixels = image::RgbaImage::from_pixel(16, 8, image::Rgba([40, 60, 90, 255]));
        let first = gallery.join("000.png");
        pixels.save(&first).unwrap();
        for i in 1..180 {
            std::fs::copy(&first, gallery.join(format!("{i:03}.png"))).unwrap();
        }
        state.open_folder_visit(gallery.clone(), false, false);
        browser_wait(&mut state, &queue, Duration::from_secs(8), |_| {
            app.get_placements().row_count() > 0
        });
        assert_eq!(app.get_browser_layout(), layout as i32);
        let placements = app.get_placements();
        let tile = placements.row_data(0).unwrap();
        assert!((tile.w / (tile.h - app.get_label_height()) - 2.).abs() < 0.001,
            "first rendered tile should use its real aspect ratio, not a square");
        assert!(placements.row_count() < 180);
        let scroll = |state: &mut UiState, offset| {
            app.set_file_restore_offset(offset);
            app.set_file_restore_serial(app.get_file_restore_serial().wrapping_add(1));
            browser_wait(state, &queue, Duration::from_secs(3), |_| {
                app.get_file_grid_scroll() <= -offset + 1.
                    && app.get_placements().iter().all(|p| p.slot > 0)
            });
        };
        scroll(&mut state, 1000.);
        assert_eq!(placements, app.get_placements(), "scroll must retain the model instance");
        assert!(app.get_placements().row_count() < 180);
        browser_wait(&mut state, &queue, Duration::from_secs(8), |_| !app.get_scanning());
        let (item, offset) = state.flow_scroll_anchor().unwrap();
        for i in 0..8 { pixels.save(gallery.join(format!("!new-{i}.png"))).unwrap(); }
        state.refresh();
        browser_wait(&mut state, &queue, Duration::from_secs(8), |state| {
            state.browser.entries.len() == 188 && !app.get_scanning()
        });
        let slot = state.grid_index(&item, false).unwrap() as i32;
        let moved = app.get_placements().iter().find(|p| p.slot == slot).unwrap();
        assert!((-app.get_file_grid_scroll() - moved.y - offset).abs() < 1.5,
            "refresh should hold the same file: scroll={}, tile={}, original offset={offset}", app.get_file_grid_scroll(), moved.y);
        assert_eq!(placements, app.get_placements(), "refresh must retain the model instance");
    }

    #[test]
    fn wheel_scroll_and_visible_thumbnails_work_in_all_layouts() {
        use gimage_core::BrowserLayout;
        use slint::platform::WindowEvent;

        let (temp, _, ui, mut state, queue) = browser_fixture();
        let gallery = temp.path().join("mixed");
        std::fs::create_dir(&gallery).unwrap();
        for (i, (w, h)) in [(320, 180), (180, 320), (256, 256)].into_iter().enumerate() {
            image::RgbaImage::from_pixel(w, h, image::Rgba([40, 60, 90, 255]))
                .save(gallery.join(format!("{i:03}.png"))).unwrap();
        }
        for i in 3..180 {
            std::fs::copy(gallery.join(format!("{:03}.png", i % 3)),
                          gallery.join(format!("{i:03}.png"))).unwrap();
        }
        let app = ui.global::<App>();
        state.open_folder_visit(gallery, false, false);
        browser_wait(&mut state, &queue, Duration::from_secs(8), |s| {
            s.browser.entries.len() == 180 && !app.get_scanning()
        });
        for layout in [BrowserLayout::Grid, BrowserLayout::Masonry, BrowserLayout::Justified] {
            let mut settings = state.core.settings_snapshot();
            settings.browser_layout = layout;
            state.core.update_settings(settings);
            app.set_browser_layout(layout as i32);
            state.rebuild_rows();
            app.set_file_restore_offset(0.);
            app.set_file_restore_serial(app.get_file_restore_serial().wrapping_add(1));
            browser_wait(&mut state, &queue, Duration::from_secs(8), |_| {
                app.get_file_grid_width() > 1. && app.get_file_grid_scroll().abs() < 1.
                    && (layout == BrowserLayout::Grid || app.get_placements().row_count() > 0)
            });
            let position = slint::LogicalPosition::new(
                app.get_file_grid_x() + app.get_file_grid_width() * 0.5,
                app.get_file_grid_y() + app.get_file_grid_height() * 0.5,
            );
            #[cfg(any(windows, target_os = "macos"))]
            {
                use slint::winit_030::winit::event::{
                    DeviceId, MouseScrollDelta, TouchPhase, WindowEvent as NativeEvent,
                };
                let mut input = super::drop_files::NavigationInput::default();
                let device_id = DeviceId::dummy();
                input.handle(&ui, 1., &NativeEvent::CursorMoved {
                    device_id, position: (position.x as f64, position.y as f64).into(),
                });
                let mut samples = Vec::new();
                for delta in [-1.0_f32, -1., 1.] {
                    let before = app.get_file_grid_scroll();
                    let handled = input.handle(&ui, 1., &NativeEvent::MouseWheel {
                        device_id, delta: MouseScrollDelta::LineDelta(0., delta),
                        phase: TouchPhase::Moved,
                    });
                    assert_eq!(handled, layout != BrowserLayout::Grid);
                    if handled {
                        for _ in 0..12 {
                            i_slint_backend_testing::mock_elapsed_time(Duration::from_millis(12));
                            samples.push(app.get_file_grid_scroll());
                        }
                        let after = app.get_file_grid_scroll();
                        assert!((after - before - delta * 60.).abs() < 1.1,
                            "{layout:?}: wheel moved {} px instead of {}", after - before, delta * 60.);
                    }
                }
                if layout != BrowserLayout::Grid {
                    assert!(samples.windows(2).filter(|w| (w[0]-w[1]).abs() > 0.5).count() > 9,
                        "wheel should animate across separate ticks: {samples:?}");
                }
                let offset = app.get_file_grid_scroll();
                i_slint_backend_testing::mock_elapsed_time(Duration::from_millis(200));
                assert!((app.get_file_grid_scroll() - offset).abs() < 1.1,
                    "{layout:?}: motion continued after the last wheel event");
                #[cfg(windows)]
                assert!(!input.handle(&ui, 1., &NativeEvent::MouseWheel {
                    device_id,
                    delta: MouseScrollDelta::PixelDelta((0., -5.).into()),
                    phase: TouchPhase::Moved,
                }), "native touchpad input should not be replaced");
                #[cfg(target_os = "macos")]
                {
                    // Phaseless PixelDelta (third-party mouse smooth-scroll drivers)
                    // should also animate in flow layouts.
                    let before = app.get_file_grid_scroll();
                    let handled = input.handle(&ui, 2., &NativeEvent::MouseWheel {
                        device_id,
                        delta: MouseScrollDelta::PixelDelta((0., -40.).into()),
                        phase: TouchPhase::Moved,
                    });
                    assert_eq!(handled, layout != BrowserLayout::Grid);
                    if handled {
                        for _ in 0..12 { i_slint_backend_testing::mock_elapsed_time(Duration::from_millis(12)); }
                        let after = app.get_file_grid_scroll();
                        assert!((after - before - -20.).abs() < 1.1,
                            "{layout:?}: phaseless pixel wheel moved {} px instead of -20 px", after - before);
                    }
                    // Phased trackpad gestures (Started -> Moved -> Ended) must keep
                    // Slint's native scrolling untouched.
                    assert!(!input.handle(&ui, 2., &NativeEvent::MouseWheel {
                        device_id,
                        delta: MouseScrollDelta::PixelDelta((0., 0.).into()),
                        phase: TouchPhase::Started,
                    }));
                    assert!(!input.handle(&ui, 2., &NativeEvent::MouseWheel {
                        device_id,
                        delta: MouseScrollDelta::PixelDelta((0., -10.).into()),
                        phase: TouchPhase::Moved,
                    }), "phased trackpad gesture must not be replaced");
                    assert!(!input.handle(&ui, 2., &NativeEvent::MouseWheel {
                        device_id,
                        delta: MouseScrollDelta::PixelDelta((0., 0.).into()),
                        phase: TouchPhase::Ended,
                    }));
                }
            }
            for _ in 0..60 {
                ui.window().dispatch_event(WindowEvent::PointerScrolled {
                    position, delta_x: 0., delta_y: -24.,
                });
                browser_wait(&mut state, &queue, Duration::from_secs(2), |_| true);
            }
            assert!(app.get_file_grid_scroll() < -500., "{layout:?}: wheel did not scroll");
            browser_wait(&mut state, &queue, Duration::from_secs(8), |s| {
                s.browser.entries.iter().enumerate().any(|(i, e)| {
                    i > 12 && s.thumbnail_visible(i) && e.thumb.is_some()
                })
            });
        }
    }

    #[test]
    fn touchscreen_grid_scroll_does_not_drag_files() { check_touch_scroll(gimage_core::BrowserLayout::Grid); }
    #[test]
    fn touchscreen_masonry_scroll_does_not_drag_files() { check_touch_scroll(gimage_core::BrowserLayout::Masonry); }
    #[test]
    fn touchscreen_justified_scroll_does_not_drag_files() { check_touch_scroll(gimage_core::BrowserLayout::Justified); }
    fn check_touch_scroll(layout: gimage_core::BrowserLayout) {
        use gimage_core::BrowserLayout;
        use slint::platform::{WindowEvent, InternalEvent};
        use i_slint_core::input::TouchPhase as UiTouchPhase;
        let (temp,core,ui,mut state,queue)=browser_fixture();
        let mut settings=core.settings_snapshot();
        settings.browser_layout=layout;
        settings.card_size_level=4;
        core.update_settings(settings);
        let app=ui.global::<App>();
        app.set_browser_layout(layout as i32);
        app.set_card_size_level(4);
        let gallery=temp.path().join("touch-gallery");
        std::fs::create_dir(&gallery).unwrap();
        for (i,(w,h)) in [(320,180),(180,320),(256,256)].into_iter().enumerate() {
            image::RgbaImage::from_pixel(w,h,image::Rgba([40,60,90,255])).save(gallery.join(format!("{i:03}.png"))).unwrap();
        }
        for i in 3..180 {
            std::fs::copy(gallery.join(format!("{:03}.png",i%3)),gallery.join(format!("{i:03}.png"))).unwrap();
        }
        state.open_folder_visit(gallery,false,false);
        browser_wait(&mut state,&queue,Duration::from_secs(8), |s| {
            s.browser.entries.len()==180 && !app.get_scanning() && app.get_file_grid_height()>0.
                && (layout==BrowserLayout::Grid || app.get_placements().row_count()>0)
        });
        let (x,y)=if layout==BrowserLayout::Grid {
            (app.get_file_grid_x()+app.get_file_card_width()*0.5,
             app.get_file_grid_y()+app.get_file_row_height()*1.5)
        } else {
            let vh=app.get_file_grid_height();
            let item=app.get_placements().iter().find(|p|p.y<vh*0.8 && p.y+p.h>vh*0.35).unwrap();
            (app.get_file_grid_x()+item.x+item.w/2.,
             app.get_file_grid_y()+(item.y+item.h/2.).clamp((item.y+8.).max(vh*0.35),(item.y+item.h-8.).min(vh-10.)))
        };
        let drag=std::rc::Rc::new(std::cell::Cell::new(0));
        let dragged=drag.clone();
        app.on_drag_files(move |_| dragged.set(dragged.get()+1));
        let touch=|phase,py|ui.window().dispatch_event(WindowEvent::internal(
            InternalEvent::Touch{id:1,position:slint::private_unstable_api::re_exports::LogicalPoint::new(x,py),
                phase,event_time:None,history:Default::default()}));
        let before=app.get_file_grid_scroll();
        touch(UiTouchPhase::Started,y);
        for d in [12.,32.,58.,98.,132.] {
            i_slint_backend_testing::mock_elapsed_time(Duration::from_millis(16));
            touch(UiTouchPhase::Moved,y-d);
        }
        touch(UiTouchPhase::Ended,y-132.);
        i_slint_backend_testing::mock_elapsed_time(Duration::from_millis(300));
        assert!(app.get_file_grid_scroll() < before-20., "{layout:?}: touchscreen did not scroll: {}",app.get_file_grid_scroll());
        assert_eq!(drag.get(),0,"{layout:?}: touch scrolling started file drag");
    }
    #[test]
    fn flow_late_probe_and_page_append_keep_mounted_geometry() {
        use gimage_core::BrowserLayout;
        let (temp, core, ui, mut state, queue) = browser_fixture();
        let app = ui.global::<App>();
        for layout in [BrowserLayout::Masonry, BrowserLayout::Justified] {
            let gallery = temp.path().join(format!("pages-{layout:?}"));
            std::fs::create_dir(&gallery).unwrap();
            for i in 0..340 {
                let (w,h) = [(32,18),(18,32),(24,24)][i % 3];
                image::RgbaImage::from_pixel(w,h,image::Rgba([40,60,90,255]))
                    .save(gallery.join(format!("{i:03}.png"))).unwrap();
            }
            let mut settings = core.settings_snapshot();
            settings.browser_layout = layout;
            core.update_settings(settings);
            app.set_browser_layout(layout as i32);
            state.open_folder_visit(gallery.clone(), false, false);
            browser_wait(&mut state, &queue, Duration::from_secs(8), |s| {
                s.browser.entries.len() == 300 && app.get_placements().row_count() > 0 && !app.get_scanning()
                    && s.browser.pending_columns.is_none()
            });
            let placements = app.get_placements();
            let initial = placements.iter().collect::<Vec<_>>();
            let meta = state.browser.entries[0].meta.clone();
            let version = crate::util::file_version(&meta.path).unwrap();
            core.emit(AppEvent::ProbeReady {
                id: meta.id, path: meta.path, version,
                info: gimage_core::ImageInfo { width: 10, height: 40, orientation: 1,
                    has_alpha: true, format: gimage_core::ImageFormat::Png, animated: false, frames: 1 },
            });
            browser_wait(&mut state, &queue, Duration::from_secs(3), |s| s.browser.entries[0].meta.height == Some(40));
            // Allow old debounce to fire; mounted cards must remain fixed.
            std::thread::sleep(Duration::from_millis(310));
            browser_wait(&mut state, &queue, Duration::from_secs(3), |_| true);
            assert_eq!(placements.iter().collect::<Vec<_>>(), initial);
            let old_rows = state.browser.rows.row_data(0).unwrap().cells;
            state.load_more();
            browser_wait(&mut state, &queue, Duration::from_secs(8), |s| s.browser.entries.len() == 340);
            assert_eq!(placements, app.get_placements());
            assert_eq!(placements.iter().collect::<Vec<_>>(), initial);
            assert_eq!(old_rows, state.browser.rows.row_data(0).unwrap().cells);
        }
    }

    // Run separately with a real Winit renderer, never with the mock UI backend.
    // GIMAGE_BENCH_CORPUS points to an existing mixed-media directory. The
    // optional legacy mode reproduces the old immediate 60px wheel path.
    #[cfg(windows)]
    #[test]
    #[ignore = "requires an active Windows desktop and GIMAGE_BENCH_CORPUS"]
    fn native_scroll_frame_pacing() {
        use gimage_core::BrowserLayout;
        use slint::winit_030::winit::event::{DeviceId, MouseScrollDelta, TouchPhase, WindowEvent as NativeEvent};
        let path = PathBuf::from(std::env::var_os("GIMAGE_BENCH_CORPUS").expect("benchmark corpus"));
        let layout = match std::env::var("GIMAGE_BENCH_LAYOUT").as_deref() {
            Ok("masonry") => BrowserLayout::Masonry,
            Ok("justified") => BrowserLayout::Justified,
            _ => BrowserLayout::Grid,
        };
        let legacy = std::env::var_os("GIMAGE_BENCH_LEGACY").is_some();
        let spacing = std::env::var("GIMAGE_BENCH_INTERVAL_MS").ok().and_then(|s|s.parse::<u64>().ok()).unwrap_or(32).clamp(16,120);
        slint::BackendSelector::new().backend_name("winit".into()).renderer_name("femtovg".into()).select().unwrap();
        let _apart = crate::native::UiApartment::new().unwrap();
        let temp = tempfile::tempdir().unwrap();
        let (events, event_rx) = crossbeam_channel::unbounded();
        let (thumbs, thumb_rx) = crossbeam_channel::bounded(8);
        let (renders, _render_rx) = crossbeam_channel::unbounded();
        let (probes, probe_rx) = crossbeam_channel::unbounded();
        let mut settings = Settings::default();
        settings.browser_layout = layout;
        settings.card_size_level = 4;
        settings.thumbnail_px = 320;
        let profile = std::env::var_os("GIMAGE_BENCH_CACHE_DIR").map(PathBuf::from);
        let catalog = if let Some(root) = &profile {
            std::fs::create_dir_all(root).unwrap();
            gimage_catalog::Catalog::open(&root.join("catalog.sqlite3")).unwrap()
        } else { gimage_catalog::Catalog::open_in_memory().unwrap() };
        let cache = profile.as_deref().unwrap_or(temp.path()).join("cache");
        let core = Arc::new(AppCore::new(
            Arc::new(gimage_engine::RustImageEngine::new(Default::default())),
            Arc::new(gimage_cache::ThumbnailCache::new(cache, 24 << 20).unwrap()),
            catalog, settings,
            events, event_rx, thumbs, renders, probes, temp.path().to_owned(),
        ));
        let ui = MainWindow::new().unwrap();
        ui.window().set_size(slint::PhysicalSize::new(1800, 1125));
        let mut state = UiState::new(Arc::clone(&core), &ui);
        let queue: ActionQueue = Default::default();
        wire(&ui, Rc::clone(&queue));
        let _drag_input = crate::ui::drop_files::wire(&ui, Rc::clone(&queue));
        crate::thumbnails::spawn_thumbnail_workers(Arc::clone(&core), thumb_rx, 2);
        crate::thumbnails::spawn_probe_worker(Arc::clone(&core), probe_rx);
        let frames = Rc::new(RefCell::new(Vec::<(Instant, f32)>::new()));
        let recording = Rc::new(std::cell::Cell::new(false));
        let captures = Rc::clone(&frames);
        let active = Rc::clone(&recording);
        let weak = ui.as_weak();
        ui.window().set_rendering_notifier(move |render, _| {
            if active.get() && matches!(render, slint::RenderingState::AfterRendering)
                && let Some(ui) = weak.upgrade() {
                captures.borrow_mut().push((Instant::now(), ui.global::<App>().get_file_grid_scroll()));
            }
        }).unwrap();
        let mut input = crate::ui::drop_files::NavigationInput::default();
        let begin = Instant::now();
        state.open_folder_visit(path, false, false);
        ui.show().unwrap();
        let timer = slint::Timer::default();
        let weak = ui.as_weak();
        let mut phase = 0usize;
        let mut count = 0usize;
        let mut next = Instant::now();
        let mut scroll_begin = Instant::now();
        let mut initial = Duration::ZERO;
        let timer_frames = Rc::clone(&frames);
        let timer_active = Rc::clone(&recording);
        // Timers are Fn, so own the mutable test driver in a RefCell.
        let drive = RefCell::new(move || {
            let ui = weak.upgrade().unwrap();
            let app = ui.global::<App>();
            loop {
                let action = queue.borrow_mut().pop_front();
                if let Some(action) = action { action(&mut state); } else { break; }
            }
            state.tick();
            let now = Instant::now();
            if phase == 0 {
                if now.duration_since(begin) > Duration::from_secs(20) { panic!("native benchmark failed to load corpus"); }
                let ready = !app.get_scanning() && state.browser.entries.len() >= 300
                    && state.browser.entries.iter().enumerate().any(|(i,e)| i < 10 && e.thumb.is_some())
                    && (layout == BrowserLayout::Grid || app.get_placements().row_count() > 0)
                    && state.browser.pending_columns.is_none();
                if ready {
                    initial = now.duration_since(begin);
                    phase = 1;
                    count = 0;
                    next = now;
                    scroll_begin = now;
                    timer_frames.borrow_mut().clear();
                    timer_active.set(true);
                }
            } else if phase == 1 && now >= next {
                if count < 60 {
                    let position = slint::LogicalPosition::new(app.get_file_grid_x() + app.get_file_grid_width() / 2.,
                        app.get_file_grid_y() + app.get_file_grid_height() / 2.);
                    // Feed actual Win32 wheel messages to the benchmark's own
                    // Winit window. Legacy flow is the old immediate dispatch.
                    if legacy {
                        ui.window().dispatch_event(slint::platform::WindowEvent::PointerScrolled {
                            position, delta_x:0., delta_y:-60.,
                        });
                    } else if layout == BrowserLayout::Grid {
                        use windows_sys::Win32::{Foundation::POINT, Graphics::Gdi::ClientToScreen,
                            UI::WindowsAndMessaging::{PostMessageW, WM_MOUSEMOVE, WM_MOUSEWHEEL}};
                        let hwnd = crate::transfer::window_hwnd(ui.window()).unwrap().0;
                        let scale = ui.window().scale_factor();
                        let pack = |x:i32,y:i32| ((x as u16 as u32) | ((y as u16 as u32)<<16)) as isize;
                        let mut point = POINT { x:(position.x*scale) as i32,y:(position.y*scale) as i32 };
                        unsafe {
                            PostMessageW(hwnd, WM_MOUSEMOVE, 0, pack(point.x,point.y));
                            ClientToScreen(hwnd, &mut point);
                            PostMessageW(hwnd, WM_MOUSEWHEEL, ((-120i16 as u16 as u32)<<16) as usize, pack(point.x,point.y));
                        }
                    } else {
                        let device_id = DeviceId::dummy();
                        let scale = ui.window().scale_factor() as f64;
                        input.handle(&ui, scale, &NativeEvent::CursorMoved {
                            device_id, position: ((position.x as f64)*scale, (position.y as f64)*scale).into(),
                        });
                        assert!(input.handle(&ui, scale, &NativeEvent::MouseWheel {
                            device_id, delta: MouseScrollDelta::LineDelta(0., -1.), phase: TouchPhase::Moved,
                        }));
                    }
                    count += 1;
                    next = scroll_begin + Duration::from_millis(count as u64 * spacing);
                } else {
                    next = now + Duration::from_millis(240);
                    phase = 2;
                }
            } else if phase == 2 && now >= next {
                timer_active.set(false);
                let f = timer_frames.borrow();
                let mut intervals: Vec<f64> = f.windows(2).map(|w| w[1].0.duration_since(w[0].0).as_secs_f64()*1000.).collect();
                intervals.sort_by(f64::total_cmp);
                let mut steps: Vec<f32> = f.windows(2).map(|w| (w[1].1-w[0].1).abs()).filter(|v| *v > 0.1).collect();
                steps.sort_by(f32::total_cmp);
                let percentile = |v:&[f64], p:f64| v.get(((v.len().saturating_sub(1)) as f64*p).round() as usize).copied().unwrap_or(0.);
                println!("NATIVE {layout:?} legacy={legacy} open={initial:?} frames={} motion_frames={} frame_p50={:.2}ms frame_p95={:.2}ms step_p95={:.2}px offset={:.1}px",
                    f.len(),steps.len(),percentile(&intervals,0.5),percentile(&intervals,0.95),
                    steps.get((steps.len().saturating_sub(1) as f32*0.95).round() as usize).copied().unwrap_or(0.),app.get_file_grid_scroll());
                assert!(f.len() >= 20 && app.get_file_grid_scroll() < -2000., "did not render or scroll sufficiently");
                slint::quit_event_loop().unwrap();
                phase = 3;
            }
        });
        timer.start(slint::TimerMode::Repeated, Duration::from_millis(8), move || (drive.borrow_mut())());
        slint::run_event_loop().unwrap();
        timer.stop();
    }

    #[test]
    fn mixed_folder_scope_preview_and_automatic_drawer_state() {
        let (temp, core, ui, mut state, queue) = browser_fixture();
        let root = temp.path().join("mixed");
        let empty = temp.path().join("only-descendants");
        let a = root.join("A");
        let deep = (0..7).fold(a.clone(), |path, _| path.join("nested"));
        let b = root.join("B");
        std::fs::create_dir_all(&deep).unwrap();
        std::fs::create_dir_all(&b).unwrap();
        std::fs::create_dir_all(empty.join("child")).unwrap();
        let pixels = image::RgbaImage::from_pixel(12, 8, image::Rgba([40,60,90,255]));
        for path in [root.join("direct.png"), a.join("a.png"), deep.join("deep.png"), b.join("b.png"), empty.join("child/only.png")] {
            pixels.save(path).unwrap();
        }
        let app = ui.global::<App>();
        state.open_folder_visit(root.clone(), false, false);
        browser_wait(&mut state, &queue, Duration::from_secs(12), |s| !app.get_scanning() && s.browser.entries.len() == 4);
        assert!(app.get_split_subassets() && app.get_child_assets_collapsed());
        assert_eq!(state.main_entry_len(), 1);
        assert_eq!(app.get_subasset_rows().iter().map(|row| row.cells.row_count()).sum::<usize>(), 3);
        let direct = state.browser.entries[0].meta.id;
        assert_eq!(state.preview_position_total(direct), (1, 1));
        let folder = app.get_child_folders().iter().find(|folder| folder.name == "A").unwrap();
        app.invoke_folder_card_clicked(folder.path, 0);
        browser_wait(&mut state, &queue, Duration::from_secs(12), |s| !s.browser.query_pending && s.browser.entries.len() == 3);
        assert!(!app.get_child_assets_collapsed());
        assert_eq!(state.main_entry_len(), 1);
        assert_eq!(state.browser.entries[0].meta.id, direct);
        let child = state.browser.entries[1].meta.id;
        assert_eq!(state.preview_position_total(child).1, 2);
        assert!(core.current_session().unwrap().filter.split_subassets);
        // Select all in the descendant area must never mark direct media or its folders.
        state.select_browser_cell(child, SelectionMode::Replace);
        state.select_all_browser();
        browser_wait(&mut state, &queue, Duration::from_secs(5), |s| s.browser.marked.len() == 2);
        assert!(!state.browser.marked.contains(&direct));
        assert!(state.browser.marked_folders.is_empty());
        app.invoke_subassets_fold(true);
        browser_wait(&mut state, &queue, Duration::from_secs(5), |s| s.browser.marked.is_empty());
        state.open_folder_visit(empty, false, false);
        browser_wait(&mut state, &queue, Duration::from_secs(12), |s| !app.get_scanning() && s.browser.entries.len() == 1);
        assert!(app.get_show_descendants() && !app.get_child_assets_collapsed());
        state.open_folder_visit(root, false, false);
        browser_wait(&mut state, &queue, Duration::from_secs(12), |s| !app.get_scanning() && s.browser.entries.len() == 4);
        assert!(app.get_split_subassets() && app.get_child_assets_collapsed());
    }

    #[test]
    fn browser_directory_scroll_is_not_shared_and_is_restored_on_return() {
        let (temp, _core, ui, mut state, queue) = browser_fixture();
        let a = temp.path().join("a");
        let b = temp.path().join("b");
        let pixels = image::RgbaImage::from_pixel(8, 8, image::Rgba([40, 60, 90, 255]));
        for path in [&a, &b] {
            std::fs::create_dir(path).unwrap();
            for i in 0..100 { pixels.save(path.join(format!("{i:03}.png"))).unwrap(); }
        }
        let app = ui.global::<App>();
        let scroll = || app.get_file_grid_scroll();
        let loaded = |s: &UiState| s.browser.entries.len() == 100 && !app.get_scanning();
        state.open_folder_visit(a.clone(), false, true);
        browser_wait(&mut state, &queue, Duration::from_secs(12), loaded);
        app.set_file_restore_offset(750.);
        app.set_file_restore_serial(app.get_file_restore_serial().wrapping_add(1));
        browser_wait(&mut state, &queue, Duration::from_secs(12), |_| scroll() < -650.);
        let saved = scroll();
        println!("stored first folder position {saved}");
        state.open_folder_visit(b, false, true);
        browser_wait(&mut state, &queue, Duration::from_secs(12), loaded);
        assert!(scroll().abs() < 2., "new path inherited scroll: {}", scroll());
        browser_wait(&mut state, &queue, Duration::from_secs(12), |s| s.browser.entries[0].thumb.is_some());
        state.open_folder_visit(a, false, true);
        browser_wait(&mut state, &queue, Duration::from_secs(12), |s| loaded(s) && (scroll()-saved).abs() < 2.);
    }

    #[cfg(windows)]
    #[test]
    fn browser_readonly_smb_cold_folder_cover_and_directory_switch() {
        let Some(path) = std::env::var_os("GIMAGE_TEST_SMB").map(PathBuf::from) else { return; };
        let (_temp, core, ui, mut state, queue) = browser_fixture();
        ui.window().set_size(slint::PhysicalSize::new(1920, 1200));
        let app = ui.global::<App>();
        let started = Instant::now();
        state.open_folder_visit(path, false, true);
        let first = std::cell::Cell::new(0);
        let count = || app.get_child_folders().iter().filter(|c| c.covers.iter().any(|cover| cover.size().width > 0)).count();
        browser_wait(&mut state, &queue, Duration::from_secs(25), |s| {
            if first.get()==0 && !s.browser.folder_covers.is_empty() { first.set(started.elapsed().as_millis()); }
            count()>=2
        });
        let covers = count();
        let scanned = !app.get_scanning();
        let child = state.browser.folder_covers.iter().find(|c| {
            c.sources.iter().any(|entry| !entry.format.is_video() && entry.path.parent()==Some(c.source_path.as_path()))
        }).map(|c|c.source_path.clone()).expect("SMB fixture needs a directory with directly supported images");
        println!("SMB first folders in {} ms, {} decoded covers in {} ms, full scan complete={scanned}",first.get(),covers,started.elapsed().as_millis());
        state.open_folder_visit(child, false, true);
        browser_wait(&mut state, &queue, Duration::from_secs(25), |s| s.browser.entries.iter().any(|e| e.thumb.is_some()));
        assert!(app.get_file_grid_scroll().abs() < 2.);
        if let Some(token)=core.scan_cancel.lock().as_ref() { token.cancel(); }
        println!("SMB switch loaded file thumbnails with top-of-folder viewport, without preview");
    }

}
