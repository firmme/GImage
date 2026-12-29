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
// Neighboring pixels are real source data, not transparent padding or stretched
// edge pixels. Clipped gutters keep the filter continuous at fractional zoom.
pub const PREVIEW_TILE_GUTTER: u32 = 16;

#[derive(Debug)]
pub struct PreviewPixelTile {
    pub x: u32,
    pub y: u32,
    pub w: u32,
    pub h: u32,
    pub sample_x: u32,
    pub sample_y: u32,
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
            let sample_x = x.saturating_sub(PREVIEW_TILE_GUTTER);
            let sample_y = y.saturating_sub(PREVIEW_TILE_GUTTER);
            let sample_w = (x + w + PREVIEW_TILE_GUTTER).min(width) - sample_x;
            let sample_h = (y + h + PREVIEW_TILE_GUTTER).min(height) - sample_y;
            let mut tile = SharedPixelBuffer::<Rgba8Pixel>::new(sample_w, sample_h);
            let pixels = tile.make_mut_slice();
            for row in 0..sample_h as usize {
                let start = (sample_y as usize + row) * width as usize + sample_x as usize;
                let dst = row * sample_w as usize;
                pixels[dst..dst + sample_w as usize]
                    .copy_from_slice(&source[start..start + sample_w as usize]);
            }
            tiles.push(PreviewPixelTile { x, y, w, h, sample_x, sample_y, image: tile });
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
            let sw = tile.image.width();
            let sh = tile.image.height();
            assert!(tile.w <= PREVIEW_TILE_EDGE && tile.h <= PREVIEW_TILE_EDGE);
            assert!(sw <= PREVIEW_TILE_EDGE + 2*PREVIEW_TILE_GUTTER && sh <= PREVIEW_TILE_EDGE + 2*PREVIEW_TILE_GUTTER);
            assert!(tile.x + tile.w <= width && tile.y + tile.h <= height);
            assert_eq!(tile.sample_x, tile.x.saturating_sub(PREVIEW_TILE_GUTTER));
            assert_eq!(tile.sample_y, tile.y.saturating_sub(PREVIEW_TILE_GUTTER));
            assert_eq!(tile.sample_x + sw, (tile.x + tile.w + PREVIEW_TILE_GUTTER).min(width));
            assert_eq!(tile.sample_y + sh, (tile.y + tile.h + PREVIEW_TILE_GUTTER).min(height));
            pixels += u64::from(tile.w) * u64::from(tile.h);
            for row in 0..sh {
                let src = ((tile.sample_y + row) * width + tile.sample_x) as usize;
                let dst = (row * sw) as usize;
                assert_eq!(&tile.image.as_slice()[dst..dst+sw as usize],
                    &image.as_slice()[src..src+sw as usize]);
            }
        }
        assert_eq!(pixels, u64::from(width) * u64::from(height));
    }

    #[test]
    fn oversized_preview_tiles_keep_native_resolution_and_pixels() {
        let mut image = SharedPixelBuffer::<Rgba8Pixel>::new(3960, 4100);
        for (i, pixel) in image.make_mut_slice().iter_mut().enumerate() {
            let x = (i % 3960) as u8;
            let y = (i / 3960) as u8;
            *pixel = Rgba8Pixel { r: x, g: y, b: x ^ y, a: x.wrapping_add(y) };
        }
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
    /// Runs a real Winit/FemtoVG GImage window, not the Slint testing backend.
    /// The same source pixels are rendered tiled and as a small reference crop.
    #[cfg(windows)]
    #[test]
    #[ignore = "opt-in native GPU render comparison; set GIMAGE_REAL_LONG_IMAGE"]
    fn native_fractional_zoom_has_no_tile_seams() {
        use crate::{App, MainWindow, PreviewTile};
        use slint::{ComponentHandle, Image, ModelRc, VecModel, PhysicalSize, Timer};
        use std::{cell::RefCell, rc::Rc, time::Duration};
        let path = std::env::var_os("GIMAGE_REAL_LONG_IMAGE").map(PathBuf::from)
            .expect("GIMAGE_REAL_LONG_IMAGE");
        let engine = RustImageEngine::new(EngineOptions::default());
        let decoded = engine.render(&path, &EditParams::default(), None).unwrap();
        let source = pixel_buffer(&decoded);
        let (w, h) = (source.width(), source.height());
        assert!(w > 2560 && h > 6656);
        let (seam_x, seam_y) = (2048u32, 6144u32);
        const CROP: u32 = 512;
        let mut reference = SharedPixelBuffer::<Rgba8Pixel>::new(CROP, CROP);
        for row in 0..CROP {
            let src = ((seam_y - CROP/2 + row) * w + seam_x - CROP/2) as usize;
            let dst = (row * CROP) as usize;
            reference.make_mut_slice()[dst..dst+CROP as usize]
                .copy_from_slice(&source.as_slice()[src..src+CROP as usize]);
        }
        let model = |source: &SharedPixelBuffer<Rgba8Pixel>| -> ModelRc<PreviewTile> { ModelRc::new(Rc::new(VecModel::from(
            preview_tiles(source).into_iter().map(|tile| PreviewTile {
                x: tile.x as i32, y: tile.y as i32, w: tile.w as i32, h: tile.h as i32,
                sample_x: tile.sample_x as i32, sample_y: tile.sample_y as i32,
                sample_w: tile.image.width() as i32, sample_h: tile.image.height() as i32,
                pixels: Image::from_rgba8(tile.image),
            }).collect::<Vec<_>>()
        ))) };
        let tiled = model(&source);
        drop(source);
        let mut solid = SharedPixelBuffer::<Rgba8Pixel>::new(4100, 4100);
        let color = Rgba8Pixel {r: 117, g: 83, b: 175, a: 143};
        solid.make_mut_slice().fill(color);
        let solid_tiles = model(&solid);
        drop(solid);
        let mut solid_reference = SharedPixelBuffer::<Rgba8Pixel>::new(CROP, CROP);
        solid_reference.make_mut_slice().fill(color);
        slint::BackendSelector::new().backend_name("winit".into()).renderer_name("femtovg".into()).select().unwrap();
        let window = MainWindow::new().unwrap();
        let app = window.global::<App>();
        app.set_page(1);
        app.set_preview_id(42);
        app.set_preview_loading(false);
        app.set_preview_video(false);
        app.set_fullscreen(true);
        app.set_preview_chrome(false);
        app.set_browser_left_open(false);
        app.set_toolbox_open(false);
        window.window().set_size(PhysicalSize::new(1800, 1080));
        window.show().unwrap();
        let weak = window.as_weak();
        let result: Rc<RefCell<Option<Result<(), String>>>> = Rc::new(RefCell::new(None));
        let completed = Rc::clone(&result);
        Timer::single_shot(Duration::from_millis(500), move || {
            let window = weak.unwrap();
            let app = window.global::<App>();
            let result = (|| -> Result<(), String> {
                let dpi = window.window().scale_factor();
                app.set_dpi_scale(dpi);
                let reference_image = Image::from_rgba8(reference);
                let set_geometry = |width: u32, height: u32, zoom: f32, pan: (f32,f32)| {
                    app.set_preview_source_w(width as i32);
                    app.set_preview_source_h(height as i32);
                    app.set_preview_w(width as i32);
                    app.set_preview_h(height as i32);
                    app.set_preview_fit_mode(false);
                    app.set_preview_fixed_scale(zoom);
                    app.set_preview_pan_x(pan.0);
                    app.set_preview_pan_y(pan.1);
                };
                // Exercise production gesture handling against the supplied long
                // image and actual GPU renderer before checking its tile seams.
                use crate::ui::drop_files::NavigationInput;
                use slint::winit_030::winit::event::{DeviceId, MouseScrollDelta, TouchPhase, Touch, WindowEvent as NativeEvent};
                let mut input=NavigationInput::default();
                let device_id=DeviceId::dummy();
                app.set_preview_tiles(tiled.clone());
                app.set_preview_image(Image::default());
                set_geometry(w,h,0.83/dpi,(0.,0.));
                let cx=app.get_preview_canvas_x()+app.get_preview_canvas_w()/2.;
                let cy=app.get_preview_canvas_y()+app.get_preview_canvas_h()/2.;
                let physical=|x:f32,y:f32| ((x*dpi) as f64,(y*dpi) as f64);
                input.handle(&window,dpi as f64,&NativeEvent::CursorMoved{device_id,position:physical(cx,cy).into()});
                let before=window.window().take_snapshot().map_err(|e|e.to_string())?;
                let pan=NativeEvent::MouseWheel{device_id,delta:MouseScrollDelta::PixelDelta(((-120.*dpi) as f64,(-260.*dpi) as f64).into()),phase:TouchPhase::Moved};
                assert!(input.handle(&window,dpi as f64,&pan));
                assert!((app.get_preview_pan_x()+120.).abs()<1.);
                assert!((app.get_preview_pan_y()+260.).abs()<1.);
                assert!((app.get_preview_zoom()-0.83/dpi).abs()<0.001);
                let after=window.window().take_snapshot().map_err(|e|e.to_string())?;
                assert!(before.as_slice().iter().zip(after.as_slice()).filter(|(a,b)|a.r.abs_diff(b.r)>20 || a.g.abs_diff(b.g)>20 || a.b.abs_diff(b.b)>20).count()>1000);
                let mut touch=|id,phase,x,y|input.handle(&window,dpi as f64,&NativeEvent::Touch(Touch{device_id,id,phase,location:physical(x,y).into(),force:None}));
                let z=app.get_preview_zoom();
                for (id,phase,x,y) in [(1,TouchPhase::Started,cx-50.,cy),
                    (2,TouchPhase::Started,cx+50.,cy),
                    (1,TouchPhase::Moved,cx-70.,cy-20.),
                    (2,TouchPhase::Moved,cx+100.,cy+20.),
                    (1,TouchPhase::Ended,cx-70.,cy-20.),
                    (2,TouchPhase::Ended,cx+100.,cy+20.)] {
                    assert!(touch(id,phase,x,y));
                }
                assert!(app.get_preview_zoom()>z*1.5);
                let transformed=window.window().take_snapshot().map_err(|e|e.to_string())?;
                assert!(transformed.as_slice().iter().zip(after.as_slice()).filter(|(a,b)|a.r.abs_diff(b.r)>20 || a.g.abs_diff(b.g)>20 || a.b.abs_diff(b.b)>20).count()>1000);
                println!("real 3960x13975 preview: two-axis pan, two-finger pinch and GPU image changes OK");
                let cases = [
                    ("real", tiled, reference_image, w, h, seam_x, seam_y),
                    ("solid alpha", solid_tiles, Image::from_rgba8(solid_reference), 4100, 4100, 2048, 2048)
                ];
                for (case, tiles, reference_image, w, h, seam_x, seam_y) in cases {
                    for physical_zoom in [0.37f32, 0.61, 0.83, 1.13, 1.37, 1.75] {
                        let z = physical_zoom / dpi;
                        app.set_preview_tiles(tiles.clone());
                        app.set_preview_image(Image::default());
                        set_geometry(w, h, z, ((w as f32/2. - seam_x as f32)*z, (h as f32/2. - seam_y as f32)*z));
                        let a = window.window().take_snapshot().map_err(|e| e.to_string())?;
                        let cx = ((app.get_preview_canvas_x()+app.get_preview_canvas_w()/2.)*dpi).round() as i32;
                        let cy = ((app.get_preview_canvas_y()+app.get_preview_canvas_h()/2.)*dpi).round() as i32;
                        app.set_preview_tiles(ModelRc::default());
                        app.set_preview_image(reference_image.clone());
                        set_geometry(CROP, CROP, z, (0.,0.));
                        let b = window.window().take_snapshot().map_err(|e| e.to_string())?;
                        let radius = (physical_zoom * (CROP/2-4) as f32).min(72.) as i32;
                        let mut counts = [0usize;2];
                        let mut high = [0usize;2];
                        let mut totals = [0u64;2];
                        let mut max_delta = 0u8;
                        for y in cy-radius..=cy+radius {
                            for x in cx-radius..=cx+radius {
                                if x<0 || y<0 || x>=a.width() as i32 || y>=a.height() as i32 { return Err("invalid sample bounds".into()); }
                                let idx = (y as u32*a.width()+x as u32) as usize;
                                let p = a.as_slice()[idx];let q = b.as_slice()[idx];
                                let diff = p.r.abs_diff(q.r).max(p.g.abs_diff(q.g)).max(p.b.abs_diff(q.b));
                                let region = usize::from((x-cx).abs()>2 && (y-cy).abs()>2);
                                high[region] += usize::from(diff>20);
                                counts[region] += 1;
                                totals[region] += u64::from(diff);
                                max_delta = max_delta.max(diff);
                            }
                        }
                        let mean = [totals[0] as f64/counts[0] as f64, totals[1] as f64/counts[1] as f64];
                        let high_rate = [high[0] as f64/counts[0] as f64, high[1] as f64/counts[1] as f64];
                        println!("{case} zoom {:.0}%: seam mean {:.3}, non-seam {:.3}, seam >20 {:.2}%, non-seam >20 {:.2}%, max {}",physical_zoom*100.,mean[0],mean[1],high_rate[0]*100.,high_rate[1]*100.,max_delta);
                        // The solid alpha image must never expose a background pixel
                        // or double-blend a gutter. The real photo allows the same
                        // interpolation error as the rest of the reference crop.
                        if case == "solid alpha" && max_delta > 2 {
                            return Err(format!("alpha tile gap or overlap at {}%, delta {max_delta}",physical_zoom*100.));
                        }
                        if case == "real" && (mean[0] > mean[1]+3. || high_rate[0] > high_rate[1]+0.03) {
                            return Err(format!("seam-specific mismatch at {}%", physical_zoom*100.));
                        }
                    }
                }
                Ok(())
            })();
            *completed.borrow_mut() = Some(result);
            slint::quit_event_loop().unwrap();
        });
        slint::run_event_loop().unwrap();
        result.borrow_mut().take().expect("native render callback").unwrap();
    }

}