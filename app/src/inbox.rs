use super::*;
use crate::intake_watch::{self, Asset, Configure, WatchSnapshot, WatchStatus};
use crate::transfer::FileOperationResult;
use crate::{InboxRow, InboxWindow, WatchDirectoryRow};
use gimage_core::WatchDirectory;
use slint::winit_030::WinitWindowAccessor;
use std::path::Path;

#[derive(Default)]
pub(super) struct InboxState {
    window: Option<InboxWindow>,
    watch: Option<crossbeam_channel::Sender<Configure>>,
    revision: u64,
    assets: Vec<Asset>,
    indexes: HashMap<PathBuf, usize>,
    removed: HashMap<PathBuf, FileVersion>,
    selected: HashSet<PathBuf>,
    cursor: Option<PathBuf>,
    anchor: Option<PathBuf>,
    model: Rc<VecModel<InboxRow>>,
    visible: Range<usize>,
    thumbnails: HashMap<PathBuf, (FileVersion, Option<slint::Image>)>,
    loading_thumbnails: bool,
    pending_move: Option<(Vec<Asset>, PathBuf)>,
    in_flight: HashMap<PathBuf, FileVersion>,
    preview_revision: u64,
    preview: Option<Asset>,
    video: Option<crate::video::Player>,
}

impl InboxState {
    pub(super) fn is_moving(&self) -> bool {
        !self.in_flight.is_empty()
    }
}

impl UiState {
    pub(super) fn configure_inbox(&mut self) {
        let directories = self.core.settings_snapshot().watch_directories;
        if self.inbox.watch.is_none() && directories.is_empty() {
            return;
        }
        self.inbox.revision = self.inbox.revision.wrapping_add(1);
        let revision = self.inbox.revision;
        let previous = self.ui.global::<App>().get_watch_directories();
        self.publish_watch_directories(
            directories
                .iter()
                .map(|config| {
                    let path = display_path(&config.path);
                    previous
                        .iter()
                        .find(|row| row.path == path && row.recursive == config.recursive)
                        .unwrap_or_else(|| watch_row(config, WatchStatus::Scanning))
                })
                .collect(),
        );
        if self.inbox.watch.is_none() {
            match intake_watch::start(Arc::clone(&self.core)) {
                Ok(watcher) => self.inbox.watch = Some(watcher),
                Err(error) => {
                    self.fail_inbox_watch(format!("无法启动监控：{error}"));
                    return;
                }
            }
        }
        if self.inbox.watch.as_ref().is_some_and(|watch| {
            watch
                .send(Configure {
                    revision,
                    directories,
                })
                .is_err()
        }) {
            self.inbox.watch = None;
            self.fail_inbox_watch("目录监控已停止。".into());
        }
    }

    fn fail_inbox_watch(&mut self, message: String) {
        let rows = self
            .core
            .settings_snapshot()
            .watch_directories
            .iter()
            .map(|config| WatchDirectoryRow {
                path: display_path(&config.path).into(),
                status: "监控未启动".into(),
                recursive: config.recursive,
            })
            .collect();
        self.publish_watch_directories(rows);
        self.inbox_status(message, true);
    }

    fn publish_watch_directories(&self, rows: Vec<WatchDirectoryRow>) {
        let app = self.ui.global::<App>();
        if let Some(window) = &self.inbox.window {
            window.set_has_watch(!rows.is_empty());
        }
        if !app.get_watch_directories().iter().eq(rows.iter().cloned()) {
            app.set_watch_directories(ModelRc::new(VecModel::from(rows)));
            self.sync_settings_window();
        }
    }

    fn add_watch_directory(&mut self) {
        let Some(path) = rfd::FileDialog::new()
            .set_title("添加监控目录")
            .pick_folder()
        else {
            return;
        };
        let path = match path.canonicalize() {
            Ok(path) if path.is_dir() => path,
            _ => {
                self.inbox_status("无法访问所选目录。".into(), true);
                return;
            }
        };
        let mut settings = self.core.settings_snapshot();
        if settings
            .watch_directories
            .iter()
            .any(|config| config.path == path)
        {
            self.inbox_status("此目录已在监控列表中。".into(), false);
            return;
        }
        settings.watch_directories.push(WatchDirectory {
            path,
            recursive: true,
        });
        self.save_watch_directories(settings);
    }

