//! Image loading from local paths, decoding, SVG parsing, and resolution sizing.

use std::hash::{Hash, Hasher};
use std::io::{Cursor, Read};
use std::path::{Path, PathBuf};
use std::sync::Arc;

#[cfg(test)]
use gpui::ImageRepeat;
use gpui::{
    DevicePixels, ParsedSvg, Pixels, RenderImage, Size, SvgRenderer, SvgSize,
};
use marklore_core::images::{
    DENSITY_BYTES, DataMime, ImageGrants, ImageSource, ImageWidth, LocalImageError, MAX_IMAGE_PIXELS,
    MAX_LOCAL_IMAGE_BYTES, compute_display_size, compute_svg_display_size, decode_svg_data_uri,
    image_density, resolve_editor_image_source,
};

use crate::images::raster_cache::MAX_GPU_TEXTURE_DIM;
use crate::images::{GRANT_PATH_CHANGED, LocalImage};
use crate::imganim::AnimBudget;

#[derive(Clone)]
pub(super) struct LoadFailure {
    pub reason: String,
    pub path: Option<PathBuf>,
    pub needs_grant: bool,
    /// The app cannot show this kind of picture, so trying again does not help.
    pub unsupported: bool,
}

impl From<String> for LoadFailure {
    fn from(reason: String) -> Self {
        Self { reason, path: None, needs_grant: false, unsupported: false }
    }
}

pub(super) fn image_error(error: LocalImageError) -> String {
    match error {
        LocalImageError::Missing => marklore_core::i18n::t("找不到图片文件，请检查路径或同步状态。").into(),
        LocalImageError::Extension => marklore_core::i18n::t("不支持的图片类型").into(),
        LocalImageError::FileTypeOrSize => marklore_core::i18n::t("图片不是普通文件或超过 64 MB").into(),
        LocalImageError::Io(kind) => marklore_core::i18n::tf!("无法读取图片：{}", std::io::Error::from(kind)),
    }
}

