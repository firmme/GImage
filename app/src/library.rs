use super::*;
use crate::LibraryRow;
use gimage_core::settings::ExternalDropAction;
use crate::folder_watch::FolderChanges;
use crate::file_history::{Direction, Entry as FileHistoryEntry, History, Replay};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};

const MAX_HISTORY_ENTRIES: usize = 64;
const MAX_TEMPORARY_HISTORY_CATALOGS: usize = 2;
const MAX_TREE_DEPTH: i32 = 64;
const MAX_EXPAND_ALL_FOLDERS: usize = 4096;

#[derive(Default)]
pub(super) struct LibraryState {
    history: Vec<FolderVisit>,
    position: usize,
    preview_to_restore: Option<(u64, PathBuf)>,
    expanded: HashSet<PathBuf>,
    tree: Vec<PathBuf>,
    tree_rows: Vec<LibraryRow>,
    tree_model: Rc<VecModel<LibraryRow>>,
    tree_serial: u64,
    group_serial: Arc<AtomicU64>,
    expand_all: bool,
    tree_jobs: Option<crossbeam_channel::Sender<TreeRequest>>,
    tree_changes: FolderChanges,
    drag: Vec<PathBuf>,
    drag_inbox: bool,
    pending_drop: Option<DroppedTransfer>,
    name_operation: Option<NameOperation>,
    file_operations: Option<crossbeam_channel::Sender<FileJob>>,
    file_history: History,
    pub(super) files_in_flight: usize,
}

struct DroppedTransfer {
    paths: Vec<PathBuf>,
    destination: PathBuf,
    from_inbox: bool,
}

#[derive(Clone)]
struct FolderVisit {
    path: PathBuf,
    root: PathBuf,
    source: BrowserSource,
    preview: Option<PathBuf>,
}

#[derive(Clone)]
enum BrowserSource {
    Library,
    Inbox,
    Temporary(Box<crate::core::FolderSession>),
}

impl FolderVisit {
    fn same_source(&self, other: &Self) -> bool {
        self.path == other.path && match (&self.source, &other.source) {
            (BrowserSource::Library, BrowserSource::Library) | (BrowserSource::Inbox, BrowserSource::Inbox) => true,
            (BrowserSource::Temporary(a), BrowserSource::Temporary(b)) => {
                match (&a.temporary_catalog, &b.temporary_catalog) {
                    (Some(a), Some(b)) => Arc::ptr_eq(a, b),
                    _ => false,
                }
            }
            _ => false,
        }
    }
}

impl LibraryState {
    fn current(&self) -> Option<&FolderVisit> {
        self.history.get(self.position)
    }

    fn push_visit(&mut self, visit: FolderVisit) {
        self.history.truncate(self.position + 1);
        self.history.push(visit);
        if self.history.len() > MAX_HISTORY_ENTRIES {
            let overflow = self.history.len() - MAX_HISTORY_ENTRIES;
            self.history.drain(..overflow);
        }
        // Keep at most a couple of in-memory temporary catalogs alive in history
        // so repeated drag-and-drop sessions cannot accumulate unbounded RAM.
        let mut temp_seen = 0usize;
        let mut removed_before = 0usize;
        let mut keep = vec![true; self.history.len()];
        for (index, entry) in self.history.iter().enumerate().rev() {
            if matches!(entry.source, BrowserSource::Temporary(_)) {
                temp_seen += 1;
                if temp_seen > MAX_TEMPORARY_HISTORY_CATALOGS {
                    keep[index] = false;
                    removed_before += 1;
                }
            }
        }
        if removed_before > 0 {
            let mut idx = 0;
            self.history.retain(|_| {
                let retain = keep[idx];
                idx += 1;
                retain
            });
        }
        self.position = self.history.len().saturating_sub(1);
    }

    fn visit(&mut self, path: &Path, new_root: bool) {
        let root = self.current()
            .filter(|visit| matches!(visit.source, BrowserSource::Library) && !new_root && path.starts_with(&visit.root))
            .map_or(path, |visit| visit.root.as_path()).to_owned();
        self.visit_source(path, root, BrowserSource::Library);
    }

    fn visit_source(&mut self, path: &Path, root: PathBuf, source: BrowserSource) {
        let next = FolderVisit { path: path.to_owned(), root, source, preview: None };
        if self.current().is_none_or(|visit| !visit.same_source(&next) || visit.root != next.root || visit.preview.is_some()) {
            self.push_visit(next);
        }
    }

    fn visit_preview(&mut self, path: PathBuf) {
        let Some(mut visit) = self.current().cloned() else { return; };
        if visit.preview.is_some() {
            self.history[self.position].preview = Some(path);
        } else {
            visit.preview = Some(path);
            self.push_visit(visit);
        }
    }

    fn parent_within_root<'a>(&self, path: &'a Path) -> Option<&'a Path> {
        let visit = self.current()?;
        if matches!(visit.source, BrowserSource::Temporary(_)) { return None; }
        path.parent().filter(|parent| parent.starts_with(&visit.root))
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
    CreateDirectory(PathBuf),
    Replay { entry: FileHistoryEntry, direction: Direction },
    IntakeFolder { plan: super::inbox::InboxFolderMove, all: bool },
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
        icon: if depth == 0 { crate::util::library_icon(path) } else { "folder" }.into(),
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
    root: &Path,
    expanded: &HashSet<PathBuf>,
    settings: &Settings,
    paths: &mut Vec<PathBuf>,
    rows: &mut Vec<LibraryRow>,
    cache: &mut TreeCache,
) {
    let mut stack: Vec<(PathBuf, i32)> = vec![(root.to_owned(), 0)];
    while let Some((path, depth)) = stack.pop() {
        let open = depth < MAX_TREE_DEPTH && expanded.contains(&path);
        let node = cache.entry(path.clone()).or_default();
        let mut children = if open {
            node.children
                .get_or_insert_with(|| crate::util::child_directories(&path, settings.include_hidden))
                .clone()
        } else {
            Vec::new()
        };
        let has_children = if open {
            node.has_children = Some(!children.is_empty());
            !children.is_empty()
        } else {
            *node
                .has_children
                .get_or_insert_with(|| crate::util::has_child_directories(&path, settings.include_hidden))
        };
        rows.push(row(&path, depth, open && has_children, has_children, settings));
        let sort = settings.folder_sorts.get(&path).copied().unwrap_or_default();
        paths.push(path);
        if open && !children.is_empty() {
            crate::util::sort_directories(&mut children, sort);
            for child in children.into_iter().rev() {
                stack.push((child, depth + 1));
            }
        }
    }
}

