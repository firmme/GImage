use std::collections::VecDeque;
use std::path::{Component, Path};

use super::*;

#[derive(Debug)]
pub(crate) struct ClipboardItem {
    path: PathBuf,
    directory: bool,
}

#[derive(Default)]
pub(super) struct ClipboardPreview {
    active: bool,
    own_write: Option<u64>,
    last_change: Option<u64>,
    jobs: Option<crossbeam_channel::Sender<()>>,
    pending: VecDeque<ClipboardItem>,
}

impl ClipboardPreview {
    fn is_own_write(&self, change: Option<u64>) -> bool {
        change.is_some() && change == self.own_write
    }
}

fn clipboard_change() -> Option<u64> {
    #[cfg(target_os = "macos")]
    return u64::try_from(crate::macos::clipboard_change()).ok();
    #[cfg(windows)]
    {
        let sequence =
            unsafe { windows_sys::Win32::System::DataExchange::GetClipboardSequenceNumber() };
        (sequence != 0).then_some(u64::from(sequence))
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    None
}

fn as_file_path(candidate: &str) -> Option<PathBuf> {
    let url = url::Url::parse(candidate).ok()?;
    if url.query().is_some() || url.fragment().is_some() {
        return None;
    }
    url.to_file_path().ok()
}

fn clipboard_path(candidate: &str) -> Option<PathBuf> {
    let prefix = candidate.get(..6).unwrap_or_default();
    if candidate
        .get(..5)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case("file:"))
    {
        return as_file_path(candidate);
    }
    if prefix.eq_ignore_ascii_case("smb://") {
        #[cfg(target_os = "macos")]
        return crate::macos::mounted_smb_item(candidate);
        #[cfg(windows)]
        return as_file_path(&format!("file://{}", &candidate[6..]));
    }
    #[cfg(target_os = "macos")]
    if let Some(unc) = candidate.strip_prefix(r"\\") {
        return crate::macos::mounted_smb_item(&format!("smb://{}", unc.replace('\\', "/")));
    }
    let path = PathBuf::from(candidate);
    path.is_absolute().then_some(path)
}

fn path_key(path: &Path) -> PathBuf {
    #[cfg(windows)]
    let path = PathBuf::from(display_path(path).replace('/', "\\").to_lowercase());
    #[cfg(windows)]
    let path = path.as_path();
    path.components().collect()
}

fn probe_paths(
    candidates: Vec<String>,
    library_roots: &[PathBuf],
    seen: &mut HashSet<PathBuf>,
    resolved: &mut HashSet<PathBuf>,
    is_remote: impl Fn(&Path) -> bool,
) -> Vec<ClipboardItem> {
    let roots: Vec<_> = library_roots
        .iter()
        .map(|root| (path_key(root), root))
        .collect();
    let mut remote_roots = HashMap::new();
    let mut in_remote_library = |key: &Path| {
        roots.iter().any(|(prefix, root)| {
            key.starts_with(prefix) && *remote_roots.entry(root).or_insert_with(|| is_remote(root))
        })
    };
    let mut items = Vec::new();
    for path in candidates
        .iter()
        .filter_map(|candidate| clipboard_path(candidate))
    {
        if path
            .components()
            .any(|component| component == Component::ParentDir)
        {
            continue;
        }
        let key = path_key(&path);
        if seen.contains(&key) || !in_remote_library(&key) {
            continue;
        }
        seen.insert(key);
        let Ok(path) = path.canonicalize() else {
            continue;
        };
        let canonical = path_key(&path);
        if !in_remote_library(&canonical) || !resolved.insert(canonical) {
            continue;
        }
        let Ok(meta) = path.metadata() else { continue };
        let directory = meta.is_dir();
        if directory || (meta.is_file() && ImageFormat::from_media_path(&path).is_some()) {
            items.push(ClipboardItem { path, directory });
        }
    }
    items
}

// Clipboard contents and remote volume latency are outside our control.
const MAX_PATHS: usize = 128;
const MAX_PATH_BYTES: usize = 4096;