pub(super) enum ImageProblem {
    Remote(String),
    Invalid(&'static str),
}

#[derive(Clone, Copy, PartialEq)]
pub(super) enum ImageMeta {
    Raster { nat_w: u32, nat_h: u32, density: f32 },
    /// Natural size and a hash of the file's bytes (a reparse tells a changed file by it).
    Svg(Size<Pixels>, u64),
}

impl ImageMeta {
    pub(super) fn display_size(self, width: Option<ImageWidth>, column: f32, viewport: f32) -> (f32, f32) {
        match self {
            Self::Raster { nat_w, nat_h, density } => {
                compute_display_size(nat_w, nat_h, density, width, column, viewport)
            }
            Self::Svg(natural, _) => compute_svg_display_size(
                (natural.width.into(), natural.height.into()), width, column, viewport,
            ),
        }
    }
}

pub(super) enum DecodedImage {
    Raster(Arc<RenderImage>),
    Animated(crate::imganim::DecodedGif),
    Svg { tree: Arc<ParsedSvg>, natural: Size<Pixels> },
}

#[derive(Clone, Copy)]
pub(super) enum PaintSource {
    Raster,
    Svg(Size<Pixels>),
}

#[derive(Clone, Copy, Debug)]
pub(super) enum DecodeTarget {
    Display {
        explicit_width: Option<ImageWidth>,
        col_w: f32,
        viewport_h: f32,
        scale: f32,
    },
    DeviceDim(u32),
}

pub(super) fn target_decode_max_dim(nat_w: u32, nat_h: u32, density: f32, target: DecodeTarget) -> u32 {
    match target {
        DecodeTarget::DeviceDim(dim) => dim.clamp(1, MAX_GPU_TEXTURE_DIM),
        DecodeTarget::Display { explicit_width, col_w, viewport_h, scale } => {
            let (disp_w, disp_h) = compute_display_size(
                nat_w,
                nat_h,
                density,
                explicit_width,
                col_w.max(1.0),
                viewport_h,
            );
            let s = scale.max(1.0);
            let dev_w = (disp_w * s).ceil().max(1.0);
            let dev_h = (disp_h * s).ceil().max(1.0);
            let needed_from_w = if nat_w >= nat_h {
                dev_w
            } else {
                (dev_w * (nat_h as f32 / nat_w.max(1) as f32)).ceil()
            };
            let needed_from_h = if nat_h >= nat_w {
                dev_h
            } else {
                (dev_h * (nat_w as f32 / nat_h.max(1) as f32)).ceil()
            };
            let desired = dev_w.max(dev_h).max(needed_from_w).max(needed_from_h);
            (desired as u32).clamp(1, MAX_GPU_TEXTURE_DIM)
        }
    }
}

pub(super) fn capped_device_size(pixels: Size<DevicePixels>) -> (i32, i32) {
    let cap = MAX_GPU_TEXTURE_DIM as i32;
    let mut w = pixels.width.0.max(1);
    let mut h = pixels.height.0.max(1);
    let max_side = w.max(h);
    if max_side > cap {
        let s = cap as f32 / max_side as f32;
        w = (w as f32 * s).round().max(1.0) as i32;
        h = (h as f32 * s).round().max(1.0) as i32;
    }
    (w, h)
}

pub(super) fn raster_want_dims(pixels: Size<DevicePixels>, nat_w: u32, nat_h: u32) -> (i32, i32, u32) {
    let (cap_w, cap_h) = capped_device_size(pixels);
    let want_w = cap_w.min(nat_w.min(MAX_GPU_TEXTURE_DIM) as i32).max(1);
    let want_h = cap_h.min(nat_h.min(MAX_GPU_TEXTURE_DIM) as i32).max(1);
    let want_max = (want_w as u32).max(want_h as u32).clamp(1, MAX_GPU_TEXTURE_DIM);
    (want_w, want_h, want_max)
}

pub(super) fn svg_variant_size(natural: Size<Pixels>, pixels: Size<DevicePixels>) -> (i32, i32) {
    let cap = MAX_GPU_TEXTURE_DIM as i32;
    let mut width = pixels.width.0.max(1);
    let mut height = (width as f32 * (natural.height / natural.width)).round().max(1.0) as i32;
    let max_side = width.max(height);
    if max_side > cap {
        let s = cap as f32 / max_side as f32;
        width = (width as f32 * s).round().max(1.0) as i32;
        height = (height as f32 * s).round().max(1.0) as i32;
    }
    (width, height)
}

fn decode_error() -> String {
    marklore_core::i18n::t("图片解码失败，请检查文件内容或同步状态。").to_string()
}

pub(super) async fn load_local(
    source: &LocalImage,
    grants: &ImageGrants,
    renderer: SvgRenderer,
    target: DecodeTarget,
    anim_budget: Arc<AnimBudget>,
) -> Result<(DecodedImage, ImageMeta, u32), LoadFailure> {
    enum ReadOutcome {
        Svg(Result<(DecodedImage, ImageMeta, u32), String>),
        Raster(Vec<u8>),
    }
    let info = source.info(grants).map_err(|error| LoadFailure {
        reason: image_error(error),
        path: Some(source.path.canonicalize().unwrap_or_else(|_| source.path.clone())),
        needs_grant: false,
        unsupported: false,
    })?;
    let failure = |reason, needs_grant| LoadFailure {
        reason,
        path: Some(info.path.clone()),
        needs_grant,
        unsupported: false,
    };
    if !info.authorized {
        return Err(failure(marklore_core::i18n::t("图片位于当前授权目录之外。").into(), true));
    }
    let read_outcome = {
        let _mem = crate::memprof::scope(crate::memprof::TAG_IMAGES);
        let file = std::fs::File::open(&info.path)
            .map_err(|error| failure(image_error(error.into()), false))?;
        let meta = file.metadata().map_err(|error| failure(image_error(error.into()), false))?;
        if !meta.is_file() || meta.len() > MAX_LOCAL_IMAGE_BYTES {
            return Err(failure(image_error(LocalImageError::FileTypeOrSize), false));
        }
        if marklore_core::paths::opened_path(&file).ok().as_ref() != Some(&info.path) {
            return Err(failure(marklore_core::i18n::t(GRANT_PATH_CHANGED).into(), false));
        }
        let mut bytes = Vec::with_capacity(meta.len() as usize);
        file.take(MAX_LOCAL_IMAGE_BYTES + 1).read_to_end(&mut bytes)
            .map_err(|error| failure(image_error(error.into()), false))?;
        if bytes.len() as u64 > MAX_LOCAL_IMAGE_BYTES {
            return Err(failure(image_error(LocalImageError::FileTypeOrSize), false));
        }
        if info.path.extension().is_some_and(|ext| ext.eq_ignore_ascii_case("svg")) {
            ReadOutcome::Svg(svg_content(&renderer, &bytes, true).map(|(c, m)| (c, m, 0)))
        } else {
            ReadOutcome::Raster(bytes)
        }
    };
    let decoded = match read_outcome {
        ReadOutcome::Svg(res) => res,
        ReadOutcome::Raster(bytes) => {
            decode_local_raster_with_budget(renderer, bytes, target, anim_budget).await
        }
    };
    decoded.map_err(|reason| {
        // No decoder for AVIF is built in.
        if info.path.extension().is_some_and(|ext| ext.eq_ignore_ascii_case("avif")) {
            LoadFailure { unsupported: true, ..failure(image_error(LocalImageError::Extension), false) }
        } else {
            failure(reason, false)
        }
    })
}

/// Decodes the picture the data URI `src` holds.
pub(super) async fn load_data(
    src: &str,
    renderer: &SvgRenderer,
    target: DecodeTarget,
    anim_budget: Arc<AnimBudget>,
) -> Result<(DecodedImage, ImageMeta, u32), String> {
    let resolved = {
        let _mem = crate::memprof::scope(crate::memprof::TAG_IMAGES);
        if let Some(svg) = decode_svg_data_uri(src) {
            return svg_content(renderer, &svg?, false).map(|(content, meta)| (content, meta, 0));
        }
        match resolve_editor_image_source(Path::new(""), src) {
            ImageSource::DataUri { mime, bytes } => {
                let format = match mime {
                    DataMime::Png => image::ImageFormat::Png,
                    DataMime::Jpeg => image::ImageFormat::Jpeg,
                    DataMime::Gif => image::ImageFormat::Gif,
                    DataMime::Webp => image::ImageFormat::WebP,
                };
                Ok((format, bytes))
            }
            ImageSource::Invalid { reason } => Err(reason.into()),
            ImageSource::Local(_) | ImageSource::RemoteDisabled { .. } => Err(decode_error()),
        }
    }?;
    decode_raster_bytes(resolved.0, resolved.1, target, anim_budget).await
}

/// A shown image whose file changed, read again: what takes its place.
pub(super) struct Reread {
    pub image: DecodedImage,
    pub meta: ImageMeta,
    pub max_dim: u32,
    /// The bitmaps its rows draw next, or for another size ones to show until those are drawn.
    pub bitmaps: Vec<((i32, i32), Arc<RenderImage>)>,
}

/// Compares what was read with the picture shown (`old` for one of pixels,
/// `old_anim_bytes` for an animated GIF) and draws it at `sizes`. `None` when both are the same picture.
pub(super) fn reread(
    old: Option<&RenderImage>,
    old_anim_bytes: Option<&[u8]>,
    old_meta: ImageMeta,
    (image, meta, max_dim): (DecodedImage, ImageMeta, u32),
    mut sizes: Vec<(i32, i32)>,
    renderer: &SvgRenderer,
) -> Option<Reread> {
    if let DecodedImage::Animated(ref gif) = image {
        if old_meta == meta && old_anim_bytes == Some(gif.raw_bytes.as_ref()) {
            return None;
        }
        return Some(Reread { image, meta, max_dim, bitmaps: Vec::new() });
    }
    let same_frames = |new: &RenderImage| {
        old.is_some_and(|old| {
            old.frame_count() == new.frame_count()
                && (0..new.frame_count())
                    .all(|i| old.size(i) == new.size(i) && old.delay(i) == new.delay(i) && old.as_bytes(i) == new.as_bytes(i))
        })
    };
    let same_size = match (old_meta, meta) {
        (ImageMeta::Svg(old, _), ImageMeta::Svg(new, _)) => old == new,
        _ => old_meta == meta,
    };
    if old_meta == meta
        && match &image {
            DecodedImage::Raster(new) => same_frames(new),
            DecodedImage::Animated(_) => unreachable!(),
            DecodedImage::Svg { .. } => true,
        }
    {
        return None;
    }
    if !same_size {
        match &image {
            DecodedImage::Raster(new) => {
                let (new, old) = (new.size(0), old.map(|old| old.size(0)));
                if sizes.is_empty() {
                    sizes.extend(old.map(|old| (old.width.0, old.height.0)));
                }
                sizes.retain(|(width, _)| *width < new.width.0);
                for (width, height) in &mut sizes {
                    let ratio = new.height.0 as f32 / new.width.0 as f32;
                    *height = (*width as f32 * ratio).round().max(1.0) as i32;
                }
            }
            DecodedImage::Animated(_) => unreachable!(),
            DecodedImage::Svg { natural, .. } => {
                for size in &mut sizes {
                    *size = svg_variant_size(*natural, gpui::size(DevicePixels(size.0), DevicePixels(size.1)));
                }
            }
        }
        sizes.sort_unstable();
        sizes.dedup();
    }
    let draw = |(width, height): (i32, i32)| match &image {
        DecodedImage::Raster(image) => downsample(image, width as u32, height as u32),
        DecodedImage::Animated(_) => unreachable!(),
        DecodedImage::Svg { tree, .. } => {
            let pixels = gpui::size(DevicePixels(width), DevicePixels(height));
            renderer.render_parsed(tree, SvgSize::ExactSize(pixels)).ok()
        }
    };
    let bitmaps = sizes.into_iter().filter_map(|size| Some((size, draw(size)?))).collect();
    Some(Reread { image, meta, max_dim, bitmaps })
}

#[cfg(test)]
pub(super) async fn decode_local_raster(
    renderer: SvgRenderer,
    bytes: Vec<u8>,
    target: DecodeTarget,
    decoded_budget: usize,
) -> Result<(DecodedImage, ImageMeta, u32), String> {
    decode_local_raster_with_budget(renderer, bytes, target, AnimBudget::new(decoded_budget)).await
}

pub(super) async fn decode_local_raster_with_budget(
    renderer: SvgRenderer,
    bytes: Vec<u8>,
    target: DecodeTarget,
    anim_budget: Arc<AnimBudget>,
) -> Result<(DecodedImage, ImageMeta, u32), String> {
    let format = {
        let _mem = crate::memprof::scope(crate::memprof::TAG_IMAGES);
        let Ok(format) = image::guess_format(&bytes) else {
            return svg_content(&renderer, &bytes, true).map(|(c, m)| (c, m, 0));
        };
        format
    };
    decode_raster_bytes(format, bytes, target, anim_budget).await
}

#[cfg(test)]
pub(super) fn parse_gif_repeat(bytes: &[u8]) -> ImageRepeat {
    crate::imganim::parse_gif_header(bytes).map_or(ImageRepeat::Finite(1), |h| h.repeat)
}

/// Proportional scale-down to fit within `max_dim` on the longest side.
/// Returns `(out_w, out_h, decoded_max_dim)` where `u32::MAX` means native size.
pub(crate) fn scaled_dimensions(nat_w: u32, nat_h: u32, max_dim: u32) -> (u32, u32, u32) {
    if max_dim > 0 && (nat_w > max_dim || nat_h > max_dim) {
        let scale = max_dim as f32 / nat_w.max(nat_h) as f32;
        let tw = (nat_w as f32 * scale).round().max(1.0) as u32;
        let th = (nat_h as f32 * scale).round().max(1.0) as u32;
        (tw, th, max_dim)
    } else {
        (nat_w, nat_h, u32::MAX)
    }
}

pub(crate) async fn decode_gif_initial(
    bytes: Vec<u8>,
    target: DecodeTarget,
    anim_budget: Arc<AnimBudget>,
    pool: crate::imganim::DecoderPool,
) -> Result<(DecodedImage, ImageMeta, u32), String> {
    let (density, header, nat_w, nat_h, out_w, out_h, decoded_max_dim, max_alloc) = {
        let _mem = crate::memprof::scope(crate::memprof::TAG_IMAGES);
        let density = image_density(&bytes[..bytes.len().min(DENSITY_BYTES)]);
        let header = crate::imganim::parse_gif_header(&bytes).ok_or_else(decode_error)?;
        let (nat_w, nat_h) = (header.width, header.height);
        if nat_w == 0
            || nat_h == 0
            || nat_w > MAX_GPU_TEXTURE_DIM
            || nat_h > MAX_GPU_TEXTURE_DIM
            || u64::from(nat_w) * u64::from(nat_h) > MAX_IMAGE_PIXELS
            || header.timeline.is_empty()
        {
            return Err(decode_error());
        }
        let max_dim = target_decode_max_dim(nat_w, nat_h, density, target);
        let (out_w, out_h, decoded_max_dim) = scaled_dimensions(nat_w, nat_h, max_dim);
        let frame_bytes = (out_w as usize).saturating_mul(out_h as usize).saturating_mul(4);
        let decoded_budget = anim_budget.budget();
        if frame_bytes > decoded_budget {
            return Err(decode_error());
        }
        let max_alloc = u64::from(nat_w)
            .saturating_mul(u64::from(nat_h))
            .saturating_mul(4)
            .saturating_mul(3)
            .max(decoded_budget as u64)
            .min(MAX_IMAGE_PIXELS * 4);
        (density, header, nat_w, nat_h, out_w, out_h, decoded_max_dim, max_alloc)
    };

    let gif = crate::imganim::DecodedGif::open_with_pool(
        bytes.into(), out_w, out_h, max_alloc, header, anim_budget, pool,
    ).await.ok_or_else(decode_error)?;
    if gif.timeline.len() == 1 {
        return raster_content_with_natural(gif.frame0, nat_w, nat_h, density, decoded_max_dim);
    }
    let meta = ImageMeta::Raster { nat_w, nat_h, density };
    Ok((DecodedImage::Animated(gif), meta, decoded_max_dim))
}

async fn decode_raster_bytes(
    format: image::ImageFormat,
    bytes: Vec<u8>,
    target: DecodeTarget,
    anim_budget: Arc<AnimBudget>,
) -> Result<(DecodedImage, ImageMeta, u32), String> {
    if format == image::ImageFormat::Gif {
        let pool = crate::imganim::DecoderPool::global().ok_or_else(decode_error)?;
        return decode_gif_initial(bytes, target, anim_budget, pool).await;
    }
    let _mem = crate::memprof::scope(crate::memprof::TAG_IMAGES);
    let density = image_density(&bytes[..bytes.len().min(DENSITY_BYTES)]);
    if format == image::ImageFormat::WebP {
        let mut decoder = image::codecs::webp::WebPDecoder::new(Cursor::new(bytes))
            .map_err(|_| decode_error())?;
        // An animated one shows its first frame. Only it takes a background.
        let _ = decoder.set_background_color(image::Rgba([0, 0, 0, 0]));
        return decode_still(decoder, density, target);
    }
    let decoder = image::ImageReader::with_format(Cursor::new(bytes), format)
        .into_decoder()
        .map_err(|_| decode_error())?;
    decode_still(decoder, density, target)
}

fn decode_still(
    mut decoder: impl image::ImageDecoder,
    density: f32,
    target: DecodeTarget,
) -> Result<(DecodedImage, ImageMeta, u32), String> {
    let _mem = crate::memprof::scope(crate::memprof::TAG_IMAGES);
    // The header gives the size, before anything is allocated for the pixels.
    let (width, height) = decoder.dimensions();
    if u64::from(width) * u64::from(height) > MAX_IMAGE_PIXELS || decoder.total_bytes() > MAX_IMAGE_PIXELS * 4 {
        return Err(marklore_core::i18n::t("图片像素太多，无法显示").to_string());
    }
    let orientation = decoder.orientation().map_err(|_| decode_error())?;
    let mut decoded = image::DynamicImage::from_decoder(decoder).map_err(|_| decode_error())?;
    decoded.apply_orientation(orientation);
    let (nat_w, nat_h) = (decoded.width(), decoded.height());
    if nat_w == 0 || nat_h == 0 {
        return Err(decode_error());
    }
    let mut pixels = decoded.into_rgba8();
    for pixel in pixels.chunks_exact_mut(4) {
        pixel.swap(0, 2);
    }
    let max_dim = target_decode_max_dim(nat_w, nat_h, density, target);
    let (tw, th, decoded_max_dim) = scaled_dimensions(nat_w, nat_h, max_dim);
    let final_img = if tw != nat_w || th != nat_h {
        let scaled = resize_bgra_u8(&pixels, nat_w, nat_h, tw, th).ok_or_else(decode_error)?;
        drop(pixels);
        Arc::new(RenderImage::new(vec![image::Frame::new(scaled)]))
    } else {
        Arc::new(RenderImage::new(vec![image::Frame::new(pixels)]))
    };
    raster_content_with_natural(final_img, nat_w, nat_h, density, decoded_max_dim)
}

fn raster_content_with_natural(
    image: Arc<RenderImage>,
    nat_w: u32,
    nat_h: u32,
    density: f32,
    decoded_max_dim: u32,
) -> Result<(DecodedImage, ImageMeta, u32), String> {
    if image.frame_count() == 0 {
        return Err(decode_error());
    }
    let size = image.size(0);
    if size.width.0 <= 0 || size.height.0 <= 0 || nat_w == 0 || nat_h == 0 {
        return Err(decode_error());
    }
    let meta = ImageMeta::Raster { nat_w, nat_h, density };
    Ok((DecodedImage::Raster(image), meta, decoded_max_dim))
}

pub(super) fn svg_content(
    renderer: &SvgRenderer,
    bytes: &[u8],
    local: bool,
) -> Result<(DecodedImage, ImageMeta), String> {
    let svg = if local {
        renderer.parse_svg_without_file_images(bytes)
    } else {
        renderer.parse_svg(bytes)
    }.map_err(|_| decode_error())?;
    let natural = svg.size();
    let mut digest = std::collections::hash_map::DefaultHasher::new();
    bytes.hash(&mut digest);
    Ok((DecodedImage::Svg { tree: Arc::new(svg), natural }, ImageMeta::Svg(natural, digest.finish())))
}

pub(super) fn estimate_render_bytes(image: &RenderImage) -> usize {
    let mut total = 0usize;
    for i in 0..image.frame_count() {
        let s = image.size(i);
        total += (s.width.0.max(0) as usize)
            .saturating_mul(s.height.0.max(0) as usize)
            .saturating_mul(4);
    }
    total
}

pub(super) fn needs_downsampling(natural: Size<DevicePixels>, drawn: Size<DevicePixels>) -> bool {
    drawn.width.0 > 0
        && drawn.height.0 > 0
        && drawn.width.0.saturating_mul(2) < natural.width.0
        && drawn.height.0.saturating_mul(2) < natural.height.0
}

pub(crate) fn resize_bgra_u8(
    bytes: &[u8],
    src_w: u32,
    src_h: u32,
    dst_w: u32,
    dst_h: u32,
) -> Option<image::RgbaImage> {
    use fast_image_resize::images::{Image, ImageRef};
    use fast_image_resize::{FilterType, PixelType, ResizeAlg, ResizeOptions, Resizer};

    // GPUI uses straight BGRA; `use_alpha` filters it premultiplied, so
    // transparent edges do not bleed hidden colors.
    let options = ResizeOptions::new()
        .resize_alg(ResizeAlg::Convolution(FilterType::Lanczos3))
        .use_alpha(true);
    let source = ImageRef::new(src_w, src_h, bytes, PixelType::U8x4).ok()?;
    let mut resized = Image::new(dst_w, dst_h, PixelType::U8x4);
    Resizer::new().resize(&source, &mut resized, &options).ok()?;
    image::RgbaImage::from_raw(dst_w, dst_h, resized.into_vec())
}

pub(super) fn downsample(image: &RenderImage, width: u32, height: u32) -> Option<Arc<RenderImage>> {
    let mut frames = Vec::with_capacity(image.frame_count());
    for index in 0..image.frame_count() {
        let natural = image.size(index);
        let bytes = image.as_bytes(index)?;
        let buffer = resize_bgra_u8(
            bytes,
            natural.width.0 as u32,
            natural.height.0 as u32,
            width,
            height,
        )?;
        frames.push(image::Frame::from_parts(buffer, 0, 0, image.delay(index)));
    }
    Some(Arc::new(RenderImage::new(frames)))
}
