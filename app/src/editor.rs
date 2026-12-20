use super::*;

impl UiState {
    pub(super) fn park_editor(&mut self) {
        if self.edit.id >= 0 {
            let _ = self.core.renders.send(None);
            if let Some(app) = self.app() {
                app.set_edit_image(slint::Image::default());
            }
        }
        if self.edit.id >= 0 && (self.edit.history.len() > 1 || !self.edit.params.is_identity()) {
            self.drafts.insert(
                self.edit.id,
                std::mem::replace(&mut self.edit, EditState::empty()),
            );
        } else {
            self.edit = EditState::empty();
        }
        self.pending_edit_render = None;
        self.cancel_mark();
    }

    pub(super) fn draft_for(&self, id: i64) -> Option<&EditState> {
        if id < 0 {
            return None;
        }
        if self.edit.id == id {
            Some(&self.edit)
        } else {
            self.drafts.get(&id)
        }
    }

    pub(super) fn open_editor(&mut self, id: i64) {
        if self.saving.is_some() || (self.edit.id == id && self.page == 2) {
            return;
        }
        if self.confirm_editor_leave(EditorDestination::Editor(id)) {
            return;
        }
        if self.ui.window().is_fullscreen() {
            self.ui.invoke_toggle_fullscreen();
        }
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
        if meta.format.is_video() {
            self.toast("视频可预览，图片编辑仅适用于图片。".into(), true);
            return;
        }
        if self.page == 1 {
            self.clear_preview_buffer();
        }
        self.leave_conversion_if_open();
        self.leave_rename_if_open();
        self.park_editor();
        self.edit = self.drafts.remove(&id).unwrap_or_else(|| {
            let params = actions::load_edit_params(&self.core, id);
            let (width, height) = oriented_dimensions(&meta);
            let cursor = usize::from(!params.is_identity());
            EditState {
                id,
                params: params.clone(),
                history: if params.is_identity() {
                    vec![params]
                } else {
                    vec![EditParams::default(), params]
                },
                cursor,
                seq: 0,
                base_width: width,
                base_height: height,
                last_push: Instant::now() - Duration::from_secs(5),
                version: file_version(&meta.path).ok(),
                path: meta.path.clone(),
            }
        });
        self.page = 2;
        self.update_thumbnail_viewport(0..0);
        self.cancel_mark();
        self.select(id);
        let Some(app) = self.app() else { return };
        app.set_edit_id(id as i32);
        app.set_edit_w(0);
        app.set_edit_h(0);
        app.set_edit_loading(true);
        app.set_edit_dirty(!self.edit.params.is_identity());
        app.set_rotation(self.edit.params.rotation.degrees());
        app.set_flip_h(self.edit.params.flip_horizontal);
        app.set_flip_v(self.edit.params.flip_vertical);
        app.set_exposure(self.edit.params.exposure);
        app.set_contrast(self.edit.params.contrast);
        app.set_saturation(self.edit.params.saturation);
        app.set_temperature(self.edit.params.temperature);
        app.set_has_crop(self.edit.params.crop.is_some());
        app.set_crop_mode(false);
        self.update_history_ui();
        app.set_page(2);
        app.set_sel_name(file_name_of(&meta.path).into());
        drop(app);
        self.edit_render_now();
    }

    pub(super) fn sync_edit_size_info(&self) {
        if let Some(app) = self.app() {
            let (width, height) = (self.edit.base_width, self.edit.base_height);
            app.set_edit_original_size(if width > 0 && height > 0 {
                format!("{width} × {height}").into()
            } else {
                "".into()
            });
            app.set_edit_info(
                self.edit
                    .params
                    .edited_dimensions(width, height)
                    .map(|(w, h)| format!("{w} × {h}").into())
                    .unwrap_or_default(),
            );
        }
    }

    pub(super) fn edit_render_now(&mut self) {
        if self.edit.id < 0 {
            return;
        }
        self.sync_edit_size_info();
        let seq = actions::request_render(
            &self.core,
            RenderKind::Editor,
            self.edit.id,
            self.edit.path.clone(),
            self.edit.params.clone(),
            Some(1800),
        );
        self.edit.seq = seq;
        if let Some(app) = self.app()
            && app.get_edit_w() == 0
        {
            app.set_edit_loading(true);
        }
    }

    pub(super) fn schedule_edit_render(&mut self) {
        self.pending_edit_render = Some(Instant::now() + Duration::from_millis(120));
    }

