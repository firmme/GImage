use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fs::{self, Metadata};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use crossbeam_channel::{Receiver, Sender, bounded};
use gimage_core::{ImageFormat, WatchDirectory};
use notify::{EventKind, RecommendedWatcher, RecursiveMode, Watcher};
use parking_lot::Mutex;
use walkdir::{DirEntry, WalkDir};

use crate::core::AppCore;
use crate::events::AppEvent;
use crate::util::FileVersion;

const STABLE_FOR: Duration = Duration::from_secs(2);
const HEALTH_INTERVAL: Duration = Duration::from_secs(5);
const RESCAN_INTERVAL: Duration = Duration::from_secs(60);
const MAX_REMOTE_RESCAN_INTERVAL: Duration = Duration::from_secs(300);
const MAX_DIRTY_PATHS: usize = 2048;
const MAX_WATCH_FILES: usize = 50_000;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Asset {
    pub path: PathBuf,
    pub source: PathBuf,
    pub version: FileVersion,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WatchStatus {
    Scanning,
    Watching,
    Unavailable,
    Incomplete,
    Polling,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WatchSnapshot {
    pub directories: Vec<(WatchDirectory, WatchStatus)>,
    pub assets: Vec<Asset>,
    pub folders: BTreeSet<PathBuf>,
}

#[derive(Default)]
enum Dirty {
    #[default]
    None,
    Paths(BTreeSet<PathBuf>),
    All,
}

struct Root {
    config: WatchDirectory,
    remote: bool,
    watcher: Option<RecommendedWatcher>,
    dirty: Arc<Mutex<Dirty>>,
    files: BTreeMap<PathBuf, FileVersion>,
    folders: BTreeSet<PathBuf>,
    status: WatchStatus,
    next_poll: Instant,
}

impl Root {
    fn new(config: WatchDirectory) -> Self {
        let remote = crate::util::is_remote_directory(&config.path);
        Self {
            config,
            remote,
            watcher: None,
            dirty: Arc::default(),
            files: BTreeMap::new(),
            folders: BTreeSet::new(),
            status: WatchStatus::Scanning,
            next_poll: Instant::now(),
        }
    }

    fn start_watcher(&mut self, wake: &Sender<()>) {
        let dirty = Arc::clone(&self.dirty);
        let wake = wake.clone();
        let mut watcher =
            match notify::recommended_watcher(move |event: notify::Result<notify::Event>| {
                let mut pending = dirty.lock();
                match event {
                    Ok(event) if matches!(event.kind, EventKind::Access(_)) => return,
                    Ok(event) if !event.need_rescan() && !event.paths.is_empty() => {
                        let paths = match &mut *pending {
                            Dirty::None => {
                                *pending = Dirty::Paths(event.paths.into_iter().collect());
                                let _ = wake.try_send(());
                                return;
                            }
                            Dirty::Paths(paths) => paths,
                            Dirty::All => return,
                        };
                        paths.extend(event.paths);
                        if paths.len() > MAX_DIRTY_PATHS {
                            *pending = Dirty::All;
                        }
                    }
                    _ => *pending = Dirty::All,
                }
                let _ = wake.try_send(());
            }) {
                Ok(watcher) => watcher,
                Err(error) => {
                    tracing::warn!(%error, path = %self.config.path.display(), "could not create intake watcher");
                    return;
                }
            };
        let mode = if self.config.recursive {
            RecursiveMode::Recursive
        } else {
            RecursiveMode::NonRecursive
        };
        match watcher.watch(&self.config.path, mode) {
            Ok(()) => self.watcher = Some(watcher),
            Err(error) => {
                tracing::warn!(%error, path = %self.config.path.display(), "could not watch intake directory; using polling");
            }
        }
    }

    fn refresh(&mut self, wake: &Sender<()>, check: bool, now: Instant, include_hidden: bool) -> bool {
        let dirty = std::mem::take(&mut *self.dirty.lock());
        let needs_poll = (self.status != WatchStatus::Watching || self.remote) && now >= self.next_poll;
        let full = self.status == WatchStatus::Scanning || needs_poll;
        if !check && !full && matches!(dirty, Dirty::None) {
            return false;
        }
        if !self.config.path.is_dir() {
            self.watcher = None;
            self.files.clear();
            self.folders.clear();
            self.status = WatchStatus::Unavailable;
            self.next_poll = now + HEALTH_INTERVAL;
            return true;
        }
        let restart = matches!(dirty, Dirty::All);
        if restart {
            self.watcher = None;
        }
        let retry = self.watcher.is_none();
        if retry {
            self.start_watcher(wake);
        }
        let mut complete = true;
        if full || restart || retry || self.status == WatchStatus::Unavailable {
            let mut files = BTreeMap::new();
            if !fs::symlink_metadata(&self.config.path).is_ok_and(|metadata| regular(&metadata)) {
                self.watcher = None;
                self.files.clear();
                self.folders.clear();
                self.status = WatchStatus::Unavailable;
                self.next_poll = now + HEALTH_INTERVAL;
                return true;
            }
            self.folders.clear();
            let started = Instant::now();
            complete = scan(&self.config, &self.config.path, include_hidden, &mut files, &mut self.folders);
            self.files = files;
            let elapsed = started.elapsed();
            let interval = if self.remote {
                RESCAN_INTERVAL
                    .max(elapsed.saturating_mul(10))
                    .min(MAX_REMOTE_RESCAN_INTERVAL)
            } else {
                RESCAN_INTERVAL.max(elapsed.saturating_mul(10))
            };
            self.next_poll = Instant::now() + interval;
        } else if let Dirty::Paths(paths) = dirty {
            for path in paths {
                if !in_scope(&self.config, &path) {
                    continue;
                }
                remove_below(&mut self.files, &path);
                remove_folders_below(&mut self.folders, &path);
                if within_regular_tree(&self.config, &path) {
                    complete &= scan(&self.config, &path, include_hidden, &mut self.files, &mut self.folders);
                }
            }
        } else {
            return false;
        }
        self.status = if !complete {
            WatchStatus::Incomplete
        } else if self.watcher.is_some() {
            WatchStatus::Watching
        } else {
            WatchStatus::Polling
        };
        true
    }
}

pub fn in_scope(config: &WatchDirectory, path: &Path) -> bool {
    path.strip_prefix(&config.path)
        .is_ok_and(|relative| config.recursive || relative.components().count() <= 1)
}

#[cfg(any(windows, target_os = "macos"))]
fn path_starts_with_ci(candidate: &Path, prefix: &Path) -> bool {
    let mut candidate_parts = candidate.components();
    for expected in prefix.components() {
        let Some(actual) = candidate_parts.next() else {
            return false;
        };
        if actual.as_os_str().to_string_lossy().to_lowercase()
            != expected.as_os_str().to_string_lossy().to_lowercase()
        {
            return false;
        }
    }
    true
}

fn remove_below(files: &mut BTreeMap<PathBuf, FileVersion>, path: &Path) {
    #[cfg(any(windows, target_os = "macos"))]
    {
        files.retain(|file, _| !path_starts_with_ci(file, path));
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        let removed: Vec<_> = files
            .range(path.to_owned()..)
            .take_while(|(file, _)| file.starts_with(path))
            .map(|(file, _)| file.clone())
            .collect();
        for file in removed {
            files.remove(&file);
        }
    }
}

fn remove_folders_below(folders: &mut BTreeSet<PathBuf>, path: &Path) {
    #[cfg(any(windows, target_os = "macos"))]
    {
        folders.retain(|folder| !path_starts_with_ci(folder, path));
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        if folders.contains(path) {
            folders.retain(|folder| !folder.starts_with(path));
        }
    }
}

fn within_regular_tree(config: &WatchDirectory, path: &Path) -> bool {
    path.ancestors()
        .take_while(|parent| *parent != config.path)
        .all(|entry| fs::symlink_metadata(entry).is_ok_and(|metadata| regular(&metadata)))
}

pub fn target_overlaps(config: &WatchDirectory, target: &Path) -> bool {
    target == config.path || (config.recursive && target.starts_with(&config.path))
}

fn regular(metadata: &Metadata) -> bool {
    !metadata.file_type().is_symlink()
}

pub fn asset_version(path: &Path) -> Option<FileVersion> {
    ImageFormat::from_media_path(path)?;
    let metadata = fs::symlink_metadata(path).ok()?;
    if !regular(&metadata) || !metadata.is_file() || metadata.len() == 0 {
        return None;
    }
    Some((metadata.len(), metadata.modified().ok()?))
}

pub fn ready_version(path: &Path) -> Option<FileVersion> {
    let version = asset_version(path)?;
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        // Share reads and deletes, but let an active writer finish before offering the file.
        fs::OpenOptions::new()
            .read(true)
            .share_mode(0x1 | 0x4)
            .open(path)
            .ok()?;
    }
    #[cfg(not(windows))]
    fs::File::open(path).ok()?;
    Some(version)
}

fn allowed(entry: &DirEntry, include_hidden: bool) -> bool {
    if entry.file_type().is_symlink() {
        return false;
    }
    if entry.depth() == 0 {
        return true;
    }
    let name = entry.file_name().to_string_lossy();
    if entry.file_type().is_dir() {
        if gimage_core::paths::is_system_junk_dir(&name) {
            return false;
        }
        let Ok(metadata) = entry.metadata() else {
            return false;
        };
        if !regular(&metadata) {
            return false;
        }
        if !include_hidden && gimage_core::paths::is_hidden_entry(&name, Some(&metadata)) {
            return false;
        }
    }
    true
}

fn scan(
    config: &WatchDirectory,
    path: &Path,
    include_hidden: bool,
    files: &mut BTreeMap<PathBuf, FileVersion>,
    folders: &mut BTreeSet<PathBuf>,
) -> bool {
    let mut complete = true;
    let metadata = match fs::symlink_metadata(path) {
        Ok(metadata) if regular(&metadata) => metadata,
        Ok(_) => return true,
        Err(error) => return error.kind() == std::io::ErrorKind::NotFound,
    };
    if metadata.is_file() {
        if !include_hidden
            && path.file_name().is_some_and(|name| {
                gimage_core::paths::is_hidden_entry(&name.to_string_lossy(), Some(&metadata))
            })
        {
            return true;
        }
        if files.len() >= MAX_WATCH_FILES {
            return false;
        }
        if let Some(version) = asset_version(path) {
            files.insert(path.to_owned(), version);
        }
        return true;
    }
    if !metadata.is_dir() || (!config.recursive && path != config.path) {
        return true;
    }
    let max_depth = if config.recursive { usize::MAX } else { 1 };
    for entry in WalkDir::new(path)
        .follow_links(false)
        .follow_root_links(false)
        .max_depth(max_depth)
        .into_iter()
        .filter_entry(move |entry| allowed(entry, include_hidden))
    {
        match entry {
            Ok(entry) if entry.file_type().is_file() => {
                if files.len() >= MAX_WATCH_FILES {
                    complete = false;
                    break;
                }
                let name = entry.file_name().to_string_lossy();
                if !include_hidden && name.starts_with('.') {
                    continue;
                }
                let path = entry.path();
                if ImageFormat::from_media_path(path).is_none() {
                    continue;
                }
                let Ok(meta) = entry.metadata() else {
                    complete = false;
                    continue;
                };
                if !regular(&meta)
                    || meta.len() == 0
                    || (!include_hidden && gimage_core::paths::is_hidden_entry(&name, Some(&meta)))
                {
                    continue;
                }
                if let Ok(modified) = meta.modified() {
                    files.insert(entry.into_path(), (meta.len(), modified));
                }
            }
            Ok(entry) if entry.file_type().is_dir() && (config.recursive || entry.path() == config.path) => {
                folders.insert(entry.into_path());
            }
            Ok(_) => {}
            Err(error)
                if error
                    .io_error()
                    .is_some_and(|error| error.kind() == std::io::ErrorKind::NotFound) => {}
            Err(_) => complete = false,
        }
    }
    complete
}

#[derive(Default)]
struct Inventory {
    observations: HashMap<PathBuf, (FileVersion, Instant, bool)>,
    assets: Vec<Asset>,
    next_check: Option<Instant>,
}

impl Inventory {
    fn reconcile(&mut self, roots: &mut [Root], now: Instant) {
        let mut sources = HashMap::<PathBuf, (PathBuf, FileVersion)>::new();
        for root in roots.iter() {
            for (path, &version) in &root.files {
                let source = root.config.path.as_path();
                let item = sources
                    .entry(path.clone())
                    .or_insert_with(|| (source.to_owned(), version));
                if source.starts_with(&item.0) {
                    *item = (source.to_owned(), version);
                }
            }
        }
        self.observations.retain(|path, _| sources.contains_key(path));
        self.assets.clear();
        self.next_check = None;
        let mut updated_versions: Vec<(PathBuf, FileVersion)> = Vec::new();
        for (path, (source, version)) in sources {
            let observation = self
                .observations
                .entry(path.clone())
                .or_insert((version, now, false));
            if observation.0 != version {
                *observation = (version, now, false);
            }
            let due = observation.1 + STABLE_FOR;
            if now < due {
                self.next_check = Some(self.next_check.map_or(due, |previous| previous.min(due)));
            } else if observation.2 {
                self.assets.push(Asset {
                    path,
                    source,
                    version,
                });
            } else {
                match ready_version(&path) {
                    Some(actual) if actual == version => {
                        observation.2 = true;
                        self.assets.push(Asset {
                            path,
                            source,
                            version,
                        });
                    }
                    Some(actual) => {
                        // The file continued changing after the initial event; adopt
                        // the newer version immediately instead of stalling until a rescan.
                        *observation = (actual, now, false);
                        updated_versions.push((path, actual));
                        self.next_check = Some(
                            self.next_check
                                .map_or(now + STABLE_FOR, |due| due.min(now + STABLE_FOR)),
                        );
                    }
                    None => {
                        observation.1 = now;
                        self.next_check = Some(
                            self.next_check
                                .map_or(now + STABLE_FOR, |due| due.min(now + STABLE_FOR)),
                        );
                    }
                }
            }
        }
        for (path, version) in updated_versions {
            for root in roots.iter_mut() {
                if let Some(entry) = root.files.get_mut(&path) {
                    *entry = version;
                }
            }
        }
        self.assets.sort_unstable_by(|a, b| {
            b.version
                .1
                .cmp(&a.version.1)
                .then_with(|| a.path.cmp(&b.path))
        });
    }
}

pub struct Configure {
    pub revision: u64,
    pub directories: Vec<WatchDirectory>,
    pub include_hidden: bool,
}

pub fn start(core: Arc<AppCore>) -> std::io::Result<Sender<Configure>> {
    let (send, commands) = crossbeam_channel::unbounded();
    std::thread::Builder::new()
        .name("gimage-intake-watch".into())
        .spawn(move || {
            run(&commands, |revision, snapshot| {
                core.emit(AppEvent::InboxChanged { revision, snapshot });
            })
        })?;
    Ok(send)
}

fn run(commands: &Receiver<Configure>, publish: impl Fn(u64, WatchSnapshot)) {
    let (wake, changed) = bounded(1);
    let mut roots: Vec<Root> = Vec::new();
    let mut include_hidden = false;
    let mut inventory = Inventory::default();
    let mut published: Option<WatchSnapshot> = None;
    let mut revision = 0;
    let mut health = Instant::now();
    let mut update = health;
    loop {
        let mut reconfigured = false;
        if roots.is_empty() {
            // Sleep completely until watch directories are configured.
            let Ok(mut command) = commands.recv() else { return };
            while let Ok(latest) = commands.try_recv() { command = latest; }
            include_hidden = command.include_hidden;
            roots = command.directories.into_iter().map(Root::new).collect();
            revision = command.revision;
            reconfigured = true;
            published = None;
        } else {
            let now = Instant::now();
            let mut next_wake = health;
            if let Some(due) = inventory.next_check {
                next_wake = next_wake.min(due);
            }
            for root in &roots {
                if root.status != WatchStatus::Watching || root.remote {
                    next_wake = next_wake.min(root.next_poll);
                }
            }
            let wait = next_wake.saturating_duration_since(now).max(Duration::from_millis(50));
            crossbeam_channel::select! {
                recv(commands) -> command => {
                    let Ok(mut command) = command else { return };
                    while let Ok(latest) = commands.try_recv() { command = latest; }
                    let hidden_changed = include_hidden != command.include_hidden;
                    include_hidden = command.include_hidden;
                    roots = command.directories.into_iter().map(|config| {
                        if hidden_changed {
                            Root::new(config)
                        } else {
                            roots.iter().position(|root| root.config == config)
                                .map(|index| roots.swap_remove(index)).unwrap_or_else(|| Root::new(config))
                        }
                    }).collect();
                    revision = command.revision;
                    reconfigured = true;
                    published = None;
                }
                recv(changed) -> _ => {}
                default(wait) => {}
            }
        }
        let now = Instant::now();
        if !reconfigured && now < update {
            let remaining = update.saturating_duration_since(now);
            if let Ok(mut command) = commands.recv_timeout(remaining) {
                while let Ok(latest) = commands.try_recv() { command = latest; }
                let hidden_changed = include_hidden != command.include_hidden;
                include_hidden = command.include_hidden;
                roots = command.directories.into_iter().map(|config| {
                    if hidden_changed {
                        Root::new(config)
                    } else {
                        roots.iter().position(|root| root.config == config)
                            .map(|index| roots.swap_remove(index)).unwrap_or_else(|| Root::new(config))
                    }
                }).collect();
                revision = command.revision;
                reconfigured = true;
                published = None;
            }
        }
        let now = Instant::now();
        update = now + Duration::from_millis(250);
        let check = now >= health;
        if check {
            health = now + HEALTH_INTERVAL;
        }
        let mut updated = reconfigured;
        for root in &mut roots {
            updated |= root.refresh(&wake, check, now, include_hidden);
        }
        if updated || inventory.next_check.is_some_and(|due| now >= due) {
            inventory.reconcile(&mut roots, Instant::now());
            let directories: Vec<_> = roots
                .iter()
                .map(|root| (root.config.clone(), root.status))
                .collect();
            let folders: BTreeSet<PathBuf> = roots
                .iter()
                .flat_map(|root| root.folders.iter().cloned())
                .collect();
            let unchanged = published.as_ref().is_some_and(|prev| {
                prev.directories == directories
                    && prev.assets == inventory.assets
                    && prev.folders == folders
            });
            if !unchanged {
                let snapshot = WatchSnapshot {
                    directories,
                    assets: inventory.assets.clone(),
                    folders,
                };
                published = Some(snapshot.clone());
                publish(revision, snapshot);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn directory(path: PathBuf, recursive: bool) -> WatchDirectory {
        WatchDirectory { path, recursive }
    }

    #[test]
    fn traversal_respects_recursion_and_uses_a_single_entry_for_overlapping_roots() {
        let temp = tempfile::tempdir().unwrap();
        let base = temp.path().canonicalize().unwrap();
        let child = base.join("child");
        fs::create_dir(&child).unwrap();
        let photo = base.join("photo.png");
        let clip = child.join("clip.mp4");
        for file in [&photo, &clip, &base.join("notes.txt")] {
            fs::write(file, b"test asset").unwrap();
        }

        let flat = directory(base.clone(), false);
        let mut files = BTreeMap::new();
        assert!(scan(&flat, &base, false, &mut files, &mut BTreeSet::new()));
        assert_eq!(files.keys().collect::<Vec<_>>(), [&photo]);
        assert!(target_overlaps(&flat, &base));
        assert!(!target_overlaps(&flat, &child));

        let mut outer = Root::new(directory(base.clone(), true));
        assert!(scan(&outer.config, &base, false, &mut outer.files, &mut outer.folders));
        let mut inner = Root::new(directory(child.clone(), true));
        assert!(scan(&inner.config, &child, false, &mut inner.files, &mut inner.folders));
        let mut roots = [outer, inner];
        let mut inventory = Inventory::default();
        let now = Instant::now();
        inventory.reconcile(&mut roots, now);
        assert!(inventory.assets.is_empty());
        inventory.reconcile(&mut roots, now + STABLE_FOR);
        assert_eq!(inventory.assets.len(), 2);
        assert_eq!(
            inventory
                .assets
                .iter()
                .find(|asset| asset.path == clip)
                .unwrap()
                .source,
            child
        );
    }

    #[test]
    fn a_changing_file_must_stabilize_again() {
        let temp = tempfile::tempdir().unwrap();
        let base = temp.path().canonicalize().unwrap();
        let file = base.join("partial.mp4");
        let mut root = Root::new(directory(base.clone(), false));
        fs::write(&file, b"first bytes").unwrap();
        assert!(scan(&root.config, &base, false, &mut root.files, &mut root.folders));
        let mut inventory = Inventory::default();
        let now = Instant::now();
        inventory.reconcile(std::slice::from_mut(&mut root), now);
        fs::write(&file, b"first bytes and more").unwrap();
        assert!(scan(&root.config, &file, false, &mut root.files, &mut root.folders));
        inventory.reconcile(std::slice::from_mut(&mut root), now + STABLE_FOR);
        assert!(inventory.assets.is_empty());
        inventory.reconcile(std::slice::from_mut(&mut root), now + 2 * STABLE_FOR);
        assert_eq!(inventory.assets.len(), 1);
        fs::remove_file(&file).unwrap();
        remove_below(&mut root.files, &file);
        inventory.reconcile(&mut [root], now + 3 * STABLE_FOR);
        assert!(inventory.assets.is_empty());
    }

    #[test]
    fn watcher_discovers_existing_and_new_media_and_recovers_after_a_disconnect() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap().join("watch");
        fs::create_dir(&root).unwrap();
        let old = root.join("old.png");
        let new = root.join("new.mp4");
        fs::write(&old, b"existing").unwrap();
        let (commands, tasks) = crossbeam_channel::unbounded();
        let (publish, events) = crossbeam_channel::unbounded();
        let worker = std::thread::spawn(move || {
            run(&tasks, |_, snapshot| {
                let _ = publish.send(snapshot);
            })
        });
        commands
            .send(Configure {
                revision: 1,
                directories: vec![directory(root.clone(), true)],
                include_hidden: false,
            })
            .unwrap();
        let wait_for = |matches: &dyn Fn(&WatchSnapshot) -> bool| {
            let deadline = Instant::now() + Duration::from_secs(12);
            loop {
                let snapshot = events.recv_deadline(deadline).unwrap();
                if matches(&snapshot) {
                    break;
                }
            }
        };
        wait_for(&|snapshot| snapshot.assets.iter().any(|asset| asset.path == old));
        let partial = root.join("download.tmp");
        fs::write(&partial, b"video").unwrap();
        fs::rename(&partial, &new).unwrap();
        wait_for(&|snapshot| snapshot.assets.iter().any(|asset| asset.path == new));
        let direct = root.join("新增图片.png");
        fs::write(&direct, b"direct write").unwrap();
        wait_for(&|snapshot| snapshot.assets.iter().any(|asset| asset.path == direct));
        fs::remove_dir_all(&root).unwrap();
        wait_for(&|snapshot| {
            snapshot.directories[0].1 == WatchStatus::Unavailable && snapshot.assets.is_empty()
        });
        fs::create_dir(&root).unwrap();
        fs::write(&old, b"returned").unwrap();
        wait_for(&|snapshot| snapshot.assets.iter().any(|asset| asset.path == old));
        drop(commands);
        worker.join().unwrap();
    }
}
