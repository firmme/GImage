use super::*;

impl UiState {
    pub(super) fn check_updates(&mut self, automatic: bool) {
        let app = self.ui.global::<App>();
        if !app.get_updater_available() || app.get_update_busy() || self.pending_confirm.is_some() {
            return;
        }
        app.set_update_busy(true);
        app.set_update_status("正在检查…".into());
        self.background_task(UPDATE_CHECK_TASK, "检查版本更新", "", 1, 0, 0, 0);
        let core = Arc::clone(&self.core);
        let started = std::thread::Builder::new()
            .name("gimage-update-check".into())
            .spawn(move || {
                core.emit(AppEvent::UpdateChecked {
                    result: updater::check(),
                    automatic,
                });
            });
        if let Err(error) = started {
            self.update_checked(Err(error.to_string()), automatic);
        }
    }

    pub(super) fn update_checked(
        &mut self,
        result: Result<Option<updater::Update>, String>,
        automatic: bool,
    ) {
        let app = self.ui.global::<App>();
        app.set_update_busy(false);
        app.set_update_status("".into());
        let (state, detail) = match &result {
            Ok(Some(update)) => (2, format!("发现 GImage {}", update.version)),
            Ok(None) => (2, "已是最新版本".into()),
            Err(error) => (4, error.clone()),
        };
        self.background_task(UPDATE_CHECK_TASK, "检查版本更新", &detail, state, 0, 0, 0);
        let app = self.ui.global::<App>();
        match result {
            Ok(Some(update))
                if self.pending_confirm.is_none()
                    && !app.get_export_open()
                    && !app.get_inbox_move_open()
                    && !app.get_transfer_open() =>
            {
                app.set_confirm_title(format!("发现 GImage {}", update.version).into());
                app.set_confirm_body(
                    format!(
                        "当前版本 {}。确认后将下载并校验新版，完成后重启 GImage。",
                        env!("CARGO_PKG_VERSION")
                    )
                    .into(),
                );
                app.set_confirm_label("下载并更新".into());
                app.set_confirm_danger(false);
                app.set_confirm_discard(false);
                self.pending_confirm = Some(PendingConfirm::Update(update));
                app.set_confirm_open(true);
            }
            Ok(Some(update)) => self.update_toast(
                format!("发现新版 {}，请关闭当前对话框后重新检查。", update.version),
                false,
            ),
            Ok(None) if !automatic => self.update_toast("已是最新版本".into(), false),
            Err(error) if !automatic => self.update_toast(error, true),
            Err(error) => tracing::warn!(%error, "startup update check failed"),
            Ok(None) => {}
        }
    }

    pub(super) fn update_toast(&mut self, message: String, error: bool) {
        self.toast(message, error);
        let visible = self
            .settings_window
            .as_ref()
            .is_some_and(|window| window.window().is_visible());
        self.ui.global::<App>().set_toast_in_settings(visible);
    }

    fn ready_to_update(&self) -> bool {
        !self.writes_pending()
            && !self.exit_after_work
            && self.saving.is_none()
            && self.pending_confirm.is_none()
            && self.edit.params.is_identity()
            && self.drafts.values().all(|draft| draft.params.is_identity())
            && !self.ui.global::<App>().get_export_open()
    }

    pub(super) fn download_update(&mut self, update: updater::Update) {
        if !self.ready_to_update() {
            self.toast("请先保存编辑并完成当前任务，再进行更新。".into(), false);
            return;
        }
        let app = self.ui.global::<App>();
        app.set_update_busy(true);
        app.set_update_status("正在下载并校验…".into());
        self.background_task(UPDATE_DOWNLOAD_TASK, "更新 GImage", "正在下载并校验…", 1, 0, 0, 0);
        let core = Arc::clone(&self.core);
        let started = std::thread::Builder::new()
            .name("gimage-update-download".into())
            .spawn(move || {
                core.emit(AppEvent::UpdateDownloaded(updater::download(update)));
            });
        if let Err(error) = started {
            self.update_downloaded(Err(error.to_string()));
        }
    }

    pub(super) fn update_downloaded(&mut self, result: Result<updater::StagedUpdate, String>) {
        let app = self.ui.global::<App>();
        app.set_update_busy(false);
        app.set_update_status("".into());
        let outcome = result.and_then(|staged| {
            if !self.ready_to_update() {
                return Err("有编辑或任务正在进行。请完成后重新更新。".into());
            }
            staged.launch()
        });
        match outcome {
            Ok(()) => {
                self.background_task(
                    UPDATE_DOWNLOAD_TASK,
                    "更新 GImage",
                    "校验完成，正在重启",
                    2,
                    0,
                    0,
                    0,
                );
                self.close_windows();
            }
            Err(error) => self.background_task(UPDATE_DOWNLOAD_TASK, "更新 GImage", &error, 4, 0, 0, 0),
        }
    }
}
