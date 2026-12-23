use std::path::{Path, PathBuf};
use std::sync::{
    Arc,
    atomic::{AtomicU64, Ordering},
};
use std::time::{Duration, Instant};

use gimage_engine::{AnimatedClip, AnimationLoop, decode_animation};
use parking_lot::Mutex;
use slint::{Rgba8Pixel, SharedPixelBuffer};

type Pixels = SharedPixelBuffer<Rgba8Pixel>;

struct Frame {
    end_ms: u64,
    pixels: Pixels,
}

struct Clip {
    frames: Vec<Frame>,
    duration_ms: u64,
    loops: AnimationLoop,
}

impl From<AnimatedClip> for Clip {
    fn from(clip: AnimatedClip) -> Self {
        let frames = clip
            .frames
            .into_iter()
            .map(|frame| Frame {
                end_ms: frame.end_ms,
                pixels: SharedPixelBuffer::clone_from_slice(
                    &frame.image.pixels,
                    frame.image.width,
                    frame.image.height,
                ),
            })
            .collect();
        Self {
            frames,
            duration_ms: clip.duration_ms,
            loops: clip.loops,
        }
    }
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
            AnimationLoop::Finite(n) if elapsed / duration >= u128::from(n.get()) => {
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
    on_ready: Option<Arc<dyn Fn() + Send + Sync>>,
}

// Keep at most one queued request and one decoded clip, even while scrubbing the gallery.
struct Worker {
    wake: crossbeam_channel::Sender<()>,
    request: Arc<Mutex<Option<Request>>>,
    ready: ResultSlot,
    serial: Arc<AtomicU64>,
}

impl Worker {
    fn start(on_ready: Option<Arc<dyn Fn() + Send + Sync>>) -> Option<Self> {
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
                    let Some((token, path)) = jobs.lock().take() else {
                        continue;
                    };
                    let deadline = Instant::now() + Duration::from_secs(8);
                    let cancelled =
                        || current.load(Ordering::Relaxed) != token || Instant::now() >= deadline;
                    if cancelled() {
                        continue;
                    }
                    if let Some(clip) = decode_animation(&path, cancelled).map(Clip::from) {
                        let mut slot = results.lock();
                        if !cancelled() {
                            *slot = Some((token, clip));
                            drop(slot);
                            if let Some(notify) = &on_ready {
                                notify();
                            }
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
        self.request.lock().take();
        self.ready.lock().take();
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        self.cancel();
    }
}

impl AnimatedPreview {
    pub(crate) fn set_wake(&mut self, notify: Arc<dyn Fn() + Send + Sync>) {
        self.on_ready = Some(notify);
    }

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
            self.worker = Worker::start(self.on_ready.clone());
        }
        if let Some(worker) = self.worker.as_ref() {
            let serial = worker
                .serial
                .fetch_add(1, Ordering::Relaxed)
                .wrapping_add(1);
            *worker.request.lock() = Some((serial, path.to_owned()));
            if let Err(crossbeam_channel::TrySendError::Disconnected(())) = worker.wake.try_send(()) {
                self.worker = Worker::start(self.on_ready.clone());
                if let Some(worker) = self.worker.as_ref() {
                    let serial = worker
                        .serial
                        .fetch_add(1, Ordering::Relaxed)
                        .wrapping_add(1);
                    *worker.request.lock() = Some((serial, path.to_owned()));
                    let _ = worker.wake.try_send(());
                }
            }
        }
    }

    pub(crate) fn active(&self) -> bool {
        self.playback.is_some()
    }

    pub(crate) fn next_frame_due(&self, now: Instant) -> Option<Instant> {
        let playback = self.playback.as_ref()?;
        let elapsed = now.saturating_duration_since(playback.started).as_millis();
        let duration = playback.clip.duration_ms as u128;
        if duration == 0 {
            return None;
        }
        if let AnimationLoop::Finite(n) = playback.clip.loops
            && elapsed / duration >= u128::from(n.get())
        {
            return None;
        }
        let pos = elapsed % duration;
        let idx = playback
            .clip
            .frames
            .partition_point(|frame| u128::from(frame.end_ms) <= pos);
        let target = playback
            .clip
            .frames
            .get(idx)
            .map(|f| u128::from(f.end_ms))
            .unwrap_or(duration);
        let wait_ms = target.saturating_sub(pos).max(1) as u64;
        Some(now + Duration::from_millis(wait_ms))
    }

    pub(crate) fn tick(&mut self, now: Instant) -> Option<Pixels> {
        if let Some(worker) = self.worker.as_ref()
            && let Some((serial, clip)) = worker.ready.lock().take()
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cropped_frames_keep_canvas_and_play_at_their_own_delays() {
        for extension in ["gif", "apng", "webp"] {
            let path = Path::new(env!("CARGO_MANIFEST_DIR"))
                .join(format!("tests/fixtures/preview-animated.{extension}"));
            let clip: Clip = decode_animation(&path, || false)
                .unwrap_or_else(|| panic!("{extension} animated decode"))
                .into();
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
            assert!(decode_animation(&path, || false).is_none(), "{extension}");
        }
        let gif = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/preview-animated.gif");
        assert!(decode_animation(&gif, || true).is_none());
    }
}
