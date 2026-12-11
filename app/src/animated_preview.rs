use std::io::{BufReader, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicU64, Ordering},
};
use std::time::{Duration, Instant};

use image::codecs::{gif::GifDecoder, png::PngDecoder, webp::WebPDecoder};
use image::metadata::{LoopCount, Orientation};
use image::{AnimationDecoder, DynamicImage, ImageDecoder, ImageFormat, Limits};
use slint::{Rgba8Pixel, SharedPixelBuffer};

// Preview-only budgets. If the animation exceeds one, the normal static render remains.
const MAX_SOURCE_BYTES: u64 = 64 * 1024 * 1024;
const MAX_EDGE: u32 = 4096;
const MAX_FRAMES: usize = 360;
const MAX_CACHED_BYTES: usize = 96 * 1024 * 1024;
const MAX_DECODED_PIXELS: u64 = 160_000_000;

type Pixels = SharedPixelBuffer<Rgba8Pixel>;

struct Frame {
    end_ms: u64,
    pixels: Pixels,
}

struct Clip {
    frames: Vec<Frame>,
    duration_ms: u64,
    loops: LoopCount,
}

struct Playback {
    clip: Clip,
    started: Instant,
    frame: Option<usize>,
}

impl Playback {
    fn advance(&mut self, now: Instant) -> Option<Pixels> {
        // Pick a frame by elapsed time so a slow UI tick does not stretch the animation.
        let elapsed = now.saturating_duration_since(self.started).as_millis();
        let duration = self.clip.duration_ms as u128;
        let index = match self.clip.loops {
            LoopCount::Finite(n) if elapsed / duration >= u128::from(n.get()) => {
                self.clip.frames.len() - 1
            }
            _ => self
                .clip
                .frames
                .partition_point(|frame| u128::from(frame.end_ms) <= elapsed % duration),
        };
        if self.frame == Some(index) {
            return None;
        }
        self.frame = Some(index);
        Some(self.clip.frames[index].pixels.clone())
    }
}

type Request = (u64, PathBuf);
type ResultSlot = Arc<Mutex<Option<(u64, Clip)>>>;

#[derive(Default)]
pub(crate) struct AnimatedPreview {
    worker: Option<Worker>,
    playback: Option<Playback>,
}

// Keep at most one queued request and one decoded clip, even while scrubbing the gallery.
struct Worker {
    wake: crossbeam_channel::Sender<()>,
    request: Arc<Mutex<Option<Request>>>,
    ready: ResultSlot,
    serial: Arc<AtomicU64>,
}

impl Worker {
    fn start() -> Option<Self> {
        let (wake, rx) = crossbeam_channel::bounded(1);
        let request = Arc::new(Mutex::new(None::<Request>));
        let ready: ResultSlot = Arc::new(Mutex::new(None));
        let serial = Arc::new(AtomicU64::new(0));
        let (jobs, results, current) = (
            Arc::clone(&request),
            Arc::clone(&ready),
            Arc::clone(&serial),
        );
        std::thread::Builder::new()
            .name("animated-preview".into())
            .spawn(move || {
                while rx.recv().is_ok() {
                    let Some((token, path)) = jobs.lock().unwrap().take() else {
                        continue;
                    };
                    let deadline = Instant::now() + Duration::from_secs(8);
                    let cancelled =
                        || current.load(Ordering::Relaxed) != token || Instant::now() >= deadline;
                    if cancelled() {
                        continue;
                    }
                    if let Some(clip) = decode(&path, cancelled) {
                        let mut slot = results.lock().unwrap();
                        if !cancelled() {
                            *slot = Some((token, clip));
                        }
                    }
                }
            })
            .ok()?;
        Some(Self {
            wake,
            request,
            ready,
            serial,
        })
    }

    fn cancel(&self) {
        self.serial.fetch_add(1, Ordering::Relaxed);
        self.request.lock().unwrap().take();
        self.ready.lock().unwrap().take();
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        self.cancel();
    }
}

impl AnimatedPreview {
    pub(crate) fn clear(&mut self) {
        self.playback = None;
        if let Some(worker) = self.worker.as_ref() {
            worker.cancel();
        }
    }

