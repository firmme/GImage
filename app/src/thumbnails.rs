use std::sync::{Arc, Weak};

use crossbeam_channel::{Receiver, Sender, bounded};
use gimage_cache::ThumbKey;
use gimage_core::{EditParams, RgbaImage};
use slint::{Rgba8Pixel, SharedPixelBuffer};

use crate::core::{AppCore, RenderRequest, ThumbRequest};
use crate::events::{AppEvent, RenderKind};
use crate::preview_buffer::PREVIEW_EDGE;
use crate::util::{FileVersion, file_version, pixel_buffer};

pub const DISPLAY_EDGES: [u32; 6] = [320, 512, 640, 768, 1024, 1536];

pub fn fallback_edges(px: u32, base: u32) -> impl Iterator<Item = u32> {
    std::iter::once(base).chain(DISPLAY_EDGES.into_iter().rev()
        .filter(move |&edge| edge < px && edge > base))
}

/// Thumbnail workers are intentionally few: decoding is CPU/memory heavy and
/// each wakeup pulls from the latest deduplicated viewport.
pub fn spawn_thumbnail_workers(core: Arc<AppCore>, rx: Receiver<()>, count: usize) {
    let (disk_tx, disk_rx) = bounded::<CacheWrite>(12);
    let cache = Arc::clone(&core.cache);
    let _ = std::thread::Builder::new()
        .name("gimage-thumb-cache".into())
        .spawn(move || {
            while let Ok(job) = disk_rx.recv() {
                cache.persist(&job.key, &job.image, job.epoch);
            }
        });
    // Separate, bounded metadata work: a slow SMB probe must not queue
    // behind or stall thumbnail decoding, disk-cache writes, or detail probes.
    let (dimensions_tx, dimensions_rx) = bounded::<ThumbRequest>(8);
    let dimensions_core = Arc::downgrade(&core);
    let _ = std::thread::Builder::new()
        .name("gimage-thumb-dimensions".into())
        .spawn(move || {
            while let Ok(request) = dimensions_rx.recv() {
                let Some(core) = dimensions_core.upgrade() else { break };
                backfill_thumbnail_dimensions(&core, &request);
            }
        });
    for index in 0..count.max(1) {
        let core = Arc::downgrade(&core);
        let rx = rx.clone();
        let disk_tx = disk_tx.clone();
        let dimensions_tx = dimensions_tx.clone();
        let _ = std::thread::Builder::new()
            .name(format!("gimage-thumb-{index}"))
            .spawn(move || thumb_worker(core, rx, disk_tx, dimensions_tx));
    }
}

struct CacheWrite {
    key: ThumbKey,
    image: Arc<RgbaImage>,
    epoch: u64,
}

fn thumb_worker(
    core: Weak<AppCore>, rx: Receiver<()>, disk: Sender<CacheWrite>, dimensions: Sender<ThumbRequest>,
) {
    while rx.recv().is_ok() {
        let Some(core) = core.upgrade() else { break };
        let Some(request) = core.take_thumbnail() else { continue };
        if !core.is_current(request.generation)
            || request.cache_epoch != core.cache.epoch()
        {
            core.finish_thumbnail(&request, false);
            continue;
        }
        let key = ThumbKey::for_path(
            &request.path,
            request.size_bytes,
            request.mtime_ns,
            request.px,
        );
        let cached = core.cache.get_for_path(&key, &request.path);
        let base = core.settings.read().thumbnail_px;
        if cached.is_none() && request.px > base {
            let mut fallback = key.clone();
            for edge in fallback_edges(request.px, base) {
                fallback.max_edge = edge;
                if core.cache.get_memory(&fallback).is_some() { break; }
                if core.cache.get_for_path(&fallback, &request.path).is_some() {
                    core.emit(AppEvent::ThumbnailCacheHit);
                    break;
                }
            }
        }
        let (image, generated) = match cached {
            Some(image) => (image, false),
            None => {
                let _reading = core.image_writes.read();
                match if gimage_core::ImageFormat::from_media_path(&request.path).is_some_and(|format| format.is_video()) {
                    crate::video::thumbnail(&request.path, request.px)
                        .ok_or_else(|| gimage_core::EngineError::decode(&request.path, "没有可用的视频缩略图"))
                } else {
                    core.engine.thumbnail(&request.path, request.px)
                } {
                    Ok(image) => {
                        let image = Arc::new(image);
                        core.cache
                            .put_memory(&key, Arc::clone(&image), request.cache_epoch);
                        (image, true)
                    }
                    Err(error) => {
                        core.emit(AppEvent::Thumbnail { request, result: Err(error.user_message()) });
                        continue;
                    }
                }
            }
        };
        let epoch = request.cache_epoch;
        // Try, never wait: scrolling may enqueue more thumbnail requests than
        // the header worker can serve. The display uses the thumbnail ratio.
        let _ = dimensions.try_send(request.clone());
        core.emit(AppEvent::Thumbnail { request, result: Ok(Arc::clone(&image)) });
        if generated {
            let _ = disk.try_send(CacheWrite {
                key,
                image,
                epoch,
            });
        }
    }
}

