use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use crossbeam_channel::{Receiver, Sender, bounded};
use gimage_core::EditParams;
use parking_lot::Mutex;
use slint::{Rgba8Pixel, SharedPixelBuffer};

use crate::core::AppCore;
use crate::util::{FileVersion, file_version, pixel_buffer};

pub const PREVIEW_EDGE: u32 = 1600;
// Keep a normal preview as a single image; detail larger than this never
// reaches the renderer as an oversized GPU texture.
pub const PREVIEW_TEXTURE_LIMIT: u32 = 4096;
pub const PREVIEW_TILE_EDGE: u32 = 2048;

#[derive(Debug)]
pub struct PreviewPixelTile {
    pub x: u32,
    pub y: u32,
    pub image: SharedPixelBuffer<Rgba8Pixel>,
}

pub fn preview_tiles(image: &SharedPixelBuffer<Rgba8Pixel>) -> Vec<PreviewPixelTile> {
    let (width, height) = (image.width(), image.height());
    if width <= PREVIEW_TEXTURE_LIMIT && height <= PREVIEW_TEXTURE_LIMIT {
        return Vec::new();
    }
    let source = image.as_slice();
    let mut tiles = Vec::new();
    for y in (0..height).step_by(PREVIEW_TILE_EDGE as usize) {
        for x in (0..width).step_by(PREVIEW_TILE_EDGE as usize) {
            let w = (width - x).min(PREVIEW_TILE_EDGE);
            let h = (height - y).min(PREVIEW_TILE_EDGE);
            let mut tile = SharedPixelBuffer::<Rgba8Pixel>::new(w, h);
            let pixels = tile.make_mut_slice();
            for row in 0..h as usize {
                let start = (y as usize + row) * width as usize + x as usize;
                let dst = row * w as usize;
                pixels[dst..dst + w as usize].copy_from_slice(&source[start..start + w as usize]);
            }
            tiles.push(PreviewPixelTile { x, y, image: tile });
        }
    }
    tiles
}

struct Frame {
    version: FileVersion,
    image: SharedPixelBuffer<Rgba8Pixel>,
}

#[derive(Default)]
struct State {
    current: Option<PathBuf>,
    neighbors: Vec<PathBuf>,
    frames: HashMap<PathBuf, Frame>,
    plan: u64,
    ready_plan: Option<u64>,
}

pub struct PreviewBuffer {
    state: Mutex<State>,
    wake: Sender<()>,
    work: Receiver<()>,
}

impl PreviewBuffer {
    pub fn new() -> Self {
        let (wake, work) = bounded(1);
        Self {
            state: Mutex::new(State::default()),
            wake,
            work,
        }
    }

    pub fn set_window(&self, current: PathBuf, neighbors: Vec<PathBuf>) {
        let mut state = self.state.lock();
        if state.current.as_ref() == Some(&current) && state.neighbors == neighbors {
            return;
        }
        state.plan += 1;
        state
            .frames
            .retain(|path, _| path == &current || neighbors.contains(path));
        state.current = Some(current);
        state.neighbors = neighbors;
    }

    pub fn clear(&self) {
        let mut state = self.state.lock();
        *state = State {
            plan: state.plan + 1,
            ..State::default()
        };
    }

    pub fn prefetch(&self) {
        let mut state = self.state.lock();
        state.ready_plan = Some(state.plan);
        let _ = self.wake.try_send(());
    }

    pub fn get(&self, path: &Path, version: FileVersion) -> Option<SharedPixelBuffer<Rgba8Pixel>> {
        self.state
            .lock()
            .frames
            .get(path)
            .filter(|frame| frame.version == version)
            .map(|frame| frame.image.clone())
    }

    pub fn remember(
        &self,
        path: PathBuf,
        version: FileVersion,
        image: SharedPixelBuffer<Rgba8Pixel>,
    ) {
        let mut state = self.state.lock();
        if state.current.as_ref() == Some(&path) || state.neighbors.contains(&path) {
            state.frames.insert(path, Frame { version, image });
        }
    }

    fn neighborhood(&self) -> Option<(u64, Vec<PathBuf>)> {
        let state = self.state.lock();
        (state.ready_plan == Some(state.plan)).then(|| (state.plan, state.neighbors.clone()))
    }
}

pub fn spawn_prefetch_worker(core: Arc<AppCore>) {
    let _ = std::thread::Builder::new()
        .name("gimage-preview-prefetch".into())
        .spawn(move || {
            let buffer = &core.preview_buffer;
            while buffer.work.recv().is_ok() {
                let Some((plan, paths)) = buffer.neighborhood() else {
                    continue;
                };
                for path in paths {
                    if buffer.state.lock().plan != plan {
                        break;
                    }
                    let _reading = core.image_writes.read();
                    let Ok(version) = file_version(&path) else {
                        continue;
                    };
                    if buffer.get(&path, version).is_some() {
                        continue;
                    }
                    if let Ok(image) =
                        core.engine
                            .render(&path, &EditParams::default(), Some(PREVIEW_EDGE))
                        && file_version(&path).ok() == Some(version)
                    {
                        buffer.remember(path, version, pixel_buffer(&image));
                    }
                }
            }
        });
}

#[cfg(test)]
mod tile_tests {
    use super::*;
    use gimage_core::{EngineOptions, ImageEngine};
    use gimage_engine::RustImageEngine;

    fn verify_tiles(image: &SharedPixelBuffer<Rgba8Pixel>) {
        let tiles = preview_tiles(image);
        assert!(!tiles.is_empty());
        let width = image.width();
        let height = image.height();
        let mut pixels = 0u64;
        for tile in tiles {
            let w = tile.image.width();
            let h = tile.image.height();
            assert!(w <= PREVIEW_TILE_EDGE && h <= PREVIEW_TILE_EDGE);
            assert!(tile.x + w <= width && tile.y + h <= height);
            pixels += u64::from(w) * u64::from(h);
            for row in [0, h - 1] {
                let src = ((tile.y + row) * width + tile.x) as usize;
                let dst = (row * w) as usize;
                assert_eq!(&tile.image.as_slice()[dst..dst+w as usize],
                    &image.as_slice()[src..src+w as usize]);
            }
        }
        assert_eq!(pixels, u64::from(width) * u64::from(height));
    }

    #[test]
    fn oversized_preview_tiles_keep_native_resolution_and_pixels() {
        let image = SharedPixelBuffer::<Rgba8Pixel>::new(3960, 4100);
        verify_tiles(&image);
        assert!(preview_tiles(&SharedPixelBuffer::new(1600, 1200)).is_empty());
    }

    #[test]
    #[ignore = "requires the supplied real large image; set GIMAGE_REAL_LONG_IMAGE"]
    fn supplied_long_image_decodes_and_tiles_at_original_resolution() {
        let path = std::env::var_os("GIMAGE_REAL_LONG_IMAGE").map(PathBuf::from)
            .expect("GIMAGE_REAL_LONG_IMAGE");
        let engine = RustImageEngine::new(EngineOptions::default());
        let decoded = engine.render(&path, &EditParams::default(), None).unwrap();
        let image = pixel_buffer(&decoded);
        assert_eq!((image.width(), image.height()), (3960, 13975));
        verify_tiles(&image);
    }
}