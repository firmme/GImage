use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use gimage_core::{
    EditParams, ExportFormat, ExportOptions, ImageFilter, ImageMeta, MetadataPolicy, OutputPolicy,
    RenameOptions, RenameRule, SortSpec,
};
use gimage_engine::{
    ExportRequest, ExportStatus, export_image,
};
use gimage_task_queue::{BatchEvent, BatchOptions, run_batch};

use crate::core::{
    AppCore, BatchOperation, FolderSession, TaskItem,
};
use crate::events::{AppEvent, FolderSummary, RenderKind, ScanReport, TaskSnapshot};
use crate::util::{
    export_destination, file_version, size_text,
};

pub const PAGE_SIZE: u32 = 300;
/// Remote (SMB/network) folders with a complete cached scan newer than this
/// are served directly from SQLite on open; live changes are still picked up
/// via SMB2 CHANGE_NOTIFY / background polling, and manual F5 always rescans.
const REMOTE_RESCAN_TTL: Duration = Duration::from_secs(300);

pub(super) fn open_catalog(core: &AppCore) -> parking_lot::MutexGuard<'_, gimage_catalog::Catalog> {
    // parking_lot guard is not tied to a std MutexGuard; wrapper keeps callers
    // explicit about lock scope.
    core.catalog.lock()
}

pub fn remap_indexed_path(core: &AppCore, old: &std::path::Path, new: &std::path::Path) -> Result<(), gimage_catalog::CatalogError> {
    let mut catalog = core.catalog.lock();
    if old.parent() == new.parent()
        && let Some(session) = core.current_session()
        && (old.starts_with(&session.path) || session.path.starts_with(old))
        && let Some(scan) = core.scan_cancel.lock().as_ref()
    {
        // A scan may have enumerated the old name while the rename was running.
        scan.cancel();
    }
    catalog.remap_path(old, new)
}

/// Start a new scan generation. Cancels any in-flight scan and clears the UI
/// state through the caller (the caller owns the UI thread).
pub fn show_folder_descendants(has_folders: bool, has_direct_media: bool) -> bool {
    has_folders && !has_direct_media
}

pub fn browser_display_depth(descendants: bool, searching: bool, depth: u8) -> Option<u8> {
    if searching { None } else if descendants { Some(depth) } else { Some(0) }
}

pub fn begin_scan(core: &Arc<AppCore>, path: PathBuf, sort: SortSpec, filter: ImageFilter, show_hidden_assets: bool, record_recent: bool, previously_loaded: u32) -> u64 {
    begin_scan_with_policy(core, path, sort, filter, show_hidden_assets, record_recent, previously_loaded, true)
}

pub fn begin_folder_scan(core: &Arc<AppCore>, path: PathBuf, sort: SortSpec, filter: ImageFilter, show_hidden_assets: bool, record_recent: bool, previously_loaded: u32) -> u64 {
    begin_scan_with_policy(core, path, sort, filter, show_hidden_assets, record_recent, previously_loaded, false)
}

fn begin_scan_with_policy(core: &Arc<AppCore>, path: PathBuf, sort: SortSpec, mut filter: ImageFilter, show_hidden_assets: bool, record_recent: bool, previously_loaded: u32, force_scan: bool) -> u64 {
    filter.max_directory_depth = Some(core.settings_snapshot().effective_scan_depth());
    let generation = core.next_generation();
    if let Some(token) = core.scan_cancel.lock().take() {
        token.cancel();
    }
    let cancel = gimage_core::CancellationToken::new();
    *core.scan_cancel.lock() = Some(cancel.clone());
    core.set_session(Some(FolderSession {
        id: 0,
        path: path.clone(),
        generation,
        sort: sort.clone(),
        filter: filter.clone(),
        total: 0,
        temporary_catalog: None,
    }));
    spawn_scan(core.clone(), path, generation, cancel, sort, filter, show_hidden_assets, record_recent, PAGE_SIZE.max(previously_loaded), force_scan);
    generation
}

