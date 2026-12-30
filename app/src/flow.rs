use super::*;
use crate::Placement;
use super::browser::GridItem;
use gimage_core::BrowserLayout;

#[derive(Clone, Copy, PartialEq)]
struct FlowMetrics {
    width: f32,
    card: f32,
    columns: usize,
    folders: usize,
    gap: f32,
    label: f32,
}

#[derive(Default)]
pub(in crate::ui) struct Flow {
    tiles: Vec<Placement>,
    metrics: Option<FlowMetrics>,
    layout: Option<BrowserLayout>,
    column_tops: Vec<f32>,
    committed: usize,
    asset_ids: Vec<i64>,
    // Tops are monotone, bottoms need not be (a tall portrait can span many cards).
    max_bottom: Vec<f32>,
    pub(in crate::ui) visible: Vec<usize>,
    pub(in crate::ui) nearby: Vec<usize>,
    scratch_visible: Vec<usize>,
    scratch_nearby: Vec<usize>,
    size: (f32, f32),
    label: f32,
    placements: Rc<PlacementModel>,
    pub(super) resident: Vec<usize>,
    mount_window: Option<(f32, f32)>,
    first_paint: Option<Instant>,
    last_top: Option<f32>,
    last_scroll: Option<Instant>,
    pub(in crate::ui) pending: Option<Instant>,
}

#[derive(Default)]
struct PlacementModel {
    rows: std::cell::RefCell<Vec<Placement>>,
    notify: slint::ModelNotify,
}

impl Model for PlacementModel {
    type Data = Placement;

    fn row_count(&self) -> usize { self.rows.borrow().len() }
    fn row_data(&self, row: usize) -> Option<Placement> { self.rows.borrow().get(row).cloned() }
    fn model_tracker(&self) -> &dyn slint::ModelTracker { &self.notify }
}

fn update_placements(model: &PlacementModel, tiles: &[Placement], folders: usize) {
    if tiles.is_empty() {
        let len = {
            let mut rows = model.rows.borrow_mut();
            let len = rows.len();
            rows.clear();
            len
        };
        if len > 0 {
            model.notify.row_removed(0, len);
        }
        return;
    }
    if model.row_count() == 0 {
        model.rows.borrow_mut().extend_from_slice(tiles);
        model.notify.row_added(0, tiles.len());
        return;
    }

    // Recycle departing off-screen slots in place instead of removing from
    // index 0: Slint's Repeater marks every shifted tail instance dirty on a
    // front removal, and destroying/recreating items also forces AccessKit to
    // rebuild the window tree.
    let mut changed = Vec::new();
    let mut append = Vec::new();
    let mut tail_removed = 0;
    let new_len;
    let added_start;
    {
        let mut rows = model.rows.borrow_mut();
        let mut placed = vec![false; tiles.len()];
        let mut free_folders = Vec::new();
        let mut free_assets = Vec::new();
        for (row_idx, row) in rows.iter_mut().enumerate() {
            if let Ok(tile_idx) = tiles.binary_search_by_key(&row.slot, |tile| tile.slot) {
                placed[tile_idx] = true;
                if *row != tiles[tile_idx] {
                    *row = tiles[tile_idx].clone();
                    changed.push(row_idx);
                }
            } else if (row.slot as usize) < folders {
                free_folders.push(row_idx);
            } else {
                free_assets.push(row_idx);
            }
        }
        for (tile_idx, tile) in tiles.iter().enumerate() {
            if placed[tile_idx] {
                continue;
            }
            let is_folder = (tile.slot as usize) < folders;
            let slot = if is_folder {
                free_folders.pop().or_else(|| free_assets.pop())
            } else {
                free_assets.pop().or_else(|| free_folders.pop())
            };
            if let Some(row_idx) = slot {
                rows[row_idx] = tile.clone();
                changed.push(row_idx);
            } else {
                append.push(tile.clone());
            }
        }
        added_start = rows.len();
        if !append.is_empty() {
            rows.extend(append.iter().cloned());
            new_len = rows.len();
        } else {
            let mut unused = free_folders;
            unused.extend(free_assets);
            if unused.is_empty() {
                new_len = rows.len();
            } else {
                unused.sort_unstable();
                tail_removed = unused.len();
                new_len = rows.len() - tail_removed;
                let tail_start = unused.partition_point(|&idx| idx < new_len);
                let tail_unused = &unused[tail_start..];
                let mut dst = unused[..tail_start].iter().copied();
                for src in new_len..rows.len() {
                    if tail_unused.binary_search(&src).is_ok() {
                        continue;
                    }
                    if let Some(target) = dst.next() {
                        rows[target] = rows[src].clone();
                        changed.push(target);
                    }
                }
                rows.truncate(new_len);
                changed.retain(|&idx| idx < new_len);
            }
        }
    }
    for idx in changed {
        model.notify.row_changed(idx);
    }
    if !append.is_empty() {
        model.notify.row_added(added_start, append.len());
    } else if tail_removed > 0 {
        model.notify.row_removed(new_len, tail_removed);
    }
}