    fn edit_watch_directory(&mut self, display: &str, recursive: Option<bool>) {
        let mut settings = self.core.settings_snapshot();
        let Some(index) = settings
            .watch_directories
            .iter()
            .position(|config| display_path(&config.path) == display)
        else {
            return;
        };
        if let Some(recursive) = recursive {
            settings.watch_directories[index].recursive = recursive;
        } else {
            settings.watch_directories.remove(index);
        }
        self.save_watch_directories(settings);
    }

    fn save_watch_directories(&mut self, settings: Settings) {
        if let Err(error) = settings.save(&gimage_core::paths::settings_path()) {
            self.inbox_status(format!("无法保存监控目录：{error}"), true);
            return;
        }
        self.core.update_settings(settings);
        self.inbox_status(String::new(), false);
        self.configure_inbox();
    }

    pub(super) fn inbox_changed(&mut self, revision: u64, snapshot: WatchSnapshot) {
        if revision != self.inbox.revision {
            return;
        }
        self.publish_watch_directories(
            snapshot
                .directories
                .iter()
                .map(|(config, status)| watch_row(config, *status))
                .collect(),
        );
        let mut still_present = HashMap::new();
        let assets: Vec<_> = snapshot
            .assets
            .into_iter()
            .filter(|asset| {
                if self.inbox.removed.get(&asset.path) == Some(&asset.version) {
                    still_present.insert(asset.path.clone(), asset.version);
                    false
                } else {
                    true
                }
            })
            .collect();
        self.inbox.removed = still_present;
        if self.inbox.assets != assets {
            self.replace_inbox_assets(assets);
        }
    }

    fn replace_inbox_assets(&mut self, assets: Vec<Asset>) {
        self.inbox.indexes = assets
            .iter()
            .enumerate()
            .map(|(index, asset)| (asset.path.clone(), index))
            .collect();
        self.inbox
            .selected
            .retain(|path| self.inbox.indexes.contains_key(path));
        self.inbox.assets = assets;
        self.ui
            .global::<App>()
            .set_inbox_count(self.inbox.assets.len().min(i32::MAX as usize) as i32);
        if self
            .inbox
            .window
            .as_ref()
            .is_some_and(|window| window.window().is_visible())
        {
            self.rebuild_inbox_model();
            self.request_inbox_thumbnails();
        }
    }

    fn rebuild_inbox_model(&self) {
        self.inbox.model.set_vec(
            self.inbox
                .assets
                .iter()
                .map(|asset| {
                    let thumbnail = self
                        .inbox
                        .thumbnails
                        .get(&asset.path)
                        .filter(|(version, _)| *version == asset.version)
                        .and_then(|(_, image)| image.clone())
                        .unwrap_or_default();
                    InboxRow {
                        name: file_name_of(&asset.path).into(),
                        source: display_path(asset.path.parent().unwrap_or(&asset.source)).into(),
                        thumb: thumbnail,
                        video: ImageFormat::from_media_path(&asset.path)
                            .is_some_and(|format| format.is_video()),
                        marked: self.inbox.selected.contains(&asset.path),
                    }
                })
                .collect::<Vec<_>>(),
        );
        self.publish_inbox_selection();
    }

