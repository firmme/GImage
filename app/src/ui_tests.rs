use std::{cell::RefCell, rc::Rc, sync::Arc};

use gimage_cache::ThumbnailCache;
use gimage_catalog::{Catalog, ScanOptions, scan_folder};
use gimage_core::{
    AnnotationKind, CancellationToken, EditParams, EngineOptions, ExportFormat, ImageEngine,
    RgbaImage, Settings, StrokeStyle,
};
use gimage_engine::RustImageEngine;
use i_slint_backend_testing::ElementHandle;
use slint::platform::{Key, PointerEventButton as Button, WindowEvent};
use slint::{ComponentHandle, LogicalPosition, Model, ModelRc, PhysicalSize, VecModel};

use crate::{App, ChildFolder, GridRow, ImageCell, LibraryRow, MainWindow, actions, core::AppCore, ui};

fn window() -> MainWindow {
    i_slint_backend_testing::init_no_event_loop();
    let window = MainWindow::new().unwrap();
    window.window().set_size(PhysicalSize::new(1360, 860));
    window.show().unwrap();
    window
}

fn pointer(window: &MainWindow, button: Button, from: LogicalPosition, to: LogicalPosition) {
    let window = window.window();
    window.dispatch_event(WindowEvent::PointerMoved { position: from });
    window.dispatch_event(WindowEvent::PointerPressed {
        position: from,
        button,
    });
    window.dispatch_event(WindowEvent::PointerMoved { position: to });
    window.dispatch_event(WindowEvent::PointerReleased {
        position: to,
        button,
    });
}

#[test]
fn right_click_opens_the_clicked_file_menu() {
    let window = window();
    let app = window.global::<App>();
    app.set_folder_path("E:\\Pictures".into());
    let cell = ImageCell {
        id: 42,
        name: "test.png".into(),
        ..Default::default()
    };
    let row = GridRow {
        cells: ModelRc::new(Rc::new(VecModel::from(vec![cell]))),
    };
    app.set_grid_rows(ModelRc::new(Rc::new(VecModel::from(vec![row]))));
    let received = Rc::new(RefCell::new(None));
    let capture = Rc::clone(&received);
    app.on_file_action(move |id, action| *capture.borrow_mut() = Some((id, action)));
    let at = LogicalPosition::new(284.0, 165.0);
    pointer(&window, Button::Right, at, at);
    let copy = ElementHandle::find_by_accessible_label(&window, "复制完整路径")
        .next()
        .expect("right click should show file actions");
    copy.mock_single_click(Button::Left);
    assert_eq!(*received.borrow(), Some((42, "copy-path".into())));
}

#[test]
fn right_click_on_the_selection_checkbox_reaches_the_file_submenu() {
    let window = window();
    let app = window.global::<App>();
    app.set_folder_path("D:\\Media".into());
    app.set_grid_rows(ModelRc::new(VecModel::from(vec![GridRow {
        cells: ModelRc::new(VecModel::from(vec![ImageCell {
            id: 42, name: "test.png".into(), ..Default::default()
        }])),
    }])));
    let received = Rc::new(RefCell::new(None));
    let capture = Rc::clone(&received);
    app.on_file_action(move |id, action| *capture.borrow_mut() = Some((id, action)));

    let card = ElementHandle::find_by_accessible_label(&window, "test.png").next().unwrap();
    let base = card.absolute_position();
    let inside_card = LogicalPosition::new(base.x + 50.0, base.y + 50.0);
    window.window().dispatch_event(WindowEvent::PointerMoved { position: inside_card });
    let checkbox = LogicalPosition::new(base.x + 15.0, base.y + 15.0);
    pointer(&window, Button::Right, checkbox, checkbox);
    ElementHandle::find_by_accessible_label(&window, "素材工具")
        .next().unwrap().mock_single_click(Button::Left);
    ElementHandle::find_by_accessible_label(&window, "批量重命名")
        .next().unwrap().mock_single_click(Button::Left);
    assert_eq!(*received.borrow(), Some((42, "context-rename".into())));
}

#[test]
fn hovering_truncated_names_displays_the_full_name_in_each_browser_pane() {
    use slint::private_unstable_api::re_exports::{WindowInner, WindowKind};
    use std::time::Duration;

    let window = window();
    let app = window.global::<App>();
    let image_name = "素材_文件名_".repeat(12) + ".png";
    let folder_name = "素材_目录名_".repeat(12);
    app.set_folder_path(r"D:\Media".into());
    app.set_grid_rows(ModelRc::new(VecModel::from(vec![GridRow {
        cells: ModelRc::new(VecModel::from(vec![
            ImageCell { id: 42, name: image_name.as_str().into(), ..Default::default() },
            ImageCell { id: 43, name: "short.png".into(), ..Default::default() },
        ])),
    }])));
    app.set_library_tree(ModelRc::new(VecModel::from(vec![LibraryRow {
        name: folder_name.as_str().into(), path: r"D:\Media".into(), available: true, ..Default::default()
    }])));
    app.set_selected_id(42);
    app.set_sel_name(image_name.as_str().into());

    let move_to = |position| {
        window.window().dispatch_event(WindowEvent::PointerMoved { position });
        i_slint_backend_testing::mock_elapsed_time(Duration::from_millis(900));
    };
    let has_tooltip = || {
        WindowInner::from_pub(window.window()).active_popups().iter()
            .any(|popup| matches!(popup.window_kind, WindowKind::ToolTip))
    };
    let at_bottom = |label| {
        let item = ElementHandle::find_by_accessible_label(&window, label).next().unwrap();
        let at = item.absolute_position();
        LogicalPosition::new(at.x + 56.0, at.y + item.size().height - 12.0)
    };

    move_to(at_bottom(&image_name));
    assert!(has_tooltip(), "long file name on the grid");
    move_to(at_bottom("short.png"));
    assert!(!has_tooltip(), "short file name on the grid");
    let before = app.get_file_row_height();
    app.set_hide_filenames(true);
    app.set_compact_layout(true);
    move_to(at_bottom(&image_name));
    move_to(at_bottom("short.png"));
    assert!(has_tooltip(), "hidden short names remain available");
    assert_eq!(app.get_file_row_height(), before - 32.);
    move_to(at_bottom(&folder_name));
    assert!(has_tooltip(), "long folder name in the tree");

    let inspector_name = ElementHandle::find_by_element_type_name(&window, "FullName")
        .find(|name| name.absolute_position().x > 1084.0).unwrap();
    let at = inspector_name.absolute_position();
    move_to(LogicalPosition::new(at.x + 20.0, at.y + inspector_name.size().height / 2.0));
    assert!(has_tooltip(), "long file name in the inspector");
}

#[test]
fn file_inspector_fits_short_details_and_scrolls_long_exif_from_the_top() {
    let window = window();
    let app = window.global::<App>();
    let native = window.window();
    native.set_size(PhysicalSize::new(1100, 900));
    app.set_selected_id(42);
    app.set_sel_name("photo.jpg".into());
    app.set_sel_format("JPEG".into());
    app.set_sel_dims("3840 × 2160".into());
    app.set_exif_text("相机  Sample".into());

    let panel = ElementHandle::find_by_element_id(&window, "Inspector::file-panel").next().unwrap();
    let body = ElementHandle::find_by_element_id(&window, "FileInspector::body").next().unwrap();
    let exif = || ElementHandle::find_by_element_id(&window, "FileInspector::exif-details").next().unwrap();
    let top = panel.absolute_position();
    assert_eq!(body.absolute_position(), top);
    assert_eq!(body.size().width, panel.size().width);
    assert!(panel.size().width > 250.0 && panel.size().height > 800.0);
    assert!(body.size().height > 400.0 && body.size().height < panel.size().height);
    assert!(exif().absolute_position().y + exif().size().height < top.y + panel.size().height);

    let wheel_down = || {
        native.dispatch_event(WindowEvent::PointerScrolled {
            position: LogicalPosition::new(top.x + 100.0, top.y + 140.0),
            delta_x: 0.0,
            delta_y: -240.0,
        });
    };
    wheel_down();
    assert_eq!(body.absolute_position().y, top.y);
    app.set_exif_text("镜头  Sample camera lens\n".repeat(45).into());
    assert!(body.size().height > panel.size().height);
    wheel_down();
    assert!(body.absolute_position().y < top.y, "long metadata should remain reachable");

    app.set_selected_id(43);
    i_slint_backend_testing::mock_elapsed_time(std::time::Duration::from_millis(32));
    assert_eq!(body.absolute_position().y, top.y);
    app.set_exif_text("未找到 EXIF 信息".into());
    assert!(body.size().height < panel.size().height);
}

#[test]
fn card_size_hover_panel_exposes_thirteen_distinct_card_widths() {
    use std::time::Duration;

    let window = window();
    let app = window.global::<App>();
    app.set_folder_path("D:\\Media".into());
    let trigger = ElementHandle::find_by_accessible_label(&window, "视图").next().unwrap();
    let top = trigger.absolute_position();
    // Hovering alone must not pop open the panel.
    window.window().dispatch_event(WindowEvent::PointerMoved {
        position: LogicalPosition::new(top.x + 10.0, top.y + 10.0),
    });
    i_slint_backend_testing::mock_elapsed_time(Duration::from_millis(32));
    assert!(!app.get_card_size_open());
    trigger.mock_single_click(Button::Left);
    assert!(app.get_card_size_open());
    let slider = ElementHandle::find_by_element_id(&window, "CardSizePanel::slider").next().unwrap();
    let start = slider.absolute_position();
    let width = slider.size().width;
    let mut sizes = Vec::new();
    for level in 0..=12 {
        let x = (width * level as f32 / 12.0).clamp(1.0, width - 1.0);
        let at = LogicalPosition::new(start.x + x, start.y + slider.size().height / 2.0);
        pointer(&window, Button::Left, at, at);
        assert_eq!(app.get_card_size_level(), level);
        sizes.push(app.get_card_size());
    }
    assert_eq!(sizes[4], 176.);
    assert_eq!(&sizes[9..], &[256., 320., 400., 512.]);
    assert!(sizes.windows(2).all(|pair| pair[0] < pair[1]));
    for label in ["隐藏文件名", "紧凑布局"] {
        let toggle = ElementHandle::find_by_accessible_label(&window, label).next().unwrap();
        let p = toggle.absolute_position();
        let at = LogicalPosition::new(p.x + toggle.size().width / 2., p.y + 16.);
        pointer(&window, Button::Left, at, at);
        assert!(if label == "隐藏文件名" { app.get_hide_filenames() } else { app.get_compact_layout() }, "{label} at {at:?}");
    }
    assert!(app.get_hide_filenames() && app.get_compact_layout());
    assert_eq!(app.get_card_gap(), 3.);
    assert_eq!(app.get_label_height(), 0.);
    let slider = ElementHandle::find_by_element_id(&window, "CardSizePanel::slider").next().unwrap();
    let start = slider.absolute_position();
    let at = LogicalPosition::new(start.x + 2.0, start.y + slider.size().height / 2.0);
    let outside = LogicalPosition::new(start.x + slider.size().width + 20.0, at.y + 80.0);
    window.window().dispatch_event(WindowEvent::PointerPressed { position: at, button: Button::Left });
    window.window().dispatch_event(WindowEvent::PointerMoved { position: outside });
    i_slint_backend_testing::mock_elapsed_time(Duration::from_millis(300));
    assert!(app.get_card_size_open());
    window.window().dispatch_event(WindowEvent::PointerReleased { position: outside, button: Button::Left });
    assert_eq!(app.get_card_size_level(), 12);
    trigger.mock_single_click(Button::Left);
    assert!(!app.get_card_size_open());
}

#[test]
fn search_panel_keeps_focusable_filters_open_and_commits_inline_conditions() {
    let temp = tempfile::tempdir().unwrap();
    let (events, event_rx) = crossbeam_channel::unbounded();
    let (thumbs, _thumb_rx) = crossbeam_channel::unbounded();
    let (renders, _render_rx) = crossbeam_channel::unbounded();
    let (probes, _probe_rx) = crossbeam_channel::unbounded();
    let core = Arc::new(AppCore::new(
        Arc::new(RustImageEngine::new(EngineOptions::default())),
        Arc::new(ThumbnailCache::new(temp.path().to_owned(), 1024 * 1024).unwrap()),
        Catalog::open_in_memory().unwrap(), Settings::default(),
        events, event_rx, thumbs, renders, probes, temp.path().to_owned(),
    ));
    let window = window();
    let mut state = ui::UiState::new(core, &window);
    let queue: ui::ActionQueue = Rc::new(RefCell::new(Default::default()));
    ui::wire(&window, Rc::clone(&queue));
    let mut pump = || {
        while let Some(action) = queue.borrow_mut().pop_front() { action(&mut state); }
        state.tick();
    };
    let app = window.global::<App>();
    app.set_folder_path("D:\\Media".into());
    app.set_folder_name("Media".into());
    window.window().set_size(PhysicalSize::new(940, 600));
    let element = |label| ElementHandle::find_by_accessible_label(&window, label).next().unwrap();
    let button = |label| ElementHandle::find_by_accessible_label(&window, label)
        .find(|item| item.accessible_role() == Some(i_slint_backend_testing::AccessibleRole::Button)).unwrap();
    element("搜索素材").mock_single_click(Button::Left);
    assert!(!app.get_search_open());
    for ch in "travel format:png".chars() {
        let text: slint::SharedString = ch.to_string().into();
        window.window().dispatch_event(WindowEvent::KeyPressed { text: text.clone() });
        window.window().dispatch_event(WindowEvent::KeyReleased { text });
        pump();
    }
    assert!(!app.get_search_open());
    element("搜索结果：[travel format:png]");
    app.set_search_loading(true);
    element("搜索中：[travel format:png]");
    app.set_search_loading(false);
    element("显示搜索筛选").mock_single_click(Button::Left);
    pump();
    assert!(app.get_search_open());
    assert_eq!(app.get_search_text().trim(), "travel");
    assert_eq!(app.get_search_tokens().row_data(0).unwrap().syntax, "format:png");
    let format_width = element("格式筛选值").size().width;
    assert!(format_width > 100.0);
    assert_eq!(format_width, element("尺寸筛选值").size().width);

    button("选择大小").mock_single_click(Button::Left);
    let option = button(">=100MB");
    assert!(option.size().width >= 120.0);
    let outside = LogicalPosition::new(80.0, 480.0);
    pointer(&window, Button::Left, outside, outside);
    assert!(!app.get_search_open(), "one outside click closes the panel even with a menu open");
    element("显示搜索筛选").mock_single_click(Button::Left);
    pump();

    let path = button("路径");
    path.mock_single_click(Button::Left);
    pump();
    assert!(app.get_search_open());
    assert_eq!(app.get_search_fields().row_data(2), Some(false),
        "field at {:?} ({:?}); filter error {}", path.absolute_position(), path.size(), app.get_search_error());

    let size = element("大小筛选值");
    size.mock_single_click(Button::Left);
    for ch in ">=1MB".chars() {
        let text: slint::SharedString = ch.to_string().into();
        window.window().dispatch_event(WindowEvent::KeyPressed { text: text.clone() });
        window.window().dispatch_event(WindowEvent::KeyReleased { text });
    }
    element("视频时长筛选值").mock_single_click(Button::Left);
    pump();
    assert!(app.get_search_open());
    assert!(app.get_search_tokens().iter().any(|token| token.syntax == "size:>=1MB"));
    button("2 星").mock_single_click(Button::Left);
    pump();
    button("4 星").mock_single_click(Button::Left);
    pump();
    assert!(app.get_search_tokens().iter().any(|token| token.syntax == "rating:2,4"));
    pointer(&window, Button::Left, outside, outside);
    pump();
    assert!(!app.get_search_open());
    assert!(app.get_search_expression().contains("rating:2,4"));
}

#[test]
fn file_menu_tracks_clicks_and_opens_inward_at_window_edges() {
    let window = window();
    let app = window.global::<App>();
    app.set_browser_right_open(false);
    app.set_page(1);
    app.set_preview_id(42);
    let received = Rc::new(RefCell::new(None));
    let capture = Rc::clone(&received);
    app.on_file_action(move |id, action| *capture.borrow_mut() = Some((id, action)));

    // The first command is inset below the corner where the menu meets the pointer.
    for (anchor, first_command) in [
        ((380.0, 130.0), (395.0, 149.0)),
        ((1300.0, 750.0), (1095.0, 469.0)),
    ] {
        *received.borrow_mut() = None;
        let at = LogicalPosition::new(anchor.0, anchor.1);
        pointer(&window, Button::Right, at, at);
        let command = LogicalPosition::new(first_command.0, first_command.1);
        pointer(&window, Button::Left, command, command);
        assert_eq!(*received.borrow(), Some((42, "preview".into())), "anchor {anchor:?}");
    }
    let at = LogicalPosition::new(380.0, 130.0);
    pointer(&window, Button::Right, at, at);
    let find = |label| ElementHandle::find_by_accessible_label(&window, label).next();
    assert!(find("全屏预览").is_none());
    assert!(find("属性").is_none());
    find("素材工具").unwrap().mock_single_click(Button::Left);
    assert!(find("导出副本").is_some());
    assert!(find("属性").is_none());
    find("文件管理").unwrap().mock_single_click(Button::Left);
    assert!(find("导出副本").is_none());
    ElementHandle::find_by_accessible_label(&window, "属性")
        .next().unwrap().mock_single_click(Button::Left);
    assert_eq!(*received.borrow(), Some((42, "properties".into())));
}

