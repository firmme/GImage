use super::*;
use crate::core::FolderSession;
use gimage_catalog::{Catalog, ScannedFile};
use slint::private_unstable_api::re_exports::{WindowInner, WindowKind};
use slint::winit_030::{EventResult, WinitWindowAccessor, winit::event::WindowEvent};

struct GridGeometry {
    placements: Option<ModelRc<crate::Placement>>,
    x: f32,
    y: f32,
    width: f32,
    height: f32,
    scroll: f32,
    gap: f32,
    card: f32,
    row: f32,
    columns: usize,
    folder_count: usize,
    count: usize,
    slot_offset: usize,
}

impl GridGeometry {
    fn from_app(app: &App<'_>) -> Option<Self> {
        if app.get_show_descendants() && app.get_child_assets_collapsed() { return None; }
        let geometry = Self {
            gap: app.get_card_gap(),
            placements: (app.get_browser_layout() != 0).then(|| app.get_placements()),
            x: app.get_file_grid_x(),
            y: app.get_file_grid_y(),
            width: app.get_file_grid_width(),
            height: app.get_file_grid_height(),
            scroll: app.get_file_grid_scroll(),
            card: app.get_file_card_width(),
            row: app.get_file_row_height(),
            columns: app.get_columns().max(1) as usize,
            folder_count: app.get_file_grid_prefix().max(0) as usize,
            count: if app.get_split_subassets() && !app.get_search_active() { app.get_main_asset_count().max(0) as usize } else { app.get_loaded_images().max(0) as usize },
            slot_offset: 0,
        };
        (app.get_page() == 0
            && geometry.count + geometry.folder_count > 0
            && geometry.card > 0.0
            && geometry.row > 8.0
            && geometry.height > 0.0)
            .then_some(geometry)
    }

    fn folder_pane(app: &App<'_>) -> Option<Self> {
        if app.get_show_descendants() && app.get_child_folders_collapsed() { return None; }
        let geometry = Self {
            gap: app.get_card_gap(),
            placements: None,
            x: app.get_child_left(), y: app.get_child_top(),
            width: app.get_child_width(), height: app.get_child_height(),
            scroll: app.get_child_scroll(), card: app.get_child_card_width(),
            row: app.get_child_row_height(), columns: app.get_child_columns().max(1) as usize,
            folder_count: app.get_child_folders().row_count(), count: 0, slot_offset: 0,
        };
        (app.get_page() == 0 && !app.get_search_active() && app.get_file_grid_prefix() == 0
            && geometry.folder_count > 0 && geometry.card > 0.0 && geometry.row > 8.0 && geometry.height > 0.0)
            .then_some(geometry)
    }

    fn subasset_pane(app: &App<'_>) -> Option<Self> {
        if app.get_page() != 0 || !app.get_split_subassets() || app.get_search_active() || app.get_child_assets_collapsed() { return None; }
        let main = app.get_main_asset_count().max(0) as usize;
        let count = (app.get_loaded_images().max(0) as usize).saturating_sub(main);
        let grid = Self {
            placements: None, x: app.get_subasset_x(), y: app.get_subasset_y(),
            width: app.get_subasset_width(), height: app.get_subasset_visible_height(), scroll: app.get_subasset_scroll(),
            gap: app.get_card_gap(), card: app.get_subasset_card_width(), row: app.get_subasset_row_height(),
            columns: app.get_columns().max(1) as usize, folder_count: 0, count,
            slot_offset: main + app.get_file_grid_prefix().max(0) as usize,
        };
        (count > 0 && grid.card > 0. && grid.row > 8. && grid.height > 0.).then_some(grid)
    }

    fn contains(&self, (x, y): (f32, f32)) -> bool {
        x >= self.x && x < self.x + self.width && y >= self.y && y < self.y + self.height
    }

    fn card_at(&self, point: (f32, f32)) -> bool {
        self.slot_at(point).is_some()
    }

    fn slot_at(&self, (x, y): (f32, f32)) -> Option<usize> {
        let x = x - self.x;
        let y = y - self.y - self.scroll;
        if x < 0.0 || y < 0.0 {
            return None;
        }
        if let Some(tiles) = &self.placements {
            return tiles
                .iter()
                .find(|p| p.slot >= 0 && x >= p.x && x < p.x + p.w && y >= p.y && y < p.y + p.h)
                .map(|p| p.slot as usize);
        }
        let column = (x / (self.card + self.gap)) as usize;
        let row = (y / self.row) as usize;
        let index = row * self.columns + column;
        (column < self.columns
            && index < self.folder_count + self.count
            && x % (self.card + self.gap) < self.card
            && y % self.row < self.row - self.gap)
            .then_some(index)
    }

    fn box_rect(&self, start: (f32, f32), end: (f32, f32)) -> [f32; 4] {
        let x = end.0.clamp(self.x, self.x + self.width);
        let y = end.1.clamp(self.y, self.y + self.height);
        [
            x.min(start.0),
            y.min(start.1),
            x.max(start.0),
            y.max(start.1),
        ]
    }

    fn intersecting(&self, [left, top, right, bottom]: [f32; 4]) -> Vec<usize> {
        if let Some(tiles) = &self.placements {
            let mut slots: Vec<_> = tiles.iter().filter(|p| {
                if p.slot < 0 {
                    return false;
                }
                let x = self.x + p.x;
                let y = self.y + self.scroll + p.y;
                x < right && x + p.w > left && y < bottom && y + p.h > top
            }).map(|p| p.slot as usize).collect();
            slots.sort_unstable();
            return slots;
        }
        let first_row = ((top - self.y - self.scroll) / self.row).floor().max(0.0) as usize;
        let end_row = ((bottom - self.y - self.scroll) / self.row).ceil().max(0.0) as usize;
        (first_row * self.columns..(end_row * self.columns).min(self.folder_count + self.count))
            .filter(|index| {
                let x = self.x + (index % self.columns) as f32 * (self.card + self.gap);
                let y = self.y + self.scroll + (index / self.columns) as f32 * self.row;
                x < right && x + self.card > left && y < bottom && y + self.row - self.gap > top
            })
            .collect()
    }
}

struct BoxInput {
    cursor: Option<(f32, f32)>,
    start: Option<(GridGeometry, (f32, f32), i32)>,
    mode: i32,
    focused: bool,
    focused_at: Option<std::time::Instant>,
}

impl Default for BoxInput {
    fn default() -> Self {
        Self {
            cursor: None,
            start: None,
            mode: 0,
            focused: true,
            focused_at: None,
        }
    }
}

fn primary_button_still_held() -> bool {
    #[cfg(all(target_os = "macos", not(test)))]
    {
        return crate::macos::left_mouse_pressed();
    }
    #[cfg(not(all(target_os = "macos", not(test))))]
    {
        true
    }
}