#[allow(clippy::too_many_arguments)]
fn publish_folder_snapshot(
    core: &Arc<AppCore>,
    path: &std::path::Path,
    scan_root: &std::path::Path,
    folder_id: i64,
    generation: u64,
    sort: &SortSpec,
    base_filter: &ImageFilter,
    display_depth: u8,
    settings: &gimage_core::Settings,
    show_hidden_assets: bool,
    page_size: u32,
    files: &[gimage_catalog::ScannedFile],
    prepare_search: bool,
    refreshing: bool,
) -> Result<(), gimage_catalog::CatalogError> {
    let mut children = crate::util::child_directories(path, settings.include_hidden);
    let folder_sort = settings.folder_sorts.get(path).copied().unwrap_or_default();
    crate::util::sort_directories(&mut children, folder_sort);
    let has_direct_media = files.iter().any(|file| {
        crate::util::strip_root_relative(&file.path, scan_root)
            .is_some_and(|relative| relative.components().count() == 1)
            && (show_hidden_assets || !settings.hidden_assets.contains(&file.path))
    });
    let descendants = show_folder_descendants(!children.is_empty(), has_direct_media);
    let mut filter = base_filter.clone();
    filter.excluded_paths = if show_hidden_assets {
        Vec::new()
    } else {
        settings
            .hidden_assets
            .iter()
            .filter(|asset| asset.starts_with(path))
            .cloned()
            .collect()
    };
    let searching = gimage_core::search::SearchQuery::parse(&filter.query).is_active();
    filter.max_directory_depth = browser_display_depth(descendants, searching, display_depth);
    filter.directory_prefix = filter
        .directory_prefix
        .filter(|selected| (descendants || searching) && children.contains(selected));
    {
        let mut session = core.session.lock();
        let Some(session) = session.as_mut().filter(|session| session.generation == generation) else {
            return Ok(());
        };
        session.filter = filter.clone();
    }
    let mut children = crate::util::child_folder_infos(scan_root, children, files, settings, show_hidden_assets);
    if refreshing {
        // The child list is live, but a newly discovered directory may have no index yet.
        for child in &mut children {
            if child.media == 0 { child.media = -1; }
        }
    }
    if !core.is_current(generation) {
        return Ok(());
    }
    core.emit(AppEvent::DirectoryContents { generation, children, descendants, sort: folder_sort });
    if prepare_search
        && let Some(session) = core.current_session().filter(|session| session.generation == generation)
        && let Err(error) = crate::search_index::prepare(core, &session)
    {
        tracing::warn!(%error, "could not index search metadata");
    }
    if !core.is_current(generation) {
        return Ok(());
    }
    let catalog = open_catalog(core);
    let mut page = catalog.images_page(folder_id, sort, &filter, 0, PAGE_SIZE)?;
    let limit = u64::from(page_size).min(page.total) as u32;
    while (page.items.len() as u32) < limit {
        let offset = page.items.len() as u32;
        let additional = catalog.images_window(folder_id, sort, &filter, offset, (limit - offset).min(1000))?;
        if additional.is_empty() {
            break;
        }
        page.items.extend(additional);
    }
    if !core.set_total(generation, page.total) {
        return Ok(());
    }
    core.emit(AppEvent::PageReady {
        generation,
        offset: 0,
        total: page.total,
        items: page.items,
    });
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn spawn_scan(
    core: Arc<AppCore>,
    path: PathBuf,
    generation: u64,
    cancel: gimage_core::CancellationToken,
    sort: SortSpec,
    filter: ImageFilter,
    show_hidden_assets: bool,
    record_recent: bool,
    page_size: u32,
    force_scan: bool,
) {
    let receiver = Arc::clone(&core);
    let started = std::thread::Builder::new()
        .name("gimage-scan".into())
        .spawn(move || {
            let started = Instant::now();
            let settings = core.settings_snapshot();
            let display_depth = filter.max_directory_depth.unwrap_or(5);
            let scan_depth = usize::MAX;
            {
                let mut watch = core.folder_watch.lock();
                if !core.is_current(generation) {
                    return;
                }
                if let Some(watch) = watch
                    .as_mut()
                    .filter(|watch| watch.matches(&path, scan_depth))
                {
                    watch.rebind_generation(generation);
                } else {
                    *watch = match crate::folder_watch::FolderWatch::new(
                        &path,
                        scan_depth,
                        generation,
                    ) {
                        Ok(watch) => Some(watch),
                        Err(error) => {
                            tracing::warn!(%error, folder = %path.display(), "could not watch folder");
                            None
                        }
                    };
                }
            }
            let folder_id = {
                let catalog = open_catalog(&core);
                match catalog.upsert_folder(&path) {
                    Ok(id) => {
                        if record_recent && let Err(error) = catalog.touch_folder_open(id) {
                            tracing::warn!(%error, "could not record recently opened folder");
                        }
                        id
                    }
                    Err(error) => {
                        core.emit(AppEvent::ScanFinished {
                            generation,
                            report: Err(format!("无法索引文件夹：{error}")),
                        });
                        return;
                    }
                }
            };
            {
                let mut session = core.session.lock();
                if let Some(session) = session.as_mut()
                    && session.generation == generation
                {
                    session.id = folder_id;
                }
            }

            // Serve cached index immediately so previously scanned folders (especially
            // remote SMB shares) open instantaneously while any refresh runs asynchronously.
            let (last_scan_age, cached_files) = {
                let catalog = open_catalog(&core);
                let age = catalog.folder_last_scan_age(folder_id).ok().flatten();
                let cached = if age.is_some() {
                    catalog.indexed_folder_files(folder_id).ok()
                } else {
                    None
                };
                (age, cached)
            };
            if let Some(cached_files) = cached_files.as_ref() {
                let scan_root = std::fs::canonicalize(&path).unwrap_or_else(|_| path.clone());
                let use_cached = !force_scan
                    && crate::util::is_remote_directory(&path)
                    && last_scan_age.is_some_and(|age| age < REMOTE_RESCAN_TTL);
                let _ = publish_folder_snapshot(
                    &core,
                    &path,
                    &scan_root,
                    folder_id,
                    generation,
                    &sort,
                    &filter,
                    display_depth,
                    &settings,
                    show_hidden_assets,
                    page_size,
                    cached_files,
                    false,
                    !use_cached,
                );
                if !core.is_current(generation) {
                    return;
                }
                if use_cached {
                    let total = cached_files
                        .iter()
                        .filter(|file| show_hidden_assets || !settings.hidden_assets.contains(&file.path))
                        .count() as u64;
                    let max_image_depth = cached_files
                        .iter()
                        .filter_map(|file| crate::util::strip_root_relative(&file.path, &scan_root))
                        .map(|relative| relative.components().count().saturating_sub(1))
                        .max()
                        .unwrap_or(0);
                    core.emit(AppEvent::ScanFinished {
                        generation,
                        report: Ok(ScanReport {
                            added: 0,
                            updated: 0,
                            removed: 0,
                            canceled: false,
                            truncated: false,
                            errors: 0,
                            max_image_depth,
                            total,
                            elapsed_ms: started.elapsed().as_millis() as u64,
                        }),
                    });
                    publish_library(&core);
                    if core.is_current(generation) {
                        core.emit(AppEvent::DirectoryStats {
                            generation,
                            stats: crate::util::directory_stats(&path),
                        });
                    }
                    return;
                }
            }

            // Render the first few SMB levels before traversing a potentially huge share.
            // This provisional index is additive: it cannot remove deeper cached assets.
            if crate::util::is_remote_directory(&path) && !cancel.is_cancelled() {
                let options = gimage_catalog::ScanOptions {
                    recursive: true, include_hidden: settings.include_hidden,
                    max_depth: 3, max_files: 2048,
                };
                if let Ok(mut first) = gimage_catalog::scan_folder(&path, &options, &cancel, |_| {})
                    && !first.canceled && !cancel.is_cancelled() && core.is_current(generation) {
                    first.truncated = true;
                    let indexed = {
                        let mut catalog = open_catalog(&core);
                        if !core.is_current(generation) { return; }
                        catalog.sync_scan(folder_id, &first)
                            .and_then(|_| catalog.indexed_folder_files(folder_id))
                    };
                    if let Ok(files) = indexed {
                        let scan_root = first.scope.as_ref().map_or(path.as_path(), |(root, _)| root.as_path());
                        let _ = publish_folder_snapshot(
                            &core, &path, scan_root, folder_id, generation, &sort, &filter,
                            display_depth, &settings, show_hidden_assets, page_size, &files,
                            false, true,
                        );
                    }
                }
            }
            if cancel.is_cancelled() || !core.is_current(generation) { return; }
            let options = gimage_catalog::ScanOptions {
                recursive: true,
                include_hidden: settings.include_hidden,
                max_depth: scan_depth,
                ..Default::default()
            };
            let mut last_progress = Instant::now();
            let scanned = {
                let core = Arc::clone(&core);
                gimage_catalog::scan_folder(&path, &options, &cancel, move |progress| {
                    if last_progress.elapsed() >= Duration::from_millis(150) {
                        last_progress = Instant::now();
                        core.emit(AppEvent::ScanProgress {
                            generation,
                            scanned: progress.files_seen,
                            found: progress.images_found,
                            current: progress.current_dir.to_string_lossy().into_owned(),
                        });
                    }
                })
            };

            let output = match scanned {
                Ok(output) => output,
                Err(error) => {
                    core.emit(AppEvent::ScanFinished {
                        generation,
                        report: Err(format!("扫描失败：{error}")),
                    });
                    return;
                }
            };

            let (sync, indexed_files) = {
                let mut catalog = open_catalog(&core);
                // A replaced scan must not overwrite a newer folder session.
                if !core.is_current(generation) {
                    return;
                }
                if cancel.is_cancelled() {
                    core.emit(AppEvent::ScanFinished { generation, report: Ok(ScanReport {
                        added: 0, updated: 0, removed: 0, canceled: true, truncated: false, errors: 0,
                        max_image_depth: 0, total: 0, elapsed_ms: started.elapsed().as_millis() as u64,
                    }) });
                    return;
                }
                match catalog.sync_scan(folder_id, &output) {
                    Ok(summary) => {
                        if output.is_complete() {
                            let _ = catalog.touch_folder_scan(folder_id);
                        }
                        let indexed_files = if output.is_complete() {
                            None
                        } else {
                            catalog.indexed_folder_files(folder_id).ok()
                        };
                        (summary, indexed_files)
                    }
                    Err(error) => {
                        core.emit(AppEvent::ScanFinished {
                            generation,
                            report: Err(format!("写入索引失败：{error}")),
                        });
                        return;
                    }
                }
            };

            let files = indexed_files.as_deref().unwrap_or(&output.files);
            let scan_root = output.scope.as_ref().map_or(path.as_path(), |(root, _)| root.as_path());
            match publish_folder_snapshot(
                &core,
                &path,
                scan_root,
                folder_id,
                generation,
                &sort,
                &filter,
                display_depth,
                &settings,
                show_hidden_assets,
                page_size,
                files,
                true,
                !output.is_complete(),
            ) {
                Ok(()) => {
                    if !core.is_current(generation) {
                        return;
                    }
                    let total = files.iter().filter(|file| show_hidden_assets || !settings.hidden_assets.contains(&file.path)).count() as u64;
                    core.emit(AppEvent::ScanFinished {
                        generation,
                        report: Ok(ScanReport {
                            added: sync.added,
                            updated: sync.updated,
                            removed: sync.removed,
                            canceled: output.canceled,
                            truncated: output.truncated,
                            errors: output.errors,
                            max_image_depth: output.max_image_depth,
                            total,
                            elapsed_ms: started.elapsed().as_millis() as u64,
                        }),
                    });
                }
                Err(error) => {
                    core.emit(AppEvent::ScanFinished {
                        generation,
                        report: Err(format!("查询图片失败：{error}")),
                    });
                }
            }

            publish_library(&core);
            if core.is_current(generation) {
                core.emit(AppEvent::DirectoryStats {
                    generation,
                    stats: crate::util::directory_stats(&path),
                });
            }
        });
    if let Err(error) = started {
        receiver.emit(AppEvent::ScanFinished { generation, report: Err(format!("无法启动扫描：{error}")) });
    }
}

/// Query one page of the current session on a background thread.
pub fn load_page(core: &Arc<AppCore>, generation: u64, offset: u32) {
    let Some(session) = core.current_session() else {
        return;
    };
    if session.generation != generation || session.id == 0 {
        return;
    }
    let worker = Arc::clone(core);
    let started = std::thread::Builder::new()
        .name("gimage-page".into())
        .spawn(move || {
            let core = worker;
            if !core.is_current(generation) { return; }
            let page = (|| {
                if offset == 0 { crate::search_index::prepare(&core, &session)?; }
                let catalog = core.catalog_for(&session);
                catalog.images_page(session.id, &session.sort, &session.filter, offset, PAGE_SIZE)
            })();
            match page {
                Ok(page) => {
                    if !core.is_current(generation) {
                        return;
                    }
                    if !core.set_total(generation, page.total) {
                        return;
                    }
                    core.emit(AppEvent::PageReady {
                        generation,
                        offset,
                        total: page.total,
                        items: page.items,
                    });
                }
                Err(error) => core.emit(AppEvent::PageFailed {
                    generation,
                    error: error.to_string(),
                }),
            }
        });
    if let Err(error) = started {
        core.emit(AppEvent::PageFailed { generation, error: error.to_string() });
    }
}

/// Refresh the folder sidebar + database stats. Cheap enough to run on scans.
pub fn publish_library(core: &AppCore) {
    let hidden = core.settings_snapshot().hidden_recent_folders;
    let (folders, stats) = {
        let catalog = open_catalog(core);
        let records = catalog.recent_folders().unwrap_or_default();
        let mut folders = Vec::new();
        for record in records.iter().filter(|record| !hidden.contains(&record.path) && record.path.is_dir()).take(5) {
            let count = catalog
                .count_images(record.id, &ImageFilter::default())
                .map_or(0, |total| total.min(i64::MAX as u64) as i64);
            folders.push(FolderSummary {
                id: record.id,
                name: folder_display_name(&record.path),
                path: record.path.to_string_lossy().into_owned(),
                count,
            });
        }
        let stats = match catalog.db_stats() {
            Ok(stats) => format!(
                "{} 张图片 · {} 个文件夹\n索引 {} · 收藏 {}",
                stats.images,
                stats.folders,
                size_text(stats.db_bytes),
                stats.favorites
            ),
            Err(error) => format!("索引统计不可用：{error}"),
        };
        (folders, stats)
    };
    core.emit(AppEvent::LibraryUpdated { folders, stats });
}

pub fn request_probe(core: &Arc<AppCore>, id: i64, path: PathBuf) {
    let _ = core.probes.send((id, path));
}

pub fn request_render(
    core: &Arc<AppCore>,
    kind: RenderKind,
    id: i64,
    path: PathBuf,
    params: EditParams,
    max_edge: Option<u32>,
) -> u64 {
    queue_render(core, kind, id, path, params, max_edge, None)
}

pub fn queue_render(
    core: &Arc<AppCore>, kind: RenderKind, id: i64, path: PathBuf,
    params: EditParams, max_edge: Option<u32>, conversion: Option<ExportOptions>,
) -> u64 {
    let seq = core.next_seq();
    core.render_seq
        .store(seq, std::sync::atomic::Ordering::SeqCst);
    let _ = core.renders.send(Some(crate::core::RenderRequest {
        conversion,
        seq,
        kind,
        id,
        path,
        params,
        max_edge,
    }));
    seq
}

pub fn load_edit_params(core: &AppCore, id: i64) -> EditParams {
    core.with_image_catalog(id, |catalog| catalog.load_edit_session(id))
        .and_then(Result::ok)
        .map(|session| session.params)
        .unwrap_or_default()
}

pub fn set_favorite(core: &AppCore, id: i64, favorite: bool) -> Result<(), String> {
    core.with_image_catalog(id, |catalog| catalog.set_favorite(id, favorite))
        .ok_or("临时列表已关闭")?
        .map_err(|error| error.to_string())
}

// ---------------------------------------------------------------------------
// Batch tasks
// ---------------------------------------------------------------------------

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
    done: usize,
    total: usize,
    failed: usize,
) -> TaskSnapshot {
    TaskSnapshot {
        id,
        title: title.to_string(),
        detail: detail.to_string(),
        status: status.to_string(),
        progress: if total == 0 { 0.0 } else { (done as f32 / total as f32).min(1.0) },
        done,
        total,
        failed,
        state,
        cancelable: state == 0 || state == 1,
        retryable: state == 3 || state == 4 || state == 5,
    }
}