// Persist header metadata only for media the viewport already requested.
// A network share can stop responding, so do not hold the global image
// I/O guard or either catalog lock while reading source metadata.
pub(super) fn backfill_thumbnail_dimensions(core: &AppCore, request: &ThumbRequest) {
    if !core.is_current(request.generation) || request.cache_epoch != core.cache.epoch() {
        return;
    }
    let Some(session) = core.current_session().filter(|session| session.generation == request.generation) else { return };
    let image = core.read_catalog_for(&session).image_at_path(&request.path);
    let Ok(Some(mut image)) = image else { return };
    if !crate::actions::needs_page_dimensions(&image)
        || image.size_bytes != request.size_bytes || image.modified_ns != request.mtime_ns
    {
        return;
    }
    let Ok(version) = file_version(&image.path) else { return };
    if version.0 != image.size_bytes || gimage_catalog::scan::system_time_ns(Some(version.1)) != image.modified_ns {
        return;
    }
    let Ok(info) = core.engine.probe(&image.path) else { return };
    if info.width == 0 || info.height == 0 || !(1..=8).contains(&info.orientation)
        || file_version(&image.path).ok() != Some(version)
    {
        return;
    }
    image.width = Some(info.width);
    image.height = Some(info.height);
    image.orientation = info.orientation;
    let result = core.catalog_for(&session).update_page_dimensions([&image]);
    match result {
        Ok(applied) if applied.first() == Some(&true) && core.is_current(request.generation) => {
            core.emit(AppEvent::ProbeReady { id: image.id, path: image.path, version, info });
        }
        Err(error) => tracing::warn!(%error, "could not persist viewport image dimensions"),
        _ => {}
    }
}

/// One render thread for preview/editor. Stale requests are dropped by sequence
/// number so dragging a slider never queues a long backlog.
pub fn spawn_render_worker(core: Arc<AppCore>, rx: Receiver<Option<RenderRequest>>) {
    let _ = std::thread::Builder::new()
        .name("gimage-render".into())
        .spawn(move || {
            let mut editor = None;
            while let Ok(request) = rx.recv() {
                let Some(request) = request else {
                    editor = None;
                    continue;
                };
                if request.seq < core.render_seq.load(std::sync::atomic::Ordering::SeqCst) {
                    continue;
                }
                let result = {
                    let _reading = core.image_writes.read();
                    if request.kind == RenderKind::Editor {
                        render_editor(&request, &mut editor, |adjustments| {
                            core.engine
                                .render(&request.path, adjustments, request.max_edge)
                        })
                        .map(pixel_buffer)
                    } else if let Some(options) = request.conversion.as_ref() {
                        core.engine
                            .render(&request.path, &request.params, request.max_edge)
                            .and_then(|image| {
                                gimage_engine::transform_export(image, options, request.max_edge)
                                    .map(|image| pixel_buffer(&image))
                                    .map_err(|message| {
                                        gimage_core::EngineError::decode(&request.path, message)
                                    })
                            })
                    } else {
                        render_preview(&core, &request)
                    }
                };
                if request.seq != core.render_seq.load(std::sync::atomic::Ordering::SeqCst) {
                    continue;
                }
                match result {
                    Ok(image) => {
                        if request.kind == RenderKind::Preview {
                            let tiles = crate::preview_buffer::preview_tiles(&image);
                            if !tiles.is_empty() {
                                let (width, height) = (image.width(), image.height());
                                drop(image);
                                // A newer image may have been chosen while cutting tiles.
                                if request.seq == core.render_seq.load(std::sync::atomic::Ordering::SeqCst) {
                                    core.emit(AppEvent::PreviewTilesReady {
                                        seq: request.seq, id: request.id, width, height, tiles,
                                    });
                                }
                                continue;
                            }
                        }
                        core.emit(AppEvent::RenderReady {
                            seq: request.seq,
                            kind: request.kind,
                            id: request.id,
                            image,
                        });
                    }
                    Err(error) => {
                        let missing = request.path.metadata().is_err_and(|error| {
                            error.kind() == std::io::ErrorKind::NotFound
                        });
                        core.emit(AppEvent::RenderFailed {
                            seq: request.seq,
                            kind: request.kind,
                            path: request.path,
                            error: error.user_message(),
                            missing,
                        });
                    }
                }
            }
        });
}

