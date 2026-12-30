use super::*;

#[path = "flow.rs"]
mod flow;

pub(super) struct Entry {
    pub meta: ImageMeta,
    pub ratio: Option<f32>,
    pub thumb_px: u32,
    pub thumb: Option<slint::Image>,
    pub state: i32,
    pub error: Option<String>,
    pub row: usize,
    pub col: usize,
}

impl Entry {
    pub(super) fn remember_ratio(&mut self, w: u32, h: u32) -> bool {
        if self.ratio.is_some() || w == 0 || h == 0
            || (self.meta.width.unwrap_or(0) > 0 && self.meta.height.unwrap_or(0) > 0) {
            return false;
        }
        let ratio = w as f32 / h as f32;
        self.ratio = Some(ratio);
        (ratio - 1.).abs() > 0.002
    }

    pub(super) fn has_layout_ratio(&self) -> bool {
        self.ratio.is_some() || self.state == 2 || self.meta.missing
            || (self.meta.width.unwrap_or(0) > 0 && self.meta.height.unwrap_or(0) > 0)
    }
}

pub(super) struct FolderCovers {
    pub(super) path: String,
    pub(super) source_path: PathBuf,
    pub(super) media: i32,
    pub(super) media_bytes: u64,
    pub(super) sources: Vec<gimage_catalog::ScannedFile>,
    pub(super) images: Rc<VecModel<slint::Image>>,
    candidate: usize,
    complete: bool,
}

impl FolderCovers {
    pub(super) fn new(
        source_path: PathBuf,
        media: i32,
        sources: Vec<gimage_catalog::ScannedFile>,
    ) -> Self {
        let count = usize::from(!sources.is_empty());
        Self {
            path: display_path(&source_path),
            source_path,
            media,
            media_bytes: 0,
            sources,
            images: Rc::new(VecModel::from(vec![slint::Image::default(); count])),
            candidate: 0,
            complete: false,
        }
    }

    pub(super) fn clear(&mut self) {
        if self.complete {
            self.images.set_row_data(0, slint::Image::default());
        }
        self.complete = false;
        self.candidate = 0;
    }
}

pub(super) struct PreviewState {
    pub(super) seq: u64,
    pub(super) id: i64,
    pub(super) width: u32,
    pub(super) height: u32,
    pub(super) detail_requested: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum SelectionMode {
    Replace,
    Add,
    Toggle,
    Range,
    Context,
}

impl SelectionMode {
    pub(super) fn card(value: i32) -> Self {
        match value {
            1 | 3 => Self::Toggle,
            2 => Self::Range,
            4 => Self::Context,
            _ => Self::Replace,
        }
    }

    pub(super) fn frame(value: i32) -> Self {
        match value {
            1 => Self::Add,
            2 => Self::Toggle,
            _ => Self::Replace,
        }
    }
}

#[derive(Clone, PartialEq, Eq)]
pub(super) enum GridItem {
    Folder(String),
    Asset(i64),
}

#[derive(Clone, Copy, Default)]
struct DirectoryScroll {
    files: f32,
    folders: f32,
    loaded: u32,
}

pub(super) struct BrowserState {
    directory_scroll: std::collections::VecDeque<((String, i32), DirectoryScroll)>,
    restore_file_scroll: Option<f32>,
    restore_folder_scroll: Option<f32>,
    pub(super) scroll_restore_due: Option<Instant>,
    pub(super) rows: Rc<VecModel<GridRow>>,
    pub(super) subasset_rows: Rc<VecModel<GridRow>>,
    pub(super) visible_subassets: Range<usize>,
    pub(super) main_count: usize,
    pub(super) subassets_initialized: bool,
    pub(super) folder_covers: Vec<FolderCovers>,
    pub(super) child_folder_model: Rc<VecModel<ChildFolder>>,
    pub(super) folder_order_revision: u64,
    pub(super) visible_folders: Range<usize>,
    pub(super) format_model: Rc<VecModel<FormatChip>>,
    extensions: Vec<String>,
    pub(super) entries: Vec<Entry>,
    pub(super) entry_by_id: HashMap<i64, usize>,
    pub(super) total: u64,
    pub(super) loaded: u32,
    pub(super) loading_more: bool,
    pub(super) pending_keyboard_end: Option<(u64, bool)>,
    pub(super) columns: usize,
    rows_columns: usize,
    rows_folders: usize,
    pub(super) flow: flow::Flow,
    pub(super) visible_rows: Range<usize>,
    pub(super) selected: Option<i64>,
    selected_index: Option<usize>,
    details_request: Option<(u64, ImageMeta)>,
    // Cached only for the matching details request; cleared on path/version changes.
    details_video_dimensions: Option<(u32, u32)>,
    details_active: bool,
    details_tx: Option<crossbeam_channel::Sender<(u64, PathBuf, bool)>>,
    pub(super) marked: HashSet<i64>,
    pub(super) marked_folders: HashSet<String>,
    pub(super) mark_request: u64,
    pub(super) selection_anchor: Option<GridItem>,
    pub(super) refreshed_flow_anchor: Option<(u64, (GridItem, f32))>,
    pub(super) sort: SortSpec,
    pub(super) filter: ImageFilter,
    pub(super) preview: PreviewState,
    pub(super) preview_items: Rc<VecModel<ImageCell>>,
    pub(super) pending_reload: Option<Instant>,
    pub(super) reload_after_scan: bool,
    pub(super) query_pending: bool,
    pub(super) pending_columns: Option<Instant>,
}

impl BrowserState {
    pub(super) fn new(sort: SortSpec) -> Self {
        Self {
            directory_scroll: Default::default(),
            restore_file_scroll: None,
            restore_folder_scroll: None,
            scroll_restore_due: None,
            rows: Rc::new(VecModel::from(Vec::<GridRow>::new())),
            subasset_rows: Rc::new(VecModel::default()),
            visible_subassets: 0..0,
            main_count: 0,
            subassets_initialized: false,
            folder_covers: Vec::new(),
            child_folder_model: Rc::new(VecModel::default()),
            folder_order_revision: 0,
            visible_folders: 0..0,
            format_model: Rc::new(VecModel::from(Vec::<FormatChip>::new())),
            extensions: Vec::new(),
            entries: Vec::new(),
            entry_by_id: HashMap::new(),
            total: 0,
            loaded: 0,
            loading_more: false,
            pending_keyboard_end: None,
            columns: 4,
            rows_columns: 4,
            rows_folders: 0,
            flow: flow::Flow::default(),
            visible_rows: 0..0,
            selected: None,
            selected_index: None,
            details_request: None,
            details_video_dimensions: None,
            details_active: false,
            details_tx: None,
            marked: HashSet::new(),
            marked_folders: HashSet::new(),
            mark_request: 0,
            selection_anchor: None,
            refreshed_flow_anchor: None,
            sort,
            filter: ImageFilter::default(),
            preview: PreviewState {
                seq: 0,
                id: -1,
                width: 0,
                height: 0,
                detail_requested: false,
            },
            preview_items: Rc::new(VecModel::default()),
            pending_reload: None,
            reload_after_scan: false,
            query_pending: false,
            pending_columns: None,
        }
    }
}

impl UiState {
    pub(super) fn show_directory_stats(
        &self,
        stats: Result<crate::events::DirectoryStats, String>,
    ) {
        let app = self.ui.global::<App>();
        let mut rows = Vec::new();
        let mut slices = Vec::new();
        let summary = match stats {
            Ok(stats) => {
                let mut entries = Vec::new();
                let mut other = (0, 0);
                for (index, (name, count, bytes)) in stats.types.into_iter().enumerate() {
                    let tint = slint::Color::from_hsva(
                        (212.0 + index as f32 * 137.508) % 360.0, 0.54, 0.91, 1.0,
                    );
                    rows.push(crate::DirectoryType {
                        name: name.as_str().into(),
                        count: count.to_string().into(),
                        size: size_text(bytes).into(),
                        tint,
                    });
                    if count.saturating_mul(100) < stats.files {
                        other.0 += count;
                        other.1 += bytes;
                    } else {
                        entries.push((name, count, bytes, tint));
                    }
                }
                if other.0 > 0 {
                    entries.push(("其它".into(), other.0, other.1, slint::Color::from_rgb_u8(139, 148, 163)));
                }
                let mut start = 0;
                for (name, count, bytes, tint) in entries {
                    let end = start + count;
                    let fraction = count as f64 / stats.files as f64;
                    let direction = |offset: u64| {
                        let angle = std::f64::consts::TAU * (offset as f64 / stats.files as f64);
                        (angle.sin(), -angle.cos())
                    };
                    let (sx, sy) = direction(start);
                    let (ex, ey) = direction(end);
                    let wedge = if count == stats.files {
                        "M 50 2 A 48 48 0 1 1 50 98 A 48 48 0 1 1 50 2 Z".into()
                    } else {
                        let (x1, y1) = (50.0 + 48.0 * sx, 50.0 + 48.0 * sy);
                        let (x2, y2) = (50.0 + 48.0 * ex, 50.0 + 48.0 * ey);
                        let large = i32::from(fraction > 0.5);
                        format!("M 50 50 L {x1} {y1} A 48 48 0 {large} 1 {x2} {y2} Z")
                    };
                    let percent = fraction * 100.0;
                    let percent = if percent < 0.01 { "<0.01%".into() } else { format!("{percent:.2}%") };
                    slices.push(crate::DirectorySlice {
                        label: name.into(),
                        detail: format!("{count} 个 · {} · {percent}", size_text(bytes)).into(),
                        tint,
                        wedge: wedge.into(),
                        start_angle: (360.0 * start as f64 / stats.files as f64) as f32,
                        end_angle: (360.0 * end as f64 / stats.files as f64) as f32,
                    });
                    start = end;
                }
                crate::DirectoryStats {
                    ready: true,
                    directories: stats.directories.to_string().into(),
                    files: stats.files.to_string().into(),
                    size: size_text(stats.bytes).into(),
                    message: if stats.partial { "部分项目无法读取".into() } else { Default::default() },
                }
            }
            Err(message) => crate::DirectoryStats { message: message.into(), ..Default::default() },
        };
        app.set_directory_stats(summary);
        app.set_directory_types(ModelRc::new(VecModel::from(rows)));
        app.set_directory_slices(ModelRc::new(VecModel::from(slices)));
    }

    fn cell_for(&self, entry: &Entry) -> ImageCell {
        let settings = self.core.settings.read();
        self.cell_for_with_hidden(entry, &settings.hidden_assets)
    }

    fn cell_for_with_hidden(
        &self,
        entry: &Entry,
        hidden_assets: &std::collections::BTreeSet<PathBuf>,
    ) -> ImageCell {
        ImageCell {
            id: entry.meta.id as i32,
            name: file_name_of(&entry.meta.path).into(),
            marked: self.browser.marked.contains(&entry.meta.id),
            thumb: entry.thumb.clone().unwrap_or_default(),
            state: entry.state,
            favorite: entry.meta.favorite,
            video: entry.meta.format.is_video(),
            hidden: hidden_assets.contains(&entry.meta.path),
        }
    }

    fn directory_scroll_key(&self, path: &std::path::Path) -> (String, i32) {
        let path = display_path(path);
        let path = if cfg!(windows) { path.to_lowercase() } else { path };
        (path, self.ui.global::<App>().get_browser_layout())
    }

