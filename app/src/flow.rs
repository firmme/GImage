use super::*;
use crate::Placement;
use super::browser::GridItem;
use gimage_core::BrowserLayout;

#[derive(Default)]
pub(in crate::ui) struct Flow {
    tiles: Vec<Placement>,
    // Tops are monotone, bottoms need not be (a tall portrait can span many cards).
    max_bottom: Vec<f32>,
    pub(in crate::ui) visible: Vec<usize>,
    pub(in crate::ui) nearby: Vec<usize>,
    size: (f32, f32),
    label: f32,
    placements: Rc<VecModel<Placement>>,
    pub(super) resident: Vec<usize>,
    first_paint: Option<Instant>,
    last_top: Option<f32>,
    last_scroll: Option<Instant>,
    pub(in crate::ui) pending: Option<Instant>,
}

fn update_placements(model: &VecModel<Placement>, tiles: &[Placement]) {
    let mut index = 0;
    for tile in tiles {
        while model.row_data(index).is_some_and(|old| old.slot < tile.slot) {
            model.remove(index);
        }
        match model.row_data(index) {
            Some(old) if old.slot == tile.slot => {
                if &old != tile { model.set_row_data(index, tile.clone()); }
            }
            _ => model.insert(index, tile.clone()),
        }
        index += 1;
    }
    while model.row_count() > index { model.remove(index); }
}

impl Flow {
    // Wait for a quiet interval so a burst of cache hits produces one reflow.
    pub(in crate::ui) fn defer_reflow(&mut self) {
        self.pending = Some(Instant::now() + Duration::from_millis(260));
    }

    fn build(
        layout: BrowserLayout,
        width: f32,
        card: f32,
        columns: usize,
        folders: usize,
        ratios: &[f32],
        gap: f32,
        label: f32,
    ) -> Self {
        let mut flow = Self {
            size: (width, card),
            label,
            ..Default::default()
        };
        let mut place = |x, y, w, h| {
            let slot = flow.tiles.len();
            let row = slot / columns;
            let col = (slot % columns).saturating_sub(folders.saturating_sub(row * columns));
            flow.tiles.push(Placement {
                slot: slot as i32,
                row: row as i32,
                col: col as i32,
                x,
                y,
                w,
                h,
            });
            flow.max_bottom
                .push(flow.max_bottom.last().copied().unwrap_or(0.).max(y + h));
        };
        let stride = card * 0.74 + 1. + label + gap;
        for i in 0..folders {
            place(
                (i % columns) as f32 * (card + gap),
                (i / columns) as f32 * stride,
                card,
                stride - gap,
            );
        }
        let mut y = folders.div_ceil(columns) as f32 * stride;
        if layout == BrowserLayout::Masonry {
            let w = ((width + gap) / columns as f32 - gap).max(1.);
            let mut tops = vec![y; columns];
            for ratio in ratios {
                let (i, top) = tops
                    .iter_mut()
                    .enumerate()
                    .min_by(|a, b| a.1.total_cmp(b.1))
                    .unwrap();
                let h = w / ratio + label;
                place(i as f32 * (w + gap), *top, w, h);
                *top += h + gap;
            }
        } else {
            let target = card;
            let mut start = 0;
            let mut sum = 0.;
            for (i, r) in ratios.iter().enumerate() {
                sum += r;
                let room = width - gap * (i - start) as f32;
                if sum * target < room && room > gap && i + 1 < ratios.len() {
                    continue;
                }
                let height = (room / sum).min(target);
                let mut x = 0.;
                for ratio in &ratios[start..=i] {
                    let w = ratio * height;
                    place(x, y, w, height + label);
                    x += w + gap;
                }
                y += height + label + gap;
                start = i + 1;
                sum = 0.;
            }
        }
        flow
    }

    pub(super) fn edge(&self, slot: usize) -> Option<f32> {
        self.tiles.get(slot).map(|p| p.w.max(p.h - self.label))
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
        let ratios: Vec<_> = self
            .browser
            .entries
            .iter()
            .map(|entry| {
                let (w, h) = oriented_dimensions(&entry.meta);
                if w > 0 && h > 0 {
                    w as f32 / h as f32
                } else {
                    entry.ratio.unwrap_or(1.)
                }
            })
            .collect();
        let card = app.get_card_size().min(app.get_file_grid_width()).max(1.);
        let columns = self.browser.columns.max(1);
        let folders = app.get_file_grid_prefix() as usize;
        let previous = &self.browser.flow;
        let initial = previous.tiles.is_empty();
        // Hold a visible tile's top edge when late dimensions change.
        let anchor = previous.pending.and_then(|_| self.flow_scroll_anchor());
        let anchor = anchor.and_then(|(item, inside)| self.grid_index(&item, false).map(|slot| (slot, inside)));
        let mut next = Flow::build(
            layout,
            width,
            card,
            columns,
            folders,
            &ratios,
            app.get_card_gap(),
            app.get_label_height(),
        );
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
            self.rebuild_flow();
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
        let mut visible = Vec::new();
        let mut nearby = Vec::new();
        let mut tiles = Vec::new();
        let mut resident = Vec::new();
        let mut folder_range = folders..folders;
        for p in flow.intersecting(top - flow.size.1, bottom + flow.size.1) {
            tiles.push(p.clone());
            let slot = p.slot as usize;
            if slot < folders {
                if folder_range.is_empty() {
                    folder_range.start = slot;
                }
                folder_range.end = slot + 1;
            } else {
                let index = slot - folders;
                resident.push(index);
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
        if flow.first_paint.is_none() {
            update_placements(&flow.placements, &tiles);
        }

        let changed = flow.visible != visible || flow.nearby != nearby;
        flow.visible = visible;
        flow.nearby = nearby;
        let old = std::mem::replace(&mut flow.resident, resident);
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
    fn large_compact_tiles_fit_with_no_filename_strip() {
        for layout in [BrowserLayout::Masonry, BrowserLayout::Justified] {
            let flow = Flow::build(layout, 421., 421., 1, 1, &[1.8, 0.6, 1.], 3., 0.);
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
            208.,
            100.,
            2,
            0,
            &[0.25, 2., 1., 1.],
            8.,
            27.,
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
            320.,
            100.,
            2,
            1,
            &[2., 1., 1., 0.5],
            8.,
            27.,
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
}