impl Flow {
    // Wait for a quiet interval so a burst of cache hits produces one reflow.
    pub(in crate::ui) fn defer_reflow(&mut self, index: usize) {
        if self.metrics.is_some_and(|m| index + m.folders < self.committed) { return; }
        self.pending = Some(Instant::now() + Duration::from_millis(260));
    }

    pub(in crate::ui) fn next_due(&self) -> Option<Instant> {
        let pending_due = self.pending.map(|due| match self.last_scroll {
            Some(last) => due.max(last + Duration::from_millis(170)),
            None => due,
        });
        match (self.first_paint, pending_due) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (Some(a), None) | (None, Some(a)) => Some(a),
            (None, None) => None,
        }
    }

    fn place(&mut self, x: f32, y: f32, w: f32, h: f32) {
        let m = self.metrics.unwrap();
        let slot = self.tiles.len();
        let row = slot / m.columns;
        let col = (slot % m.columns).saturating_sub(m.folders.saturating_sub(row * m.columns));
        self.tiles.push(Placement { slot: slot as i32, row: row as i32, col: col as i32, x, y, w, h });
        self.max_bottom.push(self.max_bottom.last().copied().unwrap_or(0.).max(y + h));
    }

    fn build(layout: BrowserLayout, metrics: FlowMetrics, ratios: &[f32]) -> Self {
        let FlowMetrics { width, card, columns, folders, gap, label } = metrics;
        let mut flow = Self {
            size: (width, card), label, metrics: Some(metrics), layout: Some(layout),
            ..Default::default()
        };
        let stride = card * 0.74 + 1. + label + gap;
        for i in 0..folders {
            flow.place((i % columns) as f32 * (card + gap), (i / columns) as f32 * stride, card, stride - gap);
        }
        flow.column_tops = vec![folders.div_ceil(columns) as f32 * stride; columns];
        flow.append(ratios);
        flow
    }

    // A short final justified row stays as published; new pages start a new row.
    fn append(&mut self, ratios: &[f32]) {
        let FlowMetrics { width, card, columns, gap, label, .. } = self.metrics.unwrap();
        if self.layout == Some(BrowserLayout::Masonry) {
            let w = ((width + gap) / columns as f32 - gap).max(1.);
            for &ratio in ratios {
                let (i, &top) = self.column_tops.iter().enumerate()
                    .min_by(|a, b| a.1.total_cmp(b.1)).unwrap();
                let h = w / ratio + label;
                self.place(i as f32 * (w + gap), top, w, h);
                self.column_tops[i] += h + gap;
            }
        } else {
            let mut y = self.column_tops[0];
            let mut start = 0;
            let mut sum = 0.;
            for (i, r) in ratios.iter().enumerate() {
                sum += r;
                let room = width - gap * (i - start) as f32;
                if sum * card < room && room > gap && i + 1 < ratios.len() { continue; }
                let height = (room / sum).min(card);
                let mut x = 0.;
                for ratio in &ratios[start..=i] {
                    let w = ratio * height;
                    self.place(x, y, w, height + label);
                    x += w + gap;
                }
                y += height + label + gap;
                start = i + 1;
                sum = 0.;
            }
            self.column_tops[0] = y;
        }
    }

    // Freeze the geometry of all cards ever mounted in this browsing session.
    fn commit_through(&mut self, end: usize) {
        self.committed = self.committed.max(end.min(self.tiles.len()));
        if self.layout == Some(BrowserLayout::Justified) && self.committed > 0 {
            let y = self.tiles[self.committed - 1].y;
            while self.committed < self.tiles.len() && self.tiles[self.committed].y == y {
                self.committed += 1;
            }
        }
    }

    fn reflow_tail(&mut self, ratios: &[f32]) {
        let m = self.metrics.unwrap();
        let cut = self.committed.max(m.folders).min(self.tiles.len());
        self.tiles.truncate(cut);
        self.max_bottom.truncate(cut);
        let stride = m.card * 0.74 + 1. + m.label + m.gap;
        self.column_tops.fill(m.folders.div_ceil(m.columns) as f32 * stride);
        if self.layout == Some(BrowserLayout::Masonry) {
            let w = ((m.width + m.gap) / m.columns as f32 - m.gap).max(1.);
            for p in &self.tiles[m.folders..] {
                let col = (p.x / (w + m.gap)).round() as usize;
                self.column_tops[col.min(m.columns - 1)] = p.y + p.h + m.gap;
            }
        } else if cut > m.folders {
            let p = &self.tiles[cut - 1];
            self.column_tops[0] = p.y + p.h + m.gap;
        }
        self.append(&ratios[cut - m.folders..]);
        self.pending = None;
        self.mount_window = None;
    }

    pub(super) fn edge(&self, slot: usize) -> Option<f32> {
        self.tiles.get(slot).map(|p| p.w.max(p.h - self.label))
    }

    // Keep a guard band around the viewport so each pixel of scrolling does
    // not insert/remove Slint repeaters or evict recently displayed images.
    fn next_mount_window(&self, top: f32, bottom: f32) -> Option<(f32, f32)> {
        let padding = ((bottom - top) * 0.75).max(self.size.1).min(640.);
        let margin = padding * 0.35;
        if self.mount_window.is_some_and(|(low, high)| {
            (low <= 0. || top >= low + margin) && bottom <= high - margin
        }) {
            None
        } else {
            Some(((top - padding).max(0.), bottom + padding))
        }
    }

    fn intersecting(&self, top: f32, bottom: f32) -> impl Iterator<Item = &Placement> {
        let start = self.max_bottom.partition_point(|&y| y <= top);
        self.tiles[start..]
            .iter()
            .take_while(move |p| p.y < bottom)
            .filter(move |p| p.y + p.h > top)
    }

    pub(in crate::ui) fn reveal(&self, app: &App<'_>, slot: usize) {
        if let Some(p) = self.tiles.get(slot) {
            app.set_reveal_top(p.y);
            app.set_reveal_height(p.h);
            app.set_reveal_sequence(app.get_reveal_sequence().wrapping_add(1));
        }
    }

    /// Find the visually closest tile directly below (`down = true`) or above
    /// (`down = false`) `slot` in Masonry or Justified flow layouts.
    pub(in crate::ui) fn vertical_neighbor(&self, slot: usize, down: bool) -> Option<usize> {
        let current = self.tiles.get(slot)?;
        let cx = current.x + current.w * 0.5;
        let current_bottom = current.y + current.h;
        let mut best: Option<(bool, f32, f32, usize)> = None;
        for tile in &self.tiles {
            let idx = tile.slot as usize;
            if idx == slot {
                continue;
            }
            let dy = if down {
                if tile.y < current_bottom - 2.0 {
                    continue;
                }
                (tile.y - current_bottom).max(0.0)
            } else {
                let tile_bottom = tile.y + tile.h;
                if tile_bottom > current.y + 2.0 {
                    continue;
                }
                (current.y - tile_bottom).max(0.0)
            };
            // Strongly prefer tiles overlapping the same column / horizontal span.
            let overlaps = tile.x < current.x + current.w && tile.x + tile.w > current.x;
            let dx = ((tile.x + tile.w * 0.5) - cx).abs();
            // Score: prioritize immediate adjacent row/column distance while favoring overlap.
            let score = dy + dx * if overlaps { 0.4 } else { 1.8 };
            let candidate = (!overlaps, score, dy, idx);
            if best.is_none_or(|b| {
                (candidate.0, candidate.1, candidate.2) < (b.0, b.1, b.2)
            }) {
                best = Some(candidate);
            }
        }
        best.map(|(_, _, _, idx)| idx)
    }
}

