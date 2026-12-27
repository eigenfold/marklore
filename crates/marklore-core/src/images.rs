//! Pure image parsing, source resolution, pixel density reading, and Electron-matching
//! display sizing for `marklore-core` (no GUI dependency).

use std::io::{Read, Seek, SeekFrom};
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;

use pulldown_cmark::{Event, LinkType, Parser, Tag, TagEnd};

use crate::i18n::t;
use crate::model::Inline;
use crate::read::options;

/// Maximum bytes read from the start of an image file to inspect its pixel density.
pub const DENSITY_BYTES: usize = 256 * 1024;

pub const MAX_LOCAL_IMAGE_BYTES: u64 = 64 * 1024 * 1024;

/// The longest address of a picture, in bytes, and the longest SVG written in
/// a note as one.
pub const MAX_IMAGE_SOURCE_LEN: usize = 8192;

/// The most pixels a picture may have to be decoded, whatever its file holds:
/// 512 MB as RGBA, what GPUI decodes at most for one picture. A photo of 108
/// megapixels fits.
pub const MAX_IMAGE_PIXELS: u64 = 128 * 1024 * 1024;

#[derive(Debug, Default, Clone)]
pub struct ImageGrants {
    pub files: std::collections::HashSet<PathBuf>,
    pub directories: std::collections::HashSet<PathBuf>,
}

#[derive(Debug, PartialEq, Eq)]
pub struct LocalImageInfo {
    pub path: PathBuf,
    pub authorized: bool,
}

#[derive(Debug, PartialEq, Eq)]
pub enum LocalImageError {
    Missing,
    Extension,
    FileTypeOrSize,
    Io(std::io::ErrorKind),
}

impl From<std::io::Error> for LocalImageError {
    fn from(error: std::io::Error) -> Self {
        match error.kind() {
            std::io::ErrorKind::NotFound => Self::Missing,
            kind => Self::Io(kind),
        }
    }
}

/// Inspects a local image without reading its contents. Grants contain canonical
/// paths. The note and library roots may still need symlink resolution.
pub fn local_image_info<'a>(
    path: &Path,
    roots: impl IntoIterator<Item = &'a Path>,
    grants: &ImageGrants,
) -> Result<LocalImageInfo, LocalImageError> {
    let path = path.canonicalize()?;
    if !path.extension().and_then(|ext| ext.to_str()).is_some_and(allowed_extension) {
        return Err(LocalImageError::Extension);
    }
    let meta = path.metadata()?;
    if !meta.is_file() || meta.len() > MAX_LOCAL_IMAGE_BYTES {
        return Err(LocalImageError::FileTypeOrSize);
    }
    let authorized = grants.files.contains(&path)
        || grants.directories.iter().any(|root| path.starts_with(root))
        || roots.into_iter().filter_map(|root| root.canonicalize().ok())
            .any(|root| path.starts_with(root));
    Ok(LocalImageInfo { path, authorized })
}

/// Minimum longer-side display size (CSS px) before an icon keeps its 1x pixel size.
pub const SMALLEST_DENSITY_PX: f32 = 48.0;

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum ImageWidth {
    Percent(f32),
    Pixels(f32),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImageAlign {
    Left,
    Center,
    Right,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ImageSpec {
    /// Shared by the uses of one reference definition.
    pub src: Arc<str>,
    pub alt: String,
    /// Shared like `src`.
    pub title: Option<Arc<str>>,
    pub width: Option<ImageWidth>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DataMime {
    Png,
    Jpeg,
    Gif,
    Webp,
}

impl DataMime {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Png => "image/png",
            Self::Jpeg => "image/jpeg",
            Self::Gif => "image/gif",
            Self::Webp => "image/webp",
        }
    }
}

/// What the first bytes of a file say it is, whatever its name says.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImageHeader {
    /// `size` is width and height in pixels, `None` when the header is cut short or damaged.
    Raster { mime: DataMime, size: Option<(u32, u32)> },
    /// A picture of another kind, by its name.
    Other(&'static str),
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ImageSource {
    Local(PathBuf),
    DataUri { mime: DataMime, bytes: Vec<u8> },
    RemoteDisabled { url: String },
    Invalid { reason: &'static str },
}

/// Parses an HTML/image `width` value: `"60%"`, `"49.5%"`, `"300"`, or `"300px"`.
pub fn parse_width(s: &str) -> Option<ImageWidth> {
    let t = s.trim();
    if t.is_empty() {
        return None;
    }
    if let Some(pct) = t.strip_suffix('%') {
        let v: f32 = pct.trim().parse().ok()?;
        return (v.is_finite() && v > 0.0 && v <= 1000.0).then_some(ImageWidth::Percent(v));
    }
    let num = t
        .strip_suffix("px")
        .or_else(|| t.strip_suffix("PX"))
        .unwrap_or(t)
        .trim();
    let v: f32 = num.parse().ok()?;
    (v.is_finite() && v > 0.0).then_some(ImageWidth::Pixels(v))
}

/// Parses a standalone `<img ...>` / `<img ... />` tag into an `ImageSpec`.
pub fn parse_img_tag(source: &str) -> Option<ImageSpec> {
    let trimmed = source.trim();
    if trimmed.len() < 5 || !trimmed.starts_with('<') || !trimmed.ends_with('>') {
        return None;
    }
    let inner = trimmed[1..trimmed.len() - 1].trim();
    let rest = inner
        .strip_prefix("img")
        .or_else(|| inner.strip_prefix("IMG"))
        .or_else(|| {
            has_prefix_ci(inner, "img").then(|| &inner[3..])
        })?;
    if !rest.is_empty() && !rest.starts_with(|c: char| c.is_ascii_whitespace() || c == '/') {
        return None;
    }
    let mut body = rest.trim();
    if let Some(stripped) = body.strip_suffix('/') {
        body = stripped.trim_end();
    }

    let mut src: Option<String> = None;
    let mut alt = String::new();
    let mut title: Option<Arc<str>> = None;
    let mut width: Option<ImageWidth> = None;

    let bytes = body.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= bytes.len() {
            break;
        }
        let name_start = i;
        while i < bytes.len() && !bytes[i].is_ascii_whitespace() && bytes[i] != b'=' {
            if matches!(bytes[i], b'<' | b'>' | b'"' | b'\'') {
                return None;
            }
            i += 1;
        }
        let name = body[name_start..i].to_ascii_lowercase();
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        let mut val = String::new();
        if i < bytes.len() && bytes[i] == b'=' {
            i += 1;
            while i < bytes.len() && bytes[i].is_ascii_whitespace() {
                i += 1;
            }
            if i >= bytes.len() {
                return None;
            }
            if bytes[i] == b'"' || bytes[i] == b'\'' {
                let quote = bytes[i];
                i += 1;
                let vstart = i;
                while i < bytes.len() && bytes[i] != quote {
                    i += 1;
                }
                if i >= bytes.len() {
                    return None;
                }
                val = crate::rawview::decode_entities(&body[vstart..i]);
                i += 1;
            } else {
                let vstart = i;
                while i < bytes.len() && !bytes[i].is_ascii_whitespace() {
                    if matches!(bytes[i], b'<' | b'>' | b'"' | b'\'' | b'`') {
                        return None;
                    }
                    i += 1;
                }
                val = crate::rawview::decode_entities(&body[vstart..i]);
            }
        }
        match name.as_str() {
            "src" => src = Some(val),
            "alt" => alt = val,
            "title" => {
                if !val.is_empty() {
                    title = Some(val.into());
                }
            }
            "width" => width = parse_width(&val),
            _ => {}
        }
    }

    let src = src?;
    (!src.trim().is_empty()).then_some(ImageSpec {
        src: src.into(),
        alt,
        title,
        width,
    })
}

/// Parses an inline image raw token (`![alt](url)` or `<img ...>`).
pub fn parse_inline_image(source: &str) -> Option<ImageSpec> {
    let trimmed = source.trim();
    if trimmed.starts_with("![") {
        // The parser would copy a definition (a data URI may take megabytes)
        // for every use: it gets the number of the one found instead.
        let mut found: Vec<(Arc<str>, Arc<str>)> = Vec::new();
        let events: Vec<(Event, _)> = if crate::read::has_active_ref_defs() {
            let mut cb = |broken: pulldown_cmark::BrokenLink<'_>| {
                found.push(crate::read::lookup_active_ref_def(&broken.reference)?);
                Some(((found.len() - 1).to_string().into(), "".into()))
            };
            Parser::new_with_broken_link_callback(trimmed, options(), Some(&mut cb))
                .into_offset_iter()
                .collect()
        } else {
            Parser::new_ext(trimmed, options()).into_offset_iter().collect()
        };
        let mut idx = 0usize;
        if matches!(events.first(), Some((Event::Start(Tag::Paragraph), _))) {
            idx = 1;
        }
        let (Event::Start(Tag::Image { link_type, dest_url, title, .. }), img_range) = events.get(idx)? else {
            return None;
        };
        if img_range.start != 0 || img_range.end != trimmed.len() {
            return None;
        }
        let mut alt = String::new();
        let mut j = idx + 1;
        let mut depth = 1usize;
        while j < events.len() && depth > 0 {
            match &events[j].0 {
                Event::Start(_) => depth += 1,
                Event::End(TagEnd::Image) => {
                    depth -= 1;
                }
                Event::End(_) => depth = depth.saturating_sub(1),
                Event::Text(t) | Event::Code(t) => alt.push_str(t),
                Event::SoftBreak | Event::HardBreak => alt.push(' '),
                _ => {}
            }
            j += 1;
        }
        if depth != 0 {
            return None;
        }
        let (src, title) = match link_type {
            LinkType::ReferenceUnknown | LinkType::CollapsedUnknown | LinkType::ShortcutUnknown => {
                found.get(dest_url.parse::<usize>().ok()?)?.clone()
            }
            _ => (Arc::from(&**dest_url), Arc::from(&**title)),
        };
        return Some(ImageSpec {
            src,
            alt,
            title: (!title.is_empty()).then_some(title),
            width: None,
        });
    }
    if trimmed.starts_with('<') {
        return parse_img_tag(trimmed);
    }
    None
}

pub(crate) fn is_ref_image_syntax(source: &str) -> bool {
    let s = source.trim();
    let Some(rest) = s.strip_prefix("![") else { return false };
    if !rest.ends_with(']') {
        return false;
    }
    let b = rest.as_bytes();
    let mut i = 0usize;
    let mut depth = 1usize;
    while i < b.len() {
        if b[i] == b'\\' {
            i = if i + 1 < b.len() && b[i + 1].is_ascii_punctuation() { i + 2 } else { i + 1 };
            continue;
        }
        if b[i] == b'[' {
            depth += 1;
        } else if b[i] == b']' {
            depth -= 1;
            if depth == 0 {
                let tail = &rest[i + 1..];
                if tail.is_empty() || tail == "[]" {
                    return true;
                }
                if let Some(inner) = tail.strip_prefix('[').and_then(|t| t.strip_suffix(']')) {
                    return !inner.is_empty() && !inner.contains('[');
                }
                return false;
            }
        }
        i += 1;
    }
    false
}

/// Whether `Inline::Raw { source }` represents an inline Markdown or HTML image.
pub fn is_image_raw(source: &str) -> bool {
    parse_inline_image(source).is_some() || is_ref_image_syntax(source)
}

/// Whether `inlines` is a paragraph of images only (matching Electron `imageLine`).
pub fn is_image_line(inlines: &[Inline]) -> bool {
    let mut images = 0usize;
    for item in inlines {
        match item {
            Inline::Raw { source } if is_image_raw(source) => images += 1,
            Inline::SoftBreak => {}
            Inline::Text { text, .. } if text.trim().is_empty() => {}
            _ => return false,
        }
    }
    images > 0
}

/// Whether `inlines` is a side-by-side image row (matching Electron `lineClass`: 2+ images, all with explicit `width`).
pub fn is_image_row(inlines: &[Inline]) -> bool {
    let mut count = 0usize;
    for item in inlines {
        match item {
            Inline::Raw { source } => {
                let Some(spec) = parse_inline_image(source) else {
                    return false;
                };
                if spec.width.is_none() {
                    return false;
                }
                count += 1;
            }
            Inline::SoftBreak => {}
            Inline::Text { text, .. } if text.trim().is_empty() => {}
            _ => return false,
        }
    }
    count > 1
}

/// Best-effort UTF-8 percent decoding (keeps malformed `%` sequences literal).
pub fn percent_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let (Some(hi), Some(lo)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2])) {
                let start = i;
                let mut seq = vec![(hi << 4) | lo];
                i += 3;
                while i + 2 < bytes.len() && bytes[i] == b'%' {
                    if let (Some(h2), Some(l2)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2])) {
                        seq.push((h2 << 4) | l2);
                        i += 3;
                    } else {
                        break;
                    }
                }
                match std::str::from_utf8(&seq) {
                    Ok(valid) => out.extend_from_slice(valid.as_bytes()),
                    Err(_) => out.extend_from_slice(&bytes[start..i]),
                }
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