    pub(super) fn remember_directory_scroll(&mut self) {
        let Some(session) = self.core.current_session().filter(|s| s.temporary_catalog.is_none()) else { return; };
        let app = self.ui.global::<App>();
        if session.generation != self.generation || app.get_search_active() { return; }
        let key = self.directory_scroll_key(&session.path);
        let mut saved = self.browser.directory_scroll.iter().find(|(k, _)| k == &key)
            .map(|(_, saved)| *saved).unwrap_or_default();
        let file_offset = (-app.get_file_grid_scroll()).max(0.);
        let folder_offset = (-app.get_child_scroll()).max(0.);
        if (self.browser.restore_file_scroll.is_none() || file_offset > 0.) && !self.browser.entries.is_empty() {
            saved.files = file_offset;
            saved.loaded = self.browser.loaded;
        }
        if (self.browser.restore_folder_scroll.is_none() || folder_offset > 0.)
            && !self.browser.folder_covers.is_empty() && app.get_file_grid_prefix() == 0 {
            saved.folders = folder_offset;
        }
        self.browser.directory_scroll.retain(|(k, _)| k != &key);
        self.browser.directory_scroll.push_back((key, saved));
        if self.browser.directory_scroll.len() > 96 { self.browser.directory_scroll.pop_front(); }
    }

    pub(super) fn begin_directory_scroll(&mut self, path: Option<&std::path::Path>) -> u32 {
        self.remember_directory_scroll();
        let saved = path.map(|path| self.directory_scroll_key(path)).and_then(|key|
            self.browser.directory_scroll.iter().find(|(k, _)| k == &key).map(|(_, saved)| *saved)
        ).unwrap_or_default();
        let app = self.ui.global::<App>();
        app.set_browser_visit(app.get_browser_visit().wrapping_add(1));
        app.set_reveal_grid_index(-1);
        app.set_reveal_folder_index(-1);
        app.set_reveal_top(0.);
        app.set_reveal_height(0.);
        self.browser.visible_rows = 0..0;
        self.browser.visible_folders = 0..0;
        self.restore_scroll_offset(false, 0.);
        self.restore_scroll_offset(true, 0.);
        self.browser.scroll_restore_due = None;
        self.browser.restore_file_scroll = (saved.files > 0.).then_some(saved.files);
        self.browser.restore_folder_scroll = (saved.folders > 0.).then_some(saved.folders);
        saved.loaded
    }

    pub(super) fn restore_scroll_offset(&self, folder: bool, offset: f32) {
        let app = self.ui.global::<App>();
        if folder {
            app.set_child_scroll(-offset);
            app.set_folder_restore_offset(offset);
            app.set_folder_restore_serial(app.get_folder_restore_serial().wrapping_add(1));
        } else {
            app.set_file_grid_scroll(-offset);
            app.set_file_restore_offset(offset);
            app.set_file_restore_serial(app.get_file_restore_serial().wrapping_add(1));
        }
    }

    pub(super) fn queue_directory_scroll_restore(&mut self) {
        if self.browser.scroll_restore_due.is_none()
            && ((self.browser.restore_file_scroll.is_some() && !self.browser.entries.is_empty())
                || (self.browser.restore_folder_scroll.is_some() && !self.browser.folder_covers.is_empty())) {
            // Model arrival can mount a new ScrollView. Apply after it has
            // measured the first page, and not to the previous view instance.
            self.browser.scroll_restore_due = Some(Instant::now() + Duration::from_millis(40));
        }
    }

    pub(super) fn finish_directory_scroll_restore(&mut self, now: Instant) {
        if self.page != 0 || !self.browser.scroll_restore_due.is_some_and(|due| now >= due) { return; }
        self.browser.scroll_restore_due = None;
        let prefix = self.ui.global::<App>().get_file_grid_prefix();
        if !self.browser.folder_covers.is_empty() && prefix == 0
            && let Some(offset) = self.browser.restore_folder_scroll.take() {
            if self.ui.global::<App>().get_child_scroll() >= 0. {
                self.restore_scroll_offset(true, offset);
            }
        } else if prefix > 0 {
            self.browser.restore_folder_scroll = None;
        }
        if !self.browser.entries.is_empty()
            && let Some(offset) = self.browser.restore_file_scroll.take()
            && self.ui.global::<App>().get_file_grid_scroll() >= 0.
        {
            self.restore_scroll_offset(false, offset);
        }
        self.request_visible_thumbnails();
    }

    pub(super) fn rebuild_rows(&mut self) { self.rebuild_rows_inner(false); }

    pub(super) fn rebuild_rows_preserving_flow(&mut self) { self.rebuild_rows_inner(true); }

    pub(super) fn split_active(&self) -> bool {
        let app = self.ui.global::<App>();
        app.get_split_subassets() && !app.get_search_active()
    }

    pub(super) fn main_entry_len(&self) -> usize {
        if self.split_active() { self.browser.main_count.min(self.browser.entries.len()) }
        else { self.browser.entries.len() }
    }

    fn rebuild_rows_inner(&mut self, preserve_flow: bool) {
        let columns = self.browser.columns.max(1);
        let app = self.ui.global::<App>();
        let folder_count = if self.browser.entries.is_empty() || app.get_show_descendants() || app.get_search_active() {
            0
        } else {
            app.get_child_folders().row_count()
        };
        let split = self.split_active();
        let main_count = if split {
            self.core.current_session().map(|session| self.browser.entries.partition_point(|entry| entry.meta.path.parent() == Some(session.path.as_path()))).unwrap_or(self.browser.entries.len())
        } else { self.browser.entries.len() };
        self.browser.main_count = main_count;
        app.set_main_asset_count(main_count.min(i32::MAX as usize) as i32);
        let main_rows = (main_count + folder_count).div_ceil(columns);
        let is_flow = app.get_browser_layout() != 0;
        self.browser.selected_index = None;
        self.browser.entry_by_id.clear();
        self.browser.entry_by_id.reserve(self.browser.entries.len());
        for (index, entry) in self.browser.entries.iter_mut().enumerate() {
            self.browser.entry_by_id.insert(entry.meta.id, index);
            if self.browser.selected == Some(entry.meta.id) {
                self.browser.selected_index = Some(index);
            }
            if split && index >= main_count {
                let slot = index - main_count;
                entry.row = main_rows + slot / columns;
                entry.col = slot % columns;
            } else {
                let slot = index + folder_count;
                entry.row = slot / columns;
                entry.col = slot % columns - folder_count.saturating_sub(entry.row * columns);
            }
            if self.browser.selected != Some(entry.meta.id)
                && (if split && index >= main_count {
                    app.get_child_assets_collapsed() || !self.browser.visible_subassets.contains(&(entry.row - main_rows))
                } else if is_flow {
                    self.browser.flow.resident.binary_search(&index).is_err()
                } else { !self.browser.visible_rows.contains(&entry.row) })
                && entry.thumb.take().is_some() {
                entry.state = 0;
            }
        }
        let hidden_assets = self.core.settings.read().hidden_assets.clone();
        let mut rows = Vec::with_capacity(main_rows);
        for row in 0..main_rows {
            let start = (row * columns).saturating_sub(folder_count);
            let end = ((row + 1) * columns)
                .saturating_sub(folder_count)
                .min(main_count);
            let cells: Vec<ImageCell> = self.browser.entries[start..end]
                .iter()
                .map(|entry| self.cell_for_with_hidden(entry, &hidden_assets))
                .collect();
            rows.push(GridRow {
                cells: ModelRc::new(VecModel::from(cells)),
            });
        }
        self.browser.rows_columns = columns;
        self.browser.rows_folders = folder_count;
        self.browser.rows.set_vec(rows);
        let child_rows: Vec<_> = self.browser.entries[main_count..].chunks(columns).map(|entries| {
            let cells = entries.iter().map(|entry| self.cell_for_with_hidden(entry, &hidden_assets)).collect::<Vec<_>>();
            GridRow { cells: ModelRc::new(VecModel::from(cells)) }
        }).collect();
        self.browser.subasset_rows.set_vec(child_rows);
        app.set_file_grid_prefix(folder_count as i32);
        if preserve_flow && is_flow && self.flow_geometry_matches() && !self.browser.flow.resident.is_empty() {
            // Metadata may improve unmounted cards, but reloading the same
            // ordered files never changes already displayed rectangles.
            self.browser.flow.defer_reflow(self.browser.flow.resident.last().copied().unwrap_or(0) + 1);
            self.request_visible_thumbnails();
        } else { self.rebuild_flow(); }
    }

    // Preserve existing row models; only the partial last row and new rows change.
    pub(super) fn append_rows(&mut self, offset: usize) {
        let app = self.ui.global::<App>();
        let columns = self.browser.columns.max(1);
        let folders = app.get_file_grid_prefix() as usize;
        let first_row = (offset + folders) / columns;
        if offset == 0 || first_row > self.browser.rows.row_count()
            || self.browser.rows_columns != columns || self.browser.rows_folders != folders {
            self.rebuild_rows();
            return;
        }
        for (index, entry) in self.browser.entries.iter_mut().enumerate().skip(offset) {
            let slot = index + folders;
            entry.row = slot / columns;
            entry.col = slot % columns - folders.saturating_sub(entry.row * columns);
            self.browser.entry_by_id.insert(entry.meta.id, index);
            if self.browser.selected == Some(entry.meta.id) { self.browser.selected_index = Some(index); }
        }
        let hidden = self.core.settings.read().hidden_assets.clone();
        for row in first_row..(self.browser.entries.len() + folders).div_ceil(columns) {
            let start = (row * columns).saturating_sub(folders);
            let end = ((row + 1) * columns).saturating_sub(folders).min(self.browser.entries.len());
            let cells = self.browser.entries[start..end].iter()
                .map(|entry| self.cell_for_with_hidden(entry, &hidden)).collect::<Vec<_>>();
            let item = GridRow { cells: ModelRc::new(VecModel::from(cells)) };
            if row < self.browser.rows.row_count() { self.browser.rows.set_row_data(row, item); }
            else { self.browser.rows.push(item); }
        }
        if app.get_browser_layout() != 0 { self.append_flow(offset); }
        else { self.request_visible_thumbnails(); }
    }

    fn asset_row(&self, row: usize) -> Option<GridRow> {
        if row < self.browser.rows.row_count() { self.browser.rows.row_data(row) }
        else { self.browser.subasset_rows.row_data(row - self.browser.rows.row_count()) }
    }

    pub(super) fn refresh_row(&mut self, entry_index: usize) {
        if let Some(entry) = self.browser.entries.get(entry_index)
            && let Some(row) = self.asset_row(entry.row)
        {
            row.cells.set_row_data(entry.col, self.cell_for(entry));
        }
    }

    fn collect_folder_covers(&mut self, requests: &mut Vec<(ThumbRequest, ThumbTarget)>) {
        if self.ui.global::<App>().get_search_active() { return; }
        let len = self.browser.folder_covers.len();
        let range = match &self.browser.visible_folders {
            range if *range == (0..0) || range.start > len => 0..len.min(24),
            range => range.start.min(len)..range.end.min(len),
        };
        let px = self.core.settings.read().thumbnail_px;
        let cache_epoch = self.core.cache.epoch();
        for folder in &mut self.browser.folder_covers[range] {
            if folder.complete { continue; }
            let Some(source) = folder.sources.get(folder.candidate) else { continue };
            let key = gimage_cache::ThumbKey::for_path(
                &source.path, source.size_bytes, source.modified_ns, px,
            );
            if let Some(image) = self.core.cache.get_memory(&key) {
                folder.complete = true;
                folder.images.set_row_data(0, to_slint_image(&image));
                continue;
            }
            requests.push((ThumbRequest {
                generation: self.generation,
                cache_epoch,
                path: source.path.clone(),
                size_bytes: source.size_bytes,
                mtime_ns: source.modified_ns,
                px,
            }, ThumbTarget::Folder { path: folder.path.clone(), slot: folder.candidate }));
        }
    }