impl BoxInput {
    fn handle(
        &mut self,
        window: &MainWindow,
        scale: f64,
        event: &WindowEvent,
        queue: &ActionQueue,
    ) -> bool {
        use slint::winit_030::winit::event::{ElementState, MouseButton};
        let app = window.global::<App>();
        // Native box selection runs before Slint dispatches clicks. Let popups
        // and dialogs handle both halves of a click over the grid.
        let overlay_open = overlay_open(window);
        if overlay_open && self.start.take().is_some() {
            app.set_box_visible(false);
        }
        match event {
            WindowEvent::ModifiersChanged(modifiers) => {
                let state = modifiers.state();
                let primary = if cfg!(target_os = "macos") {
                    state.super_key()
                } else {
                    state.control_key()
                };
                self.mode = if primary {
                    2
                } else if state.shift_key() {
                    1
                } else {
                    0
                };
            }
            WindowEvent::KeyboardInput { .. } if app.get_page() != 0 => {
                self.start = None;
                app.set_box_visible(false);
            }
            WindowEvent::Focused(active) => {
                self.focused = *active;
                self.start = None;
                app.set_box_visible(false);
                if *active {
                    self.focused_at = Some(std::time::Instant::now());
                } else {
                    self.cursor = None;
                    self.focused_at = None;
                }
            }
            WindowEvent::CursorLeft { .. } => {
                self.cursor = None;
            }
            WindowEvent::CursorMoved { position, .. } => {
                let position = position.to_logical::<f32>(scale);
                let point = (position.x, position.y);
                self.cursor = Some(point);
                if self.start.is_some() && !primary_button_still_held() {
                    self.start = None;
                    app.set_box_visible(false);
                    return false;
                }
                if let Some((grid, anchor, _)) = &self.start {
                    let [x, y, right, bottom] = grid.box_rect(*anchor, point);
                    app.set_box_x(x);
                    app.set_box_y(y);
                    app.set_box_width(right - x);
                    app.set_box_height(bottom - y);
                    app.set_box_visible((right - x).max(bottom - y) >= 4.0);
                    return true;
                }
            }
            WindowEvent::MouseInput {
                state: ElementState::Pressed,
                button: MouseButton::Left,
                ..
            } => {
                let just_focused = self
                    .focused_at
                    .is_some_and(|at| at.elapsed() < Duration::from_millis(120));
                if !overlay_open
                    && self.focused
                    && !just_focused
                    && let Some(cursor) = self.cursor
                    && let Some(grid) = [GridGeometry::folder_pane(&app), GridGeometry::from_app(&app), GridGeometry::subasset_pane(&app)]
                        .into_iter().flatten().find(|grid| grid.contains(cursor))
                    && !grid.card_at(cursor)
                {
                    self.start = Some((grid, cursor, self.mode));
                    app.set_focus_grid(app.get_focus_grid().wrapping_add(1));
                    return true;
                }
            }
            WindowEvent::MouseInput {
                state: ElementState::Released,
                button: MouseButton::Left,
                ..
            } => {
                if let Some((grid, anchor, mode)) = self.start.take() {
                    app.set_box_visible(false);
                    let end = self.cursor.unwrap_or(anchor);
                    let indices = grid.intersecting(grid.box_rect(anchor, end)).into_iter().map(|i| i + grid.slot_offset).collect();
                    let folders = grid.count == 0;
                    push(queue, move |state| state.select_browser_box(indices, SelectionMode::frame(mode), folders));
                    return true;
                }
            }
            _ => {}
        }
        false
    }
}

struct DragSession {
    paths: Vec<PathBuf>,
    from_inbox: bool,
}

#[derive(Default)]
pub(crate) struct DragInput {
    session: Option<DragSession>,
    cursor: Option<(f32, f32)>,
    pressed: bool,
    outside: bool,
}

impl DragInput {
    fn handle(&mut self, window: &MainWindow, scale: f64, event: &WindowEvent, queue: &ActionQueue) -> bool {
        use slint::winit_030::winit::{
            event::{ElementState, MouseButton},
            keyboard::{Key, NamedKey},
        };
        match event {
            WindowEvent::CursorMoved { position, .. } => {
                let position = position.to_logical::<f32>(scale);
                let size = window.window().size().to_logical(scale as f32);
                self.outside = position.x < 0.0 || position.y < 0.0 || position.x >= size.width || position.y >= size.height;
                self.cursor = (!self.outside).then_some((position.x, position.y));
                self.update(window);
                if self.outside && self.pressed && self.session.is_some() {
                    super::wake_ui_action();
                }
            }
            WindowEvent::CursorLeft { .. } => {
                self.outside = true;
                self.cursor = None;
                self.update(window);
                if self.pressed && self.session.is_some() {
                    super::wake_ui_action();
                }
            }
            WindowEvent::MouseInput { state: ElementState::Pressed, button: MouseButton::Left, .. } => {
                self.pressed = true;
            }
            WindowEvent::MouseInput { state: ElementState::Released, button: MouseButton::Left, .. } => {
                self.pressed = false;
                if let Some(drag) = self.session.take() {
                    let app = window.global::<App>();
                    let target = drop_target_at(&app, self.cursor.filter(|_| !overlay_open(window)), Some((&drag.paths, drag.from_inbox)));
                    clear_drop(&app);
                    if !target.is_empty() {
                        push(queue, move |state| state.drop_on_library_from(drag.paths, target.as_str(), true, drag.from_inbox));
                    }
                }
            }
            WindowEvent::Focused(false) => {
                self.pressed = false;
                if self.session.take().is_some() { clear_drop(&window.global::<App>()); }
            }
            WindowEvent::KeyboardInput { event, .. }
                if event.state == ElementState::Pressed
                    && event.logical_key == Key::Named(NamedKey::Escape)
                    && self.session.take().is_some() =>
            {
                clear_drop(&window.global::<App>());
                return true;
            }
            _ => {}
        }
        false
    }

    pub(crate) fn begin(&mut self, window: &MainWindow, paths: Vec<PathBuf>, from_inbox: bool) {
        if self.pressed && !paths.is_empty() && self.session.is_none() {
            self.session = Some(DragSession { paths, from_inbox });
            self.update(window);
        }
    }

    // Keep pointer delivery and painting in the ordinary event loop inside the app.
    // Hand off to the native shell only once the drag leaves our client area.
    pub(crate) fn take_external(&mut self, window: &MainWindow) -> Option<(Vec<PathBuf>, bool)> {
        if !self.outside || !self.pressed { return None; }
        let drag = self.session.take()?;
        clear_drop(&window.global::<App>());
        self.pressed = false;
        Some((drag.paths, drag.from_inbox))
    }

    fn update(&self, window: &MainWindow) {
        let Some(drag) = &self.session else { return; };
        let app = window.global::<App>();
        app.set_drop_moving(true);
        let target = drop_target_at(&app, self.cursor.filter(|_| !overlay_open(window)), Some((&drag.paths, drag.from_inbox)));
        let valid = !target.is_empty();
        app.set_drop_valid(valid);
        app.set_drop_active(self.cursor.is_some());
        if let Some((x, y)) = self.cursor {
            app.set_drop_pointer_x(x);
            app.set_drop_pointer_y(y);
            #[cfg(windows)]
            crate::transfer::set_drag_cursor(Some(valid));
        }
    }
}

fn clear_drop(app: &App<'_>) {
    #[cfg(windows)]
    if app.get_drop_active() { crate::transfer::set_drag_cursor(None); }
    app.set_drop_active(false);
    app.set_drop_valid(false);
    app.set_drop_moving(false);
    app.set_drop_highlight("".into());
    app.set_drop_tree_index(-1);
    app.set_drop_browser_area(false);
    app.set_drop_thumb(slint::Image::default());
    app.set_drop_count(0);
    app.set_drop_is_folder(false);
}