fn read_candidates() -> Vec<String> {
    let Ok(mut clipboard) = arboard::Clipboard::new() else {
        return Vec::new();
    };
    let mut paths: Vec<_> = clipboard
        .get()
        .file_list()
        .unwrap_or_default()
        .into_iter()
        .take(MAX_PATHS)
        .map(|path| display_path(&path))
        .filter(|path| path.len() <= MAX_PATH_BYTES)
        .collect();
    if paths.len() < MAX_PATHS && let Ok(text) = clipboard.get_text()
        && text.len() <= MAX_PATHS * MAX_PATH_BYTES
    {
        let remaining = MAX_PATHS - paths.len();
        paths.extend(
            text.lines()
                .map(|line| {
                    let line = line.trim();
                    line.strip_prefix('"')
                        .and_then(|line| line.strip_suffix('"'))
                        .unwrap_or(line)
                })
                .filter(|line| {
                    Path::new(line).is_absolute()
                        || line.starts_with(r"\\")
                        || line
                            .get(..5)
                            .is_some_and(|prefix| prefix.eq_ignore_ascii_case("file:"))
                        || line
                            .get(..6)
                            .is_some_and(|prefix| prefix.eq_ignore_ascii_case("smb://"))
                })
                .filter(|line| line.len() <= MAX_PATH_BYTES)
                .take(remaining)
                .map(str::to_owned),
        );
    }
    paths.sort();
    paths.dedup();
    paths
}

impl UiState {
    pub(super) fn record_clipboard_write(&mut self) {
        self.clipboard_preview.own_write = clipboard_change();
    }

    pub(super) fn clear_clipboard_previews(&mut self) {
        self.clipboard_preview.pending.clear();
        self.clipboard_preview.last_change = None;
        self.clipboard_preview.jobs = None;
        self.ui
            .global::<App>()
            .set_clipboard_path_message("".into());
    }

    pub(super) fn clipboard_window_focus(&mut self, active: bool) {
        if self.clipboard_preview.active == active {
            return;
        }
        self.clipboard_preview.active = active;
        if !active || !self.core.settings.read().clipboard_path_previews {
            return;
        }
        self.show_clipboard_path();
        let change = clipboard_change();
        if self.clipboard_preview.is_own_write(change) {
            self.clipboard_preview.last_change = change;
            return;
        }
        if (change.is_some() && change == self.clipboard_preview.last_change)
            || self.core.settings.read().library_roots.is_empty()
        {
            return;
        }
        if self.clipboard_preview.jobs.is_none() {
            let (send, receive) = crossbeam_channel::bounded(1);
            let core = Arc::clone(&self.core);
            let spawned = std::thread::Builder::new()
                .name("gimage-clipboard-preview".into())
                .spawn(move || {
                    let mut previous = Vec::new();
                    let mut seen = HashSet::new();
                    let mut resolved = HashSet::new();
                    while receive.recv().is_ok() {
                        let roots = {
                            let settings = core.settings.read();
                            if !settings.clipboard_path_previews {
                                continue;
                            }
                            settings.library_roots.clone()
                        };
                        if roots.is_empty() {
                            continue;
                        }
                        let candidates = read_candidates();
                        if candidates.is_empty() || candidates == previous {
                            continue;
                        }
                        previous = candidates.clone();
                        if seen.len() >= MAX_PATHS * 8 {
                            seen.clear();
                            resolved.clear();
                        }
                        let items = probe_paths(
                            candidates,
                            &roots,
                            &mut seen,
                            &mut resolved,
                            is_remote_directory,
                        );
                        if !items.is_empty() {
                            core.emit(AppEvent::ClipboardPaths(items));
                        }
                    }
                });
            match spawned {
                Ok(_) => self.clipboard_preview.jobs = Some(send),
                Err(error) => {
                    tracing::warn!(%error, "could not start clipboard path probe");
                    return;
                }
            }
        }
        if let Some(jobs) = &self.clipboard_preview.jobs {
            match jobs.try_send(()) {
                Ok(()) => self.clipboard_preview.last_change = change,
                Err(crossbeam_channel::TrySendError::Full(())) => {}
                Err(crossbeam_channel::TrySendError::Disconnected(())) => {
                    self.clipboard_preview.jobs = None;
                }
            }
        }
    }

