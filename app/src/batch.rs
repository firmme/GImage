//! Shared lifecycle for conversion and rename jobs. Only unfinished work survives completion.
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use gimage_core::{CancellationToken, EngineError, ExportOptions, OutputPolicy, RenameOptions};
use gimage_engine::{ExportRequest, ExportStatus, export_image_checked};
use gimage_task_queue::{BatchEvent, BatchOptions, run_batch};
use parking_lot::Mutex;

use crate::actions::{load_edit_params, remap_indexed_path};
use crate::core::{AppCore, TaskItem, TaskRuntime};
use crate::events::{AppEvent, TaskSnapshot};
use crate::util::{FileVersion, display_path, export_destination, file_version};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct OutputVersion {
    version: FileVersion,
    identity: Option<crate::file_history::FileIdentity>,
}

#[derive(Default)]
struct OverwritePlan {
    sources: HashSet<PathBuf>,
    conflicts: HashSet<PathBuf>,
    versions: HashMap<PathBuf, Result<Option<OutputVersion>, String>>,
}

fn path_key(path: &Path) -> PathBuf {
    if cfg!(any(windows, target_os = "macos")) {
        PathBuf::from(path.to_string_lossy().to_lowercase())
    } else {
        path.to_owned()
    }
}

fn destination_version(path: &Path) -> Result<Option<OutputVersion>, String> {
    match path.symlink_metadata() {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error.to_string()),
        Ok(meta) if !meta.is_file() => Err("目标不是普通文件".into()),
        Ok(meta) => Ok(Some(OutputVersion {
            version: (meta.len(), meta.modified().map_err(|e| e.to_string())?),
            identity: crate::file_history::file_identity(path),
        })),
    }
}

impl OverwritePlan {
    fn prepare(items: &[TaskItem], options: &ExportOptions, cancel: &CancellationToken) -> Option<Self> {
        let mut plan = Self::default();
        let mut destinations = HashSet::new();
        for item in items {
            if cancel.is_cancelled() {
                return None;
            }
            plan.sources.insert(path_key(&item.path));
            if let Ok(resolved) = item.path.canonicalize() {
                plan.sources.insert(path_key(&resolved));
            }
            let destination = export_destination(&item.path, options);
            let key = path_key(&destination);
            if !destinations.insert(key.clone()) {
                plan.conflicts.insert(key);
            }
            plan.versions
                .insert(destination.clone(), destination_version(&destination));
        }
        Some(plan)
    }

    fn check(&self, destination: &Path) -> Result<Option<OutputVersion>, String> {
        let key = path_key(destination);
        if self.conflicts.contains(&key) {
            return Err("多个文件的输出路径相同，请使用自动重命名".into());
        }
        let expected = self
            .versions
            .get(destination)
            .ok_or("目标不在原始输出计划中")?
            .as_ref()
            .map_err(Clone::clone)?;
        if destination_version(destination)? != *expected {
            return Err("输出文件已变更，请重新确认转换".into());
        }
        if self.sources.contains(&key)
            || (expected.is_some() && {
                let resolved = destination.canonicalize().map_err(|e| e.to_string())?;
                self.sources.contains(&path_key(&resolved))
            })
        {
            return Err("目标路径是原批次中的源文件".into());
        }
        Ok(*expected)
    }
}

enum Operation {
    Export(ExportOptions, Option<OverwritePlan>),
    Rename(RenameOptions),
}

pub struct Batch {
    title: String,
    items: Vec<TaskItem>,
    operation: Operation,
}

impl Batch {
    pub fn overwrites(&self) -> bool {
        matches!(&self.operation, Operation::Export(options, _) if options.output == OutputPolicy::Overwrite)
    }

    fn directory(&self) -> Option<PathBuf> {
        let Operation::Export(options, _) = &self.operation else {
            return None;
        };
        if let Some(directory) = &options.directory {
            return Some(directory.clone());
        }
        let parent = self.items.first()?.path.parent()?;
        self.items
            .iter()
            .all(|item| item.path.parent() == Some(parent))
            .then(|| parent.to_owned())
    }

    fn detail(&self) -> String {
        match &self.operation {
            Operation::Export(options, _) => export_detail(options),
            Operation::Rename(options) if options.numbered => {
                format!("从 {} 开始 · {} 位序号", options.start_index, options.padding)
            }
            Operation::Rename(_) => "按预览名称重命名".into(),
        }
    }
}