fn overlay_open(window: &MainWindow) -> bool {
    let app = window.global::<App>();
    app.get_toolbox_open()
        || app.get_search_open()
        || app.get_card_size_open()
        || app.get_transfer_open()
        || app.get_confirm_open()
        || app.get_export_open()
        || app.get_inbox_move_open()
        || app.get_smb_open()
        || !app.get_file_rename().is_empty()
        || WindowInner::from_pub(window.window())
            .active_popups()
            .iter()
            .any(|popup| !matches!(popup.window_kind, WindowKind::ToolTip))
        || !app.get_tree_rename().is_empty()
        || app.get_toolbar_menu_open()
}

pub(crate) fn navigation_ready(window: &MainWindow) -> bool {
    let app = window.global::<App>();
    app.get_page() <= 1 && !app.get_drop_active() && !app.get_box_visible() && !overlay_open(window)
}

#[derive(Default)]
pub(crate) struct NavigationInput {
    preview: super::preview_gestures::PreviewGestures,
    cursor: Option<(f32, f32)>,
    #[cfg(target_os = "macos")]
    wheel_gesture: bool,
}

impl NavigationInput {
    pub(crate) fn handle(&mut self, window: &MainWindow, scale: f64, event: &WindowEvent) -> bool {
        use slint::winit_030::winit::event::{ElementState, MouseButton};
        let app = window.global::<App>();
        if self.preview.handle(window, scale, self.cursor, event) { return true; }
        match event {
            WindowEvent::CursorMoved { position, .. } => {
                let point = position.to_logical::<f32>(scale);
                self.cursor = Some((point.x, point.y));
            }
            WindowEvent::CursorLeft { .. } | WindowEvent::Focused(false) => {
                self.cursor = None;
                #[cfg(target_os = "macos")]
                {
                    self.wheel_gesture = false;
                }
            }
            WindowEvent::MouseInput { state: ElementState::Pressed,
                button: button @ (MouseButton::Back | MouseButton::Forward), .. }
                if navigation_ready(window) => {
                app.invoke_folder_navigation(if *button == MouseButton::Back { "back" } else { "forward" }.into());
                return true;
            }
            #[cfg(any(windows, target_os = "macos"))]
            WindowEvent::MouseWheel { delta, phase, .. } => {
                use slint::winit_030::winit::event::MouseScrollDelta;
                #[cfg(target_os = "macos")]
                use slint::winit_030::winit::event::TouchPhase;
                #[cfg(target_os = "macos")]
                match phase {
                    TouchPhase::Started => {
                        self.wheel_gesture = true;
                        app.set_flow_wheel_cancel_serial(app.get_flow_wheel_cancel_serial().wrapping_add(1));
                        return false;
                    }
                    TouchPhase::Ended | TouchPhase::Cancelled => {
                        self.wheel_gesture = false;
                        return false;
                    }
                    TouchPhase::Moved => {
                        if matches!(delta, MouseScrollDelta::LineDelta(..)) {
                            self.wheel_gesture = false;
                        } else if self.wheel_gesture {
                            return false;
                        }
                    }
                }
                #[cfg(not(target_os = "macos"))]
                let _ = phase;
                let delta_y = match delta {
                    MouseScrollDelta::LineDelta(x, y)
                        if x.is_finite() && y.is_finite() && *y != 0. && x.abs() <= y.abs() =>
                    {
                        *y * 60.
                    }
                    #[cfg(target_os = "macos")]
                    MouseScrollDelta::PixelDelta(d) => {
                        let logical = d.to_logical::<f32>(scale);
                        if logical.x.is_finite()
                            && logical.y.is_finite()
                            && logical.y != 0.
                            && logical.x.abs() <= logical.y.abs()
                        {
                            logical.y
                        } else {
                            return false;
                        }
                    }
                    _ => return false,
                };
                if app.get_page() != 0 || app.get_browser_layout() == 0 || !navigation_ready(window) {
                    return false;
                }
                let Some((x, cursor_y)) = self.cursor else { return false };
                let left = app.get_file_grid_x();
                let top = app.get_file_grid_y();
                if !(left..left + app.get_file_grid_width()).contains(&x)
                    || !(top..top + app.get_file_grid_height()).contains(&cursor_y)
                {
                    return false;
                }
                // Use a short retargetable flow animation for mouse wheel ticks;
                // phased touchpad events still follow Slint's native route.
                app.set_flow_wheel_delta(app.get_flow_wheel_delta() + delta_y);
                app.set_flow_wheel_serial(app.get_flow_wheel_serial().wrapping_add(1));
                return true;
            }
            WindowEvent::MouseInput { state: ElementState::Pressed, .. } => {
                app.set_flow_wheel_cancel_serial(app.get_flow_wheel_cancel_serial().wrapping_add(1));
            }
            _ => {}
        }
        false
    }
}

pub fn wire(window: &MainWindow, queue: ActionQueue) -> Rc<RefCell<DragInput>> {
    let pending = Rc::new(RefCell::new(Vec::new()));
    let timer = slint::Timer::default();
    #[cfg(any(windows, target_os = "macos"))]
    let hover = slint::Timer::default();
    let window_ref = window.as_weak();
    let selection = RefCell::new(BoxInput::default());
    let drag = Rc::new(RefCell::new(DragInput::default()));
    let input = Rc::clone(&drag);
    let size_timer = slint::Timer::default();
    let mut navigation = NavigationInput::default();
    window.window().on_winit_window_event(move |native, event| {
        if let Some(window) = window_ref.upgrade() {
            crate::native::guard_size(&window, &size_timer, event, (window.get_minimum_w(), window.get_minimum_h()));
            if navigation.handle(&window, f64::from(native.scale_factor()), event) {
                return EventResult::PreventDefault;
            }
        }
        if matches!(event, WindowEvent::Resized(_) | WindowEvent::ScaleFactorChanged { .. }) {
            super::wake_ui_action();
        }
        if let WindowEvent::Focused(active) = *event {
            push(&queue, move |state| state.clipboard_window_focus(active));
        }
        if let Some(window) = window_ref.upgrade()
            && input.borrow_mut().handle(&window, f64::from(native.scale_factor()), event, &queue)
        {
            return EventResult::PreventDefault;
        }
        if let Some(window) = window_ref.upgrade()
            && selection.borrow_mut().handle(
                &window,
                f64::from(native.scale_factor()),
                event,
                &queue,
            )
        {
            return EventResult::PreventDefault;
        }
        #[cfg(any(windows, target_os = "macos"))]
        if let Some(window) = window_ref.upgrade() {
            match event {
                WindowEvent::HoveredFile(_) => {
                    let weak = window.as_weak();
                    hover.start(
                        slint::TimerMode::Repeated,
                        Duration::from_millis(45),
                        move || {
                            if let Some(window) = weak.upgrade() {
                                window.global::<App>().set_drop_moving(false);
                                update_drop_target(&window, None);
                            }
                        },
                    );
                    window.global::<App>().set_drop_moving(false);
                    update_drop_target(&window, None);
                }
                WindowEvent::HoveredFileCancelled
                | WindowEvent::Focused(false)
                | WindowEvent::CursorLeft { .. } => {
                    hover.stop();
                    let app = window.global::<App>();
                    app.set_drop_highlight("".into());
                    app.set_drop_browser_area(false);
                }
                _ => {}
            }
        }
        let WindowEvent::DroppedFile(path) = event else {
            return EventResult::Propagate;
        };
        if pending.borrow().is_empty() {
            #[cfg(any(windows, target_os = "macos"))]
            if let Some(window) = window_ref.upgrade() {
                hover.stop();
                let app = window.global::<App>();
                let last_target = app.get_drop_highlight();
                let target = update_drop_target(&window, None);
                let target = if target.is_empty() || target == app.get_folder_path() {
                    last_target
                } else {
                    target
                };
                app.set_drop_highlight("".into());
                app.set_drop_browser_area(false);
                app.set_drop_target(target);
            }
        }
        pending.borrow_mut().push(path.clone());
        let pending = Rc::clone(&pending);
        let queue = Rc::clone(&queue);
        let weak = window_ref.clone();
        timer.start(
            slint::TimerMode::SingleShot,
            Duration::from_millis(45),
            move || {
                let paths = std::mem::take(&mut *pending.borrow_mut());
                let target = weak
                    .upgrade()
                    .map(|ui| {
                        let app = ui.global::<App>();
                        let target = app.get_drop_target();
                        app.set_drop_target("".into());
                        target
                    })
                    .unwrap_or_default();
                push(&queue, move |state| {
                    state.drop_on_library(paths, target.as_str(), false)
                });
            },
        );
        EventResult::PreventDefault
    });
    drag
}