fn layout_ratio(entry: &Entry) -> f32 {
    let (w, h) = oriented_dimensions(&entry.meta);
    let ratio = if w > 0 && h > 0 { w as f32 / h as f32 } else { entry.ratio.unwrap_or(1.) };
    ratio.clamp(0.05, 20.)
}

impl UiState {
    pub(in crate::ui) fn change_view(&mut self) {
        let app = self.ui.global::<App>();
        let mut settings = self.core.settings_snapshot();
        settings.hide_filenames = app.get_hide_filenames();
        settings.compact_layout = app.get_compact_layout();
        settings.card_size_level = app.get_card_size_level() as u8;
        if settings == *self.core.settings.read() {
            return;
        }
        self.core.update_settings(settings.clone());
        if let Err(error) = settings.save(&gimage_core::paths::settings_path()) {
            self.core.toast(format!("无法保存视图设置：{error}"), true);
        }
        self.browser.pending_columns = Some(Instant::now() + Duration::from_millis(100));
    }

    pub(in crate::ui) fn change_layout(&mut self, index: i32) {
        let layout = match index {
            1 => BrowserLayout::Masonry,
            2 => BrowserLayout::Justified,
            _ => BrowserLayout::Grid,
        };
        let mut settings = self.core.settings_snapshot();
        if settings.browser_layout == layout {
            return;
        }
        settings.browser_layout = layout;
        self.core.update_settings(settings.clone());
        if let Err(error) = settings.save(&gimage_core::paths::settings_path()) {
            self.core.toast(format!("无法保存浏览布局：{error}"), true);
        }
        let app = self.ui.global::<App>();
        let slot = self
            .focused_item()
            .and_then(|item| self.grid_index(&item, false))
            .or_else(|| {
                self.browser
                    .flow
                    .visible
                    .first()
                    .map(|i| i + app.get_file_grid_prefix() as usize)
            })
            .unwrap_or(self.browser.visible_rows.start * self.browser.columns);
        app.set_browser_layout(layout as i32);
        app.set_reveal_grid_index(slot as i32);
        self.rebuild_rows();
        self.browser.flow.reveal(&self.ui.global::<App>(), slot);
    }

