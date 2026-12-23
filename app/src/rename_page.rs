use super::*;
use crate::RenameRow;
use std::time::SystemTime;

#[derive(Clone, Debug)]
pub(crate) struct RenameEntry {
    item: TaskItem,
    name_key: String,
    size: u64,
    created: Option<SystemTime>,
    modified: Option<SystemTime>,
    identity: Option<crate::file_history::FileIdentity>,
}

#[derive(Default)]
pub(super) struct RenameState {
    entries: Arc<Vec<RenameEntry>>,
    session: u64,
    revision: u64,
    pub(super) due: Option<Instant>,
    preview_running: bool,
    preview_config: Option<(RenameOptions, i32, bool)>,
    loads_pending: usize,
    pub(super) waiting_for_scan: Option<i32>,
    order: Vec<usize>,
    preview: Vec<(usize, String)>,
}

impl UiState {
    pub(super) fn load_rename(&mut self) {
        let app = self.ui.global::<App>();
        app.set_rename_selected(-1);
        if let Some(item) = self.workbench_file.take() {
            app.set_rename_scope(3);
            self.queue_rename_load(move || Ok(vec![(item.id, item.path)]));
            return;
        }
        if !self.browser.marked.is_empty() {
            self.load_rename_scope(0);
        } else if self.core.current_session().is_some() {
            self.load_rename_scope(1);
        } else {
            app.set_rename_scope(3);
        }
    }

    pub(super) fn change_rename_scope(&mut self, scope: i32) {
        if self.page != 6 || self.rename.loads_pending > 0 {
            return;
        }
        self.clear_rename_list();
        if scope == 3 {
            self.ui.global::<App>().set_rename_scope(3);
            return;
        }
        self.load_rename_scope(scope);
    }

    fn clear_rename_list(&mut self) {
        self.rename.session += 1;
        self.rename.revision += 1;
        self.rename.due = None;
        self.rename.preview_running = false;
        self.rename.preview_config = None;
        self.rename.waiting_for_scan = None;
        self.rename.entries = Arc::new(Vec::new());
        self.rename.order.clear();
        self.rename.preview.clear();
        let app = self.ui.global::<App>();
        app.set_rename_rows(ModelRc::default());
        app.set_rename_preview_pending(false);
        app.set_rename_error("".into());
        app.set_rename_target_count(0);
        app.set_rename_changed_count(0);
        app.set_rename_selected(-1);
    }

    pub(super) fn load_rename_scope(&mut self, scope: i32) {
        if self.page != 6 {
            return;
        }
        let Some(mut session) = self.core.current_session() else {
            self.ui.global::<App>().set_rename_scope(3);
            return;
        };
        let app = self.ui.global::<App>();
        if app.get_scanning() {
            self.rename.waiting_for_scan = Some(scope);
            app.set_rename_loading(true);
            return;
        }
        self.rename.waiting_for_scan = None;
        app.set_rename_scope(scope);
        let core = Arc::clone(&self.core);
        match scope {
            0 => {
                let mut ids = self.browser.marked.clone();
                if ids.is_empty() {
                    ids.extend(self.browser.selected);
                }
                if ids.is_empty() {
                    return;
                }
                self.queue_rename_load(move || {
                    let catalog = core.read_catalog_for(&session);
                    ids.into_iter()
                        .filter_map(|id| {
                            catalog
                                .get_image(id)
                                .transpose()
                                .map(|result| result.map(|image| (id, image.path)))
                        })
                        .collect::<Result<_, _>>()
                        .map_err(|error| error.to_string())
                });
            }
            1 | 2 => {
                if scope == 2 {
                    session.filter = ImageFilter {
                        max_directory_depth: session.filter.max_directory_depth,
                        excluded_paths: session.filter.excluded_paths,
                        ..ImageFilter::default()
                    };
                }
                self.queue_rename_load(move || {
                    core.read_catalog_for(&session)
                        .conversion_inputs(session.id, &session.sort, &session.filter, None)
                        .map_err(|error| error.to_string())
                });
            }
            _ => {}
        }
    }