#[cfg(any(windows, target_os = "macos"))]
fn update_drop_target(window: &MainWindow, dragged: Option<(&[PathBuf], bool)>) -> slint::SharedString {
    let app = window.global::<App>();
    #[cfg(windows)]
    let point = crate::transfer::hwnd(window)
        .and_then(|hwnd| crate::transfer::cursor_in_client(hwnd, window.window().scale_factor()));
    #[cfg(target_os = "macos")]
    let point = crate::macos::drop_point(window.window());
    drop_target_at(&app, point.filter(|_| dragged.is_none() || !overlay_open(window)), dragged)
}

fn drop_target_at(app: &App<'_>, point: Option<(f32, f32)>, dragged: Option<(&[PathBuf], bool)>) -> slint::SharedString {
    let point = point.filter(|_| app.get_page() == 0);
    let tree_target = point
        .filter(|&(x, y)| {
            app.get_browser_left_open()
                && !app.get_fullscreen()
                && !app.get_library_collapsed()
                && x >= app.get_tree_left()
                && x < app.get_tree_right()
                && y >= app.get_tree_top()
                && y < app.get_tree_bottom()
        })
        .and_then(|(_, y)| {
            let offset = y - app.get_tree_top() - app.get_tree_scroll();
            if offset < 0.0 {
                return None;
            }
            let index = (offset / 30.0).floor() as usize;
            app.get_library_tree().row_data(index).filter(|row| row.available)
                .map(|row| (index as i32, row.path))
        });
    let tree_index = tree_target.as_ref().map_or(-1, |(index, _)| *index);
    let target = tree_target.map(|(_, path)| path).or_else(|| {
            point.and_then(|(x, y)| {
                if !app.get_inbox_path().is_empty() || app.get_search_active() { return None; }
                if app.get_file_grid_prefix() > 0 {
                    let grid = GridGeometry::from_app(app).filter(|grid| grid.contains((x, y)))?;
                    let index = grid.slot_at((x, y)).filter(|index| *index < grid.folder_count)?;
                    return app.get_child_folders().row_data(index).map(|folder| folder.path);
                }
                // Only the visible folder pane's actual card rectangles qualify.
                let grid = GridGeometry::folder_pane(app).filter(|grid| grid.contains((x, y)))?;
                let index = grid.slot_at((x, y))?;
                app.get_child_folders().row_data(index).map(|folder| folder.path)
            })
        })
        .unwrap_or_default();
    let over_grid = point.is_some_and(|(x, y)| {
        x >= app.get_media_grid_left() && x < app.get_media_grid_right()
            && y >= app.get_media_grid_top() && y < app.get_media_grid_bottom()
    });
    // Importing a file from another application onto a collection is still
    // useful. Internal drags must end over an explicit directory row/card:
    // a recursive collection includes files whose parent is not the current
    // directory, so dropping onto its background would silently flatten it.
    let browser_target = dragged.is_none() && target.is_empty()
        && over_grid && !app.get_folder_path().is_empty();
    let target = if browser_target { app.get_folder_path() } else { target };
    let valid = !target.is_empty() && dragged.is_none_or(|(paths, inbox)| {
        valid_internal_target(paths, target.as_str()) && (!inbox || !app.get_watch_directories().iter().any(|watch| {
            let target = std::path::Path::new(target.as_str());
            let path = std::path::Path::new(watch.path.as_str());
            target == path || (watch.recursive && target.starts_with(path))
        }))
    });
    let target = if valid { target } else { "".into() };
    let tree_index = if valid { tree_index } else { -1 };
    let browser_target = valid && browser_target;
    let highlight = if browser_target { "".into() } else { target.clone() };
    if app.get_drop_highlight() != highlight || app.get_drop_tree_index() != tree_index || app.get_drop_browser_area() != browser_target {
        app.set_drop_tree_index(tree_index);
        app.set_drop_highlight(highlight);
        app.set_drop_browser_area(browser_target);
    }
    target
}

fn valid_internal_target(paths: &[PathBuf], target: &str) -> bool {
    let normalize = |raw: &str| -> PathBuf {
        if cfg!(any(windows, target_os = "macos")) {
            PathBuf::from(raw.to_lowercase())
        } else {
            PathBuf::from(raw)
        }
    };
    let target = normalize(target);
    let mut will_move = false;
    for path in paths {
        let source = normalize(&display_path(path));
        if target.starts_with(&source) { return false; }
        will_move |= source.parent() != Some(target.as_path());
    }
    will_move
}

#[cfg(windows)]
pub fn drag_out(window: &MainWindow, queue: &ActionQueue, paths: Vec<PathBuf>, from_inbox: bool) {
    let Some(hwnd) = crate::transfer::hwnd(window) else {
        return;
    };
    let app = window.global::<App>();
    app.set_drop_moving(true);
    let weak = window.as_weak();
    let sources = paths.clone();
    let result = crate::transfer::drag(hwnd, &paths, move || {
        weak.upgrade()
            .map(|window| update_drop_target(&window, Some((&sources, from_inbox))))
            .unwrap_or_default()
    });
    clear_drop(&app);
    match result {
        Ok(target) if !target.is_empty() => {
            push(queue, move |state| {
                state.drop_on_library_from(paths, target.as_str(), true, from_inbox)
            });
        }
        Ok(_) => {}
        Err(error) => push(queue, move |state| {
            state.toast(format!("无法开始拖拽：{error}"), true)
        }),
    }
}