pub fn export_detail(options: &ExportOptions) -> String {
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

fn start_task_record(core: &AppCore, id: u64, title: &str, total: usize) -> bool {
    match core.start_task_record(id, title, total) {
        Ok(()) => true,
        Err(error) => {
            let message = format!("无法保存任务恢复记录：{error}");
            core.emit(AppEvent::Task(snapshot(id, title, &message, 4, "无法启动", 0, total, 0)));
            core.toast(message, true);
            false
        }
    }
}

pub fn start_export(core: &Arc<AppCore>, items: Vec<TaskItem>, options: ExportOptions, title: String) {
    if items.is_empty() {
        core.toast("没有可导出的图片", true);
        return;
    }
    let options = options.normalized();
    let total = items.len();
    let detail = export_detail(&options);
    let (task_id, cancel) = core.register_task(
        title.clone(),
        BatchOperation::Export(options.clone()),
        items.clone(),
    );
    core.emit(AppEvent::Task(snapshot(
        task_id, &title, &detail, 0, "排队中", 0, total, 0,
    )));

    let core = Arc::clone(core);
    let _ = std::thread::Builder::new()
        .name(format!("gimage-export-{task_id}"))
        .spawn(move || {
            if !start_task_record(&core, task_id, &title, total) {
                return;
            }
            let concurrency = if options.directory.is_some() {
                1
            } else {
                core.settings_snapshot().concurrency as usize
            };
            let title_for_task = title.clone();
            let detail_for_task = detail.clone();
            let progress_title = title.clone();
            let progress_detail = detail.clone();
            let core_for_work = Arc::clone(&core);
            let core_for_progress = Arc::clone(&core);
            let options_for_work = options.clone();
            let sources: std::collections::HashSet<PathBuf> = if options.output == OutputPolicy::Overwrite {
                items.iter().filter_map(|item| item.path.canonicalize().ok()).collect()
            } else {
                Default::default()
            };

            core.emit(AppEvent::Task(snapshot(
                task_id,
                &title,
                &detail,
                1,
                "进行中",
                0,
                total,
                0,
            )));

            let outcome = run_batch(
                items.clone(),
                BatchOptions { concurrency, retry_failed: false },
                cancel,
                move |item, _token| {
                    let _editing = core_for_work.image_writes.read();
                    let params = if let Some(edits) = &item.edits {
                        if edits.source_version.is_none()
                            || file_version(&item.path).ok() != edits.source_version
                        {
                            return Err("源图已变更，请重新发起导出".into());
                        }
                        edits.params.clone()
                    } else {
                        load_edit_params(&core_for_work, item.id)
                    };
                    let destination = export_destination(&item.path, &options_for_work);
                    if !sources.is_empty()
                        && destination.canonicalize().is_ok_and(|path| sources.contains(&path))
                    {
                        return Err("目标路径是此批次中的源文件".into());
                    }
                    let request = ExportRequest {
                        source: item.path.clone(),
                        destination,
                        params,
                        options: options_for_work.clone(),
                    };
                    match export_image(core_for_work.engine.as_ref(), &request) {
                        Ok(ExportStatus::Written(_)) | Ok(ExportStatus::Skipped) => Ok(()),
                        Err(error) => Err(error.user_message()),
                    }
                },
                move |event| {
                    if let BatchEvent::Progress { done, failed, total } = event {
                        core_for_progress.emit(AppEvent::Task(snapshot(
                            task_id,
                            &progress_title,
                            &progress_detail,
                            1,
                            "进行中",
                            done,
                            total,
                            failed,
                        )));
                    }
                },
            );

            core.finish_task_record(task_id);
            let (state, status) = task_state_from_outcome(&outcome);
            let failed_items: Vec<TaskItem> = outcome
                .failed
                .iter()
                .filter_map(|failure| items.get(failure.index).cloned())
                .collect();
            core.set_task_failed(task_id, failed_items);
            let detail_finish = format!(
                "{} · 成功 {} · 失败 {} · {:.1}s",
                detail_for_task,
                outcome.succeeded,
                outcome.failed.len(),
                outcome.elapsed.as_secs_f32()
            );
            core.emit(AppEvent::Task(snapshot(
                task_id,
                &title_for_task,
                &detail_finish,
                state,
                status,
                outcome.succeeded + outcome.failed.len(),
                outcome.total,
                outcome.failed.len(),
            )));
            match outcome.failed.first() {
                Some(error) => core.toast(
                    format!("{status}：{} 项失败（{}）", outcome.failed.len(), error.error),
                    true,
                ),
                None => core.toast(
                    format!("{status}：{} 张图片", outcome.succeeded),
                    false,
                ),
            }
            let _ = core.emit(AppEvent::CacheStats(cache_stats_text(&core)));
        });
}

pub fn plan_rename<'a>(items: impl IntoIterator<Item = &'a TaskItem>, options: &RenameOptions) -> Result<Vec<Option<String>>, String> {
    let rule = RenameRule::new(options)?;
    let mut reserved = std::collections::HashSet::new();
    items.into_iter().enumerate().map(|(index, item)| {
        let stem = item.path.file_stem().and_then(|value| value.to_str()).unwrap_or_default();
        let extension = item.path.extension().and_then(|value| value.to_str()).unwrap_or_default();
        let Some(name) = rule.target(stem, extension, index as u32) else { return Ok(None); };
        if item.path.file_name().is_some_and(|old| old == std::ffi::OsStr::new(&name)) {
            return Ok(None);
        }
        let candidate = item.path.with_file_name(&name);
        let candidate_stem = candidate.file_stem().and_then(|value| value.to_str()).unwrap_or_default();
        let extension = candidate.extension().and_then(|value| value.to_str()).unwrap_or_default();
        for number in 1..=10_000 {
            let filename = if number == 1 { name.clone() }
                else if extension.is_empty() { format!("{candidate_stem} ({number})") }
                else { format!("{candidate_stem} ({number}).{extension}") };
            let destination = item.path.with_file_name(&filename);
            let key = if cfg!(windows) { destination.to_string_lossy().to_lowercase() }
                else { destination.to_string_lossy().into_owned() };
            if reserved.contains(&key) { continue; }
            let exists = destination.try_exists().map_err(|error| format!("无法检查目标文件名：{error}"))?;
            if !exists || std::fs::canonicalize(&destination).ok().is_some_and(|existing| existing == item.path) {
                reserved.insert(key);
                return Ok(Some(filename));
            }
        }
        Err("无法为个别文件找到可用名称".into())
    }).collect()
}