#[test]
fn file_card_star_toggles_without_selecting_or_opening_the_file() {
    let window = window();
    let app = window.global::<App>();
    app.set_folder_path("D:\\Media".into());
    let cells = Rc::new(VecModel::from(vec![ImageCell {
        id: 42,
        name: "asset.png".into(),
        ..Default::default()
    }]));
    app.set_grid_rows(ModelRc::new(VecModel::from(vec![GridRow {
        cells: ModelRc::new(cells.clone()),
    }])));
    let clicks = Rc::new(RefCell::new(Vec::new()));
    let observed = clicks.clone();
    app.on_star_clicked(move |id| {
        observed.borrow_mut().push(id);
        let mut cell = cells.row_data(0).unwrap();
        cell.favorite = !cell.favorite;
        cells.set_row_data(0, cell);
    });
    app.on_cell_clicked(|_, _| panic!("star click must not select the card"));
    app.on_cell_double_clicked(|_| panic!("star click must not open the card"));

    window.window().dispatch_event(WindowEvent::PointerMoved {
        position: LogicalPosition::new(284.0, 165.0),
    });
    let star = ElementHandle::find_by_accessible_label(&window, "收藏文件").next().unwrap();
    assert_eq!(star.accessible_checked(), Some(false));
    star.mock_single_click(Button::Left);
    let starred = ElementHandle::find_by_accessible_label(&window, "取消收藏").next().unwrap();
    assert_eq!(starred.accessible_checked(), Some(true));
    starred.mock_single_click(Button::Left);
    assert_eq!(*clicks.borrow(), [42, 42]);
}

#[test]
fn tree_folder_menu_anchors_at_the_label_pointer() {
    let window = window();
    let app = window.global::<App>();
    let folder = LibraryRow {
        name: "Library folder".into(),
        path: "D:\\Media".into(),
        available: true,
        ..Default::default()
    };
    app.set_libraries(ModelRc::new(VecModel::from(vec![folder.clone()])));
    app.set_library_tree(ModelRc::new(VecModel::from(vec![folder.clone()])));
    let received = Rc::new(RefCell::new(None));
    let capture = Rc::clone(&received);
    app.on_directory_action(move |path, action| *capture.borrow_mut() = Some((path, action)));

    let row = ElementHandle::find_by_accessible_label(&window, "Library folder").next().unwrap();
    let origin = row.absolute_position();
    let anchor = LogicalPosition::new(origin.x + 65.0, origin.y + 15.0);
    pointer(&window, Button::Right, anchor, anchor);
    let command = LogicalPosition::new(anchor.x + 15.0, anchor.y + 19.0);
    pointer(&window, Button::Left, command, command);
    assert_eq!(*received.borrow(), Some((folder.path, "open".into())));
}

#[test]
fn titlebar_toolbox_opens_on_hover_without_taking_focus_from_search_or_the_menu() {
    use std::time::Duration;
    let window = window();
    let app = window.global::<App>();
    app.set_folder_path("D:\\Media".into());
    let tool = Rc::new(RefCell::new(None));
    let capture = Rc::clone(&tool);
    app.on_open_rename(move || *capture.borrow_mut() = Some("rename"));
    let find = |name| {
        ElementHandle::find_by_accessible_label(&window, name)
            .find(|item| item.accessible_role() == Some(i_slint_backend_testing::AccessibleRole::Button))
    };
    let move_to = |item: &ElementHandle| {
        let at = item.absolute_position();
        window.window().dispatch_event(WindowEvent::PointerMoved {
            position: LogicalPosition::new(at.x + item.size().width / 2.0, at.y + item.size().height / 2.0),
        });
        i_slint_backend_testing::mock_elapsed_time(Duration::from_millis(32));
    };
    assert!(find("批量转换").is_none());
    let placeholder = ElementHandle::find_by_accessible_label(&window, "搜索素材").next().unwrap();
    let at = placeholder.absolute_position();
    let search = LogicalPosition::new(at.x + 20.0, at.y + placeholder.size().height / 2.0);
    // Focusing the search field removes its placeholder before the pointer is released.
    pointer(&window, Button::Left, search, search);
    let trigger = find("工具箱").unwrap();
    assert!(!app.get_toolbar_menu_open());
    // Hovering the trigger must not auto-open or steal focus from search.
    move_to(&trigger);
    assert!(!app.get_toolbox_open());
    window.window().dispatch_event(WindowEvent::KeyPressed { text: "a".into() });
    window.window().dispatch_event(WindowEvent::KeyReleased { text: "a".into() });
    assert_eq!(app.get_search_text(), "a", "hovering the toolbox must not steal focus");
    trigger.mock_single_click(Button::Left);
    assert!(app.get_toolbox_open());
    let convert = find("批量转换").expect("the open toolbox contains a conversion tile");
    let rename = find("批量重命名").unwrap();
    assert_eq!(convert.absolute_position().y, rename.absolute_position().y);
    assert!(convert.absolute_position().x < rename.absolute_position().x);
    let away = LogicalPosition::new(700.0, 200.0);
    window.window().dispatch_event(WindowEvent::PointerMoved { position: away });
    i_slint_backend_testing::mock_elapsed_time(Duration::from_millis(300));
    assert!(find("批量重命名").is_some(), "click-opened toolbox stays open while moving pointer");
    find("批量重命名").unwrap().mock_single_click(Button::Left);
    assert_eq!(*tool.borrow(), Some("rename"));
    assert!(!app.get_toolbox_open());
    trigger.mock_single_click(Button::Left);
    assert!(app.get_toolbox_open());
    trigger.mock_single_click(Button::Left);
    assert!(!app.get_toolbox_open());
    find("功能菜单").unwrap().mock_single_click(Button::Left);
    move_to(&trigger);
    assert!(find("设置").is_some());
    assert!(find("批量转换").is_none());
}

#[test]
fn settings_window_can_be_closed_from_its_custom_header() {
    i_slint_backend_testing::init_no_event_loop();
    let settings = crate::SettingsWindow::new().unwrap();
    settings.show().unwrap();
    let weak = settings.as_weak();
    settings.on_dismiss(move || weak.upgrade().unwrap().hide().unwrap());
    ElementHandle::find_by_accessible_label(&settings, "关闭设置")
        .next().unwrap().mock_single_click(Button::Left);
    assert!(!settings.window().is_visible());
}

#[test]
fn preview_shows_close_on_activity_and_moves_image_actions_into_the_menu() {
    use std::time::Duration;
    let window = window();
    let app = window.global::<App>();
    app.set_page(1);
    app.set_preview_id(42);
    app.set_preview_pos(2);
    app.set_preview_total(3);
    app.set_preview_items(ModelRc::new(VecModel::from(vec![
        ImageCell { id: 41, name: "before.png".into(), ..Default::default() },
        ImageCell { id: 42, name: "current.png".into(), ..Default::default() },
        ImageCell { id: 43, name: "after.png".into(), ..Default::default() },
    ])));
    let received = Rc::new(RefCell::new(None));
    let capture = Rc::clone(&received);
    app.on_page_requested(move |page| *capture.borrow_mut() = Some(page));
    let opened = Rc::new(RefCell::new(None));
    let capture = Rc::clone(&opened);
    app.on_cell_double_clicked(move |id| *capture.borrow_mut() = Some(id));
    let file_action = Rc::new(RefCell::new(None));
    let capture = Rc::clone(&file_action);
    app.on_file_action(move |id, action| *capture.borrow_mut() = Some((id, action)));
    let find = |name| {
        ElementHandle::find_by_accessible_label(&window, name)
            .find(|item| item.accessible_role() == Some(i_slint_backend_testing::AccessibleRole::Button))
    };
    assert!(find("设置").is_none());
    assert!(find("编辑").is_some());
    assert!(find("打印").is_none());
    find("编辑").unwrap().mock_single_click(Button::Left);
    assert_eq!(*file_action.borrow(), Some((42, "edit".into())));
    find("功能菜单").unwrap().mock_single_click(Button::Left);
    i_slint_backend_testing::mock_elapsed_time(Duration::from_millis(32));
    assert!(app.get_toolbar_menu_open());
    let blank = LogicalPosition::new(450.0, 120.0);
    pointer(&window, Button::Left, blank, blank);
    i_slint_backend_testing::mock_elapsed_time(Duration::from_millis(32));
    assert!(!app.get_toolbar_menu_open());
    find("功能菜单").unwrap().mock_single_click(Button::Left);
    assert!(find("设置").is_some());
    find("打印").unwrap().mock_single_click(Button::Left);
    assert_eq!(*file_action.borrow(), Some((42, "print".into())));

    let mut status_geometry = None;
    for video in [false, true] {
        app.set_preview_video(video);
        let status = ElementHandle::find_by_accessible_label(&window, "状态栏").next().unwrap();
        let geometry = (status.absolute_position().y, status.size().height);
        if let Some(previous) = status_geometry {
            assert_eq!(geometry, previous);
        }
        status_geometry = Some(geometry);
        let position = LogicalPosition::new(545.0, if video { 245.0 } else { 215.0 });
        window.window().dispatch_event(WindowEvent::PointerMoved { position });
        i_slint_backend_testing::mock_elapsed_time(Duration::from_millis(32));
        let close = find("关闭预览").unwrap_or_else(|| panic!("close control did not appear for video={video}"));
        let top_right = close.absolute_position();
        assert!(top_right.x > 990.0 && top_right.x < 1084.0 && top_right.y > 40.0);
        let prev = find("上一个素材").unwrap();
        let next = find("下一个素材").unwrap();
        let after = find("after.png").unwrap();
        let center_y = |handle: &ElementHandle| handle.absolute_position().y + handle.size().height / 2.0;
        assert!((center_y(&prev) - center_y(&after)).abs() < 0.1);
        assert!((center_y(&next) - center_y(&after)).abs() < 0.1);
        assert!(next.absolute_position().x > after.absolute_position().x);
        assert!(after.absolute_position().y > 720.0);
        if video {
            app.set_video_duration(100.0);
            app.set_video_time(25.0);
            let fill = ElementHandle::find_by_element_id(&window, "VideoControls::progress-fill").next().unwrap();
            let left = fill.absolute_position().x;
            let quarter = fill.size().width;
            app.set_video_time(75.0);
            assert_eq!(fill.absolute_position().x, left);
            assert!((fill.size().width - quarter * 3.0).abs() < 0.1);
        }
        i_slint_backend_testing::mock_elapsed_time(Duration::from_millis(1900));
        assert!(find("关闭预览").is_none());
        assert!(find("after.png").is_none());
        window.window().dispatch_event(WindowEvent::KeyPressed { text: Key::RightArrow.into() });
        window.window().dispatch_event(WindowEvent::KeyReleased { text: Key::RightArrow.into() });
        i_slint_backend_testing::mock_elapsed_time(Duration::from_millis(32));
        assert!(find("after.png").is_some());
        i_slint_backend_testing::mock_elapsed_time(Duration::from_millis(1900));
        assert!(find("after.png").is_none());
        let position = LogicalPosition::new(555.0, 325.0);
        window.window().dispatch_event(WindowEvent::PointerMoved { position });
        i_slint_backend_testing::mock_elapsed_time(Duration::from_millis(32));
        find("after.png").unwrap().mock_single_click(Button::Left);
        assert_eq!(opened.borrow_mut().take(), Some(43));
        find("关闭预览").unwrap().mock_single_click(Button::Left);
        assert_eq!(received.borrow_mut().take(), Some(0));
    }
    app.set_video_error("无法播放此视频".into());
    i_slint_backend_testing::mock_elapsed_time(Duration::from_millis(1900));
    let fallback = find("用其他播放器打开").unwrap();
    assert!(find("after.png").is_some(), "the filmstrip stays available after playback fails");
    fallback.mock_single_click(Button::Left);
    assert_eq!(*file_action.borrow(), Some((42, "open-with".into())));
}

#[test]
fn media_grid_focus_routes_space_to_preview() {
    let window = window();
    let app = window.global::<App>();
    app.set_folder_path("D:\\Media".into());
    let cell = ImageCell {
        id: 42,
        name: "clip.mp4".into(),
        video: true,
        ..Default::default()
    };
    let row = GridRow {
        cells: ModelRc::new(VecModel::from(vec![cell])),
    };
    app.set_grid_rows(ModelRc::new(VecModel::from(vec![row])));

    let command = Rc::new(RefCell::new(None));
    let observed = Rc::clone(&command);
    app.on_browser_key(move |key, _| *observed.borrow_mut() = Some(key));
    let at = LogicalPosition::new(306.0, 146.0);
    pointer(&window, Button::Left, at, at);
    window.window().dispatch_event(WindowEvent::KeyPressed { text: " ".into() });
    assert_eq!(command.borrow().as_deref(), Some("preview"));
}

#[test]
fn preview_can_be_closed_with_space_without_clicking_it() {
    let window = window();
    let app = window.global::<App>();
    let page = Rc::new(RefCell::new(None));
    let observed = Rc::clone(&page);
    app.on_page_requested(move |requested| *observed.borrow_mut() = Some(requested));
    let video_commands = Rc::new(RefCell::new(Vec::new()));
    let observed_video = Rc::clone(&video_commands);
    app.on_video_command(move |cmd, _| observed_video.borrow_mut().push(cmd.to_string()));

    // Image preview closes directly on Space.
    app.set_page(0);
    app.set_preview_video(false);
    app.set_preview_id(7);
    app.set_page(1);
    let w = window.window();
    w.dispatch_event(WindowEvent::KeyPressed { text: " ".into() });
    w.dispatch_event(WindowEvent::KeyReleased { text: " ".into() });
    assert_eq!(*page.borrow(), Some(0));
    assert!(video_commands.borrow().is_empty());

    // Video preview toggles playback on Space and closes on Escape.
    *page.borrow_mut() = None;
    app.set_page(0);
    app.set_preview_video(true);
    app.set_preview_id(7);
    app.set_page(1);
    w.dispatch_event(WindowEvent::KeyPressed { text: " ".into() });
    w.dispatch_event(WindowEvent::KeyReleased { text: " ".into() });
    assert_eq!(*page.borrow(), None);
    assert_eq!(*video_commands.borrow(), vec!["toggle"]);

    w.dispatch_event(WindowEvent::KeyPressed { text: Key::Escape.into() });
    w.dispatch_event(WindowEvent::KeyReleased { text: Key::Escape.into() });
    assert_eq!(*page.borrow(), Some(0));
}

#[test]
fn library_tree_focus_routes_arrows_to_the_folder() {
    let window = window();
    let app = window.global::<App>();
    let folder = LibraryRow {
        name: "Library".into(),
        path: "D:\\Media".into(),
        available: true,
        ..Default::default()
    };
    app.set_libraries(ModelRc::new(VecModel::from(vec![folder.clone()])));
    app.set_library_tree(ModelRc::new(VecModel::from(vec![folder])));
    let commands = Rc::new(RefCell::new(Vec::new()));
    let observed = Rc::clone(&commands);
    app.on_tree_action(move |path, action| observed.borrow_mut().push((path, action)));
    ElementHandle::find_by_accessible_label(&window, "Library")
        .next().unwrap().mock_single_click(Button::Left);
    let w = window.window();
    for key in [Key::RightArrow, Key::LeftArrow] {
        w.dispatch_event(WindowEvent::KeyPressed { text: key.into() });
        w.dispatch_event(WindowEvent::KeyReleased { text: key.into() });
    }
    assert_eq!(*commands.borrow(), vec![
        ("D:\\Media".into(), "open".into()),
        ("D:\\Media".into(), "expand".into()),
        ("D:\\Media".into(), "collapse".into()),
    ]);
}

#[test]
fn library_double_click_toggles_directory() {
    let window = window();
    let app = window.global::<App>();
    let folder = LibraryRow {
        name: "Library subtree".into(), path: "D:/Media".into(),
        available: true, has_children: true, ..Default::default()
    };
    app.set_libraries(ModelRc::new(VecModel::from(vec![folder.clone()])));
    app.set_library_tree(ModelRc::new(VecModel::from(vec![folder])));
    let commands = Rc::new(RefCell::new(Vec::new()));
    let received = Rc::clone(&commands);
    app.on_tree_action(move |path, action| received.borrow_mut().push((path, action)));
    let elem = ElementHandle::find_by_accessible_label(&window, "Library subtree").next().unwrap();
    let at = elem.absolute_position();
    let point = LogicalPosition::new(at.x + 80., at.y + 15.);
    pointer(&window, Button::Left, point, point);
    i_slint_backend_testing::mock_elapsed_time(std::time::Duration::from_millis(80));
    pointer(&window, Button::Left, point, point);
    assert!(commands.borrow().iter().any(|(_, action)| action == "toggle"));
    assert!(commands.borrow().iter().any(|(_, action)| action == "open"));
}

#[test]
fn library_can_be_entered_directly_from_the_keyboard() {
    let window = window();
    let app = window.global::<App>();
    let folder = LibraryRow {
        name: "Library".into(), path: "D:\\Media".into(),
        available: true, ..Default::default()
    };
    app.set_libraries(ModelRc::new(VecModel::from(vec![folder.clone()])));
    app.set_library_tree(ModelRc::new(VecModel::from(vec![folder])));
    let command = Rc::new(RefCell::new(None));
    let observed = Rc::clone(&command);
    app.on_tree_action(move |path, action| *observed.borrow_mut() = Some((path, action)));
    for key in [Key::F6, Key::RightArrow] {
        window.window().dispatch_event(WindowEvent::KeyPressed { text: key.into() });
        window.window().dispatch_event(WindowEvent::KeyReleased { text: key.into() });
    }
    assert_eq!(*command.borrow(), Some(("D:\\Media".into(), "expand".into())));
}

