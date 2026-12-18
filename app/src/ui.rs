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

#[path = "conversion.rs"]
mod conversion;
use conversion::ConversionState;
#[path = "drop_files.rs"]
pub(crate) mod drop_files;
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
            toast_until: None,
            pending_edit_render: None,
            clipboard: None,
            clipboard_preview: clipboard_preview::ClipboardPreview::default(),
            mark_draft: Draft::default(),
        };
        state.install(ui);
        state.rebuild_library();
        state.configure_inbox();
        state
    }

    fn app(&self) -> Option<App<'_>> {
        Some(self.ui.global::<App>())
    }

    fn install(&mut self, ui: &MainWindow) {
        let app = ui.global::<App>();
        app.set_macos(cfg!(target_os = "macos"));
        app.set_windows(cfg!(windows));
        app.set_updater_available(updater::available());
        let settings = self.core.settings_snapshot();

        app.set_grid_rows(ModelRc::new(self.browser.rows.clone()));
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
        app.set_settings_dark(matches!(settings.theme, gimage_core::Theme::Dark));
        app.set_settings_thumb_px(settings.thumbnail_px as i32);
        app.set_settings_concurrency(settings.concurrency as i32);
        app.set_settings_mem_mb(settings.memory_cache_mb as i32);
        app.set_settings_disk_mb(settings.disk_cache_mb as i32);
        app.set_settings_external_drop(settings.external_drop_action.index());
        app.set_settings_recursive(settings.recursive_scan);
        app.set_scan_depth_limit(i32::from(settings.effective_scan_depth()));
        let [browse, convert, rename] = settings.file_menu_positions.map(i32::from);
        app.set_context_browse(browse);
        app.set_context_convert(convert);
        app.set_context_rename(rename);
        app.set_settings_context_browse(browse);
        app.set_settings_context_convert(convert);
        app.set_settings_context_rename(rename);
        app.set_settings_explorer_menu(settings.explorer_menu_enabled);
        app.set_settings_hidden(settings.include_hidden);
        app.set_settings_low_power(settings.low_power);
        app.set_settings_check_updates(settings.check_updates_on_startup);
        app.set_settings_clipboard_path_previews(settings.clipboard_path_previews);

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

        app.set_engine_info(
            format!(
                "{} {} · 可读 {} 种格式 · 可写 {} 种格式",
                caps.engine_name,
                caps.engine_version,
                caps.readable.len(),
                caps.writable.len()
            )
            .into(),
        );
        app.set_engine_detail(
            format!(
                "图像引擎：{} {}\n可读：{}\n可写：{}\n编辑、导出按单帧处理：{}\n预览可播放 GIF、动态 WebP 和 APNG",
                caps.engine_name,
                caps.engine_version,
                caps.readable.iter().map(|f| f.label()).collect::<Vec<_>>().join(" / "),
                caps.writable.iter().map(|f| f.label()).collect::<Vec<_>>().join(" / "),
                caps.single_frame_only.iter().map(|f| f.label()).collect::<Vec<_>>().join(" / ")
            )
            .into(),
        );
        app.set_version_info(format!("GImage {}", env!("CARGO_PKG_VERSION")).into());
        app.set_library_stats("尚未建立索引".into());
        app.set_scan_status("选择一个文件夹开始浏览".into());
    }

    fn park_editor(&mut self) {
        if self.edit.id >= 0 {
            let _ = self.core.renders.send(None);
            if let Some(app) = self.app() {
                app.set_edit_image(slint::Image::default());
            }
        }
        if self.edit.id >= 0 && (self.edit.history.len() > 1 || !self.edit.params.is_identity()) {
            self.drafts.insert(self.edit.id, std::mem::replace(&mut self.edit, EditState::empty()));
        } else {
            self.edit = EditState::empty();
        }
        self.pending_edit_render = None;
        self.cancel_mark();
    }

    fn draft_for(&self, id: i64) -> Option<&EditState> {
        if self.edit.id == id {
            Some(&self.edit)
        } else {
            self.drafts.get(&id)
        }
    }

    fn open_editor(&mut self, id: i64) {
        if self.saving.is_some() || (self.edit.id == id && self.page == 2) {
            return;
        }
        if self.confirm_editor_leave(EditorDestination::Editor(id)) {
            return;
        }
        if self.ui.window().is_fullscreen() {
            self.ui.invoke_toggle_fullscreen();
        }
        let Some(meta) = self.browser.entries
            .iter()
            .find(|entry| entry.meta.id == id)
            .map(|entry| entry.meta.clone())
            .or_else(|| actions::image_meta_for(&self.core, id))
        else {
            return;
        };
        if meta.format.is_video() {
            self.toast("视频可预览，图片编辑仅适用于图片。".into(), true);
            return;
        }
        if self.page == 1 {
            self.clear_preview_buffer();
        }
        self.leave_conversion_if_open();
        self.leave_rename_if_open();
        self.park_editor();
        self.edit = self.drafts.remove(&id).unwrap_or_else(|| {
            let params = actions::load_edit_params(&self.core, id);
            let (width, height) = oriented_dimensions(&meta);
            let cursor = usize::from(!params.is_identity());
            EditState {
                id,
                params: params.clone(),
                history: if params.is_identity() {
                    vec![params]
                } else {
                    vec![EditParams::default(), params]
                },
                cursor,
                seq: 0,
                base_width: width,
                base_height: height,
                last_push: Instant::now() - Duration::from_secs(5),
                version: file_version(&meta.path).ok(),
                path: meta.path.clone(),
            }
        });
        self.page = 2;
        self.update_thumbnail_viewport(0..0);
        self.cancel_mark();
        self.select(id);
        let Some(app) = self.app() else { return };
        app.set_edit_id(id as i32);
        app.set_edit_w(0);
        app.set_edit_h(0);
        app.set_edit_loading(true);
        app.set_edit_dirty(!self.edit.params.is_identity());
        app.set_rotation(self.edit.params.rotation.degrees());
        app.set_flip_h(self.edit.params.flip_horizontal);
        app.set_flip_v(self.edit.params.flip_vertical);
        app.set_exposure(self.edit.params.exposure);
        app.set_contrast(self.edit.params.contrast);
        app.set_saturation(self.edit.params.saturation);
        app.set_temperature(self.edit.params.temperature);
        app.set_has_crop(self.edit.params.crop.is_some());
        app.set_crop_mode(false);
        self.update_history_ui();
        app.set_page(2);
        app.set_sel_name(file_name_of(&meta.path).into());
        drop(app);
        self.edit_render_now();
    }

    fn sync_edit_size_info(&self) {
        if let Some(app) = self.app() {
            let (width, height) = (self.edit.base_width, self.edit.base_height);
            app.set_edit_original_size(if width > 0 && height > 0 {
                format!("{width} × {height}").into()
            } else {
                "".into()
            });
            app.set_edit_info(
                self.edit.params.edited_dimensions(width, height)
                    .map(|(w, h)| format!("{w} × {h}").into())
                    .unwrap_or_default(),
            );
        }
    }

    fn edit_render_now(&mut self) {
        if self.edit.id < 0 {
            return;
        }
        self.sync_edit_size_info();
        let seq = actions::request_render(
            &self.core, RenderKind::Editor, self.edit.id, self.edit.path.clone(),
            self.edit.params.clone(), Some(1800),
        );
        self.edit.seq = seq;
        if let Some(app) = self.app()
            && app.get_edit_w() == 0
        {
            app.set_edit_loading(true);
        }
    }

    fn schedule_edit_render(&mut self) {
        self.pending_edit_render = Some(Instant::now() + Duration::from_millis(120));
    }

    fn push_history(&mut self) {
        self.edit.history.truncate(self.edit.cursor + 1);
        self.edit.history.push(self.edit.params.clone());
        if self.edit.history.len() > 80 {
            self.edit.history.drain(0..40);
        }
        self.edit.cursor = self.edit.history.len() - 1;
        self.update_history_ui();
    }

    fn update_history_ui(&self) {
        if let Some(app) = self.app() {
            app.set_can_undo(self.edit.cursor > 0);
            app.set_can_redo(self.edit.cursor + 1 < self.edit.history.len());
        }
    }

    fn apply_params(&mut self, mutate: impl FnOnce(&mut EditParams)) {
        if self.edit.id < 0 || self.saving.is_some() {
            return;
        }
        mutate(&mut self.edit.params);
        self.edit.params = self.edit.params.normalized();
        if self.edit.last_push.elapsed() > Duration::from_millis(500) {
            self.push_history();
            self.edit.last_push = Instant::now();
        }
        if let Some(app) = self.app() {
            app.set_rotation(self.edit.params.rotation.degrees());
            app.set_has_crop(self.edit.params.crop.is_some());
            app.set_exposure(self.edit.params.exposure);
            app.set_contrast(self.edit.params.contrast);
            app.set_saturation(self.edit.params.saturation);
            app.set_temperature(self.edit.params.temperature);
            app.set_edit_dirty(!self.edit.params.is_identity());
        }
        self.sync_edit_size_info();
        self.schedule_edit_render();
    }

    fn undo(&mut self) {
        if self.saving.is_some() { return; }
        if !self.mark_draft.points.is_empty() || self.mark_draft.pointer_down {
            self.cancel_mark();
            return;
        }
        self.flush_history();
        if self.edit.cursor == 0 {
            return;
        }
        self.edit.cursor -= 1;
        self.edit.params = self.edit.history[self.edit.cursor].clone();
        self.sync_params_ui();
        self.render_edit_immediately();
        self.update_history_ui();
    }

    fn redo(&mut self) {
        if self.saving.is_some() { return; }
        if self.edit.cursor + 1 >= self.edit.history.len() {
            return;
        }
        self.edit.cursor += 1;
        self.edit.params = self.edit.history[self.edit.cursor].clone();
        self.sync_params_ui();
        self.render_edit_immediately();
        self.update_history_ui();
    }

    fn sync_params_ui(&mut self) {
        if let Some(app) = self.app() {
            app.set_rotation(self.edit.params.rotation.degrees());
            app.set_flip_h(self.edit.params.flip_horizontal);
            app.set_flip_v(self.edit.params.flip_vertical);
            app.set_exposure(self.edit.params.exposure);
            app.set_contrast(self.edit.params.contrast);
            app.set_saturation(self.edit.params.saturation);
            app.set_temperature(self.edit.params.temperature);
            app.set_has_crop(self.edit.params.crop.is_some());
            app.set_edit_dirty(!self.edit.params.is_identity());
        }
        self.sync_edit_size_info();
    }

    fn flush_history(&mut self) {
        if self.edit.history.get(self.edit.cursor) != Some(&self.edit.params) {
            self.push_history();
        }
    }

    fn render_edit_immediately(&mut self) {
        self.pending_edit_render = None;
        self.edit_render_now();
    }

    fn cancel_mark(&mut self) {
        self.mark_draft = Draft::default();
        if let Some(app) = self.app() {
            app.set_mark_draft("".into());
            app.set_mark_can_finish(false);
        }
    }

    fn select_mark_tool(&mut self, tool: i32) {
        self.cancel_mark();
        let Some(app) = self.app() else { return };
        let tool = if app.get_mark_tool() == tool { 0 } else { tool };
        app.set_mark_tool(tool);
        app.set_mark_width(match tool {
            2 | 6 | 8 => 18,
            7 => 24,
            _ => 5,
        });
        app.set_crop_mode(false);
    }

    fn commit_mark(
        &mut self,
        kind: AnnotationKind,
        points: Vec<MarkPoint>,
        width: f32,
        text: String,
        color: [u8; 3],
        style: gimage_core::StrokeStyle,
    ) {
        let mark = Annotation {
            kind,
            points: points
                .into_iter()
                .map(|point| point.to_source(&self.edit.params))
                .collect(),
            width,
            text,
            color,
            style: if matches!(kind, AnnotationKind::Line | AnnotationKind::Arrow) {
                style
            } else {
                Default::default()
            },
        };
        self.mark_draft = Draft::default();
        if let Some(app) = self.app() { app.set_mark_can_finish(false); }
        if !mark.is_valid() {
            self.cancel_mark();
            return;
        }
        if self.edit.params.annotations.len() >= 256 {
            self.cancel_mark();
            self.toast("单张图片最多可添加 256 个标注".into(), true);
            return;
        }
        self.flush_history();
        self.edit.params.annotations.push(Arc::new(mark));
        self.push_history();
        self.sync_params_ui();
        self.render_edit_immediately();
    }

    fn mark_event(&mut self, event: i32, x: f32, y: f32, w: f32, h: f32, shift: bool) {
        if event == 3 {
            self.cancel_mark();
            return;
        }
        if self.page != 2 || self.edit.id < 0 || self.saving.is_some() || w.min(h) < 1.0 {
            return;
        }
        let app = self.ui.global::<App>();
        let Some(tool) = marks::tool(app.get_mark_tool()) else {
            return;
        };
        let px = app.get_mark_width() as f32;
        let width = (px / w.min(h)).clamp(0.0005, 0.2);
        let color = app.get_mark_ink();
        let color = [color.red(), color.green(), color.blue()];
        let style = marks::stroke_style(app.get_mark_style());
        let shape = app.get_mark_shape();
        let text = app.get_mark_text().to_string();
        let point = MarkPoint {
            x: x.clamp(0.0, 1.0),
            y: y.clamp(0.0, 1.0),
        };
        match tool {
            MarkTool::Eraser => {
                if event == 0 {
                    self.mark_draft = Draft::default();
                    self.mark_draft.pointer_down = true;
                }
                if !self.mark_draft.pointer_down {
                    return;
                }
                for (index, mark) in self.edit.params.annotations.iter().enumerate() {
                    if marks::hits(mark, &self.edit.params, point, (w, h), px) {
                        self.mark_draft.erased.insert(index);
                    }
                }
                if event == 2 {
                    let removed = std::mem::take(&mut self.mark_draft.erased);
                    self.cancel_mark();
                    if removed.is_empty() {
                        return;
                    }
                    self.flush_history();
                    let mut index = 0;
                    self.edit.params.annotations.retain(|_| {
                        let keep = !removed.contains(&index);
                        index += 1;
                        keep
                    });
                    self.push_history();
                    self.sync_params_ui();
                    self.render_edit_immediately();
                }
            }
            MarkTool::Draw(AnnotationKind::Text) if event == 0 => {
                if text.trim().is_empty() {
                    self.toast("请先输入标注文字，再点击图片放置".into(), false);
                    return;
                }
                if text.len() > 1024 {
                    self.toast("标注文字太长".into(), true);
                    return;
                }
                if !gimage_engine::annotation_text_available() {
                    self.toast("未找到可用的标注字体".into(), true);
                    return;
                }
                self.commit_mark(AnnotationKind::Text, vec![point], width, text, color, Default::default());
            }
            MarkTool::Draw(AnnotationKind::Text) => {}
            MarkTool::Draw(AnnotationKind::Polygon) if shape == 0 => {
                if event == 4 && self.mark_draft.points.len() >= 3 {
                    let points = std::mem::take(&mut self.mark_draft.points);
                    self.commit_mark(AnnotationKind::Polygon, points, width, String::new(), color, Default::default());
                } else if matches!(event, 0 | 1) {
                    if event == 0 {
                        marks::append_point(&mut self.mark_draft.points, point, (w, h), 256);
                    }
                    let mut preview = self.mark_draft.points.clone();
                    if !preview.is_empty() && event == 1 {
                        preview.push(point);
                    }
                    app.set_mark_can_finish(self.mark_draft.points.len() >= 3);
                    app.set_mark_draft(
                        marks::preview(AnnotationKind::Polygon, &preview, (w, h), px, Default::default(), false).into(),
                    );
                }
            }
            MarkTool::Draw(kind) => {
                let freehand = matches!(kind, AnnotationKind::Pen | AnnotationKind::Highlight);
                if event == 0 {
                    self.mark_draft = Draft::default();
                    self.mark_draft.pointer_down = true;
                    self.mark_draft.points.push(point);
                    if !freehand {
                        self.mark_draft.points.push(point);
                    }
                }
                if !self.mark_draft.pointer_down {
                    return;
                }
                if freehand {
                    marks::append_point(&mut self.mark_draft.points, point, (w, h), 2048);
                } else {
                    self.mark_draft.points[1] = point;
                }
                let preset = kind == AnnotationKind::Polygon;
                if event == 2 || preset {
                    let points = if preset {
                        marks::shape(shape, self.mark_draft.points[0], point, (w, h), shift)
                    } else {
                        self.mark_draft.points.clone()
                    };
                    if event == 2 {
                        if points.is_empty() || !freehand && !preset && points[0] == points[1] {
                            self.cancel_mark();
                        } else {
                            app.set_mark_draft(marks::preview(kind, &points, (w, h), px, style, preset).into());
                            self.commit_mark(kind, points, width, String::new(), color, style);
                        }
                    } else {
                        app.set_mark_draft(marks::preview(kind, &points, (w, h), px, style, true).into());
                    }
                } else {
                    app.set_mark_draft(
                        marks::preview(kind, &self.mark_draft.points, (w, h), px, style, false).into(),
                    );
                }
            }
        }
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
            if let Some(app) = self.app() {
                app.set_toast_message("不是有效的文件夹".into());
                app.set_toast_error(true);
            }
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
        self.browser.loaded = 0;
        self.browser.total = 0;
        self.browser.loading_more = false;
        self.browser.rows.set_vec(Vec::new());
        self.clear_selection();
        self.clear_preview_buffer();
        self.browser.preview = PreviewState { seq: 0, id: -1, width: 0, height: 0, detail_requested: false };
        self.park_editor();
        self.browser.filter = ImageFilter::default();
        self.browser.pending_reload = None;
        self.browser.query_pending = false;
        self.browser.sort = settings.sort.clone();
        self.browser.format_model.set_vec(Vec::new());
        self.ui.global::<App>().set_active_format_count(0);

        self.browser.folder_covers.clear();
        self.browser.child_folder_model.set_vec(Vec::new());
        self.browser.visible_folders = 0..0;
        if let Some(app) = self.app() {
            app.set_preview_id(-1);
            app.set_preview_w(0);
            app.set_preview_h(0);
            app.set_folder_name(actions::folder_display_name(&path).into());
            app.set_folder_path(display_path(&path).into());
            app.set_directory_stats(Default::default());
            app.set_directory_types(ModelRc::default());
            app.set_directory_slices(ModelRc::default());
            app.set_child_folders(ModelRc::default());
            app.set_file_grid_prefix(0);
            app.set_selected_child_folder("".into());
            app.set_child_folder_scope("".into());
            app.set_show_descendants(false);
            app.set_child_assets_collapsed(false);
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
            app.set_grid_rows(ModelRc::new(self.browser.rows.clone()));
        }
        self.generation = actions::begin_folder_scan(&self.core, path, self.browser.sort.clone(), self.browser.filter.clone(), self.ui.global::<App>().get_show_hidden_assets(), new_root, restore_loaded);
        self.start_scan_task();
        self.page = 0;
        if let Some(app) = self.app() { app.set_page(0); }
    }

    pub fn tick(&mut self) {
        self.update_video();
        self.refresh_inbox_browser();
        self.drain_events();
        let now = Instant::now();
        self.finish_directory_scroll_restore(now);
        self.tick_animated_preview(now);
        self.tick_conversion(now);
        self.tick_rename(now);
        self.tick_task_status(now);
        // Keep pending changes while the user is previewing or editing, or
        // while a scan is already reconciling the folder.
        if self.page == 0
            && !self.browser.query_pending
            && !self.browser.loading_more
            && self.browser.pending_reload.is_none()
            && self.app().is_some_and(|app| {
                !app.get_scanning()
                    && !app.get_export_open()
                    && !app.get_confirm_open()
            })
        {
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
            if let Some(app) = self.app() {
                app.set_toast_message("".into());
            }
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
            self.rebuild_rows();
        }
    }

    fn drain_events(&mut self) {
        for event in self.core.drain_events(128) {
            self.handle_event(event);
        }
    }

    fn handle_event(&mut self, event: AppEvent) {
        let settings_changed = matches!(&event, AppEvent::SettingsStats { .. } | AppEvent::CacheStats(_)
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
            AppEvent::InboxFolderMoveReady(result) => self.inbox_folder_move_ready(result),
            AppEvent::InboxTreeReady { serial, rows } => self.finish_inbox_tree(serial, rows),
            AppEvent::InboxChanged { revision, snapshot } => self.inbox_changed(revision, snapshot),
            AppEvent::InboxBrowserReady(ready) => self.inbox_browser_ready(ready),
            AppEvent::FileOperationFinished { generation, result, changes, intake, entry, replay } => {
                let replay_label = replay.as_ref().map(|replay| replay.direction.label());
                let preserve_inbox = intake || replay.as_ref().is_some_and(|replay| replay.is_intake());
                self.complete_file_history(entry, replay, result.count > 0);
                if intake { self.inbox_move_finished(&result); }
                else if replay_label.is_some() { self.replay_inbox_paths(&result.moves); }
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
                for (old, new) in &result.moves {
                    self.remap_library_paths(old, new, preserve_inbox);
                }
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
            AppEvent::BrowserAllSelected { generation, request, ids } => {
                if self.page == 0 && !self.browser.query_pending && self.browser.pending_reload.is_none() && generation == self.generation && request == self.browser.mark_request {
                    match ids {
                        Ok(ids) => {
                            let count = self.ui.global::<App>().get_file_grid_prefix().max(0) as usize;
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
                if let Some(app) = self.app() {
                    app.set_cache_stats(cache.into());
                    app.set_db_stats(catalog.into());
                    app.set_engine_detail(engine.into());
                }
            }
            AppEvent::ConversionLoaded { token, items } => self.conversion_loaded(token, items),
            AppEvent::AssetDetailsReady { revision, details } => {
                self.finish_asset_details(revision, details);
            }
            AppEvent::EditSaved { id, result } => {
                self.saving = None;
                let destination = self.save_destination.take();
                if let Some(app) = self.app() { app.set_edit_saving(false); }
                match result {
                    Ok(()) => {
                        self.drafts.remove(&id);
                        self.edit.params = EditParams::default();
                        self.edit.history = vec![EditParams::default()];
                        self.edit.cursor = 0;
                        self.edit.version = file_version(&self.edit.path).ok();
                        self.edit.base_width = 0;
                        self.edit.base_height = 0;
                        actions::request_probe(&self.core, id, self.edit.path.clone());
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
                if let Some(app) = self.app() {
                    app.set_scan_status(status.as_str().into());
                }
                self.background_task(SCAN_TASK, "扫描文件", &format!("{status}\n{current}"), 1, 0, 0, 0);
            }
            AppEvent::ScanFinished { generation, report } => {
                if generation != self.generation {
                    return;
                }
                self.rebuild_formats();
                if let Some(app) = self.app() {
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
                            app.set_toast_message(error.clone().into());
                            app.set_toast_error(true);
                            self.toast_until = Some(Instant::now() + Duration::from_secs(5));
                        }
                    }
                }
                self.request_visible_thumbnails();
                let (state, detail) = match &report {
                    Ok(report) if report.canceled => (5, "扫描已取消".into()),
                    Ok(report) if report.truncated || report.errors > 0 => (3, actions::scan_summary_text(report)),
                    Ok(report) => (2, actions::scan_summary_text(report)),
                    Err(error) => (4, error.clone()),
                };
                self.background_task(SCAN_TASK, "扫描文件", &detail, state, 0, 0, 0);
                if self.page == 5 && self.conversion.waiting_for_scan {
                    self.load_conversion();
                }
            }
            AppEvent::DirectoryStats { generation, stats } => {
                if generation == self.generation {
                    self.show_directory_stats(stats);
                }
            }
            AppEvent::DirectoryContents { generation, children, descendants, sort } => {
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
                    app.set_child_folders(ModelRc::new(self.browser.child_folder_model.clone()));
                }
                app.set_show_descendants(descendants);
                self.update_folder_card_preferences();
                self.queue_directory_scroll_restore();
                self.request_visible_thumbnails();
                if let Some(session) = self.core.current_session() {
                    let current_sort = self.core.settings.read().folder_sorts.get(&session.path).copied().unwrap_or_default();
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
                    self.rebuild_rows();
                    self.restore_flow_anchor(refresh_anchor);
                    if offset == 0 && self.page == 0 {
                        if let Some(id) = self.browser.selected {
                            if self.entry_index(id).is_some() { self.select(id); }
                            else { self.clear_browser_selection(); }
                        }
                    }
                }
                if offset == 0 && self.page == 1 && self.browser.preview.id >= 0 {
                    self.browser.preview_items.set_vec(Vec::new());
                    let position = self.core.current_session().and_then(|session| {
                        self.core.catalog_for(&session).image_position(
                            session.id, &session.sort, &session.filter, self.browser.preview.id
                        ).ok().flatten()
                    }).unwrap_or(1);
                    if let Some(app) = self.app() {
                        app.set_preview_pos(position as i32);
                        app.set_preview_total(self.browser.total.max(position) as i32);
                    }
                    if let Some(meta) = actions::image_meta_for(&self.core, self.browser.preview.id)
                        && !meta.format.is_video()
                    {
                        self.set_preview_window(meta.id, meta.path);
                        if self.app().is_some_and(|app| !app.get_preview_loading()) {
                            self.core.preview_buffer.prefetch();
                        }
                    }
                    self.refresh_preview_items();
                }
                if let Some(app) = self.app() {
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
            }
            AppEvent::PageFailed { generation, error } => {
                if generation != self.generation {
                    return;
                }
                if self.browser.query_pending {
                    self.clear_browser_results();
                }
                self.browser.loading_more = false;
                if let Some(app) = self.app() {
                    app.set_loading_more(false);
                    app.set_toast_message(format!("加载图片失败：{error}").into());
                    app.set_toast_error(true);
                }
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
                    let Some(entry) = self.browser.entries.get(index) else { continue };
                    if entry.meta.id != id || entry.meta.path != request.path { continue; }
                    let selected = self.browser.selected == Some(id);
                    if let Ok(image) = &result
                        && self.browser.entries[index].remember_ratio(image.width(), image.height())
                        && self.ui.global::<App>().get_browser_layout() != 0 {
                        self.browser.flow.defer_reflow();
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
            AppEvent::ProbeReady { id, info } => {
                let Ok(info) = info else { return };
                if let Some(entry) = self.browser.entries.iter_mut().find(|entry| entry.meta.id == id) {
                    if self.ui.global::<App>().get_browser_layout() != 0
                        && (entry.meta.width != Some(info.width) || entry.meta.height != Some(info.height)
                            || entry.meta.orientation != info.orientation) {
                        self.browser.flow.defer_reflow();
                    }
                    entry.meta.width = Some(info.width);
                    entry.meta.height = Some(info.height);
                    entry.meta.orientation = info.orientation;
                }
                if let Some(index) = self.entry_index(id) {
                    self.refresh_row(index);
                }
                if self.browser.selected == Some(id) {
                    self.select(id);
                }
                if self.browser.preview.id == id && let Some(app) = self.app() {
                    let (w, h) = if (5..=8).contains(&info.orientation) {
                        (info.height, info.width)
                    } else {
                        (info.width, info.height)
                    };
                    app.set_preview_source_w(w as i32);
                    app.set_preview_source_h(h as i32);
                }
                if self.edit.id == id {
                    (self.edit.base_width, self.edit.base_height) = if (5..=8).contains(&info.orientation) {
                        (info.height, info.width)
                    } else {
                        (info.width, info.height)
                    };
                    self.sync_edit_size_info();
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
                        if let Some(app) = self.app() {
                            app.set_preview_image(slint::Image::from_rgba8(image));
                            app.set_preview_w(width as i32);
                            app.set_preview_h(height as i32);
                            app.set_preview_loading(false);
                            app.set_preview_id(id as i32);
                        }
                        self.core.preview_buffer.prefetch();
                    }
                    RenderKind::Editor => {
                        if self.page != 2 || seq != self.edit.seq {
                            return;
                        }
                        if let Some(app) = self.app() {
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
                if let Some(app) = self.app() {
                    match kind {
                        RenderKind::Preview => app.set_preview_loading(false),
                        RenderKind::Editor => app.set_edit_loading(false),
                        RenderKind::Conversion => {}
                    }
                }
                self.report_open_failure(&path, &error, missing);
            }
            AppEvent::Task(snapshot) => self.update_task(snapshot, true),
            AppEvent::Toast { message, error } => {
                if let Some(app) = self.app() {
                    app.set_toast_in_settings(false);
                    app.set_toast_message(message.into());
                    app.set_toast_error(error);
                }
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
                if let Some(app) = self.app() {
                    app.set_recent_folders(ModelRc::new(self.folder_model.clone()));
                    app.set_library_stats(stats.clone().into());
                    app.set_db_stats(stats.into());
                }
            }
            AppEvent::CacheStats(text) => {
                if let Some(app) = self.app() {
                    app.set_cache_stats(text.into());
                }
            }
            AppEvent::RefreshRequested => self.refresh(),
        }
        if settings_changed {
            self.sync_settings_window();
        }
    }

    fn start_scan_task(&mut self) {
        self.background_task(SCAN_TASK, "扫描文件", "正在读取目录…", 1, 0, 0, 0);
    }

    #[allow(clippy::too_many_arguments)]
    fn background_task(&mut self, id: u64, title: &str, detail: &str, state: i32, done: usize, total: usize, failed: usize) {
        let status = match state {
            1 => "进行中",
            2 => "已完成",
            3 => "部分完成",
            4 => "失败",
            _ => "已取消",
        };
        let progress = if total > 0 { done as f32 / total as f32 } else if state == 2 { 1.0 } else { -1.0 };
        self.update_task(TaskSnapshot {
            id, title: title.into(), detail: detail.into(), status: status.into(),
            state, progress, done, total, failed, cancelable: false, retryable: false,
        }, id == UPDATE_DOWNLOAD_TASK);
    }

    fn update_task(&mut self, snapshot: TaskSnapshot, important: bool) {
        let index = self.tasks.iter().position(|task| task.id == snapshot.id);
        let was_active = index.is_some_and(|index| self.tasks[index].state <= 1);
        let active = snapshot.state <= 1;
        if !active && (snapshot.id == UPDATE_CHECK_TASK
            || (snapshot.id == SCAN_TASK && matches!(snapshot.state, 2 | 5)))
        {
            if let Some(index) = index {
                self.tasks.remove(index);
                self.rebuild_task_model();
            }
            return;
        }
        if snapshot.state == 2 && (was_active || index.is_none()) {
            self.task_check_until = Some(Instant::now() + Duration::from_millis(900));
            self.ui.global::<App>().set_task_completed(true);
        }
        if important {
            let app = self.ui.global::<App>();
            let begins = index.is_none() || (active && !was_active);
            if begins {
                self.important_task = Some(snapshot.id);
                app.set_task_notice_open(true);
            }
            if self.important_task == Some(snapshot.id) && app.get_task_notice_open() {
                app.set_task_notice_title(snapshot.title.as_str().into());
                app.set_task_notice_status(snapshot.status.as_str().into());
                app.set_task_notice_detail(snapshot.detail.as_str().into());
                app.set_task_notice_progress(snapshot.progress);
                app.set_task_notice_active(active);
                app.set_task_notice_error(matches!(snapshot.state, 3 | 4 | 6));
                self.task_notice_until = (!active).then(|| Instant::now() + Duration::from_secs(5));
            }
        }
        if let Some(index) = index {
            self.tasks[index] = snapshot;
        } else {
            self.tasks.push(snapshot);
        }
        self.rebuild_task_model();
    }

    fn tick_task_status(&mut self, now: Instant) {
        let progress = self.core.thumbnail_progress(self.generation);
        if progress != self.thumbnail_progress {
            self.thumbnail_progress = progress;
            if let Some(progress) = progress.filter(|progress| progress.done < progress.total) {
                let pending = progress.total - progress.done - progress.running;
                let detail = format!("等待 {pending} · 处理中 {}", progress.running);
                self.background_task(THUMBNAIL_TASK, "加载缩略图", &detail, 1,
                    progress.done, progress.total, progress.failed);
            } else if let Some(index) = self.tasks.iter().position(|task| task.id == THUMBNAIL_TASK) {
                self.tasks.remove(index);
                self.rebuild_task_model();
            }
        }
        if !self.ui.global::<App>().get_scanning() && self.tasks.iter().any(|task| task.id == SCAN_TASK && task.state == 1) {
            self.background_task(SCAN_TASK, "扫描文件", "", 5, 0, 0, 0);
        }
        let app = self.ui.global::<App>();
        if self.task_check_until.is_some_and(|until| now >= until) {
            self.task_check_until = None;
            app.set_task_completed(false);
        }
        if self.task_notice_until.is_some_and(|until| now >= until) {
            self.task_notice_until = None;
            app.set_task_notice_open(false);
        }
    }

    fn rebuild_task_model(&mut self) {
        let rows: Vec<TaskRow> = self
            .tasks
            .iter()
            .rev()
            .map(|task| TaskRow {
                id: task.id as i32,
                title: task.title.clone().into(),
                detail: task.detail.clone().into(),
                status: task.status.clone().into(),
                progress: task.progress,
                done: task.done as i32,
                total: task.total as i32,
                failed: task.failed as i32,
                state: task.state,
                cancelable: task.cancelable,
                retryable: task.retryable,
            })
            .collect();
        let mut active = 0;
        let mut known = 0;
        let mut sum = 0.0;
        for task in self.tasks.iter().filter(|task| task.state <= 1) {
            active += 1;
            if task.progress >= 0.0 {
                known += 1;
                sum += task.progress;
            }
        }
        self.task_model.set_vec(rows);
        if let Some(app) = self.app() {
            app.set_tasks(ModelRc::new(self.task_model.clone()));
            app.set_active_tasks(active);
            app.set_task_progress(if known > 0 { sum / known as f32 } else { -1.0 });
            app.set_task_spinning(active > known);
        }
    }

    // -----------------------------------------------------------------------
    // Editing callbacks
    // -----------------------------------------------------------------------
    fn jump_to_editor_for_selected(&mut self) {
        if let Some(id) = self.browser.selected {
            self.open_editor(id);
        }
    }

    fn crop_preset(&mut self, preset: i32) {
        let (mut width, mut height) = (self.edit.base_width, self.edit.base_height);
        if self.edit.params.rotation.swaps_axes() {
            std::mem::swap(&mut width, &mut height);
        }
        if width == 0 || height == 0 {
            return;
        }
        let target = match preset {
            0 => 1.0f32,
            1 => 16.0 / 9.0,
            2 => 4.0 / 3.0,
            _ => return,
        };
        let image_aspect = width as f32 / height as f32;
        let (cw, ch) = if image_aspect > target {
            (target / image_aspect, 1.0)
        } else {
            (1.0, image_aspect / target)
        };
        let crop = CropRect {
            x: (1.0 - cw) / 2.0,
            y: (1.0 - ch) / 2.0,
            width: cw,
            height: ch,
        };
        self.apply_params(|params| params.crop = Some(crop));
        if let Some(app) = self.app() {
            app.set_crop_mode(false);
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
        let index = self.app().map(|app| app.get_export_format_index()).unwrap_or(0);
        if let Some(app) = self.app() {
            app.set_export_target_count(1);
            app.set_export_open(true);
        }
        self.export_hint_for(index);
    }

    fn export_confirm(&mut self, format_label: &str, quality: i32, max_w: i32, max_h: i32, policy: i32) {
        let options = actions::export_options_from_ui(
            actions::export_format_from_label(format_label),
            quality as u8,
            max_w.max(0) as u32,
            max_h.max(0) as u32,
            actions::policy_from_index(policy),
        );
        if let Some(app) = self.app() {
            app.set_export_open(false);
        }
        let target_items = self.browser.selected
            .and_then(|id| actions::image_meta_for(&self.core, id)
                .map(|meta| TaskItem { id, path: meta.path, edits: self.draft_for(id).map(EditState::export_edits), rename_target: None }))
            .into_iter()
            .collect();
        if matches!(options.output, OutputPolicy::Overwrite) {
            self.pending_confirm = Some(PendingConfirm::Export(target_items, options));
            if let Some(app) = self.app() {
                app.set_confirm_title("覆盖已存在的文件？".into());
                app.set_confirm_body(
                    "导出将替换目标位置同名文件，源图不会被修改。该操作无法撤销。".into(),
                );
                app.set_confirm_label("覆盖并导出".into());
                app.set_confirm_danger(true);
                app.set_confirm_open(true);
            }
            return;
        }
        actions::start_export(&self.core, target_items, options, "导出 1 张图片".into());
    }

    fn confirm_accepted(&mut self) {
        if let Some(app) = self.app() {
            app.set_confirm_open(false);
            app.set_confirm_discard(false);
        }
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
            PendingConfirm::Exit => self.close_windows(),
            PendingConfirm::Export(items, options) => {
                actions::start_export(&self.core, items, options, "导出 1 张图片".into());
            }
        }
    }

    fn confirm_editor_leave(&mut self, destination: EditorDestination) -> bool {
        if self.page != 2 || self.edit.params.is_identity() {
            return false;
        }
        if self.pending_confirm.is_none() {
            self.pending_confirm = Some(PendingConfirm::LeaveEditor(destination));
            let app = self.ui.global::<App>();
            app.set_confirm_title("保存编辑后离开？".into());
            app.set_confirm_body("保存会覆盖原图，重新编码可能移除原有元数据。".into());
            app.set_confirm_label("保存并离开".into());
            app.set_confirm_danger(false);
            app.set_confirm_discard(true);
            app.set_confirm_open(true);
        }
        true
    }

    fn complete_editor_leave(&mut self, destination: EditorDestination) {
        match destination {
            EditorDestination::Page(page) => self.set_page(page),
            EditorDestination::Preview(id) => self.open_preview(id),
            EditorDestination::Editor(id) => self.open_editor(id),
            EditorDestination::Folder(path, new_root) => self.open_folder_at(path, new_root),
            EditorDestination::Image(path) => self.open_image_path(path),
            EditorDestination::Drop(paths) => self.drop_paths(paths),
            EditorDestination::Inbox(path) => self.open_inbox_folder(path, None, false),
            EditorDestination::Exit => self.request_exit(),
        }
    }

    fn discard_edit_and_leave(&mut self) {
        let Some(PendingConfirm::LeaveEditor(destination)) = self.pending_confirm.take() else {
            return;
        };
        self.cancel_confirm();
        let cleared = self.core.with_image_catalog(self.edit.id, |catalog| catalog.clear_edit_session(self.edit.id));
        if let Some(Err(error)) = cleared {
            self.toast(format!("无法丢弃编辑：{error}"), true);
            return;
        }
        self.drafts.remove(&self.edit.id);
        self.edit.params = EditParams::default();
        self.edit.history = vec![EditParams::default()];
        self.edit.cursor = 0;
        self.sync_params_ui();
        self.update_history_ui();
        self.complete_editor_leave(destination);
        if self.page == 2 && self.edit.params.is_identity() {
            self.render_edit_immediately();
        }
    }

    fn confirm_save_edit(&mut self) {
        if self.edit.params.is_identity() || self.saving.is_some() || self.page != 2
            || self.pending_confirm.is_some()
        {
            return;
        }
        self.pending_confirm = Some(PendingConfirm::SaveEdit);
        let Some(app) = self.app() else { return };
        app.set_confirm_title("保存到原文件？".into());
        app.set_confirm_body("保存会覆盖原文件并清空撤销历史。重新编码可能移除原有元数据。".into());
        app.set_confirm_label("保存并覆盖".into());
        app.set_confirm_danger(true);
        app.set_confirm_open(true);
    }

    fn save_edit(&mut self) {
        let id = self.edit.id;
        let path = self.edit.path.clone();
        let params = self.edit.params.clone();
        let version = self.edit.version;
        let core = Arc::clone(&self.core);
        self.saving = Some(id);
        if let Some(app) = self.app() { app.set_edit_saving(true); }
        std::thread::spawn(move || {
            let result = (|| -> Result<(), gimage_core::EngineError> {
                let _editing = core.image_writes.write();
                let check_version = || {
                    let current = file_version(&path)
                        .map_err(|error| gimage_core::EngineError::io(&path, error))?;
                    if Some(current) == version {
                        Ok(())
                    } else {
                        Err(gimage_core::EngineError::encode(&path, "文件已被其它程序修改，请导出副本"))
                    }
                };
                check_version()?;
                let format = gimage_engine::replacement_format(&path)?;
                let image = core.engine.render(&path, &params, None)?;
                gimage_engine::write_atomic_checked(core.engine.as_ref(), &image, format, 95, &path, check_version)?;
                if let Some(Err(error)) = core.with_image_catalog(id, |catalog| catalog.clear_edit_session(id)) {
                    tracing::warn!(%error, id, "failed to clear legacy edit session");
                }
                Ok(())
            })().map_err(|error| error.user_message());
            core.emit(AppEvent::EditSaved { id, result });
        });
    }

    pub fn can_exit(&mut self) -> bool {
        if self.inbox.is_moving() {
            self.toast("正在移动待收录素材，请稍候。".into(), false);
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
        self.pending_confirm = Some(PendingConfirm::Exit);
        if let Some(app) = self.app() {
            app.set_confirm_title("关闭并丢弃未保存的编辑？".into());
            app.set_confirm_body(format!("有 {pending} 张图片的草稿尚未保存。").into());
            app.set_confirm_label("丢弃并关闭".into());
            app.set_confirm_danger(true);
            app.set_confirm_open(true);
        }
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

    fn check_updates(&mut self, automatic: bool) {
        let app = self.ui.global::<App>();
        if !app.get_updater_available() || app.get_update_busy() || self.pending_confirm.is_some() {
            return;
        }
        app.set_update_busy(true);
        app.set_update_status("正在检查…".into());
        self.background_task(UPDATE_CHECK_TASK, "检查版本更新", "", 1, 0, 0, 0);
        let core = Arc::clone(&self.core);
        let started = std::thread::Builder::new().name("gimage-update-check".into()).spawn(move || {
            core.emit(AppEvent::UpdateChecked { result: updater::check(), automatic });
        });
        if let Err(error) = started {
            self.update_checked(Err(error.to_string()), automatic);
        }
    }

    fn update_checked(&mut self, result: Result<Option<updater::Update>, String>, automatic: bool) {
        let app = self.ui.global::<App>();
        app.set_update_busy(false);
        app.set_update_status("".into());
        let (state, detail) = match &result {
            Ok(Some(update)) => (2, format!("发现 GImage {}", update.version)),
            Ok(None) => (2, "已是最新版本".into()),
            Err(error) => (4, error.clone()),
        };
        self.background_task(UPDATE_CHECK_TASK, "检查版本更新", &detail, state, 0, 0, 0);
        let app = self.ui.global::<App>();
        match result {
            Ok(Some(update)) if self.pending_confirm.is_none() && !app.get_export_open()
                && !app.get_inbox_move_open() && !app.get_transfer_open() => {
                app.set_confirm_title(format!("发现 GImage {}", update.version).into());
                app.set_confirm_body(format!("当前版本 {}。确认后将下载并校验新版，完成后重启 GImage。", env!("CARGO_PKG_VERSION")).into());
                app.set_confirm_label("下载并更新".into());
                app.set_confirm_danger(false);
                app.set_confirm_discard(false);
                self.pending_confirm = Some(PendingConfirm::Update(update));
                app.set_confirm_open(true);
            }
            Ok(Some(update)) => self.update_toast(format!("发现新版 {}，请关闭当前对话框后重新检查。", update.version), false),
            Ok(None) if !automatic => self.update_toast("已是最新版本".into(), false),
            Err(error) if !automatic => self.update_toast(error, true),
            Err(error) => tracing::warn!(%error, "startup update check failed"),
            Ok(None) => {}
        }
    }

    fn update_toast(&mut self, message: String, error: bool) {
        self.toast(message, error);
        let visible = self.settings_window.as_ref().is_some_and(|window| window.window().is_visible());
        self.ui.global::<App>().set_toast_in_settings(visible);
    }

    fn ready_to_update(&self) -> bool {
        self.saving.is_none()
            && self.pending_confirm.is_none()
            && self.edit.params.is_identity()
            && self.drafts.values().all(|draft| draft.params.is_identity())
            && !self.tasks.iter().any(|task| task.cancelable && task.state <= 1)
            && !self.ui.global::<App>().get_export_open()
    }

    fn download_update(&mut self, update: updater::Update) {
        if !self.ready_to_update() {
            self.toast("请先保存编辑并完成当前任务，再进行更新。".into(), false);
            return;
        }
        let app = self.ui.global::<App>();
        app.set_update_busy(true);
        app.set_update_status("正在下载并校验…".into());
        self.background_task(UPDATE_DOWNLOAD_TASK, "更新 GImage", "正在下载并校验…", 1, 0, 0, 0);
        let core = Arc::clone(&self.core);
        let started = std::thread::Builder::new().name("gimage-update-download".into()).spawn(move || {
            core.emit(AppEvent::UpdateDownloaded(updater::download(update)));
        });
        if let Err(error) = started {
            self.update_downloaded(Err(error.to_string()));
        }
    }

    fn update_downloaded(&mut self, result: Result<updater::StagedUpdate, String>) {
        let app = self.ui.global::<App>();
        app.set_update_busy(false);
        app.set_update_status("".into());
        let outcome = result.and_then(|staged| {
            if !self.ready_to_update() {
                return Err("有编辑或任务正在进行。请完成后重新更新。".into());
            }
            staged.launch()
        });
        match outcome {
            Ok(()) => {
                self.background_task(UPDATE_DOWNLOAD_TASK, "更新 GImage", "校验完成，正在重启", 2, 0, 0, 0);
                self.close_windows();
            }
            Err(error) => self.background_task(UPDATE_DOWNLOAD_TASK, "更新 GImage", &error, 4, 0, 0, 0),
        }
    }

    // -----------------------------------------------------------------------
    // Settings
    // -----------------------------------------------------------------------
    fn settings_apply(&mut self) {
        let Some(app) = self.app() else { return };
        let draft = self.settings_window.as_ref().map(|window| window.global::<App>())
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
        settings.external_drop_action = gimage_core::settings::ExternalDropAction::from_index(
            draft.get_settings_external_drop());
        settings.recursive_scan = draft.get_settings_recursive();
        settings.include_hidden = draft.get_settings_hidden();
        settings.low_power = draft.get_settings_low_power();
        settings.check_updates_on_startup = draft.get_settings_check_updates();
        settings.clipboard_path_previews = draft.get_settings_clipboard_path_previews();
        settings.file_menu_positions = [
            draft.get_settings_context_browse(), draft.get_settings_context_convert(), draft.get_settings_context_rename(),
        ].map(|position| position.clamp(0, 2) as u8);
        settings.explorer_menu_enabled = draft.get_settings_explorer_menu();
        let settings = settings.normalized();
        let update_explorer_menu =
            cfg!(windows) && (settings.explorer_menu_enabled || previous.explorer_menu_enabled);
        if update_explorer_menu {
            if let Err(error) = crate::native::explorer_menu(settings.explorer_menu_enabled, settings.file_menu_positions) {
                tracing::warn!(%error, "could not update Explorer context menu");
                let _ = crate::native::explorer_menu(previous.explorer_menu_enabled, previous.file_menu_positions);
                self.toast(format!("无法更新资源管理器菜单：{error}"), true);
                return;
            }
        }
        if let Err(error) = settings.save(&gimage_core::paths::settings_path()) {
            if update_explorer_menu {
                let _ = crate::native::explorer_menu(previous.explorer_menu_enabled, previous.file_menu_positions);
            }
            app.set_toast_message(format!("保存设置失败：{error}").into());
            app.set_toast_error(true);
            self.toast_until = Some(Instant::now() + Duration::from_secs(5));
            return;
        }
        self.core.update_settings(settings.clone());

        let theme = self.ui.global::<Theme>();
        let [browse, convert, rename] = settings.file_menu_positions.map(i32::from);
        app.set_context_browse(browse);
        app.set_context_convert(convert);
        app.set_context_rename(rename);
        app.set_settings_external_drop(settings.external_drop_action.index());
        app.set_settings_clipboard_path_previews(settings.clipboard_path_previews);
        app.set_scan_depth_limit(i32::from(settings.effective_scan_depth()));
        theme.set_dark(matches!(settings.theme, gimage_core::Theme::Dark));
        theme.set_low_power(settings.low_power);
        self.core.cache.set_memory_budget(settings.thumbnail_memory_bytes());
        let freed = self
            .core
            .cache
            .set_disk_budget(settings.disk_cache_bytes())
            .unwrap_or(0);
        let cache_text = actions::cache_stats_text(&self.core);
        app.set_cache_stats(cache_text.into());
        app.set_toast_message(
            format!(
                "设置已保存{}",
                if freed > 0 {
                    format!("，清理了 {}", size_text(freed))
                } else {
                    String::new()
                }
            )
            .into(),
        );
        app.set_toast_error(false);
        self.toast_until = Some(Instant::now() + Duration::from_secs(4));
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
        if let Some(window) = &self.settings_window {
            let _ = window.hide();
        }
        let app = self.ui.global::<App>();
        app.set_confirm_in_settings(false);
        app.set_toast_in_settings(false);
    }

    fn refresh_settings_stats(&mut self) {
        let core = Arc::clone(&self.core);
        let _ = std::thread::Builder::new().name("gimage-settings-stats".into()).spawn(move || {
            let cache = actions::cache_stats_text(&core);
            let stats = core.catalog.lock()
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
            let caps = &core.capabilities;
            let engine = format!(
                "图像引擎：{} {}\n可读：{}\n可写：{}\n编辑、导出按单帧处理：{}\n预览可播放 GIF、动态 WebP 和 APNG",
                caps.engine_name,
                caps.engine_version,
                caps.readable.iter().map(|f| f.label()).collect::<Vec<_>>().join(" / "),
                caps.writable.iter().map(|f| f.label()).collect::<Vec<_>>().join(" / "),
                caps.single_frame_only.iter().map(|f| f.label()).collect::<Vec<_>>().join(" / ")
            );
            core.emit(AppEvent::SettingsStats { cache, catalog: stats, engine });
        });
    }

    fn show_settings(&mut self) {
        if self.settings_window.is_none() {
            let window = match SettingsWindow::new() {
                Ok(window) => window,
                Err(error) => { self.toast(format!("无法打开设置：{error}"), true); return; }
            };
            let app = window.global::<App>();
            app.set_macos(cfg!(target_os = "macos"));
            app.set_windows(cfg!(windows));
            app.set_updater_available(updater::available());
            let weak = window.as_weak();
            let main = self.ui.as_weak();
            window.on_dismiss(move || {
                if let Some(window) = weak.upgrade() { let _ = window.hide(); }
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
                    crate::native::guard_size(&window, &size_timer, event, (window.get_minimum_w(), window.get_minimum_h()));
                }
                EventResult::Propagate
            });
            self.settings_window = Some(window);
        }
        let window = self.settings_window.as_ref().unwrap();
        if !window.window().is_visible() {
            let app = window.global::<App>();
            let settings = self.core.settings_snapshot();
            app.set_settings_dark(matches!(settings.theme, gimage_core::Theme::Dark));
            app.set_settings_thumb_px(settings.thumbnail_px as i32);
            app.set_settings_concurrency(settings.concurrency as i32);
            app.set_settings_mem_mb(settings.memory_cache_mb as i32);
            app.set_settings_disk_mb(settings.disk_cache_mb as i32);
            app.set_settings_external_drop(settings.external_drop_action.index());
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
        let Some(window) = self.settings_window.as_ref().filter(|window| window.window().is_visible()) else {
            source.set_confirm_in_settings(false);
            source.set_toast_in_settings(false);
            return;
        };
        let owns_confirm = source.get_confirm_open()
            && matches!(self.pending_confirm, Some(PendingConfirm::Update(_) | PendingConfirm::RemoveLibrary(_)));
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
            get_libraries => set_libraries,
            get_watch_directories => set_watch_directories,
            get_cache_stats => set_cache_stats,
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
            self.update_thumbnail_viewport(0..0);
        }
        if let Some(app) = self.app() {
            app.set_page(page);
        }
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
        if let Some(app) = self.app() {
            app.set_toast_in_settings(false);
            app.set_toast_message(message.into());
            app.set_toast_error(error);
        }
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

    fn export_hint_for(&mut self, index: i32) {
        let label = self
            .app()
            .map(|app| {
                let formats = app.get_export_formats();
                formats
                    .row_data(index as usize)
                    .map(|value| value.to_string())
                    .unwrap_or_default()
            })
            .unwrap_or_default();
        let hint = match label.as_str() {
            "WebP" => "WebP 使用无损编码，质量参数不生效",
            "PNG" | "BMP" | "TIFF" => "该格式为无损编码，质量参数不生效",
            _ => "",
        };
        if let Some(app) = self.app() {
            app.set_export_hint(hint.into());
        }
    }

    fn clear_cache(&mut self) {
        match self.core.cache.clear() {
            Ok(()) => {
                self.reset_thumbnails();
                let text = actions::cache_stats_text(&self.core);
                if let Some(app) = self.app() {
                    app.set_cache_stats(text.into());
                }
                self.toast("缩略图缓存已清理".into(), false);
            }
            Err(error) => self.toast(format!("清理缓存失败：{error}"), true),
        }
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

fn push(queue: &ActionQueue, action: impl FnOnce(&mut UiState) + 'static) {
    if let Ok(mut queue) = queue.try_borrow_mut() {
        queue.push_back(Box::new(action));
    }
    ACTION_WAKER.with(|cell| {
        if let Some(waker) = cell.borrow().as_ref() {
            waker();
        }
    });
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
            "copy-path" => self.copy_text(display_path(&meta.path)),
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

    fn edit_param(&mut self, field: &str, value: f32) {
        match field {
            "open-editor" => {
                if let Some(id) = self.browser.selected {
                    self.open_editor(id);
                }
            }
            "exposure" => self.apply_params(|params| params.exposure = value),
            "contrast" => self.apply_params(|params| params.contrast = value),
            "saturation" => self.apply_params(|params| params.saturation = value),
            "temperature" => self.apply_params(|params| params.temperature = value),
            "crop-mode" => {
                if let Some(app) = self.app() {
                    app.set_crop_mode(value > 0.5);
                }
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

    fn cancel_task(&mut self, id: i64) {
        if self.core.task_cancel(id as u64) {
            self.toast("已请求取消，正在等待当前图片处理完成".into(), false);
        }
    }

    fn retry_task(&mut self, id: i64) {
        let core = Arc::clone(&self.core);
        actions::retry_task(&core, id as u64);
    }

    fn clear_finished_tasks(&mut self) {
        let core = &self.core;
        self.tasks.retain(|task| {
            matches!(task.state, 0 | 1)
                || (task.retryable && matches!(task.state, 3 | 4))
                || (task.state == 6 && !core.clear_interrupted_task(task.id))
        });
        self.rebuild_task_model();
    }

    fn set_theme(&mut self, dark: bool) {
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

    fn open_data_folder(&mut self) {
        let dir = self.core.data_dir().to_path_buf();
        let _ = gimage_core::paths::ensure_dir(&dir);
        reveal_in_explorer(&dir);
    }

    fn cancel_confirm(&mut self) {
        self.pending_confirm = None;
        if let Some(app) = self.app() {
            app.set_confirm_open(false);
            app.set_confirm_discard(false);
        }
    }

    fn apply_crop_rect(&mut self, x: f32, y: f32, w: f32, h: f32) {
        let a = MarkPoint { x, y }.to_source(&self.edit.params);
        let b = MarkPoint { x: x + w, y: y + h }.to_source(&self.edit.params);
        self.apply_params(|params| {
            params.crop = Some(CropRect {
                x: a.x.min(b.x),
                y: a.y.min(b.y),
                width: (a.x - b.x).abs(),
                height: (a.y - b.y).abs(),
            });
        });
        if let Some(app) = self.app() {
            app.set_crop_mode(false);
        }
    }

    fn toggle_crop_mode(&mut self) {
        self.cancel_mark();
        if let Some(app) = self.app() { app.set_mark_tool(0); }
        let next = !self.app().map(|app| app.get_crop_mode()).unwrap_or(false);
        if next {
            let had_crop = self.edit.params.crop.is_some();
            self.apply_params(|params| params.crop = None);
            if had_crop {
                self.edit_render_now();
            }
        }
        if let Some(app) = self.app() {
            app.set_crop_mode(next);
        }
    }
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
    simple!(on_refresh, |s| s.refresh());
    simple!(on_load_more, |s| s.load_more());
    simple!(on_undo, |s| s.undo());
    simple!(on_redo, |s| s.redo());
    simple!(on_prev_image, |s| s.navigate(-1));
    simple!(on_next_image, |s| s.navigate(1));
    simple!(on_export_current, |s| s.open_export_copy());
    simple!(on_open_export, |s| s.open_export_copy());
    simple!(on_open_batch_export, |s| s.set_page(5));
    simple!(on_select_all, |s| s.select_all_browser());
    simple!(on_clear_marked, |s| s.clear_browser_selection());
    {
        let queue = Rc::clone(&queue);
        app.on_scan_depth_changed(move |depth| push(&queue, move |s| s.change_scan_depth(depth)));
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
    simple!(on_rename_apply, |s| s.confirm_rename_plan());
    simple!(on_settings_apply, |s| s.settings_apply());
    simple!(on_check_updates, |s| s.check_updates(false));
    simple!(on_cache_clear, |s| s.clear_cache());
    simple!(on_open_data_folder, |s| s.open_data_folder());
    simple!(on_file_associations, |s| {
        if let Err(error) = crate::native::file_associations() {
            s.toast(error, true);
        }
    });
    simple!(on_confirm_accepted, |s| s.confirm_accepted());
    simple!(on_confirm_discarded, |s| s.discard_edit_and_leave());
    simple!(on_confirm_canceled, |s| s.cancel_confirm());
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
            push(&queue, move |s| s.edit_param(&field, value as f32));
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
        app.on_export_format_changed(move |index| {
            let queue = Rc::clone(&queue);
            push(&queue, move |s| s.export_hint_for(index));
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
    {
        let queue = Rc::clone(&queue);
        app.on_toast_shown(move |message, error| {
            let queue = Rc::clone(&queue);
            let message = message.to_string();
            push(&queue, move |s| s.toast(message, error));
        });
    }
}

pub fn setup_initial_library(state: &mut UiState, startup_path: Option<PathBuf>, workbench: Option<i32>) {
    actions::publish_library(&state.core);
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
            #[cfg(windows)]
            {
                use slint::winit_030::winit::event::{
                    DeviceId, MouseScrollDelta, TouchPhase, WindowEvent as NativeEvent,
                };
                let mut input = super::drop_files::NavigationInput::default();
                let device_id = DeviceId::dummy();
                input.handle(&ui, 1., &NativeEvent::CursorMoved {
                    device_id, position: (position.x as f64, position.y as f64).into(),
                });
                for delta in [-1.0_f32, -1., 1.] {
                    let before = app.get_file_grid_scroll();
                    let handled = input.handle(&ui, 1., &NativeEvent::MouseWheel {
                        device_id,
                        delta: MouseScrollDelta::LineDelta(0., delta),
                        phase: TouchPhase::Moved,
                    });
                    assert_eq!(handled, layout != BrowserLayout::Grid);
                    if handled {
                        let after = app.get_file_grid_scroll();
                        assert!((after - before - delta * 60.).abs() < 0.1,
                            "{layout:?}: wheel moved {} px instead of {} px immediately", after - before, delta * 60.);
                    }
                }
                let offset = app.get_file_grid_scroll();
                i_slint_backend_testing::mock_elapsed_time(Duration::from_millis(200));
                assert!((app.get_file_grid_scroll() - offset).abs() < 0.1,
                    "{layout:?}: motion continued after the last wheel event");
                assert!(!input.handle(&ui, 1., &NativeEvent::MouseWheel {
                    device_id,
                    delta: MouseScrollDelta::PixelDelta((0., -5.).into()),
                    phase: TouchPhase::Moved,
                }), "native touchpad input should not be replaced");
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