/// The digits of the base64 `input` (white space left out) and the `=` that
/// end them; `None` when they cannot be base64.
fn base64_digits(input: &str) -> Option<(usize, usize)> {
    let digits = input.bytes().filter(|b| !b.is_ascii_whitespace()).count();
    let pad = input.bytes().rev().filter(|b| !b.is_ascii_whitespace()).take_while(|&b| b == b'=').count();
    (digits > 0 && digits % 4 == 0 && pad <= 2).then_some((digits, pad))
}

/// How many bytes the base64 `input` decodes to, read before decoding it.
fn decoded_len(input: &str) -> Option<usize> {
    base64_digits(input).map(|(digits, pad)| digits / 4 * 3 - pad)
}

fn decode_base64(input: &str) -> Option<Vec<u8>> {
    let (digits, pad) = base64_digits(input)?;
    let mut out = Vec::with_capacity(digits / 4 * 3);
    let mut group = 0u32;
    for (at, b) in input.bytes().filter(|b| !b.is_ascii_whitespace()).enumerate() {
        let v = match b {
            b'A'..=b'Z' => b - b'A',
            b'a'..=b'z' => b - b'a' + 26,
            b'0'..=b'9' => b - b'0' + 52,
            b'+' | b'-' => 62,
            b'/' | b'_' => 63,
            b'=' if at >= digits - pad => 0,
            _ => return None,
        };
        group = group << 6 | u32::from(v);
        if at % 4 == 3 {
            out.extend_from_slice(&group.to_be_bytes()[1..]);
            group = 0;
        }
    }
    out.truncate(digits / 4 * 3 - pad);
    Some(out)
}

/// Whether `src` holds the picture itself.
pub fn is_data_uri(src: &str) -> bool {
    has_prefix_ci(image_src_inner(src), "data:")
}

fn parse_data_uri(src: &str) -> Option<ImageSource> {
    if !has_prefix_ci(src, "data:") {
        return None;
    }
    let rest = &src[5..];
    let comma = rest.find(',')?;
    let meta = rest[..comma].trim().to_ascii_lowercase();
    let payload = &rest[comma + 1..];
    let mime = match meta.as_str() {
        "image/png;base64" => DataMime::Png,
        "image/jpeg;base64" | "image/jpg;base64" => DataMime::Jpeg,
        "image/gif;base64" => DataMime::Gif,
        "image/webp;base64" => DataMime::Webp,
        _ => {
            return Some(ImageSource::Invalid {
                reason: t("不支持的图片类型"),
            });
        }
    };
    // Held to the size of a local picture before anything is allocated for it.
    if decoded_len(payload).is_some_and(|len| len as u64 > MAX_LOCAL_IMAGE_BYTES) {
        return Some(ImageSource::Invalid { reason: t("图片不是普通文件或超过 64 MB") });
    }
    match decode_base64(payload) {
        Some(bytes) => Some(ImageSource::DataUri { mime, bytes }),
        None => Some(ImageSource::Invalid {
            reason: t("图片解码失败，请检查文件内容或同步状态。"),
        }),
    }
}