    pub(super) fn remove_rename_row(&mut self, row_index: i32) {
        if self.page != 6 || self.rename.loads_pending > 0 || row_index < 0 {
            return;
        }
        let Some(&entry_index) = self.rename.order.get(row_index as usize) else {
            return;
        };
        let entries = Arc::make_mut(&mut self.rename.entries);
        if entry_index >= entries.len() {
            return;
        }
        entries.remove(entry_index);
        let remaining = entries.len();
        let app = self.ui.global::<App>();
        app.set_rename_scope(3);
        app.set_rename_target_count(remaining as i32);
        if remaining == 0 {
            self.rename.order.clear();
            self.rename.preview.clear();
            self.rename.due = None;
            app.set_rename_rows(ModelRc::default());
            app.set_rename_changed_count(0);
            app.set_rename_preview_pending(false);
            app.set_rename_selected(-1);
        } else {
            let next_sel = (row_index as usize).min(remaining - 1) as i32;
            app.set_rename_selected(next_sel);
            self.schedule_rename_preview();
        }
    }

    pub(super) fn reset_rename_rules(&mut self) {
        let app = self.ui.global::<App>();
        app.set_rename_regex(false);
        app.set_rename_numbered(false);
        app.set_rename_find("".into());
        app.set_rename_replace("".into());
        app.set_rename_prefix("".into());
        app.set_rename_suffix("".into());
        app.set_rename_extension("".into());
        app.set_rename_start("1".into());
        app.set_rename_padding(3);
        app.set_rename_error("".into());
        self.schedule_rename_preview();
    }

    pub(super) fn rename_drop_paths(&mut self, paths: Vec<PathBuf>) {
        self.ui.global::<App>().set_rename_scope(3);
        let settings = self.core.settings_snapshot();
        self.queue_rename_load(move || {
            super::drop_files::collect_paths(
                paths,
                settings.include_hidden,
                super::drop_files::PathFilter::Any,
            )
            .map(|paths| paths.into_iter().map(|path| (-1, path)).collect())
        });
    }

    pub(super) fn rename_add_files(&mut self) {
        let app = self.ui.global::<App>();
        if self.page != 6 || app.get_rename_loading() {
            return;
        }
        let mut dialog = rfd::FileDialog::new().set_title("添加要重命名的文件");
        if let Some(session) = self.core.current_session() {
            dialog = dialog.set_directory(session.path);
        }
        if let Some(paths) = dialog.pick_files() {
            app.set_rename_scope(3);
            self.queue_rename_load(move || Ok(paths.into_iter().map(|path| (-1, path)).collect()));
        }
    }

    pub(super) fn rename_open_path(&mut self, path: PathBuf) {
        let include_hidden = self.core.settings.read().include_hidden;
        self.queue_rename_load(move || {
            if path.is_dir() {
                let mut files = Vec::new();
                for entry in std::fs::read_dir(path).map_err(|error| error.to_string())? {
                    let entry = match entry {
                        Ok(entry) => entry,
                        Err(_) => continue,
                    };
                    if !entry.file_type().is_ok_and(|kind| kind.is_file()) {
                        continue;
                    }
                    if !include_hidden
                        && gimage_core::paths::is_hidden_entry(
                            &entry.file_name().to_string_lossy(),
                            entry.metadata().ok().as_ref(),
                        )
                    {
                        continue;
                    }
                    files.push((-1, entry.path()));
                }
                Ok(files)
            } else {
                Ok(vec![(-1, path)])
            }
        });
    }

    fn queue_rename_load(
        &mut self,
        paths: impl FnOnce() -> Result<Vec<(i64, PathBuf)>, String> + Send + 'static,
    ) {
        let token = self.rename.session;
        let core = Arc::clone(&self.core);
        let app = self.ui.global::<App>();
        self.rename.loads_pending += 1;
        app.set_rename_loading(true);
        let started = std::thread::Builder::new()
            .name("gimage-rename-list".into())
            .spawn(move || {
                let entries = paths().and_then(|paths| {
                    let mut loaded = Vec::with_capacity(paths.len());
                    let mut skipped = 0usize;
                    let mut first_error = None;
                    for (id, path) in paths {
                        let read_error =
                            |error| format!("无法读取 {}：{error}", display_path(&path));
                        let resolved = match path.canonicalize().map_err(read_error) {
                            Ok(resolved) => resolved,
                            Err(error) => {
                                skipped += 1;
                                first_error.get_or_insert(error);
                                continue;
                            }
                        };
                        let metadata = match resolved.metadata().map_err(read_error) {
                            Ok(metadata) if metadata.is_file() => metadata,
                            Ok(_) => {
                                skipped += 1;
                                first_error.get_or_insert_with(|| {
                                    format!("所选路径不是文件：{}", display_path(&path))
                                });
                                continue;
                            }
                            Err(error) => {
                                skipped += 1;
                                first_error.get_or_insert(error);
                                continue;
                            }
                        };
                        loaded.push(RenameEntry {
                            name_key: file_name_of(&resolved).to_lowercase(),
                            size: metadata.len(),
                            created: metadata.created().ok(),
                            modified: metadata.modified().ok(),
                            identity: crate::file_history::file_identity(&resolved),
                            item: TaskItem {
                                id,
                                path: resolved,
                                edits: None,
                                rename_target: None,
                            },
                        });
                    }
                    if loaded.is_empty() && skipped > 0 {
                        Err(first_error.unwrap_or_else(|| "无法读取所选文件".into()))
                    } else {
                        Ok((loaded, skipped))
                    }
                });
                core.emit(AppEvent::RenameLoaded { token, entries });
            });
        if let Err(error) = started {
            self.rename_loaded(token, Err(format!("无法读取文件：{error}")));
        }
    }