    pub(super) fn sort_folder_cards(&mut self, parent: &std::path::Path, sort: SortSpec) {
        if self.core.current_session().is_none_or(|session| session.path != parent) {
            return;
        }
        self.browser.folder_order_revision = self.browser.folder_order_revision.wrapping_add(1);
        let revision = self.browser.folder_order_revision;
        let mut paths: Vec<_> = self.browser.folder_covers.iter().map(|cover| (cover.source_path.clone(), cover.media_bytes)).collect();
        if paths.len() < 2 {
            return;
        }
        let parent = parent.to_owned();
        let core = Arc::clone(&self.core);
        if let Err(error) = std::thread::Builder::new().name("gimage-folder-sort".into()).spawn(move || {
            crate::util::sort_browser_folders(&mut paths, &sort, |(path, bytes)| (path, *bytes));
            core.emit(AppEvent::FolderCardOrder { revision, parent, paths: paths.into_iter().map(|(path, _)| path).collect() });
        }) {
            self.toast(format!("无法排序文件夹：{error}"), true);
        }
    }

    pub(super) fn finish_folder_card_sort(&mut self, revision: u64, parent: &std::path::Path, paths: Vec<PathBuf>) {
        if revision != self.browser.folder_order_revision
            || self.core.current_session().is_none_or(|session| session.path != parent)
            || paths.len() != self.browser.folder_covers.len()
            || paths.iter().eq(self.browser.folder_covers.iter().map(|cover| &cover.source_path))
        {
            return;
        }
        let original: HashMap<_, _> = self.browser.folder_covers.iter().enumerate()
            .map(|(index, folder)| (folder.source_path.clone(), index)).collect();
        let Some(indices) = paths.iter().map(|path| original.get(path).copied()).collect::<Option<Vec<_>>>() else {
            return;
        };
        let mut old: Vec<_> = std::mem::take(&mut self.browser.folder_covers).into_iter().map(Some).collect();
        let rows: Vec<_> = indices.into_iter().enumerate().filter_map(|(index, previous)| {
            let mut cover = old[previous].take()?;
            if !self.browser.visible_folders.contains(&index) {
                cover.clear();
            }
            self.browser.folder_covers.push(cover);
            self.browser.child_folder_model.row_data(previous)
        }).collect();
        self.browser.child_folder_model.set_vec(rows);
        self.request_visible_thumbnails();
    }

    pub(super) fn update_folder_card_preferences(&self) {
        let settings = self.core.settings_snapshot();
        for (index, folder) in self.browser.folder_covers.iter().enumerate() {
            if let Some(mut row) = self.browser.child_folder_model.row_data(index) {
                let color = i32::from(settings.folder_colors.get(&folder.source_path).copied().unwrap_or(0));
                let pinned = settings.pinned_folders.contains(&folder.source_path);
                if row.color_index != color || row.pinned != pinned {
                    row.color_index = color;
                    row.pinned = pinned;
                    self.browser.child_folder_model.set_row_data(index, row);
                }
            }
        }
    }

    pub(super) fn refresh_after_changes(&mut self, changes: FolderChanges) {
        self.invalidate_library_tree(changes);
        self.reload_view();
    }

    pub(super) fn refresh_after_rename(&mut self, moves: &[(PathBuf, PathBuf)], changes: FolderChanges, preview_moved: bool) {
        let remap = |path: &std::path::Path| {
            moves.iter().fold(path.to_owned(), |path, (old, new)| {
                library::remap_under(&path, old, new).unwrap_or(path)
            })
        };
        let remap_display = |path: &str| {
            if path.is_empty() { return String::new(); }
            for (old, new) in moves {
                if let Some(path) = library::remap_under(path.as_ref(), display_path(old).as_ref(), display_path(new).as_ref()) {
                    return display_path(&path);
                }
            }
            path.to_owned()
        };
        for entry in &mut self.browser.entries {
            let path = remap(&entry.meta.path);
            if path == entry.meta.path { continue; }
            if path.extension() != entry.meta.path.extension()
                && let Some(format) = ImageFormat::from_media_path(&path)
            {
                entry.meta.format = format;
            }
            entry.meta.file_name = file_name_of(&path);
            entry.meta.dir = path.parent().unwrap_or(&path).to_owned();
            entry.meta.path = path;
        }
        for cover in &mut self.browser.folder_covers {
            cover.source_path = remap(&cover.source_path);
            cover.path = display_path(&cover.source_path);
            for source in &mut cover.sources {
                source.path = remap(&source.path);
            }
        }
        self.browser.folder_order_revision = self.browser.folder_order_revision.wrapping_add(1);
        let app = self.ui.global::<App>();
        for (index, mut folder) in app.get_child_folders().iter().enumerate() {
            let path = remap_display(folder.path.as_str());
            if folder.path != path {
                folder.name = actions::folder_display_name(path.as_ref()).into();
                folder.path = path.into();
                self.browser.child_folder_model.set_row_data(index, folder);
            }
        }
        self.browser.marked_folders = self.browser.marked_folders.iter().map(|path| remap_display(path)).collect();
        if let Some(GridItem::Folder(path)) = &mut self.browser.selection_anchor {
            *path = remap_display(path);
        }
        app.set_selected_child_folder(remap_display(app.get_selected_child_folder().as_str()).into());
        app.set_child_folder_scope(remap_display(app.get_child_folder_scope().as_str()).into());
        self.browser.filter.directory_prefix = self.browser.filter.directory_prefix.as_deref().map(remap);
        if let Some(mut session) = self.core.current_session() {
            let path = remap(&session.path);
            if path != session.path {
                app.set_folder_name(actions::folder_display_name(&path).into());
                app.set_folder_path(display_path(&path).into());
                session.path = path;
                self.core.set_session(Some(session));
                self.sync_navigation();
            }
        }
        self.invalidate_library_tree(changes);
        self.reload_view_with_policy(false);
        self.rebuild_rows();
        if preview_moved {
            self.show_current_history_preview();
        } else if self.page == 0 && let Some(id) = self.browser.selected {
            self.select(id);
        }
    }

    pub(super) fn set_folder_viewport(&mut self, visible: Range<usize>) {
        if self.browser.visible_folders == visible {
            return;
        }
        let previous = std::mem::replace(&mut self.browser.visible_folders, visible);
        for index in previous {
            if !self.browser.visible_folders.contains(&index)
                && let Some(folder) = self.browser.folder_covers.get_mut(index)
            {
                folder.clear();
            }
        }
        self.request_visible_thumbnails();
    }

    pub(super) fn finish_folder_cover(
        &mut self,
        path: &str,
        slot: usize,
        image: Option<&gimage_core::RgbaImage>,
    ) {
        if let Some(folder) = self
            .browser
            .folder_covers
            .iter_mut()
            .find(|folder| folder.path == path)
            && folder.candidate == slot && !folder.complete
        {
            if let Some(image) = image {
                folder.complete = true;
                folder.images.set_row_data(0, to_slint_image(image));
            } else {
                folder.candidate += 1;
                if folder.candidate < folder.sources.len() {
                    self.request_visible_thumbnails();
                }
            }
        }
    }

    pub(super) fn reset_thumbnails(&mut self) {
        self.browser.preview_items.set_vec(Vec::new());
        if self.page == 1 {
            self.refresh_preview_items();
        }
        for folder in &mut self.browser.folder_covers {
            folder.clear();
        }
        for entry in &mut self.browser.entries {
            entry.thumb = None;
            entry.state = 0;
            entry.error = None;
        }
        self.rebuild_rows();
        self.app().set_sel_thumb(slint::Image::default());
    }

    pub(super) fn entry_index(&self, id: i64) -> Option<usize> {
        if let Some(&index) = self.browser.entry_by_id.get(&id)
            && self.browser.entries.get(index).is_some_and(|entry| entry.meta.id == id)
        {
            return Some(index);
        }
        self.browser
            .entries
            .iter()
            .position(|entry| entry.meta.id == id)
    }

    fn collect_thumbnail(&mut self, index: usize, prefetch: bool, requests: &mut Vec<(ThumbRequest, ThumbTarget)>) {
        let base = self.core.settings.read().thumbnail_px;
        let app = self.ui.global::<App>();
        let px = if !prefetch && app.get_card_size_level() > 8 {
            let edge = self.browser.flow.edge(index + app.get_file_grid_prefix() as usize)
                .unwrap_or_else(|| app.get_file_card_width().max(app.get_card_size()));
            let physical = edge * self.ui.window().scale_factor();
            crate::thumbnails::DISPLAY_EDGES.into_iter()
                .find(|&size| size as f32 >= physical).unwrap_or(1536).max(base)
        } else {
            base
        };
        let entry = &mut self.browser.entries[index];
        if entry.state == 2 || entry.meta.missing || (entry.thumb.is_some() && entry.thumb_px >= px) {
            return;
        }
        let meta = &entry.meta;
        let key = gimage_cache::ThumbKey::for_path(&meta.path, meta.size_bytes, meta.modified_ns, px);
        let cached = self.core.cache.get_memory(&key).map(|image| (px, image)).or_else(|| {
            if px == base || entry.thumb.is_some() { return None; }
            let mut fallback = key.clone();
            crate::thumbnails::fallback_edges(px, base).find_map(|edge| {
                fallback.max_edge = edge;
                self.core.cache.get_memory(&fallback).map(|image| (edge, image))
            })
        });
        if let Some((quality, image)) = cached {
            if entry.remember_ratio(image.width(), image.height()) && self.ui.global::<App>().get_browser_layout() != 0 {
                self.browser.flow.defer_reflow(index);
            }
            if !prefetch || (app.get_browser_layout() != 0 && self.browser.flow.resident.binary_search(&index).is_ok()) {
                let image = to_slint_image(&image);
                if self.browser.selected == Some(entry.meta.id) {
                    self.ui.global::<App>().set_sel_thumb(image.clone());
                }
                entry.thumb_px = quality;
                entry.thumb = Some(image);
                entry.state = 1;
                entry.error = None;
                self.refresh_row(index);
            }
            if quality == px { return; }
        }
        let meta = &self.browser.entries[index].meta;
        requests.push((ThumbRequest {
            generation: self.generation,
            cache_epoch: self.core.cache.epoch(),
            path: meta.path.clone(),
            size_bytes: meta.size_bytes,
            mtime_ns: meta.modified_ns,
            px,
        }, ThumbTarget::Asset { id: meta.id, index }));
    }

    pub(super) fn thumbnail_visible(&self, index: usize) -> bool {
        if self.split_active() && index >= self.main_entry_len() {
            let app = self.ui.global::<App>();
            return !app.get_child_assets_collapsed() && self.browser.visible_subassets.contains(&(self.browser.entries[index].row - self.browser.rows.row_count()));
        }
        if self.ui.global::<App>().get_browser_layout() != 0 {
            self.browser.flow.resident.binary_search(&index).is_ok() || self.browser.flow.visible.binary_search(&index).is_ok()
        } else {
            self.thumbnail_rows().contains(&self.browser.entries[index].row)
        }
    }

    pub(super) fn thumbnail_rows(&self) -> Range<usize> {
        let rows = &self.browser.visible_rows;
        if rows.is_empty() || rows.start >= self.browser.rows.row_count() { 0..4 } else { rows.clone() }
    }

    pub(super) fn request_visible_thumbnails(&mut self) {
        if self.page != 0 { return; }
        let rows = self.thumbnail_rows();
        let selected = self.browser.selected_index.filter(|&index| {
            self.browser.entries.get(index).is_some_and(|e| Some(e.meta.id) == self.browser.selected)
        });
        let mut requests = Vec::new();
        if let Some(index) = selected {
            self.collect_thumbnail(index, false, &mut requests);
        }
        if self.split_active() && !self.ui.global::<App>().get_child_assets_collapsed() {
            let columns = self.browser.columns.max(1);
            let start = (self.main_entry_len() + self.browser.visible_subassets.start * columns).min(self.browser.entries.len());
            let end = (self.main_entry_len() + self.browser.visible_subassets.end * columns).min(self.browser.entries.len());
            for index in start..end {
                if Some(index) != selected { self.collect_thumbnail(index, false, &mut requests); }
            }
        }
        if self.ui.global::<App>().get_browser_layout() != 0 {
            for index in self.browser.flow.visible.clone() {
                if Some(index) != selected { self.collect_thumbnail(index, false, &mut requests); }
            }
            self.collect_folder_covers(&mut requests);
            for index in self.browser.flow.nearby.clone() {
                if Some(index) != selected { self.collect_thumbnail(index, true, &mut requests); }
            }
            self.core.schedule_thumbnails(self.generation, requests);
            return;
        }
        let entries = &self.browser.entries[..self.main_entry_len()];
        let start = entries.partition_point(|entry| entry.row < rows.start);
        let end = entries.partition_point(|entry| entry.row < rows.end);
        let before = entries.partition_point(|entry| entry.row < rows.start.saturating_sub(1));
        let after = entries.partition_point(|entry| entry.row <= rows.end);
        for index in start..end {
            if Some(index) != selected { self.collect_thumbnail(index, false, &mut requests); }
        }
        self.collect_folder_covers(&mut requests);
        for index in (end..after).chain(before..start) {
            if Some(index) != selected { self.collect_thumbnail(index, true, &mut requests); }
        }
        self.core.schedule_thumbnails(self.generation, requests);
    }

