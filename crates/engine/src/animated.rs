use std::io::{BufReader, Read, Seek, SeekFrom};
use std::num::NonZeroU32;
use std::path::Path;

use gimage_core::RgbaImage;
use image::codecs::{gif::GifDecoder, png::PngDecoder, webp::WebPDecoder};
use image::metadata::{LoopCount, Orientation};
use image::{AnimationDecoder, DynamicImage, ImageDecoder, ImageFormat, Limits};

// Preview-only budgets. If the animation exceeds one, callers fall back to static rendering.
const MAX_SOURCE_BYTES: u64 = 64 * 1024 * 1024;
const MAX_EDGE: u32 = 4096;
const MAX_FRAMES: usize = 360;
const MAX_CACHED_BYTES: usize = 96 * 1024 * 1024;
const MAX_DECODED_PIXELS: u64 = 160_000_000;

/// Loop policy for a decoded multi-frame animation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AnimationLoop {
    Infinite,
    Finite(NonZeroU32),
}

/// One composited RGBA frame and its cumulative end timestamp in milliseconds.
#[derive(Clone, Debug)]
pub struct AnimatedFrame {
    pub end_ms: u64,
    pub image: RgbaImage,
}

/// Bounded multi-frame animation decoded for live preview playback.
#[derive(Clone, Debug)]
pub struct AnimatedClip {
    pub frames: Vec<AnimatedFrame>,
    pub duration_ms: u64,
    pub loops: AnimationLoop,
}

/// Decode an animated GIF, APNG, or animated WebP within preview memory and pixel budgets.
/// Returns `None` for still images, unsupported formats, oversized files, or cancellation.
pub fn decode_animation(path: &Path, cancelled: impl Fn() -> bool) -> Option<AnimatedClip> {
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
            decoder.set_limits(limits()).ok()?;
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
            if edge == 0 {
                return None;
            }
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
    let loops = match loops {
        LoopCount::Finite(n) => AnimationLoop::Finite(n),
        LoopCount::Infinite => AnimationLoop::Infinite,
    };
    let frames = decoded
        .into_iter()
        .map(|(end_ms, frame)| {
            let (width, height) = frame.dimensions();
            AnimatedFrame {
                end_ms,
                image: RgbaImage::new(width, height, frame.into_raw()),
            }
        })
        .collect();
    Some(AnimatedClip {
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