pub fn start_export(core: &Arc<AppCore>, items: Vec<TaskItem>, options: ExportOptions, title: String) {
    launch(
        core,
        Batch {
            title,
            items,
            operation: Operation::Export(options.normalized(), None),
        },
    );
}

pub fn start_rename(core: &Arc<AppCore>, items: Vec<TaskItem>, options: RenameOptions) {
    launch(
        core,
        Batch {
            title: format!("批量重命名 {} 个文件", items.len()),
            items,
            operation: Operation::Rename(options.normalized()),
        },
    );
}

pub fn cancel_queued(core: &AppCore, id: u64) -> bool {
    let job = core.batch_queue.lock().as_mut().and_then(|pending| {
        let index = pending.iter().position(|job| job.id == id)?;
        pending.remove(index)
    });
    let Some(job) = job else { return false };
    let row = snapshot(
        id,
        &job.batch.title,
        &job.batch.detail(),
        5,
        "已取消",
        (0, job.batch.items.len(), 0),
    );
    finish(core, id, job.batch, row, vec![], None);
    true
}

pub fn retry_task(core: &Arc<AppCore>, id: u64) -> bool {
    let Some(mut batch) = (match core.tasks.lock().get_mut(&id) {
        Some(TaskRuntime::Finished { retry, .. }) => retry.take(),
        _ => None,
    }) else {
        return false;
    };
    batch.title = format!("重试：{}", batch.title.trim_start_matches("重试："));
    launch(core, *batch);
    true
}

fn export_one(
    core: &AppCore,
    item: &TaskItem,
    options: &ExportOptions,
    plan: Option<&OverwritePlan>,
) -> Result<ExportStatus, String> {
    let _editing = core.image_writes.read();
    let params = if let Some(edits) = &item.edits {
        if edits.source_version.is_none() || file_version(&item.path).ok() != edits.source_version {
            return Err("源图已变更，请重新发起导出".into());
        }
        edits.params.clone()
    } else if item.id >= 0 {
        load_edit_params(core, item.id)
    } else {
        Default::default()
    };
    if options.output == OutputPolicy::Overwrite && plan.is_none() {
        return Err("缺少覆盖检查结果".into());
    }
    let destination = export_destination(&item.path, options);
    let mut options = options.clone();
    // A path absent at preflight must still be published without replacement.
    if let Some(plan) = plan
        && plan.check(&destination)?.is_none()
    {
        options.output = OutputPolicy::SkipExisting;
    }
    let request = ExportRequest {
        source: item.path.clone(),
        destination,
        params,
        options,
    };
    let result = export_image_checked(core.engine.as_ref(), &request, |path| {
        if let Some(plan) = plan {
            plan.check(path)
                .map_err(|error| EngineError::encode(path, error))?;
        }
        Ok(())
    })
    .map_err(|error| error.user_message())?;
    if plan.is_some() && matches!(result, ExportStatus::Skipped) {
        return Err("输出文件已出现，请重新确认转换".into());
    }
    Ok(result)
}

fn rename_one(item: &TaskItem) -> Result<PathBuf, String> {
    let target = item.rename_target.as_ref().ok_or("缺少预览确认的文件名")?;
    if target.version.is_none()
        || file_version(&item.path).ok() != target.version
        || target.identity.is_some() && crate::file_history::file_identity(&item.path) != target.identity
        || item.path.canonicalize().ok().as_ref() != Some(&item.path)
    {
        return Err("预览后源文件已变更，请重新预览".into());
    }
    let destination = item.path.with_file_name(&target.name);
    crate::transfer::move_exact(&item.path, &destination).map_err(|e| e.to_string())?;
    Ok(destination.canonicalize().unwrap_or(destination))
}

fn task_state_from_outcome(outcome: &gimage_task_queue::BatchOutcome) -> (i32, &'static str) {
    if outcome.canceled {
        (5, "已取消")
    } else if outcome.failed.is_empty() {
        (2, "已完成")
    } else if outcome.succeeded == 0 {
        (4, "失败")
    } else {
        (3, "部分失败")
    }
}