fn render_preview(
    core: &AppCore,
    request: &RenderRequest,
) -> Result<SharedPixelBuffer<Rgba8Pixel>, gimage_core::EngineError> {
    let version = if request.max_edge == Some(PREVIEW_EDGE) {
        file_version(&request.path).ok()
    } else {
        None
    };
    if let Some(version) = version
        && let Some(image) = core.preview_buffer.get(&request.path, version)
    {
        return Ok(image);
    }
    let image = pixel_buffer(&core.engine.render(
        &request.path,
        &request.params,
        request.max_edge,
    )?);
    if let Some(version) = version
        && file_version(&request.path).ok() == Some(version)
    {
        core.preview_buffer
            .remember(request.path.clone(), version, image.clone());
    }
    Ok(image)
}

struct EditorCache {
    source: std::path::PathBuf,
    version: Option<FileVersion>,
    max_edge: Option<u32>,
    adjustments: EditParams,
    base: RgbaImage,
    composed: RgbaImage,
    annotations: Vec<Arc<gimage_core::Annotation>>,
}

fn render_editor<'a>(
    request: &RenderRequest,
    cache: &'a mut Option<EditorCache>,
    render_base: impl FnOnce(&EditParams) -> Result<RgbaImage, gimage_core::EngineError>,
) -> Result<&'a RgbaImage, gimage_core::EngineError> {
    let version = file_version(&request.path).ok();
    let params = request.params.normalized();
    let mut adjustments = params.clone();
    adjustments.annotations.clear();
    if !cache.as_ref().is_some_and(|cached| {
        cached.source == request.path
            && cached.version == version
            && cached.max_edge == request.max_edge
            && cached.adjustments == adjustments
            && version.is_some()
    }) {
        let base = render_base(&adjustments)?;
        *cache = Some(EditorCache {
            source: request.path.clone(),
            version,
            max_edge: request.max_edge,
            adjustments,
            composed: base.clone(),
            base,
            annotations: Vec::new(),
        });
    }
    let cache = cache.as_mut().unwrap();
    let appended = cache.annotations.len() <= params.annotations.len()
        && cache
            .annotations
            .iter()
            .zip(&params.annotations)
            .all(|(old, current)| Arc::ptr_eq(old, current));
    if !appended {
        cache.composed.pixels.copy_from_slice(&cache.base.pixels);
        cache.annotations.clear();
    }
    gimage_engine::draw_annotations_from(&mut cache.composed, &params, cache.annotations.len());
    cache.annotations = params.annotations;
    Ok(&cache.composed)
}

pub fn spawn_probe_worker(
    core: Arc<AppCore>,
    rx: crossbeam_channel::Receiver<(i64, std::path::PathBuf)>,
) {
    let _ = std::thread::Builder::new()
        .name("gimage-probe".into())
        .spawn(move || {
            while let Ok((id, path)) = rx.recv() {
                let _reading = core.image_writes.read();
                let Ok(version) = file_version(&path) else { continue };
                let Ok(info) = core.engine.probe(&path) else { continue };
                if file_version(&path).ok() != Some(version) { continue; }
                drop(_reading);
                if let Some(Err(error)) = core.with_image_catalog_write(id, |catalog| {
                    catalog.update_probe(id, &path, version, &info)
                }) {
                    tracing::warn!(%error, id, "failed to update image dimensions");
                }
                core.emit(AppEvent::ProbeReady { id, path, version, info });
            }
        });
}

#[cfg(test)]
mod editor_tests {
    use super::*;
    use gimage_core::{Annotation, AnnotationKind, MarkPoint};
    use std::cell::Cell;

    #[test]
    fn reuses_the_base_for_committed_strokes_and_undo() {
        let source = tempfile::NamedTempFile::new().unwrap();
        let mut request = RenderRequest {
            conversion: None,
            seq: 0,
            kind: RenderKind::Editor,
            id: 0,
            path: source.path().to_owned(),
            params: EditParams::default(),
            max_edge: Some(128),
        };
        let decodes = Cell::new(0);
        let base = |_: &EditParams| {
            decodes.set(decodes.get() + 1);
            Ok(RgbaImage::new(128, 128, vec![255; 128 * 128 * 4]))
        };
        let mut cache = None;
        let clean_pixels = render_editor(&request, &mut cache, base)
            .unwrap()
            .pixels
            .clone();
        request.params.annotations.push(Arc::new(Annotation {
            kind: AnnotationKind::Pen,
            points: vec![MarkPoint { x: 0.5, y: 0.5 }],
            color: [0, 0, 0],
            width: 0.03,
            style: Default::default(),
            text: String::new(),
        }));
        let marked = render_editor(&request, &mut cache, base).unwrap();
        assert_ne!(marked.pixels, clean_pixels);
        request.params.annotations.clear();
        assert_eq!(
            render_editor(&request, &mut cache, base).unwrap().pixels,
            clean_pixels
        );
        assert_eq!(decodes.get(), 1);
        request.params.flip_vertical = true;
        render_editor(&request, &mut cache, base).unwrap();
        assert_eq!(decodes.get(), 2);
        request.max_edge = Some(256);
        render_editor(&request, &mut cache, base).unwrap();
        assert_eq!(decodes.get(), 3);
    }
}