    fn show_inbox(&mut self, queue: ActionQueue) {
        if self.inbox.window.is_none() {
            let window = match InboxWindow::new() {
                Ok(window) => window,
                Err(error) => {
                    self.toast(format!("无法打开待收录窗口：{error}"), true);
                    return;
                }
            };
            window.set_items(ModelRc::new(Rc::clone(&self.inbox.model)));
            let app = window.global::<App>();
            let q = Rc::clone(&queue);
            window.on_command(move |cmd, id| push(&q, move |state| state.inbox_command(&cmd, id)));
            let q = Rc::clone(&queue);
            window.on_select(move |row, mode| push(&q, move |state| state.inbox_select(row, mode)));
            let q = Rc::clone(&queue);
            window.on_viewport(move |first, end| {
                push(&q, move |state| {
                    state.inbox.visible = first.max(0) as usize
                        ..(end.max(first).max(0) as usize).min(first.max(0) as usize + 64);
                    state.request_inbox_thumbnails();
                })
            });
            let q = Rc::clone(&queue);
            window.on_dismiss(move || push(&q, UiState::hide_inbox));
            let q = Rc::clone(&queue);
            window.window().on_close_requested(move || {
                push(&q, UiState::hide_inbox);
                slint::CloseRequestResponse::KeepWindowShown
            });
            let q = Rc::clone(&queue);
            app.on_confirm_accepted(move || push(&q, UiState::confirm_inbox_move));
            let q = Rc::clone(&queue);
            app.on_confirm_canceled(move || push(&q, UiState::cancel_inbox_move));
            let q = Rc::clone(&queue);
            app.on_video_command(move |cmd, value| {
                push(&q, move |state| {
                    if let Some(video) = &state.inbox.video
                        && let Err(error) = video.command(&cmd, value)
                    {
                        state.inbox_status(error, true);
                    }
                })
            });
            app.on_file_action(move |_, _| {
                push(&queue, |state| {
                    if let Some(asset) = &state.inbox.preview
                        && let Err(error) = crate::native::open_with(&asset.path)
                        && let Some(window) = &state.inbox.window
                    {
                        window.global::<App>().set_video_error(error.into());
                    }
                })
            });
            self.inbox.window = Some(window);
        }
        let window = self.inbox.window.as_ref().unwrap();
        let app = self.ui.global::<App>();
        let theme = self.ui.global::<Theme>();
        let inbox_theme = window.global::<Theme>();
        inbox_theme.set_dark(theme.get_dark());
        inbox_theme.set_low_power(theme.get_low_power());
        inbox_theme.set_font(theme.get_font());
        window.set_has_watch(app.get_watch_directories().row_count() > 0);
        self.rebuild_inbox_model();
        if let Err(error) = window.show() {
            self.toast(format!("无法显示待收录窗口：{error}"), true);
            return;
        }
        crate::native::set_window_shadow(window.window(), true);
        window.window().set_minimized(false);
        let _ = window
            .window()
            .with_winit_window(|native| native.focus_window());
        if self.inbox.visible.is_empty() {
            self.inbox.visible = 0..16;
        }
        self.request_inbox_thumbnails();
    }

    pub(super) fn hide_inbox(&mut self) {
        self.close_inbox_preview();
        self.cancel_inbox_move();
        if let Some(window) = &self.inbox.window {
            let _ = window.hide();
        }
        self.inbox.visible = 0..0;
        self.inbox.thumbnails.clear();
        self.inbox.model.set_vec(Vec::new());
    }

    fn inbox_status(&mut self, message: String, error: bool) {
        if let Some(window) = &self.inbox.window {
            window.set_status(message.clone().into());
            window.set_status_error(error);
            if window.window().is_visible() {
                return;
            }
        }
        if !message.is_empty() {
            self.toast(message, error);
        }
    }

    fn inbox_command(&mut self, command: &str, index: i32) {
        match command {
            "add" => self.add_watch_directory(),
            "escape" if self.inbox.preview.is_some() => self.close_inbox_preview(),
            "escape" if !self.inbox.selected.is_empty() => {
                self.set_inbox_selection(HashSet::new());
            }
            "escape" => self.hide_inbox(),
            "close-preview" => self.close_inbox_preview(),
            "preview" => self.preview_inbox_asset(index),
            "select-all" => {
                self.set_inbox_selection(self.inbox.indexes.keys().cloned().collect());
            }
            "pick-target" => self.pick_inbox_target(),
            _ => {}
        }
    }

    fn inbox_select(&mut self, index: i32, mode: i32) {
        let Ok(index) = usize::try_from(index) else {
            return;
        };
        let Some(asset) = self.inbox.assets.get(index) else {
            return;
        };
        let path = asset.path.clone();
        self.inbox.cursor = Some(path.clone());
        if mode == 3 {
            self.publish_inbox_selection();
            return;
        }
        let selected = if mode == 2 {
            let anchor = self
                .inbox
                .anchor
                .as_ref()
                .and_then(|path| self.inbox.indexes.get(path))
                .copied()
                .unwrap_or(index);
            self.inbox.assets[anchor.min(index)..=anchor.max(index)]
                .iter()
                .map(|asset| asset.path.clone())
                .collect()
        } else {
            self.inbox.anchor = Some(path.clone());
            if mode == 1 {
                let mut selected = self.inbox.selected.clone();
                if !selected.remove(&path) {
                    selected.insert(path);
                }
                selected
            } else {
                HashSet::from([path])
            }
        };
        self.set_inbox_selection(selected);
    }