    pub(super) fn update_subasset_viewport(&mut self, rows: Range<usize>) {
        let rows = if self.split_active() && !self.app().get_child_assets_collapsed() { rows } else { 0..0 };
        if self.browser.visible_subassets == rows { return; }
        self.browser.visible_subassets = rows;
        let main = self.main_entry_len();
        let offset = self.browser.rows.row_count();
        for index in main..self.browser.entries.len() {
            let entry = &mut self.browser.entries[index];
            if self.browser.selected_index != Some(index)
                && !self.browser.visible_subassets.contains(&entry.row.saturating_sub(offset))
                && entry.thumb.take().is_some()
            {
                entry.state = 0;
                self.refresh_row(index);
            }
        }
        self.request_visible_thumbnails();
    }

    pub(super) fn update_thumbnail_viewport(&mut self, rows: Range<usize>) {
        if self.browser.visible_rows == rows {
            return;
        }
        let previous = self.thumbnail_rows();
        self.browser.visible_rows = rows;
        let start = self
            .browser
            .entries
            .partition_point(|entry| entry.row < previous.start);
        let end = self
            .browser
            .entries
            .partition_point(|entry| entry.row < previous.end);
        for index in start..end {
            let entry = &mut self.browser.entries[index];
            if self.browser.selected_index != Some(index)
                && !self.browser.visible_rows.contains(&entry.row)
                && entry.thumb.take().is_some()
            {
                entry.state = 0;
                self.refresh_row(index);
            }
        }
        self.request_visible_thumbnails();
    }

    pub(super) fn evict_browser_thumbs(&mut self) {
        self.update_thumbnail_viewport(0..0);
        let resident = std::mem::take(&mut self.browser.flow.resident);
        for index in resident {
            if self.browser.selected_index != Some(index)
                && let Some(entry) = self.browser.entries.get_mut(index)
                && entry.thumb.take().is_some()
            {
                entry.state = 0;
                self.refresh_row(index);
            }
        }
    }

    // -----------------------------------------------------------------------
    // Selection & pages
    // -----------------------------------------------------------------------
    pub(super) fn select(&mut self, id: i64) {
        let index = self.entry_index(id);
        let meta = index.map(|i| self.browser.entries[i].meta.clone())
            .or_else(|| actions::image_meta_for(&self.core, id));
        let Some(meta) = meta else { return };
        self.browser.selected = Some(id);
        self.browser.selected_index = index;
        self.request_visible_thumbnails();
        let thumb = index.and_then(|i| self.browser.entries[i].thumb.clone());
        if meta.width.is_none() && !meta.missing && !meta.format.is_video() {
            actions::request_probe(&self.core, id, meta.path.clone());
        }
        let same_details_request = self.browser.details_request.as_ref().is_some_and(|(_, previous)| {
            previous.id == meta.id && previous.path == meta.path && previous.modified_ns == meta.modified_ns
                && previous.size_bytes == meta.size_bytes && previous.missing == meta.missing
        });
        if !same_details_request {
            self.browser.details_video_dimensions = None;
        }
        let app = self.app();
        app.set_selected_child_folder("".into());
        app.set_selected_id(id as i32);
        app.set_sel_video(meta.format.is_video());
        app.set_sel_hidden(self.core.settings.read().hidden_assets.contains(&meta.path));
        app.set_sel_name(file_name_of(&meta.path).into());
        app.set_sel_dir(dir_display(&meta).into());
        app.set_sel_path(display_path(&meta.path).into());
        app.set_sel_format(meta.format.label().into());
        app.set_sel_dims(
            self.browser.details_video_dimensions.filter(|_| meta.format.is_video())
                .map(|(width, height)| format!("{width} × {height}"))
                .or_else(|| meta.dimension_text())
                .unwrap_or_else(|| "尺寸未知".to_string())
                .into(),
        );
        app.set_sel_size(size_text(meta.size_bytes).into());
        app.set_sel_modified(format_time_ns(meta.modified_ns).into());
        app.set_sel_favorite(meta.favorite);
        app.set_sel_missing(meta.missing);
        app.set_sel_status(actions::missing_text(&meta).into());
        app.set_sel_thumb(thumb.unwrap_or_default());
        if !same_details_request {
            app.set_sel_description(slint::ModelRc::default());
            app.set_sel_created("—".into());
            app.set_sel_accessed("—".into());
            app.set_sel_encoding(if meta.format.is_video() { "—".into() } else { meta.format.label().into() });
            app.set_sel_dpi("—".into());
            app.set_sel_depth("—".into());
            app.set_exif_text(if !meta.missing { "正在读取…" } else if meta.format.is_video() { "未找到视频元数据" } else { "未找到 EXIF 信息" }.into());
            let revision = self.core.next_seq();
            self.browser.details_request = Some((revision, meta));
            self.request_asset_details();
        }
    }

    pub(super) fn clear_browser_selection(&mut self) {
        self.browser.pending_keyboard_end = None;
        self.set_marked(HashSet::new());
        self.browser.selection_anchor = None;
        self.clear_selection();
        self.ui.global::<App>().set_selected_child_folder("".into());
    }

    pub(super) fn clear_selection(&mut self) {
        self.browser.selected = None;
        self.browser.selected_index = None;
        self.browser.details_request = None;
        self.browser.details_video_dimensions = None;
        let app = self.app();
        app.set_selected_id(-1);
        app.set_sel_description(slint::ModelRc::default());
        app.set_sel_thumb(slint::Image::default());
    }

    pub(super) fn set_marked(&mut self, marked: HashSet<i64>) {
        self.set_grid_marks(marked, HashSet::new());
    }

    pub(super) fn set_grid_marks(&mut self, marked: HashSet<i64>, folders: HashSet<String>) {
        self.browser.mark_request = self.browser.mark_request.wrapping_add(1);
        let changed: HashSet<_> = self
            .browser
            .marked
            .symmetric_difference(&marked)
            .copied()
            .collect();
        self.browser.marked = marked;
        let hidden_assets = self.core.settings.read().hidden_assets.clone();
        for entry in &self.browser.entries {
            if changed.contains(&entry.meta.id)
                && let Some(row) = self.asset_row(entry.row)
            {
                row.cells.set_row_data(entry.col, self.cell_for_with_hidden(entry, &hidden_assets));
            }
        }
        let app = self.ui.global::<App>();
        if self.browser.marked_folders != folders {
            for index in 0..self.browser.child_folder_model.row_count() {
                if let Some(mut row) = self.browser.child_folder_model.row_data(index) {
                    let marked = folders.contains(row.path.as_str());
                    if marked != row.marked {
                        row.marked = marked;
                        self.browser.child_folder_model.set_row_data(index, row);
                    }
                }
            }
            self.browser.marked_folders = folders;
        }
        app.set_marked_count((self.browser.marked.len() + self.browser.marked_folders.len()) as i32);
    }

    pub(super) fn select_all_browser(&mut self) {
        if self.page != 0
            || self.browser.query_pending
            || self.browser.pending_reload.is_some()
            || self.ui.global::<App>().get_scanning()
        {
            return;
        }
        let app = self.ui.global::<App>();
        if !app.get_search_active()
            && app.get_file_grid_prefix() == 0
            && !(app.get_show_descendants() && app.get_child_folders_collapsed())
            && (self.focused_folder().is_some() || self.browser.entries.is_empty() || app.get_child_assets_collapsed())
        {
            let folders = self.browser.folder_covers.iter().map(|folder| folder.path.clone()).collect();
            self.set_grid_marks(HashSet::new(), folders);
            return;
        }
        let Some(mut session) = self.core.current_session().filter(|session| session.id > 0) else {
            return;
        };
        let child_focused = self.split_active() && !app.get_child_assets_collapsed() && self.browser.selected_index.is_some_and(|i| i >= self.main_entry_len());
        if self.split_active() {
            session.filter.split_subassets = false;
            if child_focused { session.filter.min_directory_depth = Some(1); }
            else {
                session.filter.max_directory_depth = Some(0);
                session.filter.directory_prefix = None;
            }
        }
        self.browser.mark_request = self.browser.mark_request.wrapping_add(1);
        let request = self.browser.mark_request;
        let generation = self.generation;
        let core = Arc::clone(&self.core);
        let started = std::thread::Builder::new()
            .name("gimage-select-all".into())
            .spawn(move || {
                let ids = core
                    .read_catalog_for(&session)
                    .image_ids(session.id, &session.filter)
                    .map_err(|error| error.to_string());
                core.emit(AppEvent::BrowserAllSelected {
                    generation,
                    request,
                    ids,
                    include_folders: !child_focused,
                });
            });
        if let Err(error) = started {
            self.toast(format!("无法全选：{error}"), true);
        }
    }

    fn grid_folder_count(&self, folder_pane: bool) -> usize {
        if folder_pane { self.browser.folder_covers.len() }
        else { self.ui.global::<App>().get_file_grid_prefix().max(0) as usize }
    }

    pub(super) fn grid_item(&self, index: usize, folder_pane: bool) -> Option<GridItem> {
        let folders = self.grid_folder_count(folder_pane);
        if index < folders {
            self.browser.folder_covers.get(index).map(|folder| GridItem::Folder(folder.path.clone()))
        } else if folder_pane {
            None
        } else {
            self.browser.entries.get(index - folders).map(|entry| GridItem::Asset(entry.meta.id))
        }
    }

    pub(super) fn grid_index(&self, item: &GridItem, folder_pane: bool) -> Option<usize> {
        let folders = self.grid_folder_count(folder_pane);
        match item {
            GridItem::Folder(path) => self.browser.folder_covers.iter().take(folders).position(|folder| folder.path == *path),
            GridItem::Asset(id) if !folder_pane => self.entry_index(*id).map(|index| index + folders),
            _ => None,
        }
    }

    pub(super) fn focused_folder(&self) -> Option<String> {
        let path = self.ui.global::<App>().get_selected_child_folder();
        (!path.is_empty()).then(|| path.to_string())
    }

    fn focused_item(&self) -> Option<GridItem> {
        self.focused_folder().map(GridItem::Folder).or(self.browser.selected.map(GridItem::Asset))
    }

    fn focus_grid_item(&mut self, item: GridItem) {
        match item {
            GridItem::Folder(path) => {
                self.clear_selection();
                self.ui.global::<App>().set_selected_child_folder(path.into());
            }
            GridItem::Asset(id) => self.select(id),
        }
    }

    fn grid_selection_available(&self) -> bool {
        self.page == 0 && !self.browser.query_pending && self.browser.pending_reload.is_none()
            && self.pending_confirm.is_none() && !self.ui.global::<App>().get_scanning()
    }

    fn is_marked(&self, item: &GridItem) -> bool {
        match item {
            GridItem::Folder(path) => self.browser.marked_folders.contains(path),
            GridItem::Asset(id) => self.browser.marked.contains(id),
        }
    }