#[cfg(not(any(windows, target_os = "macos")))]
pub fn drag_out(_: &MainWindow, _: &ActionQueue, _: Vec<PathBuf>, _: bool) {}

#[cfg(target_os = "macos")]
pub fn drag_out(window: &MainWindow, queue: &ActionQueue, paths: Vec<PathBuf>, _: bool) {
    if let Err(error) = crate::macos::drag(window.window(), &paths) {
        push(queue, move |state| state.toast(error, true));
    }
}

#[derive(Clone, Copy)]
pub(crate) enum PathFilter {
    Any,
    Images,
    Media,
}

pub(crate) fn collect_paths(
    inputs: Vec<PathBuf>,
    include_hidden: bool,
    filter: PathFilter,
) -> Result<Vec<PathBuf>, String> {
    const MAX_FILES: usize = 200_000;
    let mut files = Vec::new();
    let mut seen = HashSet::new();
    let mut failed = None;
    let mut pending: Vec<_> = inputs.into_iter().rev().map(|path| (path, 0)).collect();
    while let Some((path, level)) = pending.pop() {
        let metadata = if level == 0 {
            path.metadata()
        } else {
            path.symlink_metadata()
        };
        let metadata = match metadata {
            Ok(metadata) => metadata,
            Err(error) => {
                failed.get_or_insert_with(|| format!("无法读取 {}：{error}", display_path(&path)));
                continue;
            }
        };
        if level > 0
            && !include_hidden
            && path.file_name().is_some_and(|name| {
                gimage_core::paths::is_hidden_entry(&name.to_string_lossy(), Some(&metadata))
            })
        {
            continue;
        }
        if metadata.is_dir() {
            if let Ok(dir) = path.canonicalize()
                && seen.insert(dir.clone())
            {
                match std::fs::read_dir(&dir) {
                    Ok(entries) => pending.extend(
                        entries
                            .filter_map(Result::ok)
                            .map(|entry| (entry.path(), level + 1)),
                    ),
                    Err(error) => {
                        failed.get_or_insert_with(|| {
                            format!("无法读取 {}：{error}", display_path(&path))
                        });
                    }
                }
            }
        } else if metadata.is_file()
            && match filter {
                PathFilter::Any => true,
                PathFilter::Images => ImageFormat::from_path(&path).is_some(),
                PathFilter::Media => ImageFormat::from_media_path(&path).is_some(),
            }
        {
            // When `level > 0`, the parent directory was already canonicalized and
            // `metadata` came from `symlink_metadata()` (`is_file()` implies non-symlink),
            // so `path` is already canonical and needs no extra syscall.
            let resolved = if level > 0 {
                path
            } else {
                match path.canonicalize() {
                    Ok(canonical) => canonical,
                    Err(error) => {
                        failed.get_or_insert_with(|| {
                            format!("无法读取 {}：{error}", display_path(&path))
                        });
                        continue;
                    }
                }
            };
            if seen.insert(resolved.clone()) {
                if files.len() == MAX_FILES {
                    return Err("拖入文件超过 20 万个，请分批添加。".into());
                }
                files.push(resolved);
            }
        }
    }
    if files.is_empty() {
        return Err(failed.unwrap_or_else(|| match filter {
            PathFilter::Any => "拖入的项目中没有可添加的文件".into(),
            PathFilter::Images => "拖入的项目中没有可识别的图片".into(),
            PathFilter::Media => "拖入的项目中没有可识别的图片或视频".into(),
        }));
    }
    Ok(files)
}

impl UiState {
    pub(super) fn drop_paths(&mut self, paths: Vec<PathBuf>) {
        if paths.is_empty() || self.saving.is_some() || self.pending_confirm.is_some() {
            return;
        }
        match self.page {
            0..=2 => {
                if self.page == 2
                    && self.confirm_editor_leave(EditorDestination::Drop(paths.clone()))
                {
                    return;
                }
                self.browse_dropped_paths(paths);
            }
            5 => self.conversion_drop_paths(paths),
            6 => self.rename_drop_paths(paths),
            _ => {}
        }
    }

    fn browse_dropped_paths(&mut self, paths: Vec<PathBuf>) {
        self.drop_request = self.drop_request.wrapping_add(1);
        let request = self.drop_request;
        let page = self.page;
        let generation = self.generation;
        let core = Arc::clone(&self.core);
        let settings = core.settings_snapshot();
        let sort = self.browser.sort.clone();
        let started = std::thread::Builder::new()
            .name("gimage-drop-browser".into())
            .spawn(move || {
                let preview = paths.len() == 1 && paths[0].is_file();
                // Full-depth collection: anchor the temporary session on the dropped
                // folder itself rather than on whichever file happens to come first.
                let root = paths
                    .iter()
                    .find(|path| path.is_dir())
                    .map(|path| path.canonicalize().unwrap_or_else(|_| path.clone()));
                let result = collect_paths(
                    paths,
                    settings.include_hidden,
                    PathFilter::Media,
                )
                .and_then(|paths| {
                    let files: Vec<_> = paths
                        .into_iter()
                        .filter_map(|path| {
                            let (size_bytes, modified) = file_version(&path).ok()?;
                            Some(ScannedFile {
                                format: ImageFormat::from_media_path(&path)?,
                                modified_ns: modified
                                    .duration_since(std::time::UNIX_EPOCH)
                                    .map_or(0, |time| time.as_nanos().min(i64::MAX as u128) as i64),
                                size_bytes,
                                path,
                            })
                        })
                        .collect();
                    let directory = root
                        .or_else(|| files.first().and_then(|file| file.path.parent()).map(PathBuf::from))
                        .ok_or("拖入的项目中没有可识别的图片或视频")?;
                    let id_offset = core
                        .reserve_temp_image_ids(files.len())
                        .ok_or("临时列表编号已用完，请重新启动应用")?;
                    let (catalog, id) = Catalog::from_file_list(files, id_offset)
                        .map_err(|error| error.to_string())?;
                    let filter = ImageFilter::default();
                    let mut first = catalog
                        .images_page(id, &sort, &filter, 0, actions::PAGE_SIZE)
                        .map_err(|error| error.to_string())?;
                    let session = FolderSession {
                        id,
                        path: directory,
                        generation: 0,
                        sort,
                        filter,
                        total: first.total,
                        temporary_catalog: Some(Arc::new(parking_lot::Mutex::new(catalog))),
                    };
                    actions::hydrate_page_dimensions(&core, &session, generation, &mut first.items);
                    Ok((session, first.items))
                });
                core.emit(AppEvent::DroppedBrowser {
                    request,
                    generation,
                    page,
                    preview,
                    result,
                });
            });
        if let Err(error) = started {
            self.toast(format!("无法读取拖入的文件：{error}"), true);
        }
    }

    pub(super) fn dropped_browser_ready(
        &mut self,
        request: u64,
        generation: u64,
        page: i32,
        preview: bool,
        result: Result<(FolderSession, Vec<ImageMeta>), String>,
    ) {
        if self.drop_request != request
            || self.generation != generation
            || self.page != page
            || self.pending_confirm.is_some()
            || self.saving.is_some()
        {
            return;
        }
        if self.page == 2 && !self.edit.params.is_identity() {
            self.toast("读取文件期间编辑有变更，请保存后重新拖入。".into(), false);
            return;
        }
        let (session, items) = match result {
            Ok(result) => result,
            Err(error) => {
                self.toast(error, true);
                return;
            }
        };
        let first = items.first().map(|entry| entry.id);
        self.record_temporary_folder(&session);
        self.show_temporary_browser(session, items, false);
        if preview && let Some(id) = first {
            self.open_preview(id);
        }
    }