    pub(super) fn rename_loaded(
        &mut self,
        token: u64,
        entries: Result<(Vec<RenameEntry>, usize), String>,
    ) {
        if self.page != 6 || self.rename.session != token {
            return;
        }
        let app = self.ui.global::<App>();
        self.rename.loads_pending = self.rename.loads_pending.saturating_sub(1);
        app.set_rename_loading(self.rename.loads_pending > 0);
        match entries {
            Ok((entries, skipped)) => {
                let dedup_key = |path: &std::path::Path| -> String {
                    let text = display_path(path);
                    if cfg!(any(windows, target_os = "macos")) {
                        text.to_lowercase()
                    } else {
                        text
                    }
                };
                let mut paths: HashSet<_> = self
                    .rename
                    .entries
                    .iter()
                    .map(|entry| dedup_key(&entry.item.path))
                    .collect();
                let combined = Arc::make_mut(&mut self.rename.entries);
                combined.extend(
                    entries
                        .into_iter()
                        .filter(|entry| paths.insert(dedup_key(&entry.item.path))),
                );
                app.set_rename_target_count(combined.len() as i32);
                if skipped > 0 {
                    self.toast(format!("已跳过 {skipped} 个无法读取的文件"), true);
                }
                self.schedule_rename_preview();
            }
            Err(error) => self.toast(error, true),
        }
    }

    fn rename_options(&self) -> Result<RenameOptions, String> {
        let app = self.ui.global::<App>();
        let numbered = app.get_rename_numbered();
        let start_index = if numbered {
            app.get_rename_start()
                .trim()
                .parse::<u32>()
                .ok()
                .filter(|value| (1..=999_999).contains(value))
                .ok_or("起始序号请输入 1 到 999999 之间的整数")?
        } else {
            1
        };
        Ok(RenameOptions {
            prefix: app.get_rename_prefix().into(),
            suffix: app.get_rename_suffix().into(),
            extension: app.get_rename_extension().into(),
            find: app.get_rename_find().into(),
            replace: app.get_rename_replace().into(),
            start_index,
            padding: app.get_rename_padding().clamp(1, 9) as u8,
            regex: app.get_rename_regex(),
            numbered,
        })
    }

    pub(super) fn schedule_rename_preview(&mut self) {
        if self.page != 6 || self.rename.entries.is_empty() {
            return;
        }
        self.rename.revision += 1;
        self.rename.due = Some(Instant::now() + Duration::from_millis(90));
        self.ui.global::<App>().set_rename_preview_pending(true);
    }