    fn apply_grid_selection(&mut self, items: impl IntoIterator<Item = GridItem>, mode: SelectionMode, folder_pane: bool) {
        let app = self.ui.global::<App>();
        let mixed = app.get_file_grid_prefix() > 0;
        let mut marked = if mode != SelectionMode::Replace && !folder_pane { self.browser.marked.clone() } else { HashSet::new() };
        let mut folders = if mode != SelectionMode::Replace && (folder_pane || mixed) { self.browser.marked_folders.clone() } else { HashSet::new() };
        if matches!(mode, SelectionMode::Toggle | SelectionMode::Add) && marked.is_empty() && folders.is_empty() {
            match self.focused_item() {
                Some(GridItem::Folder(path)) if folder_pane || mixed => { folders.insert(path); }
                Some(GridItem::Asset(id)) if !folder_pane => { marked.insert(id); }
                _ => {}
            }
        }
        for item in items {
            match item {
                GridItem::Folder(path) => {
                    if mode != SelectionMode::Toggle || !folders.remove(&path) { folders.insert(path); }
                }
                GridItem::Asset(id) => {
                    if mode != SelectionMode::Toggle || !marked.remove(&id) { marked.insert(id); }
                }
            }
        }
        self.set_grid_marks(marked, folders);
    }

    pub(super) fn select_browser_box(&mut self, indices: Vec<usize>, mode: SelectionMode, folder_pane: bool) {
        if !self.grid_selection_available() { return; }
        let items: Vec<_> = indices.into_iter().filter_map(|index| self.grid_item(index, folder_pane)).collect();
        let first = items.first().cloned();
        self.apply_grid_selection(items, mode, folder_pane);
        if let Some(item) = first {
            self.browser.selection_anchor = Some(item.clone());
            self.focus_grid_item(item);
        } else if mode == SelectionMode::Replace {
            self.clear_browser_selection();
        }
    }

    pub(super) fn select_browser_cell(&mut self, id: i64, mode: SelectionMode) {
        self.select_grid_item(GridItem::Asset(id), mode, false);
    }

    pub(super) fn click_folder_card(&mut self, path: &str, mode: SelectionMode) {
        let app = self.ui.global::<App>();
        if !self.grid_selection_available() { return; }
        if mode == SelectionMode::Replace && (app.get_show_descendants() || app.get_split_subassets()) {
            self.select_child_folder(path);
        } else {
            let folder_pane = app.get_file_grid_prefix() == 0;
            self.select_grid_item(GridItem::Folder(path.to_owned()), mode, folder_pane);
        }
    }

    fn select_grid_item(&mut self, item: GridItem, mode: SelectionMode, folder_pane: bool) {
        self.browser.pending_keyboard_end = None;
        if !self.grid_selection_available() { return; }
        match mode {
            SelectionMode::Toggle => {
                let mode = if self.browser.marked.is_empty() && self.browser.marked_folders.is_empty()
                    && self.focused_item().as_ref() == Some(&item) { SelectionMode::Replace } else { mode };
                self.apply_grid_selection([item.clone()], mode, folder_pane);
                self.browser.selection_anchor = Some(item.clone());
            }
            SelectionMode::Range => {
                let anchor = self.browser.selection_anchor.clone().or_else(|| self.focused_item());
                let current = self.grid_index(&item, folder_pane);
                let first = anchor.and_then(|anchor| self.grid_index(&anchor, folder_pane));
                if let Some(current) = current {
                    let boundary = self.main_entry_len() + self.grid_folder_count(false);
                    let first = first.filter(|first| !self.split_active() || folder_pane || (*first >= boundary) == (current >= boundary)).unwrap_or(current);
                    self.browser.selection_anchor = self.grid_item(first, folder_pane);
                    // Shift navigation can shrink the range back towards its anchor.
                    let items: Vec<_> = (first.min(current)..=first.max(current))
                        .filter_map(|index| self.grid_item(index, folder_pane)).collect();
                    self.apply_grid_selection(items, SelectionMode::Replace, folder_pane);
                }
            }
            SelectionMode::Context if self.is_marked(&item) => {}
            _ => {
                self.set_marked(HashSet::new());
                self.browser.selection_anchor = Some(item.clone());
            }
        }
        self.focus_grid_item(item);
    }

    pub(super) fn step_browser_grid(&mut self, delta: i32, range: bool) {
        self.browser.pending_keyboard_end = None;
        if !self.grid_selection_available() { return; }
        let app = self.ui.global::<App>();
        let mixed = app.get_file_grid_prefix() > 0;
        let folders_visible = !app.get_search_active()
            && !self.browser.folder_covers.is_empty()
            && !(app.get_show_descendants() && app.get_child_folders_collapsed());
        let files_visible = !self.browser.entries.is_empty()
            && (!app.get_show_descendants() || !app.get_child_assets_collapsed());
        let current = self.focused_item();
        let mut folder_pane = !mixed && folders_visible
            && (matches!(current, Some(GridItem::Folder(_))) || !files_visible);
        let folder_count = self.browser.folder_covers.len();
        let asset_count = if self.split_active() && app.get_child_assets_collapsed() { self.main_entry_len() } else { self.browser.entries.len() };
        let mixed_grid_count = asset_count + self.grid_folder_count(false);
        let Some(last) = (if folder_pane { folder_count } else { mixed_grid_count }).checked_sub(1) else { return; };
        let columns = self.browser.columns;
        let direction = delta as isize;
        let index = current.as_ref().and_then(|item| self.grid_index(item, folder_pane));
        let mut target = if !folder_pane
            && app.get_browser_layout() != 0
            && index.is_some_and(|index| index < self.main_entry_len() + self.grid_folder_count(false))
            && direction.unsigned_abs() == columns
            && let Some(index) = index
        {
            self.browser
                .flow
                .vertical_neighbor(index, direction > 0)
                .unwrap_or(index)
                .min(last)
        } else {
            index.map_or(0, |index| index.saturating_add_signed(direction).min(last))
        };
        if !range && !mixed && folders_visible && files_visible && direction.unsigned_abs() >= columns
            && let Some(index) = index {
            if folder_pane && direction > 0 && index + columns > last {
                folder_pane = false;
                target = (index % columns).min(asset_count - 1);
            } else if !folder_pane && direction < 0 && index < columns {
                folder_pane = true;
                let last_row = (folder_count - 1) / columns * columns;
                target = (last_row + index).min(folder_count - 1);
            }
        }
        if let Some(item) = self.grid_item(target, folder_pane) && current.as_ref() != Some(&item) {
            self.select_grid_item(item, if range { SelectionMode::Range } else { SelectionMode::Replace }, folder_pane);
            let app = self.ui.global::<App>();
            if folder_pane {
                app.set_reveal_grid_index(-1);
                app.set_reveal_folder_index(target as i32);
            } else {
                app.set_reveal_folder_index(-1);
                let main = self.main_entry_len() + self.grid_folder_count(false);
                if self.split_active() && target >= main {
                    app.set_child_assets_collapsed(false);
                    app.set_subasset_reveal_index((target - main) as i32);
                } else {
                    app.set_reveal_grid_index(target as i32);
                    self.browser.flow.reveal(&app, target);
                }
            }
        }
        if !folder_pane && target + columns >= mixed_grid_count { self.load_more(); }
    }

    pub(super) fn page_browser_grid(&mut self, forward: bool, range: bool) {
        let app = self.app();
        let folder_pane = app.get_file_grid_prefix() == 0 && self.focused_folder().is_some();
        let child_focused = self.split_active() && !app.get_child_assets_collapsed() && self.browser.selected_index.is_some_and(|index| index >= self.main_entry_len());
        let (height, row, columns) = if folder_pane {
            (app.get_child_height(), app.get_child_row_height(), app.get_child_columns().max(1))
        } else if child_focused {
            (app.get_subasset_visible_height(), app.get_subasset_row_height(), self.browser.columns.max(1) as i32)
        } else {
            (app.get_file_grid_height(), app.get_file_row_height(), self.browser.columns.max(1) as i32)
        };
        let rows = (height / row.max(1.0)).floor().max(1.0) as i32;
        let count = rows.saturating_mul(columns).max(1);
        self.step_browser_grid(if forward { count } else { -count }, range);
    }

    pub(super) fn jump_browser_edge(&mut self, end: bool, range: bool) {
        self.browser.pending_keyboard_end = None;
        if !self.grid_selection_available() { return; }
        let app = self.app();
        let folder_pane = app.get_file_grid_prefix() == 0
            && (self.focused_folder().is_some() || self.browser.entries.is_empty())
            && !self.browser.folder_covers.is_empty();
        if end && !folder_pane && (self.browser.loaded as u64) < self.browser.total {
            // End targets the final result; load pages using the existing
            // background pipeline. Other navigation cancels the request.
            self.browser.pending_keyboard_end = Some((self.generation, range));
            self.load_more();
            return;
        }
        let child_focused = self.split_active() && !app.get_child_assets_collapsed() && self.browser.selected_index.is_some_and(|index| index >= self.main_entry_len());
        let count = if folder_pane { self.browser.folder_covers.len() }
            else { (if self.split_active() && !child_focused { self.main_entry_len() } else { self.browser.entries.len() }) + self.grid_folder_count(false) };
        let Some(last) = count.checked_sub(1) else { return };
        let target = if end { last } else if child_focused { self.main_entry_len() + self.grid_folder_count(false) } else { 0 };
        if let Some(item) = self.grid_item(target, folder_pane) {
            self.select_grid_item(item, if range { SelectionMode::Range } else { SelectionMode::Replace }, folder_pane);
            let app = self.app();
            if folder_pane {
                app.set_reveal_grid_index(-1);
                app.set_reveal_folder_index(target as i32);
            } else {
                app.set_reveal_folder_index(-1);
                let main = self.main_entry_len() + self.grid_folder_count(false);
                if self.split_active() && target >= main {
                    app.set_child_assets_collapsed(false);
                    app.set_subasset_reveal_index((target - main) as i32);
                } else {
                    app.set_reveal_grid_index(target as i32);
                    self.browser.flow.reveal(&app, target);
                }
            }
        }
    }

    pub(super) fn advance_keyboard_end(&mut self, generation: u64) {
        if let Some((expected, range)) = self.browser.pending_keyboard_end.take() {
            if generation == expected && self.page == 0 {
                self.jump_browser_edge(true, range);
            }
        }
    }

    fn preview_session(&self, id: i64) -> Option<crate::core::FolderSession> {
        let mut session = self.core.current_session().filter(|session| session.id > 0)?;
        if session.filter.split_subassets {
            let meta = self.entry_index(id).map(|index| self.browser.entries[index].meta.clone())
                .or_else(|| actions::image_meta_for(&self.core, id))?;
            session.filter.split_subassets = false;
            if meta.path.parent() == Some(session.path.as_path()) {
                session.filter.max_directory_depth = Some(0);
                session.filter.directory_prefix = None;
            } else {
                session.filter.min_directory_depth = Some(1);
            }
        }
        Some(session)
    }

    pub(super) fn preview_position_total(&self, id: i64) -> (u64, u64) {
        self.preview_session(id).map(|session| {
            let catalog = self.core.read_catalog_for(&session);
            let position = catalog.image_position(session.id, &session.sort, &session.filter, id).ok().flatten().unwrap_or(1);
            let total = catalog.count_images(session.id, &session.filter).unwrap_or(self.browser.total);
            (position, total.max(position))
        }).unwrap_or((1, self.browser.total.max(1)))
    }

    pub(super) fn set_preview_window(&self, id: i64, path: PathBuf) {
        let mut neighbors = Vec::new();
        if let Some(session) = self.preview_session(id) {
            let catalog = self.core.read_catalog_for(&session);
            for delta in [1, -1] {
                if let Ok(Some(meta)) =
                    catalog.neighbor(session.id, &session.sort, &session.filter, id, delta)
                    && !meta.format.is_video()
                {
                    neighbors.push(meta.path);
                }
            }
        }
        self.core.preview_buffer.set_window(path, neighbors);
    }