    pub(super) fn push_history(&mut self) {
        self.edit.history.truncate(self.edit.cursor + 1);
        self.edit.history.push(self.edit.params.clone());
        if self.edit.history.len() > 80 {
            self.edit.history.drain(0..40);
        }
        self.edit.cursor = self.edit.history.len() - 1;
        self.update_history_ui();
    }

    pub(super) fn update_history_ui(&self) {
        if let Some(app) = self.app() {
            app.set_can_undo(self.edit.cursor > 0);
            app.set_can_redo(self.edit.cursor + 1 < self.edit.history.len());
        }
    }

    pub(super) fn apply_params(&mut self, mutate: impl FnOnce(&mut EditParams)) {
        if self.edit.id < 0 || self.saving.is_some() {
            return;
        }
        mutate(&mut self.edit.params);
        self.edit.params = self.edit.params.normalized();
        if self.edit.last_push.elapsed() > Duration::from_millis(500) {
            self.push_history();
            self.edit.last_push = Instant::now();
        }
        if let Some(app) = self.app() {
            app.set_rotation(self.edit.params.rotation.degrees());
            app.set_has_crop(self.edit.params.crop.is_some());
            app.set_exposure(self.edit.params.exposure);
            app.set_contrast(self.edit.params.contrast);
            app.set_saturation(self.edit.params.saturation);
            app.set_temperature(self.edit.params.temperature);
            app.set_edit_dirty(!self.edit.params.is_identity());
        }
        self.sync_edit_size_info();
        self.schedule_edit_render();
    }

    pub(super) fn undo(&mut self) {
        if self.saving.is_some() {
            return;
        }
        if !self.mark_draft.points.is_empty() || self.mark_draft.pointer_down {
            self.cancel_mark();
            return;
        }
        self.flush_history();
        if self.edit.cursor == 0 {
            return;
        }
        self.edit.cursor -= 1;
        self.edit.params = self.edit.history[self.edit.cursor].clone();
        self.sync_params_ui();
        self.render_edit_immediately();
        self.update_history_ui();
    }

    pub(super) fn redo(&mut self) {
        if self.saving.is_some() {
            return;
        }
        if self.edit.cursor + 1 >= self.edit.history.len() {
            return;
        }
        self.edit.cursor += 1;
        self.edit.params = self.edit.history[self.edit.cursor].clone();
        self.sync_params_ui();
        self.render_edit_immediately();
        self.update_history_ui();
    }

    pub(super) fn sync_params_ui(&mut self) {
        if let Some(app) = self.app() {
            app.set_rotation(self.edit.params.rotation.degrees());
            app.set_flip_h(self.edit.params.flip_horizontal);
            app.set_flip_v(self.edit.params.flip_vertical);
            app.set_exposure(self.edit.params.exposure);
            app.set_contrast(self.edit.params.contrast);
            app.set_saturation(self.edit.params.saturation);
            app.set_temperature(self.edit.params.temperature);
            app.set_has_crop(self.edit.params.crop.is_some());
            app.set_edit_dirty(!self.edit.params.is_identity());
        }
        self.sync_edit_size_info();
    }

    pub(super) fn flush_history(&mut self) {
        if self.edit.history.get(self.edit.cursor) != Some(&self.edit.params) {
            self.push_history();
        }
    }

    pub(super) fn render_edit_immediately(&mut self) {
        self.pending_edit_render = None;
        self.edit_render_now();
    }

    pub(super) fn cancel_mark(&mut self) {
        self.mark_draft = Draft::default();
        if let Some(app) = self.app() {
            app.set_mark_draft("".into());
            app.set_mark_can_finish(false);
        }
    }

    pub(super) fn select_mark_tool(&mut self, tool: i32) {
        self.cancel_mark();
        let Some(app) = self.app() else { return };
        let tool = if app.get_mark_tool() == tool { 0 } else { tool };
        app.set_mark_tool(tool);
        app.set_mark_width(match tool {
            2 | 6 | 8 => 18,
            7 => 24,
            _ => 5,
        });
        app.set_crop_mode(false);
    }