fn snapshot(
    id: u64,
    title: &str,
    detail: &str,
    state: i32,
    status: &str,
    (done, total, failed): (usize, usize, usize),
) -> TaskSnapshot {
    TaskSnapshot {
        id,
        title: title.to_string(),
        detail: detail.to_string(),
        status: status.to_string(),
        progress: if total == 0 {
            0.0
        } else {
            (done as f32 / total as f32).min(1.0)
        },
        done,
        total,
        failed,
        state,
        cancelable: state == 0 || state == 1,
        retryable: false,
    }
}

fn export_detail(options: &ExportOptions) -> String {
    let mut parts = vec![options.format.label().to_string()];
    if options.format.supports_quality() {
        parts.push(format!("质量 {}", options.quality));
    }
    if let Some(resize) = options.resize {
        match options.resize_mode {
            gimage_core::ResizeMode::Original => {}
            gimage_core::ResizeMode::FitWidth => parts.push(format!("宽 {} px", resize.max_width)),
            _ => parts.push(format!("{} × {} px", resize.max_width, resize.max_height)),
        }
    }
    parts.push(options.output.label().to_string());
    parts.join(" · ")
}

pub struct Job {
    id: u64,
    batch: Batch,
    cancel: CancellationToken,
    temporary: Option<Arc<Mutex<gimage_catalog::Catalog>>>,
}

// A single coordinator consumes jobs in submission order. None means no
// coordinator owns the queue. The empty check and handoff share one lock.
fn drain_queue(core: &AppCore) {
    loop {
        let job = {
            let mut queue = core.batch_queue.lock();
            let Some(job) = queue.as_mut().and_then(|pending| pending.pop_front()) else {
                *queue = None;
                return;
            };
            job
        };
        let Job {
            id,
            batch,
            cancel,
            temporary,
        } = job;
        let total = batch.items.len();
        let title = batch.title.clone();
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            execute(core, id, batch, cancel, temporary);
        }));
        if result.is_err() {
            core.tasks.lock().remove(&id);
            core.emit(AppEvent::Task(snapshot(
                id,
                &title,
                "请检查已处理的文件",
                4,
                "意外中断",
                (0, total, 0),
            )));
        }
    }
}

fn launch(core: &Arc<AppCore>, batch: Batch) {
    let total = batch.items.len();
    if total == 0 {
        core.toast("没有可处理的文件", true);
        return;
    }
    if batch.overwrites() && core.batch_queue.lock().is_some() {
        core.toast("已有批量任务在运行，请等待完成后再执行覆盖导出", true);
        return;
    }
    let (id, cancel) = core.register_task();
    let title = batch.title.clone();
    let temporary = core
        .current_session()
        .and_then(|session| session.temporary_catalog);
    core.emit(AppEvent::Task(snapshot(
        id,
        &title,
        &batch.detail(),
        0,
        "排队中",
        (0, total, 0),
    )));
    let job = Job {
        id,
        batch,
        cancel,
        temporary,
    };
    let mut queue = core.batch_queue.lock();
    if let Some(pending) = queue.as_mut() {
        pending.push_back(job);
        return;
    }
    let worker = Arc::clone(core);
    match std::thread::Builder::new()
        .name("gimage-batches".into())
        .spawn(move || drain_queue(&worker))
    {
        Ok(_) => *queue = Some(std::collections::VecDeque::from([job])),
        Err(error) => {
            drop(queue);
            let message = format!("无法启动任务：{error}");
            finish(
                core,
                id,
                job.batch,
                snapshot(id, &title, &message, 4, "无法启动", (0, total, 0)),
                vec![],
                None,
            );
            core.toast(message, true);
        }
    }
}

