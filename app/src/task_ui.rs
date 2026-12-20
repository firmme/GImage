use super::*;
use crate::core::TaskRuntime;

impl UiState {
    pub(super) fn start_scan_task(&mut self) {
        self.background_task(SCAN_TASK, "扫描文件", "正在读取目录…", 1, 0, 0, 0);
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn background_task(
        &mut self,
        id: u64,
        title: &str,
        detail: &str,
        state: i32,
        done: usize,
        total: usize,
        failed: usize,
    ) {
        let status = match state {
            1 => "进行中",
            2 => "已完成",
            3 => "部分完成",
            4 => "失败",
            _ => "已取消",
        };
        let progress = if total > 0 {
            done as f32 / total as f32
        } else if state == 2 {
            1.0
        } else {
            -1.0
        };
        self.update_task(
            TaskSnapshot {
                id,
                title: title.into(),
                detail: detail.into(),
                status: status.into(),
                state,
                progress,
                done,
                total,
                failed,
                cancelable: false,
                retryable: false,
            },
            id == UPDATE_DOWNLOAD_TASK,
        );
    }

    pub(super) fn update_task(&mut self, snapshot: TaskSnapshot, important: bool) {
        let index = self.tasks.iter().position(|task| task.id == snapshot.id);
        let was_active = index.is_some_and(|index| self.tasks[index].state <= 1);
        let active = snapshot.state <= 1;
        if !active
            && (snapshot.id == UPDATE_CHECK_TASK
                || (snapshot.id == SCAN_TASK && matches!(snapshot.state, 2 | 5)))
        {
            if let Some(index) = index {
                self.tasks.remove(index);
                self.rebuild_task_model();
            }
            return;
        }
        if snapshot.state == 2 && (was_active || index.is_none()) {
            self.task_check_until = Some(Instant::now() + Duration::from_millis(900));
            self.ui.global::<App>().set_task_completed(true);
        }
        if important {
            let app = self.ui.global::<App>();
            let begins = index.is_none() || (active && !was_active);
            if begins {
                self.important_task = Some(snapshot.id);
                app.set_task_notice_open(true);
            }
            if self.important_task == Some(snapshot.id) && app.get_task_notice_open() {
                app.set_task_notice_title(snapshot.title.as_str().into());
                app.set_task_notice_status(snapshot.status.as_str().into());
                app.set_task_notice_detail(snapshot.detail.as_str().into());
                app.set_task_notice_progress(snapshot.progress);
                app.set_task_notice_active(active);
                app.set_task_notice_error(matches!(snapshot.state, 3 | 4 | 6));
                self.task_notice_until = (!active).then(|| Instant::now() + Duration::from_secs(5));
            }
        }
        if let Some(index) = index {
            let row = self.task_row(&snapshot);
            self.tasks[index] = snapshot;
            self.task_model.set_row_data(self.tasks.len() - 1 - index, row);
            self.update_task_progress();
        } else {
            self.tasks.push(snapshot);
            self.rebuild_task_model();
        }
    }

    pub(super) fn tick_task_status(&mut self, now: Instant) {
        let progress = self.core.thumbnail_progress(self.generation);
        if progress != self.thumbnail_progress {
            self.thumbnail_progress = progress;
            if let Some(progress) = progress.filter(|progress| progress.done < progress.total) {
                let pending = progress.total - progress.done - progress.running;
                let detail = format!("等待 {pending} · 处理中 {}", progress.running);
                self.background_task(
                    THUMBNAIL_TASK,
                    "加载缩略图",
                    &detail,
                    1,
                    progress.done,
                    progress.total,
                    progress.failed,
                );
            } else if let Some(index) = self.tasks.iter().position(|task| task.id == THUMBNAIL_TASK) {
                self.tasks.remove(index);
                self.rebuild_task_model();
            }
        }
        if !self.ui.global::<App>().get_scanning()
            && self
                .tasks
                .iter()
                .any(|task| task.id == SCAN_TASK && task.state == 1)
        {
            self.background_task(SCAN_TASK, "扫描文件", "", 5, 0, 0, 0);
        }
        let app = self.ui.global::<App>();
        if self.task_check_until.is_some_and(|until| now >= until) {
            self.task_check_until = None;
            app.set_task_completed(false);
        }
        if self.task_notice_until.is_some_and(|until| now >= until) {
            self.task_notice_until = None;
            app.set_task_notice_open(false);
        }
    }

    fn task_row(&self, task: &TaskSnapshot) -> TaskRow {
        let (can_open, has_errors) = match self.core.tasks.lock().get(&task.id) {
            Some(TaskRuntime::Finished {
                directory, failures, ..
            }) => (directory.is_some(), !failures.is_empty()),
            _ => (false, false),
        };
        TaskRow {
            id: task.id as i32,
            title: task.title.as_str().into(),
            detail: task.detail.as_str().into(),
            status: task.status.as_str().into(),
            progress: task.progress,
            done: task.done as i32,
            total: task.total as i32,
            failed: task.failed as i32,
            state: task.state,
            cancelable: task.cancelable,
            retryable: task.retryable,
            can_open: !task.cancelable && can_open,
            has_errors: !task.cancelable && has_errors,
        }
    }

    pub(super) fn rebuild_task_model(&mut self) {
        let rows: Vec<TaskRow> = self.tasks.iter().rev().map(|task| self.task_row(task)).collect();
        self.task_model.set_vec(rows);
        self.update_task_progress();
    }

    fn update_task_progress(&self) {
        let mut active = 0;
        let mut known = 0;
        let mut sum = 0.0;
        for task in self.tasks.iter().filter(|task| task.state <= 1) {
            active += 1;
            if task.progress >= 0.0 {
                known += 1;
                sum += task.progress;
            }
        }
        if let Some(app) = self.app() {
            app.set_active_tasks(active);
            app.set_task_progress(if known > 0 { sum / known as f32 } else { -1.0 });
            app.set_task_spinning(active > known);
        }
    }

    pub(super) fn cancel_task(&mut self, id: i64) {
        if !crate::batch::cancel_queued(&self.core, id as u64) && self.core.task_cancel(id as u64) {
            self.toast("已请求取消，正在等待当前文件处理完成".into(), false);
        }
    }

    pub(super) fn retry_task(&mut self, id: i64) {
        if self.pending_confirm.is_some() {
            return;
        }
        let id = id as u64;
        let overwrite = match self.core.tasks.lock().get(&id) {
            Some(TaskRuntime::Finished {
                retry: Some(batch), ..
            }) => batch.overwrites(),
            _ => return,
        };
        if overwrite {
            self.pending_confirm = Some(PendingConfirm::RetryOverwrite(id));
            let app = self.ui.global::<App>();
            app.set_confirm_title("继续覆盖同名文件？".into());
            app.set_confirm_body("仅处理失败和未执行的项目。目标已变更的文件会保留。".into());
            app.set_confirm_label("确认覆盖".into());
            app.set_confirm_danger(true);
            app.set_confirm_open(true);
        } else {
            self.run_retry(id);
        }
    }

    pub(super) fn run_retry(&mut self, id: u64) {
        if actions::retry_task(&self.core, id)
            && let Some(row) = self.tasks.iter_mut().find(|row| row.id == id)
        {
            row.retryable = false;
            self.rebuild_task_model();
        }
    }

    pub(super) fn show_task_errors(&self, id: i32) {
        let app = self.ui.global::<App>();
        if app.get_error_task() == id {
            app.set_error_task(0);
            app.set_task_errors(ModelRc::default());
            return;
        }
        let rows: Vec<slint::SharedString> = match self.core.tasks.lock().get(&(id as u64)) {
            Some(TaskRuntime::Finished { failures, .. }) => {
                failures.iter().map(|line| line.as_str().into()).collect()
            }
            _ => return,
        };
        app.set_task_errors(ModelRc::new(VecModel::from(rows)));
        app.set_error_task(id);
    }

    pub(super) fn open_task_directory(&self, id: i32) {
        let directory = match self.core.tasks.lock().get(&(id as u64)) {
            Some(TaskRuntime::Finished { directory, .. }) => directory.clone(),
            _ => None,
        };
        if let Some(path) = directory {
            open_folder_in_shell(&path);
        }
    }

    pub(super) fn clear_finished_tasks(&mut self) {
        let core = &self.core;
        self.tasks.retain(|task| {
            if task.state <= 1 || (task.state == 6 && !core.clear_interrupted_task(task.id)) {
                return true;
            }
            core.tasks.lock().remove(&task.id);
            false
        });
        let app = self.ui.global::<App>();
        app.set_error_task(0);
        app.set_task_errors(ModelRc::default());
        self.rebuild_task_model();
    }
}