    fn commit_mark(
        &mut self,
        kind: AnnotationKind,
        points: Vec<MarkPoint>,
        width: f32,
        text: String,
        color: [u8; 3],
        style: gimage_core::StrokeStyle,
    ) {
        let mark = Annotation {
            kind,
            points: points
                .into_iter()
                .map(|point| point.to_source(&self.edit.params))
                .collect(),
            width,
            text,
            color,
            style: if matches!(kind, AnnotationKind::Line | AnnotationKind::Arrow) {
                style
            } else {
                Default::default()
            },
        };
        self.mark_draft = Draft::default();
        if let Some(app) = self.app() {
            app.set_mark_can_finish(false);
        }
        if !mark.is_valid() {
            self.cancel_mark();
            return;
        }
        if self.edit.params.annotations.len() >= 256 {
            self.cancel_mark();
            self.toast("单张图片最多可添加 256 个标注".into(), true);
            return;
        }
        self.flush_history();
        self.edit.params.annotations.push(Arc::new(mark));
        self.push_history();
        self.sync_params_ui();
        self.render_edit_immediately();
    }

    pub(super) fn mark_event(&mut self, event: i32, x: f32, y: f32, w: f32, h: f32, shift: bool) {
        if event == 3 {
            self.cancel_mark();
            return;
        }
        if self.page != 2 || self.edit.id < 0 || self.saving.is_some() || w.min(h) < 1.0 {
            return;
        }
        let app = self.ui.global::<App>();
        let Some(tool) = marks::tool(app.get_mark_tool()) else {
            return;
        };
        let px = app.get_mark_width() as f32;
        let width = (px / w.min(h)).clamp(0.0005, 0.2);
        let color = app.get_mark_ink();
        let color = [color.red(), color.green(), color.blue()];
        let style = marks::stroke_style(app.get_mark_style());
        let shape = app.get_mark_shape();
        let text = app.get_mark_text().to_string();
        let point = MarkPoint {
            x: x.clamp(0.0, 1.0),
            y: y.clamp(0.0, 1.0),
        };
        match tool {
            MarkTool::Eraser => {
                if event == 0 {
                    self.mark_draft = Draft::default();
                    self.mark_draft.pointer_down = true;
                }
                if !self.mark_draft.pointer_down {
                    return;
                }
                for (index, mark) in self.edit.params.annotations.iter().enumerate() {
                    if marks::hits(mark, &self.edit.params, point, (w, h), px) {
                        self.mark_draft.erased.insert(index);
                    }
                }
                if event == 2 {
                    let removed = std::mem::take(&mut self.mark_draft.erased);
                    self.cancel_mark();
                    if removed.is_empty() {
                        return;
                    }
                    self.flush_history();
                    let mut index = 0;
                    self.edit.params.annotations.retain(|_| {
                        let keep = !removed.contains(&index);
                        index += 1;
                        keep
                    });
                    self.push_history();
                    self.sync_params_ui();
                    self.render_edit_immediately();
                }
            }
            MarkTool::Draw(AnnotationKind::Text) if event == 0 => {
                if text.trim().is_empty() {
                    self.toast("请先输入标注文字，再点击图片放置".into(), false);
                    return;
                }
                if text.len() > 1024 {
                    self.toast("标注文字太长".into(), true);
                    return;
                }
                if !gimage_engine::annotation_text_available() {
                    self.toast("未找到可用的标注字体".into(), true);
                    return;
                }
                self.commit_mark(
                    AnnotationKind::Text,
                    vec![point],
                    width,
                    text,
                    color,
                    Default::default(),
                );
            }
            MarkTool::Draw(AnnotationKind::Text) => {}
            MarkTool::Draw(AnnotationKind::Polygon) if shape == 0 => {
                if event == 4 && self.mark_draft.points.len() >= 3 {
                    let points = std::mem::take(&mut self.mark_draft.points);
                    self.commit_mark(
                        AnnotationKind::Polygon,
                        points,
                        width,
                        String::new(),
                        color,
                        Default::default(),
                    );
                } else if matches!(event, 0 | 1) {
                    if event == 0 {
                        marks::append_point(&mut self.mark_draft.points, point, (w, h), 256);
                    }
                    let mut preview = self.mark_draft.points.clone();
                    if !preview.is_empty() && event == 1 {
                        preview.push(point);
                    }
                    app.set_mark_can_finish(self.mark_draft.points.len() >= 3);
                    app.set_mark_draft(
                        marks::preview(
                            AnnotationKind::Polygon,
                            &preview,
                            (w, h),
                            px,
                            Default::default(),
                            false,
                        )
                        .into(),
                    );
                }
            }
            MarkTool::Draw(kind) => {
                let freehand = matches!(kind, AnnotationKind::Pen | AnnotationKind::Highlight);
                if event == 0 {
                    self.mark_draft = Draft::default();
                    self.mark_draft.pointer_down = true;
                    self.mark_draft.points.push(point);
                    if !freehand {
                        self.mark_draft.points.push(point);
                    }
                }
                if !self.mark_draft.pointer_down {
                    return;
                }
                if freehand {
                    marks::append_point(&mut self.mark_draft.points, point, (w, h), 2048);
                } else {
                    self.mark_draft.points[1] = point;
                }
                let preset = kind == AnnotationKind::Polygon;
                if event == 2 || preset {
                    let points = if preset {
                        marks::shape(shape, self.mark_draft.points[0], point, (w, h), shift)
                    } else {
                        self.mark_draft.points.clone()
                    };
                    if event == 2 {
                        if points.is_empty() || !freehand && !preset && points[0] == points[1] {
                            self.cancel_mark();
                        } else {
                            app.set_mark_draft(
                                marks::preview(kind, &points, (w, h), px, style, preset).into(),
                            );
                            self.commit_mark(kind, points, width, String::new(), color, style);
                        }
                    } else {
                        app.set_mark_draft(marks::preview(kind, &points, (w, h), px, style, true).into());
                    }
                } else {
                    app.set_mark_draft(
                        marks::preview(kind, &self.mark_draft.points, (w, h), px, style, false).into(),
                    );
                }
            }
        }
    }