pub fn start_rename(core: &Arc<AppCore>, items: Vec<TaskItem>, options: RenameOptions) {
    if items.is_empty() {
        core.toast("没有可重命名的文件", true);
        return;
    }
    let options = options.normalized();
    let total = items.len();
    let detail = format!(
        "前缀「{}」· 后缀「{}」· 序号 {} 位，从 {} 开始",
        if options.prefix.is_empty() { "—" } else { &options.prefix },
        if options.suffix.is_empty() { "—" } else { &options.suffix },
        options.padding,
        options.start_index
    );
    let title = format!("批量重命名 {total} 个文件");
    let (task_id, cancel) = core.register_task(
        title.clone(),
        BatchOperation::Rename(options.clone()),
        items.clone(),
    );
    core.emit(AppEvent::Task(snapshot(
        task_id, &title, &detail, 0, "排队中", 0, total, 0,
    )));

    let core_thread = Arc::clone(core);
    let _ = std::thread::Builder::new()
        .name(format!("gimage-rename-{task_id}"))
        .spawn(move || {
            if !start_task_record(&core_thread, task_id, &title, total) {
                return;
            }
            let concurrency = core_thread.settings_snapshot().concurrency as usize;
            let work_title = title.clone();
            let work_detail = detail.clone();
            let event_title = title.clone();
            let event_detail = detail.clone();
            core_thread.emit(AppEvent::Task(snapshot(
                task_id,
                &title,
                &detail,
                1,
                "进行中",
                0,
                total,
                0,
            )));

            let planned_for_work = items.clone();
            let core_for_progress = Arc::clone(&core_thread);
            let core_for_work = Arc::clone(&core_thread);
            let temp_catalog = core_thread.current_session().and_then(|session| session.temporary_catalog);
            let outcome = run_batch(
                items,
                BatchOptions { concurrency, retry_failed: true },
                cancel,
                move |item, _| {
                    let new_name = item.rename_target.as_ref().ok_or("缺少预览确认的文件名")?;
                    let destination = item.path.with_file_name(new_name);
                    let source = item.path.canonicalize().unwrap_or_else(|_| item.path.clone());
                    crate::transfer::move_exact(&item.path, &destination).map_err(|error| {
                        format!("{} → {new_name}：{error}", item.path.display())
                    })?;
                    let destination = destination.canonicalize().unwrap_or(destination);
                    let permanent = remap_indexed_path(&core_for_work, &source, &destination);
                    let temporary = if item.id >= crate::core::FIRST_TEMP_IMAGE_ID {
                        temp_catalog.as_ref().map(|catalog| catalog.lock().remap_path(&source, &destination)).transpose()
                    } else {
                        Ok(None)
                    };
                    if let Err(error) = permanent.and(temporary) {
                        core_for_work.toast(format!("文件已改名，但索引更新失败：{error}"), true);
                    }
                    Ok(())
                },
                move |event| {
                    if let BatchEvent::Progress { done, failed, total } = event {
                        core_for_progress.emit(AppEvent::Task(snapshot(
                            task_id,
                            &event_title,
                            &event_detail,
                            1,
                            "进行中",
                            done,
                            total,
                            failed,
                        )));
                    }
                },
            );

            core_thread.finish_task_record(task_id);
            let (state, status) = task_state_from_outcome(&outcome);
            let failed_items: Vec<TaskItem> = outcome
                .failed
                .iter()
                .filter_map(|failure| planned_for_work.get(failure.index).cloned())
                .collect();
            core_thread.set_task_failed(task_id, failed_items);
            let finish_detail = format!(
                "{} · 成功 {} · 失败 {}",
                work_detail,
                outcome.succeeded,
                outcome.failed.len()
            );
            core_thread.emit(AppEvent::Task(snapshot(
                task_id,
                &work_title,
                &finish_detail,
                state,
                status,
                outcome.succeeded + outcome.failed.len(),
                outcome.total,
                outcome.failed.len(),
            )));
            core_thread.toast(
                format!("{status}：{} 张图片", outcome.succeeded),
                !outcome.failed.is_empty(),
            );
            if outcome.succeeded > 0 {
                core_thread.emit(AppEvent::RefreshRequested);
            }
        });
}
pub fn retry_task(core: &Arc<AppCore>, task_id: u64) {
    let Some((items, operation, title)) = core.task_items(task_id) else {
        return;
    };
    let failed = core.task_failed(task_id);
    let targets: Vec<TaskItem> = if failed.is_empty() { items } else { failed };
    if targets.is_empty() {
        return;
    }
    let retry_title = format!("重试：{title}");
    match operation {
        BatchOperation::Export(options) => start_export(core, targets, options, retry_title),
        BatchOperation::Rename(options) => start_rename(core, targets, options),
    }
}