    pub(super) fn tick_rename(&mut self, now: Instant) {
        if self.page != 6
            || self.rename.preview_running
            || !self.rename.due.is_some_and(|at| now >= at)
        {
            return;
        }
        self.rename.due = None;
        let entries = Arc::clone(&self.rename.entries);
        let options = self.rename_options();
        let app = self.ui.global::<App>();
        let key = app.get_rename_sort();
        let descending = app.get_rename_sort_descending();
        self.rename.preview_config = options
            .as_ref()
            .ok()
            .cloned()
            .map(|options| (options, key, descending));
        let (token, revision) = (self.rename.session, self.rename.revision);
        let core = Arc::clone(&self.core);
        let started = std::thread::Builder::new()
            .name("gimage-rename-preview".into())
            .spawn(move || {
                let mut order: Vec<_> = (0..entries.len()).collect();
                order.sort_unstable_by(|&a, &b| {
                    let (a, b) = (&entries[a], &entries[b]);
                    let time =
                        |left: Option<SystemTime>, right: Option<SystemTime>| match (left, right) {
                            (Some(left), Some(right)) => {
                                if descending {
                                    right.cmp(&left)
                                } else {
                                    left.cmp(&right)
                                }
                            }
                            _ => left.is_none().cmp(&right.is_none()),
                        };
                    let direction = |order: std::cmp::Ordering| {
                        if descending { order.reverse() } else { order }
                    };
                    let primary = match key {
                        1 => direction(a.size.cmp(&b.size)),
                        2 => time(a.created, b.created),
                        3 => time(a.modified, b.modified),
                        _ => direction(a.name_key.cmp(&b.name_key)),
                    };
                    primary
                        .then_with(|| a.name_key.cmp(&b.name_key))
                        .then_with(|| a.item.path.cmp(&b.item.path))
                });
                let targets = options.and_then(|options| {
                    actions::plan_rename(order.iter().map(|&index| &entries[index].item), &options)
                });
                core.emit(AppEvent::RenamePreview {
                    token,
                    revision,
                    order,
                    targets,
                });
            });
        self.rename.preview_running = started.is_ok();
        if let Err(error) = started {
            app.set_rename_preview_pending(false);
            app.set_rename_error(format!("无法生成重命名预览：{error}").into());
        }
    }

    pub(super) fn rename_preview_ready(
        &mut self,
        token: u64,
        revision: u64,
        order: Vec<usize>,
        targets: Result<Vec<Option<String>>, String>,
    ) {
        if self.page != 6 || self.rename.session != token {
            return;
        }
        self.rename.preview_running = false;
        if self.rename.revision != revision {
            return;
        }
        let app = self.ui.global::<App>();
        app.set_rename_preview_pending(false);
        self.rename.preview.clear();
        let targets = match targets {
            Ok(targets) => {
                app.set_rename_error("".into());
                targets
            }
            Err(error) => {
                app.set_rename_error(error.into());
                vec![None; order.len()]
            }
        };
        self.rename.order = order.clone();
        let rows: Vec<_> = order
            .into_iter()
            .zip(targets)
            .map(|(index, target)| {
                let path = &self.rename.entries[index].item.path;
                let original = file_name_of(path);
                let changed = target.is_some();
                let result = if let Some(target) = target {
                    self.rename.preview.push((index, target.clone()));
                    target
                } else {
                    original.clone()
                };
                RenameRow {
                    original: original.into(),
                    result: result.into(),
                    changed,
                    path: display_path(path).into(),
                }
            })
            .collect();
        app.set_rename_changed_count(self.rename.preview.len() as i32);
        app.set_rename_rows(ModelRc::new(VecModel::from(rows)));
    }

    pub(super) fn leave_rename_if_open(&mut self) {
        if self.page != 6 {
            return;
        }
        self.rename = RenameState {
            session: self.rename.session + 1,
            ..Default::default()
        };
        let app = self.ui.global::<App>();
        app.set_rename_rows(ModelRc::default());
        app.set_rename_loading(false);
        app.set_rename_preview_pending(false);
        app.set_rename_error("".into());
        app.set_rename_target_count(0);
        app.set_rename_changed_count(0);
        app.set_rename_selected(-1);
        app.set_rename_scope(3);
    }

    pub(super) fn confirm_rename_plan(&mut self) {
        let app = self.ui.global::<App>();
        if self.page != 6
            || self.pending_confirm.is_some()
            || self.rename.due.is_some()
            || app.get_rename_loading()
            || app.get_rename_preview_pending()
            || !app.get_rename_error().is_empty()
        {
            return;
        }
        let Ok(options) = self.rename_options() else {
            return;
        };
        let Some((preview_options, sort, descending)) = &self.rename.preview_config else {
            return;
        };
        if *preview_options != options
            || *sort != app.get_rename_sort()
            || *descending != app.get_rename_sort_descending()
        {
            return;
        }
        let items: Vec<_> = self
            .rename
            .preview
            .iter()
            .map(|(index, name)| {
                let entry = &self.rename.entries[*index];
                let mut item = entry.item.clone();
                item.rename_target = Some(crate::core::RenameTarget {
                    name: name.clone(),
                    identity: entry.identity,
                    version: entry.modified.map(|time| (entry.size, time)),
                });
                item
            })
            .collect();
        if items.is_empty() {
            return;
        }
        let count = items.len();
        self.open_confirm(
            PendingConfirm::Rename(items, options),
            format!("重命名 {count} 个文件？"),
            "将按预览修改磁盘上的文件名。",
            "开始重命名",
            true,
        );
    }
}