/// Decodes an SVG data URL for note display. Image export uses its own MIME allowlist.
pub fn decode_svg_data_uri(src: &str) -> Option<Result<Vec<u8>, &'static str>> {
    let src = image_src_inner(src);
    if !has_prefix_ci(src, "data:image/svg+xml") {
        return None;
    }
    let (meta, payload) = src[5..].split_once(',')?;
    if !meta.split(';').next()?.eq_ignore_ascii_case("image/svg+xml") {
        return None;
    }
    if src.len() > MAX_IMAGE_SOURCE_LEN {
        return Some(Err(t("无效图片路径")));
    }
    let payload = percent_decode(payload);
    if meta.rsplit(';').next()?.eq_ignore_ascii_case("base64") {
        Some(decode_base64(&payload).ok_or_else(|| t("无效的 SVG data URI")))
    } else {
        Some(Ok(payload.into_bytes()))
    }
}

fn has_prefix_ci(s: &str, prefix: &str) -> bool {
    s.get(..prefix.len())
        .is_some_and(|head| head.eq_ignore_ascii_case(prefix))
}

fn has_windows_drive_prefix(s: &str) -> bool {
    let b = s.as_bytes();
    b.len() >= 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && (b[2] == b'\\' || b[2] == b'/')
}

fn has_uri_scheme(s: &str) -> bool {
    let Some(colon) = s.find(':') else {
        return false;
    };
    if colon == 0 {
        return false;
    }
    let scheme = s[..colon].as_bytes();
    scheme[0].is_ascii_alphabetic()
        && scheme[1..]
            .iter()
            .all(|&b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'.' | b'-'))
}

fn supported_image_ext(path: &str) -> bool {
    let Some(dot) = path.rfind('.') else {
        return false;
    };
    let ext = &path[dot + 1..];
    // Strip query/fragment if any remained.
    let ext = ext.split(['?', '#']).next().unwrap_or(ext);
    allowed_extension(ext)
}

fn allowed_extension(ext: &str) -> bool {
    matches!(
        ext.to_ascii_lowercase().as_str(),
        "png" | "jpg" | "jpeg" | "gif" | "webp" | "bmp" | "avif" | "svg"
    )
}

fn normalize_lexical(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::Prefix(p) => out.push(p.as_os_str()),
            Component::RootDir => out.push(comp.as_os_str()),
            Component::CurDir => {}
            Component::ParentDir => {
                let can_pop = matches!(out.components().next_back(), Some(Component::Normal(_)));
                if can_pop {
                    out.pop();
                } else if !out.has_root() {
                    out.push("..");
                }
            }
            Component::Normal(part) => out.push(part),
        }
    }
    if out.as_os_str().is_empty() {
        PathBuf::from(".")
    } else {
        out
    }
}

fn image_src_inner(raw_src: &str) -> &str {
    let trimmed = raw_src.trim();
    trimmed
        .strip_prefix('<')
        .and_then(|s| s.strip_suffix('>'))
        .unwrap_or(trimmed)
        .trim()
}

/// Resolves an image `src` relative to `note_path`, matching Electron's
/// `desktop/files.mjs` (`resolve` + `imageInfo`) and `src/markdown.js` rules.
pub fn resolve_image_source(note_path: &Path, raw_src: &str) -> ImageSource {
    resolve_image_source_inner(note_path, raw_src, true)
}

/// The editor checks the extension after resolving symlinks on the filesystem.
pub fn resolve_editor_image_source(note_path: &Path, raw_src: &str) -> ImageSource {
    resolve_image_source_inner(note_path, raw_src, false)
}

fn resolve_image_source_inner(note_path: &Path, raw_src: &str, check_extension: bool) -> ImageSource {
    let inner = image_src_inner(raw_src);
    if let Some(data) = parse_data_uri(inner) {
        return data;
    }

    if inner.is_empty() || inner.len() > MAX_IMAGE_SOURCE_LEN {
        return ImageSource::Invalid {
            reason: t("无效图片路径"),
        };
    }

    if has_prefix_ci(inner, "http:")
        || has_prefix_ci(inner, "https:")
        || has_prefix_ci(inner, "javascript:")
        || has_prefix_ci(inner, "blob:")
    {
        return ImageSource::RemoteDisabled {
            url: inner.to_string(),
        };
    }

    let mut decoded = percent_decode(inner);
    if decoded.starts_with('<') && decoded.ends_with('>') && decoded.len() >= 2 {
        decoded = decoded[1..decoded.len() - 1].to_string();
    }

    if has_prefix_ci(&decoded, "file:") {
        let mut after = &decoded[5..];
        if has_prefix_ci(after, "//localhost/") {
            after = &after["//localhost".len()..];
        } else if let Some(rest) = after.strip_prefix("//") {
            if !rest.starts_with('/') && !has_windows_drive_prefix(rest) {
                return ImageSource::Invalid {
                    reason: t("暂不支持网络共享路径，请使用本机磁盘文件"),
                };
            }
            after = rest;
        }
        let stripped_slashes = after.trim_start_matches('/');
        if has_windows_drive_prefix(stripped_slashes) {
            decoded = stripped_slashes.to_string();
        } else {
            decoded = after.to_string();
        }
    }

    // `\\?\C:\` is the disk `C:`, not a share.
    decoded = crate::paths::strip_verbatim_prefix(&decoded);
    // Windows reads any two leading slashes, `/\server` too, as a share.
    if decoded.starts_with(['\\', '/']) && decoded[1..].starts_with(['\\', '/']) {
        return ImageSource::Invalid {
            reason: t("暂不支持网络共享路径，请使用本机磁盘文件"),
        };
    }

    if has_uri_scheme(&decoded) && !has_windows_drive_prefix(&decoded) {
        return ImageSource::Invalid {
            reason: t("不支持此链接协议"),
        };
    }

    if check_extension && !supported_image_ext(&decoded) {
        return ImageSource::Invalid {
            reason: t("不支持的图片类型"),
        };
    }

    let is_abs = has_windows_drive_prefix(&decoded) || decoded.starts_with('/');
    let joined = if is_abs {
        PathBuf::from(&decoded)
    } else {
        let base = note_path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        base.join(&decoded)
    };

    ImageSource::Local(normalize_lexical(&joined))
}

// ---------------------------------------------------------------------------
// Pixel density inspection (exact port of desktop/image-density.mjs)
// ---------------------------------------------------------------------------

/// Dots per inch as a display factor (`1.0`..=`4.0`), matching `densityFactor`.
pub fn density_factor(x: f32, y: f32) -> f32 {
    if !(x > 0.0 && y > 0.0) || (x - y).abs() > 1.0 {
        return 1.0;
    }
    if x < 50.0 || x > 1200.0 || x <= 120.0 {
        return 1.0;
    }
    for base in [72.0_f32, 96.0_f32] {
        let f = x / base;
        let whole = f.round();
        if whole >= 2.0 && (f - whole).abs() < 0.05 {
            return whole.min(4.0);
        }
    }
    (((x / 96.0) * 4.0).round() / 4.0).clamp(1.0, 4.0)
}

fn clamp_factor(x: f32, y: f32) -> f32 {
    density_factor(x, y).clamp(1.0, 4.0)
}

fn shown_density(factor: f32, width: u32, height: u32) -> f32 {
    let longest = width.max(height) as f32;
    if factor > 0.0 && (longest / factor) < SMALLEST_DENSITY_PX {
        1.0
    } else {
        factor
    }
}

fn u16_at(b: &[u8], at: usize, little: bool) -> u16 {
    if little {
        u16::from_le_bytes([b[at], b[at + 1]])
    } else {
        u16::from_be_bytes([b[at], b[at + 1]])
    }
}

fn u32_at(b: &[u8], at: usize, little: bool) -> u32 {
    if little {
        u32::from_le_bytes([b[at], b[at + 1], b[at + 2], b[at + 3]])
    } else {
        u32::from_be_bytes([b[at], b[at + 1], b[at + 2], b[at + 3]])
    }
}

fn png_density(b: &[u8]) -> f32 {
    if b.len() < 24 {
        return 1.0;
    }
    let width = u32_at(b, 16, false);
    let height = u32_at(b, 20, false);
    let mut at = 8usize;
    while at + 8 <= b.len() {
        let length = u32_at(b, at, false) as usize;
        let kind = &b[at + 4..at + 8];
        if kind == b"IDAT" || kind == b"IEND" {
            break;
        }
        if kind == b"pHYs" && length == 9 && at + 17 <= b.len() {
            if b[at + 16] != 1 {
                return 1.0;
            }
            let x_dpi = u32_at(b, at + 8, false) as f32 * 0.0254;
            let y_dpi = u32_at(b, at + 12, false) as f32 * 0.0254;
            return shown_density(clamp_factor(x_dpi, y_dpi), width, height);
        }
        let Some(next) = at.checked_add(12).and_then(|n| n.checked_add(length)) else {
            break;
        };
        at = next;
    }
    1.0
}