    pub(super) fn show_temporary_browser(&mut self, mut session: FolderSession, items: Vec<ImageMeta>, inbox: bool) {
        self.begin_directory_scroll(None);
        if let Some(cancel) = self.core.scan_cancel.lock().take() {
            cancel.cancel();
        }
        self.generation = self.core.next_generation();
        session.generation = self.generation;
        let total = session.total;
        let path = session.path.clone();
        let filter = session.filter.clone();
        self.core.set_session(Some(session));
        *self.core.folder_watch.lock() = None;
        self.browser.pending_reload = None;
        self.browser.filter = filter;
        self.set_marked(HashSet::new());
        self.browser.selection_anchor = None;
        self.clear_selection();
        self.clear_preview_buffer();
        self.set_page(0);
        self.browser.preview = PreviewState {
            seq: 0,
            id: -1,
            width: 0,
            height: 0,
            detail_requested: false,
        };
        self.browser.folder_covers.clear();
        self.browser.child_folder_model.set_vec(Vec::new());
        self.browser.query_pending = false;
        self.browser.visible_folders = 0..0;
        let app = self.ui.global::<App>();
        app.set_preview_id(-1);
        app.set_temporary_browser(true);
        app.set_file_grid_prefix(0);
        app.set_selected_child_folder("".into());
        app.set_child_folder_scope("".into());
        app.set_show_descendants(false);
        app.set_split_subassets(false);
        app.set_child_assets_collapsed(false);
        app.set_child_folders_collapsed(false);
        app.set_folder_name(if inbox { file_name_of(&path).into() } else { "临时文件列表".into() });
        app.set_folder_path("".into());
        self.inbox.current_path = inbox.then(|| path.clone());
        app.set_inbox_path(if inbox { display_path(&path).into() } else { "".into() });
        app.set_directory_stats(Default::default());
        app.set_directory_types(ModelRc::default());
        app.set_directory_slices(ModelRc::default());
        app.set_scan_depth_found(-1);
        app.set_scanning(false);
        super::search_ui::restore(&app, &self.browser.filter.query);
        app.set_search_open(false);
        app.set_favorites_only(self.browser.filter.favorites_only);
        self.rebuild_formats();
        self.handle_event(AppEvent::PageReady {
            generation: self.generation,
            offset: 0,
            total,
            items,
        });
        self.sync_navigation();
    }

}

#[cfg(test)]
mod tests {
    use super::{BoxInput, DragInput, GridGeometry};
    use crate::{App, GridRow, ImageCell, MainWindow};
    use i_slint_backend_testing::ElementHandle;
    use slint::platform::{PointerEventButton, WindowEvent as UiEvent};
    use slint::winit_030::winit::event::{DeviceId, ElementState, MouseButton, WindowEvent};
    use slint::{ComponentHandle, LogicalPosition, ModelRc, PhysicalSize, VecModel};

    #[test]
    fn side_buttons_navigate_once_and_respect_dialogs_and_renaming() {
        i_slint_backend_testing::init_no_event_loop();
        let window = MainWindow::new().unwrap();
        let app = window.global::<App>();
        let mut input = super::NavigationInput::default();
        let (tx, rx) = std::sync::mpsc::channel();
        app.on_folder_navigation(move |command| tx.send(command.to_string()).unwrap());
        let mut send = |state, button| input.handle(&window, 1.0, &WindowEvent::MouseInput {
            state, button, device_id: DeviceId::dummy(),
        });
        assert!(send(ElementState::Pressed, MouseButton::Back));
        assert!(!send(ElementState::Released, MouseButton::Back));
        assert!(send(ElementState::Pressed, MouseButton::Forward));
        app.set_smb_open(true);
        assert!(!send(ElementState::Pressed, MouseButton::Back));
        app.set_smb_open(false);
        app.set_tree_rename("folder".into());
        assert!(!send(ElementState::Pressed, MouseButton::Back));
        app.set_tree_rename("".into());
        app.set_page(2);
        assert!(!send(ElementState::Pressed, MouseButton::Back));
        assert_eq!(rx.try_iter().collect::<Vec<_>>(), ["back", "forward"]);
    }

    #[test]
    fn pinch_uses_canvas_coordinates_and_ignores_sidebar_and_video() {
        use slint::winit_030::winit::event::TouchPhase;
        i_slint_backend_testing::init_no_event_loop();
        let window = MainWindow::new().unwrap();
        let app = window.global::<App>();
        app.set_page(1);
        app.set_preview_w(800);
        app.set_preview_h(600);
        app.set_preview_canvas_x(200.);
        app.set_preview_canvas_y(40.);
        app.set_preview_canvas_w(800.);
        app.set_preview_canvas_h(600.);
        let mut input = super::NavigationInput::default();
        let device_id = DeviceId::dummy();
        let pinch = WindowEvent::PinchGesture { device_id, delta: 0.1, phase: TouchPhase::Moved };
        input.cursor = Some((50., 100.));
        assert!(!input.handle(&window, 2., &pinch));
        input.handle(&window, 2., &WindowEvent::CursorMoved { device_id, position: (1200., 680.).into() });
        let before = app.get_preview_zoom();
        assert!(input.handle(&window, 2., &pinch));
        assert!(app.get_preview_zoom() > before);
        assert_eq!((app.get_preview_pan_x(), app.get_preview_pan_y()), (0., 0.));
        assert!(input.handle(&window, 2., &WindowEvent::DoubleTapGesture { device_id }));
        assert!(app.get_preview_fit_mode());
        app.set_preview_video(true);
        assert!(!input.handle(&window, 2., &pinch));
    }

    #[test]
    fn pointer_drag_switches_feedback_between_allowed_and_blocked_targets() {
        use slint::winit_030::winit::dpi::PhysicalPosition;
        i_slint_backend_testing::init_no_event_loop();
        let window = MainWindow::new().unwrap();
        window.window().set_size(PhysicalSize::new(1360, 860));
        window.show().unwrap();
        let app = window.global::<App>();
        app.set_folder_path("D:/Media".into());
        app.set_library_tree(ModelRc::new(VecModel::from(vec![
            crate::LibraryRow { path: "D:/Media".into(), name: "Media".into(), available: true, ..Default::default() },
            crate::LibraryRow { path: "D:/Destination".into(), name: "Destination".into(), available: true, ..Default::default() },
        ])));
        // The tree height depends on its rows; let `changed` handlers publish the new geometry.
        slint::platform::update_timers_and_animations();
        let origin = ElementHandle::find_by_accessible_label(&window, "Media").next().unwrap().absolute_position();
        let destination = ElementHandle::find_by_accessible_label(&window, "Destination").next().unwrap().absolute_position();
        let queue = Default::default();
        let mut drag = DragInput::default();
        let position = |x, y| WindowEvent::CursorMoved { position: PhysicalPosition::new(x, y), device_id: DeviceId::dummy() };
        let mouse = |state| WindowEvent::MouseInput { state, button: MouseButton::Left, device_id: DeviceId::dummy() };
        drag.handle(&window, 1.0, &position(80.0, f64::from(origin.y) + 15.0), &queue);
        drag.handle(&window, 1.0, &mouse(ElementState::Pressed), &queue);
        drag.begin(&window, vec!["D:/Media/example.png".into()], false);
        assert!(app.get_drop_active());
        assert!(!app.get_drop_valid());
        assert!(app.get_drop_highlight().is_empty());

        drag.handle(&window, 1.0, &position(80.0, f64::from(destination.y) + 15.0), &queue);
        assert!(app.get_drop_valid(), "row y={}, tree={}..{} scroll={}", destination.y,
            app.get_tree_top(), app.get_tree_bottom(), app.get_tree_scroll());
        assert_eq!(app.get_drop_highlight(), "D:/Destination");
        assert_eq!(app.get_drop_tree_index(), 1);
        drag.handle(&window, 1.0, &mouse(ElementState::Released), &queue);
        assert_eq!(queue.borrow().len(), 1);
        assert!(!app.get_drop_active());
        assert!(app.get_drop_highlight().is_empty());
    }

