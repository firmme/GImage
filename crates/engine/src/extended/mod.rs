use std::fs::File;
use std::io::Read;
use std::path::Path;
use std::sync::{Arc, OnceLock};

use gimage_core::{EngineError, ImageFormat, ImageInfo, RgbaImage};
use resvg::{tiny_skia, usvg};

use crate::RustImageEngine;
use crate::codec::Decoded;
use crate::pipeline::fit_edge;

mod psd;
#[cfg(target_os = "macos")]
pub(crate) mod macos;
#[cfg(windows)]
pub(crate) mod windows;

pub fn handles(format: &ImageFormat) -> bool {
    matches!(
        format,
        ImageFormat::Svg
            | ImageFormat::Psd
            | ImageFormat::Ai
            | ImageFormat::Avif
            | ImageFormat::Heic
            | ImageFormat::Raw
    )
}

pub fn probe(
    engine: &RustImageEngine,
    path: &Path,
    format: ImageFormat,
) -> Result<ImageInfo, EngineError> {
    let (width, height, orientation, has_alpha) = match format {
        ImageFormat::Svg => {
            let size = svg_tree(path, engine.options().max_decode_pixels)?.size().to_int_size();
            (size.width(), size.height(), 1, true)
        }
        ImageFormat::Psd => psd::probe(path)?,
        #[cfg(target_os = "macos")]
        ImageFormat::Ai | ImageFormat::Heic | ImageFormat::Avif | ImageFormat::Raw => macos::probe(path, &format)?,
        #[cfg(windows)]
        ImageFormat::Ai => windows::ai_probe(path)?,
        #[cfg(windows)]
        ImageFormat::Heic | ImageFormat::Avif | ImageFormat::Raw => {
            windows::wic_probe(path, &format)?
        }
        _ => return Err(EngineError::Unsupported(format.label().into())),
    };
    engine.guard_pixels(path, width, height)?;
    Ok(ImageInfo {
        width,
        height,
        orientation,
        has_alpha,
        format,
        animated: false,
        frames: 1,
    })
}

pub fn decode(
    engine: &RustImageEngine,
    path: &Path,
    format: ImageFormat,
    edge: Option<u32>,
    _thumbnail: bool,
) -> Result<Decoded, EngineError> {
    let image = match format {
        ImageFormat::Svg => svg_decode(engine, path, edge)?,
        ImageFormat::Psd => psd::decode(engine, path, edge)?,
        #[cfg(target_os = "macos")]
        ImageFormat::Ai | ImageFormat::Heic | ImageFormat::Avif | ImageFormat::Raw => {
            return macos::decode(engine, path, &format, edge);
        }
        #[cfg(windows)]
        ImageFormat::Ai => windows::ai_decode(engine, path, edge)?,
        #[cfg(windows)]
        ImageFormat::Heic | ImageFormat::Avif | ImageFormat::Raw => {
            return windows::wic_decode(engine, path, &format, edge, _thumbnail);
        }
        _ => return Err(EngineError::Unsupported(format.label().into())),
    };
    Ok(Decoded {
        image,
        orientation: 1,
    })
}

pub(crate) fn allocate_pixels(len: usize, path: &Path) -> Result<Vec<u8>, EngineError> {
    let mut pixels = Vec::new();
    pixels
        .try_reserve_exact(len)
        .map_err(|_| EngineError::decode(path, "内存不足，无法分配图像像素缓冲"))?;
    pixels.resize(len, 0);
    Ok(pixels)
}

pub(crate) fn unpremultiply_rgba(pixels: &mut [u8]) {
    for rgba in pixels.as_chunks_mut::<4>().0 {
        let alpha = u16::from(rgba[3]);
        if alpha > 0 && alpha < 255 {
            for channel in &mut rgba[..3] {
                *channel = ((u16::from(*channel) * 255 + alpha / 2) / alpha).min(255) as u8;
            }
        }
    }
}

