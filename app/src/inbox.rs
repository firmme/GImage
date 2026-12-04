use super::*;
use crate::WatchDirectoryRow;
use crate::core::FolderSession;
use crate::intake_watch::{self, Asset, Configure, WatchSnapshot, WatchStatus};
use crate::transfer::FileOperationResult;
use gimage_catalog::{Catalog, ScannedFile};
use gimage_core::WatchDirectory;
use std::path::Path;

#[derive(Default)]
pub(super) struct InboxState {
    watch: Option<crossbeam_channel::Sender<Configure>>,
    revision: u64,
    assets: Vec<Asset>,
    removed: HashMap<PathBuf, FileVersion>,
    in_flight: HashMap<PathBuf, FileVersion>,
    contents_revision: u64,
    displayed_revision: u64,
    loading: Option<u64>,
}

impl InboxState {
    pub(super) fn is_moving(&self) -> bool {
        !self.in_flight.is_empty()
    }
}

impl UiState {
    pub(super) fn configure_inbox(&mut self) {
        let directories = self.core.settings_snapshot().watch_directories;
        self.publish_inbox_folders();
        if self.inbox.watch.is_none() && directories.is_empty() {
            return;
        }
        self.inbox.contents_revision = self.inbox.contents_revision.wrapping_add(1);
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
        self.toast(message, true);
    }