fn execute(
    core: &AppCore,
    id: u64,
    mut batch: Batch,
    cancel: CancellationToken,
    temporary: Option<Arc<Mutex<gimage_catalog::Catalog>>>,
) {
    let total = batch.items.len();
    let title = batch.title.clone();
    let detail = batch.detail();
    if cancel.is_cancelled() {
        finish(
            core,
            id,
            batch,
            snapshot(id, &title, &detail, 5, "已取消", (0, total, 0)),
            vec![],
            None,
        );
        return;
    }
    if let Err(error) = core.start_task_record(id, &title, total) {
        let message = format!("无法保存任务恢复记录：{error}");
        finish(
            core,
            id,
            batch,
            snapshot(id, &title, &message, 4, "无法启动", (0, total, 0)),
            vec![],
            None,
        );
        core.toast(message, true);
        return;
    }
    core.emit(AppEvent::Task(snapshot(
        id,
        &title,
        &detail,
        1,
        "进行中",
        (0, total, 0),
    )));
    if let Operation::Export(options, plan) = &mut batch.operation
        && options.output == OutputPolicy::Overwrite
        && plan.is_none()
    {
        *plan = OverwritePlan::prepare(&batch.items, options, &cancel);
    }
    let directory = batch.directory();
    let concurrency = match &batch.operation {
        // Resolve equal names in browser order when combining several directories.
        Operation::Export(options, _) if options.directory.is_some() => 1,
        Operation::Rename(_) => 1,
        _ => core.settings.read().concurrency as usize,
    };
    let skipped = AtomicUsize::new(0);
    let moved = Mutex::new(Vec::new());
    let progress = Mutex::new((Instant::now(), 0usize));
    let outcome = run_batch(
        batch.items.iter().collect::<Vec<_>>(),
        BatchOptions {
            concurrency,
            retry_failed: false,
        },
        cancel,
        |item, _| {
            match &batch.operation {
                Operation::Export(options, plan) => {
                    if let ExportStatus::Skipped = export_one(core, item, options, plan.as_ref())? {
                        skipped.fetch_add(1, Ordering::Relaxed);
                    }
                }
                Operation::Rename(_) => {
                    let _editing = core.image_writes.write();
                    let destination = rename_one(item)?;
                    moved.lock().push((item.path.clone(), destination.clone()));
                    let permanent = remap_indexed_path(core, &item.path, &destination);
                    let local = temporary
                        .as_ref()
                        .map(|catalog| catalog.lock().remap_path(&item.path, &destination))
                        .transpose();
                    if let Err(error) = permanent.and(local) {
                        core.toast(format!("文件已改名，但索引更新失败：{error}"), true);
                    }
                }
            }
            Ok(())
        },
        |event| {
            if let BatchEvent::Progress { done, failed, total } = event {
                let mut last = progress.lock();
                if done > last.1 && last.0.elapsed() >= Duration::from_millis(100) {
                    *last = (Instant::now(), done);
                    core.emit(AppEvent::Task(snapshot(
                        id,
                        &title,
                        &detail,
                        1,
                        "进行中",
                        (done, total, failed),
                    )));
                }
            }
        },
    );
    let moves = moved.into_inner();
    if !moves.is_empty() {
        let result = crate::transfer::FileOperationResult {
            count: moves.len(),
            moves,
            ..Default::default()
        };
        let history = crate::file_history::Entry::transfer("批量重命名", &result);
        core.emit(AppEvent::BatchRenamed {
            moves: result.moves,
            history,
        });
    }
    core.finish_task_record(id);
    let skipped = skipped.into_inner();
    let written = outcome.succeeded - skipped;
    let failed = outcome.failed.len();
    let done = outcome.succeeded + failed;
    let (state, status) = task_state_from_outcome(&outcome);
    let failures = outcome
        .failed
        .iter()
        .map(|failure| {
            format!(
                "{} · {}",
                display_path(&batch.items[failure.index].path),
                failure.error
            )
        })
        .collect();
    retain_unfinished(&mut batch.items, &outcome);
    if let Operation::Export(options, Some(plan)) = &mut batch.operation {
        let pending: HashSet<_> = batch
            .items
            .iter()
            .map(|item| export_destination(&item.path, options))
            .collect();
        plan.versions.retain(|path, _| pending.contains(path));
        plan.versions.shrink_to_fit();
    }
    let mut summary = if matches!(&batch.operation, Operation::Export(..)) {
        format!("成功 {written} · 跳过 {skipped} · 失败 {failed}")
    } else {
        format!("成功 {written} · 失败 {failed}")
    };
    if done < total {
        summary.push_str(&format!(" · 未执行 {}", total - done));
    }
    let detail = format!("{summary} · {:.1}s", outcome.elapsed.as_secs_f32());
    finish(
        core,
        id,
        batch,
        snapshot(id, &title, &detail, state, status, (done, total, failed)),
        failures,
        directory,
    );
    core.toast(format!("{status} · {summary}"), failed > 0);
}