#[test]
fn library_drop_layout_maps_the_pointer_to_the_visible_folder() {
    let window = window();
    let app = window.global::<App>();
    let root = LibraryRow {
        name: "Library".into(),
        path: "D:\\Media".into(),
        expanded: true,
        available: true,
        ..Default::default()
    };
    let child = LibraryRow {
        name: "Destination".into(),
        path: "D:\\Media\\Destination".into(),
        depth: 1,
        available: true,
        ..Default::default()
    };
    app.set_libraries(ModelRc::new(VecModel::from(vec![root.clone()])));
    app.set_library_tree(ModelRc::new(VecModel::from(vec![root, child])));
    let item = ElementHandle::find_by_accessible_label(&window, "Destination").next().unwrap();
    let location = item.absolute_position();
    i_slint_backend_testing::mock_elapsed_time(std::time::Duration::from_millis(32));
    let x = location.x + 40.0;
    let y = location.y + 15.0;
    assert!(x >= 0.0 && x < app.get_tree_width().max(app.get_media_grid_left()), "pointer x {x}, tree width {}, grid left {}", app.get_tree_width(), app.get_media_grid_left());
    assert!(y >= app.get_tree_top() && y < app.get_tree_bottom(), "pointer y {y}, visible range {}..{}", app.get_tree_top(), app.get_tree_bottom());
    let index = ((y - app.get_tree_top() - app.get_tree_scroll()) / 30.0).floor() as usize;
    assert_eq!(index, 1);
}

#[test]
fn folder_cards_select_once_and_open_on_double_click() {
    let window = window();
    let app = window.global::<App>();
    app.set_folder_path("D:\\Media".into());
    let folder = ChildFolder {
        name: "Destination".into(),
        path: "D:\\Media\\Destination".into(),
        media: 3,
        ..Default::default()
    };
    app.set_child_folders(ModelRc::new(VecModel::from(vec![folder.clone()])));
    let selected = Rc::new(RefCell::new(None));
    let opened = Rc::new(RefCell::new(None));
    let selected_copy = Rc::clone(&selected);
    let opened_copy = Rc::clone(&opened);
    app.on_folder_card_clicked(move |path, mode| { assert_eq!(mode, 0); *selected_copy.borrow_mut() = Some(path); });
    app.on_open_folder_path(move |path| *opened_copy.borrow_mut() = Some(path));
    let card = ElementHandle::find_by_accessible_label(&window, "Destination").next().unwrap();
    card.mock_single_click(Button::Left);
    assert_eq!(selected.borrow().as_ref(), Some(&folder.path));
    assert!(opened.borrow().is_none());
    card.mock_single_click(Button::Left);
    assert_eq!(opened.borrow().as_ref(), Some(&folder.path));
}

#[test]
fn right_click_on_folder_dispatches_directory_actions() {
    let window = window();
    let app = window.global::<App>();
    app.set_folder_path("D:\\Media".into());
    let folder = ChildFolder {
        name: "Destination".into(), path: "D:\\Media\\Destination".into(),
        ..Default::default()
    };
    app.set_child_folders(ModelRc::new(VecModel::from(vec![folder.clone()])));
    let command = Rc::new(RefCell::new(None));
    let observed = Rc::clone(&command);
    app.on_directory_action(move |path, action| *observed.borrow_mut() = Some((path, action)));
    ElementHandle::find_by_accessible_label(&window, "Destination").next().unwrap().mock_single_click(Button::Right);
    ElementHandle::find_by_accessible_label(&window, "新建子文件夹").next().unwrap().mock_single_click(Button::Left);
    assert_eq!(*command.borrow(), Some((folder.path.clone(), "new-child".into())));
    ElementHandle::find_by_accessible_label(&window, "Destination").next().unwrap().mock_single_click(Button::Right);
    ElementHandle::find_by_accessible_label(&window, "复制完整路径").next().unwrap().mock_single_click(Button::Left);
    assert_eq!(*command.borrow(), Some((folder.path, "copy-path".into())));

    let blank = LogicalPosition::new(650.0, 650.0);
    pointer(&window, Button::Right, blank, blank);
    ElementHandle::find_by_accessible_label(&window, "复制当前目录路径").next().unwrap().mock_single_click(Button::Left);
    assert_eq!(*command.borrow(), Some(("D:\\Media".into(), "copy-path".into())));
}

#[test]
fn offline_library_right_click_can_copy_path_and_remove_registration() {
    let window = window();
    let app = window.global::<App>();
    app.set_windows(true);
    let folder = LibraryRow {
        name: "Offline library".into(),
        path: "\\\\server\\photos".into(),
        available: false,
        ..Default::default()
    };
    app.set_libraries(ModelRc::new(VecModel::from(vec![folder.clone()])));
    app.set_library_tree(ModelRc::new(VecModel::from(vec![folder.clone()])));
    app.on_tree_action(|_, _| panic!("left click must not open an offline library"));
    let commands = Rc::new(RefCell::new(Vec::new()));
    let observed = Rc::clone(&commands);
    app.on_directory_action(move |path, action| observed.borrow_mut().push((path, action)));
    let removed = Rc::new(RefCell::new(None));
    let observed = Rc::clone(&removed);
    app.on_remove_library(move |path| *observed.borrow_mut() = Some(path));
    let find = |label| ElementHandle::find_by_accessible_label(&window, label).next();
    find("Offline library").unwrap().mock_single_click(Button::Left);
    find("Offline library").unwrap().mock_single_click(Button::Right);
    for absent in ["重命名", "剪切文件夹", "新建子文件夹", "移到回收站", "在资源管理器中打开"] {
        assert!(find(absent).is_none(), "offline menu should not offer {absent}");
    }
    find("复制完整路径").unwrap().mock_single_click(Button::Left);
    assert_eq!(*commands.borrow(), vec![(folder.path.clone(), "copy-path".into())]);
    find("Offline library").unwrap().mock_single_click(Button::Right);
    find("移出资源库").unwrap().mock_single_click(Button::Left);
    assert_eq!(*removed.borrow(), Some(folder.path));
}

#[test]
fn inbox_folder_right_click_copies_the_clicked_path() {
    let window = window();
    let app = window.global::<App>();
    let folder = crate::InboxFolderRow {
        name: "InboxFolder".into(), path: "D:\\Inbox\\InboxFolder".into(),
        count: 2, available: true, ..Default::default()
    };
    app.set_inbox_folders(ModelRc::new(VecModel::from(vec![folder.clone()])));
    app.set_inbox_collapsed(false);
    let commands = Rc::new(RefCell::new(Vec::new()));
    let observed = Rc::clone(&commands);
    app.on_folder_action(move |path, action| observed.borrow_mut().push((path, action)));
    let find = |label| ElementHandle::find_by_accessible_label(&window, label).next();
    find("InboxFolder · 2 个文件").unwrap().mock_single_click(Button::Right);
    find("复制完整路径").unwrap().mock_single_click(Button::Left);
    assert_eq!(*commands.borrow(), vec![(folder.path, "copy-path".into())]);
}

#[test]
fn full_directory_scan_counts_all_children_and_limits_only_the_browser_view() {
    use crate::events::AppEvent;
    use std::time::Duration;

    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("gallery");
    let first = root.join("first");
    let second = root.join("second");
    let deep = (0..35).fold(first.join("nested"), |path, _| path.join("level"));
    std::fs::create_dir_all(&deep).unwrap();
    std::fs::create_dir_all(&second).unwrap();
    std::fs::write(first.join("nested").join("photo.png"), b"image").unwrap();
    std::fs::write(deep.join("deep.png"), b"image").unwrap();
    std::fs::write(second.join("clip.mp4"), b"video").unwrap();
    let root = root.canonicalize().unwrap();
    let (event_tx, event_rx) = crossbeam_channel::unbounded();
    let (thumb_tx, _thumb_rx) = crossbeam_channel::unbounded();
    let (render_tx, _render_rx) = crossbeam_channel::unbounded();
    let (probe_tx, _probe_rx) = crossbeam_channel::unbounded();
    let core = Arc::new(AppCore::new(
        Arc::new(RustImageEngine::new(EngineOptions::default())),
        Arc::new(ThumbnailCache::new(temp.path().join("cache"), 1024 * 1024).unwrap()),
        Catalog::open_in_memory().unwrap(), Settings { scan_depth: 2, ..Default::default() },
        event_tx, event_rx.clone(), thumb_tx, render_tx, probe_tx,
        temp.path().to_owned(),
    ));

    let scan_names = |path, record_recent, query: &str| {
        let generation = actions::begin_scan(
            &core, path, Default::default(), gimage_core::ImageFilter {
                query: query.into(), ..Default::default()
            }, false, record_recent, 0,
        );
        let mut children = Vec::new();
        let mut names = Vec::new();
        loop {
            match event_rx.recv_timeout(Duration::from_secs(5)).unwrap() {
                AppEvent::DirectoryContents { generation: ready, children: found, .. } if ready == generation => {
                    children = found;
                }
                AppEvent::PageReady { generation: ready, items, .. } if ready == generation => {
                    names = items.into_iter().map(|item| item.file_name).collect();
                    names.sort();
                }
                AppEvent::ScanFinished { generation: ready, report } if ready == generation => {
                    break (names, children, report.unwrap());
                }
                _ => {}
            }
        }
    };
    let (visible, children, report) = scan_names(root.clone(), true, "");
    assert_eq!(visible, ["clip.mp4", "photo.png"]);
    assert_eq!(report.total, 3);
    assert!(report.max_image_depth > 32);
    assert_eq!(children[0].media, 2);
    assert_eq!(children[0].covers.len(), 2);
    assert!(children[0].covers.iter().any(|file| file.path.ends_with("photo.png")));
    assert!(children[1].covers[0].path.ends_with("clip.mp4"));
    assert_eq!(scan_names(root.clone(), false, "deep").0, ["deep.png"]);
    assert_eq!(scan_names(root.join("second"), false, "").0, ["clip.mp4"]);
    let recent = core.catalog.lock().recent_folders().unwrap();
    assert_eq!(recent.len(), 1);
    assert_eq!(recent[0].path, root);

    // Counts include every level even when the browser only shows direct files.
    let (events, events_rx) = crossbeam_channel::unbounded();
    let (thumbs, _thumb_rx) = crossbeam_channel::unbounded();
    let (renders, _render_rx) = crossbeam_channel::unbounded();
    let (probes, _probe_rx) = crossbeam_channel::unbounded();
    let flat = Arc::new(AppCore::new(
        Arc::new(RustImageEngine::new(EngineOptions::default())),
        Arc::new(ThumbnailCache::new(temp.path().join("cache-flat"), 1024 * 1024).unwrap()),
        Catalog::open_in_memory().unwrap(), Settings { recursive_scan: false, ..Default::default() },
        events, events_rx.clone(), thumbs, renders, probes, temp.path().to_owned(),
    ));
    let generation = actions::begin_scan(
        &flat, root.clone(), Default::default(), Default::default(), false, false, 0,
    );
    let mut flat_children = Vec::new();
    let mut flat_names = Vec::new();
    loop {
        match events_rx.recv_timeout(Duration::from_secs(5)).unwrap() {
            AppEvent::DirectoryContents { generation: ready, children: found, .. } if ready == generation => {
                flat_children = found;
            }
            AppEvent::PageReady { generation: ready, items, .. } if ready == generation => {
                flat_names = items.into_iter().map(|item| item.file_name).collect();
            }
            AppEvent::ScanFinished { generation: ready, .. } if ready == generation => break,
            _ => {}
        }
    }
    assert!(flat_names.is_empty(), "{flat_names:?}");
    assert_eq!(flat_children.len(), 2);
    assert_eq!(flat_children[0].media, 2);
    assert_eq!(flat_children[0].covers.len(), 2);
}

#[test]
fn folder_cards_decode_indexed_descendants_when_direct_cover_is_missing_or_invalid() {
    use std::time::{Duration, Instant};

    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("gallery");
    std::fs::create_dir(&root).unwrap();
    let root = root.canonicalize().unwrap();
    let engine = Arc::new(RustImageEngine::new(EngineOptions::default()));
    for child in ["nested-only", "broken-direct", "hidden-only"] {
        let nested = root.join(child).join("nested");
        std::fs::create_dir_all(&nested).unwrap();
        engine.encode(
            &RgbaImage::new(3, 2, [50, 80, 255, 255].repeat(6)),
            ExportFormat::Png, 90, &nested.join("cover.png"),
        ).unwrap();
    }
    std::fs::create_dir(root.join("empty")).unwrap();
    std::fs::write(root.join("broken-direct").join("broken.png"), b"invalid PNG").unwrap();
    let mut settings = Settings::default();
    settings.hidden_assets.insert(root.join("hidden-only").join("nested").join("cover.png"));
    let (event_tx, event_rx) = crossbeam_channel::unbounded();
    let (thumb_tx, thumb_rx) = crossbeam_channel::unbounded();
    let (render_tx, _render_rx) = crossbeam_channel::unbounded();
    let (probe_tx, _probe_rx) = crossbeam_channel::unbounded();
    let core = Arc::new(AppCore::new(
        engine, Arc::new(ThumbnailCache::new(temp.path().join("cache"), 1024 * 1024).unwrap()),
        Catalog::open_in_memory().unwrap(), settings, event_tx, event_rx, thumb_tx,
        render_tx, probe_tx, temp.path().to_owned(),
    ));
    crate::thumbnails::spawn_thumbnail_workers(Arc::clone(&core), thumb_rx, 1);
    let window = window();
    let app = window.global::<App>();
    let mut state = ui::UiState::new(core, &window);
    let queue: ui::ActionQueue = Rc::new(RefCell::new(Default::default()));
    ui::wire(&window, Rc::clone(&queue));
    app.invoke_open_folder_path(crate::util::display_path(&root).into());
    let card = |name: &str| {
        let folders = app.get_child_folders();
        (0..folders.row_count()).filter_map(|i| folders.row_data(i)).find(|row| row.name == name)
    };
    let has_cover = |name| card(name).is_some_and(|row| {
        row.covers.row_data(0).is_some_and(|image| image.size().width == 3)
    });
    let deadline = Instant::now() + Duration::from_secs(4);
    loop {
        while let Some(action) = { queue.borrow_mut().pop_front() } { action(&mut state); }
        state.tick();
        if !app.get_scanning() && has_cover("nested-only") && has_cover("broken-direct") { break; }
        assert!(Instant::now() < deadline, "visible folder cards must show a decoded descendant cover");
        i_slint_backend_testing::mock_elapsed_time(Duration::from_millis(32));
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(card("nested-only").unwrap().media, 1);
    assert_eq!(card("broken-direct").unwrap().media, 2);
    for name in ["hidden-only", "empty"] {
        let row = card(name).unwrap();
        assert_eq!(row.media, 0);
        assert!(row.covers.row_data(0).is_none_or(|image| image.size().width == 0));
    }
}

#[test]
fn toolbar_sort_reorders_folder_cards_and_survives_refresh() {
    use std::time::{Duration, Instant};
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("gallery");
    std::fs::create_dir(&root).unwrap();
    for (name, size) in [("b", 100), ("c", 5), ("a", 50)] {
        let folder = root.join(name);
        std::fs::create_dir(&folder).unwrap();
        std::fs::write(folder.join("sample.png"), vec![0; size]).unwrap();
        std::thread::sleep(Duration::from_millis(60));
    }
    let root = root.canonicalize().unwrap();
    let (event_tx, event_rx) = crossbeam_channel::unbounded();
    let (thumb_tx, _thumb_rx) = crossbeam_channel::unbounded();
    let (render_tx, _render_rx) = crossbeam_channel::unbounded();
    let (probe_tx, _probe_rx) = crossbeam_channel::unbounded();
    let mut settings = Settings::default();
    // The library tree's independent per-folder sort must not override the browser.
    settings.folder_sorts.insert(root.clone(), gimage_core::FolderSort::NameDescending);
    let core = Arc::new(AppCore::new(
        Arc::new(RustImageEngine::new(EngineOptions::default())),
        Arc::new(ThumbnailCache::new(temp.path().join("cache"), 1024 * 1024).unwrap()),
        Catalog::open_in_memory().unwrap(), settings, event_tx, event_rx, thumb_tx,
        render_tx, probe_tx, temp.path().to_owned(),
    ));
    let window = window();
    let app = window.global::<App>();
    let mut state = ui::UiState::new(Arc::clone(&core), &window);
    let queue: ui::ActionQueue = Rc::new(RefCell::new(Default::default()));
    ui::wire(&window, Rc::clone(&queue));
    let mut wait_for = |expected: &[&str]| {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            while let Some(action) = { queue.borrow_mut().pop_front() } { action(&mut state); }
            state.tick();
            let names: Vec<_> = app.get_child_folders().iter().map(|row| row.name.to_string()).collect();
            if !app.get_scanning() && names == expected { break; }
            assert!(Instant::now() < deadline, "expected {expected:?}, got {names:?}");
            i_slint_backend_testing::mock_elapsed_time(Duration::from_millis(32));
            std::thread::sleep(Duration::from_millis(10));
        }
    };
    app.invoke_open_folder_path(crate::util::display_path(&root).into());
    wait_for(&["a", "b", "c"]);
    app.invoke_sort_changed(0, true);
    wait_for(&["c", "b", "a"]);
    app.invoke_sort_changed(1, false);
    wait_for(&["b", "c", "a"]);
    app.invoke_sort_changed(1, true);
    wait_for(&["a", "c", "b"]);
    app.invoke_sort_changed(2, false);
    wait_for(&["c", "a", "b"]);
    app.invoke_sort_changed(2, true);
    wait_for(&["b", "a", "c"]);
    app.invoke_refresh();
    wait_for(&["b", "a", "c"]);
    assert_eq!(core.settings_snapshot().sort, crate::util::sort_spec(2, true));
    assert_eq!(core.settings_snapshot().folder_sorts.get(&root), Some(&gimage_core::FolderSort::NameDescending));
}

