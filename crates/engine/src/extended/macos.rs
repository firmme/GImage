use std::ffi::{CString, c_char};
use std::os::unix::ffi::OsStrExt;
use std::path::Path;

use gimage_core::{EngineError, ImageFormat, RgbaImage};

use crate::RustImageEngine;
use crate::codec::Decoded;
use crate::pipeline::fit_edge;

unsafe extern "C" {
    fn gi_image_probe(
        path: *const c_char,
        pdf: bool,
        width: *mut u32,
        height: *mut u32,
        orientation: *mut u16,
        alpha: *mut bool,
    ) -> bool;
    fn gi_image_decode(
        path: *const c_char,
        pdf: bool,
        width: u32,
        height: u32,
        reduced: bool,
        pixels: *mut u8,
    ) -> bool;
    fn gi_image_supports(identifier: *const c_char, camera_raw: bool) -> bool;
}

fn native_path(path: &Path) -> Result<CString, EngineError> {
    CString::new(path.as_os_str().as_bytes())
        .map_err(|error| EngineError::decode(path, error.to_string()))
}

pub fn probe(path: &Path, format: &ImageFormat) -> Result<(u32, u32, u16, bool), EngineError> {
    let name = native_path(path)?;
    let (mut width, mut height, mut orientation, mut alpha) = (0, 0, 1, false);
    // ImageIO only reads metadata and writes to the four output variables.
    if unsafe {
        gi_image_probe(
            name.as_ptr(),
            *format == ImageFormat::Ai,
            &mut width,
            &mut height,
            &mut orientation,
            &mut alpha,
        )
    } {
        Ok((width, height, orientation, alpha))
    } else {
        Err(EngineError::decode(path, "系统解码器无法读取此格式或文件"))
    }
}

pub fn decode(
    engine: &RustImageEngine,
    path: &Path,
    format: &ImageFormat,
    edge: Option<u32>,
) -> Result<Decoded, EngineError> {
    let (source_width, source_height, orientation, _) = probe(path, format)?;
    engine.guard_pixels(path, source_width, source_height)?;
    let (width, height) = fit_edge(source_width, source_height, edge.unwrap_or(u32::MAX));
    let len = usize::try_from(u64::from(width) * u64::from(height) * 4)
        .map_err(|_| EngineError::decode(path, "图像像素缓冲过大"))?;
    let mut pixels = Vec::new();
    pixels
        .try_reserve_exact(len)
        .map_err(|_| EngineError::decode(path, "无法分配图像像素缓冲"))?;
    pixels.resize(len, 0);
    let name = native_path(path)?;
    let reduced = width < source_width || height < source_height;
    // The native context uses exactly width * height * 4 bytes.
    if !unsafe {
        gi_image_decode(
            name.as_ptr(),
            *format == ImageFormat::Ai,
            width,
            height,
            reduced,
            pixels.as_mut_ptr(),
        )
    } {
        return Err(EngineError::decode(path, "系统解码器无法解码此文件"));
    }
    for rgba in pixels.chunks_exact_mut(4) {
        let alpha = u16::from(rgba[3]);
        if alpha > 0 && alpha < 255 {
            for channel in &mut rgba[..3] {
                *channel = ((u16::from(*channel) * 255 + alpha / 2) / alpha).min(255) as u8;
            }
        }
    }
    Ok(Decoded {
        image: RgbaImage::new(width, height, pixels),
        orientation,
    })
}

pub fn available_formats() -> Vec<ImageFormat> {
    [
        (ImageFormat::Heic, c"public.heic"),
        (ImageFormat::Raw, c"public.camera-raw-image"),
        (ImageFormat::Avif, c"public.avif"),
    ]
    .into_iter()
    .filter(|(format, identifier)| unsafe {
        gi_image_supports(identifier.as_ptr(), *format == ImageFormat::Raw)
    })
    .map(|(format, _)| format)
    .collect()
}