    #[test]
    fn descendant_assets_require_an_explicit_folder_drop() {
        use slint::winit_030::winit::dpi::PhysicalPosition;
        i_slint_backend_testing::init_no_event_loop();
        let window = MainWindow::new().unwrap();
        window.window().set_size(PhysicalSize::new(1360, 860));
        window.show().unwrap();
        let app = window.global::<App>();
        app.set_folder_path("D:/Media".into());
        app.set_show_descendants(true);
        app.set_library_tree(ModelRc::new(VecModel::from(vec![
            crate::LibraryRow { path: "D:/Media".into(), name: "Media".into(), available: true, ..Default::default() },
            crate::LibraryRow { path: "D:/Destination".into(), name: "Destination".into(), available: true, ..Default::default() },
        ])));
        app.set_grid_rows(ModelRc::new(VecModel::from(vec![GridRow {
            cells: ModelRc::new(VecModel::from(vec![ImageCell {
                id: 42, name: "source.png".into(), ..Default::default()
            }])),
        }])));
        app.set_loaded_images(1);
        slint::platform::update_timers_and_animations();
        let grid = (
            (app.get_media_grid_left() + app.get_media_grid_right()) / 2.0,
            (app.get_media_grid_top() + app.get_media_grid_bottom()) / 2.0,
        );
        assert!(app.get_media_grid_right() > app.get_media_grid_left());
        assert!(app.get_media_grid_bottom() > app.get_media_grid_top());
        let destination = ElementHandle::find_by_accessible_label(&window, "Destination").next().unwrap().absolute_position();
        let tree = (destination.x + 40.0, destination.y + 15.0);
        let queue = Default::default();
        let mut drag = DragInput::default();
        let position = |(x, y): (f32, f32)| WindowEvent::CursorMoved {
            position: PhysicalPosition::new(f64::from(x), f64::from(y)), device_id: DeviceId::dummy()
        };
        let mouse = |state| WindowEvent::MouseInput {
            state, button: MouseButton::Left, device_id: DeviceId::dummy()
        };
        let sources = vec!["D:/Media/Child/source.png".into(), "D:/Media/Other/other.png".into()];
        drag.handle(&window, 1.0, &position(grid), &queue);
        drag.handle(&window, 1.0, &mouse(ElementState::Pressed), &queue);
        drag.begin(&window, sources.clone(), false);
        // The current collection contains descendants, but its background is
        // not a folder drop target. Previously this selected D:/Media.
        assert!(!app.get_drop_valid(), "grid background must not target the parent collection");
        assert!(!app.get_drop_browser_area());
        let padding = (app.get_tree_left() - 1.0, tree.1);
        drag.handle(&window, 1.0, &position(padding), &queue);
        assert!(!app.get_drop_valid(), "sidebar padding is not a directory");
        drag.handle(&window, 1.0, &position(tree), &queue);
        assert_eq!(app.get_drop_highlight(), "D:/Destination");
        drag.handle(&window, 1.0, &position(grid), &queue);
        assert!(!app.get_drop_valid());
        assert!(app.get_drop_highlight().is_empty());
        drag.handle(&window, 1.0, &mouse(ElementState::Released), &queue);
        assert!(queue.borrow().is_empty(), "release after leaving a folder must not enqueue a move");
        // External imports retain the existing current-folder drop behavior.
        assert_eq!(super::drop_target_at(&app, Some(grid), None), "D:/Media");
        // An explicitly targeted directory is still accepted.
        drag.handle(&window, 1.0, &position(grid), &queue);
        drag.handle(&window, 1.0, &mouse(ElementState::Pressed), &queue);
        drag.begin(&window, sources, false);
        drag.handle(&window, 1.0, &position(tree), &queue);
        assert!(app.get_drop_valid());
        drag.handle(&window, 1.0, &mouse(ElementState::Released), &queue);
        assert_eq!(queue.borrow().len(), 1);
    }

    #[test]
    fn only_visible_folder_cards_accept_internal_drops() {
        i_slint_backend_testing::init_no_event_loop();
        let window = MainWindow::new().unwrap();
        window.window().set_size(PhysicalSize::new(1360, 860));
        window.show().unwrap();
        let app = window.global::<App>();
        app.set_folder_path("D:/Media".into());
        app.set_show_descendants(true);
        app.set_child_folders(ModelRc::new(VecModel::from(vec![
            crate::ChildFolder { name: "Destination".into(), path: "D:/Media/Destination".into(), ..Default::default() },
            crate::ChildFolder { name: "Other".into(), path: "D:/Media/Other".into(), ..Default::default() },
        ])));
        slint::platform::update_timers_and_animations();
        let card = ElementHandle::find_by_accessible_label(&window, "Destination").next().unwrap();
        let at = card.absolute_position();
        let size = card.size();
        let source = vec!["D:/Media/Child/source.png".into()];
        let center = (at.x + size.width / 2.0, at.y + size.height / 2.0);
        let gap = (at.x + size.width + app.get_card_gap() / 2.0, center.1);
        let target = |point| super::drop_target_at(&app, Some(point), Some((&source, false)));
        assert_eq!(target(center), "D:/Media/Destination");
        assert_eq!(app.get_drop_highlight(), "D:/Media/Destination");
        assert!(target(gap).is_empty(), "gap between cards must not target a folder");
        assert!(app.get_drop_highlight().is_empty());
        app.set_child_folders_collapsed(true);
        assert!(target(center).is_empty(), "collapsed pane must not keep accepting stale geometry");
        app.set_child_folders_collapsed(false);
        app.set_search_active(true);
        assert!(target(center).is_empty(), "search hides the folder pane");
    }

