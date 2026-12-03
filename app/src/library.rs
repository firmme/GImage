use super::*;
use crate::LibraryRow;
use crate::folder_watch::FolderChanges;
use std::path::Path;

#[derive(Default)]
pub(super) struct LibraryState {
    history: Vec<FolderVisit>,
    position: usize,
    expanded: HashSet<PathBuf>,
    tree: Vec<PathBuf>,
    tree_rows: Vec<LibraryRow>,
    tree_serial: u64,
    group_serial: u64,
    tree_jobs: Option<crossbeam_channel::Sender<TreeRequest>>,
    tree_changes: FolderChanges,
    pub(super) drag: Vec<PathBuf>,
    name_operation: Option<NameOperation>,
    file_operations: Option<crossbeam_channel::Sender<FileJob>>,
}

struct FolderVisit {
    path: PathBuf,
    root: PathBuf,
}

impl LibraryState {
    fn visit(&mut self, path: &Path, new_root: bool) {
        let previous = self.history.get(self.position);
        let root = previous.filter(|visit| !new_root && path.starts_with(&visit.root))
            .map_or(path, |visit| visit.root.as_path()).to_owned();
        if previous.is_none_or(|visit| visit.path != path || visit.root != root) {
            self.history.truncate(self.position + 1);
            self.history.push(FolderVisit { path: path.to_owned(), root });
            self.position = self.history.len() - 1;
        }
    }

    fn parent_within_root<'a>(&self, path: &'a Path) -> Option<&'a Path> {
        let root = &self.history.get(self.position)?.root;
        path.parent().filter(|parent| parent.starts_with(root))
    }
}

enum NameOperation {
    File(PathBuf),
    Directory(PathBuf),
    Child(PathBuf),
}

struct FileJob {
    generation: u64,
    operation: FileOperation,
    temporary_catalog: Option<Arc<parking_lot::Mutex<gimage_catalog::Catalog>>>,
}

enum FileOperation {
    Transfer { paths: Vec<PathBuf>, destination: Option<PathBuf>, moving: bool },
    Rename { path: PathBuf, name: String },
    Intake { assets: Vec<crate::intake_watch::Asset>, destination: PathBuf },
}

struct TreeRequest {
    serial: u64,
    expanded: HashSet<PathBuf>,
    settings: Settings,
    changes: FolderChanges,
}

#[derive(Default)]
struct DirectoryNode {
    children: Option<Vec<PathBuf>>,
    has_children: Option<bool>,
}

type TreeCache = HashMap<PathBuf, DirectoryNode>;

fn row(
    path: &Path,
    depth: i32,
    expanded: bool,
    has_children: bool,
    settings: &Settings,
) -> LibraryRow {
    LibraryRow {
        name: actions::folder_display_name(path).into(),
        path: display_path(path).into(),
        depth,
        expanded,
        has_children,
        color_index: i32::from(settings.folder_colors.get(path).copied().unwrap_or(0)),
        pinned: settings.pinned_folders.contains(path),
        available: path.is_dir(),
        shortcut: false,
    }
}

fn push_tree(
    path: &Path,
    depth: i32,
    expanded: &HashSet<PathBuf>,
    settings: &Settings,
    paths: &mut Vec<PathBuf>,
    rows: &mut Vec<LibraryRow>,
    cache: &mut TreeCache,
) {
    let open = expanded.contains(path);
    let node = cache.entry(path.to_owned()).or_default();
    let mut children = if open {
        node.children.get_or_insert_with(|| crate::util::child_directories(path, settings.include_hidden)).clone()
    } else {
        Vec::new()
    };
    let has_children = if open {
        node.has_children = Some(!children.is_empty());
        !children.is_empty()
    } else {
        *node.has_children.get_or_insert_with(|| crate::util::has_child_directories(path, settings.include_hidden))
    };
    paths.push(path.to_owned());
    rows.push(row(
        path,
        depth,
        open && has_children,
        has_children,
        settings,
    ));
    crate::util::sort_directories(&mut children, settings.folder_sorts.get(path).copied().unwrap_or_default());
    for child in children {
        push_tree(&child, depth + 1, expanded, settings, paths, rows, cache);
    }
}