    pub(super) fn jump_to_editor_for_selected(&mut self) {
        if let Some(id) = self.browser.selected {
            self.open_editor(id);
        }
    }

    pub(super) fn crop_preset(&mut self, preset: i32) {
        let (mut width, mut height) = (self.edit.base_width, self.edit.base_height);
        if self.edit.params.rotation.swaps_axes() {
            std::mem::swap(&mut width, &mut height);
        }
        if width == 0 || height == 0 {
            return;
        }
        let target = match preset {
            0 => 1.0f32,
            1 => 16.0 / 9.0,
            2 => 4.0 / 3.0,
            _ => return,
        };
        let image_aspect = width as f32 / height as f32;
        let (cw, ch) = if image_aspect > target {
            (target / image_aspect, 1.0)
        } else {
            (1.0, image_aspect / target)
        };
        let crop = CropRect {
            x: (1.0 - cw) / 2.0,
            y: (1.0 - ch) / 2.0,
            width: cw,
            height: ch,
        };
        self.apply_params(|params| params.crop = Some(crop));
        if let Some(app) = self.app() {
            app.set_crop_mode(false);
        }
    }

    pub(super) fn confirm_editor_leave(&mut self, destination: EditorDestination) -> bool {
        if self.page != 2 || self.edit.params.is_identity() {
            return false;
        }
        if self.pending_confirm.is_none() {
            self.pending_confirm = Some(PendingConfirm::LeaveEditor(destination));
            let app = self.ui.global::<App>();
            app.set_confirm_title("如何保存本次编辑？".into());
            app.set_confirm_body("保存会覆盖原图，重新编码可能移除原有元数据。".into());
            app.set_confirm_label("覆盖原图".into());
            app.set_confirm_danger(true);
            app.set_confirm_discard(true);
            app.set_confirm_open(true);
        }
        true
    }

    pub(super) fn complete_editor_leave(&mut self, destination: EditorDestination) {
        match destination {
            EditorDestination::Page(page) => self.set_page(page),
            EditorDestination::Preview(id) => self.open_preview(id),
            EditorDestination::Editor(id) => self.open_editor(id),
            EditorDestination::Folder(path, new_root) => self.open_folder_at(path, new_root),
            EditorDestination::Image(path) => self.open_image_path(path),
            EditorDestination::Drop(paths) => self.drop_paths(paths),
            EditorDestination::Inbox(path) => self.open_inbox_folder(path, None, false),
            EditorDestination::Exit => self.request_exit(),
        }
    }

