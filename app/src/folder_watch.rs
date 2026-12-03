use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use gimage_core::ImageFormat;
use notify::event::{CreateKind, ModifyKind, RemoveKind};
use notify::{Event, EventKind, RecommendedWatcher, RecursiveMode, Watcher};
use parking_lot::Mutex;

const QUIET: Duration = Duration::from_millis(500);
const MAX_WAIT: Duration = Duration::from_secs(3);

pub struct FolderWatch {
    path: PathBuf,
    depth: u8,
    generation: u64,
    pending: Arc<Mutex<Option<PendingChanges>>>,
    _watcher: RecommendedWatcher,
}

#[derive(Debug, Default)]
pub struct FolderChanges {
    paths: HashSet<PathBuf>,
    unknown: bool,
}

impl FolderChanges {
    pub fn all() -> Self {
        Self {
            unknown: true,
            ..Self::default()
        }
    }

    pub fn path(path: PathBuf) -> Self {
        Self {
            paths: HashSet::from([path]),
            unknown: false,
        }
    }

    pub fn affects(&self, folder: &Path) -> bool {
        self.unknown
            || self
                .paths
                .iter()
                .any(|path| folder.starts_with(path) || path.parent() == Some(folder))
    }

    pub fn affects_subtree(&self, folder: &Path) -> bool {
        self.unknown || self.paths.iter().any(|path| folder.starts_with(path) || path.starts_with(folder))
    }

    pub fn merge(&mut self, other: Self) {
        self.unknown |= other.unknown;
        self.paths.extend(other.paths);
        if self.unknown || self.paths.len() > 2048 {
            *self = Self::all();
        }
    }
}

struct PendingChanges {
    first: Instant,
    last: Instant,
    changed: FolderChanges,
}

impl FolderWatch {
    pub fn new(path: &Path, depth: u8, generation: u64) -> notify::Result<Self> {
        let canonical = std::fs::canonicalize(path).map_err(notify::Error::io)?;
        let watch_root = canonical.clone();
        let watched_depth = depth.max(1);
        let pending = Arc::new(Mutex::new(None));
        let changes = Arc::clone(&pending);
        let mut watcher = notify::recommended_watcher(move |event: notify::Result<Event>| {
            let update = match event {
                Ok(event) if !affects_catalog(&event, &watch_root, watched_depth) => return,
                Ok(event) if !event.need_rescan() && !event.paths.is_empty() => FolderChanges {
                    paths: event.paths.into_iter().collect(),
                    unknown: false,
                },
                Ok(_) => FolderChanges::all(),
                Err(error) => {
                    tracing::warn!(%error, "directory watch error");
                    FolderChanges::all()
                }
            };
            let now = Instant::now();
            let mut pending = changes.lock();
            let pending = pending.get_or_insert_with(|| PendingChanges {
                first: now,
                last: now,
                changed: FolderChanges::default(),
            });
            pending.last = now;
            pending.changed.merge(update);
        })?;
        watcher.watch(&canonical, RecursiveMode::Recursive)?;
        Ok(Self {
            path: path.to_owned(),
            depth,
            generation,
            pending,
            _watcher: watcher,
        })
    }

    pub fn matches(&self, path: &Path, depth: u8) -> bool {
        self.path == path && self.depth == depth
    }

    pub fn begin_scan(&mut self, generation: u64) {
        self.generation = generation;
        self.pending.lock().take();
    }

    pub fn rebind_generation(&mut self, generation: u64) {
        self.generation = generation;
    }

    pub fn take_due(&self, generation: u64, now: Instant) -> Option<FolderChanges> {
        if self.generation != generation {
            return None;
        }
        let mut pending = self.pending.lock();
        if pending.as_ref().is_some_and(|changes| {
            now.saturating_duration_since(changes.last) >= QUIET
                || now.saturating_duration_since(changes.first) >= MAX_WAIT
        }) {
            return pending.take().map(|changes| changes.changed);
        }
        None
    }
}

fn affects_catalog(event: &Event, root: &Path, depth: u8) -> bool {
    if event.need_rescan() {
        return true;
    }
    let structural = match event.kind {
        EventKind::Access(_) => return false,
        EventKind::Create(kind) => kind != CreateKind::File,
        EventKind::Remove(kind) => kind != RemoveKind::File,
        EventKind::Modify(ModifyKind::Name(_)) | EventKind::Any | EventKind::Other => true,
        EventKind::Modify(_) => false,
    };
    event.paths.is_empty()
        || event.paths.iter().any(|path| {
            if path
                .strip_prefix(root)
                .is_ok_and(|relative| relative.components().count() > usize::from(depth) + 1)
            {
                return false;
            }
            let name = path
                .file_name()
                .and_then(|name| name.to_str())
                .unwrap_or_default();
            if name.starts_with(".gimage-tmp-") && name.ends_with(".tmp") {
                return false;
            }
            structural || path.parent() == Some(root) || ImageFormat::from_media_path(path).is_some()
        })
}