    fn set_inbox_selection(&mut self, selected: HashSet<PathBuf>) {
        for path in selected.symmetric_difference(&self.inbox.selected) {
            if let Some(&index) = self.inbox.indexes.get(path)
                && let Some(mut row) = self.inbox.model.row_data(index)
            {
                row.marked = selected.contains(path);
                self.inbox.model.set_row_data(index, row);
            }
        }
        self.inbox.selected = selected;
        self.publish_inbox_selection();
    }

    fn publish_inbox_selection(&self) {
        if let Some(window) = &self.inbox.window {
            let cursor = self
                .inbox
                .cursor
                .as_ref()
                .and_then(|path| self.inbox.indexes.get(path))
                .copied();
            window.set_cursor(cursor.map_or(-1, |index| index as i32));
            window.set_selected_count(self.inbox.selected.len().min(i32::MAX as usize) as i32);
        }
    }

    fn request_inbox_thumbnails(&mut self) {
        if self
            .inbox
            .window
            .as_ref()
            .is_none_or(|window| !window.window().is_visible() || window.get_preview_open())
        {
            return;
        }
        let visible = self.inbox.visible.start.min(self.inbox.assets.len())
            ..self.inbox.visible.end.min(self.inbox.assets.len());
        for (path, _) in self.inbox.thumbnails.extract_if(|path, _| {
            self.inbox
                .indexes
                .get(path)
                .is_none_or(|index| !visible.contains(index))
        }) {
            if let Some(&index) = self.inbox.indexes.get(&path)
                && let Some(mut row) = self.inbox.model.row_data(index)
            {
                row.thumb = slint::Image::default();
                self.inbox.model.set_row_data(index, row);
            }
        }
        if self.inbox.loading_thumbnails {
            return;
        }
        let pending: Vec<_> = self.inbox.assets[visible]
            .iter()
            .filter(|asset| {
                self.inbox
                    .thumbnails
                    .get(&asset.path)
                    .is_none_or(|(version, _)| *version != asset.version)
            })
            .take(16)
            .cloned()
            .collect();
        if pending.is_empty() {
            return;
        }
        let core = Arc::clone(&self.core);
        let started = std::thread::Builder::new()
            .name("gimage-intake-thumbnails".into())
            .spawn(move || {
                let images = pending
                    .into_iter()
                    .map(|asset| {
                        let thumbnail = inbox_thumbnail(&core, &asset);
                        (asset, thumbnail)
                    })
                    .collect();
                core.emit(AppEvent::InboxThumbnails(images));
            });
        self.inbox.loading_thumbnails = started.is_ok();
    }

    pub(super) fn inbox_thumbnails(
        &mut self,
        images: Vec<(Asset, Option<Arc<gimage_core::RgbaImage>>)>,
    ) {
        self.inbox.loading_thumbnails = false;
        if self
            .inbox
            .window
            .as_ref()
            .is_none_or(|window| !window.window().is_visible())
        {
            return;
        }
        for (asset, image) in images {
            let Some(&index) = self.inbox.indexes.get(&asset.path) else {
                continue;
            };
            if self.inbox.assets[index].version != asset.version
                || !self.inbox.visible.contains(&index)
            {
                continue;
            }
            let image = image.as_deref().map(to_slint_image);
            if let Some(mut row) = self.inbox.model.row_data(index) {
                row.thumb = image.clone().unwrap_or_default();
                self.inbox.model.set_row_data(index, row);
            }
            self.inbox
                .thumbnails
                .insert(asset.path, (asset.version, image));
        }
        self.request_inbox_thumbnails();
    }