    pub(super) fn clear_preview_buffer(&mut self) {
        self.video = None;
        self.video_pending = None;
        self.animated_preview.clear();
        self.core.preview_buffer.clear();
        let app = self.app();
        app.set_preview_video(false);
        app.set_video_play_overlay(false);
        app.set_preview_tiles(slint::ModelRc::default());
        app.set_preview_image(slint::Image::default());
    }

    pub(super) fn open_preview(&mut self, id: i64) {
        if self.saving.is_some() || self.confirm_editor_leave(EditorDestination::Preview(id)) {
            return;
        }
        let Some(meta) = self
            .browser
            .entries
            .iter()
            .find(|entry| entry.meta.id == id)
            .map(|entry| entry.meta.clone())
            .or_else(|| actions::image_meta_for(&self.core, id))
        else {
            self.toast("无法打开文件：素材已不在当前目录。".into(), true);
            return;
        };
        if meta.missing {
            self.toast("无法打开文件：文件可能已改名、移动或删除。".into(), true);
            self.refresh();
            return;
        }
        if self.page == 2 && self.saving.is_none() {
            self.park_editor();
        }
        self.leave_conversion_if_open();
        self.leave_rename_if_open();
        let video = meta.format.is_video();
        self.video = None;
        self.animated_preview.open(&meta.path);
        self.set_preview_window(id, meta.path.clone());
        let seq = if video {
            self.core.preview_buffer.prefetch();
            0
        } else {
            actions::request_render(
                &self.core,
                RenderKind::Preview,
                id,
                meta.path.clone(),
                EditParams::default(),
                Some(PREVIEW_EDGE),
            )
        };
        self.browser.preview = PreviewState {
            seq,
            id,
            width: 0,
            height: 0,
            detail_requested: false,
        };
        self.record_preview(meta.path.clone());
        self.page = 1;
        self.evict_browser_thumbs();
        self.select(id);
        let (position, total) = if self.split_active() {
            self.preview_position_total(id)
        } else {
            let position = self.entry_index(id).map(|index| index as u64 + 1)
                .unwrap_or_else(|| self.preview_position_total(id).0);
            (position, self.browser.total.max(position))
        };
        let total = total.min(i32::MAX as u64) as i32;
        let title = file_name_of(&meta.path);
        self.video_pending = video.then_some(meta.path.clone());
        let app = self.app();
        app.set_preview_w(0);
        app.set_preview_h(0);
        app.set_exif_open(false);
        app.set_preview_id(id as i32);
        app.invoke_preview_reset_zoom();
        app.set_preview_tiles(slint::ModelRc::default());
        app.set_preview_image(slint::Image::default());
        app.set_preview_loading(true);
        app.set_preview_video(video);
        app.set_video_error("".into());
        app.set_video_playing(false);
        app.set_video_time(0.0);
        app.set_video_duration(0.0);
        app.set_preview_title(title.into());
        let (w, h) = oriented_dimensions(&meta);
        app.set_preview_source_w(w as i32);
        app.set_preview_source_h(h as i32);
        app.set_preview_pos(position as i32);
        app.set_preview_total(total);
        app.set_preview_activity(app.get_preview_activity().wrapping_add(1));
        app.set_page(1);
        self.refresh_preview_items();
    }

    pub(super) fn refresh_preview_items(&self) {
        let app = self.ui.global::<App>();
        let position = app.get_preview_pos().max(1) as u32;
        let total = app.get_preview_total().max(1) as u32;
        let start = position.saturating_sub(4).min(total.saturating_sub(7));
        let local = self
            .browser
            .entries
            .get(start as usize..(start + total.min(7)) as usize)
            .map(|entries| {
                entries
                    .iter()
                    .map(|entry| entry.meta.clone())
                    .collect::<Vec<_>>()
            });
        let items = local.filter(|_| !self.split_active())
            .or_else(|| {
                self.preview_session(self.browser.preview.id).and_then(|session| {
                    self.core
                        .read_catalog_for(&session)
                        .images_window(session.id, &session.sort, &session.filter, start, 7)
                        .ok()
                })
            })
            .filter(|items| items.iter().any(|item| item.id == self.browser.preview.id))
            .unwrap_or_else(|| {
                actions::image_meta_for(&self.core, self.browser.preview.id)
                    .into_iter()
                    .collect()
            });
        if self.browser.preview_items.iter().map(|cell| i64::from(cell.id))
            .eq(items.iter().map(|item| item.id))
        {
            return;
        }
        let previous: HashMap<_, _> = self
            .browser
            .preview_items
            .iter()
            .map(|cell| (cell.id, cell))
            .collect();
        let px = self.core.settings.read().thumbnail_px;
        let cache_epoch = self.core.cache.epoch();
        let mut requests = Vec::new();
        let cells: Vec<_> = items
            .into_iter()
            .map(|item| {
                let id = item.id as i32;
                if let Some(cell) = previous.get(&id).filter(|cell| cell.state != 0) {
                    return cell.clone();
                }
                let key = gimage_cache::ThumbKey::for_path(
                    &item.path,
                    item.size_bytes,
                    item.modified_ns,
                    px,
                );
                if let Some(cached) = self.core.cache.get_memory(&key) {
                    return ImageCell {
                        id,
                        name: item.file_name.into(),
                        thumb: to_slint_image(&cached),
                        state: 1,
                        video: item.format.is_video(),
                        ..Default::default()
                    };
                }
                requests.push((ThumbRequest {
                    generation: self.generation,
                    cache_epoch,
                    path: item.path,
                    size_bytes: item.size_bytes,
                    mtime_ns: item.modified_ns,
                    px,
                }, ThumbTarget::Preview(item.id)));
                ImageCell {
                    id,
                    name: item.file_name.into(),
                    video: item.format.is_video(),
                    ..Default::default()
                }
            })
            .collect();
        if let Some(index) = requests.iter().position(|(_, target)| {
            matches!(target, ThumbTarget::Preview(id) if *id == self.browser.preview.id)
        }) {
            requests.swap(0, index);
        }
        self.core.schedule_thumbnails(self.generation, requests);
        self.browser.preview_items.set_vec(cells);
    }

    pub(super) fn finish_preview_thumb(&self, id: i64, image: Option<&gimage_core::RgbaImage>) {
        if let Some((index, mut cell)) = self
            .browser
            .preview_items
            .iter()
            .enumerate()
            .find(|(_, cell)| i64::from(cell.id) == id)
        {
            cell.state = if image.is_some() { 1 } else { 2 };
            if let Some(image) = image {
                cell.thumb = to_slint_image(image);
            }
            self.browser.preview_items.set_row_data(index, cell);
        }
    }

    pub(super) fn tick_animated_preview(&mut self, now: std::time::Instant) {
        if self.page != 1 {
            return;
        }
        let was_active = self.animated_preview.active();
        let Some(image) = self.animated_preview.tick(now) else { return };
        if !was_active {
            let (width, height) = (image.width(), image.height());
            self.browser.preview.width = width;
            self.browser.preview.height = height;
            let app = self.app();
            app.set_preview_w(width as i32);
            app.set_preview_h(height as i32);
            app.set_preview_loading(false);
            self.core.preview_buffer.prefetch();
        }
        self.app().set_preview_tiles(slint::ModelRc::default());
        self.app().set_preview_image(slint::Image::from_rgba8(image));
    }

    pub(super) fn set_preview_detail(&mut self, detail: bool) {
        if self.page != 1
            || self.animated_preview.active()
            || self.browser.preview.detail_requested == detail
            || self.browser.preview.width == 0
        {
            return;
        }
        if let Some(meta) = actions::image_meta_for(&self.core, self.browser.preview.id) {
            self.browser.preview.detail_requested = detail;
            self.browser.preview.seq = actions::request_render(
                &self.core,
                RenderKind::Preview,
                meta.id,
                meta.path,
                EditParams::default(),
                if detail { None } else { Some(PREVIEW_EDGE) },
            );
        }
    }

    fn request_asset_details(&mut self) {
        if self.browser.details_active {
            return;
        }
        let Some((revision, meta)) = &self.browser.details_request else { return };
        if meta.missing { return; }
        let job = (*revision, meta.path.clone(), meta.format.is_video());
        if self.browser.details_tx.is_none() {
            let (tx, rx) = crossbeam_channel::unbounded::<(u64, PathBuf, bool)>();
            let core = Arc::clone(&self.core);
            match std::thread::Builder::new()
                .name("gimage-asset-details".into())
                .spawn(move || {
                    while let Ok(mut latest) = rx.recv() {
                        while let Ok(newer) = rx.try_recv() {
                            latest = newer;
                        }
                        let (revision, path, video) = latest;
                        let details = std::panic::catch_unwind(|| crate::util::asset_details(&path, video))
                            .unwrap_or_else(|_| crate::util::AssetDetails {
                                video_dimensions: None,
                                description: Vec::new(),
                                created: "—".into(),
                                accessed: "—".into(),
                                encoding: "—".into(),
                                dpi: "—".into(),
                                depth: "—".into(),
                                exif: if video { "未找到视频元数据" } else { "未找到 EXIF 信息" }.into(),
                            });
                        core.emit(AppEvent::AssetDetailsReady { revision, details });
                    }
                })
            {
                Ok(_) => self.browser.details_tx = Some(tx),
                Err(error) => {
                    tracing::warn!(%error, "could not start asset details worker");
                    return;
                }
            }
        }
        if let Some(tx) = &self.browser.details_tx {
            if tx.send(job).is_ok() {
                self.browser.details_active = true;
            } else {
                self.browser.details_tx = None;
            }
        }
    }

    pub(super) fn finish_asset_details(&mut self, revision: u64, details: crate::util::AssetDetails) {
        self.browser.details_active = false;
        if let Some((latest, meta)) = &self.browser.details_request
            && self.browser.selected == Some(meta.id)
        {
            if *latest != revision {
                self.request_asset_details();
            } else {
                let video = meta.format.is_video();
                if video {
                    self.browser.details_video_dimensions = details.video_dimensions;
                }
                let app = self.app();
                if video && let Some((width, height)) = details.video_dimensions {
                    app.set_sel_dims(format!("{width} × {height}").into());
                }
                app.set_sel_description(slint::ModelRc::new(slint::VecModel::from(details.description)));
                app.set_sel_created(details.created.into());
                app.set_sel_accessed(details.accessed.into());
                app.set_sel_dpi(details.dpi.into());
                app.set_sel_depth(details.depth.into());
                app.set_sel_encoding(details.encoding.into());
                app.set_exif_text(details.exif.into());
            }
        }
    }

    pub(super) fn preview_edge(&mut self, end: bool) {
        if self.page != 1 { return; }
        let Some(session) = self.preview_session(self.browser.preview.id) else { return; };
        let target = {
            let catalog = self.core.read_catalog_for(&session);
            let total = catalog.count_images(session.id, &session.filter).unwrap_or(self.browser.total);
            let offset = if end { total.saturating_sub(1).min(u32::MAX as u64) as u32 } else { 0 };
            catalog.images_page(session.id, &session.sort, &session.filter, offset, 1)
                .ok().and_then(|page| page.items.into_iter().next())
        };
        if let Some(meta) = target && meta.id != self.browser.preview.id {
            self.open_preview(meta.id);
        }
    }

    pub(super) fn navigate(&mut self, delta: i32) {
        let Some(current) = self.browser.selected else { return; };
        let Some(session) = self.preview_session(current) else { return; };
        let neighbor = {
            let catalog = self.core.read_catalog_for(&session);
            catalog
                .neighbor(session.id, &session.sort, &session.filter, current, delta)
                .ok()
                .flatten()
        };
        if let Some(meta) = neighbor {
            self.open_preview(meta.id);
        }
    }

