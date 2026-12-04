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
const MAX_DIRTY_PATHS: usize = 2048;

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
    watcher: Option<RecommendedWatcher>,
    dirty: Arc<Mutex<Dirty>>,
    files: BTreeMap<PathBuf, FileVersion>,
    folders: BTreeSet<PathBuf>,
    status: WatchStatus,
}

impl Root {
    fn new(config: WatchDirectory) -> Self {
        Self {
            config,
            watcher: None,
            dirty: Arc::default(),
            files: BTreeMap::new(),
            folders: BTreeSet::new(),
            status: WatchStatus::Scanning,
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
                Err(_) => return,
            };
        let mode = if self.config.recursive {
            RecursiveMode::Recursive
        } else {
            RecursiveMode::NonRecursive
        };
        if watcher.watch(&self.config.path, mode).is_ok() {
            self.watcher = Some(watcher);
        }
    }

    fn refresh(&mut self, wake: &Sender<()>, check: bool, full: bool) -> bool {
        let dirty = std::mem::take(&mut *self.dirty.lock());
        if !check && !full && matches!(dirty, Dirty::None) {
            return false;
        }
        if !self.config.path.is_dir() {
            self.watcher = None;
            self.files.clear();
            self.folders.clear();
            self.status = WatchStatus::Unavailable;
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
                return true;
            }
            self.folders.clear();
            complete = scan(&self.config, &self.config.path, &mut files, &mut self.folders);
            self.files = files;
        } else if let Dirty::Paths(paths) = dirty {
            for path in paths {
                if !in_scope(&self.config, &path) {
                    continue;
                }
                remove_below(&mut self.files, &path);
                if self.folders.contains(&path) {
                    self.folders.retain(|folder| !folder.starts_with(&path));
                }
                if within_regular_tree(&self.config, &path) {
                    complete &= scan(&self.config, &path, &mut self.files, &mut self.folders);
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

fn remove_below(files: &mut BTreeMap<PathBuf, FileVersion>, path: &Path) {
    let removed: Vec<_> = files
        .range(path.to_owned()..)
        .take_while(|(file, _)| file.starts_with(path))
        .map(|(file, _)| file.clone())
        .collect();
    for file in removed {
        files.remove(&file);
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
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if metadata.file_attributes() & 0x400 != 0 {
            return false;
        }
    }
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

fn allowed(entry: &DirEntry) -> bool {
    !entry.file_type().is_symlink()
        && (!entry.file_type().is_dir()
            || entry.metadata().is_ok_and(|metadata| regular(&metadata)))
}

fn scan(config: &WatchDirectory, path: &Path, files: &mut BTreeMap<PathBuf, FileVersion>, folders: &mut BTreeSet<PathBuf>) -> bool {
    let mut complete = true;
    let metadata = match fs::symlink_metadata(path) {
        Ok(metadata) if regular(&metadata) => metadata,
        Ok(_) => return true,
        Err(error) => return error.kind() == std::io::ErrorKind::NotFound,
    };
    if metadata.is_file() {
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
        .filter_entry(allowed)
    {
        match entry {
            Ok(entry) if entry.file_type().is_file() => {
                let path = entry.into_path();
                if let Some(version) = asset_version(&path) {
                    files.insert(path, version);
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
    fn reconcile(&mut self, roots: &[Root], now: Instant) {
        let mut sources = HashMap::<&Path, (&Path, FileVersion)>::new();
        for root in roots {
            for (path, &version) in &root.files {
                let source = root.config.path.as_path();
                let item = sources.entry(path).or_insert((source, version));
                if source.starts_with(item.0) {
                    *item = (source, version);
                }
            }
        }
        self.observations
            .retain(|path, _| sources.contains_key(path.as_path()));
        self.assets.clear();
        self.next_check = None;
        for (path, (source, version)) in sources {
            let observation = self
                .observations
                .entry(path.to_owned())
                .or_insert((version, now, false));
            if observation.0 != version {
                *observation = (version, now, false);
            }
            let due = observation.1 + STABLE_FOR;
            if now < due {
                self.next_check = Some(self.next_check.map_or(due, |previous| previous.min(due)));
            } else if observation.2 || ready_version(path) == Some(version) {
                observation.2 = true;
                self.assets.push(Asset {
                    path: path.to_owned(),
                    source: source.to_owned(),
                    version,
                });
            } else {
                observation.1 = now;
                self.next_check = Some(
                    self.next_check
                        .map_or(now + STABLE_FOR, |due| due.min(now + STABLE_FOR)),
                );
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
    let mut inventory = Inventory::default();
    let mut published = None;
    let mut revision = 0;
    let mut health = Instant::now();
    let mut rescan = health + RESCAN_INTERVAL;
    let mut update = health;
    loop {
        let mut reconfigured = false;
        crossbeam_channel::select! {
            recv(commands) -> command => {
                let Ok(mut command) = command else { return };
                while let Ok(latest) = commands.try_recv() { command = latest; }
                roots = command.directories.into_iter().map(|config| {
                    roots.iter().position(|root| root.config == config)
                        .map(|index| roots.swap_remove(index)).unwrap_or_else(|| Root::new(config))
                }).collect();
                revision = command.revision;
                reconfigured = true;
                published = None;
            }
            recv(changed) -> _ => {}
            default(Duration::from_millis(250)) => {}
        }
        let now = Instant::now();
        if !reconfigured && now < update {
            continue;
        }
        update = now + Duration::from_millis(250);
        let full = now >= rescan;
        let check = now >= health;
        if full {
            rescan = now + RESCAN_INTERVAL;
        }
        if check {
            health = now + HEALTH_INTERVAL;
        }
        let mut updated = reconfigured;
        for root in &mut roots {
            updated |= root.refresh(&wake, check, full || root.status == WatchStatus::Scanning);
        }
        if updated || inventory.next_check.is_some_and(|due| now >= due) {
            inventory.reconcile(&roots, Instant::now());
            let snapshot = WatchSnapshot {
                directories: roots
                    .iter()
                    .map(|root| (root.config.clone(), root.status))
                    .collect(),
                assets: inventory.assets.clone(),
                folders: roots.iter().flat_map(|root| root.folders.iter().cloned()).collect(),
            };
            if published.as_ref() != Some(&snapshot) {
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
        assert!(scan(&flat, &base, &mut files, &mut BTreeSet::new()));
        assert_eq!(files.keys().collect::<Vec<_>>(), [&photo]);
        assert!(target_overlaps(&flat, &base));
        assert!(!target_overlaps(&flat, &child));

        let mut outer = Root::new(directory(base.clone(), true));
        assert!(scan(&outer.config, &base, &mut outer.files, &mut outer.folders));
        let mut inner = Root::new(directory(child.clone(), true));
        assert!(scan(&inner.config, &child, &mut inner.files, &mut inner.folders));
        let roots = [outer, inner];
        let mut inventory = Inventory::default();
        let now = Instant::now();
        inventory.reconcile(&roots, now);
        assert!(inventory.assets.is_empty());
        inventory.reconcile(&roots, now + STABLE_FOR);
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
        assert!(scan(&root.config, &base, &mut root.files, &mut root.folders));
        let mut inventory = Inventory::default();
        let now = Instant::now();
        inventory.reconcile(std::slice::from_ref(&root), now);
        fs::write(&file, b"first bytes and more").unwrap();
        assert!(scan(&root.config, &file, &mut root.files, &mut root.folders));
        inventory.reconcile(std::slice::from_ref(&root), now + STABLE_FOR);
        assert!(inventory.assets.is_empty());
        inventory.reconcile(std::slice::from_ref(&root), now + 2 * STABLE_FOR);
        assert_eq!(inventory.assets.len(), 1);
        fs::remove_file(&file).unwrap();
        remove_below(&mut root.files, &file);
        inventory.reconcile(&[root], now + 3 * STABLE_FOR);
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