#[test]
fn browser_shares_a_grid_and_selection_for_folders_and_files() {
    let temp = tempfile::tempdir().unwrap();
    let folder = temp.path().join("child");
    std::fs::create_dir(&folder).unwrap();
    let nested = folder.join("nested");
    std::fs::create_dir(&nested).unwrap();
    let file = folder.join("one.png");
    std::fs::write(folder.join("notes.TXT"), b"test").unwrap();
    std::fs::write(folder.join("second.txt"), b"test").unwrap();
    std::fs::write(folder.join("README"), b"test").unwrap();
    let (event_tx, event_rx) = crossbeam_channel::unbounded();
    let (thumb_tx, thumb_rx) = crossbeam_channel::unbounded();
    let (render_tx, _render_rx) = crossbeam_channel::unbounded();
    let (probe_tx, _probe_rx) = crossbeam_channel::unbounded();
    let cache = temp.path().join("cache");
    let core = Arc::new(AppCore::new(
        Arc::new(RustImageEngine::new(EngineOptions::default())),
        Arc::new(ThumbnailCache::new(cache.clone(), 1024 * 1024).unwrap()),
        Catalog::open_in_memory().unwrap(), Settings::default(),
        event_tx, event_rx, thumb_tx, render_tx, probe_tx,
        temp.path().to_path_buf(),
    ));
    let window = window();
    let mut state = ui::UiState::new(Arc::clone(&core), &window);
    let queue: ui::ActionQueue = Rc::new(RefCell::new(Default::default()));
    ui::wire(&window, Rc::clone(&queue));
    let pump = |state: &mut ui::UiState| {
        loop {
            let action = queue.borrow_mut().pop_front();
            let Some(action) = action else { break };
            action(state);
        }
        state.tick();
    };
    let app = window.global::<App>();
    app.set_folder_path(folder.to_string_lossy().as_ref().into());
    core.emit(crate::events::AppEvent::DirectoryStats {
        generation: 0,
        stats: crate::util::directory_stats(&folder),
    });
    std::fs::write(&file, b"test").unwrap();
    core.emit(crate::events::AppEvent::DirectoryContents {
        generation: 0,
        children: vec![crate::util::scan_child_folder_info(folder.clone(), &Settings::default(), false)],
        descendants: false,
        split_subassets: false,
        sort: gimage_core::SortSpec::default(),
    });
    state.tick();
    assert_eq!(app.get_directory_stats().directories, "1");
    assert_eq!(app.get_directory_stats().files, "3");
    assert_eq!(app.get_directory_stats().size, "12 B");
    let file_types = app.get_directory_types();
    assert_eq!(file_types.row_count(), 2);
    let first_type = file_types.row_data(0).unwrap();
    assert_eq!(first_type.name, "txt");
    assert_eq!(first_type.count, "2");
    let slices = app.get_directory_slices();
    assert_eq!(slices.row_count(), 2);
    assert!(!slices.row_data(0).unwrap().wedge.is_empty());

    core.emit(crate::events::AppEvent::DirectoryStats {
        generation: 0,
        stats: Ok(crate::events::DirectoryStats {
            files: 200,
            types: vec![("jpg".into(), 196, 196), ("hif".into(), 2, 2),
                        ("heic".into(), 1, 1), ("png".into(), 1, 1)],
            ..Default::default()
        }),
    });
    state.tick();
    assert_eq!(app.get_directory_types().row_count(), 4);
    let slices = app.get_directory_slices();
    assert_eq!(slices.row_count(), 3);
    assert_eq!(slices.row_data(1).unwrap().label, "hif");
    let other = slices.row_data(2).unwrap();
    assert_eq!(other.label, "其它");
    assert!(other.detail.contains("2 个") && other.detail.contains("1.00%"));

    let plot = ElementHandle::find_by_element_id(&window, "DirectoryPie::plot").next().unwrap();
    let origin = plot.absolute_position();
    let tip = |label| ElementHandle::find_by_accessible_label(&window, label).next().is_some();
    let move_in_chart = |angle: f32| {
        let angle = angle.to_radians();
        window.window().dispatch_event(WindowEvent::PointerMoved {
            position: LogicalPosition::new(origin.x + 62.0 + 48.0 * angle.sin(), origin.y + 62.0 - 48.0 * angle.cos()),
        });
    };
    move_in_chart(358.2);
    assert!(tip("其它 · 2 个 · 2 B · 1.00%"));
    move_in_chart(90.0);
    assert!(tip("jpg · 196 个 · 196 B · 98.00%"));
    assert_eq!(app.get_child_folders().row_data(0).unwrap().media, 1);
    assert!(ElementHandle::find_by_accessible_label(&window, "child").next().is_some());
    i_slint_backend_testing::mock_elapsed_time(std::time::Duration::from_millis(32));
    pump(&mut state);
    thumb_rx.try_recv().expect("visible folder must wake a worker");
    let request = core.take_thumbnail().unwrap();
    assert_eq!(request.path, file);
    core.emit(crate::events::AppEvent::Thumbnail {
        request,
        result: Ok(Arc::new(RgbaImage::new(2, 2, [50, 80, 255, 255].repeat(4)))),
    });
    state.tick();
    assert_eq!(app.get_child_folders().row_data(0).unwrap().covers.row_data(0).unwrap().size().width, 2);

    let asset = gimage_core::ImageMeta {
        id: 42,
        path: temp.path().join("direct.png"),
        dir: temp.path().to_path_buf(),
        file_name: "direct.png".into(),
        size_bytes: 4,
        modified_ns: 0,
        width: Some(2),
        height: Some(2),
        format: gimage_core::ImageFormat::Png,
        orientation: 1,
        favorite: false,
        missing: false,
    };
    let publish_asset = |asset| core.emit(crate::events::AppEvent::PageReady {
        generation: 0, offset: 0, total: 1, items: vec![asset],
    });
    publish_asset(asset.clone());
    state.tick();
    assert_eq!(app.get_file_grid_prefix(), 1);
    let find = |label| {
        ElementHandle::find_by_accessible_label(&window, label)
            .find(|item| item.accessible_role() == Some(i_slint_backend_testing::AccessibleRole::Button))
            .unwrap()
    };
    let child = find("child");
    let asset_card = find("direct.png");
    assert_eq!(child.absolute_position().y, asset_card.absolute_position().y);
    assert!(child.absolute_position().x < asset_card.absolute_position().x);
    let label = |name| {
        ElementHandle::find_by_accessible_label(&window, name)
            .find(|item| item.accessible_role() != Some(i_slint_backend_testing::AccessibleRole::Button))
            .expect("the card name must be displayed as text")
    };
    let child_name = label("child");
    assert_eq!(child_name.absolute_position().y, label("direct.png").absolute_position().y);
    let thumbnail = ElementHandle::find_by_element_id(&window, "FolderCard::folder-thumbnail")
        .next()
        .expect("the folder card must have a thumbnail area");
    let thumbnail_top = thumbnail.absolute_position().y;
    assert_eq!(thumbnail_top, child.absolute_position().y);
    assert_eq!(thumbnail_top + thumbnail.size().height, child_name.absolute_position().y);
    let child_path = app.get_child_folders().row_data(0).unwrap().path;
    app.invoke_select_child_folder(child_path.clone());
    pump(&mut state);
    assert_eq!(app.get_selected_child_folder(), child_path);
    app.invoke_cell_clicked(42, 3);
    pump(&mut state);
    assert!(app.get_selected_child_folder().is_empty());
    assert_eq!(app.get_selected_id(), 42);
    assert_eq!(app.get_marked_count(), 2);
    assert!(app.get_child_folders().row_data(0).unwrap().marked);
    app.invoke_browser_key("step".into(), -1);
    pump(&mut state);
    assert_eq!(app.get_selected_child_folder(), child_path);
    assert_eq!(app.get_marked_count(), 0);
    app.invoke_browser_key("extend".into(), 1);
    pump(&mut state);
    assert_eq!(app.get_selected_id(), 42);
    assert_eq!(app.get_marked_count(), 2);
    app.invoke_select_child_folder(child_path.clone());
    pump(&mut state);
    assert_eq!(app.get_selected_child_folder(), child_path);
    assert_eq!(app.get_selected_id(), -1);
    assert_eq!(app.get_marked_count(), 0);

    core.emit(crate::events::AppEvent::DirectoryContents {
        generation: 0,
        children: vec![crate::util::scan_child_folder_info(folder.clone(), &Settings::default(), false)],
        descendants: true,
        split_subassets: false,
        sort: gimage_core::SortSpec::default(),
    });
    publish_asset(gimage_core::ImageMeta { path: file, dir: folder, file_name: "one.png".into(), ..asset });
    state.tick();
    assert_eq!(app.get_file_grid_prefix(), 0);
    app.invoke_cell_clicked(42, 0);
    pump(&mut state);
    assert!(app.get_selected_child_folder().is_empty());
    assert_eq!(app.get_child_folder_scope(), child_path);
    assert_eq!(app.get_loaded_images(), 1);
    app.invoke_browser_key("step".into(), -app.get_columns());
    pump(&mut state);
    assert_eq!(app.get_selected_child_folder(), child_path);
    app.invoke_browser_key("extend".into(), app.get_columns());
    pump(&mut state);
    assert_eq!(app.get_selected_id(), -1, "shift cannot select across the two panes");
    app.invoke_browser_key("step".into(), app.get_columns());
    pump(&mut state);
    assert_eq!(app.get_selected_id(), 42);

    app.set_db_stats("".into());
    app.invoke_page_requested(4);
    pump(&mut state);
    assert_eq!(app.get_page(), 0, "settings must leave the browser visible");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
    while app.get_db_stats().is_empty() && std::time::Instant::now() < deadline {
        std::thread::sleep(std::time::Duration::from_millis(10));
        state.tick();
    }
    assert!(!app.get_db_stats().is_empty(), "opening the settings window must request its statistics");
}