    pub(super) fn select_child_folder(&mut self, display: &str) {
        self.browser.pending_keyboard_end = None;
        if self.page != 0 {
            return;
        }
        let path = self
            .browser
            .folder_covers
            .iter()
            .find(|folder| folder.path == display)
            .map(|folder| folder.source_path.clone());
        if !display.is_empty() && path.is_none() {
            return;
        }
        self.set_marked(HashSet::new());
        self.browser.selection_anchor = None;
        self.clear_selection();
        let app = self.ui.global::<App>();
        app.set_selected_child_folder(display.into());
        app.set_child_assets_collapsed(false);
        let refresh = (app.get_show_descendants() || app.get_split_subassets()) && app.get_child_folder_scope() != display;
        app.set_child_folder_scope(display.into());
        self.browser.filter.directory_prefix = path;
        if !refresh {
            return;
        }
        if self.split_active() {
            self.browser.visible_subassets = 0..0;
            app.set_subasset_reset_serial(app.get_subasset_reset_serial().wrapping_add(1));
        } else {
            self.browser.visible_rows = 0..0;
            self.restore_scroll_offset(false, 0.);
        }
        self.query_view();
        self.ui.global::<App>().set_selected_child_folder(display.into());
    }

    pub(super) fn refresh(&mut self) {
        self.refresh_after_changes(FolderChanges::all());
    }

    /// Recompute the folder cards from the index. Display preferences such as a
    /// cover or a hidden asset change nothing on disk, so there is no reason to
    /// walk the whole tree again.
    pub(super) fn refresh_folder_cards(&mut self) {
        let Some(session) = self
            .core
            .current_session()
            .filter(|session| session.temporary_catalog.is_none() && session.id > 0)
        else {
            return;
        };
        if self.ui.global::<App>().get_scanning() {
            // The running scan will publish cards for the new preferences.
            self.refresh();
            return;
        }
        let path = session.path.clone();
        let folder_id = session.id;
        let folder_sort = self.browser.sort.clone();
        let generation = self.generation;
        let core = Arc::clone(&self.core);
        let show_hidden_assets = self.ui.global::<App>().get_show_hidden_assets();
        let started = std::thread::Builder::new()
            .name("gimage-folder-cards".into())
            .spawn(move || {
                let settings = core.settings_snapshot();
                let files = core
                    .read_catalog()
                    .indexed_folder_files(folder_id)
                    .unwrap_or_default();
                if !core.is_current(generation) {
                    return;
                }
                let children = crate::util::child_directories(&path, settings.include_hidden);
                let has_direct_media = files.iter().any(|file| {
                    file.path.parent() == Some(path.as_path())
                        && (show_hidden_assets || !settings.hidden_assets.contains(&file.path))
                });
                let enabled = settings.subassets_enabled && settings.effective_scan_depth() > 0;
                let descendants = enabled && actions::show_folder_descendants(!children.is_empty(), has_direct_media);
                let split_subassets = enabled && has_direct_media && !children.is_empty();
                let mut children = crate::util::child_folder_infos(&path, children, &files, &settings, show_hidden_assets);
                crate::util::sort_browser_folders(&mut children, &folder_sort, |child| (&child.path, child.media_bytes));
                if core.is_current(generation) {
                    core.emit(AppEvent::DirectoryContents { generation, children, descendants, split_subassets, sort: folder_sort });
                }
            });
        if let Err(error) = started {
            self.toast(format!("无法刷新文件夹：{error}"), true);
        }
    }

    pub(super) fn reload_view(&mut self) {
        self.reload_view_with_policy(true);
    }

    fn reload_view_with_policy(&mut self, force_scan: bool) {
        if let Some(mut session) = self.core.current_session() {
            if session.temporary_catalog.is_some() {
                self.generation = self.core.next_generation();
                session.generation = self.generation;
                session.sort = self.browser.sort.clone();
                session.filter = self.browser.filter.clone();
                if self.browsing_inbox() { self.filter_inbox_hidden(&session.path, &mut session.filter); }
                self.core.set_session(Some(session));
                actions::load_page(&self.core, self.generation, 0);
                return;
            }
            let begin_scan = if force_scan { actions::begin_scan } else { actions::begin_folder_scan };
            self.generation = begin_scan(
                &self.core,
                session.path.clone(),
                self.browser.sort.clone(),
                self.browser.filter.clone(),
                self.ui.global::<App>().get_show_hidden_assets(),
                false,
                self.browser.loaded,
            );
            self.browser.loading_more = false;
            let app = self.app();
            app.set_loading_more(false);
            app.set_scan_in_place(true);
            app.set_scanning(true);
            app.set_scan_status("正在重新扫描…".into());
            self.start_scan_task();
        }
    }

    pub(super) fn query_view(&mut self) {
        self.clear_browser_selection();
        let app = self.ui.global::<App>();
        if app.get_scanning() {
            self.browser.reload_after_scan = true;
            return;
        }
        let Some(mut session) = self.core.current_session().filter(|session| session.id > 0) else {
            return;
        };
        self.browser.pending_reload = None;
        self.browser.reload_after_scan = false;
        let generation = self.core.next_generation();
        let temporary = session.temporary_catalog.is_some();
        let descendants = app.get_show_descendants() || app.get_split_subassets();
        let searching = app.get_search_active();
        let mut filter = self.browser.filter.clone();
        filter
            .excluded_paths
            .clone_from(&session.filter.excluded_paths);
        if !temporary {
            filter.split_subassets = app.get_split_subassets() && !searching;
            filter.max_directory_depth = actions::browser_display_depth(
                descendants, searching, self.core.settings_snapshot().effective_browser_depth());
            if !descendants && !searching {
                filter.directory_prefix = None;
            }
        }
        let depth_changed = session.filter.max_directory_depth != filter.max_directory_depth;
        session.generation = generation;
        session.sort = self.browser.sort.clone();
        session.filter = filter;
        self.core.set_session(Some(session));
        if let Some(watch) = self.core.folder_watch.lock().as_mut() {
            watch.rebind_generation(generation);
        }
        self.generation = generation;
        self.browser.pending_keyboard_end = None;
        self.browser.query_pending = true;
        app.set_search_loading(app.get_search_active());
        self.browser.loading_more = false;
        app.set_loading_more(false);
        app.set_can_load_more(false);
        if depth_changed { self.rebuild_formats(); }
        actions::load_page(&self.core, generation, 0);
    }

    pub(super) fn clear_browser_results(&mut self) {
        self.clear_browser_selection();
        self.browser.query_pending = false;
        self.browser.flow = Default::default();
        self.browser.entries.clear();
        self.browser.entry_by_id.clear();
        self.browser.pending_keyboard_end = None;
        self.browser.loaded = 0;
        self.browser.total = 0;
        self.browser.loading_more = false;
        self.browser.rows.set_vec(Vec::new());
        self.browser.subasset_rows.set_vec(Vec::new());
        self.browser.main_count = 0;
        let app = self.app();
        app.set_main_asset_count(0);
        app.set_search_loading(false);
        app.set_file_grid_prefix(0);
        app.set_loaded_images(0);
        app.set_total_images(0);
        app.set_loading_more(false);
        app.set_can_load_more(false);
    }

    pub(super) fn load_more(&mut self) {
        if self.ui.global::<App>().get_scanning()
            || self.browser.query_pending
            || self.browser.loading_more
            || self.browser.loaded as u64 >= self.browser.total
        {
            return;
        }
        self.browser.loading_more = true;
        self.app().set_loading_more(true);
        actions::load_page(&self.core, self.generation, self.browser.loaded);
    }

    pub(super) fn update_sort(&mut self, index: i32, descending: bool) {
        self.browser.sort = sort_spec(index, descending);
        let mut settings = self.core.settings_snapshot();
        settings.sort = self.browser.sort.clone();
        self.core.update_settings(settings.clone());
        let _ = settings.save(&gimage_core::paths::settings_path());
        let app = self.app();
        app.set_sort_index(index);
        app.set_sort_descending(descending);
        if let Some(session) = self.core.current_session() {
            self.sort_folder_cards(&session.path, self.browser.sort.clone());
        }
        self.query_view();
    }

    pub(super) fn toggle_subassets(&mut self) {
        let mut settings = self.core.settings_snapshot();
        settings.subassets_enabled = !settings.subassets_enabled;
        if let Err(error) = settings.save(&gimage_core::paths::settings_path()) {
            self.toast(format!("无法保存子素材设置：{error}"), true);
            return;
        }
        self.core.update_settings(settings.clone());
        self.app().set_subassets_enabled(settings.subassets_enabled);
        self.browser.subassets_initialized = false;
        self.reload_view();
    }

    pub(super) fn change_scan_depth(&mut self, depth: i32) {
        let depth = if depth == 255 { u8::MAX } else { depth.clamp(0, 5) as u8 };
        let mut settings = self.core.settings_snapshot();
        if settings.effective_browser_depth() == depth {
            return;
        }
        settings.recursive_scan = depth > 0;
        if depth > 0 {
            settings.subassets_all_depths = depth == u8::MAX;
            settings.scan_depth = depth.min(5);
        }
        if let Err(error) = settings.save(&gimage_core::paths::settings_path()) {
            self.toast(format!("无法保存子素材显示层级：{error}"), true);
            return;
        }
        self.core.update_settings(settings.clone());
        let app = self.ui.global::<App>();
        app.set_scan_depth_limit(i32::from(depth));
        app.set_settings_recursive(settings.recursive_scan);
        self.browser.subassets_initialized = false;
        self.reload_view();
    }

    pub(super) fn clear_all_filters(&mut self) {
        let app = self.ui.global::<App>();
        search_ui::restore(&app, "");
        app.set_search_open(false);
        app.set_favorites_only(false);
        app.set_selected_child_folder("".into());
        app.set_child_folder_scope("".into());
        if app.get_show_hidden_assets() {
            app.set_show_hidden_assets(false);
            self.browser.filter.excluded_paths = self
                .core
                .settings
                .read()
                .hidden_assets
                .iter()
                .cloned()
                .collect();
            self.refresh_folder_cards();
        }
        self.browser.filter.query.clear();
        self.browser.filter.favorites_only = false;
        self.browser.filter.extensions.clear();
        self.browser.filter.directory_prefix = None;
        self.update_format_chips();
        self.query_view();
    }

    pub(super) fn set_favorites_filter(&mut self, only: bool) {
        self.browser.filter.favorites_only = only;
        self.app().set_favorites_only(only);
        self.query_view();
    }

    pub(super) fn toggle_format_filter(&mut self, label: &str) {
        let extension = label.to_ascii_lowercase();
        if !self.browser.extensions.contains(&extension) {
            return;
        }
        if let Some(position) = self
            .browser
            .filter
            .extensions
            .iter()
            .position(|active| active == &extension)
        {
            self.browser.filter.extensions.remove(position);
        } else {
            self.browser.filter.extensions.push(extension);
        }
        self.update_format_chips();
        self.query_view();
    }

    pub(super) fn rebuild_formats(&mut self) {
        self.browser.extensions = self
            .core
            .current_session()
            .and_then(|session| {
                self.core
                    .read_catalog_for(&session)
                    .folder_extensions_at_depth(session.id, session.filter.max_directory_depth)
                    .ok()
            })
            .unwrap_or_default();
        self.update_format_chips();
    }

    fn update_format_chips(&self) {
        self.ui
            .global::<App>()
            .set_active_format_count(self.browser.filter.extensions.len() as i32);
        self.browser.format_model.set_vec(
            self.browser
                .extensions
                .iter()
                .map(|extension| FormatChip {
                    label: extension.to_ascii_uppercase().into(),
                    active: self.browser.filter.extensions.contains(extension),
                })
                .collect::<Vec<_>>(),
        );
    }