fn exif_density(b: &[u8]) -> Option<f32> {
    if b.len() < 8 {
        return None;
    }
    let little = match (b[0], b[1]) {
        (b'I', b'I') => true,
        (b'M', b'M') => false,
        _ => return None,
    };
    if u16_at(b, 2, little) != 42 {
        return None;
    }
    let ifd = u32_at(b, 4, little) as usize;
    if ifd + 2 > b.len() {
        return None;
    }
    let count = u16_at(b, ifd, little) as usize;
    let mut x: Option<f32> = None;
    let mut y: Option<f32> = None;
    let mut unit: u16 = 2;
    for i in 0..count {
        let entry = ifd + 2 + i * 12;
        if entry + 12 > b.len() {
            break;
        }
        let tag = u16_at(b, entry, little);
        let rational = || -> Option<f32> {
            let at = u32_at(b, entry + 8, little) as usize;
            if at + 8 > b.len() {
                return None;
            }
            let denom = u32_at(b, at + 4, little);
            (denom > 0).then(|| u32_at(b, at, little) as f32 / denom as f32)
        };
        match tag {
            0x011a => x = rational(),
            0x011b => y = rational(),
            0x0128 => unit = u16_at(b, entry + 8, little),
            _ => {}
        }
    }
    let x = x?;
    let scale = match unit {
        3 => 2.54_f32,
        2 => 1.0_f32,
        _ => return Some(1.0),
    };
    Some(clamp_factor(x * scale, y.unwrap_or(x) * scale))
}

fn jpeg_density(b: &[u8]) -> f32 {
    let mut jfif: Option<f32> = None;
    let mut exif: Option<f32> = None;
    let mut file = std::io::Cursor::new(b);
    let mut at = 2;
    while let Ok(Some(JpegSegment { marker, data, length })) = jpeg_segment(&mut file, at) {
        at = data + length;
        let (data, end) = (data as usize, (at as usize).min(b.len()));
        if marker == 0xe0 && data + 12 <= end && &b[data..data + 5] == b"JFIF\0" {
            let unit = b[data + 7];
            let scale = match unit {
                1 => Some(1.0_f32),
                2 => Some(2.54_f32),
                _ => None,
            };
            if let Some(s) = scale {
                jfif = Some(clamp_factor(
                    u16_at(b, data + 8, false) as f32 * s,
                    u16_at(b, data + 10, false) as f32 * s,
                ));
            }
        } else if marker == 0xe1 && data + 14 <= end && &b[data..data + 6] == b"Exif\0\0" {
            if exif.is_none() {
                exif = exif_density(&b[data + 6..end]);
            }
        }
    }
    let factor = exif.or(jfif).unwrap_or(1.0);
    match jpeg_size(&mut file) {
        Ok(Some((w, h))) => shown_density(factor, w, h),
        _ => factor,
    }
}

/// A segment of a JPEG: its marker, where its data starts and how many bytes
/// of data its length declares.
struct JpegSegment {
    marker: u8,
    data: u64,
    length: u64,
}

/// The segment at `at` in a JPEG, past fill bytes and markers that have no
/// length. `None` at the scan or the end of the picture, and where no segment
/// or a length too short for one stands.
fn jpeg_segment(file: &mut (impl Read + Seek), mut at: u64) -> std::io::Result<Option<JpegSegment>> {
    loop {
        let head = bytes_at(file, at, 4)?;
        if head.len() < 2 || head[0] != 0xff {
            return Ok(None);
        }
        match head[1] {
            0xd9 | 0xda => return Ok(None),
            0xff => at += 1,
            // TEM, the restart markers and the start of the picture stand alone.
            0x01 | 0xd0..=0xd8 => at += 2,
            marker => {
                let length = if head.len() == 4 { u16_at(&head, 2, false) } else { 0 };
                if length < 2 {
                    return Ok(None);
                }
                return Ok(Some(JpegSegment { marker, data: at + 4, length: u64::from(length) - 2 }));
            }
        }
    }
}

fn bytes_at(file: &mut (impl Read + Seek), at: u64, len: u64) -> std::io::Result<Vec<u8>> {
    file.seek(SeekFrom::Start(at))?;
    let mut bytes = Vec::new();
    file.take(len).read_to_end(&mut bytes)?;
    Ok(bytes)
}

/// Kind and size of the picture in `file`, read from its header without decoding it.
pub fn image_header(file: &mut (impl Read + Seek)) -> std::io::Result<ImageHeader> {
    let head = bytes_at(file, 0, 30)?;
    let (mime, size) = if head.starts_with(b"\x89PNG\r\n\x1a\n") {
        let size = (head.len() >= 24 && u32_at(&head, 8, false) == 13 && &head[12..16] == b"IHDR")
            .then(|| (u32_at(&head, 16, false), u32_at(&head, 20, false)));
        (DataMime::Png, size)
    } else if head.starts_with(b"\xff\xd8\xff") {
        (DataMime::Jpeg, jpeg_size(file)?)
    } else if head.starts_with(b"GIF87a") || head.starts_with(b"GIF89a") {
        let size = (head.len() >= 10)
            .then(|| (u16_at(&head, 6, true) as u32, u16_at(&head, 8, true) as u32));
        (DataMime::Gif, size)
    } else if head.starts_with(b"RIFF") && head.get(8..12) == Some(b"WEBP".as_slice()) {
        (DataMime::Webp, webp_size(&head))
    } else {
        return other_image_kind(file, &head);
    };
    Ok(ImageHeader::Raster { mime, size: size.filter(|&(width, height)| width > 0 && height > 0) })
}

/// Walks the segments to the frame header, however much metadata stands before it.
fn jpeg_size(file: &mut (impl Read + Seek)) -> std::io::Result<Option<(u32, u32)>> {
    let mut at = 2;
    while let Some(JpegSegment { marker, data, length }) = jpeg_segment(file, at)? {
        // Every start of frame but DHT, JPG and DAC; precision, height and width lead it.
        if (0xc0..=0xcf).contains(&marker) && !matches!(marker, 0xc4 | 0xc8 | 0xcc) {
            let frame = bytes_at(file, data, 5)?;
            return Ok((length >= 9 && frame.len() == 5)
                .then(|| (u32::from(u16_at(&frame, 3, false)), u32::from(u16_at(&frame, 1, false)))));
        }
        at = data + length;
    }
    Ok(None)
}

fn webp_size(head: &[u8]) -> Option<(u32, u32)> {
    // The chunk's declared length must hold the fields read from it.
    let holds = |needed: u32| head.len() >= 20 && u32_at(head, 16, true) >= needed;
    match head.get(12..16)? {
        b"VP8 " if head.len() >= 30 && holds(10) && head[23..26] == [0x9d, 0x01, 0x2a] => {
            Some((u32::from(u16_at(head, 26, true) & 0x3fff), u32::from(u16_at(head, 28, true) & 0x3fff)))
        }
        b"VP8L" if head.len() >= 25 && holds(5) && head[20] == 0x2f => {
            let bits = u32_at(head, 21, true);
            Some(((bits & 0x3fff) + 1, ((bits >> 14) & 0x3fff) + 1))
        }
        b"VP8X" if head.len() >= 30 && holds(10) => {
            let side = |at: usize| u32::from_le_bytes([head[at], head[at + 1], head[at + 2], 0]) + 1;
            Some((side(24), side(27)))
        }
        _ => None,
    }
}