#[test]
fn editor_keeps_drafts_until_confirmed_save() {
    let temp = tempfile::tempdir().unwrap();
    let gallery = temp.path().join("gallery");
    std::fs::create_dir(&gallery).unwrap();
    let source = gallery.join("source.png");
    let engine = Arc::new(RustImageEngine::new(EngineOptions::default()));
    engine
        .encode(
            &RgbaImage::new(120, 120, [35, 35, 35, 255].repeat(120 * 120)),
            ExportFormat::Png,
            90,
            &source,
        )
        .unwrap();
    let original = std::fs::read(&source).unwrap();
    let mut catalog = Catalog::open_in_memory().unwrap();
    let folder = catalog.upsert_folder(&gallery).unwrap();
    let scan = scan_folder(
        &gallery,
        &ScanOptions::default(),
        &CancellationToken::new(),
        |_| {},
    )
    .unwrap();
    catalog.sync_scan(folder, &scan).unwrap();
    let image = catalog
        .images_page(folder, &Default::default(), &Default::default(), 0, 10)
        .unwrap()
        .items[0]
        .id;

    let (event_tx, event_rx) = crossbeam_channel::unbounded();
    let (thumb_tx, _thumb_rx) = crossbeam_channel::unbounded();
    let (render_tx, render_rx) = crossbeam_channel::unbounded();
    let (probe_tx, _probe_rx) = crossbeam_channel::unbounded();
    let cache_dir = temp.path().join("thumbs");
    let core = Arc::new(AppCore::new(
        engine,
        Arc::new(ThumbnailCache::new(cache_dir.clone(), 1024 * 1024).unwrap()),
        catalog,
        Settings::default(),
        event_tx,
        event_rx,
        thumb_tx,
        render_tx,
        probe_tx,
        temp.path().to_path_buf(),
    ));
    let last_render = || {
        render_rx
            .try_iter()
            .flatten()
            .last()
            .expect("editor render requested")
            .params
    };
    let window = window();
    let mut state = ui::UiState::new(Arc::clone(&core), &window);
    let queue: ui::ActionQueue = Rc::new(RefCell::new(Default::default()));
    ui::wire(&window, Rc::clone(&queue));
    let app = window.global::<App>();
    let pump = |state: &mut ui::UiState| loop {
        let action = queue.borrow_mut().pop_front();
        let Some(action) = action else { break };
        action(state);
    };
    app.invoke_file_action(image as i32, "edit".into());
    pump(&mut state);
    app.set_edit_w(120);
    app.set_edit_h(120);
    let position = |x: f32, y: f32| {
        let canvas = ElementHandle::find_by_element_id(&window, "EditorPage::drawing")
            .next()
            .expect("active drawing surface");
        let start = canvas.absolute_position();
        let size = canvas.size();
        LogicalPosition::new(start.x + x * size.width, start.y + y * size.height)
    };
    app.set_mark_ink(slint::Color::from_rgb_u8(112, 181, 220));
    app.set_mark_style(1);
    for (index, kind, y) in [
        (1, AnnotationKind::Pen, 0.12),
        (2, AnnotationKind::Highlight, 0.22),
        (3, AnnotationKind::Line, 0.32),
        (4, AnnotationKind::Arrow, 0.42),
        (6, AnnotationKind::Mosaic, 0.52),
    ] {
        app.invoke_mark_tool_changed(index);
        pump(&mut state);
        pointer(
            &window,
            Button::Left,
            position(0.2, y),
            position(0.6, y + 0.035),
        );
        pump(&mut state);
        let params = last_render();
        let mark = params.annotations.last().unwrap();
        assert_eq!(mark.kind, kind);
        assert_eq!(mark.color, [112, 181, 220]);
        if matches!(kind, AnnotationKind::Line | AnnotationKind::Arrow) {
            assert_eq!(mark.style, StrokeStyle::Dashed);
        }
        assert!(actions::load_edit_params(&core, image).is_identity());
    }
    app.invoke_mark_tool_changed(5);
    app.set_mark_shape(0);
    pump(&mut state);
    for (x, y) in [(0.22, 0.65), (0.46, 0.64), (0.46, 0.78)] {
        let at = position(x, y);
        pointer(&window, Button::Left, at, at);
        pump(&mut state);
    }
    let at = position(0.44, 0.75);
    pointer(&window, Button::Right, at, at);
    pump(&mut state);
    assert_eq!(
        last_render().annotations.last().unwrap().kind,
        AnnotationKind::Polygon
    );

    app.invoke_mark_tool_changed(7);
    pump(&mut state);
    app.set_mark_text("测试".into());
    let at = position(0.2, 0.86);
    pointer(&window, Button::Left, at, at);
    pump(&mut state);
    let saved = last_render();
    assert_eq!(saved.annotations.len(), 7);
    assert_eq!(saved.annotations.last().unwrap().text, "测试");

    app.invoke_mark_tool_changed(8);
    pump(&mut state);
    let at = position(0.22, 0.12);
    pointer(&window, Button::Left, at, at);
    pump(&mut state);
    assert_eq!(last_render().annotations.len(), 6);
    app.invoke_undo();
    pump(&mut state);
    assert_eq!(last_render(), saved);
    app.invoke_redo();
    pump(&mut state);
    assert_eq!(last_render().annotations.len(), 6);
    app.invoke_mark_tool_changed(5);
    app.set_mark_shape(1);
    pump(&mut state);
    window.window().dispatch_event(WindowEvent::KeyPressed {
        text: Key::Shift.into(),
    });
    pointer(
        &window,
        Button::Left,
        position(0.64, 0.12),
        position(0.94, 0.32),
    );
    window.window().dispatch_event(WindowEvent::KeyReleased {
        text: Key::Shift.into(),
    });
    pump(&mut state);
    let draft = last_render();
    let square = draft.annotations.last().unwrap();
    assert_eq!(square.points.len(), 4);
    let dx = square.points[1].x - square.points[0].x;
    let dy = square.points[2].y - square.points[1].y;
    assert!((dx - dy).abs() < 0.002, "{dx}, {dy}");
    assert_eq!(std::fs::read(&source).unwrap(), original);

    app.invoke_page_requested(1);
    pump(&mut state);
    assert!(app.get_confirm_open());
    assert_eq!(app.get_page(), 2);
    app.invoke_confirm_canceled();
    pump(&mut state);
    assert!(app.get_edit_dirty());
    app.invoke_save_edit();
    pump(&mut state);
    assert!(app.get_confirm_open());
    app.invoke_confirm_canceled();
    pump(&mut state);
    assert_eq!(std::fs::read(&source).unwrap(), original);

    app.invoke_save_edit();
    pump(&mut state);
    app.invoke_confirm_accepted();
    pump(&mut state);
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while app.get_edit_saving() && std::time::Instant::now() < deadline {
        state.tick();
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert!(!app.get_edit_saving());
    assert!(!app.get_edit_dirty());
    assert_ne!(std::fs::read(source).unwrap(), original);
    assert!(actions::load_edit_params(&core, image).is_identity());
    app.invoke_file_action(image as i32, "preview".into());
    pump(&mut state);
    assert_eq!(app.get_page(), 1);
    assert_eq!(last_render(), EditParams::default());
}

#[test]
fn preview_zoom_field_accepts_manual_input_wheel_and_fit_menu() {
    let window = window();
    let app = window.global::<App>();
    app.set_preview_id(42);
    app.set_preview_w(1000);
    app.set_preview_h(800);
    app.set_preview_source_w(1000);
    app.set_preview_source_h(800);
    app.set_page(1);
    let find = |label| {
        ElementHandle::find_by_accessible_label(&window, label)
            .next()
            .expect("preview control is visible")
    };
    let field = find("缩放百分比");
    field.mock_single_click(Button::Left);
    let w = window.window();
    w.dispatch_event(WindowEvent::KeyPressed {
        text: Key::Control.into(),
    });
    w.dispatch_event(WindowEvent::KeyPressed { text: "a".into() });
    w.dispatch_event(WindowEvent::KeyReleased {
        text: Key::Control.into(),
    });
    for text in ["1", "2", "5"] {
        w.dispatch_event(WindowEvent::KeyPressed { text: text.into() });
    }
    w.dispatch_event(WindowEvent::KeyPressed {
        text: Key::Return.into(),
    });
    assert_eq!(field.accessible_value().as_deref(), Some("125"));
    let location = field.absolute_position();
    w.dispatch_event(WindowEvent::PointerScrolled {
        position: LogicalPosition::new(location.x + 3.0, location.y + 10.0),
        delta_x: 0.0,
        delta_y: 30.0,
    });
    assert_eq!(field.accessible_value().as_deref(), Some("130"));
    let zoom = find("缩放选项");
    zoom.mock_single_click(Button::Left);
    find("100% · 实际像素").mock_single_click(Button::Left);
    assert_eq!(field.accessible_value().as_deref(), Some("100"));
    find("适应窗口").mock_single_click(Button::Left);
    find("切换到 100% 实际像素");
    find("EXIF 信息").mock_single_click(Button::Left);
    assert!(app.get_exif_open());
    find("关闭 EXIF 信息").mock_single_click(Button::Left);
    assert!(!app.get_exif_open());

    let weak = window.as_weak();
    window.on_toggle_fullscreen(move || {
        let window = weak.unwrap();
        let app = window.global::<App>();
        app.set_fullscreen(!app.get_fullscreen());
        app.set_preview_chrome(true);
    });
    find("全屏 · F11").mock_single_click(Button::Left);
    assert!(app.get_fullscreen());
    let center = LogicalPosition::new(670.0, 410.0);
    w.dispatch_event(WindowEvent::PointerMoved { position: center });
    for _ in 0..11 {
        i_slint_backend_testing::mock_elapsed_time(std::time::Duration::from_millis(200));
    }
    assert!(!app.get_preview_chrome());
    w.dispatch_event(WindowEvent::PointerMoved {
        position: LogicalPosition::new(680.0, 3.0),
    });
    assert!(app.get_preview_chrome());
    pointer(&window, Button::Left, center, center);
    w.dispatch_event(WindowEvent::KeyPressed {
        text: Key::Escape.into(),
    });
    assert!(!app.get_fullscreen());
}

#[test]
fn copying_paths_from_multiselection_keeps_one_full_path_per_line() {
    let temp = tempfile::tempdir().unwrap();
    let names = ["a file.png", "b-\u{76f8}\u{518c}.png", "unselected.png"];
    for name in names {
        std::fs::write(temp.path().join(name), b"fixture").unwrap();
    }
    let scan = scan_folder(temp.path(), &ScanOptions::default(), &CancellationToken::new(), |_| {}).unwrap();
    let mut catalog = Catalog::open_in_memory().unwrap();
    let folder_id = catalog.upsert_folder(temp.path()).unwrap();
    catalog.sync_scan(folder_id, &scan).unwrap();
    let page = catalog.images_page(folder_id, &Default::default(), &Default::default(), 0, 10).unwrap();
    let asset = |name: &str| page.items.iter().find(|item| item.file_name == name).unwrap().clone();
    let first = asset(names[0]);
    let second = asset(names[1]);
    let other = asset(names[2]);
    let (events, event_rx) = crossbeam_channel::unbounded();
    let (thumbs, _thumb_rx) = crossbeam_channel::unbounded();
    let (renders, _render_rx) = crossbeam_channel::unbounded();
    let (probes, _probe_rx) = crossbeam_channel::unbounded();
    let core = Arc::new(AppCore::new(
        Arc::new(RustImageEngine::new(EngineOptions::default())),
        Arc::new(ThumbnailCache::new(temp.path().join("thumbs"), 1024 * 1024).unwrap()),
        catalog, Settings::default(), events, event_rx, thumbs, renders, probes, temp.path().to_path_buf(),
    ));
    core.set_session(Some(crate::core::FolderSession {
        id: folder_id, generation: 0, path: temp.path().to_path_buf(), sort: Default::default(),
        filter: Default::default(), total: page.total, temporary_catalog: None,
    }));
    let window = window();
    let app = window.global::<App>();
    let mut state = ui::UiState::new(Arc::clone(&core), &window);
    let queue: ui::ActionQueue = Rc::new(RefCell::new(Default::default()));
    ui::wire(&window, Rc::clone(&queue));
    core.emit(crate::events::AppEvent::PageReady {
        generation: 0, offset: 0, total: page.total, items: page.items,
    });
    state.tick();
    let pump = |state: &mut ui::UiState| {
        loop {
            let Some(action) = queue.borrow_mut().pop_front() else { break };
            action(state);
        }
        state.tick();
    };
    app.invoke_cell_clicked(first.id as i32, 0);
    pump(&mut state);
    assert_eq!(state.file_copy_path_text(first.id, &first.path), Some(crate::util::display_path(&first.path)));
    app.invoke_cell_clicked(second.id as i32, 1);
    pump(&mut state);
    assert_eq!(app.get_marked_count(), 2);
    let mut expected = [crate::util::display_path(&first.path), crate::util::display_path(&second.path)];
    expected.sort();
    let text = state.file_copy_path_text(first.id, &first.path).unwrap();
    assert_eq!(text, expected.join("\n"));
    assert_eq!(text.lines().count(), 2);
    assert_eq!(state.file_copy_path_text(second.id, &second.path).unwrap(), text);
    assert_eq!(state.file_copy_path_text(other.id, &other.path), Some(crate::util::display_path(&other.path)));
    app.invoke_clear_marked();
    pump(&mut state);
    assert_eq!(state.file_copy_path_text(first.id, &first.path), Some(crate::util::display_path(&first.path)));
    let key = |text: slint::SharedString| {
        window.window().dispatch_event(WindowEvent::KeyPressed { text: text.clone() });
        window.window().dispatch_event(WindowEvent::KeyReleased { text });
    };
    // Exercise shortcuts via the real window FocusScope, not just handlers.
    app.set_focus_grid(app.get_focus_grid() + 1);
    key(Key::Home.into()); pump(&mut state);
    assert_eq!(app.get_selected_id(), first.id as i32);
    key(Key::End.into()); pump(&mut state);
    assert_eq!(app.get_selected_id(), other.id as i32);
    key(Key::PageUp.into()); pump(&mut state);
    assert_eq!(app.get_selected_id(), first.id as i32);
    key(Key::PageDown.into()); pump(&mut state);
    assert_eq!(app.get_selected_id(), other.id as i32);
}
#[test]
fn filtering_invalidates_old_selection_before_delete() {
    use slint::private_unstable_api::re_exports::{WindowInner, WindowKind};
    let temp = tempfile::tempdir().unwrap();
    let selected = temp.path().join("selected.png");
    std::fs::write(&selected, b"test").unwrap();
    let scanned = scan_folder(temp.path(), &ScanOptions::default(), &CancellationToken::new(), |_| {}).unwrap();
    let mut catalog = Catalog::open_in_memory().unwrap();
    let folder_id = catalog.upsert_folder(temp.path()).unwrap();
    catalog.sync_scan(folder_id, &scanned).unwrap();
    let page = catalog.images_page(folder_id, &Default::default(), &Default::default(), 0, 10).unwrap();
    let selected = page.items[0].id as i32;
    let (event_tx, event_rx) = crossbeam_channel::unbounded();
    let (thumb_tx, _thumb_rx) = crossbeam_channel::unbounded();
    let (render_tx, _render_rx) = crossbeam_channel::unbounded();
    let (probe_tx, _probe_rx) = crossbeam_channel::unbounded();
    let core = Arc::new(AppCore::new(
        Arc::new(RustImageEngine::new(EngineOptions::default())),
        Arc::new(ThumbnailCache::new(temp.path().join("thumbs"), 1024 * 1024).unwrap()),
        catalog, Settings::default(), event_tx, event_rx, thumb_tx, render_tx, probe_tx,
        temp.path().to_path_buf(),
    ));
    core.set_session(Some(crate::core::FolderSession {
        id: folder_id,
        path: temp.path().to_path_buf(),
        generation: 0,
        sort: Default::default(),
        filter: gimage_core::ImageFilter {
            query: "selected in:name".into(),
            search_all_text_fields: true,
            ..Default::default()
        },
        total: page.total,
        temporary_catalog: None,
    }));
    let window = window();
    let mut state = ui::UiState::new(Arc::clone(&core), &window);
    let queue: ui::ActionQueue = Rc::new(RefCell::new(Default::default()));
    ui::wire(&window, Rc::clone(&queue));
    let pump = |state: &mut ui::UiState| {
        loop {
            let action = queue.borrow_mut().pop_front();
            let Some(action) = action else { break };
            action(state);
        }
        state.tick();
    };
    core.emit(crate::events::AppEvent::PageReady {
        generation: 0, offset: 0, total: page.total, items: page.items,
    });
    let app = window.global::<App>();
    pump(&mut state);
    app.set_search_active(true);
    let card = ElementHandle::find_by_accessible_label(&window, "selected.png").next().unwrap();
    let at = card.absolute_position();
    let position = LogicalPosition::new(at.x + 50.0, at.y + 45.0);
    window.window().dispatch_event(WindowEvent::PointerMoved { position });
    pump(&mut state);
    assert_eq!(app.get_search_hit_text(), "selected · 文件名");
    i_slint_backend_testing::mock_elapsed_time(std::time::Duration::from_millis(900));
    assert!(WindowInner::from_pub(window.window()).active_popups().iter()
        .any(|popup| matches!(popup.window_kind, WindowKind::ToolTip)));
    app.invoke_cell_clicked(selected, 1);
    pump(&mut state);
    assert_eq!(app.get_marked_count(), 1);

    app.invoke_favorites_filter_changed(true);
    app.invoke_browser_key("delete".into(), 0);
    pump(&mut state);
    assert_eq!(app.get_marked_count(), 0);
    assert!(!app.get_confirm_open(), "a previous result must not be recycled");
    assert!(!app.get_scanning(), "filtering must not rescan the folder");
}

#[test]
fn video_transport_centers_in_the_resized_video_viewport() {
    let window = window();
    let app = window.global::<App>();
    app.set_page(1);
    app.set_preview_id(42);
    app.set_preview_video(true);
    app.set_preview_loading(false);
    app.set_video_duration(120.0);
    app.set_preview_pos(12);
    app.set_preview_total(243);
    app.set_sel_format("MP4".into());
    app.set_sel_dims("1920 × 1080".into());
    app.set_sel_size("126.4 MB".into());
    app.set_preview_source_w(1920);
    app.set_preview_source_h(1080);
    let transport = || ElementHandle::find_by_accessible_label(&window, "视频播放控制").next().unwrap();
    let description = "12 / 243  ·  MP4  ·  1920 × 1080  ·  126.4 MB";
    for (left, right, left_open, right_open, window_width, centered) in [
        (234.0, 276.0, true, true, 1360, true),
        (450.0, 210.0, true, true, 1360, true),
        (186.0, 510.0, false, true, 940, true),
        (480.0, 205.0, true, false, 940, false),
    ] {
        window.window().set_size(PhysicalSize::new(window_width, 780));
        app.set_browser_left_open(left_open);
        app.set_browser_right_open(right_open);
        app.set_browser_left_width(left);
        app.set_browser_right_width(right);
        i_slint_backend_testing::mock_elapsed_time(std::time::Duration::from_millis(32));
        let bar = transport();
        let start = bar.absolute_position().x;
        let width = bar.size().width;
        let viewport_left = app.get_video_x();
        let viewport_width = app.get_video_width();
        assert!(viewport_width > 300.0);
        if centered {
            assert!((start + width / 2.0 - viewport_left - viewport_width / 2.0).abs() < 1.0);
            assert!(start >= viewport_left && start + width <= viewport_left + viewport_width);
        }
        assert!(width >= 188.0);
        let info = ElementHandle::find_by_accessible_label(&window, description).next().unwrap();
        let info_x = info.absolute_position().x;
        let info_width = info.size().width;
        assert!(info_width > 160.0, "file info needs room at {window_width}px: {info_width}");
        assert!((info.absolute_position().y - bar.absolute_position().y).abs() <= 5.0);
        assert!(info_x >= start + width);
        assert!((info_x + info_width - (window_width as f32 - 106.0)).abs() < 1.0);
    }
    let fill = ElementHandle::find_by_element_id(&window, "VideoControls::progress-fill").next().unwrap();
    app.set_video_time(30.0);
    let x = fill.absolute_position().x;
    let quarter = fill.size().width;
    app.set_video_time(90.0);
    assert!((fill.absolute_position().x - x).abs() < 0.1);
    assert!((fill.size().width - quarter * 3.0).abs() < 0.1);
    app.set_preview_video(false);
    let image_info = ElementHandle::find_by_accessible_label(&window, description)
        .find(|item| item.size().width > 0.0 && item.absolute_position().x > 470.0)
        .expect("image preview metadata should be at the right edge too");
    assert!(image_info.absolute_position().x + image_info.size().width > 750.0);
}

#[test]
fn video_play_target_tracks_the_viewport_and_hides_with_preview_chrome() {
    let window = window();
    let app = window.global::<App>();
    app.set_page(1);
    app.set_preview_id(42);
    app.set_preview_video(true);
    app.set_preview_loading(false);
    let commands = Rc::new(RefCell::new(Vec::new()));
    let capture = Rc::clone(&commands);
    app.on_video_command(move |command, value| capture.borrow_mut().push((command, value)));
    for (left, right) in [(true, false), (false, true), (true, true)] {
        app.set_browser_left_open(left);
        app.set_browser_right_open(right);
        app.set_preview_activity(app.get_preview_activity() + 1);
        i_slint_backend_testing::mock_elapsed_time(std::time::Duration::from_millis(32));
        assert!(app.get_video_play_overlay());
        let target = ElementHandle::find_by_accessible_label(&window, "播放视频").next().unwrap();
        let at = target.absolute_position();
        let bounds = target.size();
        let center = LogicalPosition::new(at.x + bounds.width / 2.0, at.y + bounds.height / 2.0);
        assert!((center.x - (app.get_video_x() + app.get_video_width() / 2.0)).abs() < 1.0);
        assert!((center.y - (app.get_video_y() + app.get_video_height() / 2.0)).abs() < 1.0);
        pointer(&window, Button::Left, center, center);
        assert_eq!(commands.borrow().last(), Some(&("toggle".into(), 0.0)));
        app.set_video_playing(true);
        i_slint_backend_testing::mock_elapsed_time(std::time::Duration::from_millis(32));
        assert!(!app.get_video_play_overlay());
        app.set_video_playing(false);
        window.window().dispatch_event(WindowEvent::PointerMoved { position: LogicalPosition::new(center.x - 100.0, center.y) });
        i_slint_backend_testing::mock_elapsed_time(std::time::Duration::from_millis(1850));
        assert!(!app.get_video_play_overlay());
    }
}

#[test]
fn video_right_click_does_not_toggle_playback_or_hide_its_paused_control() {
    let window = window();
    let app = window.global::<App>();
    app.set_page(1);
    app.set_preview_id(42);
    app.set_preview_video(true);
    app.set_preview_loading(false);
    app.set_preview_activity(app.get_preview_activity() + 1);
    i_slint_backend_testing::mock_elapsed_time(std::time::Duration::from_millis(32));
    let video_commands = Rc::new(RefCell::new(Vec::new()));
    let captured = Rc::clone(&video_commands);
    app.on_video_command(move |command, _| captured.borrow_mut().push(command));
    let center = LogicalPosition::new(
        app.get_video_x() + app.get_video_width() / 2.0,
        app.get_video_y() + app.get_video_height() / 2.0,
    );
    pointer(&window, Button::Right, center, center);
    assert!(video_commands.borrow().is_empty());
    assert!(app.get_preview_video());
    assert!(app.get_video_play_overlay());
}

#[test]
fn toolbox_does_not_overlap_the_native_video_surface() {
    let window = window();
    let app = window.global::<App>();
    app.set_page(1);
    app.set_preview_id(42);
    app.set_preview_video(true);
    for sidebar in [true, false] {
        app.set_browser_left_open(sidebar);
        app.set_toolbox_open(false);
        let trigger = ElementHandle::find_by_accessible_label(&window, "工具箱").next().unwrap();
        trigger.mock_single_click(Button::Left);
        i_slint_backend_testing::mock_elapsed_time(std::time::Duration::from_millis(32));
        let tile = ElementHandle::find_by_accessible_label(&window, "批量重命名").next().unwrap();
        let at = tile.absolute_position();
        let size = tile.size();
        assert!(app.get_video_height() > 0.0);
        assert!(at.x + size.width <= app.get_video_x() || at.y + size.height <= app.get_video_y());
        trigger.mock_single_click(Button::Left);
    }
}

#[test]
fn folder_organization_submenu_applies_color_and_sibling_sort() {
    let window = window();
    let app = window.global::<App>();
    app.set_folder_path("D:\\Media".into());
    let folder = ChildFolder {
        name: "Destination".into(), path: "D:\\Media\\Destination".into(),
        ..Default::default()
    };
    app.set_child_folders(ModelRc::new(VecModel::from(vec![folder.clone()])));
    let received = Rc::new(RefCell::new(Vec::new()));
    let capture = Rc::clone(&received);
    app.on_directory_action(move |path, action| capture.borrow_mut().push((path, action)));
    let sorts = Rc::new(RefCell::new(Vec::new()));
    let captured_sorts = Rc::clone(&sorts);
    app.on_sort_changed(move |index, descending| captured_sorts.borrow_mut().push((index, descending)));
    let card = ElementHandle::find_by_accessible_label(&window, "Destination").next().unwrap();
    card.mock_single_click(Button::Right);
    assert!(ElementHandle::find_by_accessible_label(&window, "红色").next().is_none());
    ElementHandle::find_by_accessible_label(&window, "资源库整理")
        .next().unwrap().mock_single_click(Button::Left);
    let color = ElementHandle::find_by_accessible_label(&window, "红色").next().unwrap();
    assert!(color.size().width >= 16.0 && color.size().height >= 16.0);
    color.mock_single_click(Button::Left);
    card.mock_single_click(Button::Right);
    let sort = ElementHandle::find_by_accessible_label(&window, "资源库整理").next().unwrap();
    sort.mock_single_click(Button::Left);
    ElementHandle::find_by_accessible_label(&window, "同级排序：修改时间从新到旧")
        .next().expect("sort choices").mock_single_click(Button::Left);
    assert_eq!(*received.borrow(), [(folder.path, "color-1".into())]);
    assert_eq!(*sorts.borrow(), [(1, true)]);
}

#[test]
fn pinned_library_row_is_keyboard_accessible_and_is_a_drop_target() {
    let window = window();
    let app = window.global::<App>();
    let pin = LibraryRow {
        name: "Pinned".into(), path: "D:\\Media\\Nested".into(),
        shortcut: true, pinned: true, available: true, ..Default::default()
    };
    let root = LibraryRow {
        name: "Root".into(), path: "D:\\Media".into(), available: true, ..Default::default()
    };
    app.set_library_tree(ModelRc::new(VecModel::from(vec![pin.clone(), root])));
    let observed = Rc::new(RefCell::new(None));
    let capture = Rc::clone(&observed);
    app.on_tree_action(move |path, action| *capture.borrow_mut() = Some((path, action)));
    for key in [Key::F6, Key::Return] {
        window.window().dispatch_event(WindowEvent::KeyPressed { text: key.into() });
        window.window().dispatch_event(WindowEvent::KeyReleased { text: key.into() });
    }
    assert_eq!(*observed.borrow(), Some((pin.path.clone(), "open".into())));
    let item = ElementHandle::find_by_accessible_label(&window, "已置顶 Pinned").next().unwrap();
    let y = item.absolute_position().y + 15.0;
    let index = ((y - app.get_tree_top() - app.get_tree_scroll()) / 30.0).floor() as usize;
    assert!(y >= app.get_tree_top() && y < app.get_tree_bottom());
    let target = app.get_library_tree().row_data(index).unwrap();
    assert!(target.shortcut && target.available);
    assert_eq!(target.path, pin.path);
}

#[test]
fn inbox_rows_show_counts_and_select_the_watched_directory() {
    let window = window();
    let app = window.global::<App>();
    app.set_inbox_folders(ModelRc::new(VecModel::from(vec![crate::InboxFolderRow { available: true,
        name: "Incoming".into(), path: "D:/Incoming".into(), count: 7, ..Default::default()
    }])));
    let observed = Rc::new(RefCell::new(None));
    let capture = Rc::clone(&observed);
    app.on_browse_inbox(move |path| *capture.borrow_mut() = Some(path));
    let row = ElementHandle::find_by_accessible_label(&window, "Incoming · 7 个文件").next().unwrap();
    row.mock_single_click(Button::Left);
    assert_eq!(*observed.borrow(), Some("D:/Incoming".into()));
}


#[test]
fn inline_directory_rename_selects_the_name_and_only_commits_once_on_blur() {
    let window = window();
    let app = window.global::<App>();
    let path = "D:/Artwork";
    app.set_library_tree(ModelRc::new(VecModel::from(vec![LibraryRow {
        name: "Artwork".into(), path: path.into(), available: true, ..Default::default()
    }])));
    let calls = Rc::new(RefCell::new(Vec::new()));
    let observed = Rc::clone(&calls);
    app.on_tree_rename_accepted(move |path, name| observed.borrow_mut().push((path, name)));

    app.set_tree_rename(path.into());
    window.window().dispatch_event(WindowEvent::KeyPressed { text: "X".into() });
    window.window().dispatch_event(WindowEvent::KeyReleased { text: "X".into() });
    ElementHandle::find_by_accessible_label(&window, "添加待收录目录").next().unwrap().mock_single_click(Button::Left);
    assert_eq!(*calls.borrow(), [(path.into(), "X".into())]);
    assert!(app.get_tree_rename().is_empty());

    app.set_tree_rename(path.into());
    window.window().dispatch_event(WindowEvent::KeyPressed { text: Key::Escape.into() });
    assert!(app.get_tree_rename().is_empty());
    assert_eq!(calls.borrow().len(), 1);
}

#[test]
fn browser_and_preview_sidebars_resize_without_covering_the_center() {
    let window = window();
    let app = window.global::<App>();
    let find = |label| ElementHandle::find_by_accessible_label(&window, label).next();
    let drag = |label, dx| {
        let grip = find(label).unwrap();
        let at = grip.absolute_position();
        let from = LogicalPosition::new(at.x + 3.0, at.y + 150.0);
        pointer(&window, Button::Left, from, LogicalPosition::new(from.x + dx, from.y));
    };
    let left = app.get_media_grid_left();
    let right = app.get_media_grid_right();
    drag("调整左侧边栏宽度", 60.0);
    assert!((app.get_media_grid_left() - left - 60.0).abs() <= 2.0);
    assert_eq!(app.get_media_grid_right(), right);
    app.set_page(1);
    drag("调整右侧信息栏宽度", -55.0);
    assert!((right - app.get_media_grid_right() - 55.0).abs() <= 2.0);
    let before = app.get_media_grid_right();
    window.window().dispatch_event(WindowEvent::KeyPressed { text: Key::RightArrow.into() });
    window.window().dispatch_event(WindowEvent::KeyReleased { text: Key::RightArrow.into() });
    assert!(app.get_media_grid_right() > before);

    let wanted = app.get_browser_right_width();
    app.set_browser_right_open(false);
    assert!(find("调整右侧信息栏宽度").is_none());
    app.set_browser_right_open(true);
    assert_eq!(app.get_browser_right_width(), wanted);
    window.window().set_size(PhysicalSize::new(940, 700));
    drag("调整左侧边栏宽度", 600.0);
    drag("调整右侧信息栏宽度", -600.0);
    let constrained = find("素材预览区").unwrap().size().width;
    assert!(constrained >= 359.0);

    app.set_fullscreen(true);
    assert!(find("调整左侧边栏宽度").is_none());
    assert!(find("调整右侧信息栏宽度").is_none());
    let fullscreen = find("素材预览区").unwrap().size().width;
    assert!(fullscreen > constrained, "fullscreen should release sidebar space: {fullscreen} vs {constrained}");
}

#[test]
fn library_row_keeps_position_when_recent_and_formats_update_between_clicks() {
    let window = window();
    let app = window.global::<App>();
    let rows = (0..25).map(|index| LibraryRow {
        name: format!("Directory {index}").into(), path: format!("D:/Library/{index}").into(),
        available: true, ..Default::default()
    }).collect::<Vec<_>>();
    app.set_library_tree(ModelRc::new(VecModel::from(rows)));
    assert!(ElementHandle::find_by_accessible_label(&window, "格式").next().is_some());
    let actions = Rc::new(RefCell::new(Vec::new()));
    let captured = Rc::clone(&actions);
    app.on_tree_action(move |path, action| captured.borrow_mut().push((path, action)));
    let item = ElementHandle::find_by_accessible_label(&window, "Directory 1").next().unwrap();
    let at = item.absolute_position();
    let hit = LogicalPosition::new(at.x + 52., at.y + 15.);
    let top = app.get_tree_top();
    let scroll = app.get_tree_scroll();
    pointer(&window, Button::Left, hit, hit);

    app.set_recent_folders(ModelRc::new(VecModel::from(vec![crate::FolderRow {
        name: "Directory 1".into(), path: "D:/Library/1".into(), ..Default::default()
    }])));
    app.set_format_chips(ModelRc::new(VecModel::from(vec![crate::FormatChip { label: "PNG".into(), active: false }])));
    pointer(&window, Button::Left, hit, hit);

    assert!((app.get_tree_top() - top).abs() < 0.5);
    assert!((app.get_tree_scroll() - scroll).abs() < 0.5);
    assert!(!actions.borrow().is_empty());
    assert!(actions.borrow().iter().all(|(path, action)| path == "D:/Library/1" && action == "open"),
        "{:?}", actions.borrow());
}

#[test]
fn sidebar_section_divider_resizes_and_heading_collapses() {
    let window = window();
    let app = window.global::<App>();
    app.set_recent_folders(ModelRc::new(VecModel::from((0..5).map(|index| crate::FolderRow {
        name: format!("Recent {index}").into(),
        path: format!("D:/Recent {index}").into(),
        ..Default::default()
    }).collect::<Vec<_>>())));
    let inbox = ElementHandle::find_by_accessible_label(&window, "待收录").next().unwrap();
    let at = inbox.absolute_position();
    let start = LogicalPosition::new(at.x + 50.0, at.y - 3.0);
    let original_tree_top = app.get_tree_top();
    pointer(&window, Button::Left, start, LogicalPosition::new(start.x, start.y + 36.0));
    assert!(app.get_recent_section_height() > 90.0);
    assert!(app.get_tree_top() > original_tree_top);

    ElementHandle::find_by_accessible_label(&window, "最近打开").next().unwrap().mock_single_click(Button::Left);
    assert!(app.get_recent_collapsed());
    assert!(app.get_tree_top() < original_tree_top);
}


#[test]
fn preview_tiles_keep_their_width_as_the_strip_fills_and_mark_videos() {
    let window = window();
    let app = window.global::<App>();
    let video = ImageCell { id: 12, name: "clip.mp4".into(), video: true, ..Default::default() };
    app.set_page(1);
    app.set_preview_id(video.id);
    app.set_preview_items(ModelRc::new(VecModel::from(vec![video.clone()])));
    let tile = || ElementHandle::find_by_accessible_label(&window, "clip.mp4").next().unwrap();
    let width = tile().size().width;
    assert!(width > 25.0);
    assert!(ElementHandle::find_by_accessible_label(&window, "视频").next().is_some());
    let rows = [video].into_iter().chain((0..6).map(|i| ImageCell {
        id: 20 + i, name: format!("image-{i}.jpg").into(), ..Default::default()
    })).collect::<Vec<_>>();
    app.set_preview_items(ModelRc::new(VecModel::from(rows)));
    assert_eq!(tile().size().width, width);
}


#[test]
fn mixed_subassets_drawer_is_independent_and_remembers_height() {
    let window = window();
    let app = window.global::<App>();
    app.set_folder_path("D:/Media".into());
    app.set_split_subassets(true);
    app.set_child_assets_collapsed(true);
    app.set_main_asset_count(1);
    app.set_loaded_images(2);
    app.set_grid_rows(ModelRc::new(VecModel::from(vec![GridRow {
        cells: ModelRc::new(VecModel::from(vec![ImageCell { id: 10, name: "direct.png".into(), ..Default::default() }]))
    }])));
    app.set_subasset_rows(ModelRc::new(VecModel::from(vec![GridRow {
        cells: ModelRc::new(VecModel::from(vec![ImageCell { id: 20, name: "nested.mp4".into(), video: true, ..Default::default() }]))
    }])));
    let find = |name: &str| ElementHandle::find_by_accessible_label(&window, name).next();
    assert!(find("direct.png").is_some());
    assert!(find("nested.mp4").is_none());
    let panel = find("展开子素材").unwrap();
    assert!(panel.absolute_position().y > window.window().size().height as f32 * 0.7);
    panel.mock_single_click(Button::Left);
    assert!(!app.get_child_assets_collapsed());
    assert!(find("direct.png").is_some());
    assert!(find("nested.mp4").is_some());
    let start = app.get_subassets_height();
    let splitter = find("调整子素材高度").unwrap();
    let at = splitter.absolute_position();
    let point = LogicalPosition::new(at.x + splitter.size().width / 2., at.y + 3.);
    pointer(&window, Button::Left, point, LogicalPosition::new(point.x, point.y - 40.));
    assert!(app.get_subassets_height() > start);
    let wanted = app.get_subassets_height();
    find("折叠子素材").unwrap().mock_single_click(Button::Left);
    assert!(find("nested.mp4").is_none());
    find("展开子素材").unwrap().mock_single_click(Button::Left);
    assert!((app.get_subassets_height() - wanted).abs() < 0.1);
    let captured = Rc::new(RefCell::new(None));
    let dest = Rc::clone(&captured);
    app.on_cell_double_clicked(move |id| *dest.borrow_mut() = Some(id));
    let card = find("nested.mp4").unwrap();
    let at = card.absolute_position();
    let p = LogicalPosition::new(at.x + 40., at.y + 30.);
    pointer(&window, Button::Left, p, p);
    pointer(&window, Button::Left, p, p);
    assert_eq!(*captured.borrow(), Some(20));
}

#[test]
fn folder_cards_offer_drag_and_sub_assets_splitter_resizes() {
    let window = window();
    let app = window.global::<App>();
    app.set_folder_path("D:/Media".into());
    app.set_show_descendants(true);
    app.set_child_folders(ModelRc::new(VecModel::from(vec![ChildFolder {
        name: "Folder to move".into(), path: "D:/Media/child".into(), ..Default::default()
    }])));
    let recorded = Rc::new(RefCell::new(None));
    let received = Rc::clone(&recorded);
    app.on_drag_folder_selection(move |path| *received.borrow_mut() = Some(path));
    let folder = ElementHandle::find_by_accessible_label(&window, "Folder to move").next().unwrap();
    let at = folder.absolute_position();
    let from = LogicalPosition::new(at.x + 30.0, at.y + 30.0);
    pointer(&window, Button::Left, from, LogicalPosition::new(from.x + 12.0, from.y));
    assert_eq!(*recorded.borrow(), Some("D:/Media/child".into()));

    let fold = || ElementHandle::find_by_accessible_label(&window, "折叠子素材").next().unwrap();
    let at = fold().absolute_position();
    let from = LogicalPosition::new(at.x - 80.0, at.y - 4.0);
    let previous = app.get_child_height();
    pointer(&window, Button::Left, from, LogicalPosition::new(from.x, from.y + 32.0));
    assert!(app.get_child_height() > previous);
    let size = window.window().size();
    let browser_height = app.get_media_grid_bottom() - app.get_media_grid_top();
    fold().mock_single_click(Button::Left);
    assert!(app.get_child_assets_collapsed());
    assert_eq!(window.window().size(), size);
    assert_eq!(app.get_media_grid_bottom() - app.get_media_grid_top(), browser_height);
    ElementHandle::find_by_accessible_label(&window, "展开子素材").next().unwrap().mock_single_click(Button::Left);
    assert!(!app.get_child_assets_collapsed());

    ElementHandle::find_by_accessible_label(&window, "收起目录").next().unwrap().mock_single_click(Button::Left);
    assert!(app.get_child_folders_collapsed());
    assert_eq!(window.window().size(), size);
    assert_eq!(app.get_media_grid_bottom() - app.get_media_grid_top(), browser_height);
    ElementHandle::find_by_accessible_label(&window, "展开目录").next().unwrap().mock_single_click(Button::Left);
    assert!(!app.get_child_folders_collapsed());
}

#[test]
fn preview_reopen_resets_zoom_according_to_user_setting() {
    let window = window();
    let app = window.global::<App>();
    app.set_dpi_scale(2.0);
    app.set_preview_id(7);
    app.set_preview_w(1600);
    app.set_preview_h(1200);
    app.set_preview_source_w(1600);
    app.set_preview_source_h(1200);
    app.set_preview_canvas_w(800.0);
    app.set_preview_canvas_h(600.0);
    app.set_page(1);

    // Zoom in manually, then reopen with "适应窗口" (0).
    app.invoke_preview_set_percent(250.0);
    assert!(!app.get_preview_fit_mode());
    app.set_settings_preview_zoom(0);
    app.invoke_preview_reset_zoom();
    assert!(app.get_preview_fit_mode());
    assert_eq!(app.get_preview_pan_x(), 0.0);
    assert_eq!(app.get_preview_pan_y(), 0.0);

    // Zoom in manually, then reopen with "1:1" (1).
    app.invoke_preview_set_percent(250.0);
    app.set_settings_preview_zoom(1);
    app.invoke_preview_reset_zoom();
    assert!(!app.get_preview_fit_mode());
    assert!((app.get_preview_zoom() * app.get_dpi_scale() - 1.0).abs() < 1e-4);
    assert_eq!(app.get_preview_pan_x(), 0.0);
    assert_eq!(app.get_preview_pan_y(), 0.0);
}

#[test]
fn titlebar_stays_fixed_when_thumbnail_tasks_start_and_finish() {
    let window = window();
    let app = window.global::<App>();
    app.set_folder_path("D:/Media".into());
    let find = |label| ElementHandle::find_by_accessible_label(&window, label).next().unwrap();
    let title_geometry = || {
        let title = ElementHandle::find_by_element_id(&window, "TitleBar::scope-title").next().unwrap();
        (title.absolute_position(), title.size(), find("功能菜单").absolute_position())
    };
    for width in [1000, 1360] {
        window.window().set_size(PhysicalSize::new(width, 860));
        app.set_active_tasks(0);
        let baseline = title_geometry();
        for count in [1, 0, 4, 0, 2, 0] {
            app.set_active_tasks(count);
            assert_eq!(title_geometry(), baseline, "task state changed titlebar geometry");
            if count > 0 {
                let label = format!("{count} 个任务运行中");
                assert!(ElementHandle::find_by_accessible_label(&window, &label).next().is_none());
            }
        }
    }
    let page = Rc::new(RefCell::new(None));
    let received = Rc::clone(&page);
    app.on_page_requested(move |value| *received.borrow_mut() = Some(value));
    for count in [0, 3] {
        app.set_active_tasks(count);
        find("功能菜单").mock_single_click(Button::Left);
        find("任务").mock_single_click(Button::Left);
        assert_eq!(*page.borrow(), Some(3));
    }
}

#[test]
fn task_status_opens_its_popover_and_links_to_the_tasks_page() {
    let window = window();
    let app = window.global::<App>();
    app.set_active_tasks(2);
    app.set_task_progress(0.5);
    let page = Rc::new(RefCell::new(None));
    let received = Rc::clone(&page);
    app.on_page_requested(move |value| *received.borrow_mut() = Some(value));
    ElementHandle::find_by_accessible_label(&window, "2 个任务进行中")
        .next().unwrap().mock_single_click(Button::Left);
    ElementHandle::find_by_accessible_label(&window, "查看全部")
        .next().unwrap().mock_single_click(Button::Left);
    assert_eq!(*page.borrow(), Some(3));
}

#[test]
fn transfer_dialog_passes_copy_move_and_cancel_to_the_drop_handler() {
    let window = window();
    let app = window.global::<App>();
    app.set_transfer_destination("/local/gallery".into());
    app.set_transfer_count(2);
    let choice = Rc::new(RefCell::new(None));
    let received = Rc::clone(&choice);
    app.on_transfer_choice(move |mode, remember| *received.borrow_mut() = Some((mode, remember)));

    for (label, mode) in [("复制", 1), ("移动", 2), ("取消", 0)] {
        app.set_transfer_open(true);
        ElementHandle::find_by_accessible_label(&window, label)
            .next().unwrap().mock_single_click(Button::Left);
        assert_eq!(*choice.borrow(), Some((mode, false)));
        app.set_transfer_open(false);
    }

    app.set_transfer_open(true);
    ElementHandle::find_by_accessible_label(&window, "以后都不询问")
        .find(|element| element.accessible_role() == Some(i_slint_backend_testing::AccessibleRole::Checkbox))
        .unwrap().mock_single_click(Button::Left);
    ElementHandle::find_by_accessible_label(&window, "复制")
        .next().unwrap().mock_single_click(Button::Left);
    assert_eq!(*choice.borrow(), Some((1, true)));
}

#[test]
fn refresh_keeps_the_visible_grid_and_replaces_external_renames() {
    use std::time::{Duration, Instant};

    let temp = tempfile::tempdir().unwrap();
    let folder = temp.path().join("gallery");
    std::fs::create_dir(&folder).unwrap();
    let folder = folder.canonicalize().unwrap();
    let old = folder.join("old.png");
    std::fs::write(&old, b"test asset").unwrap();
    let mut catalog = Catalog::open_in_memory().unwrap();
    let id = catalog.upsert_folder(&folder).unwrap();
    let scan = scan_folder(&folder, &ScanOptions::default(), &CancellationToken::new(), |_| {}).unwrap();
    catalog.sync_scan(id, &scan).unwrap();
    let items = catalog.images_page(id, &Default::default(), &Default::default(), 0, 10).unwrap().items;
    let (event_tx, event_rx) = crossbeam_channel::unbounded();
    let (thumb_tx, _thumb_rx) = crossbeam_channel::unbounded();
    let (render_tx, _render_rx) = crossbeam_channel::unbounded();
    let (probe_tx, _probe_rx) = crossbeam_channel::unbounded();
    let core = Arc::new(AppCore::new(
        Arc::new(RustImageEngine::new(EngineOptions::default())),
        Arc::new(ThumbnailCache::new(temp.path().join("cache"), 1024 * 1024).unwrap()),
        catalog, Settings::default(), event_tx, event_rx, thumb_tx, render_tx, probe_tx,
        temp.path().to_owned(),
    ));
    core.set_session(Some(crate::core::FolderSession {
        id, generation: 0, path: folder.clone(), sort: Default::default(),
        filter: Default::default(), total: 1, temporary_catalog: None,
    }));
    let window = window();
    let mut state = ui::UiState::new(Arc::clone(&core), &window);
    let app = window.global::<App>();
    app.set_folder_path(folder.to_string_lossy().as_ref().into());
    core.emit(crate::events::AppEvent::PageReady { generation: 0, offset: 0, total: 1, items });
    state.tick();

    let queue: ui::ActionQueue = Rc::new(RefCell::new(Default::default()));
    ui::wire(&window, Rc::clone(&queue));
    let cell = || app.get_grid_rows().row_data(0).unwrap().cells;
    let old_cells = cell();
    let refresh = |state: &mut ui::UiState| {
        app.invoke_refresh();
        loop {
            let Some(action) = queue.borrow_mut().pop_front() else { break };
            action(state);
        }
        assert!(app.get_scanning());
        assert_eq!(cell().row_data(0).unwrap().name, "old.png");
        let deadline = Instant::now() + Duration::from_secs(5);
        while app.get_scanning() {
            assert!(Instant::now() < deadline, "rescan did not finish");
            state.tick();
            std::thread::sleep(Duration::from_millis(10));
        }
    };
    refresh(&mut state);
    assert_eq!(cell(), old_cells, "unchanged assets should keep their grid model");

    std::fs::rename(&old, folder.join("new.png")).unwrap();
    refresh(&mut state);
    assert_eq!(app.get_total_images(), 1);
    assert_eq!(cell().row_data(0).unwrap().name, "new.png");
}

#[test]
fn renaming_keeps_the_extension_and_visible_asset_identity() {
    use std::time::{Duration, Instant};

    let temp = match std::env::var_os("GIMAGE_SMB_TEST_ROOT") {
        Some(root) => tempfile::tempdir_in(root).unwrap(),
        None => tempfile::tempdir().unwrap(),
    };
    let root = temp.path().canonicalize().unwrap();
    let folder = root.join("gallery");
    std::fs::create_dir(&folder).unwrap();
    let old = folder.join("旧素材.原稿.png");
    std::fs::write(&old, b"fixture").unwrap();
    let mut catalog = Catalog::open_in_memory().unwrap();
    let folder_id = catalog.upsert_folder(&folder).unwrap();
    let scan = scan_folder(&folder, &ScanOptions::default(), &CancellationToken::new(), |_| {}).unwrap();
    catalog.sync_scan(folder_id, &scan).unwrap();
    catalog.touch_folder_scan(folder_id).unwrap();
    let items = catalog.images_page(folder_id, &Default::default(), &Default::default(), 0, 10).unwrap().items;
    let image = items[0].id;
    let (events, event_rx) = crossbeam_channel::unbounded();
    let (thumbs, _thumb_rx) = crossbeam_channel::unbounded();
    let (renders, _render_rx) = crossbeam_channel::unbounded();
    let (probes, _probe_rx) = crossbeam_channel::unbounded();
    let cache = tempfile::tempdir().unwrap();
    let core = Arc::new(AppCore::new(
        Arc::new(RustImageEngine::new(EngineOptions::default())),
        Arc::new(ThumbnailCache::new(cache.path().join("thumbs"), 1024 * 1024).unwrap()),
        catalog, Settings::default(), events, event_rx, thumbs, renders, probes, cache.path().to_owned(),
    ));
    core.set_session(Some(crate::core::FolderSession {
        id: folder_id, generation: 0, path: folder.clone(), sort: Default::default(),
        filter: Default::default(), total: 1, temporary_catalog: None,
    }));

    let window = window();
    let app = window.global::<App>();
    let mut state = ui::UiState::new(Arc::clone(&core), &window);
    let queue: ui::ActionQueue = Rc::new(RefCell::new(Default::default()));
    ui::wire(&window, Rc::clone(&queue));
    app.set_folder_path(crate::util::display_path(&folder).into());
    core.emit(crate::events::AppEvent::PageReady { generation: 0, offset: 0, total: 1, items });
    state.tick();
    let pump = |state: &mut ui::UiState| {
        loop {
            let Some(action) = queue.borrow_mut().pop_front() else { break };
            action(state);
        }
        state.tick();
    };
    let cell = || app.get_grid_rows().iter().find_map(|row| row.cells.row_data(0)).unwrap();
    let wait = |state: &mut ui::UiState, done: &dyn Fn() -> bool| {
        let deadline = Instant::now() + Duration::from_secs(12);
        while !done() {
            assert!(Instant::now() < deadline, "rename did not finish");
            pump(state);
            assert_eq!(i64::from(cell().id), image);
            std::thread::sleep(Duration::from_millis(15));
        }
    };
    let key = |text: slint::SharedString| {
        window.window().dispatch_event(WindowEvent::KeyPressed { text: text.clone() });
        window.window().dispatch_event(WindowEvent::KeyReleased { text });
    };

    app.invoke_file_action(image as i32, "rename".into());
    pump(&mut state);
    assert_eq!(app.get_file_name_selection_end() as usize, "旧素材.原稿".len());
    let warning = app.invoke_file_name_error("素材.unknown".into(), true);
    assert!(!warning.is_empty());
    assert_eq!(app.invoke_file_name_error("目录.unknown".into(), false), "");
    app.set_file_rename("素材.unknown".into());
    assert!(ElementHandle::find_by_element_id(&window, "FileRenameDialog::name-warning").next().is_some());
    key(Key::Return.into());
    assert_eq!(app.get_file_rename(), "素材.unknown");
    app.set_file_rename("".into());
    app.invoke_file_action(image as i32, "rename".into());
    pump(&mut state);
    key("新".into());
    key(Key::Return.into());
    wait(&mut state, &|| cell().name == "新.png" && !app.get_scanning());
    assert_eq!(std::fs::read(folder.join("新.png")).unwrap(), b"fixture");
    assert!(!old.exists());

    app.invoke_directory_action(crate::util::display_path(&folder).into(), "rename".into());
    pump(&mut state);
    assert_eq!(app.get_file_rename(), "gallery");
    app.invoke_file_rename_accepted("renamed".into());
    app.set_file_rename("".into());
    let new_folder = root.join("renamed");
    let display = crate::util::display_path(&new_folder);
    wait(&mut state, &|| app.get_folder_path() == display && !app.get_scanning());
    assert_eq!(std::fs::read(new_folder.join("新.png")).unwrap(), b"fixture");
    assert_eq!(core.catalog.lock().image_at_path(&new_folder.join("新.png")).unwrap().unwrap().id, image);
}

#[test]
fn clipboard_path_notice_has_separate_preview_and_dismiss_actions() {
    let window = window();
    let app = window.global::<App>();
    let label = "剪贴板中的素材「图.png」\n点击预览";
    app.set_clipboard_path_message(label.into());
    let previewed = Rc::new(std::cell::Cell::new(false));
    let activation = Rc::clone(&previewed);
    app.on_clipboard_path_preview(move || activation.set(true));
    let dismissed = Rc::new(std::cell::Cell::new(false));
    let dismissal = Rc::clone(&dismissed);
    app.on_clipboard_path_dismissed(move || dismissal.set(true));
    ElementHandle::find_by_accessible_label(&window, label)
        .find(|element| element.accessible_role() == Some(i_slint_backend_testing::AccessibleRole::Button))
        .unwrap().mock_single_click(Button::Left);
    assert!(previewed.get());
    assert!(!dismissed.get());
    ElementHandle::find_by_accessible_label(&window, "关闭提示")
        .next().unwrap().mock_single_click(Button::Left);
    assert!(dismissed.get());
}

#[test]
fn status_bars_keep_current_file_facts_right_of_the_actions() {
    let window = window();
    let app = window.global::<App>();
    app.set_folder_path("D:/Samples".into());
    app.set_total_images(10);
    app.set_selected_id(5);
    app.set_sel_format("PNG".into());
    app.set_sel_dims("4000 × 3000".into());
    app.set_sel_size("7.2 MB".into());
    let find = |label| ElementHandle::find_by_accessible_label(&window, label).next();
    let center = |item: &ElementHandle| item.absolute_position().x + item.size().width / 2.0;
    let center_action = find("全选").unwrap();
    assert!((center(&center_action) - 680.0).abs() < 1.0);
    let browser_file = find("PNG  ·  4000 × 3000  ·  7.2 MB").unwrap();
    assert!(browser_file.absolute_position().x > 1000.0);

    app.set_page(1);
    app.set_preview_id(5);
    app.set_preview_pos(3);
    app.set_preview_total(10);
    app.set_preview_source_w(4000);
    app.set_preview_source_h(3000);
    let legend = "3 / 10  ·  PNG  ·  4000 × 3000  ·  7.2 MB";
    let mut metadata = ElementHandle::find_by_accessible_label(&window, legend);
    let image_file = metadata.next().expect("image preview should show file metadata");
    assert!(metadata.next().is_none(), "image preview must not repeat file metadata in its centered controls");
    let image_tools = find("图片预览操作").unwrap();
    assert!((center(&image_tools) - 680.0).abs() < 1.0,
        "preview tools should be centered; center={}", center(&image_tools));
    let zoom = find("缩放百分比").unwrap();
    assert!(zoom.absolute_position().x >= image_tools.absolute_position().x);
    assert!(zoom.absolute_position().x + zoom.size().width <= image_tools.absolute_position().x + image_tools.size().width);
    assert!(image_file.absolute_position().x > 950.0);
    assert!(image_file.absolute_position().x > image_tools.absolute_position().x + image_tools.size().width);
    assert!(image_file.absolute_position().y >= image_tools.absolute_position().y - 4.0);
    for control in ["收藏", "缩放百分比", "放大", "缩小"] {
        assert!(find(control).is_some(), "preview must keep its {control} control");
    }

    app.set_page(2);
    app.set_edit_id(5);
    app.set_edit_dirty(true);
    app.set_can_undo(true);
    app.set_edit_original_size("4000 × 3000".into());
    app.set_edit_info("1800 × 2500".into());
    let editor_status = find("未保存").unwrap();
    assert!(editor_status.absolute_position().x < 30.0);
    let editor_file = find("PNG  ·  原始 4000 × 3000  ·  7.2 MB  ·  编辑后 1800 × 2500").unwrap();
    assert!(editor_file.absolute_position().x > 880.0);
    let undo = find(if app.get_macos() { "撤销 · ⌘Z" } else { "撤销 · Ctrl+Z" }).unwrap();
    assert!((center(&undo) - 680.0).abs() < 45.0);
    let calls = Rc::new(RefCell::new(0));
    let captured = Rc::clone(&calls);
    app.on_undo(move || *captured.borrow_mut() += 1);
    undo.mock_single_click(Button::Left);
    assert_eq!(*calls.borrow(), 1);
}

#[test]
fn browser_status_bar_spans_the_window_below_both_sidebars() {
    let window = window();
    let app = window.global::<App>();
    app.set_folder_path("/素材".into());
    app.set_total_images(3);
    app.set_marked_count(2);
    for macos in [true, false] {
        app.set_macos(macos);
        app.set_windows(!macos);
        for (left, right) in [(true, true), (false, true), (true, false), (false, false)] {
            app.set_browser_left_open(left);
            app.set_browser_right_open(right);
            let status = ElementHandle::find_by_accessible_label(&window, "状态栏")
                .next().expect("browsing should show a status bar");
            let position = status.absolute_position();
            let size = status.size();
            assert_eq!(position.x, 0.0);
            assert_eq!(size.width, 1360.0);
            assert_eq!(size.height, 30.0);
            assert_eq!(position.y + size.height, 860.0);
            assert_eq!(app.get_media_grid_bottom(), position.y);
        }
    }
    let task = ElementHandle::find_by_accessible_label(&window, "任务状态").next().unwrap();
    let sidebar = ElementHandle::find_by_accessible_label(&window, "显示右侧信息栏").next().unwrap();
    assert_eq!(task.size(), sidebar.size());
    let ring = ElementHandle::find_by_element_id(&window, "TaskStatus::ring").next().unwrap();
    assert_eq!(ring.size().width, 17.0);
    app.set_page(1);
    for (left, right) in [(true, true), (false, true), (true, false), (false, false)] {
        app.set_browser_left_open(left);
        app.set_browser_right_open(right);
        let status = ElementHandle::find_by_accessible_label(&window, "状态栏")
            .next().expect("preview should also show a full-width status bar");
        let position = status.absolute_position();
        let size = status.size();
        assert_eq!(position.x, 0.0);
        assert_eq!(size.width, 1360.0);
        assert_eq!(size.height, 30.0);
        assert_eq!(position.y + size.height, 860.0);
    }
}

#[test]
fn empty_sidebar_shows_section_names_without_resize_handles() {
    let window = window();
    let app = window.global::<App>();
    app.set_browser_left_open(true);
    for label in ["最近打开", "待收录", "资源库", "暂无资源库", "格式"] {
        assert!(ElementHandle::find_by_accessible_label(&window, label).next().is_some(), "{label}");
    }
    assert!(ElementHandle::find_by_element_id(&window, "SectionResize::grab").next().is_none());
}

#[test]
fn cut_and_paste_context_menus_work_on_file_folder_and_blank_area() {
    let window = window();
    let app = window.global::<App>();
    app.set_folder_path("D:\\Media".into());
    app.set_child_folders(ModelRc::new(VecModel::from(vec![
        ChildFolder { name: "Sub".into(), path: "D:\\Media\\Sub".into(), media: 0, ..Default::default() },
    ])));
    app.set_file_grid_prefix(1);
    app.set_grid_rows(ModelRc::new(VecModel::from(vec![GridRow {
        cells: ModelRc::new(VecModel::from(vec![
            ImageCell { id: 7, name: "pic.png".into(), ..Default::default() },
        ])),
    }])));

    let file_action = Rc::new(RefCell::new(None));
    let capture = Rc::clone(&file_action);
    app.on_file_action(move |id, action| *capture.borrow_mut() = Some((id, action.to_string())));

    let dir_action = Rc::new(RefCell::new(None));
    let capture = Rc::clone(&dir_action);
    app.on_directory_action(move |path, action| *capture.borrow_mut() = Some((path.to_string(), action.to_string())));

    let browser_key = Rc::new(RefCell::new(None));
    let capture = Rc::clone(&browser_key);
    app.on_browser_key(move |key, delta| *capture.borrow_mut() = Some((key.to_string(), delta)));

    // File right-click -> 剪切文件
    ElementHandle::find_by_accessible_label(&window, "pic.png")
        .next().unwrap().mock_single_click(Button::Right);
    ElementHandle::find_by_accessible_label(&window, "文件管理")
        .next().unwrap().mock_single_click(Button::Left);
    ElementHandle::find_by_accessible_label(&window, "剪切文件")
        .next().unwrap().mock_single_click(Button::Left);
    assert_eq!(*file_action.borrow(), Some((7, "cut-file".into())));

    // Folder right-click without clipboard files -> 剪切文件夹 visible, 粘贴 hidden
    app.set_clipboard_has_files(false);
    ElementHandle::find_by_accessible_label(&window, "Sub")
        .next().unwrap().mock_single_click(Button::Right);
    ElementHandle::find_by_accessible_label(&window, "文件夹操作")
        .next().unwrap().mock_single_click(Button::Left);
    assert!(ElementHandle::find_by_accessible_label(&window, "复制文件夹").next().is_some());
    assert!(ElementHandle::find_by_accessible_label(&window, "粘贴到此文件夹").next().is_none());
    ElementHandle::find_by_accessible_label(&window, "剪切文件夹")
        .next().unwrap().mock_single_click(Button::Left);
    assert_eq!(*dir_action.borrow(), Some(("D:\\Media\\Sub".into(), "cut".into())));

    // Blank area right-click without clipboard files -> 粘贴 hidden
    let blank = LogicalPosition::new(650.0, 650.0);
    pointer(&window, Button::Right, blank, blank);
    assert!(ElementHandle::find_by_accessible_label(&window, "粘贴").next().is_none());
    ElementHandle::find_by_accessible_label(&window, "刷新")
        .next().unwrap().mock_single_click(Button::Left);

    // With clipboard files -> both menus offer paste, with a destination-specific label on the folder.
    app.set_clipboard_has_files(true);
    ElementHandle::find_by_accessible_label(&window, "Sub")
        .next().unwrap().mock_single_click(Button::Right);
    ElementHandle::find_by_accessible_label(&window, "文件夹操作")
        .next().unwrap().mock_single_click(Button::Left);
    ElementHandle::find_by_accessible_label(&window, "粘贴到此文件夹")
        .next().unwrap().mock_single_click(Button::Left);
    assert_eq!(*dir_action.borrow(), Some(("D:\\Media\\Sub".into(), "paste".into())));

    pointer(&window, Button::Right, blank, blank);
    ElementHandle::find_by_accessible_label(&window, "粘贴")
        .next().unwrap().mock_single_click(Button::Left);
    assert_eq!(*browser_key.borrow(), Some(("paste".into(), 0)));
}

#[test]
fn feature_menu_exposes_manual_update_on_windows_and_macos() {
    let window = window();
    let app = window.global::<App>();
    let requests = Rc::new(RefCell::new(0));
    let capture = Rc::clone(&requests);
    app.on_check_updates(move || *capture.borrow_mut() += 1);
    let find = |label| ElementHandle::find_by_accessible_label(&window, label).next();
    for macos in [false, true] {
        app.set_macos(macos);
        app.set_windows(!macos);
        app.set_updater_available(true);
        find("功能菜单").unwrap().mock_single_click(Button::Left);
        assert!(app.get_toolbar_menu_open());
        find("检查更新").unwrap().mock_single_click(Button::Left);
        assert!(!app.get_toolbar_menu_open());
    }
    assert_eq!(*requests.borrow(), 2);
    app.set_updater_available(false);
    find("功能菜单").unwrap().mock_single_click(Button::Left);
    assert!(find("检查更新").is_none());
    assert!(find("设置").is_some());
}

#[test]
fn settings_window_shows_all_sections_without_advanced_toggle() {
    i_slint_backend_testing::init_no_event_loop();
    let settings = crate::SettingsWindow::new().unwrap();
    settings.show().unwrap();
    let app = settings.global::<App>();

    let applied = Rc::new(RefCell::new(false));
    let capture = Rc::clone(&applied);
    app.on_settings_apply(move || *capture.borrow_mut() = true);
    let cleared = Rc::new(RefCell::new(false));
    let capture = Rc::clone(&cleared);
    app.on_cache_clear(move || *capture.borrow_mut() = true);
    let find = |label| ElementHandle::find_by_accessible_label(&settings, label).next();

    for macos in [false, true] {
        app.set_macos(macos);
        app.set_windows(!macos);
        for section in ["外观", "扫描与性能", "资源库", "待收录目录", "缓存与数据", "关于"] {
            assert!(find(section).is_some(), "missing {section}");
        }
        assert!(find("高级设置").is_none());
        assert_eq!(find("文件右键菜单").is_some(), !macos);
    }

    find("缓存与数据").unwrap().mock_single_click(Button::Left);
    find("清理缩略图缓存").unwrap().mock_single_click(Button::Left);
    assert!(*cleared.borrow());

    find("外观").unwrap().mock_single_click(Button::Left);
    ElementHandle::find_by_accessible_label(&settings, "减少动画")
        .find(|el| el.accessible_role() == Some(i_slint_backend_testing::AccessibleRole::Checkbox))
        .unwrap()
        .mock_single_click(Button::Left);
    assert!(*applied.borrow());
    assert!(find("关闭").is_some());
}

#[test]
fn macos_places_traffic_light_window_controls_on_the_top_left() {
    let window = window();
    let app = window.global::<App>();

    // Windows default: controls stay on the top-right
    app.set_macos(false);
    app.set_windows(true);
    let win_close = ElementHandle::find_by_accessible_label(&window, "关闭").next().unwrap();
    assert!(win_close.absolute_position().x > 1200.0);

    // macOS: traffic lights sit on the top-left in Close, Minimize, Maximize order
    app.set_macos(true);
    app.set_windows(false);
    let close = ElementHandle::find_by_accessible_label(&window, "关闭").next().unwrap();
    let minimize = ElementHandle::find_by_accessible_label(&window, "最小化").next().unwrap();
    let maximize = ElementHandle::find_by_accessible_label(&window, "最大化").next().unwrap();
    assert!(close.absolute_position().x < 40.0);
    assert!(close.absolute_position().x < minimize.absolute_position().x);
    assert!(minimize.absolute_position().x < maximize.absolute_position().x);
    assert!(maximize.absolute_position().x < 100.0);

    let events = Rc::new(RefCell::new(Vec::new()));
    {
        let log = Rc::clone(&events);
        app.on_exit_requested(move || log.borrow_mut().push("close"));
    }
    {
        let log = Rc::clone(&events);
        window.on_minimize_window(move || log.borrow_mut().push("minimize"));
    }
    {
        let log = Rc::clone(&events);
        window.on_toggle_maximize(move || log.borrow_mut().push("maximize"));
    }
    minimize.mock_single_click(Button::Left);
    maximize.mock_single_click(Button::Left);
    close.mock_single_click(Button::Left);
    assert_eq!(*events.borrow(), vec!["minimize", "maximize", "close"]);

    // Settings window also places macOS close traffic light on the top-left
    let settings = crate::SettingsWindow::new().unwrap();
    settings.show().unwrap();
    let sapp = settings.global::<App>();
    sapp.set_macos(true);
    sapp.set_windows(false);
    let settings_close = ElementHandle::find_by_accessible_label(&settings, "关闭设置").next().unwrap();
    assert!(settings_close.absolute_position().x < 40.0);
}

#[test]
fn keyboard_navigation_keeps_focus_after_clicked_row_scrolls_out_of_listview() {
    let window = window();
    let app = window.global::<App>();
    app.set_folder_path("D:\\Media".into());
    app.set_columns(4);
    let rows: Vec<GridRow> = (0..30)
        .map(|row| GridRow {
            cells: ModelRc::new(VecModel::from(
                (0..4)
                    .map(|col| {
                        let id = row * 4 + col + 1;
                        ImageCell { id, name: format!("img-{id}.png").into(), ..Default::default() }
                    })
                    .collect::<Vec<_>>(),
            )),
        })
        .collect();
    app.set_grid_rows(ModelRc::new(VecModel::from(rows)));

    // Click the first card with the mouse, then navigate down past the first page
    let first_card = ElementHandle::find_by_accessible_label(&window, "img-1.png").next().unwrap();
    let pos = first_card.absolute_position();
    let click = LogicalPosition::new(pos.x + 20.0, pos.y + 20.0);
    pointer(&window, Button::Left, click, click);

    let steps = Rc::new(RefCell::new(0i32));
    let weak = window.as_weak();
    let counter = Rc::clone(&steps);
    app.on_browser_key(move |key, delta| {
        if key == "step" && delta > 0 {
            let mut n = counter.borrow_mut();
            *n += 1;
            if let Some(w) = weak.upgrade() {
                w.global::<App>().set_reveal_grid_index(*n * 4);
            }
        }
    });

    for _ in 0..12 {
        window.window().dispatch_event(WindowEvent::KeyPressed { text: Key::DownArrow.into() });
        window.window().dispatch_event(WindowEvent::KeyReleased { text: Key::DownArrow.into() });
    }
    assert_eq!(*steps.borrow(), 12);
}

#[test]
fn switching_layouts_reveals_a_selection_below_the_first_screen() {
    let window = window();
    let app = window.global::<App>();
    app.set_folder_path("Media".into());
    app.set_columns(4);
    app.set_selected_id(81);
    let rows = (0..30).map(|row| GridRow {
        cells: ModelRc::new(VecModel::from((1..=4).map(|col| {
            let id = row * 4 + col;
            ImageCell { id, name: format!("item-{id}").into(), ..Default::default() }
        }).collect::<Vec<_>>())),
    }).collect::<Vec<_>>();
    app.set_grid_rows(ModelRc::new(VecModel::from(rows)));
    app.set_flow_height(6000.);
    for (layout, y) in [(1, 3500.), (2, 1700.), (0, 0.)] {
        app.set_browser_layout(layout);
        app.set_placements(ModelRc::new(VecModel::from(vec![
            crate::Placement { slot: 80, row: 20, col: 0, x: 0., y, w: 140., h: 160. }
        ])));
        app.set_reveal_grid_index(80);
        app.set_reveal_top(y);
        app.set_reveal_height(160.);
        app.set_reveal_sequence(app.get_reveal_sequence() + 1);
        i_slint_backend_testing::mock_elapsed_time(std::time::Duration::from_millis(50));
        let card = ElementHandle::find_by_accessible_label(&window, "item-81").next()
            .unwrap_or_else(|| panic!("missing selection in layout {layout}"));
        let top = card.absolute_position().y;
        assert!(top >= app.get_file_grid_y() - 1. && top + card.size().height <= app.get_file_grid_y() + app.get_file_grid_height() + 1.,
            "layout {layout}, card {top}, scroll {}", app.get_file_grid_scroll());
    }
}

#[test]
fn animated_preview_advances_and_does_not_overwrite_the_next_still_image() {
    use std::time::{Duration, Instant};

    let temp = tempfile::tempdir().unwrap();
    let gallery = temp.path().join("gallery");
    std::fs::create_dir(&gallery).unwrap();
    std::fs::write(gallery.join("motion.gif"), include_bytes!("../tests/fixtures/preview-animated.gif")).unwrap();
    image::RgbaImage::from_pixel(20, 16, image::Rgba([255, 230, 4, 255]))
        .save(gallery.join("still.png")).unwrap();
    let mut catalog = Catalog::open_in_memory().unwrap();
    let folder = catalog.upsert_folder(&gallery).unwrap();
    let scan = scan_folder(&gallery, &ScanOptions::default(), &CancellationToken::new(), |_| {}).unwrap();
    catalog.sync_scan(folder, &scan).unwrap();
    let items = catalog.images_page(folder, &Default::default(), &Default::default(), 0, 10).unwrap().items;
    let id = |name| items.iter().find(|item| item.path.ends_with(name)).unwrap().id as i32;

    let (event_tx, event_rx) = crossbeam_channel::unbounded();
    let (thumb_tx, _thumb_rx) = crossbeam_channel::unbounded();
    let (render_tx, render_rx) = crossbeam_channel::unbounded();
    let (probe_tx, _probe_rx) = crossbeam_channel::unbounded();
    let core = Arc::new(AppCore::new(
        Arc::new(RustImageEngine::new(EngineOptions::default())),
        Arc::new(ThumbnailCache::new(temp.path().join("thumbs"), 1024 * 1024).unwrap()),
        catalog, Settings::default(), event_tx, event_rx, thumb_tx, render_tx, probe_tx, temp.path().to_path_buf(),
    ));
    let window = window();
    let mut state = ui::UiState::new(Arc::clone(&core), &window);
    let queue: ui::ActionQueue = Rc::new(RefCell::new(Default::default()));
    ui::wire(&window, Rc::clone(&queue));
    let app = window.global::<App>();
    let open = |id, state: &mut ui::UiState| {
        app.invoke_file_action(id, "preview".into());
        loop {
            let Some(action) = queue.borrow_mut().pop_front() else { break };
            action(state);
        }
        let request = render_rx.try_iter().flatten().last().unwrap();
        let rendered = core.engine.render(&request.path, &request.params, request.max_edge).unwrap();
        core.events.send(crate::events::AppEvent::RenderReady {
            seq: request.seq, kind: request.kind, id: request.id, image: crate::util::pixel_buffer(&rendered),
        }).unwrap();
        state.tick();
        assert_eq!(app.get_page(), 1);
        assert!(!app.get_preview_loading());
    };
    open(id("motion.gif"), &mut state);
    let center = || {
        let pixels = app.get_preview_image().to_rgba8().unwrap();
        pixels.as_slice()[pixels.width() as usize * 3 + 5]
    };
    let initial = center();
    let deadline = Instant::now() + Duration::from_secs(3);
    while center() == initial && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(10));
        state.tick();
    }
    assert_ne!(center(), initial, "preview should replace the first image with a later frame");
    assert_eq!((app.get_preview_w(), app.get_preview_h()), (12, 8));

    open(id("still.png"), &mut state);
    let still = center();
    assert_ne!(still, initial);
    let deadline = Instant::now() + Duration::from_millis(300);
    while Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(10));
        state.tick();
        assert_eq!(center(), still, "the previous animation must stop when switching files");
    }
    assert_eq!((app.get_preview_w(), app.get_preview_h()), (20, 16));
}