    fn publish_watch_directories(&self, rows: Vec<WatchDirectoryRow>) {
        let app = self.ui.global::<App>();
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
                self.toast("无法访问所选目录。".into(), true);
                return;
            }
        };
        let mut settings = self.core.settings_snapshot();
        if settings
            .watch_directories
            .iter()
            .any(|config| config.path == path)
        {
            self.toast("此目录已在监控列表中。".into(), false);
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
            self.toast(format!("无法保存监控目录：{error}"), true);
            return;
        }
        self.core.update_settings(settings);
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
        self.replace_inbox_assets(assets);
    }

    fn replace_inbox_assets(&mut self, assets: Vec<Asset>) {
        if self.inbox.assets != assets {
            self.inbox.assets = assets;
            self.inbox.contents_revision = self.inbox.contents_revision.wrapping_add(1);
        }
        self.publish_inbox_folders();
    }

    fn publish_inbox_folders(&self) {
        let rows: Vec<_> = self
            .core
            .settings
            .read()
            .watch_directories
            .iter()
            .map(|config| {
                let count = self
                    .inbox
                    .assets
                    .iter()
                    .filter(|asset| intake_watch::in_scope(config, &asset.path))
                    .count();
                FolderRow {
                    id: 0,
                    name: file_name_of(&config.path).into(),
                    path: display_path(&config.path).into(),
                    count: count.min(i32::MAX as usize) as i32,
                }
            })
            .collect();
        let app = self.ui.global::<App>();
        if !app.get_inbox_folders().iter().eq(rows.iter().cloned()) {
            app.set_inbox_folders(ModelRc::new(VecModel::from(rows)));
        }
    }

    pub(super) fn refresh_inbox_browser(&mut self) {
        if self.page != 0
            || self.inbox.loading.is_some()
            || self.inbox.is_moving()
            || self.inbox.contents_revision == self.inbox.displayed_revision
        {
            return;
        }
        if let Some(path) = self.current_inbox_path() {
            self.open_inbox_folder(path, None, true);
        }
    }

    pub(super) fn browsing_inbox(&self) -> bool {
        !self.ui.global::<App>().get_inbox_path().is_empty()
    }

    pub(super) fn current_inbox_path(&self) -> Option<PathBuf> {
        let display = self.ui.global::<App>().get_inbox_path();
        self.core
            .settings
            .read()
            .watch_directories
            .iter()
            .find(|config| display_path(&config.path) == display.as_str())
            .map(|config| config.path.clone())
    }

    pub(super) fn filter_inbox_hidden(&self, root: &Path, filter: &mut ImageFilter) {
        filter.excluded_paths = if self.ui.global::<App>().get_show_hidden_assets() {
            Vec::new()
        } else {
            self.core
                .settings
                .read()
                .hidden_assets
                .iter()
                .filter(|path| path.starts_with(root))
                .cloned()
                .collect()
        };
    }

    pub(super) fn open_inbox_folder(
        &mut self,
        path: PathBuf,
        position: Option<usize>,
        refresh: bool,
    ) {
        if self.saving.is_some()
            || self.pending_confirm.is_some()
            || self.confirm_editor_leave(EditorDestination::Inbox(path.clone()))
        {
            return;
        }
        if !refresh && position.is_none() && self.current_inbox_path().as_ref() == Some(&path) {
            self.close_browser_preview();
            self.set_page(0);
            return;
        }
        let Some(config) = self
            .core
            .settings
            .read()
            .watch_directories
            .iter()
            .find(|config| config.path == path)
            .cloned()
        else {
            self.toast("此待收录目录已从监控列表移除。".into(), true);
            return;
        };
        let assets: Vec<_> = self
            .inbox
            .assets
            .iter()
            .filter(|asset| intake_watch::in_scope(&config, &asset.path))
            .cloned()
            .collect();
        self.drop_request = self.drop_request.wrapping_add(1);
        let request = self.drop_request;
        let revision = self.inbox.contents_revision;
        let generation = self.generation;
        let page = self.page;
        let core = Arc::clone(&self.core);
        let sort = self.browser.sort.clone();
        let mut filter = if refresh {
            self.browser.filter.clone()
        } else {
            ImageFilter::default()
        };
        self.filter_inbox_hidden(&path, &mut filter);
        let started = std::thread::Builder::new()
            .name("gimage-inbox-browser".into())
            .spawn(move || {
                let result = build_inbox_session(&core, path, assets, sort, filter);
                core.emit(AppEvent::InboxBrowserReady(InboxBrowserReady {
                    request,
                    revision,
                    generation,
                    page,
                    position,
                    refresh,
                    result,
                }));
            });
        match started {
            Ok(_) => self.inbox.loading = Some(request),
            Err(error) => {
                self.inbox.displayed_revision = revision;
                self.toast(format!("无法读取待收录目录：{error}"), true);
            }
        }
    }

    pub(super) fn inbox_browser_ready(&mut self, ready: InboxBrowserReady) {
        let InboxBrowserReady {
            request,
            revision,
            generation,
            page,
            position,
            refresh,
            result,
        } = ready;
        if self.inbox.loading == Some(request) {
            self.inbox.loading = None;
        }
        if request != self.drop_request
            || generation != self.generation
            || page != self.page
            || self.saving.is_some()
            || self.pending_confirm.is_some()
        {
            return;
        }
        self.inbox.displayed_revision = revision;
        let (session, items) = match result {
            Ok(result) => result,
            Err(error) => {
                self.toast(error, true);
                return;
            }
        };
        if !self
            .core
            .settings
            .read()
            .watch_directories
            .iter()
            .any(|config| config.path == session.path)
        {
            return;
        }
        let selected = refresh
            .then(|| self.browser.selected)
            .flatten()
            .and_then(|id| actions::image_meta_for(&self.core, id))
            .map(|meta| meta.path);
        let marked = if refresh && !self.browser.marked.is_empty() {
            self.selection_paths(None)
        } else {
            Vec::new()
        };
        let catalog = self.core.catalog_for(&session);
        let find = |path: &Path| {
            catalog
                .image_at_path(path)
                .ok()
                .flatten()
                .map(|meta| meta.id)
        };
        let selected = selected.as_deref().and_then(find);
        let marked = marked.iter().filter_map(|path| find(path)).collect();
        drop(catalog);
        if !refresh {
            self.record_inbox_folder(&session.path, position);
        }
        self.show_temporary_browser(session, items, true);
        self.set_marked(marked);
        if let Some(id) = selected {
            self.select(id);
        }
        if position.is_some() {
            self.show_current_history_preview();
        }
    }

    pub(super) fn move_inbox_selection(&mut self, paths: Vec<PathBuf>, destination: PathBuf) {
        if self.inbox.is_moving() {
            return;
        }
        let selected: HashSet<_> = paths.iter().collect();
        let assets: Vec<_> = self
            .inbox
            .assets
            .iter()
            .filter(|asset| selected.contains(&asset.path))
            .cloned()
            .collect();
        if assets.is_empty() {
            self.toast("所选素材已不在待收录列表中。".into(), true);
            return;
        }
        let in_flight = assets
            .iter()
            .map(|asset| (asset.path.clone(), asset.version))
            .collect();
        if self.queue_intake_move(assets, destination) {
            self.inbox.in_flight = in_flight;
        }
    }

    pub(super) fn replay_inbox_paths(&mut self, moves: &[(PathBuf, PathBuf)]) {
        if moves.is_empty() {
            return;
        }
        let mut assets = self.inbox.assets.clone();
        for (old, path) in moves {
            if let Some(index) = assets.iter().position(|asset| asset.path == *old) {
                let moved = assets.remove(index);
                self.inbox.removed.insert(moved.path, moved.version);
            }
            self.inbox.removed.remove(path);
            if let Some(config) = self
                .core
                .settings
                .read()
                .watch_directories
                .iter()
                .filter(|config| intake_watch::in_scope(config, path))
                .max_by_key(|config| config.path.components().count())
                && let Some(version) = intake_watch::ready_version(path)
                && !assets.iter().any(|asset| asset.path == *path)
            {
                assets.push(Asset {
                    path: path.clone(),
                    source: config.path.clone(),
                    version,
                });
            }
        }
        assets.sort_unstable_by(|a, b| {
            b.version
                .1
                .cmp(&a.version.1)
                .then_with(|| a.path.cmp(&b.path))
        });
        self.replace_inbox_assets(assets);
    }

    pub(super) fn inbox_move_finished(&mut self, result: &FileOperationResult) {
        for (old, _) in &result.moves {
            if let Some(version) = self.inbox.in_flight.remove(old) {
                self.inbox.removed.insert(old.clone(), version);
            }
        }
        self.inbox.in_flight.clear();
        if !result.moves.is_empty() {
            let previous = self.inbox.assets.len();
            self.inbox
                .assets
                .retain(|asset| self.inbox.removed.get(&asset.path) != Some(&asset.version));
            if self.inbox.assets.len() != previous {
                self.inbox.contents_revision = self.inbox.contents_revision.wrapping_add(1);
                self.publish_inbox_folders();
            }
        }
        if let Some(error) = &result.error {
            self.toast(error.clone(), true);
        } else {
            self.toast(format!("已移动 {} 个待收录素材", result.moves.len()), false);
        }
    }
}