fn is_windows_reserved_name(name: &str) -> bool {
    let stem = name.split('.').next().unwrap_or(name).trim_end_matches([' ', '.']);
    let upper = stem.to_ascii_uppercase();
    matches!(
        upper.as_str(),
        "CON"
            | "PRN"
            | "AUX"
            | "NUL"
            | "COM1"
            | "COM2"
            | "COM3"
            | "COM4"
            | "COM5"
            | "COM6"
            | "COM7"
            | "COM8"
            | "COM9"
            | "LPT1"
            | "LPT2"
            | "LPT3"
            | "LPT4"
            | "LPT5"
            | "LPT6"
            | "LPT7"
            | "LPT8"
            | "LPT9"
    )
}

fn valid_leaf_name(name: &str) -> Result<&str, String> {
    let name = name.trim();
    if name.is_empty()
        || name.ends_with('.')
        || is_windows_reserved_name(name)
        || name.chars().any(|ch| {
            ch.is_control() || matches!(ch, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|')
        })
    {
        return Err("请输入有效的文件名，名称中不能包含路径或 Windows 保留字符。".into());
    }
    Ok(name)
}

fn valid_dialog_name(name: &str, asset: bool) -> Result<&str, String> {
    let name = valid_leaf_name(name)?;
    if asset && ImageFormat::from_media_path(Path::new(name)).is_none() {
        return Err("GImage 不支持此后缀名，请保留或改用支持的素材后缀名。".into());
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
        crate::transfer::move_exact(path, &destination)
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
                        push_tree(&root, &request.expanded, &request.settings, &mut paths, &mut rows, &mut cache);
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
            let scroll = (-app.get_tree_scroll()).max(0.);
            let first = (scroll / 30.).floor() as usize;
            let anchor = self.library.tree_rows.get(first).and_then(|old| {
                rows.iter().position(|row| row.path == old.path && row.shortcut == old.shortcut)
            });
            if rows.len() == self.library.tree_rows.len()
                && rows.iter().zip(&self.library.tree_rows).all(|(a, b)| a.path == b.path && a.shortcut == b.shortcut)
            {
                for (i, (new, old)) in rows.iter().zip(&self.library.tree_rows).enumerate() {
                    if new != old { self.library.tree_model.set_row_data(i, new.clone()); }
                }
            } else {
                self.library.tree_model.set_vec(rows.clone());
                app.set_library_tree(ModelRc::new(self.library.tree_model.clone()));
                if let Some(new) = anchor {
                    app.set_tree_restore_top((scroll + (new as f32 - first as f32) * 30.).max(0.));
                    app.set_tree_restore_request(app.get_tree_restore_request().wrapping_add(1));
                }
            }
            app.set_tree_index(index.map_or(-1, |index| index as i32));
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
        self.validate_library(path, false);
    }

    fn validate_library(&mut self, path: PathBuf, smb: bool) {
        let core = Arc::clone(&self.core);
        if let Err(error) = std::thread::Builder::new().name("gimage-library-access".into()).spawn(move || {
            let address = display_path(&path);
            let result = match path.canonicalize() {
                Ok(path) if path.is_dir() => Ok(path),
                _ => Err(format!("无法访问目录：{address}")),
            };
            core.emit(AppEvent::LibraryValidated { smb, result });
        }) {
            self.finish_library_validation(smb, Err(error.to_string()));
        }
    }

    #[cfg(target_os = "macos")]
    fn mount_smb_library(&mut self, address: String) {
        let core = Arc::clone(&self.core);
        if let Err(error) = std::thread::Builder::new().name("gimage-smb-mount".into()).spawn(move || {
            core.emit(AppEvent::LibraryValidated { smb: true, result: crate::macos::mount_smb(&address) });
        }) {
            self.finish_library_validation(true, Err(error.to_string()));
        }
    }

    pub(super) fn finish_library_validation(&mut self, smb: bool, result: Result<PathBuf, String>) {
        let app = self.ui.global::<App>();
        if smb { app.set_smb_pending(false); }
        let path = match result {
            Ok(path) => path,
            Err(message) => {
                if smb { app.set_smb_error(message.into()); }
                else { self.toast(message, true); }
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
        if smb { self.ui.global::<App>().set_smb_open(false); }
        self.rebuild_library();
        if self.page == 0 {
            self.open_folder_at(path, true);
        }
    }

    pub(super) fn record_folder(&mut self, path: &Path, new_root: bool) {
        self.library.visit(path, new_root);
        let app = self.ui.global::<App>();
        if app.get_tree_focus() != display_path(path) || app.get_tree_index() < 0 {
            self.locate_library(path);
        }
        self.sync_navigation();
    }

    pub(super) fn locate_library(&mut self, path: &Path) {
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
        let app = self.app();
        if self.core.settings.read().library_roots.iter().any(|root| path.starts_with(root)) {
            app.set_tree_focus(display_path(path).into());
        }
        if let Some(index) = self.library.tree_rows.iter().position(|row| !row.shortcut && row.path == display_path(path)) {
            app.set_tree_index(index as i32);
            app.set_tree_reveal_request(app.get_tree_reveal_request().wrapping_add(1));
        }
    }

    pub(super) fn sync_navigation(&self) {
        let app = self.ui.global::<App>();
        app.set_can_go_back(self.library.position > 0);
        app.set_can_go_forward(self.library.position + 1 < self.library.history.len());
        app.set_can_go_up(self.library.current().is_some_and(|visit| {
            self.library.parent_within_root(&visit.path).is_some()
        }));
    }

    pub(super) fn record_temporary_folder(&mut self, session: &crate::core::FolderSession) {
        self.library.visit_source(
            &session.path,
            session.path.clone(),
            BrowserSource::Temporary(Box::new(session.clone())),
        );
    }

    pub(super) fn record_inbox_folder(&mut self, path: &Path, root: &Path, position: Option<usize>) {
        if let Some(position) = position {
            self.library.position = position;
        } else {
            self.library.visit_source(path, root.to_owned(), BrowserSource::Inbox);
        }
    }

    pub(super) fn record_preview(&mut self, path: PathBuf) {
        self.library.visit_preview(path);
        self.sync_navigation();
    }

    pub(super) fn close_browser_preview(&mut self) {
        if self.page != 1 { return; }
        if let Some(previous) = self.library.position.checked_sub(1)
            && self.library.current().is_some_and(|visit| {
                visit.preview.is_some() && visit.same_source(&self.library.history[previous])
            })
        {
            self.library.position = previous;
        }
        self.set_page(0);
        self.sync_navigation();
    }

    pub(super) fn restore_preview_after_scan(&mut self) {
        self.library.preview_to_restore = self.library.current()
            .and_then(|visit| visit.preview.clone()).map(|path| (self.generation, path));
    }

    pub(super) fn restore_navigation_preview(&mut self, generation: u64) {
        if self.library.preview_to_restore.as_ref().is_some_and(|(pending, _)| *pending == generation) {
            let (_, path) = self.library.preview_to_restore.take().unwrap();
            self.show_history_preview(&path);
        }
    }

    pub(super) fn show_current_history_preview(&mut self) {
        if let Some(path) = self.library.current().and_then(|visit| visit.preview.clone()) {
            self.show_history_preview(&path);
        }
    }

    fn show_history_preview(&mut self, path: &Path) {
        let id = self.core.current_session().and_then(|session| {
            self.core.read_catalog_for(&session).image_at_path(path).ok().flatten()
        }).filter(|meta| !meta.missing && path.is_file()).map(|meta| meta.id);
        if let Some(id) = id {
            self.open_preview(id);
        } else {
            if let Some(visit) = self.library.history.get_mut(self.library.position) {
                visit.preview = None;
            }
            self.toast(format!("文件已不可访问：{}", display_path(path)), true);
        }
    }

    fn folder_navigation(&mut self, command: &str) {
        if self.page > 1 || self.pending_confirm.is_some() || self.saving.is_some() {
            return;
        }
        if command == "up" {
            if let Some(parent) = self.library.current()
                .and_then(|visit| self.library.parent_within_root(&visit.path).map(Path::to_owned))
            {
                if self.browsing_inbox() { self.open_inbox_folder(parent, None, false); }
                else { self.open_folder(parent); }
            }
            return;
        }
        let next = match command {
            "back" => self.library.position.checked_sub(1),
            "forward" => self.library.position.checked_add(1),
            _ => return,
        };
        let Some((position, visit)) = next.and_then(|index| {
            self.library.history.get(index).cloned().map(|visit| (index, visit))
        }) else { return; };
        if self.library.current().is_some_and(|current| current.same_source(&visit)) {
            self.drop_request = self.drop_request.wrapping_add(1);
            self.library.position = position;
            self.library.preview_to_restore = None;
            if let Some(path) = visit.preview {
                self.show_history_preview(&path);
            } else {
                self.set_page(0);
            }
            self.sync_navigation();
            return;
        }
        match visit.source {
            BrowserSource::Library => {
                if !visit.path.is_dir() {
                    self.toast(format!("目录已不可访问：{}", display_path(&visit.path)), true);
                    return;
                }
                self.library.position = position;
                self.open_folder_visit(visit.path, false, false);
                self.library.preview_to_restore = visit.preview.map(|path| (self.generation, path));
            }
            BrowserSource::Inbox => self.open_inbox_folder(visit.path, Some(position), false),
            BrowserSource::Temporary(session) => {
                self.drop_request = self.drop_request.wrapping_add(1);
                self.library.position = position;
                self.show_temporary_browser(*session, Vec::new(), false);
                self.reload_view();
                self.show_current_history_preview();
            }
        }
    }

    fn library_header_action(&mut self, action: &str) {
        match action {
            "clear-recent" => {
                let result = self.core.catalog.lock().clear_recent_folders();
                if let Err(error) = result {
                    self.toast(format!("无法清除最近打开记录：{error}"), true);
                } else {
                    self.folder_model.set_vec(Vec::new());
                    let core = Arc::clone(&self.core);
                    std::thread::spawn(move || actions::publish_library(&core));
                }
            }
            "locate" => {
                if let Some(session) = self.core.current_session().filter(|session| session.temporary_catalog.is_none()) {
                    if self.core.settings.read().library_roots.iter().any(|root| session.path.starts_with(root)) {
                        self.locate_library(&session.path);
                    } else {
                        self.toast("当前目录尚未加入资源库。".into(), false);
                    }
                }
            }
            "expand" => {
                if let Some(path) = self.library.tree.first().cloned() {
                    self.library.expand_all = true;
                    self.toggle_directory_group(&path, true);
                }
            }
            "collapse" => {
                self.library.group_serial.fetch_add(1, Ordering::AcqRel);
                self.library.expand_all = false;
                self.library.expanded.clear();
                self.rebuild_library();
            }
            _ => {}
        }
    }

    fn tree_path(&self, display: &str) -> Option<PathBuf> {
        self.library
            .tree
            .iter()
            .find(|path| display_path(path) == display)
            .cloned()
    }

    fn tree_action(&mut self, display: &str, action: &str) {
        let Some(path) = self.tree_path(display)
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
                    self.close_browser_preview();
                }
            }
            "rename" => self.app().set_tree_rename(display.into()),
            "up" | "down" | "home" | "end" | "page-up" | "page-down" => {
                let app = self.ui.global::<App>();
                let index = usize::try_from(app.get_tree_index()).unwrap_or(0);
                let rows = &self.library.tree_rows;
                let Some(last) = rows.len().checked_sub(1) else { return; };
                let page = app.get_tree_visible_rows().max(1) as usize;
                let backward = matches!(action, "up" | "page-up" | "home");
                let target = match action {
                    "home" => 0, "end" => last,
                    "page-up" => index.saturating_sub(page),
                    "page-down" => index.saturating_add(page).min(last),
                    "up" => index.saturating_sub(1),
                    _ => index.saturating_add(1).min(last),
                };
                let candidate = if action == "home" {
                    rows.iter().position(|row| row.available)
                } else if action == "end" {
                    rows.iter().rposition(|row| row.available)
                } else if backward {
                    rows.get(..=target).and_then(|rows| rows.iter().rposition(|row| row.available))
                } else {
                    rows.get(target..).and_then(|rows| rows.iter().position(|row| row.available)).map(|offset| target + offset)
                };
                if let Some(index) = candidate {
                    app.set_tree_index(index as i32);
                    app.set_tree_focus(rows[index].path.clone());
                    app.set_tree_reveal_request(app.get_tree_reveal_request().wrapping_add(1));
                }
            }            "collapse" => {
                self.library.group_serial.fetch_add(1, Ordering::AcqRel);
                self.library.expanded.remove(&path);
                self.rebuild_library();
            }
            "expand" | "toggle" => {
                if !self.library.tree_rows.iter().any(|row| row.path == display && row.has_children) {
                    return;
                }
                self.library.group_serial.fetch_add(1, Ordering::AcqRel);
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

    pub(super) fn batch_renamed(&mut self, moves: Vec<(PathBuf, PathBuf)>, history: FileHistoryEntry) {
        self.library.file_history.record(history, true);
        self.publish_file_history();
        // Batch rename changes file names only. Apply all mappings to the original
        // paths and persist once, even for a large selection.
        let paths: HashMap<_, _> = moves.into_iter().collect();
        let remap = |path: &mut PathBuf| {
            if let Some(new) = paths.get(path) { path.clone_from(new); }
        };
        let mut settings = self.core.settings_snapshot();
        settings.hidden_assets = settings.hidden_assets.into_iter().map(|mut path| {
            remap(&mut path);
            path
        }).collect();
        for cover in settings.folder_cover_paths.values_mut() { remap(cover); }
        for visit in &mut self.library.history {
            if let Some(preview) = &mut visit.preview { remap(preview); }
        }
        for draft in self.drafts.values_mut() { remap(&mut draft.path); }
        remap(&mut self.edit.path);
        if settings != self.core.settings_snapshot() { self.save_libraries(settings); }
        self.refresh();
    }

    pub(super) fn remap_library_paths_batch(&mut self, moves: &[(PathBuf, PathBuf)], preserve_inbox: bool) {
        if moves.is_empty() {
            return;
        }
        let remap = |item: &Path| -> Option<PathBuf> {
            let mut current = item.to_owned();
            let mut changed = false;
            for (old, new) in moves {
                if let Some(mapped) = remap_under(&current, old, new) {
                    current = mapped;
                    changed = true;
                }
            }
            changed.then_some(current)
        };
        for draft in self.drafts.values_mut().chain(std::iter::once(&mut self.edit)) {
            if let Some(new) = remap(&draft.path) { draft.path = new; }
        }
        let has_in_place_rename = moves.iter().any(|(old, new)| old.parent() == new.parent());
        if has_in_place_rename {
            let app = self.ui.global::<App>();
            let focus = app.get_tree_focus();
            let mut changed = false;
            for (path, row) in self.library.tree.iter_mut().zip(self.library.tree_rows.iter_mut()) {
                if let Some(new) = remap(path) {
                    let display = display_path(&new);
                    if focus == row.path {
                        app.set_tree_focus(display.as_str().into());
                    }
                    row.path = display.into();
                    row.name = actions::folder_display_name(&new).into();
                    *path = new;
                    changed = true;
                }
            }
            if changed {
                self.library.tree_model.set_vec(self.library.tree_rows.clone());
            }
        }
        let previous = self.core.settings_snapshot();
        let mut settings = previous.clone();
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
            if preserve_inbox && matches!(item.source, BrowserSource::Inbox) { continue; }
            if let Some(new) = remap(&item.path) {
                item.path = new;
            }
            if let Some(new) = remap(&item.root) {
                item.root = new;
            }
            if let Some(preview) = &mut item.preview
                && let Some(new) = remap(preview)
            {
                *preview = new;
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
            if !preserve_inbox && let Some(new) = remap(&watch.path) {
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
        if settings != previous {
            let watch_changed = settings.watch_directories != previous.watch_directories;
            if self.save_libraries(settings) && watch_changed {
                self.configure_inbox();
            }
        }
    }

    fn directory_action(&mut self, display: &str, action: &str) {
        if action == "copy-path" {
            if !display.is_empty() {
                self.copy_text(display_path(Path::new(display)));
            }
            return;
        }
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
            "copy" | "cut" => {
                let cut = action == "cut";
                let display_key = display_path(&path);
                let paths = if self.browser.marked_folders.contains(&display_key) {
                    self.selection_paths(None)
                } else {
                    vec![path]
                };
                if paths.is_empty() {
                    return;
                }
                self.copy_files_to_clipboard(&paths, cut);
            }
            "paste" => {
                match crate::transfer::get_clipboard() {
                    Ok((paths, move_files)) => {
                        self.transfer_to(paths, path, move_files);
                    }
                    Err(error) => self.toast(error, true),
                }
            }
            "recycle" => {
                if self.core.settings.read().library_roots.contains(&path) {
                    self.confirm_remove_library(display_path(&path));
                } else {
                    self.confirm_recycle(vec![path]);
                }
            }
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
                    self.save_libraries(settings);
                }
            }
            "siblings" | "expand-all" => {
                self.library.expand_all = false;
                self.toggle_directory_group(&path, action == "expand-all");
            }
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
        let serial = self.library.group_serial.fetch_add(1, Ordering::AcqRel).wrapping_add(1);
        let active_serial = Arc::clone(&self.library.group_serial);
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
                if active_serial.load(Ordering::Acquire) != serial {
                    return;
                }
                if !visited.insert(path.clone()) { continue; }
                let children = crate::util::child_directories(&path, settings.include_hidden);
                if !children.is_empty() {
                    branches.push(path);
                    if branches.len() >= MAX_EXPAND_ALL_FOLDERS {
                        break;
                    }
                    if all { candidates.extend(children); }
                }
            }
            if active_serial.load(Ordering::Acquire) == serial {
                core.emit(AppEvent::TreeBranchesReady { serial, branches });
            }
        });
        if let Err(error) = started {
            self.toast(format!("无法读取子目录：{error}"), true);
        }
    }

    pub(super) fn finish_tree_group(&mut self, serial: u64, branches: Vec<PathBuf>) {
        if serial != self.library.group_serial.load(Ordering::Acquire) { return; }
        let roots = self.core.settings_snapshot().library_roots;
        let branches = branches.into_iter().filter(|path| roots.iter().any(|root| path.starts_with(root)));
        let branches: Vec<_> = branches.collect();
        if !std::mem::take(&mut self.library.expand_all) && branches.iter().all(|path| self.library.expanded.contains(path)) {
            for branch in branches { self.library.expanded.remove(&branch); }
        } else {
            self.library.expanded.extend(branches);
        }
        self.rebuild_library();
    }

    fn name_dialog(&mut self, operation: NameOperation, title: &str, value: String) {
        let asset = matches!(&operation, NameOperation::File(_));
        let selection_end = if asset {
            Path::new(&value).file_stem().and_then(|stem| stem.to_str()).map_or(value.len(), str::len)
        } else {
            value.len()
        };
        self.library.name_operation = Some(operation);
        let app = self.ui.global::<App>();
        app.set_file_name_title(title.into());
        app.set_file_name_is_asset(asset);
        app.set_file_name_selection_end(selection_end as i32);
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
        let name = match valid_dialog_name(name, matches!(&operation, NameOperation::File(_))) {
            Ok(name) => name,
            Err(error) => { self.toast(error, true); return; }
        };
        match operation {
            NameOperation::Directory(path) => self.rename_directory(path, name),
            NameOperation::Child(parent) => {
                self.library.expanded.insert(parent.clone());
                self.queue_file_operation(FileOperation::CreateDirectory(parent.join(name)));
            }
            NameOperation::File(path) => {
                self.queue_file_operation(FileOperation::Rename { path, name: name.into() });
            }
        }
    }

    pub(super) fn confirm_remove_library(&mut self, path: String) {
        if self.pending_confirm.is_some() || self.saving.is_some() {
            return;
        }
        let name = actions::folder_display_name(Path::new(&path));
        self.open_confirm(
            PendingConfirm::RemoveLibrary(path),
            "移出资源库",
            format!("将「{name}」从资源库列表中移出？\n不会删除磁盘上的任何文件。"),
            "移出",
            false,
        );
        self.sync_settings_window();
    }

    pub(super) fn confirm_recycle(&mut self, paths: Vec<PathBuf>) {
        if paths.is_empty() || self.pending_confirm.is_some() {
            return;
        }
        let mut names: Vec<_> = paths.iter().map(|path| file_name_of(path)).collect();
        names.sort();
        let suffix = if names.len() > 3 { " 等" } else { "" };
        let preview = names.iter().take(3).cloned().collect::<Vec<_>>().join("、");
        let count = paths.len();
        self.open_confirm(
            PendingConfirm::Recycle(paths),
            "移到回收站",
            format!("将 {count} 个项目移到回收站？\n{preview}{suffix}"),
            "移到回收站",
            true,
        );
    }

    pub(super) fn set_asset_visibility(&mut self, path: PathBuf) {
        let mut settings = self.core.settings_snapshot();
        if !settings.hidden_assets.remove(&path) {
            settings.hidden_assets.insert(path);
        }
        if self.save_libraries(settings) {
            self.close_browser_preview();
            self.set_marked(HashSet::new());
            self.refresh_folder_cards();
            self.query_view();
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
            self.close_browser_preview();
            self.refresh_folder_cards();
        }
    }

    pub(super) fn selection_paths(&self, id: Option<i64>) -> Vec<PathBuf> {
        self.selection_paths_with_missing(id, false)
    }

    pub(super) fn selection_paths_with_missing(&self, id: Option<i64>, include_missing: bool) -> Vec<PathBuf> {
        if self.browser.query_pending || self.browser.pending_reload.is_some() {
            return Vec::new();
        }
        let ids: Vec<_> =
            if (!self.browser.marked.is_empty() || !self.browser.marked_folders.is_empty())
                && id.is_none_or(|id| self.browser.marked.contains(&id)) {
                self.browser.marked.iter().copied().collect()
            } else {
                id.or(self.browser.selected).into_iter().collect()
            };
        if self.page == 0 {
            let Some(session) = self.core.current_session() else { return Vec::new(); };
            let mut filter = session.filter.clone();
            filter.include_missing = include_missing;
            let mut paths = self.core.read_catalog_for(&session).selected_paths(session.id, &filter, &ids).unwrap_or_else(|error| {
                tracing::warn!(%error, "could not resolve selected paths");
                Vec::new()
            });
            let focused_folder = self.focused_folder();
            let use_marks = id.is_none_or(|id| self.browser.marked.contains(&id))
                && (!self.browser.marked.is_empty() || !self.browser.marked_folders.is_empty());
            paths.extend(self.browser.folder_covers.iter().filter(|folder| {
                if use_marks { self.browser.marked_folders.contains(&folder.path) }
                else { id.is_none() && focused_folder.as_deref() == Some(folder.path.as_str()) }
            }).map(|folder| folder.source_path.clone()));
            return paths;
        }
        ids.into_iter()
            .filter_map(|id| actions::image_meta_for(&self.core, id))
            .filter(|meta| include_missing || !meta.missing)
            .map(|meta| meta.path)
            .collect()
    }

    pub(super) fn clipboard_toast(paths: &[PathBuf], cut: bool) -> String {
        let verb = if cut { "已剪切" } else { "已复制" };
        let has_dir = paths.iter().any(|path| path.is_dir());
        let has_file = paths.iter().any(|path| !path.is_dir());
        match (has_dir, has_file) {
            (true, false) => format!("{verb}文件夹"),
            (false, true) => format!("{verb}文件"),
            _ => format!("{verb} {} 个项目", paths.len()),
        }
    }

    fn browser_key(&mut self, key: &str, delta: i32) {
        if self.page != 0 || self.pending_confirm.is_some() {
            return;
        }
        match key {
            "preview" => {
                if let Some(path) = self.focused_folder() {
                    self.ui.global::<App>().invoke_open_folder_path(path.into());
                } else if let Some(id) = self.browser.selected {
                    self.open_preview(id);
                }
            }
            "step" | "extend" => self.step_browser_grid(delta, key == "extend"),
            "home" | "end" => self.jump_browser_edge(key == "end", delta != 0),
            "page-up" | "page-down" => self.page_browser_grid(key == "page-down", delta != 0),
            "copy-path" => {
                let paths = self.selection_paths_with_missing(None, true);
                if !paths.is_empty() { self.copy_text(copied_paths_text(&paths)); }
            }
            "copy" | "cut" => {
                let cut = key == "cut";
                let paths = self.selection_paths(None);
                if paths.is_empty() {
                    return;
                }
                self.copy_files_to_clipboard(&paths, cut);
            }
            "paste" => {
                if !crate::transfer::has_clipboard_files() {
                    return;
                }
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
                if let Some(path) = self.focused_folder() {
                    self.directory_action(&path, "rename");
                } else if let Some(meta) = self.browser.selected
                    .and_then(|id| actions::image_meta_for(&self.core, id))
                    .filter(|meta| !meta.missing)
                {
                    self.request_file_rename(meta.path);
                }
            }
            "reveal" => {
                if let Some(path) = self.focused_folder() {
                    self.directory_action(&path, "open");
                } else if let Some(id) = self.browser.selected {
                    self.file_action(id, "reveal");
                }
            }
            "new-child" => {
                if let Some(path) = self.focused_folder() {
                    self.directory_action(&path, "new-child");
                } else if let Some(session) = self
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

    pub(super) fn queue_intake_folder(&mut self, plan: super::inbox::InboxFolderMove, all: bool) -> bool {
        self.queue_file_operation(FileOperation::IntakeFolder { plan, all })
    }

    fn publish_file_history(&self) {
        let app = self.ui.global::<App>();
        app.set_file_undo_label(self.library.file_history.description(Direction::Undo).into());
        app.set_file_redo_label(self.library.file_history.description(Direction::Redo).into());
        app.set_file_history_busy(self.library.files_in_flight > 0);
    }

    fn file_history_action(&mut self, command: &str) {
        if self.page > 1 || self.pending_confirm.is_some() || self.saving.is_some() || self.library.files_in_flight > 0 {
            return;
        }
        let direction = if command == "redo" { Direction::Redo } else { Direction::Undo };
        if let Some(entry) = self.library.file_history.take(direction)
            && !self.queue_file_operation(FileOperation::Replay { entry: entry.clone(), direction })
        {
            self.library.file_history.restore(direction, entry);
            self.publish_file_history();
        }
    }

    pub(super) fn complete_file_history(&mut self, entry: FileHistoryEntry, replay: Option<Replay>, changed: bool) {
        self.library.files_in_flight = self.library.files_in_flight.saturating_sub(1);
        if let Some(replay) = replay {
            self.library.file_history.finish(replay);
        } else {
            self.library.file_history.record(entry, changed);
        }
        self.publish_file_history();
    }

    fn queue_file_operation(&mut self, operation: FileOperation) -> bool {
        if self.library.file_operations.is_none() {
            let (send, receive) = crossbeam_channel::unbounded::<FileJob>();
            let core = Arc::clone(&self.core);
            let worker = std::thread::Builder::new()
                .name("gimage-file-operations".into())
                .spawn(move || {
                    while let Ok(job) = receive.recv() {
                        let _editing = core.image_writes.write();
                        let mut changes = FolderChanges::default();
                        let intake = matches!(&job.operation, FileOperation::Intake { .. } | FileOperation::IntakeFolder { .. });
                        let mut replay = None;
                        let mut created = None;
                        let action;
                        let mut result = match job.operation {
                            FileOperation::Transfer { paths, destination, moving } => {
                                action = if destination.is_none() { "移到回收站" } else if moving { "移动" } else { "复制" };
                                for path in &paths {
                                    changes.merge(FolderChanges::path(path.clone()));
                                }
                                if let Some(path) = &destination {
                                    changes.merge(FolderChanges::path(path.canonicalize().unwrap_or_else(|_| path.clone())));
                                }
                                crate::transfer::file_operation(paths, destination, moving)
                            }
                            FileOperation::Intake { assets, destination } => {
                                action = "收录";
                                changes.merge(FolderChanges::path(destination.clone()));
                                super::inbox::move_assets(&core.settings_snapshot(), assets, destination)
                            }
                            FileOperation::IntakeFolder { plan, all } => {
                                action = "收录";
                                changes.merge(FolderChanges::path(plan.destination.clone()));
                                super::inbox::move_folder(&core.settings_snapshot(), plan, all)
                            }
                            FileOperation::Rename { path, name } => {
                                action = "重命名";
                                match renamed_path(&path, &name) {
                                    Ok(destination) if destination != path => crate::transfer::FileOperationResult {
                                        count: 1, moves: vec![(path, destination)], ..Default::default()
                                    },
                                    Ok(_) => Default::default(),
                                    Err(error) => crate::transfer::FileOperationResult { error: Some(error), ..Default::default() },
                                }
                            }
                            FileOperation::CreateDirectory(path) => {
                                action = "新建文件夹";
                                changes.merge(FolderChanges::path(path.clone()));
                                match std::fs::create_dir(&path) {
                                    Ok(()) => {
                                        created = Some(path);
                                        crate::transfer::FileOperationResult { count: 1, ..Default::default() }
                                    }
                                    Err(error) => crate::transfer::FileOperationResult {
                                        error: Some(format!("无法新建文件夹：{error}")), ..Default::default()
                                    },
                                }
                            }
                            FileOperation::Replay { entry, direction } => {
                                action = direction.label();
                                let (result, outcome) = entry.replay(direction, &mut changes);
                                replay = Some(outcome);
                                result
                            }
                        };
                        if !result.moves.is_empty() {
                            for (old, new) in &result.moves {
                                changes.merge(FolderChanges::path(old.clone()));
                                changes.merge(FolderChanges::path(new.clone()));
                            }
                            let permanent = actions::remap_indexed_paths(&core, &result.moves);
                            let temporary = job.temporary_catalog.as_ref()
                                .map(|catalog| catalog.lock().remap_paths(&result.moves)).transpose();
                            if let Err(error) = permanent.and(temporary) {
                                result.error = Some(format!("文件位置已变更，但索引更新失败：{error}"));
                            }
                        }
                        let replayed_assets = if replay.is_some() && !result.moves.is_empty() {
                            let watches = core.settings_snapshot().watch_directories;
                            result
                                .moves
                                .iter()
                                .filter_map(|(_, dest)| {
                                    let config = watches
                                        .iter()
                                        .filter(|config| crate::intake_watch::in_scope(config, dest))
                                        .max_by_key(|config| config.path.components().count())?;
                                    let version = crate::intake_watch::ready_version(dest)?;
                                    Some(crate::intake_watch::Asset {
                                        path: dest.clone(),
                                        source: config.path.clone(),
                                        version,
                                    })
                                })
                                .collect()
                        } else {
                            Vec::new()
                        };
                        let entry = created.map(FileHistoryEntry::created)
                            .unwrap_or_else(|| FileHistoryEntry::transfer(action, &result));
                        core.emit(AppEvent::FileOperationFinished {
                            generation: job.generation, result, changes, intake, entry, replay,
                            replayed_assets,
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
        self.library.files_in_flight += 1;
        self.publish_file_history();
        true
    }

    pub fn take_drag_paths(&mut self) -> (Vec<PathBuf>, bool) {
        (std::mem::take(&mut self.library.drag), std::mem::take(&mut self.library.drag_inbox))
    }

    pub(super) fn drop_on_library(&mut self, paths: Vec<PathBuf>, target: &str, internal: bool) {
        self.drop_on_library_from(paths, target, internal, internal && self.browsing_inbox());
    }

    pub(super) fn drop_on_library_from(&mut self, paths: Vec<PathBuf>, target: &str, internal: bool, from_inbox: bool) {
        if paths.is_empty() || self.saving.is_some() || self.pending_confirm.is_some() || self.ui.global::<App>().get_inbox_move_open()
            || self.library.pending_drop.is_some() {
            return;
        }
        if matches!(self.page, 0 | 1) {
            if let Some(destination) = self.tree_path(target).or_else(|| {
                let app = self.app();
                if app.get_folder_path() == target && !target.is_empty() {
                    return self.core.current_session().filter(|session| session.temporary_catalog.is_none()).map(|session| session.path);
                }
                if self.browsing_inbox() { return None; }
                self.browser
                    .folder_covers
                    .iter()
                    .find(|folder| folder.path == target)
                    .map(|folder| folder.source_path.clone())
            }) {
                self.transfer_drop(DroppedTransfer { paths, destination, from_inbox }, internal);
                return;
            }
            if !internal {
                if let Some(session) = self
                    .core
                    .current_session()
                    .filter(|session| session.temporary_catalog.is_none())
                {
                    self.close_browser_preview();
                    self.transfer_drop(DroppedTransfer {
                        paths,
                        destination: session.path,
                        from_inbox: false,
                    }, false);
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

    fn transfer_drop(&mut self, drop: DroppedTransfer, moving: bool) {
        use crate::util::{StorageKind, storage_kind};
        let mut storage_cache: HashMap<PathBuf, StorageKind> = HashMap::new();
        let mut kind_of = |path: &Path| -> StorageKind {
            let key: PathBuf = path
                .components()
                .take(2)
                .collect();
            *storage_cache
                .entry(key)
                .or_insert_with(|| storage_kind(path))
        };
        let external_to_local = kind_of(&drop.destination) == StorageKind::Local
            && drop.paths.iter().any(|source| matches!(kind_of(source),
                StorageKind::Network | StorageKind::Removable | StorageKind::External));
        if !external_to_local {
            self.execute_drop(drop, moving);
            return;
        }
        match self.core.settings_snapshot().external_drop_action {
            ExternalDropAction::Copy => self.execute_drop(drop, false),
            ExternalDropAction::Move => self.execute_drop(drop, true),
            ExternalDropAction::Ask => {
                let app = self.ui.global::<App>();
                app.set_transfer_destination(display_path(&drop.destination).into());
                app.set_transfer_count(drop.paths.len() as i32);
                self.library.pending_drop = Some(drop);
                app.set_transfer_open(true);
            }
        }
    }

    fn execute_drop(&mut self, drop: DroppedTransfer, moving: bool) {
        let DroppedTransfer { paths, destination, from_inbox } = drop;
        if moving && from_inbox {
            if let [source] = paths.as_slice() && source.is_dir() {
                self.plan_inbox_folder_move(source.clone(), destination);
            } else {
                self.move_inbox_selection(paths, destination);
            }
        } else {
            self.transfer_to(paths, destination, moving);
        }
    }

    fn finish_transfer_drop(&mut self, choice: i32, remember: bool) {
        self.ui.global::<App>().set_transfer_open(false);
        let Some(drop) = self.library.pending_drop.take() else { return };
        let action = ExternalDropAction::from_index(choice);
        if action == ExternalDropAction::Ask { return; }
        if remember {
            let mut settings = self.core.settings_snapshot();
            settings.external_drop_action = action;
            match settings.save(&gimage_core::paths::settings_path()) {
                Ok(()) => {
                    self.core.update_settings(settings);
                    self.ui.global::<App>().set_settings_external_drop(action.index());
                    if let Some(window) = &self.settings_window {
                        window.global::<App>().set_settings_external_drop(action.index());
                    }
                }
                Err(error) => self.toast(format!("无法保存拖拽偏好：{error}"), true),
            }
        }
        self.execute_drop(drop, action == ExternalDropAction::Move);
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
    #[cfg(windows)]
    {
        let queue = Rc::clone(&queue);
        app.on_add_smb_library(move |address| {
            push(&queue, move |s| {
                let app = s.ui.global::<App>();
                if app.get_smb_pending() { return; }
                let Some(path) = crate::util::smb_path(address.as_str()) else {
                    app.set_smb_error("请输入共享地址，例如 \\\\服务器\\共享名 或 smb://服务器/共享名。".into());
                    return;
                };
                app.set_smb_error("".into());
                app.set_smb_pending(true);
                s.validate_library(path, true);
            });
        });
    }
    #[cfg(target_os = "macos")]
    action!(on_add_smb_library, |address| |s: &mut UiState| {
        let app = s.ui.global::<App>();
        if app.get_smb_pending() { return; }
        app.set_smb_error("".into());
        app.set_smb_pending(true);
        s.mount_smb_library(address.to_string());
    });
    action!(on_transfer_choice, |choice, remember| |s: &mut UiState|
        s.finish_transfer_drop(choice, remember));
    action!(on_remove_library, |path| |s: &mut UiState| {
        s.confirm_remove_library(path.to_string());
    });
    action!(on_file_history_action, |command| |s: &mut UiState| s.file_history_action(command.as_str()));
    action!(on_library_header_action, |command| |s: &mut UiState| s.library_header_action(command.as_str()));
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
            let id = id as i64;
            let paths = if s.browser.marked.contains(&id) {
                s.selection_paths(Some(id))
            } else {
                s.browser
                    .entries
                    .iter()
                    .find(|entry| entry.meta.id == id && !entry.meta.missing)
                    .map(|entry| vec![entry.meta.path.clone()])
                    .unwrap_or_default()
            };
            let thumb = s
                .browser
                .entries
                .iter()
                .find(|entry| entry.meta.id == id)
                .and_then(|entry| entry.thumb.clone())
                .unwrap_or_default();
            let app = s.ui.global::<App>();
            app.set_drop_thumb(thumb);
            app.set_drop_count(paths.len() as i32);
            app.set_drop_is_folder(false);
            s.library.drag = paths;
            s.library.drag_inbox = s.browsing_inbox();
        }
    });
    action!(on_drag_folder, |path, inbox| |s: &mut UiState| {
        if s.page != 0 || s.pending_confirm.is_some() { return; }
        let source = if inbox { s.inbox_display_path(path.as_str()) } else {
            s.tree_path(path.as_str()).or_else(|| s.browser.folder_covers.iter()
                .find(|folder| folder.path == path.as_str()).map(|folder| folder.source_path.clone()))
        };
        if let Some(source) = source.filter(|source| source.is_dir()) {
            let app = s.ui.global::<App>();
            app.set_drop_thumb(slint::Image::default());
            app.set_drop_count(1);
            app.set_drop_is_folder(true);
            s.library.drag = vec![source];
            s.library.drag_inbox = inbox;
        }
    });
    action!(on_drag_folder_selection, |path| |s: &mut UiState| {
        if s.page != 0 || s.pending_confirm.is_some() || s.browser.query_pending || s.browser.pending_reload.is_some() { return; }
        let paths = if s.browser.marked_folders.contains(path.as_str()) {
            s.selection_paths(None)
        } else {
            s.browser.folder_covers.iter().filter(|folder| folder.path == path.as_str())
                .map(|folder| folder.source_path.clone()).collect()
        };
        let thumb = s
            .browser
            .folder_covers
            .iter()
            .find(|folder| folder.path == path.as_str())
            .and_then(|folder| (0..folder.images.row_count()).find_map(|i| {
                let img = folder.images.row_data(i)?;
                (img.size().width > 0).then_some(img)
            }))
            .unwrap_or_default();
        let app = s.ui.global::<App>();
        app.set_drop_thumb(thumb);
        app.set_drop_count(paths.len() as i32);
        app.set_drop_is_folder(true);
        s.library.drag = paths;
        s.library.drag_inbox = s.browsing_inbox();
    });
    app.on_file_name_error(|name, asset| valid_dialog_name(name.as_str(), asset).err().unwrap_or_default().into());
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
                s.refresh_folder_cards();
                s.query_view();
            })
        });
    }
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
        push_tree(root, &HashSet::from([root.to_owned(), a.clone(), z.clone()]),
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
            &HashSet::from([root.to_owned()]),
            &Settings::default(),
            &mut paths,
            &mut rows,
            &mut TreeCache::new(),
        );
        assert_eq!(paths, [root.to_owned(), leaf.clone()]);
        assert!(rows[0].has_children && rows[0].expanded);
        assert!(!rows[1].has_children && !rows[1].expanded);
        let info = crate::util::scan_child_folder_info(leaf, &Settings::default(), false);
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
        let info = crate::util::scan_child_folder_info(root.to_owned(), &settings, false);
        assert_eq!(info.media, 4);
        assert_eq!(info.covers[0].path, root.join("e.png"));
        assert_eq!(info.covers.len(), 4); // Keep fallback candidates if decoding fails.
        settings.folder_cover_paths.clear();
        let restored = crate::util::scan_child_folder_info(root.to_owned(), &settings, true);
        assert_eq!(restored.media, 5);
        assert_eq!(restored.covers.len(), 5);
        assert_eq!(restored.covers[0].path, root.join("a.png"));
        assert!(restored.covers[1].format.is_video());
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
}