#[test]
fn restored_maximum_view_starts_with_one_column_at_150_percent() {
    i_slint_backend_testing::init_no_event_loop();
    let window = MainWindow::new().unwrap();
    let app = window.global::<App>();
    app.set_card_size_level(12);
    app.set_compact_layout(true);
    app.set_hide_filenames(true);
    app.set_browser_left_open(false);
    app.set_browser_right_open(false);
    app.set_folder_path("Media".into());
    window.window().dispatch_event(WindowEvent::ScaleFactorChanged { scale_factor: 1.5 });
    window.window().set_size(PhysicalSize::new(1410, 1020));
    window.show().unwrap();
    i_slint_backend_testing::mock_elapsed_time(std::time::Duration::from_millis(50));
    assert_eq!(app.get_columns(), 1);
}

#[test]
fn minimum_width_keeps_navigation_search_and_window_controls_visible() {
    let window = window();
    let app = window.global::<App>();
    app.set_folder_path("/素材".into());
    window.window().set_size(PhysicalSize::new(940, 600));
    slint::platform::update_timers_and_animations();
    for mac in [true, false] {
        app.set_windows(!mac);
        app.set_macos(mac);
        for label in ["搜索素材", "视图", "功能菜单", "关闭", if mac { "后退 · ⌘[" } else { "后退 · Alt+←" }] {
            let item = ElementHandle::find_by_accessible_label(&window, label).next().unwrap();
            let x = item.absolute_position().x;
            let width = item.size().width;
            assert!(x >= 0. && width > 0. && x + width <= 940., "{label} at {x}, width {width}, mac={mac}");
        }
    }
}

