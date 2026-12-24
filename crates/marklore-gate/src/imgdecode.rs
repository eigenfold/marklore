//! Image loading from local paths, decoding, SVG parsing, and resolution sizing.

use std::hash::{Hash, Hasher};
use std::io::Read;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

#[cfg_attr(feature = "fast", allow(unused_imports))]
use gpui::{
    DevicePixels, Image, ImageFormat, ImageRepeat, ParsedSvg, Pixels, RenderImage, Size,
    SvgRenderer, SvgSize, normalize_gif_delay, px,
};
use marklore_core::images::{
    DENSITY_BYTES, ImageGrants, ImageWidth, LocalImageError, MAX_LOCAL_IMAGE_BYTES,
    compute_display_size, compute_svg_display_size, image_density,
};

use crate::images::raster_cache::MAX_GPU_TEXTURE_DIM;
use crate::images::{GRANT_PATH_CHANGED, LocalImage};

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

#[derive(Clone)]
pub(super) struct GifAnimInfo {
    pub delays: Arc<[Duration]>,
    pub repeat: ImageRepeat,
}

#[derive(Clone)]
pub(super) enum ImageContent {
    Raster(Arc<RenderImage>, Option<GifAnimInfo>),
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

pub(super) fn load_local(
    source: &LocalImage,
    grants: &ImageGrants,
    renderer: SvgRenderer,
    target: DecodeTarget,
    decoded_budget: usize,
) -> Result<(ImageContent, ImageMeta, u32), LoadFailure> {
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
    let file = std::fs::File::open(&info.path)
        .map_err(|error| failure(image_error(error.into()), false))?;
    let meta = file.metadata().map_err(|error| failure(image_error(error.into()), false))?;
    if !meta.is_file() || meta.len() > MAX_LOCAL_IMAGE_BYTES {
        return Err(failure(image_error(LocalImageError::FileTypeOrSize), false));
    }
    if opened_image_path(&file, &info.path).ok().as_ref() != Some(&info.path) {
        return Err(failure(marklore_core::i18n::t(GRANT_PATH_CHANGED).into(), false));
    }
    let mut bytes = Vec::with_capacity(meta.len() as usize);
    file.take(MAX_LOCAL_IMAGE_BYTES + 1).read_to_end(&mut bytes)
        .map_err(|error| failure(image_error(error.into()), false))?;
    if bytes.len() as u64 > MAX_LOCAL_IMAGE_BYTES {
        return Err(failure(image_error(LocalImageError::FileTypeOrSize), false));
    }
    let decoded = if info.path.extension().is_some_and(|ext| ext.eq_ignore_ascii_case("svg")) {
        svg_content(&renderer, &bytes, true).map(|(c, m)| (c, m, 0))
    } else {
        decode_local_raster(renderer, bytes, target, decoded_budget)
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

/// A shown image whose file changed, read again: what takes its place.
pub(super) struct Reread {
    pub image: ImageContent,
    pub meta: ImageMeta,
    pub max_dim: u32,
    /// The bitmaps its rows draw next, or for another size ones to show until those are drawn.
    pub bitmaps: Vec<((i32, i32), Arc<RenderImage>)>,
}

/// Compares what was read with the picture shown (`old` for one of pixels) and
/// draws it at `sizes`. `None` when both are the same picture.
pub(super) fn reread(
    old: Option<&RenderImage>,
    old_meta: ImageMeta,
    (image, meta, max_dim): (ImageContent, ImageMeta, u32),
    mut sizes: Vec<(i32, i32)>,
    renderer: &SvgRenderer,
) -> Option<Reread> {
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
            ImageContent::Raster(new, _) => same_frames(new),
            ImageContent::Svg { .. } => true,
        }
    {
        return None;
    }
    if !same_size {
        match &image {
            ImageContent::Raster(new, _) => {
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
            ImageContent::Svg { natural, .. } => {
                for size in &mut sizes {
                    *size = svg_variant_size(*natural, gpui::size(DevicePixels(size.0), DevicePixels(size.1)));
                }
            }
        }
        sizes.sort_unstable();
        sizes.dedup();
    }
    let draw = |(width, height): (i32, i32)| match &image {
        ImageContent::Raster(image, _) => downsample(image, width as u32, height as u32),
        ImageContent::Svg { tree, .. } => {
            let pixels = gpui::size(DevicePixels(width), DevicePixels(height));
            renderer.render_parsed(tree, SvgSize::ExactSize(pixels)).ok()
        }
    };
    let bitmaps = sizes.into_iter().filter_map(|size| Some((size, draw(size)?))).collect();
    Some(Reread { image, meta, max_dim, bitmaps })
}

// Verify the opened handle before reading, in case an ancestor or the file
// was swapped for a symlink after canonicalization.
#[cfg(target_os = "linux")]
fn opened_image_path(file: &std::fs::File, _: &std::path::Path) -> std::io::Result<PathBuf> {
    use std::os::fd::AsRawFd;
    std::fs::read_link(format!("/proc/self/fd/{}", file.as_raw_fd()))
}

#[cfg(windows)]
fn opened_image_path(file: &std::fs::File, _: &std::path::Path) -> std::io::Result<PathBuf> {
    use std::os::windows::{ffi::OsStringExt, io::AsRawHandle};
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetFinalPathNameByHandleW(
            file: std::os::windows::io::RawHandle, path: *mut u16, len: u32, flags: u32,
        ) -> u32;
    }
    let mut path = vec![0; 512];
    loop {
        // The borrowed handle stays valid, and the buffer has the reported
        // capacity in UTF-16 code units. Zero flags match std canonicalize.
        let len = unsafe {
            GetFinalPathNameByHandleW(file.as_raw_handle(), path.as_mut_ptr(), path.len() as u32, 0)
        } as usize;
        if len == 0 {
            return Err(std::io::Error::last_os_error());
        }
        if len < path.len() {
            return Ok(std::ffi::OsString::from_wide(&path[..len]).into());
        }
        path.resize(len + 1, 0);
    }
}

#[cfg(not(any(target_os = "linux", windows)))]
fn opened_image_path(_: &std::fs::File, path: &std::path::Path) -> std::io::Result<PathBuf> {
    path.canonicalize()
}

pub(super) fn decode_local_raster(
    renderer: SvgRenderer,
    bytes: Vec<u8>,
    target: DecodeTarget,
    decoded_budget: usize,
) -> Result<(ImageContent, ImageMeta, u32), String> {
    let Ok(format) = image::guess_format(&bytes) else {
        return svg_content(&renderer, &bytes, true).map(|(c, m)| (c, m, 0));
    };
    decode_raster_bytes(renderer, format, bytes, target, decoded_budget)
}

pub(super) fn parse_gif_repeat(bytes: &[u8]) -> ImageRepeat {
    if bytes.len() < 13 || (!bytes.starts_with(b"GIF87a") && !bytes.starts_with(b"GIF89a")) {
        return ImageRepeat::Finite(1);
    }
    let packed = bytes[10];
    let mut pos = 13usize;
    if packed & 0x80 != 0 {
        pos = pos.saturating_add(3usize << ((packed & 0x07) + 1));
    }
    let skip_sub_blocks = |mut p: usize| -> usize {
        while p < bytes.len() {
            let n = bytes[p] as usize;
            p += 1;
            if n == 0 {
                return p;
            }
            if p + n > bytes.len() {
                return bytes.len();
            }
            p += n;
        }
        bytes.len()
    };
    while pos < bytes.len() {
        match bytes[pos] {
            0x3B => break,
            0x21 => {
                pos += 1;
                if pos >= bytes.len() {
                    break;
                }
                let label = bytes[pos];
                pos += 1;
                if label == 0xFF
                    && pos + 12 <= bytes.len()
                    && bytes[pos] == 11
                    && (&bytes[pos + 1..pos + 12] == b"NETSCAPE2.0"
                        || &bytes[pos + 1..pos + 12] == b"ANIMEXTS1.0")
                {
                    pos += 12;
                    let mut first = true;
                    while pos < bytes.len() {
                        let sub_len = bytes[pos] as usize;
                        pos += 1;
                        if sub_len == 0 || pos + sub_len > bytes.len() {
                            break;
                        }
                        if first && sub_len >= 3 && bytes[pos] == 1 {
                            let count = u16::from_le_bytes([bytes[pos + 1], bytes[pos + 2]]);
                            return if count == 0 {
                                ImageRepeat::Infinite
                            } else {
                                ImageRepeat::Finite(u32::from(count) + 1)
                            };
                        }
                        first = false;
                        pos += sub_len;
                    }
                } else {
                    pos = skip_sub_blocks(pos);
                }
            }
            0x2C => {
                if pos + 10 > bytes.len() {
                    break;
                }
                let local_packed = bytes[pos + 9];
                pos += 10;
                if local_packed & 0x80 != 0 {
                    pos = pos.saturating_add(3usize << ((local_packed & 0x07) + 1));
                }
                if pos >= bytes.len() {
                    break;
                }
                pos = skip_sub_blocks(pos + 1);
            }
            _ => break,
        }
    }
    ImageRepeat::Finite(1)
}

pub(super) fn first_frame_only(image: &RenderImage) -> Option<Arc<RenderImage>> {
    let sz = image.size(0);
    let bytes = image.as_bytes(0)?;
    let buf = image::RgbaImage::from_raw(sz.width.0 as u32, sz.height.0 as u32, bytes.to_vec())?;
    Some(Arc::new(RenderImage::new(vec![image::Frame::from_parts(
        buf,
        0,
        0,
        image.delay(0),
    )])))
}

fn finalize_decoded_frames(
    image: Arc<RenderImage>,
    anim: Option<GifAnimInfo>,
    density: f32,
    target: DecodeTarget,
) -> Result<(ImageContent, ImageMeta, u32), String> {
    if image.frame_count() == 0 {
        return Err(decode_error());
    }
    let sz = image.size(0);
    let (nat_w, nat_h) = (sz.width.0.max(0) as u32, sz.height.0.max(0) as u32);
    if nat_w == 0 || nat_h == 0 {
        return Err(decode_error());
    }
    let max_dim = target_decode_max_dim(nat_w, nat_h, density, target);
    if max_dim > 0 && (nat_w > max_dim || nat_h > max_dim) {
        let scale = max_dim as f32 / nat_w.max(nat_h) as f32;
        let tw = (nat_w as f32 * scale).round().max(1.0) as u32;
        let th = (nat_h as f32 * scale).round().max(1.0) as u32;
        if let Some(resized) = downsample(&image, tw, th) {
            return raster_content_with_natural(resized, anim, nat_w, nat_h, density, max_dim);
        }
        if nat_w > MAX_GPU_TEXTURE_DIM || nat_h > MAX_GPU_TEXTURE_DIM {
            return Err(decode_error());
        }
    }
    raster_content_with_natural(image, anim, nat_w, nat_h, density, u32::MAX)
}

const MAX_GIF_FRAMES: usize = 512;

fn decode_gif_within_budget(
    bytes: &[u8],
    target: DecodeTarget,
    decoded_budget: usize,
) -> Result<(ImageContent, ImageMeta, u32), String> {
    use image::{AnimationDecoder as _, ImageDecoder as _};

    let density = image_density(&bytes[..bytes.len().min(DENSITY_BYTES)]);
    let repeat = parse_gif_repeat(bytes);
    let mut decoder = image::codecs::gif::GifDecoder::new(std::io::Cursor::new(bytes))
        .map_err(|_| decode_error())?;
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(MAX_GPU_TEXTURE_DIM);
    limits.max_image_height = Some(MAX_GPU_TEXTURE_DIM);
    limits.max_alloc = Some(decoded_budget as u64);
    decoder.set_limits(limits).map_err(|_| decode_error())?;

    let mut frames = Vec::new();
    let mut delays = Vec::new();
    let mut total_bytes = 0usize;
    let mut hold_last = false;
    for frame in decoder.into_frames() {
        if frames.len() >= MAX_GIF_FRAMES {
            hold_last = true;
            break;
        }
        let Ok(mut frame) = frame else {
            hold_last = true;
            break;
        };
        for pixel in frame.buffer_mut().chunks_exact_mut(4) {
            pixel.swap(0, 2);
        }
        let (fw, fh) = frame.buffer().dimensions();
        let frame_bytes = (fw as usize).saturating_mul(fh as usize).saturating_mul(4);
        if frames.is_empty() {
            if frame_bytes > decoded_budget {
                return Err(decode_error());
            }
        } else if total_bytes.saturating_add(frame_bytes) > decoded_budget {
            frames.truncate(1);
            delays.clear();
            break;
        }
        total_bytes = total_bytes.saturating_add(frame_bytes);
        delays.push(normalize_gif_delay(Duration::from(frame.delay())));
        frames.push(frame);
    }
    let image = Arc::new(RenderImage::new(frames));
    let repeat = if hold_last { ImageRepeat::Finite(1) } else { repeat };
    let anim = (image.frame_count() > 1).then(|| GifAnimInfo {
        delays: Arc::from(delays),
        repeat,
    });
    finalize_decoded_frames(image, anim, density, target)
}

pub(super) fn decode_raster_bytes(
    renderer: SvgRenderer,
    format: image::ImageFormat,
    bytes: Vec<u8>,
    target: DecodeTarget,
    decoded_budget: usize,
) -> Result<(ImageContent, ImageMeta, u32), String> {
    if format == image::ImageFormat::Gif {
        return decode_gif_within_budget(&bytes, target, decoded_budget);
    }
    let density = image_density(&bytes[..bytes.len().min(DENSITY_BYTES)]);
    if format == image::ImageFormat::WebP {
        let mut image = Image::from_bytes(ImageFormat::Webp, bytes)
            .to_image_data(renderer)
            .map_err(|_| decode_error())?;
        if image.frame_count() > 1 && estimate_render_bytes(&image) > decoded_budget {
            image = first_frame_only(&image).ok_or_else(decode_error)?;
        }
        return finalize_decoded_frames(image, None, density, target);
    }

    use image::ImageDecoder as _;
    let mut decoder = image::ImageReader::with_format(std::io::Cursor::new(&bytes), format)
        .into_decoder()
        .map_err(|_| decode_error())?;
    let orientation = decoder.orientation().map_err(|_| decode_error())?;
    let mut decoded = image::DynamicImage::from_decoder(decoder).map_err(|_| decode_error())?;
    drop(bytes);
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
    let (final_img, decoded_max_dim) = if max_dim > 0 && (nat_w > max_dim || nat_h > max_dim) {
        let scale = max_dim as f32 / nat_w.max(nat_h) as f32;
        let tw = (nat_w as f32 * scale).round().max(1.0) as u32;
        let th = (nat_h as f32 * scale).round().max(1.0) as u32;
        let scaled = resize_bgra_u8(&pixels, nat_w, nat_h, tw, th).ok_or_else(decode_error)?;
        drop(pixels);
        (Arc::new(RenderImage::new(vec![image::Frame::new(scaled)])), max_dim)
    } else {
        (Arc::new(RenderImage::new(vec![image::Frame::new(pixels)])), u32::MAX)
    };
    raster_content_with_natural(final_img, None, nat_w, nat_h, density, decoded_max_dim)
}

fn raster_content_with_natural(
    image: Arc<RenderImage>,
    anim: Option<GifAnimInfo>,
    nat_w: u32,
    nat_h: u32,
    density: f32,
    decoded_max_dim: u32,
) -> Result<(ImageContent, ImageMeta, u32), String> {
    if image.frame_count() == 0 {
        return Err(decode_error());
    }
    let size = image.size(0);
    if size.width.0 <= 0 || size.height.0 <= 0 || nat_w == 0 || nat_h == 0 {
        return Err(decode_error());
    }
    let meta = ImageMeta::Raster { nat_w, nat_h, density };
    Ok((ImageContent::Raster(image, anim), meta, decoded_max_dim))
}

pub(super) fn svg_content(
    renderer: &SvgRenderer,
    bytes: &[u8],
    local: bool,
) -> Result<(ImageContent, ImageMeta), String> {
    #[cfg(feature = "fast")]
    let svg = if local {
        renderer.parse_svg_without_file_images(bytes)
    } else {
        renderer.parse_svg(bytes)
    }.map_err(|_| decode_error())?;
    #[cfg(not(feature = "fast"))]
    let svg = {
        // The control renderer has no configurable href resolver. Check the
        // same SVG with file loading disabled before handing it to that renderer.
        if local {
            use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
            let external = AtomicBool::new(false);
            let options = usvg::Options {
                image_href_resolver: usvg::ImageHrefResolver {
                    resolve_string: Box::new(|_, _| {
                        external.store(true, Relaxed);
                        None
                    }),
                    ..Default::default()
                },
                ..Default::default()
            };
            usvg::Tree::from_data(bytes, &options).map_err(|_| decode_error())?;
            if external.load(Relaxed) {
                return Err(decode_error());
            }
        }
        renderer.parse_svg(bytes).map_err(|_| decode_error())?
    };
    #[cfg(feature = "fast")]
    let natural = svg.size();
    // The unvendored control renderer exposes the parsed tree but not its size.
    #[cfg(not(feature = "fast"))]
    let natural = renderer.render_parsed(&svg, SvgSize::ScaleFactor(1.0))
        .map_err(|_| decode_error())?.size(0).map(|v| px(v.0 as f32 / 2.0));
    let mut digest = std::collections::hash_map::DefaultHasher::new();
    bytes.hash(&mut digest);
    Ok((ImageContent::Svg { tree: Arc::new(svg), natural }, ImageMeta::Svg(natural, digest.finish())))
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

fn resize_bgra_u8(
    bytes: &[u8],
    src_w: u32,
    src_h: u32,
    dst_w: u32,
    dst_h: u32,
) -> Option<image::RgbaImage> {
    use image::imageops::{FilterType, resize};

    // GPUI uses straight BGRA. Premultiply in u8 during filtering so transparent
    // edges do not bleed hidden colors without allocating a 4x f32 staging buffer.
    let mut premul = Vec::with_capacity(bytes.len());
    for p in bytes.chunks_exact(4) {
        let a = u16::from(p[3]);
        if a == 255 {
            premul.extend_from_slice(p);
        } else if a == 0 {
            premul.extend_from_slice(&[0, 0, 0, 0]);
        } else {
            let mul = |c: u8| ((u16::from(c) * a + 127) / 255) as u8;
            premul.extend_from_slice(&[mul(p[0]), mul(p[1]), mul(p[2]), p[3]]);
        }
    }
    let source = image::RgbaImage::from_raw(src_w, src_h, premul)?;
    let mut resized = resize(&source, dst_w, dst_h, FilterType::Lanczos3);
    for p in resized.chunks_exact_mut(4) {
        let a = p[3];
        if a == 0 {
            p[0] = 0;
            p[1] = 0;
            p[2] = 0;
        } else if a < 255 {
            let a16 = u16::from(a);
            let half = a16 / 2;
            p[0] = ((u16::from(p[0]) * 255 + half) / a16).min(255) as u8;
            p[1] = ((u16::from(p[1]) * 255 + half) / a16).min(255) as u8;
            p[2] = ((u16::from(p[2]) * 255 + half) / a16).min(255) as u8;
        }
    }
    Some(resized)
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