fn valid_leaf_name(name: &str) -> Result<&str, String> {
    let name = name.trim();
    if name.is_empty()
        || name.ends_with('.')
        || name.chars().any(|ch| {
            ch.is_control() || matches!(ch, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|')
        })
    {
        return Err("请输入有效的文件名，名称中不能包含路径或 Windows 保留字符。".into());
    }
    Ok(name)
}

pub(super) fn remap_under(item: &Path, old: &Path, new: &Path) -> Option<PathBuf> {
    let suffix = item.strip_prefix(old).ok()?;
    Some(if suffix.as_os_str().is_empty() { new.to_owned() } else { new.join(suffix) })
}

fn renamed_path(path: &Path, name: &str) -> Result<PathBuf, String> {
    let name = valid_leaf_name(name)?;
    let parent = path.parent().ok_or("无法重命名驱动器根目录。")?;
    let destination = parent.join(name);
    if destination != path {
        crate::native::rename_without_replace(path, &destination)
            .map_err(|error| format!("重命名失败：{error}"))?;
    }
    Ok(destination)
}

impl UiState {
    pub(super) fn invalidate_library_tree(&mut self, changes: FolderChanges) {
        self.library.tree_changes.merge(changes);
        self.rebuild_library();
    }

    pub(super) fn rebuild_library(&mut self) {
        let settings = self.core.settings_snapshot();
        if self.library.tree_jobs.is_none() {
            let (sender, receiver) = crossbeam_channel::unbounded::<TreeRequest>();
            let core = Arc::clone(&self.core);
            let started = std::thread::Builder::new().name("gimage-library-tree".into()).spawn(move || {
                let mut cache = TreeCache::new();
                let mut include_hidden = None;
                while let Ok(mut request) = receiver.recv() {
                    while let Ok(mut newer) = receiver.try_recv() {
                        newer.changes.merge(request.changes);
                        request = newer;
                    }
                    if include_hidden != Some(request.settings.include_hidden) {
                        cache.clear();
                        include_hidden = Some(request.settings.include_hidden);
                    }
                    cache.retain(|path, _| !request.changes.affects(path)
                        && request.settings.library_roots.iter().any(|root| path.starts_with(root)));
                    let mut roots = request.settings.library_roots.clone();
                    crate::util::sort_directories(&mut roots, request.settings.library_root_sort);
                    let mut pins: Vec<_> = request.settings.pinned_folders.iter()
                        .filter(|path| roots.iter().any(|root| path.starts_with(root)))
                        .cloned().collect();
                    crate::util::sort_directories(&mut pins, gimage_core::FolderSort::NameAscending);
                    let mut rows = Vec::new();
                    let mut paths = Vec::new();
                    for pin in pins {
                        let mut item = row(&pin, 0, false, false, &request.settings);
                        item.shortcut = true;
                        rows.push(item);
                        paths.push(pin);
                    }
                    for root in roots {
                        push_tree(&root, 0, &request.expanded, &request.settings, &mut paths, &mut rows, &mut cache);
                    }
                    let libraries = request.settings.library_roots.iter()
                        .map(|path| row(path, 0, false, false, &request.settings)).collect();
                    core.emit(AppEvent::LibraryTreeReady { serial: request.serial, rows, paths, libraries });
                }
            });
            if let Err(error) = started {
                self.toast(format!("无法加载资源库：{error}"), true);
                return;
            }
            self.library.tree_jobs = Some(sender);
        }
        self.library.tree_serial = self.library.tree_serial.wrapping_add(1);
        let request = TreeRequest {
            serial: self.library.tree_serial,
            expanded: self.library.expanded.clone(),
            settings,
            changes: std::mem::take(&mut self.library.tree_changes),
        };
        if self.library.tree_jobs.as_ref().is_some_and(|jobs| jobs.send(request).is_err()) {
            self.library.tree_jobs = None;
        }
    }

    pub(super) fn finish_library_tree(&mut self, serial: u64, rows: Vec<LibraryRow>, paths: Vec<PathBuf>, libraries: Vec<LibraryRow>) {
        if serial != self.library.tree_serial { return; }
        let app = self.ui.global::<App>();
        if !app.get_libraries().iter().eq(libraries.iter().cloned()) {
            app.set_libraries(ModelRc::new(VecModel::from(libraries)));
        }
        if self.library.tree_rows != rows {
            let focus = app.get_tree_focus();
            let previous_shortcut = usize::try_from(app.get_tree_index()).ok()
                .and_then(|index| self.library.tree_rows.get(index))
                .is_some_and(|row| row.shortcut && row.path == focus);
            let index = rows.iter().position(|row| row.path == focus && row.shortcut == previous_shortcut)
                .or_else(|| rows.iter().position(|row| row.path == focus));
            app.set_library_tree(ModelRc::new(VecModel::from(rows.clone())));
            app.set_tree_index(index.map_or(-1, |index| index as i32));
            if index.is_some() {
                app.set_tree_reveal_request(app.get_tree_reveal_request().wrapping_add(1));
            }
        }
        self.library.tree = paths;
        self.library.tree_rows = rows;
    }

    pub(super) fn save_libraries(&mut self, settings: Settings) -> bool {
        if let Err(error) = settings.save(&gimage_core::paths::settings_path()) {
            self.toast(format!("无法保存资源库：{error}"), true);
            return false;
        }
        self.core.update_settings(settings);
        self.rebuild_library();
        true
    }

    fn add_library(&mut self) {
        let Some(path) = rfd::FileDialog::new().set_title("添加资源库").pick_folder() else {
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
        if !settings.library_roots.contains(&path) {
            settings.library_roots.push(path.clone());
            if !self.save_libraries(settings) {
                return;
            }
        }
        self.library.expanded.insert(path.clone());
        self.rebuild_library();
        if self.page == 0 {
            self.open_folder_at(path, true);
        }
    }

    pub(super) fn record_folder(&mut self, path: &Path, new_root: bool) {
        self.library.visit(path, new_root);
        let mut reveal = false;
        for root in self.core.settings_snapshot().library_roots {
            if path.starts_with(&root) {
                for parent in path
                    .ancestors()
                    .skip(1)
                    .take_while(|parent| parent.starts_with(&root))
                {
                    reveal |= self.library.expanded.insert(parent.to_owned());
                }
            }
        }
        if reveal {
            self.rebuild_library();
        }
        if let Some(app) = self.app() {
            app.set_can_go_up(self.library.parent_within_root(path).is_some());
            app.set_can_go_back(self.library.position > 0);
            app.set_can_go_forward(self.library.position + 1 < self.library.history.len());
            if self.core.settings.read().library_roots.iter().any(|root| path.starts_with(root)) {
                app.set_tree_focus(display_path(path).into());
            }
            if let Some(index) = self.library.tree_rows.iter().position(|row| !row.shortcut && row.path == display_path(path)) {
                app.set_tree_index(index as i32);
                app.set_tree_reveal_request(app.get_tree_reveal_request().wrapping_add(1));
            }
        }
    }

    fn folder_navigation(&mut self, command: &str) {
        if self.page != 0 || self.pending_confirm.is_some() {
            return;
        }
        if command == "up" {
            if let Some(parent) = self
                .core
                .current_session()
                .filter(|session| session.temporary_catalog.is_none())
                .and_then(|session| self.library.parent_within_root(&session.path).map(Path::to_owned))
            {
                self.open_folder(parent);
            }
            return;
        }
        let next = if command == "back" {
            self.library.position.checked_sub(1)
        } else {
            self.library.position.checked_add(1)
        };
        let Some((position, path)) = next.and_then(|index| {
            self.library
                .history
                .get(index)
                .map(|visit| (index, visit.path.clone()))
        }) else {
            return;
        };
        if !path.is_dir() {
            self.toast(format!("目录已不可访问：{}", display_path(&path)), true);
            return;
        }
        self.library.position = position;
        self.open_folder(path);
    }

    fn tree_path(&self, display: &str) -> Option<PathBuf> {
        self.library
            .tree
            .iter()
            .find(|path| display_path(path) == display)
            .cloned()
    }

    fn tree_action(&mut self, display: &str, action: &str) {
        let Some(path) = self
            .tree_path(display)
            .or_else(|| self.library.tree.first().cloned())
        else {
            return;
        };
        match action {
            "open" => {
                if self.core.current_session().is_none_or(|session| {
                    session.temporary_catalog.is_some() || session.path != path
                }) {
                    let is_root = self.core.settings.read().library_roots.contains(&path);
                    self.open_folder_at(path, is_root);
                } else {
                    if self.page == 1 {
                        self.set_page(0);
                    }
                    self.record_folder(&path, false);
                }
            }
            "rename" => {
                if let Some(app) = self.app() {
                    app.set_tree_rename(display.into());
                }
            }
            "up" | "down" => {
                let app = self.ui.global::<App>();
                let index = usize::try_from(app.get_tree_index()).unwrap_or(0);
                let next = if action == "up" {
                    index.checked_sub(1)
                } else {
                    index.checked_add(1)
                };
                if let Some(next) = next {
                    let candidate = if action == "up" {
                        self.library.tree_rows.get(..=next)
                            .and_then(|rows| rows.iter().rposition(|row| row.available))
                    } else {
                        self.library.tree_rows.get(next..)
                            .and_then(|rows| rows.iter().position(|row| row.available)).map(|offset| next + offset)
                    };
                    if let Some(index) = candidate {
                        app.set_tree_index(index as i32);
                        app.set_tree_focus(self.library.tree_rows[index].path.clone());
                        app.set_tree_reveal_request(app.get_tree_reveal_request().wrapping_add(1));
                    }
                }
            }
            "collapse" => {
                self.library.group_serial = self.library.group_serial.wrapping_add(1);
                self.library.expanded.remove(&path);
                self.rebuild_library();
            }
            "expand" | "toggle" => {
                if !self.library.tree_rows.iter().any(|row| row.path == display && row.has_children) {
                    return;
                }
                self.library.group_serial = self.library.group_serial.wrapping_add(1);
                if action == "toggle" && self.library.expanded.remove(&path) {
                    self.rebuild_library();
                } else if self.library.expanded.insert(path.clone()) {
                    self.invalidate_library_tree(FolderChanges::path(path));
                }
            }
            _ => {}
        }
    }

    fn rename_tree(&mut self, display: &str, name: &str) {
        let Some(path) = self.tree_path(display) else {
            return;
        };
        self.rename_directory(path, name);
    }

    fn rename_directory(&mut self, path: PathBuf, name: &str) {
        self.queue_file_operation(FileOperation::Rename { path, name: name.into() });
    }

    pub(super) fn remap_library_paths(&mut self, path: &Path, destination: &Path) {
        let remap = |item: &Path| remap_under(item, path, destination);
        let mut settings = self.core.settings_snapshot();
        for root in &mut settings.library_roots {
            if let Some(new) = remap(root) {
                *root = new;
            }
        }
        if let Some(last) = settings.last_folder.as_mut()
            && let Some(new) = remap(last)
        {
            *last = new;
        }
        for item in &mut self.library.history {
            if let Some(new) = remap(&item.path) {
                item.path = new;
            }
            if let Some(new) = remap(&item.root) {
                item.root = new;
            }
        }
        self.library.expanded = self
            .library
            .expanded
            .drain()
            .map(|item| remap(&item).unwrap_or(item))
            .collect();
        settings.folder_colors = settings
            .folder_colors
            .into_iter()
            .map(|(item, color)| (remap(&item).unwrap_or(item), color))
            .collect();
        settings.folder_sorts = settings.folder_sorts.into_iter()
            .map(|(item, sort)| (remap(&item).unwrap_or(item), sort)).collect();
        for watch in &mut settings.watch_directories {
            if let Some(new) = remap(&watch.path) {
                watch.path = new;
            }
        }
        settings.pinned_folders = settings
            .pinned_folders
            .into_iter()
            .map(|item| remap(&item).unwrap_or(item))
            .collect();
        settings.hidden_assets = settings
            .hidden_assets
            .into_iter()
            .map(|item| remap(&item).unwrap_or(item))
            .collect();
        settings.folder_cover_paths = settings
            .folder_cover_paths
            .into_iter()
            .map(|(dir, file)| (remap(&dir).unwrap_or(dir), remap(&file).unwrap_or(file)))
            .collect();
        settings.folder_cover_paths.retain(|dir, cover| cover.parent() == Some(dir.as_path()));
        if settings != self.core.settings_snapshot() {
            let watch_changed = settings.watch_directories != self.core.settings_snapshot().watch_directories;
            if self.save_libraries(settings) && watch_changed {
                self.configure_inbox();
            }
        }
    }

    fn directory_action(&mut self, display: &str, action: &str) {
        if self.pending_confirm.is_some() || self.saving.is_some() {
            return;
        }
        let Some(path) = self
            .tree_path(display)
            .or_else(|| PathBuf::from(display).canonicalize().ok())
            .filter(|path| path.is_dir() || action == "pin")
        else {
            return;
        };
        match action {
            "open" => open_folder_in_shell(&path),
            "new-child" => {
                self.name_dialog(
                    NameOperation::Child(path),
                    "新建子文件夹",
                    "新建文件夹".into(),
                );
            }
            "rename" => {
                let name = file_name_of(&path);
                self.name_dialog(NameOperation::Directory(path), "重命名文件夹", name);
            }
            "recycle" => self.confirm_recycle(vec![path]),
            "export" => {
                if let Some(destination) = rfd::FileDialog::new()
                    .set_title("导出文件夹到")
                    .pick_folder()
                {
                    self.transfer_to(vec![path], destination, false);
                }
            }
            "pin" => {
                let mut settings = self.core.settings_snapshot();
                if !settings.pinned_folders.remove(&path) {
                    if !path.is_dir() || !settings.library_roots.iter().any(|root| path.starts_with(root)) {
                        self.toast("请先添加所属资源库。".into(), false);
                        return;
                    }
                    settings.pinned_folders.insert(path);
                }
                if self.save_libraries(settings) {
                    self.update_folder_card_preferences();
                }
            }
            action if action.starts_with("sort-") || action.starts_with("root-sort-") => {
                use gimage_core::FolderSort::*;
                let sort = match action.strip_prefix("root-").unwrap_or(action) {
                    "sort-name-asc" => NameAscending,
                    "sort-name-desc" => NameDescending,
                    "sort-time-desc" => ModifiedDescending,
                    "sort-time-asc" => ModifiedAscending,
                    _ => return,
                };
                let mut settings = self.core.settings_snapshot();
                if action.starts_with("root-") {
                    settings.library_root_sort = sort;
                    self.save_libraries(settings);
                } else if let Some(parent) = path.parent() {
                    if sort == gimage_core::FolderSort::default() {
                        settings.folder_sorts.remove(parent);
                    } else {
                        settings.folder_sorts.insert(parent.to_owned(), sort);
                    }
                    if self.save_libraries(settings) {
                        self.sort_folder_cards(parent, sort);
                    }
                }
            }
            "siblings" | "expand-all" => self.toggle_directory_group(&path, action == "expand-all"),
            action if action.starts_with("color-") => {
                if let Ok(index) = action[6..].parse::<u8>()
                    && index < 9
                {
                    let mut settings = self.core.settings_snapshot();
                    if index == 0 {
                        settings.folder_colors.remove(&path);
                    } else {
                        settings.folder_colors.insert(path.clone(), index);
                    }
                    if self.save_libraries(settings) {
                        let model = self.ui.global::<App>().get_library_tree();
                        let display = display_path(&path);
                        for (row_index, row) in self.library.tree_rows.iter_mut().enumerate() {
                            if row.path == display {
                                row.color_index = i32::from(index);
                                model.set_row_data(row_index, row.clone());
                            }
                        }
                        self.update_folder_card_preferences();
                    }
                }
            }
            _ => {}
        }
    }

    fn toggle_directory_group(&mut self, path: &Path, all: bool) {
        self.library.group_serial = self.library.group_serial.wrapping_add(1);
        let serial = self.library.group_serial;
        let core = Arc::clone(&self.core);
        let settings = core.settings_snapshot();
        let path = path.to_owned();
        let started = std::thread::Builder::new().name("gimage-tree-expand".into()).spawn(move || {
            let mut candidates = if all || settings.library_roots.contains(&path) {
                settings.library_roots
            } else {
                path.parent().map(|parent| crate::util::child_directories(parent, settings.include_hidden))
                    .unwrap_or_default()
            };
            let mut branches = Vec::new();
            let mut visited = HashSet::new();
            while let Some(path) = candidates.pop() {
                if !visited.insert(path.clone()) { continue; }
                let children = crate::util::child_directories(&path, settings.include_hidden);
                if !children.is_empty() {
                    branches.push(path);
                    if all { candidates.extend(children); }
                }
            }
            core.emit(AppEvent::TreeBranchesReady { serial, branches });
        });
        if let Err(error) = started {
            self.toast(format!("无法读取子目录：{error}"), true);
        }
    }

    pub(super) fn finish_tree_group(&mut self, serial: u64, branches: Vec<PathBuf>) {
        if serial != self.library.group_serial { return; }
        let roots = self.core.settings_snapshot().library_roots;
        let branches = branches.into_iter().filter(|path| roots.iter().any(|root| path.starts_with(root)));
        let branches: Vec<_> = branches.collect();
        if branches.iter().all(|path| self.library.expanded.contains(path)) {
            for branch in branches { self.library.expanded.remove(&branch); }
        } else {
            self.library.expanded.extend(branches);
        }
        self.rebuild_library();
    }

    fn name_dialog(&mut self, operation: NameOperation, title: &str, value: String) {
        self.library.name_operation = Some(operation);
        let app = self.ui.global::<App>();
        app.set_file_name_title(title.into());
        app.set_file_rename(value.into());
    }

    pub(super) fn request_file_rename(&mut self, path: PathBuf) {
        let name = file_name_of(&path);
        self.name_dialog(NameOperation::File(path), "重命名素材", name);
    }

    fn accept_name(&mut self, name: &str) {
        let Some(operation) = self.library.name_operation.take() else {
            return;
        };
        match operation {
            NameOperation::Directory(path) => self.rename_directory(path, name),
            NameOperation::Child(parent) => {
                let result = valid_leaf_name(name).and_then(|name| {
                    std::fs::create_dir(parent.join(name))
                        .map_err(|error| format!("无法新建文件夹：{error}"))
                });
                match result {
                    Ok(()) => {
                        self.library.expanded.insert(parent.clone());
                        self.invalidate_library_tree(FolderChanges::path(parent));
                        self.refresh();
                    }
                    Err(error) => self.toast(error, true),
                }
            }
            NameOperation::File(path) => {
                self.queue_file_operation(FileOperation::Rename { path, name: name.into() });
            }
        }
    }

    pub(super) fn confirm_recycle(&mut self, paths: Vec<PathBuf>) {
        if paths.is_empty() || self.pending_confirm.is_some() {
            return;
        }
        let app = self.ui.global::<App>();
        app.set_confirm_title("移到回收站".into());
        let mut names: Vec<_> = paths.iter().map(|path| file_name_of(path)).collect();
        names.sort();
        let suffix = if names.len() > 3 { " 等" } else { "" };
        let preview = names.iter().take(3).cloned().collect::<Vec<_>>().join("、");
        app.set_confirm_body(format!("将 {} 个项目移到回收站？\n{preview}{suffix}", paths.len()).into());
        app.set_confirm_label("移到回收站".into());
        app.set_confirm_danger(true);
        app.set_confirm_open(true);
        self.pending_confirm = Some(PendingConfirm::Recycle(paths));
    }

    pub(super) fn set_asset_visibility(&mut self, path: PathBuf) {
        let mut settings = self.core.settings_snapshot();
        if !settings.hidden_assets.remove(&path) {
            settings.hidden_assets.insert(path);
        }
        if self.save_libraries(settings) {
            if self.page == 1 {
                self.set_page(0);
            }
            self.set_marked(HashSet::new());
            self.refresh();
        }
    }

    pub(super) fn set_folder_cover(&mut self, path: PathBuf) {
        let Some(parent) = path.parent().map(Path::to_owned) else {
            return;
        };
        let mut settings = self.core.settings_snapshot();
        settings.folder_cover_paths.insert(parent, path);
        if self.save_libraries(settings) {
            self.toast("已设为文件夹封面".into(), false);
            if self.page == 1 {
                self.set_page(0);
            }
            self.refresh();
        }
    }

    pub(super) fn selection_paths(&self, id: Option<i64>) -> Vec<PathBuf> {
        if self.browser.query_pending || self.browser.pending_reload.is_some() {
            return Vec::new();
        }
        let ids: Vec<_> =
            if !self.browser.marked.is_empty() && id.is_none_or(|id| self.browser.marked.contains(&id)) {
                self.browser.marked.iter().copied().collect()
            } else {
                id.or(self.browser.selected).into_iter().collect()
            };
        if self.page == 0 {
            let Some(session) = self.core.current_session() else { return Vec::new(); };
            let mut filter = session.filter.clone();
            filter.include_missing = false;
            return self.core.catalog_for(&session).selected_paths(session.id, &filter, &ids).unwrap_or_else(|error| {
                tracing::warn!(%error, "could not resolve selected paths");
                Vec::new()
            });
        }
        ids.into_iter()
            .filter_map(|id| actions::image_meta_for(&self.core, id))
            .filter(|meta| !meta.missing)
            .map(|meta| meta.path)
            .collect()
    }

    fn browser_key(&mut self, key: &str, delta: i32) {
        if self.page != 0 || self.pending_confirm.is_some() {
            return;
        }
        match key {
            "preview" => {
                if let Some(id) = self.browser.selected {
                    self.open_preview(id);
                }
            }
            "step" | "extend" => {
                if self.browser.entries.is_empty() {
                    return;
                }
                let target = self.browser.selected
                    .and_then(|id| self.entry_index(id))
                    .map_or(0, |i| {
                        i.saturating_add_signed(delta as isize)
                            .min(self.browser.entries.len() - 1)
                    });
                let id = self.browser.entries[target].meta.id;
                self.select_browser_cell(id, if key == "extend" { SelectionMode::Range } else { SelectionMode::Replace });
                if let Some(app) = self.app() {
                    app.set_reveal_grid_index(target as i32);
                }
                if target + self.browser.columns >= self.browser.entries.len() {
                    self.load_more();
                }
            }
            "copy" | "cut" => {
                let paths = self.selection_paths(None);
                if paths.is_empty() {
                    return;
                }
                let message = if key == "cut" {
                    "已剪切文件"
                } else {
                    "已复制文件"
                };
                match crate::transfer::put_clipboard(&paths, key == "cut") {
                    Ok(()) => self.toast(message.into(), false),
                    Err(error) => self.toast(error, true),
                }
            }
            "paste" => {
                let Some(target) = self
                    .core
                    .current_session()
                    .filter(|session| session.temporary_catalog.is_none())
                    .map(|session| session.path)
                else {
                    return;
                };
                match crate::transfer::get_clipboard() {
                    Ok((paths, move_files)) => {
                        self.transfer_to(paths, target, move_files);
                    }
                    Err(error) => self.toast(error, true),
                }
            }
            "delete" => self.confirm_recycle(self.selection_paths(None)),
            "rename" => {
                if let Some(meta) = self.browser.selected
                    .and_then(|id| actions::image_meta_for(&self.core, id))
                    .filter(|meta| !meta.missing)
                {
                    self.request_file_rename(meta.path);
                }
            }
            "reveal" => {
                if let Some(id) = self.browser.selected {
                    self.file_action(id, "reveal");
                }
            }
            "new-child" => {
                if let Some(session) = self
                    .core
                    .current_session()
                    .filter(|session| session.temporary_catalog.is_none())
                {
                    self.name_dialog(
                        NameOperation::Child(session.path),
                        "新建子文件夹",
                        "新建文件夹".into(),
                    );
                }
            }
            _ => {}
        }
    }

    pub(super) fn transfer_to(&mut self, paths: Vec<PathBuf>, target: PathBuf, move_files: bool) {
        self.perform_file_operation(paths, Some(target), move_files);
    }

    pub(super) fn perform_file_operation(
        &mut self,
        paths: Vec<PathBuf>,
        target: Option<PathBuf>,
        move_files: bool,
    ) {
        self.queue_file_operation(FileOperation::Transfer { paths, destination: target, moving: move_files });
    }

    pub(super) fn queue_intake_move(&mut self, assets: Vec<crate::intake_watch::Asset>, destination: PathBuf) -> bool {
        self.queue_file_operation(FileOperation::Intake { assets, destination })
    }

    fn queue_file_operation(&mut self, operation: FileOperation) -> bool {
        if self.library.file_operations.is_none() {
            let (send, receive) = crossbeam_channel::unbounded::<FileJob>();
            let core = Arc::clone(&self.core);
            let worker = std::thread::Builder::new()
                .name("gimage-file-operations".into())
                .spawn(move || {
                    while let Ok(job) = receive.recv() {
                        let mut changes = FolderChanges::default();
                        let intake = matches!(&job.operation, FileOperation::Intake { .. });
                        let mut result = match job.operation {
                            FileOperation::Transfer { paths, destination, moving } => {
                                for path in &paths {
                                    changes.merge(FolderChanges::path(path.clone()));
                                }
                                if let Some(path) = &destination {
                                    changes.merge(FolderChanges::path(path.canonicalize().unwrap_or_else(|_| path.clone())));
                                }
                                crate::transfer::file_operation(paths, destination, moving)
                            }
                            FileOperation::Intake { assets, destination } => {
                                changes.merge(FolderChanges::path(destination.clone()));
                                super::inbox::move_assets(&core.settings_snapshot(), assets, destination)
                            }
                            FileOperation::Rename { path, name } => match renamed_path(&path, &name) {
                                Ok(destination) if destination != path => crate::transfer::FileOperationResult {
                                    count: 1, moves: vec![(path, destination)], error: None,
                                },
                                Ok(_) => Default::default(),
                                Err(error) => crate::transfer::FileOperationResult { error: Some(error), ..Default::default() },
                            },
                        };
                        for (old, new) in &result.moves {
                            changes.merge(FolderChanges::path(old.clone()));
                            changes.merge(FolderChanges::path(new.clone()));
                            let permanent = core.catalog.lock().remap_path(old, new);
                            let temporary = job.temporary_catalog.as_ref()
                                .map(|catalog| catalog.lock().remap_path(old, new)).transpose();
                            if let Err(error) = permanent.and(temporary) {
                                result.error = Some(format!("文件位置已变更，但索引更新失败：{error}"));
                            }
                        }
                        core.emit(AppEvent::FileOperationFinished {
                            generation: job.generation, result, changes, intake,
                        });
                    }
                });
            if let Err(error) = worker {
                self.toast(format!("无法启动文件操作：{error}"), true);
                return false;
            }
            self.library.file_operations = Some(send);
        }
        let operation = FileJob {
            generation: self.generation,
            operation,
            temporary_catalog: self.core.current_session().and_then(|session| session.temporary_catalog),
        };
        if self
            .library
            .file_operations
            .as_ref()
            .is_some_and(|send| send.send(operation).is_err())
        {
            self.library.file_operations = None;
            self.toast("文件操作未能排入队列。".into(), true);
            return false;
        }
        true
    }

    pub fn take_drag_paths(&mut self) -> Vec<PathBuf> {
        std::mem::take(&mut self.library.drag)
    }

    pub(super) fn drop_on_library(&mut self, paths: Vec<PathBuf>, target: &str, internal: bool) {
        if paths.is_empty() || self.saving.is_some() || self.pending_confirm.is_some() {
            return;
        }
        if matches!(self.page, 0 | 1) {
            if let Some(destination) = self.tree_path(target).or_else(|| {
                self.app()?
                    .get_child_folders()
                    .iter()
                    .find(|folder| folder.path == target)
                    .map(|folder| PathBuf::from(folder.path.as_str()))
            }) {
                self.transfer_to(paths, destination, internal);
                return;
            }
            if !internal {
                if let Some(session) = self
                    .core
                    .current_session()
                    .filter(|session| session.temporary_catalog.is_none())
                {
                    if self.page == 1 {
                        self.set_page(0);
                    }
                    self.transfer_to(paths, session.path, false);
                } else if paths.len() == 1 && paths[0].is_dir() {
                    self.open_folder_at(paths[0].clone(), true);
                } else {
                    self.toast("请先打开一个接收文件的目录。".into(), true);
                }
            }
        } else if !internal {
            self.drop_paths(paths);
        }
    }

    pub(super) fn update_video(&mut self) {
        if self.page != 1 {
            self.video = None;
            self.video_pending = None;
            return;
        }
        let app = self.ui.global::<App>();
        if self.video_pending.is_some() {
            #[cfg(windows)]
            if crate::transfer::hwnd(&self.ui).is_none() {
                return;
            }
            if let Some(path) = self.video_pending.take() {
                match crate::video::Player::open(self.ui.window(), &path) {
                    Ok(player) => self.video = Some(player),
                    Err(error) => app.set_video_error(format!("无法播放此视频：{error}").into()),
                }
            }
        }
        if let Some(video) = self.video.as_mut() {
            if let Err(error) = video.update(&app, self.ui.window().scale_factor()) {
                self.video = None;
                app.set_video_error(format!("无法播放此视频：{error}").into());
            }
        }
    }
}

pub(super) fn wire(ui: &MainWindow, queue: ActionQueue) {
    let app = ui.global::<App>();
    macro_rules! action {
        ($callback:ident, |$($arg:ident),*| $run:expr) => {{
            let queue = Rc::clone(&queue);
            app.$callback(move |$($arg),*| push(&queue, move |state| ($run)(state)));
        }};
    }
    {
        let queue = Rc::clone(&queue);
        app.on_add_library(move || push(&queue, UiState::add_library));
    }
    action!(on_remove_library, |path| |s: &mut UiState| {
        let mut settings = s.core.settings_snapshot();
        settings
            .library_roots
            .retain(|root| display_path(root) != path.as_str());
        s.save_libraries(settings);
    });
    action!(on_tree_action, |path, command| |s: &mut UiState| s
        .tree_action(path.as_str(), command.as_str()));
    action!(on_tree_rename_accepted, |path, name| |s: &mut UiState| s
        .rename_tree(path.as_str(), name.as_str()));
    action!(on_folder_navigation, |command| |s: &mut UiState| s
        .folder_navigation(command.as_str()));
    action!(on_browser_key, |key, delta| |s: &mut UiState| s
        .browser_key(key.as_str(), delta));
    action!(on_drag_files, |id| |s: &mut UiState| {
        if s.page == 0 {
            s.library.drag = s.selection_paths(Some(id as i64));
        }
    });
    action!(on_file_rename_accepted, |name| |s: &mut UiState| s
        .accept_name(name.as_str()));
    action!(on_directory_action, |path, command| |s: &mut UiState| {
        s.directory_action(path.as_str(), command.as_str());
    });
    {
        let queue = Rc::clone(&queue);
        app.on_toggle_hidden_assets(move || {
            push(&queue, |s| {
                let app = s.ui.global::<App>();
                app.set_show_hidden_assets(!app.get_show_hidden_assets());
                s.refresh();
            })
        });
    }
    action!(on_video_command, |command, value| |s: &mut UiState| {
        if let Some(video) = s.video.as_mut()
            && let Err(error) = video.command(command.as_str(), value)
        {
            s.toast(error, true);
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sibling_order_is_local_to_its_parent() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let a = root.join("A");
        let z = root.join("Z");
        for folder in [&a, &z] {
            std::fs::create_dir(folder).unwrap();
            std::fs::create_dir(folder.join("a")).unwrap();
            std::fs::create_dir(folder.join("z")).unwrap();
        }
        let mut settings = Settings::default();
        settings.folder_sorts.insert(a.clone(), gimage_core::FolderSort::NameDescending);
        settings.pinned_folders.insert(z.join("z"));
        let mut paths = Vec::new();
        let mut rows = Vec::new();
        push_tree(root, 0, &HashSet::from([root.to_owned(), a.clone(), z.clone()]),
            &settings, &mut paths, &mut rows, &mut TreeCache::new());
        assert_eq!(paths, [root.to_owned(), a.clone(), a.join("z"), a.join("a"),
            z.clone(), z.join("a"), z.join("z")]);
    }

    #[test]
    fn modification_sort_can_reverse_and_uses_name_for_ties() {
        let temp = tempfile::tempdir().unwrap();
        let mut paths = ["c", "b", "a"].map(|name| temp.path().join(name));
        let [c, b, a] = paths.clone();
        let earlier = std::time::UNIX_EPOCH + Duration::from_secs(1_700_000_000);
        for (path, time) in [(&a, earlier), (&b, earlier), (&c, earlier + Duration::from_secs(20))] {
            std::fs::File::create(path).unwrap()
                .set_times(std::fs::FileTimes::new().set_modified(time)).unwrap();
        }
        crate::util::sort_directories(&mut paths, gimage_core::FolderSort::ModifiedAscending);
        assert_eq!(paths, [a.clone(), b.clone(), c.clone()]);
        crate::util::sort_directories(&mut paths, gimage_core::FolderSort::ModifiedDescending);
        assert_eq!(paths, [c, a, b]);
    }

    #[test]
    fn tree_marks_only_nodes_with_visible_subfolders_as_expandable() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let leaf = root.join("leaf");
        std::fs::create_dir(&leaf).unwrap();
        std::fs::write(leaf.join("sample.png"), b"image").unwrap();
        std::fs::create_dir(leaf.join(".hidden")).unwrap();

        let mut paths = Vec::new();
        let mut rows = Vec::new();
        push_tree(
            root,
            0,
            &HashSet::from([root.to_owned()]),
            &Settings::default(),
            &mut paths,
            &mut rows,
            &mut TreeCache::new(),
        );
        assert_eq!(paths, [root.to_owned(), leaf.clone()]);
        assert!(rows[0].has_children && rows[0].expanded);
        assert!(!rows[1].has_children && !rows[1].expanded);
        let info = crate::util::child_folder_info(leaf, &Settings::default(), false, &Default::default());
        assert_eq!(info.media, 1);
        assert_eq!(info.covers.len(), 1);
    }
    #[test]
    fn preferred_cover_comes_first_and_hidden_media_can_be_restored() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        for name in ["a.png", "b.mp4", "c.png", "d.png", "e.png", "notes.txt"] {
            std::fs::write(root.join(name), b"test").unwrap();
        }
        let mut settings = Settings::default();
        settings.hidden_assets.insert(root.join("a.png"));
        settings
            .folder_cover_paths
            .insert(root.to_owned(), root.join("e.png"));
        let info = crate::util::child_folder_info(root.to_owned(), &settings, false, &Default::default());
        assert_eq!(info.media, 4);
        assert_eq!(info.covers[0].path, root.join("e.png"));
        assert_eq!(info.covers.len(), 1);
        settings.folder_cover_paths.clear();
        let restored = crate::util::child_folder_info(root.to_owned(), &settings, true, &Default::default());
        assert_eq!(restored.media, 5);
        assert_eq!(restored.covers.len(), 4);
        assert_eq!(restored.covers[0].path, root.join("a.png"));
        assert!(restored.covers[1].format.is_video());
    }
}
    #[test]
    fn navigation_stops_at_the_root_for_each_history_entry() {
        let root = Path::new("workspace").join("assets");
        let child = root.join("illustrations");
        let leaf = child.join("new");
        let mut history = LibraryState::default();
        history.visit(&root, true);
        history.visit(&leaf, false);
        assert_eq!(history.parent_within_root(&leaf), Some(child.as_path()));
        assert_eq!(history.parent_within_root(&child), Some(root.as_path()));
        assert_eq!(history.parent_within_root(&root), None);
        history.visit(&child, true);
        assert_eq!(history.parent_within_root(&child), None);
        history.position -= 1;
        history.visit(&leaf, false);
        assert_eq!(history.parent_within_root(&leaf), Some(child.as_path()));
    }