    pub(crate) fn open(&mut self, path: &Path) {
        self.clear();
        let ext = path
            .extension()
            .and_then(|ext| ext.to_str())
            .unwrap_or_default();
        if !["gif", "webp", "png", "apng"]
            .iter()
            .any(|format| ext.eq_ignore_ascii_case(format))
        {
            return;
        }
        if self.worker.is_none() {
            self.worker = Worker::start();
        }
        if let Some(worker) = self.worker.as_ref() {
            let serial = worker
                .serial
                .fetch_add(1, Ordering::Relaxed)
                .wrapping_add(1);
            *worker.request.lock().unwrap() = Some((serial, path.to_owned()));
            let _ = worker.wake.try_send(());
        }
    }

    pub(crate) fn active(&self) -> bool {
        self.playback.is_some()
    }

    pub(crate) fn tick(&mut self, now: Instant) -> Option<Pixels> {
        if let Some(worker) = self.worker.as_ref()
            && let Some((serial, clip)) = worker.ready.lock().unwrap().take()
            && worker.serial.load(Ordering::Relaxed) == serial
        {
            self.playback = Some(Playback {
                clip,
                started: now,
                frame: None,
            });
        }
        self.playback.as_mut()?.advance(now)
    }
}

fn decode(path: &Path, cancelled: impl Fn() -> bool) -> Option<Clip> {
    let file = std::fs::File::open(path).ok()?;
    if file.metadata().ok()?.len() > MAX_SOURCE_BYTES {
        return None;
    }
    let mut reader = BufReader::new(file);
    let mut signature = [0; 12];
    reader.read_exact(&mut signature).ok()?;
    reader.seek(SeekFrom::Start(0)).ok()?;
    let orientation;
    let dimensions;
    let (frames, loops) = match image::guess_format(&signature).ok()? {
        ImageFormat::Gif => {
            let mut decoder = GifDecoder::new(reader).ok()?;
            dimensions = decoder.dimensions();
            decoder.set_limits(limits()).ok()?;
            orientation = Orientation::NoTransforms;
            let loops = decoder.loop_count();
            (decoder.into_frames(), loops)
        }
        ImageFormat::Png => {
            let mut decoder = PngDecoder::with_limits(reader, limits()).ok()?;
            if !decoder.is_apng().ok()? {
                return None;
            }
            dimensions = decoder.dimensions();
            orientation = decoder.orientation().unwrap_or(Orientation::NoTransforms);
            let decoder = decoder.apng().ok()?;
            let loops = decoder.loop_count();
            (decoder.into_frames(), loops)
        }
        ImageFormat::WebP => {
            let mut decoder = WebPDecoder::new(reader).ok()?;
            if !decoder.has_animation() {
                return None;
            }
            dimensions = decoder.dimensions();
            orientation = decoder.orientation().unwrap_or(Orientation::NoTransforms);
            let loops = decoder.loop_count();
            (decoder.into_frames(), loops)
        }
        _ => return None,
    };
    let (w, h) = dimensions;
    if w == 0 || h == 0 || w > MAX_EDGE || h > MAX_EDGE {
        return None;
    }
    let max_frames = MAX_FRAMES.min((MAX_DECODED_PIXELS / (u64::from(w) * u64::from(h))) as usize);
    let mut decoded: Vec<(u64, image::RgbaImage)> = Vec::new();
    let mut elapsed = 0u64;
    let mut edge = 1024;
    let mut bytes = 0usize;
    let mut frames = frames;
    while !cancelled() {
        let Some(frame) = frames.next() else { break };
        if decoded.len() >= max_frames {
            return None;
        }
        let frame = frame.ok()?;
        let (num, den) = frame.delay().numer_denom_ms();
        let delay = u64::from(num).div_ceil(u64::from(den.max(1))).max(20);
        elapsed += delay;
        let mut frame = DynamicImage::ImageRgba8(frame.into_buffer());
        frame.apply_orientation(orientation);
        let mut frame = fit(frame, edge);
        bytes += frame.as_raw().len();
        // Downscale the entire cache together so every frame still has the same canvas.
        while bytes > MAX_CACHED_BYTES {
            edge /= 2;
            frame = fit(DynamicImage::ImageRgba8(frame), edge);
            bytes = frame.as_raw().len();
            for (_, cached) in &mut decoded {
                *cached = fit(DynamicImage::ImageRgba8(std::mem::take(cached)), edge);
                bytes += cached.as_raw().len();
            }
            if cancelled() {
                return None;
            }
        }
        decoded.push((elapsed, frame));
    }
    if decoded.len() < 2 || cancelled() {
        return None;
    }
    let frames = decoded
        .into_iter()
        .map(|(end_ms, frame)| Frame {
            end_ms,
            pixels: SharedPixelBuffer::clone_from_slice(
                frame.as_raw(),
                frame.width(),
                frame.height(),
            ),
        })
        .collect();
    Some(Clip {
        frames,
        duration_ms: elapsed,
        loops,
    })
}