fn retain_unfinished(items: &mut Vec<TaskItem>, outcome: &gimage_task_queue::BatchOutcome) {
    // run_batch claims consecutive indices and joins every claimed item before returning.
    let done = outcome.succeeded + outcome.failed.len();
    let failed: HashSet<_> = outcome.failed.iter().map(|failure| failure.index).collect();
    let mut index = 0;
    items.retain(|_| {
        let keep = index >= done || failed.contains(&index);
        index += 1;
        keep
    });
    items.shrink_to_fit();
}

fn finish(
    core: &AppCore,
    id: u64,
    batch: Batch,
    mut row: TaskSnapshot,
    failures: Vec<String>,
    directory: Option<PathBuf>,
) {
    row.retryable = !batch.items.is_empty();
    let retry = row.retryable.then(|| Box::new(batch));
    core.tasks.lock().insert(
        id,
        TaskRuntime::Finished {
            retry,
            failures,
            directory,
        },
    );
    core.emit(AppEvent::Task(row));
}

#[cfg(test)]
mod tests {
    use super::*;
    use gimage_task_queue::{BatchOutcome, FailedItem};

    fn item(path: PathBuf) -> TaskItem {
        TaskItem {
            id: -1,
            path,
            edits: None,
            rename_target: None,
        }
    }

    #[test]
    fn retry_keeps_protection_for_successful_sources() {
        let root = tempfile::tempdir().unwrap();
        let mut items = vec![
            item(root.path().join("a.png")),
            item(root.path().join("a-export.jpg")),
        ];
        for source in &items {
            std::fs::write(&source.path, b"original").unwrap();
        }
        let options = ExportOptions {
            output: OutputPolicy::Overwrite,
            ..Default::default()
        };
        let plan = OverwritePlan::prepare(&items, &options, &CancellationToken::new()).unwrap();
        retain_unfinished(
            &mut items,
            &BatchOutcome {
                total: 2,
                succeeded: 1,
                failed: vec![FailedItem {
                    index: 0,
                    error: String::new(),
                }],
                ..Default::default()
            },
        );
        assert_eq!(items.len(), 1);
        let output = export_destination(&items[0].path, &options);
        assert!(plan.check(&output).is_err());
        assert_eq!(std::fs::read(output).unwrap(), b"original");
    }

    #[test]
    fn rejects_duplicate_outputs_and_late_destination_changes() {
        let root = tempfile::tempdir().unwrap();
        let items = ["a.png", "a.webp", "b.png", "c.png"].map(|name| item(root.path().join(name)));
        let options = ExportOptions {
            output: OutputPolicy::Overwrite,
            ..Default::default()
        };
        let existing = root.path().join("c-export.jpg");
        std::fs::write(&existing, b"old").unwrap();
        let plan = OverwritePlan::prepare(&items, &options, &CancellationToken::new()).unwrap();
        assert!(plan.check(&root.path().join("a-export.jpg")).is_err());
        let new = root.path().join("b-export.jpg");
        assert_eq!(plan.check(&new).unwrap(), None);
        std::fs::write(&new, b"new").unwrap();
        assert!(plan.check(&new).is_err());
        assert!(plan.check(&existing).unwrap().is_some());
        std::fs::write(&existing, b"changed").unwrap();
        assert!(plan.check(&existing).is_err());
    }

    #[test]
    fn canceled_batch_keeps_only_failed_and_unclaimed_items() {
        let mut items = ["ok", "failed", "skipped", "pending"]
            .map(|s| item(s.into()))
            .to_vec();
        retain_unfinished(
            &mut items,
            &BatchOutcome {
                total: 4,
                succeeded: 2,
                canceled: true,
                failed: vec![FailedItem {
                    index: 1,
                    error: "failed".into(),
                }],
                ..Default::default()
            },
        );
        assert_eq!(
            items.iter().map(|i| i.path.as_path()).collect::<Vec<_>>(),
            [Path::new("failed"), Path::new("pending")]
        );
    }

    #[test]
    fn changed_source_is_not_renamed() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("before.png");
        std::fs::write(&path, b"old").unwrap();
        let mut input = item(path.canonicalize().unwrap());
        input.rename_target = Some(crate::core::RenameTarget {
            identity: crate::file_history::file_identity(&path),
            name: "after.png".into(),
            version: Some(file_version(&path).unwrap()),
        });
        std::fs::write(&path, b"replacement").unwrap();
        assert!(rename_one(&input).is_err());
        assert!(path.exists());
        assert!(!root.path().join("after.png").exists());
    }
}
