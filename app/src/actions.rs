use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use gimage_core::{
    EditParams, ExportFormat, ExportOptions, ImageFilter, ImageMeta, MetadataPolicy, OutputPolicy,
    RenameOptions, RenameRule, SortSpec,
};
pub use crate::batch::{retry_task, start_export, start_rename};
use crate::core::{AppCore, FolderSession, TaskItem};
use crate::events::{AppEvent, FolderSummary, RenderKind, ScanReport};
use crate::util::size_text;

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
    remap_indexed_paths(core, &[(old.to_owned(), new.to_owned())])
}

pub fn remap_indexed_paths(core: &AppCore, moves: &[(PathBuf, PathBuf)]) -> Result<(), gimage_catalog::CatalogError> {
    if moves.is_empty() {
        return Ok(());
    }
    let mut catalog = core.catalog.lock();
    if let Some(session) = core.current_session()
        && moves.iter().any(|(old, new)| {
            old.parent() == new.parent()
                && (old.starts_with(&session.path) || session.path.starts_with(old))
        })
        && let Some(scan) = core.scan_cancel.lock().as_ref()
    {
        // A scan may have enumerated the old name while the rename was running.
        scan.cancel();
    }
    catalog.remap_paths(moves)
}

/// Start a new scan generation. Cancels any in-flight scan and clears the UI
/// state through the caller (the caller owns the UI thread).
pub fn show_folder_descendants(has_folders: bool, has_direct_media: bool) -> bool {
    has_folders && !has_direct_media
}

pub fn browser_display_depth(descendants: bool, searching: bool, depth: u8) -> Option<u8> {
    if searching { None } else if descendants { Some(depth) } else { Some(0) }
}

struct ScanLaunch {
    path: PathBuf,
    sort: SortSpec,
    filter: ImageFilter,
    show_hidden_assets: bool,
    record_recent: bool,
    previously_loaded: u32,
    force_scan: bool,
}

pub fn begin_scan(core: &Arc<AppCore>, path: PathBuf, sort: SortSpec, filter: ImageFilter, show_hidden_assets: bool, record_recent: bool, previously_loaded: u32) -> u64 {
    begin_scan_with_policy(
        core,
        ScanLaunch { path, sort, filter, show_hidden_assets, record_recent, previously_loaded, force_scan: true },
    )
}

pub fn begin_folder_scan(core: &Arc<AppCore>, path: PathBuf, sort: SortSpec, filter: ImageFilter, show_hidden_assets: bool, record_recent: bool, previously_loaded: u32) -> u64 {
    begin_scan_with_policy(
        core,
        ScanLaunch { path, sort, filter, show_hidden_assets, record_recent, previously_loaded, force_scan: false },
    )
}

fn begin_scan_with_policy(core: &Arc<AppCore>, mut launch: ScanLaunch) -> u64 {
    launch.filter.max_directory_depth = Some(core.settings_snapshot().effective_scan_depth());
    let generation = core.next_generation();
    if let Some(token) = core.scan_cancel.lock().take() {
        token.cancel();
    }
    let cancel = gimage_core::CancellationToken::new();
    *core.scan_cancel.lock() = Some(cancel.clone());
    core.set_session(Some(FolderSession {
        id: 0,
        path: launch.path.clone(),
        generation,
        sort: launch.sort.clone(),
        filter: launch.filter.clone(),
        total: 0,
        temporary_catalog: None,
    }));
    spawn_scan(
        core.clone(),
        launch.path,
        generation,
        cancel,
        launch.sort,
        launch.filter,
        launch.show_hidden_assets,
        launch.record_recent,
        PAGE_SIZE.max(launch.previously_loaded),
        launch.force_scan,
    );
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
    let catalog = core.read_catalog();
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
            let needs_new_watch = {
                let mut watch = core.folder_watch.lock();
                if !core.is_current(generation) {
                    return;
                }
                if let Some(watch) = watch
                    .as_mut()
                    .filter(|watch| watch.matches(&path, scan_depth))
                {
                    watch.rebind_generation(generation);
                    false
                } else {
                    true
                }
            };
            if needs_new_watch {
                let wake_core = Arc::clone(&core);
                let created = match crate::folder_watch::FolderWatch::new_with_wake(
                    &path,
                    scan_depth,
                    generation,
                    Some(Arc::new(move || wake_core.wake_ui())),
                ) {
                    Ok(watch) => Some(watch),
                    Err(error) => {
                        tracing::warn!(%error, folder = %path.display(), "could not watch folder");
                        None
                    }
                };
                let mut watch = core.folder_watch.lock();
                if core.is_current(generation) {
                    *watch = created;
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
                let catalog = core.read_catalog();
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
                let catalog = core.read_catalog_for(&session);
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
    let records = core.read_catalog().recent_folders().unwrap_or_default();
    // Probe directory existence outside the catalog lock so unreachable network
    // paths never stall database queries.
    let visible: Vec<_> = records
        .into_iter()
        .filter(|record| !hidden.contains(&record.path) && record.path.is_dir())
        .take(5)
        .collect();
    let (folders, stats) = {
        let catalog = core.read_catalog();
        let mut folders = Vec::with_capacity(visible.len());
        for record in visible {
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
    core.with_image_catalog_write(id, |catalog| catalog.set_favorite(id, favorite))
        .ok_or("临时列表已关闭")?
        .map_err(|error| error.to_string())
}

// ---------------------------------------------------------------------------
// Batch tasks
// ---------------------------------------------------------------------------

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
            let key = if cfg!(any(windows, target_os = "macos")) {
                destination.to_string_lossy().to_lowercase()
            } else {
                destination.to_string_lossy().into_owned()
            };
            if reserved.contains(&key) { continue; }
            let exists = destination.try_exists().map_err(|error| format!("无法检查目标文件名：{error}"))?;
            let same_non_symlink = exists
                && destination.symlink_metadata().is_ok_and(|meta| !meta.file_type().is_symlink())
                && std::fs::canonicalize(&destination).ok().is_some_and(|existing| existing == item.path);
            if !exists || same_non_symlink {
                reserved.insert(key);
                return Ok(Some(filename));
            }
        }
        Err("无法为个别文件找到可用名称".into())
    }).collect()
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
        if path.file_name().is_none()
            && let Prefix::UNC(_, share) | Prefix::VerbatimUNC(_, share) = prefix.kind()
        {
            return share.to_string_lossy().into_owned();
        }
    }
    path.file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| crate::util::display_path(path))
}
