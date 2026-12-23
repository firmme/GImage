use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

use gimage_core::ImageFormat;
use notify::event::{CreateKind, ModifyKind, RemoveKind};
use notify::{Event, EventKind, RecommendedWatcher, RecursiveMode, Watcher};
use parking_lot::Mutex;

const QUIET: Duration = Duration::from_millis(500);
const MAX_WAIT: Duration = Duration::from_secs(3);
const POLL_INTERVAL: Duration = Duration::from_secs(10);
const MAX_POLL_INTERVAL: Duration = Duration::from_secs(120);
const REMOTE_POLL_INTERVAL: Duration = Duration::from_secs(60);
const REMOTE_INITIAL_DELAY: Duration = Duration::from_secs(3);
const REMOTE_MAX_POLL_INTERVAL: Duration = Duration::from_secs(300);

type WakeFn = Arc<dyn Fn() + Send + Sync>;

pub struct FolderWatch {
    path: PathBuf,
    depth: usize,
    generation: u64,
    pending: Arc<Mutex<Option<PendingChanges>>>,
    _watcher: Option<RecommendedWatcher>,
    _poll: Option<crossbeam_channel::Sender<()>>,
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

    #[cfg(test)]
    pub fn affects_subtree(&self, folder: &Path) -> bool {
        self.unknown
            || self
                .paths
                .iter()
                .any(|path| folder.starts_with(path) || path.starts_with(folder))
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
    #[cfg(test)]
    pub fn new(path: &Path, depth: usize, generation: u64) -> notify::Result<Self> {
        Self::new_with_wake(path, depth, generation, None)
    }

    pub fn new_with_wake(
        path: &Path,
        depth: usize,
        generation: u64,
        wake: Option<WakeFn>,
    ) -> notify::Result<Self> {
        let watch_root = path.to_owned();
        let watched_depth = depth.max(1);
        let pending = Arc::new(Mutex::new(None));
        let remote = crate::util::is_remote_directory(path);
        let mut watcher = None;
        // On Windows, ReadDirectoryChangesW uses native SMB2/SMB3 CHANGE_NOTIFY
        // when supported by the server, avoiding periodic full-tree network walks.
        // Only fall back to polling if the server/filesystem rejects watching.
        if cfg!(windows) || !remote {
            let changes = Arc::clone(&pending);
            let target = watch_root.clone();
            let wake_cb = wake.clone();
            match notify::recommended_watcher(move |event: notify::Result<Event>| {
                let update = match event {
                    Ok(event) if !affects_catalog(&event, &target, watched_depth) => return,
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
                queue_changes(&changes, update, wake_cb.as_ref());
            })
            .and_then(|mut watcher| {
                watcher.watch(&watch_root, RecursiveMode::Recursive)?;
                Ok(watcher)
            }) {
                Ok(active) => watcher = Some(active),
                Err(error) => {
                    tracing::warn!(%error, "directory notification unavailable; using polling")
                }
            }
        }
        let poll = if watcher.is_none() {
            Some(
                start_poll(watch_root, watched_depth, remote, Arc::clone(&pending), wake)
                    .map_err(notify::Error::io)?,
            )
        } else {
            None
        };
        Ok(Self {
            path: path.to_owned(),
            depth,
            generation,
            pending,
            _watcher: watcher,
            _poll: poll,
        })
    }

    pub fn matches(&self, path: &Path, depth: usize) -> bool {
        self.path == path && self.depth == depth
    }

    pub fn rebind_generation(&mut self, generation: u64) {
        self.generation = generation;
    }

    pub fn next_due(&self, generation: u64) -> Option<Instant> {
        if self.generation != generation {
            return None;
        }
        let pending = self.pending.try_lock()?;
        pending.as_ref().map(|changes| {
            let quiet_at = changes.last + QUIET;
            let max_at = changes.first + MAX_WAIT;
            quiet_at.min(max_at)
        })
    }

    #[cfg(test)]
    pub(crate) fn mark_pending_at(&self, at: Instant) {
        *self.pending.lock() = Some(PendingChanges {
            first: at,
            last: at,
            changed: FolderChanges::all(),
        });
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

fn queue_changes(
    pending: &Mutex<Option<PendingChanges>>,
    changes: FolderChanges,
    wake: Option<&WakeFn>,
) {
    let now = Instant::now();
    {
        let mut pending = pending.lock();
        let pending = pending.get_or_insert_with(|| PendingChanges {
            first: now,
            last: now,
            changed: FolderChanges::default(),
        });
        pending.last = now;
        pending.changed.merge(changes);
    }
    if let Some(wake) = wake {
        wake();
    }
}

type Snapshot = HashMap<PathBuf, (Option<SystemTime>, u64, bool)>;

fn snapshot(root: &Path, depth: usize, stop: &crossbeam_channel::Receiver<()>) -> Option<Snapshot> {
    let mut snapshot = HashMap::new();
    let max_files = gimage_catalog::ScanOptions::default().max_files as usize;
    let walker = walkdir::WalkDir::new(root)
        .max_depth(depth.saturating_add(1))
        .into_iter()
        .filter_entry(|entry| {
            if entry.depth() == 0 || !entry.file_type().is_dir() {
                return true;
            }
            let name = entry.file_name().to_string_lossy();
            !gimage_core::paths::is_system_junk_dir(&name)
                && !name.starts_with('.')
        });
    for entry in walker {
        if stop.try_recv().is_err_and(|error| error.is_disconnected()) {
            return None;
        }
        let entry = match entry {
            Ok(entry) => entry,
            Err(error) if error.path() == Some(root) => return None,
            Err(_) => continue,
        };
        let is_dir = entry.file_type().is_dir();
        if !is_dir && (!entry.file_type().is_file() || ImageFormat::from_media_path(entry.path()).is_none()) {
            continue;
        }
        let stamp = if is_dir {
            (None, 0, true)
        } else {
            let Ok(metadata) = entry.metadata() else { continue };
            (metadata.modified().ok(), metadata.len(), false)
        };
        snapshot.insert(entry.into_path(), stamp);
        if snapshot.len() >= max_files {
            break;
        }
    }
    (!snapshot.is_empty()).then_some(snapshot)
}

fn poll_changes(previous: &Snapshot, current: &Snapshot) -> FolderChanges {
    let mut changed = FolderChanges::default();
    for path in previous.keys().chain(current.keys()) {
        if previous.get(path) != current.get(path) {
            changed.paths.insert(path.clone());
        }
        if changed.paths.len() > 2048 {
            return FolderChanges::all();
        }
    }
    changed
}

/// Full-depth walks of a large share can take seconds; keep polling to a
/// small fraction of the link instead of re-walking back to back.
fn poll_interval(walk: Duration) -> Duration {
    POLL_INTERVAL.max(walk.saturating_mul(10)).min(MAX_POLL_INTERVAL)
}

fn poll_interval_for(walk: Duration, remote: bool) -> Duration {
    if remote {
        REMOTE_POLL_INTERVAL
            .max(walk.saturating_mul(10))
            .min(REMOTE_MAX_POLL_INTERVAL)
    } else {
        poll_interval(walk)
    }
}

fn start_poll(
    path: PathBuf,
    depth: usize,
    remote: bool,
    pending: Arc<Mutex<Option<PendingChanges>>>,
    wake: Option<WakeFn>,
) -> std::io::Result<crossbeam_channel::Sender<()>> {
    let (stop, stopped) = crossbeam_channel::bounded::<()>(0);
    std::thread::Builder::new()
        .name("gimage-folder-poll".into())
        .spawn(move || {
            // For remote shares, defer the baseline briefly so it does not compete
            // directly with the initial folder open scan.
            if remote
                && stopped.recv_timeout(REMOTE_INITIAL_DELAY)
                    != Err(crossbeam_channel::RecvTimeoutError::Timeout)
            {
                return;
            }
            let walk = Instant::now();
            let mut previous = snapshot(&path, depth, &stopped);
            let mut interval = poll_interval_for(walk.elapsed(), remote);
            let mut offline = previous.is_none();
            while stopped.recv_timeout(interval)
                == Err(crossbeam_channel::RecvTimeoutError::Timeout)
            {
                let walk = Instant::now();
                let current = snapshot(&path, depth, &stopped);
                interval = poll_interval_for(walk.elapsed(), remote);
                let Some(current) = current else {
                    offline = true;
                    continue;
                };
                if offline {
                    queue_changes(&pending, FolderChanges::all(), wake.as_ref());
                } else if let Some(previous) = &previous {
                    let changes = poll_changes(previous, &current);
                    if changes.unknown || !changes.paths.is_empty() {
                        queue_changes(&pending, changes, wake.as_ref());
                    }
                }
                previous = Some(current);
                offline = false;
            }
        })?;
    Ok(stop)
}

fn affects_catalog(event: &Event, root: &Path, depth: usize) -> bool {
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
                .is_ok_and(|relative| relative.components().count() > depth.saturating_add(1))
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
            if ImageFormat::from_media_path(path).is_some() {
                return true;
            }
            // Ignore plain non-media files even when the OS reports generic
            // Create(Any) or Modify events in the root directory.
            if path.is_file() {
                return false;
            }
            structural
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn current_folder_detects_new_media_without_manual_refresh() {
        let remote = std::env::var_os("GIMAGE_SMB_TEST_ROOT");
        let temp = match &remote {
            Some(root) => tempfile::tempdir_in(root).unwrap(),
            None => tempfile::tempdir().unwrap(),
        };
        let root = temp.path().canonicalize().unwrap();
        let watch = FolderWatch::new(&root, 1, 42).unwrap();
        if remote.is_some() {
            assert!(watch._poll.is_some(), "an SMB resource must use polling");
            std::thread::sleep(Duration::from_millis(500));
        }
        let image = root.join("new.png");
        std::fs::write(&image, b"fixture").unwrap();
        let deadline = Instant::now()
            + if remote.is_some() {
                POLL_INTERVAL * 2
            } else {
                MAX_WAIT
            };
        loop {
            if watch
                .take_due(42, Instant::now() + QUIET)
                .is_some_and(|changes| changes.affects_subtree(&image))
            {
                break;
            }
            assert!(Instant::now() < deadline, "folder change was not detected");
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    #[test]
    fn polling_backs_off_for_slow_walks() {
        assert_eq!(poll_interval(Duration::from_millis(50)), POLL_INTERVAL);
        assert_eq!(poll_interval(Duration::from_secs(3)), Duration::from_secs(30));
        assert_eq!(poll_interval(Duration::from_secs(60)), MAX_POLL_INTERVAL);
        assert_eq!(poll_interval_for(Duration::from_millis(50), true), REMOTE_POLL_INTERVAL);
        assert_eq!(poll_interval_for(Duration::from_secs(10), true), Duration::from_secs(100));
        assert_eq!(poll_interval_for(Duration::from_secs(60), true), REMOTE_MAX_POLL_INTERVAL);
    }

    #[test]
    fn polling_only_reports_visible_catalog_changes() {
        let temp = tempfile::tempdir().unwrap();
        let old = temp.path().join("old.png");
        std::fs::write(&old, b"fixture").unwrap();
        let (_stop, active) = crossbeam_channel::bounded(0);
        let before = snapshot(temp.path(), 1, &active).unwrap();
        std::fs::write(temp.path().join("unrelated.txt"), b"ignore").unwrap();
        let same = snapshot(temp.path(), 1, &active).unwrap();
        assert!(poll_changes(&before, &same).paths.is_empty());

        let new = temp.path().join("new.png");
        std::fs::rename(&old, &new).unwrap();
        let after = snapshot(temp.path(), 1, &active).unwrap();
        assert_eq!(poll_changes(&same, &after).paths, HashSet::from([old, new]));
    }

    #[test]
    fn polling_detects_overwrites_and_stays_within_the_directory_depth() {
        let temp = tempfile::tempdir().unwrap();
        let source = temp.path().join("asset.png");
        let too_deep = temp.path().join("a").join("b");
        std::fs::create_dir_all(&too_deep).unwrap();
        std::fs::write(&source, b"a").unwrap();
        let (_stop, active) = crossbeam_channel::bounded(0);
        let before = snapshot(temp.path(), 1, &active).unwrap();
        std::fs::write(&source, b"new version").unwrap();
        std::fs::write(too_deep.join("hidden-from-poll.png"), b"a").unwrap();
        let after = snapshot(temp.path(), 1, &active).unwrap();
        assert!(!after.contains_key(&too_deep.join("hidden-from-poll.png")));
        assert!(poll_changes(&before, &after).paths.contains(&source));
    }
}