fn other_image_kind(file: &mut (impl Read + Seek), head: &[u8]) -> std::io::Result<ImageHeader> {
    if head.starts_with(b"BM") {
        return Ok(ImageHeader::Other("BMP"));
    }
    if head.starts_with(b"II*\0") || head.starts_with(b"MM\0*") {
        return Ok(ImageHeader::Other("TIFF"));
    }
    if head.starts_with(&[0, 0, 1, 0]) {
        return Ok(ImageHeader::Other("ICO"));
    }
    if head.get(4..8) == Some(b"ftyp".as_slice()) {
        return Ok(match head.get(8..12) {
            Some(b"avif" | b"avis") => ImageHeader::Other("AVIF"),
            Some(b"heic" | b"heix" | b"heim" | b"heis" | b"mif1" | b"msf1") => ImageHeader::Other("HEIF"),
            _ => ImageHeader::Unknown,
        });
    }
    file.seek(SeekFrom::Start(0))?;
    Ok(if starts_with_svg_root(file.take(DENSITY_BYTES as u64))? {
        ImageHeader::Other("SVG")
    } else {
        ImageHeader::Unknown
    })
}

/// Whether the first element of the XML in `file` is `<svg>`, after its
/// declaration, comments and document type. It reads them piece by piece and
/// keeps none.
fn starts_with_svg_root(file: impl Read) -> std::io::Result<bool> {
    let mut bytes = std::io::BufReader::new(file).bytes();
    let mut next = move || bytes.next().transpose();
    let mut first = true;
    loop {
        // A byte-order mark may lead, white space stand between the pieces,
        // and `]>` end a document type that holds entities.
        let mut mark = 0;
        loop {
            match next()? {
                None => return Ok(false),
                Some(b'<') if mark % 3 == 0 => break,
                Some(byte) if first && mark < 3 && byte == b"\xef\xbb\xbf"[mark] => mark += 1,
                Some(byte) if mark % 3 == 0 && (byte.is_ascii_whitespace() || !first && matches!(byte, b']' | b'>')) => {
                    mark = 3;
                }
                Some(_) => return Ok(false),
            }
        }
        first = false;
        // What ends the piece, and the bytes of it already read.
        let (end, mut tail): (&[u8], Vec<u8>) = match next()? {
            Some(b'?') => (&b"?>"[..], vec![b'?']),
            Some(b'!') => match next()? {
                Some(b'-') => match next()? {
                    Some(b'-') => (&b"-->"[..], b"--".to_vec()),
                    Some(byte) => (&b">"[..], vec![byte]),
                    None => return Ok(false),
                },
                Some(byte) => (&b">"[..], vec![byte]),
                None => return Ok(false),
            },
            Some(b's') => {
                let mut rest = [0; 3];
                for byte in &mut rest {
                    *byte = match next()? {
                        Some(read) => read,
                        None => return Ok(false),
                    };
                }
                return Ok(rest.starts_with(b"vg") && (rest[2].is_ascii_whitespace() || matches!(rest[2], b'>' | b'/')));
            }
            _ => return Ok(false),
        };
        while !tail.ends_with(end) {
            match next()? {
                Some(byte) => {
                    if tail.len() == end.len() {
                        tail.remove(0);
                    }
                    tail.push(byte);
                }
                None => return Ok(false),
            }
        }
    }
}

/// Reads the display density factor (`1.0`..=`4.0`) recorded in the leading bytes of a PNG or JPEG.
pub fn image_density(bytes: &[u8]) -> f32 {
    if bytes.starts_with(&[0x89, 0x50, 0x4e, 0x47]) {
        return png_density(bytes);
    }
    if bytes.starts_with(&[0xff, 0xd8]) {
        return jpeg_density(bytes);
    }
    1.0
}

// ---------------------------------------------------------------------------
// Display sizing (matching src/style.css + src/image-layout.css + image-density.js)
// ---------------------------------------------------------------------------

/// Computes `(width, height)` in CSS pixels matching Electron's layout rules:
/// - Explicit `width`: `Percent(p)` of `column_width`, or `Pixels(px)` capped to `column_width`;
///   height follows the image's aspect ratio (ignoring density and `--image-max-height`).
/// - Unsized: starts at `(nat_w / density, nat_h / density)`, caps width to `column_width` and
///   height to `min(0.70 * viewport_height, 600.0)` while preserving aspect ratio (never upscales).
pub fn compute_display_size(
    nat_w: u32,
    nat_h: u32,
    density: f32,
    explicit_width: Option<ImageWidth>,
    column_width: f32,
    viewport_height: f32,
) -> (f32, f32) {
    if nat_w == 0 || nat_h == 0 || column_width <= 0.0 {
        return (0.0, 0.0);
    }
    let nw = nat_w as f32;
    let nh = nat_h as f32;
    let aspect = nw / nh;

    if let Some(ew) = explicit_width {
        let target_w = match ew {
            ImageWidth::Percent(pct) => (column_width * pct / 100.0).min(column_width),
            ImageWidth::Pixels(px) => px.min(column_width),
        }
        .max(1.0);
        return (target_w, (target_w / aspect).max(1.0));
    }

    let d = if density.is_finite() && density >= 1.0 {
        density
    } else {
        1.0
    };
    let mut w = nw / d;
    let mut h = nh / d;

    if w > column_width {
        w = column_width;
        h = w / aspect;
    }
    let max_h = max_image_height(viewport_height);
    if h > max_h && max_h > 0.0 {
        h = max_h;
        w = h * aspect;
    }
    (w.max(1.0), h.max(1.0))
}

/// Resolves an SVG's 1× dimensions or an explicit width within both layout caps.
pub fn compute_svg_display_size(
    natural: (f32, f32),
    explicit_width: Option<ImageWidth>,
    column_width: f32,
    viewport_height: f32,
) -> (f32, f32) {
    if column_width <= 0.0 {
        return (0.0, 0.0);
    }
    let (nw, nh) = natural;
    let width = match explicit_width {
        Some(ImageWidth::Percent(pct)) => column_width * pct / 100.0,
        Some(ImageWidth::Pixels(width)) => width,
        None => nw,
    }.min(column_width);
    let aspect = nw / nh;
    let height = width / aspect;
    let max_height = max_image_height(viewport_height);
    if height > max_height {
        ((max_height * aspect).max(1.0), max_height.max(1.0))
    } else {
        (width.max(1.0), height.max(1.0))
    }
}