    pub(super) fn discard_edit_and_leave(&mut self) {
        let Some(PendingConfirm::LeaveEditor(destination)) = self.pending_confirm.take() else {
            return;
        };
        self.cancel_confirm();
        let cleared = self
            .core
            .with_image_catalog(self.edit.id, |catalog| catalog.clear_edit_session(self.edit.id));
        if let Some(Err(error)) = cleared {
            self.toast(format!("无法丢弃编辑：{error}"), true);
            return;
        }
        self.drafts.remove(&self.edit.id);
        self.edit.params = EditParams::default();
        self.edit.history = vec![EditParams::default()];
        self.edit.cursor = 0;
        self.sync_params_ui();
        self.update_history_ui();
        self.complete_editor_leave(destination);
        if self.page == 2 && self.edit.params.is_identity() {
            self.render_edit_immediately();
        }
    }

    pub(super) fn confirm_save_edit(&mut self) {
        if self.edit.params.is_identity()
            || self.saving.is_some()
            || self.page != 2
            || self.pending_confirm.is_some()
        {
            return;
        }
        self.pending_confirm = Some(PendingConfirm::SaveEdit);
        let Some(app) = self.app() else { return };
        app.set_confirm_title("保存到原文件？".into());
        app.set_confirm_body("保存会覆盖原文件并清空撤销历史。重新编码可能移除原有元数据。".into());
        app.set_confirm_label("保存并覆盖".into());
        app.set_confirm_danger(true);
        app.set_confirm_open(true);
    }

    pub(super) fn save_edit(&mut self) {
        let id = self.edit.id;
        let path = self.edit.path.clone();
        let params = self.edit.params.clone();
        let version = self.edit.version;
        let core = Arc::clone(&self.core);
        self.saving = Some(id);
        if let Some(app) = self.app() {
            app.set_edit_saving(true);
        }
        std::thread::spawn(move || {
            let result = (|| -> Result<(), gimage_core::EngineError> {
                let _editing = core.image_writes.write();
                let check_version = || {
                    let current =
                        file_version(&path).map_err(|error| gimage_core::EngineError::io(&path, error))?;
                    if Some(current) == version {
                        Ok(())
                    } else {
                        Err(gimage_core::EngineError::encode(
                            &path,
                            "文件已被其它程序修改，请导出副本",
                        ))
                    }
                };
                check_version()?;
                let format = gimage_engine::replacement_format(&path)?;
                let image = core.engine.render(&path, &params, None)?;
                gimage_engine::write_atomic_checked(
                    core.engine.as_ref(),
                    &image,
                    format,
                    95,
                    &path,
                    check_version,
                )?;
                if let Some(Err(error)) =
                    core.with_image_catalog(id, |catalog| catalog.clear_edit_session(id))
                {
                    tracing::warn!(%error, id, "failed to clear legacy edit session");
                }
                Ok(())
            })()
            .map_err(|error| error.user_message());
            core.emit(AppEvent::EditSaved { id, result });
        });
    }

    pub(super) fn edit_param(&mut self, field: &str, value: f32) {
        match field {
            "open-editor" => {
                if let Some(id) = self.browser.selected {
                    self.open_editor(id);
                }
            }
            "exposure" => self.apply_params(|params| params.exposure = value),
            "contrast" => self.apply_params(|params| params.contrast = value),
            "saturation" => self.apply_params(|params| params.saturation = value),
            "temperature" => self.apply_params(|params| params.temperature = value),
            "crop-mode" => {
                if let Some(app) = self.app() {
                    app.set_crop_mode(value > 0.5);
                }
            }
            _ => {}
        }
    }

    pub(super) fn apply_crop_rect(&mut self, x: f32, y: f32, w: f32, h: f32) {
        let a = MarkPoint { x, y }.to_source(&self.edit.params);
        let b = MarkPoint { x: x + w, y: y + h }.to_source(&self.edit.params);
        self.apply_params(|params| {
            params.crop = Some(CropRect {
                x: a.x.min(b.x),
                y: a.y.min(b.y),
                width: (a.x - b.x).abs(),
                height: (a.y - b.y).abs(),
            });
        });
        if let Some(app) = self.app() {
            app.set_crop_mode(false);
        }
    }

    pub(super) fn toggle_crop_mode(&mut self) {
        self.cancel_mark();
        if let Some(app) = self.app() {
            app.set_mark_tool(0);
        }
        let next = !self.app().map(|app| app.get_crop_mode()).unwrap_or(false);
        if next {
            let had_crop = self.edit.params.crop.is_some();
            self.apply_params(|params| params.crop = None);
            if had_crop {
                self.edit_render_now();
            }
        }
        if let Some(app) = self.app() {
            app.set_crop_mode(next);
        }
    }
}