    fn preview_inbox_asset(&mut self, index: i32) {
        let Some(asset) = usize::try_from(index)
            .ok()
            .and_then(|index| self.inbox.assets.get(index))
            .cloned()
        else {
            return;
        };
        if self.inbox.in_flight.contains_key(&asset.path) {
            return;
        }
        let Some(window) = &self.inbox.window else {
            return;
        };
        self.inbox.preview_revision = self.inbox.preview_revision.wrapping_add(1);
        let revision = self.inbox.preview_revision;
        let video =
            ImageFormat::from_media_path(&asset.path).is_some_and(|format| format.is_video());
        window.set_preview_name(file_name_of(&asset.path).into());
        window.set_preview_status("正在加载…".into());
        window.set_preview_open(true);
        window.set_preview_video(video);
        self.inbox.cursor = Some(asset.path.clone());
        self.inbox.preview = Some(asset.clone());
        if video {
            let app = window.global::<App>();
            app.set_video_error("".into());
            app.set_video_playing(false);
            app.set_video_time(0.0);
            app.set_video_duration(0.0);
            match crate::video::Player::open(window.window(), &asset.path) {
                Ok(player) => self.inbox.video = Some(player),
                Err(error) => app.set_video_error(format!("无法播放视频：{error}").into()),
            }
        } else {
            let core = Arc::clone(&self.core);
            if let Err(error) = std::thread::Builder::new()
                .name("gimage-intake-preview".into())
                .spawn(move || {
                    let result = core
                        .engine
                        .render(&asset.path, &EditParams::default(), Some(PREVIEW_EDGE))
                        .map(|image| pixel_buffer(&image))
                        .map_err(|error| error.user_message());
                    core.emit(AppEvent::InboxPreview { revision, result });
                })
            {
                window.set_preview_status(format!("无法加载预览：{error}").into());
            }
        }
        self.publish_inbox_selection();
    }

    pub(super) fn inbox_preview(
        &mut self,
        revision: u64,
        result: Result<slint::SharedPixelBuffer<slint::Rgba8Pixel>, String>,
    ) {
        if revision != self.inbox.preview_revision || self.inbox.preview.is_none() {
            return;
        }
        if let Some(window) = &self.inbox.window {
            match result {
                Ok(image) => {
                    window.set_preview_image(slint::Image::from_rgba8(image));
                    window.set_preview_status("".into());
                }
                Err(error) => window.set_preview_status(error.into()),
            }
        }
    }

    fn close_inbox_preview(&mut self) {
        self.inbox.preview = None;
        self.inbox.video = None;
        if let Some(window) = &self.inbox.window {
            window.set_preview_open(false);
            window.set_preview_image(slint::Image::default());
        }
    }

    pub(super) fn update_inbox_video(&mut self) {
        let Some(window) = &self.inbox.window else {
            return;
        };
        if let Some(player) = &mut self.inbox.video
            && let Err(error) =
                player.update(&window.global::<App>(), window.window().scale_factor())
        {
            self.inbox.video = None;
            window
                .global::<App>()
                .set_video_error(format!("无法播放视频：{error}").into());
        }
    }

    fn pick_inbox_target(&mut self) {
        if self.inbox.selected.is_empty()
            || !self.inbox.in_flight.is_empty()
            || self.inbox.pending_move.is_some()
        {
            return;
        }
        let settings = self.core.settings_snapshot();
        let Some(root) = settings.library_roots.iter().find(|path| path.is_dir()) else {
            self.inbox_status("请先添加可访问的资源库。".into(), true);
            return;
        };
        let current = self.core.current_session().filter(|session| {
            session.temporary_catalog.is_none()
                && settings
                    .library_roots
                    .iter()
                    .any(|root| session.path.starts_with(root))
        });
        let Some(destination) = rfd::FileDialog::new()
            .set_title("选择资源库内的目标文件夹")
            .set_directory(
                current
                    .as_ref()
                    .map_or(root.as_path(), |session| &session.path),
            )
            .pick_folder()
        else {
            return;
        };
        let destination = match valid_target(&settings, &destination) {
            Ok(path) => path,
            Err(error) => {
                self.inbox_status(error, true);
                return;
            }
        };
        let assets: Vec<_> = self
            .inbox
            .assets
            .iter()
            .filter(|asset| self.inbox.selected.contains(&asset.path))
            .cloned()
            .collect();
        if assets.is_empty() {
            return;
        }
        if let Some(window) = &self.inbox.window {
            let app = window.global::<App>();
            app.set_confirm_title("移动素材".into());
            app.set_confirm_body(
                format!(
                    "将 {} 个素材移动到\n{}",
                    assets.len(),
                    display_path(&destination)
                )
                .into(),
            );
            app.set_confirm_label("移动".into());
            app.set_confirm_open(true);
        }
        self.inbox.pending_move = Some((assets, destination));
    }