    pub(in crate::ui) fn flow_scroll_anchor(&self) -> Option<(GridItem, f32)> {
        let app = self.ui.global::<App>();
        if app.get_browser_layout() == 0 || self.browser.restore_file_scroll.is_some() {
            return None;
        }
        let top = (-app.get_file_grid_scroll()).max(0.);
        let mut visible = self.browser.flow.intersecting(top, top + app.get_file_grid_height());
        let first = visible.next()?;
        // Prefer a tile whose top is on screen. A tall tile clipped by the
        // viewport can later grow or shrink, invalidating an offset inside it.
        let tile = if first.y >= top { first } else {
            visible.find(|tile| tile.y >= top).unwrap_or(first)
        };
        Some((self.grid_item(tile.slot as usize, false)?, top - tile.y))
    }

    pub(in crate::ui) fn restore_flow_anchor(&mut self, anchor: Option<(GridItem, f32)>) {
        if let Some((item, offset)) = anchor
            && let Some(slot) = self.grid_index(&item, false)
            && let Some(tile) = self.browser.flow.tiles.get(slot)
        {
            self.restore_scroll_offset(false, (tile.y + offset.min((tile.h - 1.).max(0.))).max(0.));
            self.flow_viewport();
        }
    }

    pub(in crate::ui) fn flow_geometry_matches(&self) -> bool {
        let app = self.ui.global::<App>();
        let width = app.get_file_grid_width();
        let card = app.get_card_size().min(width).max(1.);
        let folders = app.get_file_grid_prefix() as usize;
        let flow = &self.browser.flow;
        self.browser.rows_columns == self.browser.columns.max(1) && self.browser.rows_folders == folders
            && flow.layout == Some(self.core.settings.read().browser_layout)
            && flow.tiles.len() == folders + self.main_entry_len()
            && flow.metrics.is_some_and(|m| (m.width - width).abs() < 0.5
                && (m.card - card).abs() < 0.5 && m.columns == self.browser.columns.max(1)
                && m.folders == folders && m.gap == app.get_card_gap() && m.label == app.get_label_height())
    }