    pub(super) fn clipboard_paths_ready(&mut self, items: Vec<ClipboardItem>) {
        {
            let settings = self.core.settings.read();
            if !settings.clipboard_path_previews {
                return;
            }
            // The library may have been removed while a network probe was pending.
            let roots: Vec<_> = settings.library_roots.iter().map(|root| path_key(root)).collect();
            let pending = &mut self.clipboard_preview.pending;
            pending.extend(items.into_iter().filter(|item| {
                let key = path_key(&item.path);
                roots.iter().any(|root| key.starts_with(root))
            }).take(MAX_PATHS.saturating_sub(pending.len())));
        }
        self.show_clipboard_path();
    }

    fn show_clipboard_path(&self) {
        if !self.clipboard_preview.active {
            return;
        }
        let message = self
            .clipboard_preview
            .pending
            .front()
            .map_or_else(String::new, |item| {
                let kind = if item.directory { "目录" } else { "素材" };
                format!("剪贴板中的{kind}「{}」\n点击预览", file_name_of(&item.path))
            });
        self.ui
            .global::<App>()
            .set_clipboard_path_message(message.into());
    }

    pub(super) fn clipboard_path_action(&mut self, open: bool) {
        if open && (self.saving.is_some() || self.pending_confirm.is_some()) {
            return;
        }
        if let Some(item) = self.clipboard_preview.pending.pop_front()
            && open
        {
            if item.directory {
                self.open_folder(item.path);
            } else {
                self.open_image_path(item.path);
            }
        }
        self.show_clipboard_path();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_apps_clipboard_generation_is_ignored() {
        let preview = ClipboardPreview {
            own_write: Some(12),
            ..Default::default()
        };
        assert!(preview.is_own_write(Some(12)));
        assert!(!preview.is_own_write(Some(13)));
        assert!(!preview.is_own_write(None));
    }

    #[cfg(unix)]
    #[test]
    fn clipboard_links_cannot_escape_the_library() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let library = root.join("remote");
        std::fs::create_dir(&library).unwrap();
        let outside = root.join("private.png");
        std::fs::write(&outside, b"fixture").unwrap();
        let link = library.join("link.png");
        std::os::unix::fs::symlink(&outside, &link).unwrap();
        assert!(probe_paths(
            vec![display_path(&link), display_path(&library.join("../private.png"))],
            &[library],
            &mut HashSet::new(),
            &mut HashSet::new(),
            |_| true,
        ).is_empty());
    }

    #[test]
    fn only_existing_remote_library_items_are_returned_once() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let remote = root.join("remote");
        let local = root.join("local");
        std::fs::create_dir(&remote).unwrap();
        std::fs::create_dir(&local).unwrap();
        let directory = remote.join("子目录");
        std::fs::create_dir(&directory).unwrap();
        let image = directory.join("图片.png");
        let missing = remote.join("稍后创建.png");
        let unsupported = remote.join("说明.txt");
        let local_image = local.join("本地.png");
        for path in [&image, &unsupported, &local_image] {
            std::fs::write(path, b"fixture").unwrap();
        }
        let mut seen = HashSet::new();
        let mut resolved = HashSet::new();
        let candidates = vec![
            display_path(&image),
            url::Url::from_file_path(&image).unwrap().into(),
            display_path(&directory),
            display_path(&missing),
            display_path(&local_image),
            display_path(&unsupported),
        ];
        let roots = [remote.clone(), local];
        let items = probe_paths(
            candidates.clone(),
            &roots,
            &mut seen,
            &mut resolved,
            |root| root == remote,
        );
        assert_eq!(items.len(), 2);
        assert_eq!(items[0].path, image);
        assert!(!items[0].directory);
        assert_eq!(items[1].path, directory);
        assert!(items[1].directory);
        std::fs::write(&missing, b"fixture").unwrap();
        assert!(
            probe_paths(candidates, &roots, &mut seen, &mut resolved, |root| root
                == remote)
            .is_empty()
        );
    }
}