fn svg_tree(path: &Path, max_pixels: u64) -> Result<usvg::Tree, EngineError> {
    const MAX_BYTES: u64 = 16 * 1024 * 1024;
    let mut file = std::io::BufReader::new(File::open(path).map_err(|e| EngineError::io(path, e))?);
    let mut magic = [0; 2];
    file.read_exact(&mut magic)
        .map_err(|e| EngineError::io(path, e))?;
    let input = magic.as_slice().chain(file);
    let mut bytes = Vec::new();
    if magic == [0x1f, 0x8b] {
        flate2::read::GzDecoder::new(input)
            .take(MAX_BYTES + 1)
            .read_to_end(&mut bytes)
    } else {
        input.take(MAX_BYTES + 1).read_to_end(&mut bytes)
    }
    .map_err(|e| EngineError::io(path, e))?;
    if bytes.len() as u64 > MAX_BYTES {
        return Err(EngineError::decode(path, "SVG 文档超过 16 MiB"));
    }

    static FONTS: OnceLock<Arc<usvg::fontdb::Database>> = OnceLock::new();
    let mut options = usvg::Options::default();
    options.image_href_resolver.resolve_string = Box::new(|_, _| None);
    let max_embedded = max_pixels.min(64_000_000);
    options.image_href_resolver.resolve_data = Box::new(move |mime, data, _| {
        let mut reader = image::ImageReader::new(std::io::Cursor::new(data.as_ref()))
            .with_guessed_format()
            .ok()?;
        let mut limits = image::Limits::default();
        limits.max_alloc = Some(max_embedded.saturating_mul(4));
        reader.limits(limits);
        let (w, h) = reader.into_dimensions().ok()?;
        if w == 0 || h == 0 || u64::from(w).saturating_mul(u64::from(h)) > max_embedded {
            return None;
        }
        match mime {
            "image/png" => Some(usvg::ImageKind::PNG(data)),
            "image/jpeg" | "image/jpg" => Some(usvg::ImageKind::JPEG(data)),
            "image/webp" => Some(usvg::ImageKind::WEBP(data)),
            "image/gif" => Some(usvg::ImageKind::GIF(data)),
            _ => None,
        }
    });
    if bytes.windows(5).any(|part| part == b"<text") {
        options.fontdb = FONTS
            .get_or_init(|| {
                let mut fonts = usvg::fontdb::Database::new();
                fonts.load_system_fonts();
                Arc::new(fonts)
            })
            .clone();
    }
    usvg::Tree::from_data(&bytes, &options).map_err(|e| EngineError::decode(path, e.to_string()))
}

fn svg_decode(
    engine: &RustImageEngine,
    path: &Path,
    edge: Option<u32>,
) -> Result<RgbaImage, EngineError> {
    let tree = svg_tree(path, engine.options().max_decode_pixels)?;
    let size = tree.size();
    let source = size.to_int_size();
    engine.guard_pixels(path, source.width(), source.height())?;
    let (width, height) = fit_edge(source.width(), source.height(), edge.unwrap_or(u32::MAX));
    let mut pixmap = tiny_skia::Pixmap::new(width, height)
        .ok_or_else(|| EngineError::decode(path, "无法分配 SVG 像素缓冲"))?;
    let transform = tiny_skia::Transform::from_scale(
        width as f32 / size.width(),
        height as f32 / size.height(),
    );
    resvg::render(&tree, transform, &mut pixmap.as_mut());
    let mut pixels = pixmap.take();
    unpremultiply_rgba(&mut pixels);
    Ok(RgbaImage::new(width, height, pixels))
}

#[cfg(test)]
mod tests {
    use super::*;
    use gimage_core::EngineOptions;

    #[test]
    fn svg_data_uri_raster_guard_skips_oversized_embedded_image() {
        let temp = tempfile::tempdir().unwrap();
        // Minimal valid 1000x1000 1-bit PNG header? Easier: build a real 64x64 PNG and set tiny pixel limit.
        let mut png_bytes = Vec::new();
        image::RgbaImage::from_pixel(64, 64, image::Rgba([255, 0, 0, 255]))
            .write_to(&mut std::io::Cursor::new(&mut png_bytes), image::ImageFormat::Png)
            .unwrap();
        // Simple base64 encoder for test fixture (no extra dev-dependency needed).
        const ALPHA: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
        let mut b64 = String::with_capacity(png_bytes.len().div_ceil(3) * 4);
        for chunk in png_bytes.chunks(3) {
            let b0 = u32::from(chunk[0]);
            let b1 = u32::from(*chunk.get(1).unwrap_or(&0));
            let b2 = u32::from(*chunk.get(2).unwrap_or(&0));
            let n = (b0 << 16) | (b1 << 8) | b2;
            b64.push(ALPHA[((n >> 18) & 63) as usize] as char);
            b64.push(ALPHA[((n >> 12) & 63) as usize] as char);
            b64.push(if chunk.len() > 1 { ALPHA[((n >> 6) & 63) as usize] as char } else { '=' });
            b64.push(if chunk.len() > 2 { ALPHA[(n & 63) as usize] as char } else { '=' });
        }
        let svg_path = temp.path().join("bomb.svg");
        let svg = format!(
            r#"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16"><image width="16" height="16" href="data:image/png;base64,{b64}"/></svg>"#
        );
        std::fs::write(&svg_path, svg).unwrap();

        // Limit below 64*64 (=4096) allows the 16x16 SVG canvas (256 px) while dropping the oversized embedded raster.
        let tiny_engine = RustImageEngine::new(EngineOptions { max_decode_pixels: 1024 });
        let rendered = svg_decode(&tiny_engine, &svg_path, None).unwrap();
        assert_eq!((rendered.width, rendered.height), (16, 16));
        assert!(rendered.pixels.iter().all(|&b| b == 0), "oversized embedded raster must not render");

        // Generous limit renders the red embedded raster.
        let normal_engine = RustImageEngine::new(EngineOptions::default());
        let rendered_ok = svg_decode(&normal_engine, &svg_path, None).unwrap();
        assert_eq!(&rendered_ok.pixels[..4], &[255, 0, 0, 255]);
    }
}