fn max_image_height(viewport_height: f32) -> f32 {
    if viewport_height > 0.0 {
        (viewport_height * 0.70).min(600.0)
    } else {
        600.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn local_image_checks_canonical_roots_file_grants_type_and_size() {
        struct Fixture(PathBuf);
        impl Drop for Fixture {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }
        let fixture = Fixture(Path::new(env!("CARGO_MANIFEST_DIR")).join(format!(
            "../../target/local-image-check-{}", std::process::id()
        )));
        let library = fixture.0.join("library");
        let notes = fixture.0.join("notes");
        let outside = fixture.0.join("library-other");
        for dir in [&library, &notes, &outside] {
            std::fs::create_dir_all(dir).unwrap();
        }
        let inside = library.join("valid.PNG");
        let sibling = notes.join("sibling.webp");
        let granted = outside.join("grant.jpg");
        let neighbor = outside.join("neighbor.avif");
        let wrong = library.join("wrong.txt");
        let large = library.join("large.png");
        let dir_as_file = library.join("directory.svg");
        for path in [&inside, &sibling, &granted, &neighbor, &wrong] {
            std::fs::File::create(path).unwrap();
        }
        let large_file = std::fs::File::create(&large).unwrap();
        large_file.set_len(MAX_LOCAL_IMAGE_BYTES).unwrap();
        std::fs::create_dir(&dir_as_file).unwrap();

        let roots = [library.as_path(), notes.as_path()];
        let mut grants = ImageGrants::default();
        let info = |path: &Path, grants: &ImageGrants| local_image_info(path, roots, grants);
        assert!(info(&inside, &grants).unwrap().authorized);
        assert!(info(&sibling, &grants).unwrap().authorized);
        assert!(!info(&granted, &grants).unwrap().authorized);
        assert_eq!(info(&wrong, &grants), Err(LocalImageError::Extension));
        assert!(info(&large, &grants).unwrap().authorized);
        large_file.set_len(MAX_LOCAL_IMAGE_BYTES + 1).unwrap();
        assert_eq!(info(&large, &grants), Err(LocalImageError::FileTypeOrSize));
        assert_eq!(info(&dir_as_file, &grants), Err(LocalImageError::FileTypeOrSize));
        assert_eq!(info(&library.join("missing.png"), &grants), Err(LocalImageError::Missing));

        #[cfg(unix)]
        {
            use std::os::unix::fs::symlink;
            let escape = library.join("escape.png");
            symlink(granted.canonicalize().unwrap(), &escape).unwrap();
            assert!(!info(&escape, &grants).unwrap().authorized);
            let alias = notes.join("alias");
            symlink(inside.canonicalize().unwrap(), &alias).unwrap();
            assert_eq!(info(&alias, &grants), info(&inside, &grants));
            let misleading = notes.join("bad.png");
            symlink(wrong.canonicalize().unwrap(), &misleading).unwrap();
            assert_eq!(info(&misleading, &grants), Err(LocalImageError::Extension));
        }

        grants.files.insert(granted.canonicalize().unwrap());
        assert!(info(&granted, &grants).unwrap().authorized);
        assert!(!info(&neighbor, &grants).unwrap().authorized);
        grants.files.clear();
        grants.directories.insert(outside.canonicalize().unwrap());
        assert!(info(&granted, &grants).unwrap().authorized);
        assert!(info(&neighbor, &grants).unwrap().authorized);
    }

    #[test]
    fn decodes_svg_data_uris_for_notes() {
        assert_eq!(decode_svg_data_uri("data:image/svg+xml;base64,PHN2Zy8+"), Some(Ok(b"<svg/>".to_vec())));
        assert_eq!(decode_svg_data_uri("data:image/svg+xml;charset=UTF-8,%3Csvg%2F%3E"), Some(Ok(b"<svg/>".to_vec())));
        assert!(matches!(decode_svg_data_uri("data:image/svg+xml;base64,!!"), Some(Err(_))));
        assert_eq!(decode_svg_data_uri("data:image/png;base64,PHN2Zy8+"), None);
    }

    fn make_png_with_phys(width: u32, height: u32, ppm_x: u32, ppm_y: u32, unit: u8) -> Vec<u8> {
        let mut out = vec![0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a];
        // IHDR (13 bytes)
        out.extend_from_slice(&13u32.to_be_bytes());
        out.extend_from_slice(b"IHDR");
        out.extend_from_slice(&width.to_be_bytes());
        out.extend_from_slice(&height.to_be_bytes());
        out.extend_from_slice(&[8, 2, 0, 0, 0]);
        out.extend_from_slice(&0u32.to_be_bytes()); // CRC placeholder
        // pHYs (9 bytes)
        out.extend_from_slice(&9u32.to_be_bytes());
        out.extend_from_slice(b"pHYs");
        out.extend_from_slice(&ppm_x.to_be_bytes());
        out.extend_from_slice(&ppm_y.to_be_bytes());
        out.push(unit);
        out.extend_from_slice(&0u32.to_be_bytes());
        out
    }

    fn make_jpeg_jfif(width: u16, height: u16, unit: u8, x_den: u16, y_den: u16) -> Vec<u8> {
        let mut out = vec![0xff, 0xd8];
        // APP0 JFIF
        out.extend_from_slice(&[0xff, 0xe0]);
        out.extend_from_slice(&16u16.to_be_bytes());
        out.extend_from_slice(b"JFIF\0");
        out.extend_from_slice(&[1, 1, unit]);
        out.extend_from_slice(&x_den.to_be_bytes());
        out.extend_from_slice(&y_den.to_be_bytes());
        out.extend_from_slice(&[0, 0]);
        // SOF0
        out.extend_from_slice(&[0xff, 0xc0]);
        out.extend_from_slice(&11u16.to_be_bytes());
        out.push(8);
        out.extend_from_slice(&height.to_be_bytes());
        out.extend_from_slice(&width.to_be_bytes());
        out.extend_from_slice(&[1, 1, 0x11, 0]);
        out.extend_from_slice(&[0xff, 0xd9]);
        out
    }

    fn make_jpeg_exif(width: u16, height: u16, dpi: u32) -> Vec<u8> {
        let mut out = vec![0xff, 0xd8];
        // APP1 Exif (little-endian TIFF)
        let mut tiff = Vec::new();
        tiff.extend_from_slice(b"II");
        tiff.extend_from_slice(&42u16.to_le_bytes());
        tiff.extend_from_slice(&8u32.to_le_bytes());
        // IFD0 with 3 entries: XRes (0x011a), YRes (0x011b), ResUnit (0x0128)
        let ifd_start = tiff.len();
        let data_offset = (ifd_start + 2 + 3 * 12 + 4) as u32;
        tiff.extend_from_slice(&3u16.to_le_bytes());
        // XRes
        tiff.extend_from_slice(&0x011au16.to_le_bytes());
        tiff.extend_from_slice(&5u16.to_le_bytes());
        tiff.extend_from_slice(&1u32.to_le_bytes());
        tiff.extend_from_slice(&data_offset.to_le_bytes());
        // YRes
        tiff.extend_from_slice(&0x011bu16.to_le_bytes());
        tiff.extend_from_slice(&5u16.to_le_bytes());
        tiff.extend_from_slice(&1u32.to_le_bytes());
        tiff.extend_from_slice(&(data_offset + 8).to_le_bytes());
        // ResUnit = 2 (inches)
        tiff.extend_from_slice(&0x0128u16.to_le_bytes());
        tiff.extend_from_slice(&3u16.to_le_bytes());
        tiff.extend_from_slice(&1u32.to_le_bytes());
        tiff.extend_from_slice(&2u32.to_le_bytes());
        tiff.extend_from_slice(&0u32.to_le_bytes());
        // Rational values
        tiff.extend_from_slice(&dpi.to_le_bytes());
        tiff.extend_from_slice(&1u32.to_le_bytes());
        tiff.extend_from_slice(&dpi.to_le_bytes());
        tiff.extend_from_slice(&1u32.to_le_bytes());

        let app1_len = (2 + 6 + tiff.len()) as u16;
        out.extend_from_slice(&[0xff, 0xe1]);
        out.extend_from_slice(&app1_len.to_be_bytes());
        out.extend_from_slice(b"Exif\0\0");
        out.extend_from_slice(&tiff);
        // SOF0
        out.extend_from_slice(&[0xff, 0xc0]);
        out.extend_from_slice(&11u16.to_be_bytes());
        out.push(8);
        out.extend_from_slice(&height.to_be_bytes());
        out.extend_from_slice(&width.to_be_bytes());
        out.extend_from_slice(&[1, 1, 0x11, 0]);
        out.extend_from_slice(&[0xff, 0xd9]);
        out
    }

    #[test]
    fn resolves_relative_encoded_spaces_absolute_file_and_remote_paths() {
        let note = Path::new("/vault/notes/sub/doc.md");
        assert_eq!(
            resolve_image_source(note, "pic.png"),
            ImageSource::Local(PathBuf::from("/vault/notes/sub/pic.png"))
        );
        assert_eq!(
            resolve_image_source(note, "../assets/my%20photo.JPG"),
            ImageSource::Local(PathBuf::from("/vault/notes/assets/my photo.JPG"))
        );
        assert_eq!(
            resolve_image_source(note, "<dir with spaces/a%20b.webp>"),
            ImageSource::Local(PathBuf::from("/vault/notes/sub/dir with spaces/a b.webp"))
        );
        assert_eq!(
            resolve_image_source(note, "%E4%B8%AD%E6%96%87.png"),
            ImageSource::Local(PathBuf::from("/vault/notes/sub/中文.png"))
        );
        assert_eq!(
            resolve_image_source(note, "100%.png"),
            ImageSource::Local(PathBuf::from("/vault/notes/sub/100%.png"))
        );
        assert_eq!(
            resolve_image_source(note, "file:///tmp/shot.png"),
            ImageSource::Local(PathBuf::from("/tmp/shot.png"))
        );
        assert_eq!(
            resolve_image_source(note, "file:///C:/Users/demo/img%201.png"),
            ImageSource::Local(PathBuf::from("C:/Users/demo/img 1.png"))
        );
        assert_eq!(
            resolve_image_source(note, "C:/Abs/Path/test.jpeg"),
            ImageSource::Local(PathBuf::from("C:/Abs/Path/test.jpeg"))
        );
        assert!(matches!(
            resolve_image_source(note, "https://example.com/a.png"),
            ImageSource::RemoteDisabled { .. }
        ));
        assert!(matches!(
            resolve_image_source(note, "http://example.com/a.png"),
            ImageSource::RemoteDisabled { .. }
        ));
        assert!(matches!(
            resolve_image_source(note, "//server/share/a.png"),
            ImageSource::Invalid { .. }
        ));
        assert!(matches!(
            resolve_image_source(note, "ftp://example.com/a.png"),
            ImageSource::Invalid { .. }
        ));
        assert!(matches!(
            resolve_image_source(note, "notes.txt"),
            ImageSource::Invalid { .. }
        ));
        // Tiny 1x1 PNG data URI
        let data_url = "data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII=";
        assert!(matches!(
            resolve_image_source(note, data_url),
            ImageSource::DataUri { mime: DataMime::Png, .. }
        ));
    }

    #[test]
    fn a_data_uri_may_be_longer_than_a_path_may_be() {
        let note = Path::new("/vault/doc.md");
        let payload = "AAAA".repeat(3000);
        assert_eq!(
            resolve_image_source(note, &format!("data:image/png;base64,{payload}")),
            ImageSource::DataUri { mime: DataMime::Png, bytes: vec![0; 9000] }
        );
        assert!(matches!(
            resolve_image_source(note, &format!("{payload}.png")),
            ImageSource::Invalid { .. }
        ));
    }

    #[test]
    fn a_data_uri_larger_than_a_local_picture_may_be_is_refused_before_decoding() {
        let note = Path::new("/vault/doc.md");
        let digits = (MAX_LOCAL_IMAGE_BYTES as usize).div_ceil(3) * 4;
        // One byte more than the limit: four digits for three bytes, one `=` for one fewer.
        // Its last character is no base64: decoding would say so instead.
        let over = format!("data:image/png;base64,{}*=", "A".repeat(digits - 2));
        assert_eq!(decoded_len(&over[22..]), Some(MAX_LOCAL_IMAGE_BYTES as usize + 1));
        assert_eq!(
            resolve_image_source(note, &over),
            ImageSource::Invalid { reason: t("图片不是普通文件或超过 64 MB") }
        );
        for (payload, bytes) in [("QQ==", b"A".as_slice()), ("QUI=", b"AB"), ("QUJD", b"ABC"), ("QU\nJD QQ =\t=", b"ABCA")] {
            assert_eq!(decode_base64(payload).as_deref(), Some(bytes), "{payload}");
        }
        for payload in ["", "QQ", "Q===", "QQ==QQ==", "Q=Q=", "QQ*="] {
            assert_eq!(decode_base64(payload), None, "{payload}");
        }
    }

    #[test]
    fn every_spelling_of_a_network_share_is_refused() {
        let note = Path::new("/vault/doc.md");
        for src in [r"\\server\share\a.png", "//server/share/a.png", r"/\server/share/a.png",
            r"\/server/share/a.png", "%5C%5Cserver/share/a.png", "file://server/share/a.png",
            "file:////server/share/a.png", r"\\?\UNC\server\share\a.png", "//?/unc/server/share/a.png",
            "file:////?/UNC/server/share/a.png", r"\\?\Volume{0a1b2c3d}\a.png", r"\\.\C:\a.png"]
        {
            assert!(matches!(resolve_editor_image_source(note, src), ImageSource::Invalid { .. }), "{src}");
        }
    }

    #[test]
    fn the_long_spelling_of_a_local_path_is_the_local_path() {
        let note = Path::new("/vault/doc.md");
        for (src, path) in [
            (r"\\?\C:\pics\a.png", r"C:\pics\a.png"),
            ("//?/C:/pics/a.png", "C:/pics/a.png"),
            ("%5C%5C%3F%5CC:/pics/a.png", "C:/pics/a.png"),
        ] {
            assert_eq!(resolve_editor_image_source(note, src), ImageSource::Local(PathBuf::from(path)), "{src}");
            assert!(!crate::export::is_unc_target(src), "{src}");
        }
        assert!(crate::export::is_unc_target(r"\\?\UNC\server\share\a.png"));
    }

    #[test]
    fn a_picture_defined_once_is_shared_by_its_uses() {
        let doc = crate::doc::Document::open("![a][p] ![][p] ![p]\n\n[p]: data:image/png;base64,QUJD 'Title'\n");
        crate::read::with_ref_defs_arc(doc.ref_defs_arc(), || {
            let [first, second, third] = ["![a][p]", "![p][]", "![p]"].map(|source| parse_inline_image(source).unwrap());
            assert_eq!(&*first.src, "data:image/png;base64,QUJD");
            assert_eq!((first.alt.as_str(), first.title.as_deref()), ("a", Some("Title")));
            assert!(Arc::ptr_eq(&first.src, &second.src) && Arc::ptr_eq(&first.src, &third.src));
            let [first, second, third] = [first, second, third].map(|image| image.title.unwrap());
            assert!(Arc::ptr_eq(&first, &second) && Arc::ptr_eq(&first, &third));
            assert_eq!(parse_inline_image("![a][missing]"), None);
        });
    }

    fn header(bytes: &[u8]) -> ImageHeader {
        image_header(&mut std::io::Cursor::new(bytes)).unwrap()
    }

    #[test]
    fn reads_kind_and_size_from_the_header_of_every_kind() {
        let gif = b"GIF89a\x40\x01\xc8\x00\x00\x00\x00".to_vec();
        let mut lossy = b"RIFF\0\0\0\0WEBPVP8 \x0a\0\0\0\0\0\0\x9d\x01\x2a".to_vec();
        lossy.extend_from_slice(&[0x40, 0x41, 0xc8, 0x00]); // the two top bits are a scale
        let mut lossless = b"RIFF\0\0\0\0WEBPVP8L\x05\0\0\0\x2f".to_vec();
        lossless.extend_from_slice(&(319u32 | (199 << 14)).to_le_bytes());
        let mut extended = b"RIFF\0\0\0\0WEBPVP8X\x0a\0\0\0\0\0\0\0".to_vec();
        extended.extend_from_slice(&[0x3f, 0x01, 0, 0xc7, 0, 0]);
        for (mime, needed, bytes) in [
            (DataMime::Png, 24, make_png_with_phys(320, 200, 1, 1, 1)),
            (DataMime::Jpeg, 29, make_jpeg_jfif(320, 200, 1, 96, 96)),
            (DataMime::Gif, 10, gif),
            (DataMime::Webp, 30, lossy),
            (DataMime::Webp, 25, lossless),
            (DataMime::Webp, 30, extended),
        ] {
            assert_eq!(header(&bytes), ImageHeader::Raster { mime, size: Some((320, 200)) });
            assert_eq!(header(&bytes[..needed]), ImageHeader::Raster { mime, size: Some((320, 200)) });
            assert_eq!(header(&bytes[..needed - 1]), ImageHeader::Raster { mime, size: None });
        }
        // The frame header may stand behind any amount of metadata.
        let plain = make_jpeg_jfif(320, 200, 1, 96, 96);
        let mut long = plain[..2].to_vec();
        for _ in 0..5 {
            long.extend_from_slice(&[0xff, 0xe2, 0xff, 0xff]);
            long.extend(std::iter::repeat_n(0, 0xffff - 2));
        }
        long.extend_from_slice(&plain[2..]);
        assert!(long.len() > DENSITY_BYTES);
        assert_eq!(header(&long), ImageHeader::Raster { mime: DataMime::Jpeg, size: Some((320, 200)) });
    }

    #[test]
    fn a_header_counts_only_where_its_declared_length_holds_it() {
        let png = make_png_with_phys(320, 200, 1, 1, 1);
        let jpeg = make_jpeg_jfif(320, 200, 1, 96, 96);
        let mut lossy = b"RIFF\0\0\0\0WEBPVP8 \x09\0\0\0\0\0\0\x9d\x01\x2a".to_vec();
        lossy.extend_from_slice(&[0x40, 0x01, 0xc8, 0x00]);
        let mut lossless = b"RIFF\0\0\0\0WEBPVP8L\x04\0\0\0\x2f".to_vec();
        lossless.extend_from_slice(&(319u32 | (199 << 14)).to_le_bytes());
        let mut extended = b"RIFF\0\0\0\0WEBPVP8X\x09\0\0\0\0\0\0\0".to_vec();
        extended.extend_from_slice(&[0x3f, 0x01, 0, 0xc7, 0, 0]);
        let mut short_ihdr = png.clone();
        short_ihdr[11] = 12;
        // The frame header says 10 bytes: one too few for one component.
        let mut short_frame = jpeg.clone();
        short_frame[23] = 10;
        let mut no_length = jpeg[..20].to_vec();
        no_length.extend_from_slice(&[0xff, 0xc0, 0, 0]);
        no_length.extend_from_slice(&jpeg[24..]);
        for (mime, bytes) in [
            (DataMime::Png, short_ihdr),
            (DataMime::Jpeg, short_frame),
            (DataMime::Jpeg, no_length),
            (DataMime::Webp, lossy),
            (DataMime::Webp, lossless),
            (DataMime::Webp, extended),
        ] {
            assert_eq!(header(&bytes), ImageHeader::Raster { mime, size: None }, "{bytes:x?}");
        }
    }

    #[test]
    fn every_jpeg_frame_kind_gives_its_size_past_fill_bytes_and_lone_markers() {
        let plain = make_jpeg_jfif(320, 200, 1, 96, 96);
        let jpeg = |marker: u8, before: &[u8]| {
            let mut bytes = plain[..20].to_vec();
            bytes.extend_from_slice(before);
            bytes.extend_from_slice(&plain[20..]);
            bytes[20 + before.len() + 1] = marker;
            bytes
        };
        let size = ImageHeader::Raster { mime: DataMime::Jpeg, size: Some((320, 200)) };
        for marker in [0xc0, 0xc1, 0xc2, 0xc3, 0xc9] {
            assert_eq!(header(&jpeg(marker, &[])), size, "{marker:x}");
        }
        // Fill bytes, TEM and a restart marker have no length.
        assert_eq!(header(&jpeg(0xc0, &[0xff, 0xff, 0xff, 0x01, 0xff, 0xd3])), size);
        // DHT, JPG and DAC are no frame headers; what follows them is.
        for marker in [0xc4, 0xc8, 0xcc] {
            let mut bytes = plain[..20].to_vec();
            bytes.extend_from_slice(&[0xff, marker, 0, 6, 0, 0, 0, 0]);
            bytes.extend_from_slice(&plain[20..]);
            assert_eq!(header(&bytes), size, "{marker:x}");
        }
        // The scan ends the walk.
        let mut scan = plain[..20].to_vec();
        scan.extend_from_slice(&[0xff, 0xda, 0, 2]);
        scan.extend_from_slice(&plain[20..]);
        assert_eq!(header(&scan), ImageHeader::Raster { mime: DataMime::Jpeg, size: None });
        // Density is read past them alike.
        let mut dense = make_jpeg_jfif(1000, 500, 1, 144, 144);
        dense.splice(2..2, [0xff, 0xff, 0xff, 0x01]);
        assert_eq!(image_density(&dense), 2.0);
    }

    #[test]
    fn names_other_picture_kinds_and_leaves_the_rest_unknown() {
        for (kind, bytes) in [
            ("BMP", b"BM\0\0\0\0".as_slice()),
            ("AVIF", b"\0\0\0\x20ftypavif".as_slice()),
            ("SVG", b"<svg xmlns='http://www.w3.org/2000/svg'/>".as_slice()),
            ("SVG", b"\xef\xbb\xbf<?xml version='1.0'?>\n<!-- a > b -->\n<!DOCTYPE svg [\n<!ENTITY a 'b'>\n]>\n<svg>".as_slice()),
        ] {
            assert_eq!(header(bytes), ImageHeader::Other(kind));
        }
        // The root is looked for in the start of the file, not through all of it.
        let long = |filler: usize| format!("<?xml version='1.0'?><!-- {} --><svg/>", "x".repeat(filler));
        assert_eq!(header(long(DENSITY_BYTES - 100).as_bytes()), ImageHeader::Other("SVG"));
        assert_eq!(header(long(DENSITY_BYTES).as_bytes()), ImageHeader::Unknown);
        for bytes in ["", "plain text", "<html><svg></svg></html>", "<svgfoo>", "<!-- open", "<svg", "]><svg>", "\u{feff}x<svg>"] {
            assert_eq!(header(bytes.as_bytes()), ImageHeader::Unknown, "{bytes}");
        }
    }

    #[test]
    fn reads_png_and_jpeg_density_and_respects_icon_floor() {
        // 144 dpi => 5669 px/m => 2x
        let p2x = make_png_with_phys(800, 600, 5669, 5669, 1);
        assert_eq!(image_density(&p2x), 2.0);
        // 192 dpi => 7559 px/m => 2x (for 96 base)
        let p192 = make_png_with_phys(800, 600, 7559, 7559, 1);
        assert_eq!(image_density(&p192), 2.0);
        // 96 dpi => 3780 px/m => 1x
        let p1x = make_png_with_phys(800, 600, 3780, 3780, 1);
        assert_eq!(image_density(&p1x), 1.0);
        // Small icon (64x64 at 2x -> 32 < 48) stays 1x
        let icon = make_png_with_phys(64, 64, 5669, 5669, 1);
        assert_eq!(image_density(&icon), 1.0);
        // JPEG JFIF 144 dpi => 2x
        let j2x = make_jpeg_jfif(1000, 500, 1, 144, 144);
        assert_eq!(image_density(&j2x), 2.0);
        // JPEG EXIF 216 dpi => 3x (72*3), 288 dpi => 4x (72*4)
        let ex3x = make_jpeg_exif(1200, 900, 216);
        assert_eq!(image_density(&ex3x), 3.0);
        let ex4x = make_jpeg_exif(1200, 900, 288);
        assert_eq!(image_density(&ex4x), 4.0);
    }

    #[test]
    fn computes_display_size_matching_electron_rules() {
        // Small PNG: never upscaled
        assert_eq!(compute_display_size(120, 80, 1.0, None, 680.0, 780.0), (120.0, 80.0));
        // Large JPEG: capped at column width (680) keeping 3:2 aspect
        let (w, h) = compute_display_size(2400, 1600, 1.0, None, 680.0, 780.0);
        assert!((w - 680.0).abs() < 0.01 && (h - 680.0 * 1600.0 / 2400.0).abs() < 0.1);
        // Tall screenshot: capped at min(70vh, 600) = 546 for vh=780
        let (w, h) = compute_display_size(400, 1200, 1.0, None, 680.0, 780.0);
        assert!((h - 546.0).abs() < 0.01 && (w - 182.0).abs() < 0.1);
        // High-DPI 2x screenshot: 1000x600 @2x => 500x300
        assert_eq!(compute_display_size(1000, 600, 2.0, None, 680.0, 780.0), (500.0, 300.0));
        // Explicit percentage width ignores density and max-height
        assert_eq!(
            compute_display_size(400, 800, 2.0, Some(ImageWidth::Percent(50.0)), 680.0, 780.0),
            (340.0, 680.0)
        );
        // Explicit pixel width capped at column width
        assert_eq!(
            compute_display_size(400, 200, 1.0, Some(ImageWidth::Pixels(200.0)), 680.0, 780.0),
            (200.0, 100.0)
        );
    }

    #[test]
    fn parses_markdown_and_html_images_and_image_rows() {
        let md = parse_inline_image("![alt *text*](<my dir/img.png> \"hi\")").unwrap();
        assert_eq!(&*md.src, "my dir/img.png");
        assert_eq!(md.alt, "alt text");
        assert_eq!(md.title.as_deref(), Some("hi"));
        assert_eq!(md.width, None);

        let html = parse_inline_image("<img src=\"a.png\" alt=\"A &amp; B\" width=\"49%\" />").unwrap();
        assert_eq!(&*html.src, "a.png");
        assert_eq!(html.alt, "A & B");
        assert_eq!(html.width, Some(ImageWidth::Percent(49.0)));

        let row = vec![
            Inline::Raw { source: "<img src=\"a.png\" width=\"49%\">".into() },
            Inline::Text { text: " ".into(), marks: Default::default() },
            Inline::Raw { source: "<img src=\"b.png\" width=\"49%\">".into() },
        ];
        assert!(is_image_line(&row));
        assert!(is_image_row(&row));

        let plain_two = vec![
            Inline::Raw { source: "![a](a.png)".into() },
            Inline::Text { text: " ".into(), marks: Default::default() },
            Inline::Raw { source: "![b](b.png)".into() },
        ];
        assert!(is_image_line(&plain_two));
        assert!(!is_image_row(&plain_two));
    }
}