    fn cancel_inbox_move(&mut self) {
        self.inbox.pending_move = None;
        if let Some(window) = &self.inbox.window {
            window.global::<App>().set_confirm_open(false);
        }
    }

    fn confirm_inbox_move(&mut self) {
        let pending = self.inbox.pending_move.take();
        self.cancel_inbox_move();
        let Some((assets, destination)) = pending else {
            return;
        };
        let in_flight = assets
            .iter()
            .map(|asset| (asset.path.clone(), asset.version))
            .collect();
        if self.queue_intake_move(assets, destination) {
            self.inbox.in_flight = in_flight;
            self.inbox_status(String::new(), false);
            if let Some(window) = &self.inbox.window {
                window.set_busy(true);
            }
        } else {
            self.inbox_status("无法安排移动，请重试。".into(), true);
        }
    }

    pub(super) fn inbox_move_finished(&mut self, result: &FileOperationResult) {
        if let Some(window) = &self.inbox.window {
            window.set_busy(false);
        }
        for (old, _) in &result.moves {
            if let Some(version) = self.inbox.in_flight.remove(old) {
                self.inbox.removed.insert(old.clone(), version);
            }
        }
        self.inbox.in_flight.clear();
        if !result.moves.is_empty() {
            let mut current = std::mem::take(&mut self.inbox.assets);
            current.retain(|asset| self.inbox.removed.get(&asset.path) != Some(&asset.version));
            self.replace_inbox_assets(current);
        }
        let (message, error) = match &result.error {
            Some(error) if result.moves.is_empty() => (error.clone(), true),
            Some(error) => (format!("已移动 {} 个。{error}", result.moves.len()), true),
            None => (format!("已移动 {} 个素材", result.moves.len()), false),
        };
        self.inbox_status(message, error);
    }
}

fn watch_row(config: &WatchDirectory, status: WatchStatus) -> WatchDirectoryRow {
    WatchDirectoryRow {
        path: display_path(&config.path).into(),
        recursive: config.recursive,
        status: match status {
            WatchStatus::Scanning => "正在检查",
            WatchStatus::Watching => "监控中",
            WatchStatus::Unavailable => "目录不可访问",
            WatchStatus::Incomplete => "部分文件无法读取",
            WatchStatus::Polling => "定期检查",
        }
        .into(),
    }
}

fn inbox_thumbnail(core: &AppCore, asset: &Asset) -> Option<Arc<gimage_core::RgbaImage>> {
    let px = core.settings.read().thumbnail_px;
    let ns = asset
        .version
        .1
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |time| time.as_nanos().min(i64::MAX as u128) as i64);
    let key = gimage_cache::ThumbKey::for_path(&asset.path, asset.version.0, ns, px);
    if let Some(image) = core.cache.get(&key) {
        return Some(image);
    }
    let epoch = core.cache.epoch();
    let video = ImageFormat::from_media_path(&asset.path).is_some_and(|format| format.is_video());
    let image = Arc::new(if video {
        crate::video::thumbnail(&asset.path, px)?
    } else {
        core.engine.thumbnail(&asset.path, px).ok()?
    });
    if intake_watch::asset_version(&asset.path) != Some(asset.version) {
        return None;
    }
    core.cache.put_memory(&key, Arc::clone(&image), epoch);
    Some(image)
}

fn valid_target(settings: &Settings, destination: &Path) -> Result<PathBuf, String> {
    let destination = destination
        .canonicalize()
        .ok()
        .filter(|path| path.is_dir())
        .ok_or("目标目录不可访问。")?;
    if !settings
        .library_roots
        .iter()
        .any(|root| destination.starts_with(root))
    {
        return Err("请在资源库内选择一个目标目录。".into());
    }
    if settings
        .watch_directories
        .iter()
        .any(|config| intake_watch::target_overlaps(config, &destination))
    {
        return Err("目标仍在监控范围内，请选择其他资源库目录。".into());
    }
    Ok(destination)
}