#[test]
fn compact_toolbar_expands_search_and_keeps_sort_and_layout_in_menus() {
    use std::time::Duration;
    let window = window();
    window.window().set_size(PhysicalSize::new(940, 600));
    let app = window.global::<App>();
    app.set_folder_path("/素材".into());
    app.set_sort_index(1);
    app.set_sort_descending(true);
    let find = |label| ElementHandle::find_by_accessible_label(&window, label).next();
    let search = find("搜索素材").unwrap();
    assert_eq!(search.size().width, 32.);
    assert!(find("显示搜索筛选").is_none());
    assert!(find("瀑布流").is_none());

    search.mock_single_click(Button::Left);
    assert!(find("搜索素材").unwrap().size().width > 100.);
    assert!(find("显示搜索筛选").is_some());
    window.window().dispatch_event(WindowEvent::KeyPressed { text: Key::Escape.into() });
    window.window().dispatch_event(WindowEvent::KeyReleased { text: Key::Escape.into() });
    i_slint_backend_testing::mock_elapsed_time(Duration::from_millis(200));
    assert_eq!(find("搜索素材").unwrap().size().width, 32.);

    let chosen = Rc::new(RefCell::new(None));
    let capture = Rc::clone(&chosen);
    app.on_sort_changed(move |index, descending| *capture.borrow_mut() = Some((index, descending)));
    find("排序 · 日期降序").unwrap().mock_single_click(Button::Left);
    assert!(find("名称").is_some() && find("大小").is_some());
    find("升序").unwrap().invoke_accessible_default_action();
    assert_eq!(*chosen.borrow(), Some((1, false)));

    let weak = window.as_weak();
    app.on_layout_changed(move |layout| weak.unwrap().global::<App>().set_browser_layout(layout));
    find("视图").unwrap().mock_single_click(Button::Left);
    find("瀑布流").unwrap().mock_single_click(Button::Left);
    assert_eq!(app.get_browser_layout(), 1);
    assert!(find("隐藏文件名").is_some());
}