    pub(in crate::ui) fn rebuild_flow(&mut self) {
        let app = self.ui.global::<App>();
        let layout = self.core.settings.read().browser_layout;
        if layout == BrowserLayout::Grid {
            self.browser.flow = Flow::default();
            app.set_placements(ModelRc::default());
            self.request_visible_thumbnails();
            return;
        }
        let width = app.get_file_grid_width();
        // The flow ScrollView measures only after the first page mounts it.
        if self.browser.entries.is_empty() {
            self.browser.flow = Flow::default();
            app.set_placements(ModelRc::default());
            app.set_flow_height(0.);
            return;
        }
        if width <= 1. { return; }
        let card = app.get_card_size().min(app.get_file_grid_width()).max(1.);
        let columns = self.browser.rows_columns.max(1);
        let folders = app.get_file_grid_prefix() as usize;
        let metrics = FlowMetrics { width, card, columns, folders, gap: app.get_card_gap(), label: app.get_label_height() };
        let previous = &self.browser.flow;
        let initial = previous.tiles.is_empty();
        // Keep established geometry during redundant model rebuilds whenever
        // the layout and ordered identity prefix are unchanged.
        if !initial && previous.layout == Some(layout) && previous.metrics == Some(metrics)
            && previous.tiles.len() == previous.asset_ids.len() + folders
            && !previous.asset_ids.is_empty()
            && previous.asset_ids.len() <= self.main_entry_len()
            && previous.asset_ids.iter().zip(&self.browser.entries).all(|(&id, e)| id == e.meta.id) {
            let offset = previous.asset_ids.len();
            self.append_flow(offset);
            return;
        }
        let ratios: Vec<_> = self.browser.entries[..self.main_entry_len()].iter().map(layout_ratio).collect();
        let anchor = previous.pending.and_then(|_| self.flow_scroll_anchor());
        let anchor = anchor.and_then(|(item, inside)| self.grid_index(&item, false).map(|slot| (slot, inside)));
        let mut next = Flow::build(layout, metrics, &ratios);
        next.asset_ids = self.browser.entries[..self.main_entry_len()].iter().map(|entry| entry.meta.id).collect();
        next.placements = Rc::clone(&previous.placements);
        next.resident = std::mem::take(&mut self.browser.flow.resident);
        next.first_paint = if initial {
            Some(Instant::now() + Duration::from_millis(220))
        } else {
            self.browser.flow.first_paint
        };
        next.last_top = self.browser.flow.last_top;
        next.last_scroll = self.browser.flow.last_scroll;
        self.browser.flow = next;
        app.set_flow_height(
            self.browser.flow.max_bottom.last().copied().unwrap_or(0.) + app.get_card_gap(),
        );
        if initial {
            app.set_placements(ModelRc::new(Rc::clone(&self.browser.flow.placements)));
        }
        if let Some((slot, inside)) = anchor
            && let Some(tile) = self.browser.flow.tiles.get(slot)
        {
            self.restore_scroll_offset(false, (tile.y + inside.min((tile.h - 1.).max(0.))).max(0.));
        }
        self.flow_viewport();
    }

    pub(in crate::ui) fn append_flow(&mut self, offset: usize) {
        let app = self.ui.global::<App>();
        let folders = app.get_file_grid_prefix() as usize;
        if self.browser.flow.asset_ids.len() == self.main_entry_len()
            && self.browser.flow.tiles.len() == self.main_entry_len() + folders {
            self.flow_viewport();
            return;
        }
        if self.browser.flow.metrics.is_none_or(|m| m.folders != folders)
            || self.browser.flow.tiles.len() != offset + folders || self.browser.flow.asset_ids.len() != offset {
            self.rebuild_flow();
            return;
        }
        let ratios: Vec<_> = self.browser.entries[offset..self.main_entry_len()].iter().map(layout_ratio).collect();
        self.browser.flow.append(&ratios);
        let main = self.main_entry_len();
        self.browser.flow.asset_ids.extend(self.browser.entries[offset..main].iter().map(|entry| entry.meta.id));
        self.browser.flow.mount_window = None;
        self.publish_flow_extent();
        self.flow_viewport();
    }

    fn publish_flow_extent(&self) {
        let app = self.ui.global::<App>();
        app.set_flow_height(self.browser.flow.max_bottom.last().copied().unwrap_or(0.) + app.get_card_gap());
    }

    pub(in crate::ui) fn tick_flow(&mut self, now: Instant) {
        if self.page != 0 || self.browser.entries.is_empty() { return; }
        let flow = &self.browser.flow;
        let initial_due = flow.first_paint.is_some_and(|deadline| {
            self.browser.restore_file_scroll.is_none()
                && (now >= deadline || (!flow.visible.is_empty()
                    && flow.visible.iter().all(|&i| self.browser.entries.get(i).is_some_and(Entry::has_layout_ratio))))
        });
        let scroll_idle = flow.last_scroll.is_none_or(|last| now.saturating_duration_since(last) >= Duration::from_millis(170));
        if (initial_due || (scroll_idle && flow.pending.is_some_and(|due| now >= due))) && flow.pending.is_some() {
            let ratios: Vec<_> = self.browser.entries[..self.main_entry_len()].iter().map(layout_ratio).collect();
            self.browser.flow.reflow_tail(&ratios);
            self.publish_flow_extent();
            self.flow_viewport();
        } else if initial_due {
            self.flow_viewport();
        }
    }