pub(super) fn move_assets(
    settings: &Settings,
    assets: Vec<Asset>,
    destination: PathBuf,
) -> FileOperationResult {
    let destination = match valid_target(settings, &destination) {
        Ok(destination) => destination,
        Err(error) => {
            return FileOperationResult {
                error: Some(error),
                ..Default::default()
            };
        }
    };
    let requested = assets.len();
    let mut paths = Vec::with_capacity(requested);
    let mut stale = 0;
    for asset in assets {
        if !settings
            .watch_directories
            .iter()
            .any(|config| intake_watch::in_scope(config, &asset.path))
            || asset.path.canonicalize().ok().as_ref() != Some(&asset.path)
            || intake_watch::ready_version(&asset.path) != Some(asset.version)
        {
            stale += 1;
        } else {
            paths.push(asset.path);
        }
    }
    let mut result = if paths.is_empty() {
        FileOperationResult::default()
    } else {
        crate::transfer::file_operation(paths, Some(destination), true)
    };
    let moved = result.moves.len();
    result.count = moved;
    if moved < requested {
        let incomplete = requested - moved;
        result.error = Some(match result.error.take() {
            Some(error) if stale > 0 => {
                format!("{incomplete} 个未移动，其中 {stale} 个来源已变更或不可访问。{error}")
            }
            Some(error) => format!("{incomplete} 个未移动。{error}"),
            None if stale > 0 => {
                format!("{incomplete} 个未移动，其中 {stale} 个来源已变更或不可访问。")
            }
            None => format!("{incomplete} 个未移动，请检查源文件访问权限后重试。"),
        });
    }
    result
}

pub(super) fn wire(window: &MainWindow, queue: &ActionQueue) {
    let app = window.global::<App>();
    let q = Rc::clone(queue);
    app.on_open_inbox(move || {
        let actions = Rc::clone(&q);
        push(&q, move |state| state.show_inbox(actions));
    });
    let q = Rc::clone(queue);
    app.on_add_watch_directory(move || push(&q, UiState::add_watch_directory));
    let q = Rc::clone(queue);
    app.on_remove_watch_directory(move |path| {
        push(&q, move |state| state.edit_watch_directory(&path, None))
    });
    let q = Rc::clone(queue);
    app.on_set_watch_recursive(move |path, enabled| {
        push(&q, move |state| {
            state.edit_watch_directory(&path, Some(enabled))
        })
    });
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;

    #[test]
    fn intake_move_keeps_the_existing_asset_and_reports_changed_sources() {
        let temp = tempfile::tempdir().unwrap();
        let base = temp.path().canonicalize().unwrap();
        let input = base.join("source");
        let library = base.join("library");
        for path in [&input, &library] {
            std::fs::create_dir(path).unwrap();
        }
        let collision = input.join("asset.png");
        let stale = input.join("changed.mp4");
        std::fs::write(&collision, b"incoming").unwrap();
        std::fs::write(library.join("asset.png"), b"existing").unwrap();
        std::fs::write(&stale, b"original").unwrap();
        let assets: Vec<_> = [&collision, &stale]
            .into_iter()
            .map(|path| Asset {
                version: intake_watch::asset_version(path).unwrap(),
                path: path.clone(),
                source: input.clone(),
            })
            .collect();
        std::fs::write(&stale, b"changed while confirming").unwrap();
        let settings = Settings {
            library_roots: vec![library.clone(), base.clone()],
            watch_directories: vec![WatchDirectory {
                path: input.clone(),
                recursive: true,
            }],
            ..Settings::default()
        };
        assert!(valid_target(&settings, &input).is_err());
        let result = move_assets(&settings, assets, library.clone());
        assert_eq!(result.count, 1, "{result:?}");
        assert!(result.error.unwrap().contains("来源已变更"));
        assert!(stale.is_file());
        assert_eq!(
            std::fs::read(library.join("asset.png")).unwrap(),
            b"existing"
        );
        assert_eq!(std::fs::read(&result.moves[0].1).unwrap(), b"incoming");
        assert!(!collision.exists());
    }
}