#[derive(Debug)]
pub(crate) struct InboxBrowserReady {
    request: u64,
    revision: u64,
    generation: u64,
    page: i32,
    position: Option<usize>,
    refresh: bool,
    result: Result<(FolderSession, Vec<ImageMeta>), String>,
}

fn build_inbox_session(
    core: &AppCore,
    path: PathBuf,
    assets: Vec<Asset>,
    sort: SortSpec,
    filter: ImageFilter,
) -> Result<(FolderSession, Vec<ImageMeta>), String> {
    let files: Vec<_> = assets
        .into_iter()
        .filter_map(|asset| {
            Some(ScannedFile {
                format: ImageFormat::from_media_path(&asset.path)?,
                size_bytes: asset.version.0,
                modified_ns: asset
                    .version
                    .1
                    .duration_since(std::time::UNIX_EPOCH)
                    .map_or(0, |time| time.as_nanos().min(i64::MAX as u128) as i64),
                path: asset.path,
            })
        })
        .collect();
    let offset = core
        .reserve_temp_image_ids(files.len())
        .ok_or("临时列表编号已用完，请重新启动应用")?;
    let (catalog, id) =
        Catalog::from_file_list_at(&path, files, offset).map_err(|error| error.to_string())?;
    let first = catalog
        .images_page(id, &sort, &filter, 0, actions::PAGE_SIZE)
        .map_err(|error| error.to_string())?;
    Ok((
        FolderSession {
            id,
            path,
            generation: 0,
            sort,
            filter,
            total: first.total,
            temporary_catalog: Some(Arc::new(parking_lot::Mutex::new(catalog))),
        },
        first.items,
    ))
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
    app.on_browse_inbox(move |path| {
        push(&q, move |state| {
            let config = state
                .core
                .settings
                .read()
                .watch_directories
                .iter()
                .find(|config| display_path(&config.path) == path.as_str())
                .cloned();
            if let Some(config) = config {
                state.open_inbox_folder(config.path, None, false);
            }
        })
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
    fn main_browser_switches_inbox_sources_and_replays_preview_and_move() {
        i_slint_backend_testing::init_no_event_loop();
        let ui = MainWindow::new().unwrap();
        ui.show().unwrap();
        let app = ui.global::<App>();
        let temp = tempfile::tempdir().unwrap();
        let base = temp.path().canonicalize().unwrap();
        let incoming = base.join("incoming");
        let empty = base.join("empty");
        let library = base.join("library");
        for path in [&incoming, &empty, &library] {
            std::fs::create_dir(path).unwrap();
        }
        let asset = incoming.join("photo.png");
        std::fs::write(&asset, b"test image").unwrap();
        let (events, event_rx) = crossbeam_channel::unbounded();
        let (thumbs, _thumb_rx) = crossbeam_channel::unbounded();
        let (renders, _render_rx) = crossbeam_channel::unbounded();
        let (probes, _probe_rx) = crossbeam_channel::unbounded();
        let settings = Settings {
            library_roots: vec![library.clone()],
            ..Default::default()
        };
        let core = Arc::new(AppCore::new(
            Arc::new(gimage_engine::RustImageEngine::new(Default::default())),
            Arc::new(gimage_cache::ThumbnailCache::new(base.join("cache"), 1024 * 1024).unwrap()),
            Catalog::open_in_memory().unwrap(),
            settings,
            events,
            event_rx,
            thumbs,
            renders,
            probes,
            base,
        ));
        let mut state = UiState::new(Arc::clone(&core), &ui);
        let queue: ActionQueue = Rc::new(RefCell::new(Default::default()));
        super::super::wire(&ui, Rc::clone(&queue));
        let mut settings = core.settings_snapshot();
        settings.watch_directories = [&incoming, &empty]
            .into_iter()
            .map(|path| WatchDirectory {
                path: path.clone(),
                recursive: true,
            })
            .collect();
        core.update_settings(settings.clone());
        state.inbox_changed(
            0,
            WatchSnapshot {
                directories: settings
                    .watch_directories
                    .into_iter()
                    .map(|config| (config, WatchStatus::Watching))
                    .collect(),
                assets: vec![Asset {
                    path: asset.clone(),
                    source: incoming.clone(),
                    version: file_version(&asset).unwrap(),
                }],
            },
        );
        let pump_until = |state: &mut UiState, ready: &dyn Fn() -> bool| {
            let deadline = Instant::now() + Duration::from_secs(5);
            loop {
                loop {
                    let action = queue.borrow_mut().pop_front();
                    let Some(action) = action else {
                        break;
                    };
                    action(state);
                }
                state.tick();
                if ready() {
                    break;
                }
                assert!(Instant::now() < deadline, "browser update timed out");
                std::thread::sleep(Duration::from_millis(5));
            }
        };

        app.invoke_browse_inbox(display_path(&incoming).into());
        pump_until(&mut state, &|| {
            app.get_total_images() == 1 && app.get_library_tree().row_count() > 0
        });
        let original_id = app
            .get_grid_rows()
            .row_data(0)
            .unwrap()
            .cells
            .row_data(0)
            .unwrap()
            .id;
        app.invoke_cell_clicked(original_id, 0);
        app.invoke_browser_key("preview".into(), 0);
        pump_until(&mut state, &|| app.get_page() == 1);
        app.invoke_folder_navigation("back".into());
        pump_until(&mut state, &|| app.get_page() == 0);
        assert!(app.get_can_go_forward());
        app.invoke_folder_navigation("forward".into());
        pump_until(&mut state, &|| app.get_page() == 1);
        assert_eq!(app.get_preview_title(), "photo.png");

        app.invoke_browse_inbox(display_path(&empty).into());
        pump_until(&mut state, &|| app.get_inbox_path() == display_path(&empty));
        assert_eq!(app.get_total_images(), 0);
        app.invoke_folder_navigation("back".into());
        pump_until(&mut state, &|| {
            app.get_page() == 1 && app.get_inbox_path() == display_path(&incoming)
        });
        app.invoke_folder_navigation("back".into());
        pump_until(&mut state, &|| app.get_page() == 0);

        state.drop_on_library(vec![asset.clone()], &display_path(&library), true);
        pump_until(&mut state, &|| {
            app.get_total_images() == 0 && !app.get_file_history_busy()
        });
        let destination = library.join("photo.png");
        assert!(destination.exists());
        assert!(app.get_file_undo_label().contains("photo.png"));
        app.invoke_file_history_action("undo".into());
        pump_until(&mut state, &|| {
            app.get_total_images() == 1 && !app.get_file_history_busy()
        });
        assert!(asset.exists());
        assert!(!destination.exists());
        app.invoke_file_history_action("redo".into());
        pump_until(&mut state, &|| {
            app.get_total_images() == 0 && !app.get_file_history_busy()
        });
        assert!(destination.exists());
    }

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