    #[test]
    fn overlays_over_grid_gaps_receive_the_whole_click() {
        i_slint_backend_testing::init_no_event_loop();
        let window = MainWindow::new().unwrap();
        window.window().set_size(PhysicalSize::new(1360, 860));
        window.show().unwrap();
        let app = window.global::<App>();
        app.set_folder_path("D:\\Media".into());
        app.set_grid_rows(ModelRc::new(VecModel::from(vec![GridRow {
            cells: ModelRc::new(VecModel::from(vec![ImageCell {
                id: 42, name: "source.png".into(), ..Default::default()
            }])),
        }])));
        app.set_loaded_images(1);
        let queue = Default::default();
        let press = |state| WindowEvent::MouseInput {
            state, button: MouseButton::Left, device_id: DeviceId::dummy(),
        };
        let mut box_input = BoxInput::default();
        let place_grid_gap = |at: LogicalPosition| {
            app.set_file_grid_x(at.x - 104.0);
            app.set_file_grid_y(at.y - 10.0);
            app.set_file_grid_width(320.0);
            app.set_file_grid_height(250.0);
            app.set_file_grid_scroll(0.0);
            app.set_file_card_width(100.0);
            app.set_file_row_height(100.0);
        };
        let mut click = |at| {
            window.window().dispatch_event(UiEvent::PointerMoved { position: at });
            place_grid_gap(at);
            box_input.cursor = Some((at.x, at.y));
            assert!(!box_input.handle(&window, 1.0, &press(ElementState::Pressed), &queue));
            window.window().dispatch_event(UiEvent::PointerPressed { position: at, button: PointerEventButton::Left });
            i_slint_backend_testing::mock_elapsed_time(std::time::Duration::from_millis(50));
            assert!(!box_input.handle(&window, 1.0, &press(ElementState::Released), &queue));
            window.window().dispatch_event(UiEvent::PointerReleased { position: at, button: PointerEventButton::Left });
        };
        let center = |item: ElementHandle| {
            let at = item.absolute_position();
            let size = item.size();
            LogicalPosition::new(at.x + size.width / 2.0, at.y + size.height / 2.0)
        };
        let button = |name| ElementHandle::find_by_accessible_label(&window, name).next().unwrap();

        let card = center(button("source.png"));
        window.window().dispatch_event(UiEvent::PointerMoved { position: card });
        window.window().dispatch_event(UiEvent::PointerPressed { position: card, button: PointerEventButton::Right });
        window.window().dispatch_event(UiEvent::PointerReleased { position: card, button: PointerEventButton::Right });
        let chosen = std::rc::Rc::new(std::cell::RefCell::new(None));
        let capture = chosen.clone();
        app.on_file_action(move |id, action| *capture.borrow_mut() = Some((id, action)));
        let copy_path = button("复制完整路径");
        // The accessible row reports coordinates within the popup, which
        // opens at the card pointer in this fixture.
        let row = copy_path.absolute_position();
        let at = LogicalPosition::new(card.x + row.x + 16.0, card.y + row.y + copy_path.size().height / 2.0);
        click(at);
        assert_eq!(*chosen.borrow(), Some((42, "copy-path".into())), "menu press at {at:?}");

        let weak = window.as_weak();
        app.on_confirm_canceled(move || weak.unwrap().global::<App>().set_confirm_open(false));
        app.set_confirm_open(true);
        click(center(button("取消")));
        assert!(!app.get_confirm_open());

        app.set_card_size_x(650.0);
        app.set_card_size_y(50.0);
        app.set_card_size_open(true);
        let slider = ElementHandle::find_by_element_id(&window, "CardSizePanel::slider").next().unwrap();
        let center = center(slider.clone());
        let x = slider.absolute_position().x;
        click(LogicalPosition::new(x + slider.size().width * 0.75, center.y));
        assert_eq!(app.get_card_size_level(), 9);
        click(LogicalPosition::new(x + slider.size().width * 0.25, center.y));
        assert_eq!(app.get_card_size_level(), 3);
    }

    #[test]
    fn box_hit_testing_handles_scroll_partial_rows_and_gaps() {
        let grid = GridGeometry {
            gap: 8.0,
            placements: None,
            x: 100.0,
            y: 80.0,
            width: 320.0,
            height: 250.0,
            scroll: -50.0,
            card: 100.0,
            row: 100.0,
            columns: 3,
            folder_count: 0,
            count: 5,
            slot_offset: 0,
        };
        assert!(grid.card_at((110.0, 85.0)));
        assert!(!grid.card_at((204.0, 85.0)));
        assert!(!grid.card_at((350.0, 165.0)));
        assert_eq!(
            grid.intersecting(grid.box_rect((415.0, 220.0), (198.0, 86.0))),
            vec![0, 1, 2, 3, 4]
        );
        assert_eq!(
            grid.intersecting(grid.box_rect((310.0, 270.0), (214.0, 132.0))),
            vec![4]
        );
        let placed = GridGeometry {
            placements: Some(slint::ModelRc::new(slint::VecModel::from(vec![
                crate::Placement { slot: 4, x: 12., y: 10., w: 80., h: 240., ..Default::default() }
            ]))),
            ..grid
        };
        assert_eq!(placed.slot_at((120., 240.)), Some(4));
        assert_eq!(placed.slot_at((193., 240.)), None);
        assert_eq!(placed.intersecting([110., 210., 150., 220.]), vec![4]);
        let mixed = GridGeometry { folder_count: 2, ..grid };
        assert_eq!(mixed.slot_at((110.0, 85.0)), Some(0));
        assert_eq!(mixed.slot_at((330.0, 85.0)), Some(2));
        assert_eq!(mixed.intersecting([105.0, 83.0, 415.0, 110.0]), vec![0, 1, 2]);
    }

    #[test]
    fn box_selection_does_not_trigger_on_focus_activation_click() {
        use slint::winit_030::winit::dpi::PhysicalPosition;
        use slint::winit_030::winit::event::{DeviceId, ElementState, MouseButton, WindowEvent};
        i_slint_backend_testing::init_no_event_loop();
        let window = MainWindow::new().unwrap();
        let app = window.global::<App>();
        app.set_page(0);
        app.set_loaded_images(1);
        app.set_file_grid_x(100.0);
        app.set_file_grid_y(80.0);
        app.set_file_grid_width(400.0);
        app.set_file_grid_height(300.0);
        app.set_file_card_width(100.0);
        app.set_file_row_height(100.0);
        let queue = Default::default();
        let mut box_input = BoxInput::default();
        let move_to = |x, y| WindowEvent::CursorMoved {
            device_id: DeviceId::dummy(),
            position: PhysicalPosition::new(x, y),
        };
        let press = WindowEvent::MouseInput {
            state: ElementState::Pressed,
            button: MouseButton::Left,
            device_id: DeviceId::dummy(),
        };

        // Cursor was in empty grid space before losing focus.
        box_input.handle(&window, 1.0, &move_to(350.0, 200.0), &queue);
        box_input.handle(&window, 1.0, &WindowEvent::Focused(false), &queue);

        // Clicking back into GImage from another foreground app must not enter marquee mode.
        assert!(!box_input.handle(&window, 1.0, &press, &queue));
        box_input.handle(&window, 1.0, &WindowEvent::Focused(true), &queue);
        box_input.handle(&window, 1.0, &move_to(350.0, 200.0), &queue);
        assert!(!box_input.handle(&window, 1.0, &press, &queue));
        box_input.handle(&window, 1.0, &move_to(420.0, 260.0), &queue);
        assert!(!app.get_box_visible());
    }
}
