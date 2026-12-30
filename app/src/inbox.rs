use super::*;
use crate::events::ChildFolderInfo;
use crate::core::FolderSession;
use crate::intake_watch::{self, Asset, Configure, WatchSnapshot, WatchStatus};
use crate::transfer::FileOperationResult;
use crate::{InboxFolderRow, WatchDirectoryRow};
use gimage_catalog::{Catalog, ScannedFile};
use gimage_core::WatchDirectory;
use std::path::Path;

#[derive(Default)]
pub(super) struct InboxState {
    watch: Option<crossbeam_channel::Sender<Configure>>,
    revision: u64,
    assets: Vec<Asset>,
    folders: std::collections::BTreeSet<PathBuf>,
    unavailable_roots: HashSet<PathBuf>,
    pub(super) current_path: Option<PathBuf>,
    removed: HashMap<PathBuf, FileVersion>,
    in_flight: HashMap<PathBuf, FileVersion>,
    contents_revision: u64,
    displayed_revision: u64,
    loading: Option<u64>,
    tree_serial: u64,
    expanded: HashSet<PathBuf>,
    folder_move: Option<InboxFolderMove>,
    checking_move: bool,
    moving_folder: bool,
}

impl InboxState {
    pub(super) fn is_moving(&self) -> bool {
        !self.in_flight.is_empty() || self.moving_folder
    }
}

impl UiState {
    pub(super) fn configure_inbox(&mut self) {
        let settings = self.core.settings_snapshot();
        let directories = settings.watch_directories;
        let include_hidden = settings.include_hidden;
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
                    include_hidden,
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
            .set_title("添加待收录目录")
            .pick_folder()
        else {
            return;
        };
        let core = Arc::clone(&self.core);
        if let Err(error) = std::thread::Builder::new()
            .name("gimage-watch-validate".into())
            .spawn(move || {
                let result = match path.canonicalize() {
                    Ok(path) if path.is_dir() => Ok(path),
                    _ => Err("无法访问所选目录。".into()),
                };
                core.emit(AppEvent::WatchDirectoryValidated(result));
            })
        {
            self.toast(format!("无法验证所选目录：{error}"), true);
        }
    }

    pub(super) fn finish_add_watch_directory(&mut self, result: Result<PathBuf, String>) {
        let path = match result {
            Ok(path) => path,
            Err(message) => {
                self.toast(message, true);
                return;
            }
        };
        let mut settings = self.core.settings_snapshot();
        if settings
            .watch_directories
            .iter()
            .any(|config| config.path == path)
        {
            self.toast("此目录已在待收录列表中。".into(), false);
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
            self.toast(format!("无法保存待收录目录：{error}"), true);
            return;
        }
        self.core.update_settings(settings);
        self.configure_inbox();
    }