pub fn cache_stats_text(core: &AppCore) -> String {
    let stats = core.cache.stats();
    format!(
        "内存缓存 {:.1} MB（{} 项）\n磁盘缓存 {}（{} 个文件）\n命中：内存 {} · 磁盘 {} · 未命中 {}",
        stats.memory_bytes as f64 / (1024.0 * 1024.0),
        stats.memory_items,
        size_text(stats.disk_bytes),
        stats.disk_files,
        stats.memory_hits,
        stats.disk_hits,
        stats.misses
    )
}

pub fn export_options_from_ui(
    format: ExportFormat,
    quality: u8,
    max_w: u32,
    max_h: u32,
    policy: OutputPolicy,
) -> ExportOptions {
    let resize = if max_w > 0 && max_h > 0 {
        Some(gimage_core::ResizeSpec::new(max_w, max_h))
    } else {
        None
    };
    ExportOptions {
        format,
        quality,
        resize,
        metadata: MetadataPolicy::Strip,
        output: policy,
        ..ExportOptions::default()
    }
    .normalized()
}

pub fn export_format_from_label(label: &str) -> ExportFormat {
    ExportFormat::from_label(label).unwrap_or(ExportFormat::Jpeg)
}

pub fn policy_from_index(index: i32) -> OutputPolicy {
    match index {
        1 => OutputPolicy::SkipExisting,
        2 => OutputPolicy::Overwrite,
        _ => OutputPolicy::AutoRename,
    }
}