fn limits() -> Limits {
    let mut limits = Limits::default();
    limits.max_image_width = Some(MAX_EDGE);
    limits.max_image_height = Some(MAX_EDGE);
    limits.max_alloc = Some(192 * 1024 * 1024);
    limits
}

fn fit(frame: DynamicImage, edge: u32) -> image::RgbaImage {
    if frame.width().max(frame.height()) <= edge {
        frame.into_rgba8()
    } else {
        frame
            .resize(edge, edge, image::imageops::FilterType::Triangle)
            .into_rgba8()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cropped_frames_keep_canvas_and_play_at_their_own_delays() {
        for extension in ["gif", "apng", "webp"] {
            let path = Path::new(env!("CARGO_MANIFEST_DIR"))
                .join(format!("tests/fixtures/preview-animated.{extension}"));
            let clip =
                decode(&path, || false).unwrap_or_else(|| panic!("{extension} animated decode"));
            assert_eq!(clip.frames.len(), 3, "{extension}");
            assert_eq!(clip.duration_ms, 520, "{extension}");
            assert!(
                clip.frames
                    .iter()
                    .all(|frame| frame.pixels.width() == 12 && frame.pixels.height() == 8)
            );
            let started = Instant::now();
            let mut playback = Playback {
                clip,
                started,
                frame: None,
            };
            let at = |millis| started + Duration::from_millis(millis);
            let first = playback.advance(at(0)).unwrap();
            assert!(playback.advance(at(129)).is_none());
            let second = playback.advance(at(130)).unwrap();
            let third = playback.advance(at(310)).unwrap();
            let outside = 0;
            let inside = 12 * 3 + 5;
            assert_eq!(
                first.as_slice()[outside],
                second.as_slice()[outside],
                "{extension}"
            );
            assert_eq!(
                first.as_slice()[outside],
                third.as_slice()[outside],
                "{extension}"
            );
            assert_ne!(
                first.as_slice()[inside],
                second.as_slice()[inside],
                "{extension}"
            );
            assert_ne!(
                second.as_slice()[inside],
                third.as_slice()[inside],
                "{extension}"
            );
            assert_eq!(
                first.as_slice(),
                playback.advance(at(520)).unwrap().as_slice(),
                "{extension}"
            );
            assert_eq!(
                third.as_slice(),
                playback.advance(at(10_000)).unwrap().as_slice(),
                "{extension}"
            );
            assert!(playback.advance(at(11_000)).is_none());
        }
    }

    #[test]
    fn still_and_cancelled_inputs_leave_static_fallback() {
        let temp = tempfile::tempdir().unwrap();
        for extension in ["png", "gif", "webp"] {
            let path = temp.path().join(format!("still.{extension}"));
            image::RgbaImage::from_pixel(12, 8, image::Rgba([255, 0, 0, 255]))
                .save(&path)
                .unwrap();
            assert!(decode(&path, || false).is_none(), "{extension}");
        }
        let gif = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/preview-animated.gif");
        assert!(decode(&gif, || true).is_none());
    }
}