    pub(super) fn inbox_changed(&mut self, revision: u64, snapshot: WatchSnapshot) {
        if revision != self.inbox.revision {
            return;
        }
        let unavailable: HashSet<PathBuf> = snapshot
            .directories
            .iter()
            .filter(|(_, status)| *status == WatchStatus::Unavailable)
            .map(|(config, _)| config.path.clone())
            .collect();
        if self.inbox.unavailable_roots != unavailable {
            self.inbox.unavailable_roots = unavailable;
            self.inbox.contents_revision = self.inbox.contents_revision.wrapping_add(1);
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
        if self.inbox.folders != snapshot.folders {
            self.inbox.folders = snapshot.folders;
            self.inbox.contents_revision = self.inbox.contents_revision.wrapping_add(1);
        }
        self.replace_inbox_assets(assets);
    }

    fn replace_inbox_assets(&mut self, assets: Vec<Asset>) {
        if self.inbox.assets != assets {
            self.inbox.assets = assets;
            self.inbox.contents_revision = self.inbox.contents_revision.wrapping_add(1);
        }
        self.publish_inbox_folders();
    }

    fn publish_inbox_folders(&mut self) {
        self.inbox.tree_serial = self.inbox.tree_serial.wrapping_add(1);
        let serial = self.inbox.tree_serial;
        let settings = self.core.settings_snapshot();
        let configs = settings.watch_directories;
        let include_hidden = settings.include_hidden;
        let show_hidden_assets = self.ui.global::<App>().get_show_hidden_assets();
        let hidden_assets = settings.hidden_assets;
        let expanded = self.inbox.expanded.clone();
        let assets = self
            .inbox
            .assets
            .iter()
            .filter(|asset| show_hidden_assets || !hidden_assets.contains(&asset.path))
            .map(|asset| asset.path.clone())
            .collect::<Vec<_>>();
        let core = Arc::clone(&self.core);
        if let Err(error) = std::thread::Builder::new()
            .name("gimage-inbox-tree".into())
            .spawn(move || {
                let mut counts = HashMap::<PathBuf, i32>::new();
                for asset in &assets {
                    for directory in asset.ancestors().skip(1) {
                        let count = counts.entry(directory.to_owned()).or_default();
                        *count = count.saturating_add(1);
                    }
                }
                let mut rows = Vec::new();
                for config in configs {
                    let direct_count = if !config.recursive {
                        Some(
                            assets
                                .iter()
                                .filter(|asset| asset.parent() == Some(config.path.as_path()))
                                .count()
                                .min(i32::MAX as usize) as i32,
                        )
                    } else {
                        None
                    };
                    let mut pending = vec![(config.path, 0)];
                    while let Some((path, depth)) = pending.pop() {
                        let expanded = config.recursive && expanded.contains(&path);
                        let mut children = if expanded {
                            child_directories(&path, include_hidden)
                        } else {
                            Vec::new()
                        };
                        let has_children = if expanded {
                            !children.is_empty()
                        } else {
                            config.recursive && has_child_directories(&path, include_hidden)
                        };
                        rows.push(InboxFolderRow {
                            name: file_name_of(&path).into(),
                            path: display_path(&path).into(),
                            count: direct_count
                                .unwrap_or_else(|| counts.get(&path).copied().unwrap_or_default()),
                            depth,
                            expanded: expanded && has_children,
                            has_children,
                            available: path.is_dir(),
                        });
                        sort_directories(&mut children, gimage_core::FolderSort::NameAscending);
                        pending.extend(children.into_iter().rev().map(|child| (child, depth + 1)));
                    }
                }
                core.emit(AppEvent::InboxTreeReady { serial, rows });
            })
        {
            tracing::warn!(%error, "could not build inbox folder tree");
        }
    }

    pub(super) fn finish_inbox_tree(&self, serial: u64, rows: Vec<InboxFolderRow>) {
        if serial == self.inbox.tree_serial {
            let app = self.ui.global::<App>();
            if !app.get_inbox_folders().iter().eq(rows.iter().cloned()) {
                app.set_inbox_folders(ModelRc::new(VecModel::from(rows)));
            }
        }
    }

    pub(super) fn inbox_config_for(&self, path: &Path) -> Option<WatchDirectory> {
        self.core
            .settings
            .read()
            .watch_directories
            .iter()
            .filter(|config| {
                config.path == path || (config.recursive && path.starts_with(&config.path))
            })
            .max_by_key(|config| config.path.components().count())
            .cloned()
    }

    pub(super) fn inbox_display_path(&self, display: &str) -> Option<PathBuf> {
        let path = PathBuf::from(display).canonicalize().ok()?;
        (path.is_dir() && self.inbox_config_for(&path).is_some()).then_some(path)
    }

    fn toggle_inbox_folder(&mut self, display: &str) {
        if let Some(path) = self.inbox_display_path(display) {
            if !self.inbox.expanded.remove(&path) {
                self.inbox.expanded.insert(path);
            }
            self.publish_inbox_folders();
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
        let Some(path) = self.current_inbox_path() else {
            self.inbox.displayed_revision = self.inbox.contents_revision;
            return;
        };
        let Some(config) = self.inbox_config_for(&path) else {
            self.inbox.displayed_revision = self.inbox.contents_revision;
            return;
        };
        if self.inbox.unavailable_roots.contains(&config.path) {
            self.inbox.displayed_revision = self.inbox.contents_revision;
            return;
        }
        self.open_inbox_folder(path, None, true);
    }

    pub(super) fn browsing_inbox(&self) -> bool {
        self.inbox.current_path.is_some() || !self.ui.global::<App>().get_inbox_path().is_empty()
    }

    pub(super) fn current_inbox_path(&self) -> Option<PathBuf> {
        if let Some(path) = &self.inbox.current_path {
            return self.inbox_config_for(path).map(|_| path.clone());
        }
        let display = self.ui.global::<App>().get_inbox_path();
        (!display.is_empty())
            .then(|| self.inbox_display_path(display.as_str()))
            .flatten()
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
        let Some(config) = self.inbox_config_for(&path) else {
            self.toast("此待收录目录已从监控列表移除。".into(), true);
            return;
        };
        let assets: Vec<_> = self
            .inbox
            .assets
            .iter()
            .filter(|asset| {
                asset.path.starts_with(&path) && intake_watch::in_scope(&config, &asset.path)
            })
            .cloned()
            .collect();
        self.drop_request = self.drop_request.wrapping_add(1);
        let request = self.drop_request;
        let revision = self.inbox.contents_revision;
        let include_hidden = self.core.settings.read().include_hidden;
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
                let result = build_inbox_session(
                    &core,
                    path,
                    assets,
                    sort,
                    filter,
                    config.recursive,
                    include_hidden,
                );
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
        let (session, items, children, show_descendants) = match result {
            Ok(result) => result,
            Err(error) => {
                self.toast(error, true);
                return;
            }
        };
        let Some(config) = self.inbox_config_for(&session.path) else {
            return;
        };
        let selected = refresh
            .then_some(self.browser.selected)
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
            self.record_inbox_folder(&session.path, &config.path, position);
            self.inbox.expanded.extend(
                session
                    .path
                    .ancestors()
                    .skip(1)
                    .take_while(|path| path.starts_with(&config.path))
                    .map(PathBuf::from),
            );
            self.publish_inbox_folders();
        }
        let scope = session.filter.directory_prefix.clone();
        let sort = session.sort.clone();
        self.show_temporary_browser(session, items, true);
        self.handle_event(AppEvent::DirectoryContents {
            generation: self.generation,
            children,
            descendants: show_descendants,
            split_subassets: false,
            sort,
        });
        if let Some(scope) = scope {
            let app = self.ui.global::<App>();
            let display = display_path(&scope);
            if app
                .get_child_folders()
                .iter()
                .any(|folder| folder.path == display)
            {
                app.set_selected_child_folder(display.as_str().into());
                app.set_child_folder_scope(display.into());
            }
        }
        self.rebuild_rows();
        self.set_marked(marked);
        if let Some(id) = selected {
            self.select(id);
        }
        if position.is_some() {
            self.show_current_history_preview();
        }
    }

    pub(super) fn plan_inbox_folder_move(&mut self, source: PathBuf, destination: PathBuf) {
        if self.inbox.checking_move || self.inbox.folder_move.is_some() || self.inbox.is_moving() {
            return;
        }
        let settings = self.core.settings_snapshot();
        let core = Arc::clone(&self.core);
        self.inbox.checking_move = true;
        if let Err(error) = std::thread::Builder::new()
            .name("gimage-inbox-move-plan".into())
            .spawn(move || {
                let result = std::panic::catch_unwind(|| {
                    let destination = valid_folder_target(&settings, &source, &destination)?;
                    let files = inspect_folder(&source)?;
                    Ok(InboxFolderMove {
                        source,
                        destination,
                        other: files.other,
                    })
                })
                .unwrap_or_else(|_| Err("检查待收录目录时发生内部错误。".into()));
                core.emit(AppEvent::InboxFolderMoveReady(result));
            })
        {
            self.inbox.checking_move = false;
            self.toast(format!("无法检查待收录目录：{error}"), true);
        }
    }

    pub(super) fn inbox_folder_move_ready(&mut self, result: Result<InboxFolderMove, String>) {
        self.inbox.checking_move = false;
        let plan = match result {
            Ok(plan) => plan,
            Err(error) => {
                self.toast(error, true);
                return;
            }
        };
        if self.pending_confirm.is_some() || self.saving.is_some() || self.page > 1 {
            return;
        }
        let has_other = !plan.other.is_empty();
        if has_other {
            let app = self.ui.global::<App>();
            app.set_inbox_move_title(
                format!(
                    "收录 {} · {} 个其他文件",
                    file_name_of(&plan.source),
                    plan.other.len()
                )
                .into(),
            );
            app.set_inbox_move_tree(ModelRc::new(VecModel::from(other_file_tree(&plan.other))));
            app.set_inbox_move_open(true);
        }
        self.inbox.folder_move = Some(plan);
        if !has_other {
            self.finish_inbox_folder_move(2);
        }
    }

    fn finish_inbox_folder_move(&mut self, choice: i32) {
        let app = self.ui.global::<App>();
        app.set_inbox_move_open(false);
        app.set_inbox_move_tree(ModelRc::default());
        if let Some(plan) = self.inbox.folder_move.take()
            && matches!(choice, 1 | 2)
            && self.queue_intake_folder(plan, choice == 2)
        {
            self.inbox.moving_folder = true;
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

    pub(super) fn replay_inbox_paths(
        &mut self,
        moves: &[(PathBuf, PathBuf)],
        replayed_assets: Vec<Asset>,
    ) {
        if moves.is_empty() {
            return;
        }
        let mut assets = self.inbox.assets.clone();
        for (old, path) in moves {
            assets.retain(|asset| {
                if asset.path.starts_with(old) {
                    self.inbox.removed.insert(asset.path.clone(), asset.version);
                    false
                } else {
                    true
                }
            });
            self.inbox
                .removed
                .retain(|removed, _| !removed.starts_with(path));
        }
        for restored in replayed_assets {
            if !assets.iter().any(|asset| asset.path == restored.path) {
                assets.push(restored);
            }
        }
        assets.sort_unstable_by(|a, b| {
            b.version
                .1
                .cmp(&a.version.1)
                .then_with(|| a.path.cmp(&b.path))
        });
        self.replace_inbox_assets(assets);
        self.sync_inbox_location(moves);
    }

    pub(super) fn inbox_move_finished(&mut self, result: &FileOperationResult) {
        self.inbox.moving_folder = false;
        for (old, _) in &result.moves {
            if let Some(version) = self.inbox.in_flight.remove(old) {
                self.inbox.removed.insert(old.clone(), version);
            }
        }
        self.inbox.in_flight.clear();
        for asset in &self.inbox.assets {
            if result
                .moves
                .iter()
                .any(|(old, _)| asset.path.starts_with(old))
            {
                self.inbox.removed.insert(asset.path.clone(), asset.version);
            }
        }
        if !result.moves.is_empty() {
            let previous = self.inbox.assets.len();
            self.inbox
                .assets
                .retain(|asset| self.inbox.removed.get(&asset.path) != Some(&asset.version));
            if self.inbox.assets.len() != previous {
                self.inbox.contents_revision = self.inbox.contents_revision.wrapping_add(1);
            }
        }
        self.publish_inbox_folders();
        self.sync_inbox_location(&result.moves);
        if let Some(error) = &result.error {
            self.toast(error.clone(), true);
        } else {
            self.toast(format!("已移动 {} 个待收录素材", result.moves.len()), false);
        }
    }
    fn sync_inbox_location(&mut self, moves: &[(PathBuf, PathBuf)]) {
        let Some(source) = self
            .core
            .current_session()
            .filter(|session| self.browsing_inbox() && !session.path.is_dir())
            .map(|session| session.path)
        else {
            return;
        };
        if let Some(parent) = source
            .ancestors()
            .skip(1)
            .find(|parent| parent.is_dir() && self.inbox_config_for(parent).is_some())
        {
            self.open_inbox_folder(parent.to_owned(), None, false);
        } else if let Some((_, target)) = moves.iter().find(|(old, _)| source.starts_with(old)) {
            self.open_folder(target.clone());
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
    result: Result<InboxBrowseResults, String>,
}

type InboxBrowseResults = (FolderSession, Vec<ImageMeta>, Vec<ChildFolderInfo>, bool);

fn build_inbox_session(
    core: &AppCore,
    path: PathBuf,
    assets: Vec<Asset>,
    sort: SortSpec,
    mut filter: ImageFilter,
    recursive: bool,
    include_hidden: bool,
) -> Result<InboxBrowseResults, String> {
    let files: Vec<_> = assets
        .into_iter()
        .filter_map(|asset| {
            Some(ScannedFile {
                format: ImageFormat::from_media_path(&asset.path)?,
                size_bytes: asset.version.0,
                modified_ns: gimage_catalog::scan::system_time_ns(Some(asset.version.1)),
                path: asset.path,
            })
        })
        .collect();
    let folders = if recursive {
        child_directories(&path, include_hidden)
    } else {
        Vec::new()
    };
    let mut children: std::collections::BTreeMap<_, _> = folders
        .iter()
        .map(|child| (child.clone(), (0i32, 0u64, Vec::new())))
        .collect();
    let has_direct_media = files.iter().any(|file| {
        file.path.parent() == Some(path.as_path()) && !filter.excluded_paths.contains(&file.path)
    });
    let show_descendants = actions::show_folder_descendants(!children.is_empty(), has_direct_media);
    filter.max_directory_depth = (!show_descendants).then_some(0);
    filter.directory_prefix = filter.directory_prefix
        .filter(|prefix| show_descendants && children.contains_key(prefix));
    for file in &files {
        // Hidden assets count toward neither the badge nor the covers, as in the library browser.
        if filter.excluded_paths.contains(&file.path) { continue; }
        let Some(child) = file.path.strip_prefix(&path).ok().and_then(|relative| {
            (relative.components().count() > 1)
                .then(|| path.join(relative.components().next().unwrap()))
        }) else {
            continue;
        };
        if let Some((count, bytes, covers)) = children.get_mut(&child) {
            *count = count.saturating_add(1);
            *bytes = bytes.saturating_add(file.size_bytes);
            if covers.len() < 4 {
                covers.push(file.clone());
            }
        }
    }
    let mut children: Vec<_> = folders
        .into_iter()
        .filter_map(|path| {
            let (media, media_bytes, covers) = children.remove(&path)?;
            Some(ChildFolderInfo {
                path,
                media,
                media_bytes,
                covers,
                color_index: 0,
                pinned: false,
            })
        })
        .collect();
    crate::util::sort_browser_folders(&mut children, &sort, |child| (&child.path, child.media_bytes));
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
        children,
        show_descendants,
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

#[derive(Debug)]
pub(crate) struct InboxFolderMove {
    source: PathBuf,
    pub destination: PathBuf,
    other: Vec<PathBuf>,
}

struct FolderFiles {
    media: Vec<PathBuf>,
    other: Vec<PathBuf>,
}

fn inspect_folder(source: &Path) -> Result<FolderFiles, String> {
    let mut files = FolderFiles {
        media: Vec::new(),
        other: Vec::new(),
    };
    let mut entries = walkdir::WalkDir::new(source)
        .min_depth(1)
        .follow_links(false)
        .sort_by_file_name()
        .into_iter();
    while let Some(entry) = entries.next() {
        let entry = entry.map_err(|error| format!("无法完整读取目录：{error}"))?;
        let path = entry.path();
        let linked = entry.file_type().is_symlink();
        if entry.file_type().is_dir() {
            if !linked {
                continue;
            }
            entries.skip_current_dir();
        }
        let regular = entry.file_type().is_file() && !linked;
        let relative = path
            .strip_prefix(source)
            .map_err(|error| error.to_string())?
            .to_owned();
        if regular && ImageFormat::from_media_path(path).is_some() {
            files.media.push(relative);
        } else {
            files.other.push(relative);
        }
    }
    Ok(files)
}

fn other_file_tree(files: &[PathBuf]) -> Vec<slint::SharedString> {
    let mut rows = Vec::new();
    let mut previous = Vec::<std::ffi::OsString>::new();
    for path in files {
        let parts: Vec<_> = path
            .components()
            .map(|part| part.as_os_str().to_owned())
            .collect();
        let repeated = parts
            .iter()
            .zip(&previous)
            .take_while(|(current, prior)| current == prior)
            .count();
        for (depth, name) in parts.iter().enumerate().skip(repeated) {
            let suffix = if depth + 1 < parts.len() { "/" } else { "" };
            rows.push(format!("{}{}{}", "　".repeat(depth), name.to_string_lossy(), suffix).into());
        }
        previous = parts;
    }
    rows
}

fn valid_folder_target(
    settings: &Settings,
    source: &Path,
    destination: &Path,
) -> Result<PathBuf, String> {
    let destination = valid_target(settings, destination)?;
    if !source.is_dir()
        || source.canonicalize().ok().as_deref() != Some(source)
        || !settings.watch_directories.iter().any(|config| {
            config.path == source || (config.recursive && source.starts_with(&config.path))
        })
        || destination.starts_with(source)
    {
        return Err("待收录目录或目标已变更，请重新选择。".into());
    }
    Ok(destination)
}

pub(super) fn move_folder(
    settings: &Settings,
    plan: InboxFolderMove,
    all: bool,
) -> FileOperationResult {
    let mut result = FileOperationResult::default();
    let run = (|| -> Result<(), String> {
        let InboxFolderMove {
            source,
            destination,
            other,
        } = plan;
        let destination = valid_folder_target(settings, &source, &destination)?;
        let files = inspect_folder(&source)?;
        if all {
            if files.other != other {
                return Err("目录中的其他文件已变更，请重新拖动以确认处理方式。".into());
            }
            result = crate::transfer::file_operation(vec![source], Some(destination), true);
            return Ok(());
        }
        let requested = files.media.len();
        let media: Vec<_> = files
            .media
            .into_iter()
            .filter(|relative| {
                let path = source.join(relative);
                intake_watch::ready_version(&path).is_some()
                    && path.canonicalize().ok().as_ref() == Some(&path)
            })
            .collect();
        if media.is_empty() {
            return Err("这个目录没有可移动的图片或视频。".into());
        }
        let name = source.file_name().ok_or("无法移动驱动器根目录")?;
        let root = (0..=10_000)
            .find_map(|index| {
                let child = if index == 0 {
                    destination.join(name)
                } else {
                    destination.join(format!("{} ({index})", name.to_string_lossy()))
                };
                match std::fs::create_dir(&child) {
                    Ok(()) => Some(Ok(child)),
                    Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => None,
                    Err(error) => Some(Err(error.to_string())),
                }
            })
            .ok_or("目标目录中有过多同名文件夹")??;
        result.created_dirs.push(root.clone());
        let mut created = HashSet::from([root.clone()]);
        let mut skipped = requested - media.len();
        let mut last_error = None;
        for relative in media {
            let from = source.join(&relative);
            let to = root.join(&relative);
            if intake_watch::ready_version(&from).is_none()
                || from.canonicalize().ok().as_ref() != Some(&from)
            {
                skipped += 1;
                continue;
            }
            if let Some(parent) = relative.parent() {
                let mut directory = root.clone();
                for part in parent.components() {
                    directory.push(part);
                    if created.insert(directory.clone()) {
                        std::fs::create_dir(&directory)
                            .map_err(|error| format!("无法创建目标子目录：{error}"))?;
                        result.created_dirs.push(directory.clone());
                    }
                }
            }
            match crate::transfer::move_exact(&from, &to) {
                Ok(()) => result.moves.push((from, to)),
                Err(error) => {
                    skipped += 1;
                    last_error = Some(error);
                }
            }
        }
        if skipped > 0 {
            // Remove empty newly-created directories on partial/total failure so
            // failed moves don't leave empty shells behind.
            result.created_dirs.retain(|dir| std::fs::remove_dir(dir).is_err());
            Err(format!(
                "已移动 {} 个素材，{skipped} 个文件未移动。{}",
                result.moves.len(),
                last_error
                    .map(|error| format!(" {error}"))
                    .unwrap_or_default()
            ))
        } else {
            Ok(())
        }
    })();
    result.count = result.moves.len() + result.created_dirs.len();
    if let Err(error) = run {
        result.error = Some(error);
    }
    result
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
            if let Some(path) = state.inbox_display_path(path.as_str()) {
                state.open_inbox_folder(path, None, false);
            }
        })
    });
    let q = Rc::clone(queue);
    app.on_toggle_inbox_folder(move |path| {
        push(&q, move |state| state.toggle_inbox_folder(path.as_str()))
    });
    let q = Rc::clone(queue);
    app.on_inbox_folder_move_choice(move |choice| {
        push(&q, move |state| state.finish_inbox_folder_move(choice))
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
    fn folder_move_keeps_non_media_and_preserves_subfolders_or_moves_everything() {
        let temp = tempfile::tempdir().unwrap();
        let base = temp.path().canonicalize().unwrap();
        let root = base.join("watch");
        let source = root.join("album");
        let sub = source.join("day");
        let target = base.join("library");
        std::fs::create_dir_all(&sub).unwrap();
        std::fs::create_dir(&target).unwrap();
        std::fs::write(sub.join("photo.png"), b"image").unwrap();
        std::fs::write(sub.join("notes.txt"), b"notes").unwrap();
        std::fs::write(source.join("project.json"), b"{}").unwrap();
        let settings = Settings {
            watch_directories: vec![WatchDirectory { path: root, recursive: true }],
            library_roots: vec![target.clone()],
            ..Settings::default()
        };
        let files = inspect_folder(&source).unwrap();
        assert_eq!(files.media, [PathBuf::from("day").join("photo.png")]);
        let tree = other_file_tree(&files.other);
        assert_eq!(tree, ["day/", "　notes.txt", "project.json"]);

        let result = move_folder(&settings, InboxFolderMove {
            source: source.clone(), destination: target.clone(), other: files.other.clone(),
        }, false);
        assert!(result.error.is_none(), "{result:?}");
        assert_eq!(result.moves.len(), 1);
        assert_eq!(result.created_dirs.len(), 2);
        assert!(target.join("album/day/photo.png").is_file());
        assert!(sub.join("notes.txt").is_file());
        assert!(source.join("project.json").is_file());

        let result = move_folder(&settings, InboxFolderMove {
            source: source.clone(), destination: target, other: files.other,
        }, true);
        assert!(result.error.is_none(), "{result:?}");
        assert!(!source.exists());
        let moved = &result.moves[0].1;
        assert!(moved.join("day/notes.txt").is_file());
        assert!(moved.join("project.json").is_file());
    }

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
        let child = incoming.join("child");
        std::fs::create_dir(&child).unwrap();
        let asset = child.join("photo.png");
        let direct = incoming.join("direct.png");
        std::fs::write(&asset, b"test image").unwrap();
        std::fs::write(&direct, b"direct image").unwrap();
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
                folders: Default::default(),
                directories: settings
                    .watch_directories
                    .into_iter()
                    .map(|config| (config, WatchStatus::Watching))
                    .collect(),
                assets: [&asset, &direct].into_iter().map(|path| Asset {
                    path: path.clone(),
                    source: incoming.clone(),
                    version: file_version(path).unwrap(),
                }).collect(),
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
                && app.get_child_folders().row_count() == 1
        });
        assert!(!app.get_show_descendants());
        assert_eq!(app.get_file_grid_prefix(), 1);
        assert_eq!(app.get_grid_rows().row_data(0).unwrap().cells.row_data(0).unwrap().name, "direct.png");
        app.invoke_toggle_inbox_folder(display_path(&incoming).into());
        pump_until(&mut state, &|| app.get_inbox_folders().iter().any(|folder| folder.depth == 1 && folder.name == "child"));
        app.invoke_browse_inbox(display_path(&child).into());
        pump_until(&mut state, &|| app.get_inbox_path() == display_path(&child));
        assert!(app.get_can_go_up());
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
            app.get_page() == 1 && app.get_inbox_path() == display_path(&child)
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

#[cfg(test)]
mod child_folder_tests {
    use super::*;

    #[test]
    fn hidden_inbox_assets_are_left_out_of_child_folder_counts() {
        let temp = tempfile::tempdir().unwrap();
        let data = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let day = root.join("day");
        std::fs::create_dir(&day).unwrap();
        let (event_tx, event_rx) = crossbeam_channel::unbounded();
        let (thumb_tx, _thumb_rx) = crossbeam_channel::unbounded();
        let (render_tx, _render_rx) = crossbeam_channel::unbounded();
        let (probe_tx, _probe_rx) = crossbeam_channel::unbounded();
        let core = AppCore::new(
            Arc::new(gimage_engine::RustImageEngine::new(Default::default())),
            Arc::new(gimage_cache::ThumbnailCache::new(data.path().join("cache"), 1024 * 1024).unwrap()),
            Catalog::open_in_memory().unwrap(), Settings::default(),
            event_tx, event_rx, thumb_tx, render_tx, probe_tx, data.path().to_owned(),
        );
        let asset = |name: &str| Asset {
            path: day.join(name),
            source: root.clone(),
            version: (1, std::time::UNIX_EPOCH),
        };
        let filter = ImageFilter { excluded_paths: vec![day.join("hidden.png")], ..Default::default() };
        let (_, _, children, _) = build_inbox_session(
            &core, root.clone(), vec![asset("shown.png"), asset("hidden.png")],
            SortSpec::default(), filter, true, false,
        ).unwrap();
        assert_eq!(children.len(), 1);
        assert_eq!(children[0].media, 1);
        assert_eq!(children[0].covers.len(), 1);
        assert!(children[0].covers[0].path.ends_with("shown.png"));
    }
}