    pub(super) fn toggle_favorite(&mut self, id: i64) {
        let Some(meta) = self
            .browser
            .entries
            .iter()
            .find(|entry| entry.meta.id == id)
            .map(|entry| entry.meta.clone())
            .or_else(|| actions::image_meta_for(&self.core, id))
        else {
            return;
        };
        let favorite = !meta.favorite;
        if let Err(error) = actions::set_favorite(&self.core, id, favorite) {
            self.toast(format!("收藏失败：{error}"), true);
            return;
        }
        if let Some(index) = self.entry_index(id) {
            self.browser.entries[index].meta.favorite = favorite;
            self.refresh_row(index);
        }
        if self.browser.selected == Some(id) {
            self.app().set_sel_favorite(favorite);
        }
        if self.browser.filter.favorites_only {
            self.query_view();
        }
    }

    // -----------------------------------------------------------------------
    pub(super) fn set_search(&mut self, text: String) {
        if text == self.browser.filter.query {
            return;
        }
        self.browser.filter.query = text;
        self.browser.filter.search_all_text_fields = true;
        let app = self.ui.global::<App>();
        app.set_search_loading(app.get_search_active() && self.core.current_session().is_some());
        if app.get_search_active() {
            app.set_child_assets_collapsed(false);
            app.set_child_folders_collapsed(false);
        }
        self.clear_browser_selection();
        self.browser.pending_reload = Some(Instant::now() + Duration::from_millis(320));
    }

    pub(super) fn on_columns(&mut self, columns: i32) {
        let columns = (columns.max(1) as usize).min(12);
        if columns != self.browser.columns {
            self.browser.columns = columns;
            self.browser.pending_columns = Some(Instant::now() + Duration::from_millis(120));
        }
    }

    pub(super) fn update_video(&mut self) {
        if self.page != 1 {
            self.video = None;
            self.video_pending = None;
            return;
        }
        let app = self.ui.global::<App>();
        #[cfg(windows)]
        if self.video_pending.is_some() && crate::transfer::hwnd(&self.ui).is_none() {
            return;
        }
        #[cfg(target_os = "macos")]
        if self.video_pending.is_some() && crate::macos::ns_view(self.ui.window()).is_none() {
            return;
        }
        let error = if let Some(path) = self.video_pending.take() {
            match crate::video::Player::open(self.ui.window(), &path) {
                Ok(player) => {
                    self.video = Some(player);
                    None
                }
                Err(error) => {
                    if path.metadata().is_err_and(|error| error.kind() == std::io::ErrorKind::NotFound) {
                        self.close_browser_preview();
                        self.refresh();
                        self.report_open_failure(&path, &error, true);
                        return;
                    }
                    Some(error)
                }
            }
        } else {
            self.video
                .as_mut()
                .and_then(|video| video.update(&app, self.ui.window().scale_factor()).err())
        };
        if let Some(error) = error {
            self.video = None;
            app.set_preview_loading(false);
            app.set_video_playing(false);
            app.set_video_duration(0.0);
            app.set_video_time(0.0);
            tracing::warn!(%error, "video preview failed");
            app.set_video_error("无法播放此视频。可能是格式或编码不受支持，也可能是文件无法读取。".into());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cold_grid_replaces_pending_work_and_loads_visible_cards_without_preview() {
        use std::fs;
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("grid");
        let child = root.join("album");
        fs::create_dir_all(child.join("nested")).unwrap();
        fs::create_dir(root.join("empty")).unwrap();
        let png = image::RgbaImage::from_pixel(16, 12, image::Rgba([20, 40, 80, 255]));
        for i in 0..160 {
            png.save(root.join(format!("{i:03}.png"))).unwrap();
        }
        fs::write(child.join("a.png"), b"broken").unwrap();
        png.save(child.join("b.png")).unwrap();
        png.save(child.join("nested/another.png")).unwrap();
        fs::write(child.join("notes.txt"), b"ignore").unwrap();

        let (events, event_rx) = crossbeam_channel::unbounded();
        let (thumbs, thumb_rx) = crossbeam_channel::bounded(6);
        let (renders, _render_rx) = crossbeam_channel::unbounded();
        let (probes, _probe_rx) = crossbeam_channel::unbounded();
        let core = Arc::new(AppCore::new(
            Arc::new(gimage_engine::RustImageEngine::new(Default::default())),
            Arc::new(gimage_cache::ThumbnailCache::new(temp.path().join("cache"), 1024 * 1024).unwrap()),
            gimage_catalog::Catalog::open_in_memory().unwrap(), Settings::default(),
            events, event_rx, thumbs, renders, probes, temp.path().to_owned(),
        ));
        i_slint_backend_testing::init_no_event_loop();
        let window = MainWindow::new().unwrap();
        let mut state = UiState::new(Arc::clone(&core), &window);
        let app = window.global::<App>();
        state.generation = actions::begin_scan(&core, root.canonicalize().unwrap(),
            Default::default(), Default::default(), false, false, 0);
        let wait = |s: &mut UiState, ready: &dyn Fn(&UiState) -> bool| {
            let start = Instant::now();
            loop {
                s.tick();
                if ready(s) { break; }
                assert!(start.elapsed() < Duration::from_secs(10));
                std::thread::sleep(Duration::from_millis(5));
            }
        };
        app.set_scanning(true);
        wait(&mut state, &|s| !app.get_scanning() && s.main_entry_len() == 160 && s.browser.entries.len() == 163);
        assert!(app.get_split_subassets() && app.get_child_assets_collapsed());
        assert_eq!(app.get_child_folders().row_data(0).unwrap().media, 3);
        assert_eq!(app.get_child_folders().row_data(1).unwrap().media, 0);
        assert_eq!(app.get_child_folders().row_data(1).unwrap().covers.row_count(), 0);
        state.set_folder_viewport(2..2);
        for row in [30, 4, 22, 6, 30] {
            state.update_thumbnail_viewport(row..row + 3);
        }
        let visible: Vec<_> = state.browser.entries.iter()
            .filter(|e| (30..33).contains(&e.row)).map(|e| e.meta.clone()).collect();
        assert_eq!(visible.len(), 12);
        let selected = visible.last().unwrap();
        state.select_browser_cell(selected.id, SelectionMode::Replace);
        state.tick();
        assert_eq!(app.get_active_tasks(), 1);
        let first = core.take_thumbnail().unwrap();
        assert_eq!(first.path, selected.path);
        state.request_visible_thumbnails();
        assert_eq!(core.thumbnail_progress(state.generation).unwrap().total, 20);
        let mut pending = Vec::new();
        while let Some(request) = core.take_thumbnail() {
            pending.push(request);
        }
        assert_eq!(pending.len(), 19);
        assert!(pending[..11].iter().all(|r| visible.iter().any(|m| m.path == r.path)));
        for request in pending.iter().chain([&first]) {
            core.finish_thumbnail(request, false);
        }
        state.request_visible_thumbnails();
        crate::thumbnails::spawn_thumbnail_workers(Arc::clone(&core), thumb_rx, 2);
        wait(&mut state, &|_| app.get_active_tasks() == 0);
        assert!(state.browser.entries.iter().filter(|e| (30..33).contains(&e.row)).all(|e| e.thumb.is_some()));
        assert!(app.get_sel_thumb().size().width > 0);
        // A larger view keeps the current images in place while upgrading only this screen.
        app.set_card_size_level(12);
        state.request_visible_thumbnails();
        assert!(state.browser.entries.iter().filter(|e| (30..33).contains(&e.row))
            .all(|e| e.thumb.is_some() && e.thumb_px == 320));
        wait(&mut state, &|s| s.browser.entries.iter().filter(|e| (30..33).contains(&e.row))
            .all(|e| e.thumb_px == 512));
        // Repeat the jump with workers actively consuming the queue, on untouched rows.
        for row in [9, 18, 3, 14, 18] {
            state.update_thumbnail_viewport(row..row + 3);
        }
        wait(&mut state, &|_| app.get_active_tasks() == 0);
        assert!(state.browser.entries.iter().filter(|e| (18..21).contains(&e.row)).all(|e| e.thumb.is_some() && e.thumb_px == 512));
        state.update_thumbnail_viewport(0..3);
        state.set_folder_viewport(0..2);
        wait(&mut state, &|_| app.get_active_tasks() == 0);
        assert!(app.get_child_folders().row_data(0).unwrap().covers.row_data(0).unwrap().size().width > 0);
        assert_eq!(state.browser.folder_covers[0].candidate, 1);
        assert_eq!(state.page, 0);
    }

    #[test]
    fn video_dimensions_follow_the_selected_file_and_its_probe_revision() {
        let directory = tempfile::tempdir().unwrap();
        let (events, event_rx) = crossbeam_channel::unbounded();
        let (thumbs, _thumb_rx) = crossbeam_channel::unbounded();
        let (renders, _render_rx) = crossbeam_channel::unbounded();
        let (probes, _probe_rx) = crossbeam_channel::unbounded();
        let core = Arc::new(AppCore::new(
            Arc::new(gimage_engine::RustImageEngine::new(gimage_core::EngineOptions::default())),
            Arc::new(gimage_cache::ThumbnailCache::new(directory.path().join("thumbs"), 1024 * 1024).unwrap()),
            gimage_catalog::Catalog::open_in_memory().unwrap(), Settings::default(),
            events, event_rx, thumbs, renders, probes, directory.path().to_path_buf(),
        ));
        i_slint_backend_testing::init_no_event_loop();
        let window = MainWindow::new().unwrap();
        let mut state = UiState::new(core, &window);
        let app = window.global::<App>();
        for id in [10, 11] {
            let file_name = format!("{id}.mp4");
            state.browser.entries.push(Entry {
                meta: ImageMeta {
                    id,
                    path: directory.path().join(&file_name),
                    dir: directory.path().to_path_buf(),
                    file_name,
                    width: None,
                    height: None,
                    modified_ns: 1,
                    size_bytes: 1,
                    format: ImageFormat::Other("mp4".into()),
                    orientation: 1,
                    favorite: false,
                    missing: false,
                },
                ratio: None, thumb_px: 0, thumb: None, state: 0, error: None, row: 0, col: 0,
            });
        }
        let probe = |video_dimensions| AssetDetails {
            video_dimensions,
            description: Vec::new(),
            created: "—".into(), accessed: "—".into(), encoding: "—".into(),
            dpi: "—".into(), depth: "—".into(), exif: "—".into(),
        };
        state.browser.details_active = true;
        state.select(10);
        let first_revision = state.browser.details_request.as_ref().unwrap().0;
        assert_eq!(app.get_sel_dims().as_str(), "尺寸未知");
        state.finish_asset_details(first_revision, probe(Some((640, 320))));
        assert_eq!(app.get_sel_dims().as_str(), "640 × 320");

        state.open_preview(10);
        assert_eq!(state.browser.details_request.as_ref().unwrap().0, first_revision);
        assert_eq!(app.get_sel_dims().as_str(), "640 × 320");
        state.set_page(0);
        state.select(10);
        assert_eq!(app.get_sel_dims().as_str(), "640 × 320");

        state.browser.details_active = true;
        state.open_preview(11);
        let second_revision = state.browser.details_request.as_ref().unwrap().0;
        assert_ne!(first_revision, second_revision);
        assert_eq!(app.get_sel_dims().as_str(), "尺寸未知");
        state.finish_asset_details(first_revision, probe(Some((640, 320))));
        assert_eq!(app.get_sel_dims().as_str(), "尺寸未知");
        state.finish_asset_details(second_revision, probe(Some((720, 480))));
        assert_eq!(app.get_sel_dims().as_str(), "720 × 480");

        state.browser.details_active = true;
        state.browser.entries[1].meta.modified_ns += 1;
        state.select(11);
        assert_eq!(app.get_sel_dims().as_str(), "尺寸未知");
        let changed_revision = state.browser.details_request.as_ref().unwrap().0;
        state.finish_asset_details(changed_revision, probe(None));
        assert_eq!(app.get_sel_dims().as_str(), "尺寸未知");
    }
}