pub fn image_meta_for(core: &AppCore, id: i64) -> Option<ImageMeta> {
    core.with_image_catalog(id, |catalog| catalog.get_image(id)).and_then(Result::ok).flatten()
}

/// Format a scan summary for the status bar / toast.
pub fn scan_summary_text(report: &ScanReport) -> String {
    let mut text = format!(
        "{} · 新增 {} · 更新 {} · 移除 {} · {:.0} ms",
        report.total, report.added, report.updated, report.removed, report.elapsed_ms
    );
    if report.canceled {
        text.push_str(" · 已取消");
    }
    if report.truncated {
        text.push_str(" · 达到扫描数量上限，保留未扫描索引");
    }
    if report.errors > 0 {
        text.push_str(&format!(" · {} 项读取失败，保留未扫描索引", report.errors));
    }
    text
}

/// Text shown in the inspector for a missing file.
pub fn missing_text(meta: &ImageMeta) -> String {
    if meta.missing {
        "文件已不存在（索引保留）".to_string()
    } else {
        String::new()
    }
}

pub fn folder_display_name(path: &std::path::Path) -> String {
    #[cfg(windows)]
    if let Some(std::path::Component::Prefix(prefix)) = path.components().next() {
        use std::path::Prefix;
        if path.file_name().is_none() {
            if let Prefix::UNC(_, share) | Prefix::VerbatimUNC(_, share) = prefix.kind() {
                return share.to_string_lossy().into_owned();
            }
        }
    }
    path.file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| crate::util::display_path(path))
}