    pub(in crate::ui) fn flow_viewport(&mut self) {
        let app = self.ui.global::<App>();
        if app.get_browser_layout() == 0 || self.page != 0 || self.browser.entries.is_empty() {
            return;
        }
        let width = app.get_file_grid_width();
        if width <= 1. || app.get_file_grid_height() <= 1. { return; }
        if self.browser.flow.tiles.is_empty() {
            self.rebuild_flow();
            return;
        }
        let flow = &mut self.browser.flow;
        let now = Instant::now();
        if (flow.size.0 - width).abs() > 0.5 && self.browser.pending_columns.is_none() {
            self.browser.pending_columns = Some(now + Duration::from_millis(100));
        }
        let top = -app.get_file_grid_scroll();
        if flow.last_top.replace(top).is_some_and(|old| (old - top).abs() > 0.5) {
            flow.last_scroll = Some(now);
        }
        let bottom = top + app.get_file_grid_height().max(1.);
        let folders = app.get_file_grid_prefix() as usize;
        let mut visible = std::mem::take(&mut flow.scratch_visible);
        let mut nearby = std::mem::take(&mut flow.scratch_nearby);
        visible.clear();
        nearby.clear();
        let mut folder_range = folders..folders;
        for p in flow.intersecting(top - flow.size.1, bottom + flow.size.1) {
            let slot = p.slot as usize;
            if slot < folders {
                if folder_range.is_empty() {
                    folder_range.start = slot;
                }
                folder_range.end = slot + 1;
            } else {
                let index = slot - folders;
                if p.y < bottom && p.y + p.h > top {
                    visible.push(index);
                } else {
                    nearby.push(index);
                }
            }
        }
        let ready = visible.iter().all(|&i| self.browser.entries.get(i).is_some_and(Entry::has_layout_ratio));
        if self.browser.restore_file_scroll.is_none()
            && flow.first_paint.is_some_and(|deadline| now >= deadline || (ready && flow.pending.is_none()))
        {
            flow.first_paint = None;
        }
        let old = if flow.first_paint.is_none()
            && let Some((low, high)) = flow.next_mount_window(top, bottom)
        {
            let tiles: Vec<_> = flow.intersecting(low, high).cloned().collect();
            let resident = tiles.iter()
                .filter_map(|tile| (tile.slot as usize).checked_sub(folders))
                .collect();
            if let Some(last) = tiles.last() { flow.commit_through(last.slot as usize + 1); }
            update_placements(&flow.placements, &tiles, folders);
            flow.mount_window = Some((low, high));
            std::mem::replace(&mut flow.resident, resident)
        } else {
            Vec::new()
        };

        let changed = flow.visible != visible || flow.nearby != nearby;
        flow.scratch_visible = std::mem::replace(&mut flow.visible, visible);
        flow.scratch_nearby = std::mem::replace(&mut flow.nearby, nearby);
        for i in old {
            if self.browser.selected_index != Some(i)
                && self.browser.flow.resident.binary_search(&i).is_err()
                && let Some(entry) = self.browser.entries.get_mut(i)
                && entry.thumb.take().is_some()
            {
                entry.state = 0;
                self.refresh_row(i);
            }
        }
        if folders > 0 && self.browser.visible_folders != folder_range {
            self.set_folder_viewport(folder_range);
        } else if changed {
            self.request_visible_thumbnails();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn late_ratios_and_pagination_preserve_every_mounted_card() {
        let metrics = FlowMetrics { width: 920., card: 176., columns: 5, folders: 3, gap: 8., label: 27. };
        for layout in [BrowserLayout::Masonry, BrowserLayout::Justified] {
            let mut ratios = vec![1.; 300];
            let mut flow = Flow::build(layout, metrics, &ratios);
            flow.commit_through(53);
            let fixed = flow.tiles[..flow.committed].to_vec();
            for (i, ratio) in ratios.iter_mut().enumerate() { *ratio = [0.4, 2.5, 1.2][i % 3]; }
            flow.reflow_tail(&ratios);
            assert_eq!(&flow.tiles[..fixed.len()], fixed.as_slice());
            assert!(flow.tiles[fixed.len()..].iter().any(|p| (p.w / (p.h - metrics.label) - 1.).abs() > 0.1));
            let previous = flow.tiles.clone();
            flow.append(&ratios);
            assert_eq!(&flow.tiles[..previous.len()], previous.as_slice());
            assert!(flow.tiles.windows(2).all(|w| w[0].y <= w[1].y));
            assert!(flow.max_bottom.windows(2).all(|w| w[0] <= w[1]));
            for i in (0..flow.tiles.len()).step_by(17) {
                let p = &flow.tiles[i];
                assert!(flow.intersecting(p.y, p.y + 1.).any(|t| t.slot == p.slot));
            }
        }
    }

    #[test]
    #[ignore = "timing benchmark, run explicitly in release mode"]
    fn benchmark_incremental_pages() {
        let metrics = FlowMetrics { width: 920., card: 176., columns: 5, folders: 3, gap: 8., label: 27. };
        let ratios: Vec<_> = (0..30000).map(|i| [0.45, 1., 1.8, 2.2][i % 4]).collect();
        for layout in [BrowserLayout::Masonry, BrowserLayout::Justified] {
            let start = Instant::now();
            for n in (300..=ratios.len()).step_by(300) {
                std::hint::black_box(Flow::build(layout, metrics, &ratios[..n]));
            }
            let old = start.elapsed();
            let start = Instant::now();
            let mut flow = Flow::build(layout, metrics, &ratios[..300]);
            for page in ratios[300..].chunks(300) { flow.append(page); }
            std::hint::black_box(&flow);
            let new = start.elapsed();
            println!("{layout:?}: 100 pages/30k cards, full rebuild {old:?}, incremental {new:?}");
            assert_eq!(flow.tiles.len(), ratios.len() + metrics.folders);
            assert!(new < old);
        }
    }

    #[test]
    fn buffered_scroll_covers_viewport_without_repeated_model_updates() {
        let ratios: Vec<_> = (0..2400).map(|i| [0.45, 1., 1.4, 2.2][i % 4]).collect();
        for layout in [BrowserLayout::Masonry, BrowserLayout::Justified] {
            let mut flow = Flow::build(
                layout,
                FlowMetrics { width: 1140., card: 184., columns: 6, folders: 8, gap: 8., label: 27. },
                &ratios,
            );
            let height = 680.;
            let mut old_changes = 0;
            let mut updates = 0;
            let mut previous = Vec::new();
            let mut previous_mount = Vec::new();
            let mut old_mutations = 0;
            let mut mutations = 0;
            let update_count = |old: &[i32], next: &[i32]| {
                old.iter().filter(|&slot| next.binary_search(slot).is_err()).count()
                    + next.iter().filter(|&slot| old.binary_search(slot).is_err()).count()
            };
            // Slow forward scroll, reverse, then a large scrollbar jump.
            for top in (0..240).chain((0..240).rev()).map(|i| i as f32 * 24.)
                .chain([9000., 400.])
            {
                let bottom = top + height;
                let old: Vec<_> = flow.intersecting(top - flow.size.1, bottom + flow.size.1)
                    .map(|p| p.slot).collect();
                if old != previous {
                    old_changes += 1;
                    old_mutations += update_count(&previous, &old);
                    previous = old;
                }
                if let Some((low, high)) = flow.next_mount_window(top, bottom) {
                    let tiles: Vec<_> = flow.intersecting(low, high).cloned().collect();
                    let next: Vec<_> = tiles.iter().map(|p| p.slot).collect();
                    mutations += update_count(&previous_mount, &next);
                    previous_mount = next;
                    update_placements(&flow.placements, &tiles, 8);
                    flow.mount_window = Some((low, high));
                    updates += 1;
                }
                let mut mounted: Vec<_> = flow.placements.iter().map(|p| p.slot).collect();
                mounted.sort_unstable();
                assert!(mounted.windows(2).all(|pair| pair[0] < pair[1]), "slots must stay unique");
                assert!(flow.intersecting(top, bottom).all(|p| mounted.binary_search(&p.slot).is_ok()));
                assert!(mounted.len() < 150, "must keep virtualization bounded");
            }
            println!("{layout:?}: model updates {old_changes} -> {updates}, row mutations {old_mutations} -> {mutations}");
            assert!(updates * 2 < old_changes, "scroll should batch placement changes");
        }
    }

    #[test]
    fn large_compact_tiles_fit_with_no_filename_strip() {
        for layout in [BrowserLayout::Masonry, BrowserLayout::Justified] {
            let flow = Flow::build(
                layout,
                FlowMetrics { width: 421., card: 421., columns: 1, folders: 1, gap: 3., label: 0. },
                &[1.8, 0.6, 1.],
            );
            for (p, ratio) in flow.tiles[1..].iter().zip([1.8, 0.6, 1.]) {
                assert!(p.x + p.w <= 421.001);
                assert!((p.w / p.h - ratio).abs() < 0.001);
            }
            assert_eq!(flow.tiles[1].y, flow.tiles[0].h + 3.);
        }
    }

    #[test]
    fn masonry_uses_shortest_column_and_keeps_tall_cards_visible() {
        let flow = Flow::build(
            BrowserLayout::Masonry,
            FlowMetrics { width: 208., card: 100., columns: 2, folders: 0, gap: 8., label: 27. },
            &[0.25, 2., 1., 1.],
        );
        let tiles = &flow.tiles;
        assert!(tiles.iter().all(|p| p.w == 100.));
        assert_eq!(tiles[0].h, 400. + 27.);
        assert_eq!(tiles[2].x, 108.);
        assert_eq!(tiles[2].y, 50. + 27. + 8.);
        assert_eq!(
            flow.intersecting(110., 150.)
                .map(|p| p.slot)
                .collect::<Vec<_>>(),
            [0, 2]
        );
    }

    #[test]
    fn justified_rows_fill_width_except_short_final_row() {
        let flow = Flow::build(
            BrowserLayout::Justified,
            FlowMetrics { width: 320., card: 100., columns: 2, folders: 1, gap: 8., label: 27. },
            &[2., 1., 1., 0.5],
        );
        let tiles = &flow.tiles[1..];
        assert_eq!((tiles[0].row, tiles[0].col), (0, 0));
        assert_eq!((tiles[1].row, tiles[1].col), (1, 0));
        assert!(tiles[0].y > flow.tiles[0].h);
        assert_eq!(tiles[0].h, tiles[2].h);
        assert_eq!(tiles[0].w, 2. * tiles[1].w);
        assert_eq!(tiles[2].x + tiles[2].w, 320.);
        assert_eq!(tiles[3].x, 0.);
        assert_eq!(tiles[3].w, 50.);
        assert_eq!(tiles[3].h, 100. + 27.);
    }

    #[test]
    fn placement_recycling_keeps_surviving_indices_and_avoids_front_removals() {
        let tile = |slot: i32| Placement {
            slot,
            row: slot,
            col: 0,
            x: 0.,
            y: slot as f32 * 100.,
            w: 100.,
            h: 90.,
        };
        let model = PlacementModel::default();
        let initial: Vec<_> = (0..10).map(tile).collect();
        update_placements(&model, &initial, 2);
        assert_eq!(model.iter().map(|p| p.slot).collect::<Vec<_>>(), (0..10).collect::<Vec<_>>());

        // Scroll forward with the same count: surviving slots 4..10 stay at
        // indices 4..10, while entering slots 10..14 recycle indices 0..4.
        let shifted: Vec<_> = (4..14).map(tile).collect();
        update_placements(&model, &shifted, 2);
        assert_eq!(model.row_count(), 10);
        for slot in 4..10 {
            assert_eq!(model.row_data(slot as usize).unwrap().slot, slot);
        }
        let mut all: Vec<_> = model.iter().map(|p| p.slot).collect();
        all.sort_unstable();
        assert_eq!(all, (4..14).collect::<Vec<_>>());

        // Shrink the window: tail elements move into gaps so only tail indices are removed.
        let shrunk: Vec<_> = (6..11).map(tile).collect();
        update_placements(&model, &shrunk, 2);
        assert_eq!(model.row_count(), 5);
        let mut all: Vec<_> = model.iter().map(|p| p.slot).collect();
        all.sort_unstable();
        assert_eq!(all, (6..11).collect::<Vec<_>>());

        // Grow back up: appends at the tail without disturbing existing indices.
        let grown: Vec<_> = (6..15).map(tile).collect();
        let before: Vec<_> = model.iter().map(|p| p.slot).collect();
        update_placements(&model, &grown, 2);
        assert_eq!(model.row_count(), 9);
        assert_eq!(model.iter().take(5).map(|p| p.slot).collect::<Vec<_>>(), before);
        let mut all: Vec<_> = model.iter().map(|p| p.slot).collect();
        all.sort_unstable();
        assert_eq!(all, (6..15).collect::<Vec<_>>());
    }

    #[test]
    fn vertical_neighbor_follows_visual_columns_in_masonry_and_justified() {
        // Masonry with 2 columns: slot 0 is tall (col 0), slot 1 is short (col 1),
        // slot 2 lands under slot 1 (col 1), slot 3 lands under slot 2 (col 1).
        let masonry = Flow::build(
            BrowserLayout::Masonry,
            FlowMetrics { width: 208., card: 100., columns: 2, folders: 0, gap: 8., label: 27. },
            &[0.25, 2., 1., 1.],
        );
        assert_eq!(masonry.vertical_neighbor(1, true), Some(2));
        assert_eq!(masonry.vertical_neighbor(2, false), Some(1));
        assert_eq!(masonry.vertical_neighbor(2, true), Some(3));
        assert_eq!(masonry.vertical_neighbor(1, false), None);

        // Justified rows: 2 rows of items; moving down from row 0 lands on row 1.
        let justified = Flow::build(
            BrowserLayout::Justified,
            FlowMetrics { width: 320., card: 100., columns: 2, folders: 0, gap: 8., label: 27. },
            &[2., 1., 1., 1., 1., 1.],
        );
        let below = justified.vertical_neighbor(0, true).unwrap();
        assert!(justified.tiles[below].y > justified.tiles[0].y);
        assert!(justified.vertical_neighbor(below, false).is_some());
    }
}
