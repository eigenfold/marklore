//! Standalone HTML export for Marklore (`marklore-core`, no GUI dependency).
//! Matches Electron's `src/export.js`, `desktop/export.mjs`, `desktop/slug.mjs`,
//! `src/markdown.js`, `src/properties.js`, `src/image-layout.js`, and
//! `src/text-colors.js`.
//! Copyright (c) 2026 eigenfold. MIT, see THIRD_PARTY.md.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::fmt;
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use pulldown_cmark::{Alignment, CodeBlockKind, Event, LinkType, Options, Parser, Tag, TagEnd};

pub use crate::export_css::{ExportTheme, PaperSize};
use crate::export_css::{
    IMAGE_LAYOUT_CSS, TABLES_CSS, font_weight_css_with_stacks, math_scale_css,
    paper_size_css, reading_style_css, resolve_export_code_stack, resolve_export_family_stack,
    theme_css,
};
use crate::htmltarget::{HtmlTargets, is_only_link_targets};
use crate::i18n::{is_en, t, tf};
use crate::images::{
    ImageGrants, ImageSpec, ImageSource, ImageWidth, LocalImageError, decode_svg_data_uri,
    image_density, resolve_image_source,
};
use crate::linktarget::{LinkTarget, Place, has_drive};
use crate::properties::{behind_front, split_front};
use crate::footnotes::FootnoteIndex;

#[path = "export_footnotes.rs"]
mod export_footnotes;
pub(crate) use export_footnotes::FootnoteState;
use export_footnotes::{HtmlBlockLoc, render_model_blocks};
#[path = "export_html.rs"]
mod export_html;
#[path = "export_images.rs"]
mod export_images;
use export_images::{collect_image_alt, render_image_group_html, try_render_image_paragraph};
#[path = "export_table.rs"]
mod export_table;
use export_table::table_head_rules;
pub(crate) use export_table::table_first_column_is_row_header;
use export_html::{
    ColumnEvents, HtmlBlockState, SeqFrame, append_fold_css, closed_inline_folds, container_folds,
    ends_with_joinable_details_opener, has_fold_or_raw_text_html, is_pdf_kept_href,
    is_safe_href, is_summary_label, linkify_bare_urls, markdown_summary_folds,
    parse_export_img_tag, render_block_sequence, render_columns, render_html_block,
    run_seq_frames, starts_with_summary_opener, try_reparsed_quote,
};
pub use export_html::{HtmlPart, restore_raw_html_math, scan_html_parts};
pub(crate) use export_html::{
    FmTitleMode, FragmentResolution, body_section_spans_from_doc,
    render_properties_card, render_properties_card_with_title_mode,
    resolve_exported_fragment, split_tags_and_text, strip_pdf_local_links,
};
#[cfg(test)]
use export_html::parse_aligned_img_block;

pub const MAX_EXPORT_BYTES: usize = 96 * 1024 * 1024;
pub const MAX_IMAGE_BYTES: usize = 20 * 1024 * 1024;
pub const MAX_IMAGES: usize = 500;

static TMP_COUNTER: AtomicU64 = AtomicU64::new(1);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExportTableStyle {
    Soft,
    Plain,
    Grid,
}

impl ExportTableStyle {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Soft => "soft",
            Self::Plain => "plain",
            Self::Grid => "grid",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExportTableWidth {
    Auto,
    Full,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExportReadingStyle {
    Relaxed,
    Standard,
    Compact,
}

impl ExportReadingStyle {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Relaxed => "relaxed",
            Self::Standard => "standard",
            Self::Compact => "compact",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExportTypeface {
    Serif,
    SerifLiterata,
    Kai,
    Balanced,
    Yahei,
    Classic,
    Book,
    System,
}

impl ExportTypeface {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Serif => "serif",
            Self::SerifLiterata => "serif-literata",
            Self::Kai => "kai",
            Self::Balanced => "balanced",
            Self::Yahei => "yahei",
            Self::Classic => "classic",
            Self::Book => "book",
            Self::System => "system",
        }
    }
}

#[derive(Debug, Clone)]
pub struct ExportOptions {
    pub name: String,
    pub note_path: Option<PathBuf>,
    pub toc: bool,
    pub pdf: bool,
    pub interactive_folds: bool,
    /// PDF only: open every fold (default). When false, PDF keeps the folds
    /// `interactive_folds` / `folded_headings` describe, so closed ones print closed.
    pub pdf_expand_folds: bool,
    /// Folded section headings: 0-based positions in the note's
    /// `outline::section_headings` (matched by position, never by slug).
    pub folded_headings: HashSet<usize>,
    pub theme: ExportTheme,
    pub paper_size: PaperSize,
    pub typeface: ExportTypeface,
    pub built_in_cjk: bool,
    pub reading_cjk: String,
    pub reading_latin: String,
    pub code_font: String,
    pub code_family: String,
    pub has_literata: bool,
    pub has_kai: bool,
    pub has_sans_sc: bool,
    pub has_serif_sc: bool,
    pub has_maple: bool,
    pub wght: u16,
    pub static_weight: u16,
    pub bold_weight: u16,
    pub heading_weight: u16,
    pub reading_style: ExportReadingStyle,
    pub table_style: ExportTableStyle,
    pub table_width: ExportTableWidth,
    pub math_scales: Option<(f32, f32)>,
    pub notices: String,
    pub include_notices: bool,
    pub image_grants: ImageGrants,
    pub library_roots: Vec<PathBuf>,
}

impl Default for ExportOptions {
    fn default() -> Self {
        Self {
            name: "Untitled".to_string(),
            note_path: None,
            toc: true,
            pdf: false,
            interactive_folds: true,
            pdf_expand_folds: true,
            folded_headings: HashSet::new(),
            theme: ExportTheme::Light,
            paper_size: PaperSize::A4,
            typeface: ExportTypeface::Yahei,
            built_in_cjk: false,
            reading_cjk: String::new(),
            reading_latin: String::new(),
            code_font: String::new(),
            code_family: String::new(),
            has_literata: false,
            has_kai: false,
            has_sans_sc: false,
            has_serif_sc: false,
            has_maple: false,
            wght: 450,
            static_weight: 400,
            bold_weight: 600,
            heading_weight: 600,
            reading_style: ExportReadingStyle::Standard,
            table_style: ExportTableStyle::Soft,
            table_width: ExportTableWidth::Auto,
            math_scales: None,
            notices: String::new(),
            include_notices: true,
            image_grants: ImageGrants::default(),
            library_roots: Vec::new(),
        }
    }
}

impl ExportOptions {
    /// Folds stay as `<details>` with their own open state when interactive
    /// folds are on, except in PDF that expands every fold; expanded export
    /// shows every fold open.
    pub(crate) fn interactive_folds(&self) -> bool {
        self.interactive_folds && !(self.pdf && self.pdf_expand_folds)
    }
}

#[derive(Debug, Clone)]
pub struct FormulaHtml {
    pub html: String,
    pub warning: Option<String>,
}

#[derive(Debug, Clone)]
pub struct ExportFontFile {
    pub file_name: String,
    pub bytes: Vec<u8>,
    pub css_rule: String,
}

pub trait FormulaRenderer {
    fn render(&mut self, tex: &str, display: bool) -> FormulaHtml;
    fn extra_css(&self) -> String {
        String::new()
    }
    fn extra_font_files(&self) -> (Vec<ExportFontFile>, String) {
        (Vec::new(), self.extra_css())
    }
    fn extra_notices(&self) -> Option<&'static str> {
        None
    }
}

pub struct PlainFormulaRenderer;

impl FormulaRenderer for PlainFormulaRenderer {
    fn render(&mut self, tex: &str, display: bool) -> FormulaHtml {
        let esc = escape_html(tex);
        let html = if display {
            format!(r#"<span class="katex-display"><span class="katex">{esc}</span></span>"#)
        } else {
            format!(r#"<span class="katex">{esc}</span>"#)
        };
        FormulaHtml { html, warning: None }
    }
}

pub trait CodeHighlighter {
    fn highlight(&self, lang: &str, code: &str) -> Option<String>;
}

pub struct NoopHighlighter;

impl CodeHighlighter for NoopHighlighter {
    fn highlight(&self, _lang: &str, _code: &str) -> Option<String> {
        None
    }
}

/// Font resources and diagram rendering supplied by the standalone exporter.
pub trait ExportAssets {
    /// `heavy` is the part of `text` drawn heavier than the body (bold, headings).
    fn font_css(&self, _opts: &ExportOptions, _text: &BTreeSet<char>, _heavy: &BTreeSet<char>) -> String {
        String::new()
    }

    fn mermaid_svg(&mut self, _source: &str) -> Option<Result<String, String>> {
        None
    }

    /// Sets a per-note prefix for diagram element IDs during multi-note export.
    fn set_note_prefix(&mut self, _prefix: &str) {}

    /// Font files and `@font-face` rules (referencing `fonts/<file_name>`) for
    /// folder/`_assets/` export.
    fn font_files(
        &self,
        _opts: &ExportOptions,
        _text: &BTreeSet<char>,
        _heavy: &BTreeSet<char>,
    ) -> Vec<ExportFontFile> {
        Vec::new()
    }
}

impl ExportAssets for () {}

#[derive(Debug, Clone)]
pub struct ExportResult {
    pub html: String,
    pub warnings: Vec<String>,
    pub embedded_images: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ExportErrorKind {
    #[default]
    Other,
    Cancelled,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExportError(pub String, pub ExportErrorKind);

impl ExportError {
    pub fn new(message: impl Into<String>) -> Self {
        Self(message.into(), ExportErrorKind::Other)
    }

    pub fn cancelled() -> Self {
        Self(t("已取消导出").to_string(), ExportErrorKind::Cancelled)
    }

    pub fn is_cancelled(&self) -> bool {
        self.1 == ExportErrorKind::Cancelled
    }
}

impl fmt::Display for ExportError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for ExportError {}

pub fn escape_html(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for ch in value.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            _ => out.push(ch),
        }
    }
    out
}

pub fn base64_encode(bytes: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = chunk.get(1).copied().unwrap_or(0) as u32;
        let b2 = chunk.get(2).copied().unwrap_or(0) as u32;
        let n = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[((n >> 18) & 0x3f) as usize] as char);
        out.push(TABLE[((n >> 12) & 0x3f) as usize] as char);
        if chunk.len() > 1 {
            out.push(TABLE[((n >> 6) & 0x3f) as usize] as char);
        } else {
            out.push('=');
        }
        if chunk.len() > 2 {
            out.push(TABLE[(n & 0x3f) as usize] as char);
        } else {
            out.push('=');
        }
    }
    out
}

pub fn validate_css(css: &str) -> Result<(), ExportError> {
    let lower = css.to_ascii_lowercase();
    if lower.contains("</style") {
        return Err(ExportError::new(t("不支持的导出样式")));
    }
    let bytes = lower.as_bytes();
    let mut pos = 0;
    while let Some(idx) = lower[pos..].find("@import") {
        let end = pos + idx + "@import".len();
        if end >= bytes.len() || !is_word_byte(bytes[end]) {
            return Err(ExportError::new(t("不支持的导出样式")));
        }
        pos = end;
    }
    Ok(())
}

fn is_word_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

/// Validates destination extension, ensures it is not an open note or symlink,
/// and writes UTF-8 HTML atomically via a temporary file in the destination folder.
pub fn validate_and_write_html(
    dest: &Path,
    html: &str,
    open_note_paths: &[PathBuf],
) -> Result<(), ExportError> {
    let ext = dest
        .extension()
        .and_then(|s| s.to_str())
        .map(str::to_ascii_lowercase)
        .unwrap_or_default();
    if ext != "html" && ext != "htm" {
        return Err(ExportError::new(t("导出目标必须使用 .html 扩展名")));
    }
    check_export_size(html.len() as u64)?;
    ExportDestination::capture(dest, open_note_paths)?.write(html.as_bytes())
}

pub fn check_export_size(bytes: u64) -> Result<(), ExportError> {
    if bytes > MAX_EXPORT_BYTES as u64 {
        return Err(ExportError::new(t("导出结果过大（上限 96 MB）")));
    }
    Ok(())
}

/// The destination before any slow rendering. Hash the existing bytes just
/// as Electron does, since size and timestamp alone miss some external edits.
pub struct ExportDestination<'a> {
    dest: &'a Path,
    open_note_paths: &'a [PathBuf],
    max_bytes: u64,
    snapshot: DestinationSnapshot,
}

#[derive(PartialEq, Eq)]
struct DestinationSnapshot {
    actual: PathBuf,
    hash: Option<String>,
}

fn destination_snapshot(
    dest: &Path,
    open_note_paths: &[PathBuf],
    max_bytes: u64,
) -> Result<DestinationSnapshot, ExportError> {
    let file_name = dest
        .file_name()
        .ok_or_else(|| ExportError::new(t("无效的导出路径")))?;
    let parent = dest
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let real_parent = fs::canonicalize(parent)
        .map_err(|e| ExportError::new(tf!("无法访问导出目录：{}", e)))?;
    let actual = real_parent.join(file_name);

    let actual_key = actual.to_string_lossy().to_ascii_lowercase();
    for open in open_note_paths {
        if open.as_os_str().is_empty() {
            continue;
        }
        let canon = fs::canonicalize(open).unwrap_or_else(|_| open.clone());
        if canon.to_string_lossy().to_ascii_lowercase() == actual_key {
            return Err(ExportError::new(t("不能覆盖已打开的笔记")));
        }
    }

    let hash = match fs::symlink_metadata(&actual) {
        Ok(meta) => {
            if !meta.file_type().is_file() || meta.len() > max_bytes {
                return Err(ExportError::new(t("导出目标不是可替换的普通文件")));
            }
            let mut file = File::open(&actual)
                .map_err(|e| ExportError::new(tf!("无法检查导出目标：{}", e)))?;
            let mut hasher = crate::backups::Sha256Hasher::new();
            let mut buf = [0u8; 64 * 1024];
            let mut total = 0u64;
            loop {
                let n = file
                    .read(&mut buf)
                    .map_err(|e| ExportError::new(tf!("无法检查导出目标：{}", e)))?;
                if n == 0 {
                    break;
                }
                total = total.saturating_add(n as u64);
                if total > max_bytes {
                    return Err(ExportError::new(t("导出目标不是可替换的普通文件")));
                }
                hasher.update(&buf[..n]);
            }
            Some(hasher.finish_hex())
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => return Err(ExportError::new(tf!("无法检查导出目标：{}", e))),
    };
    Ok(DestinationSnapshot { actual, hash })
}

impl<'a> ExportDestination<'a> {
    pub fn capture(dest: &'a Path, open_note_paths: &'a [PathBuf]) -> Result<Self, ExportError> {
        Self::capture_with_max_bytes(dest, open_note_paths, MAX_EXPORT_BYTES as u64)
    }

    pub fn capture_with_max_bytes(
        dest: &'a Path,
        open_note_paths: &'a [PathBuf],
        max_bytes: u64,
    ) -> Result<Self, ExportError> {
        Ok(Self {
            dest,
            open_note_paths,
            max_bytes,
            snapshot: destination_snapshot(dest, open_note_paths, max_bytes)?,
        })
    }

    pub fn actual_path(&self) -> &Path {
        &self.snapshot.actual
    }

    fn check(&self) -> Result<(), ExportError> {
        if !destination_snapshot(self.dest, self.open_note_paths, self.max_bytes)
            .is_ok_and(|current| current == self.snapshot)
        {
            return Err(ExportError::new(t("目标文件在导出期间改变，请另选文件名")));
        }
        Ok(())
    }

    pub fn commit_temp_file(self, tmp_path: &Path) -> Result<(), ExportError> {
        self.check()?;
        fs::rename(tmp_path, &self.snapshot.actual)
            .map_err(|e| ExportError::new(tf!("替换导出目标失败：{}", e)))
    }

    pub fn write(self, bytes: &[u8]) -> Result<(), ExportError> {
        check_export_size(bytes.len() as u64)?;
        self.check()?;
        let tmp_name = format!(
            ".folio-export-{}-{}.tmp",
            std::process::id(),
            TMP_COUNTER.fetch_add(1, Ordering::Relaxed)
        );
        let tmp_path = self.snapshot.actual.with_file_name(tmp_name);
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&tmp_path)
            .map_err(|e| ExportError::new(tf!("无法创建临时导出文件：{}", e)))?;
        let written = file.write_all(bytes).and_then(|()| file.sync_all());
        drop(file);
        let result = written
            .map_err(|e| ExportError::new(tf!("写入导出文件失败：{}", e)))
            .and_then(|()| self.commit_temp_file(&tmp_path));
        if result.is_err() {
            let _ = fs::remove_file(&tmp_path);
        }
        result
    }
}

// ---------------------------------------------------------------------------
// Image resolution & embedding
// ---------------------------------------------------------------------------

fn mime_for_ext(path: &Path) -> Option<&'static str> {
    let ext = path.extension()?.to_str()?.to_ascii_lowercase();
    match ext.as_str() {
        "png" => Some("image/png"),
        "jpg" | "jpeg" => Some("image/jpeg"),
        "gif" => Some("image/gif"),
        "webp" => Some("image/webp"),
        "avif" => Some("image/avif"),
        "bmp" => Some("image/bmp"),
        "svg" => Some("image/svg+xml"),
        _ => None,
    }
}

/// The width of a PNG or JPEG, the kinds whose density is read.
fn image_pixel_width(bytes: &[u8]) -> Option<u32> {
    match crate::images::image_header(&mut std::io::Cursor::new(bytes)).ok()? {
        crate::images::ImageHeader::Raster {
            mime: crate::images::DataMime::Png | crate::images::DataMime::Jpeg,
            size: Some((width, _)),
        } => Some(width),
        _ => None,
    }
}

pub(crate) struct CachedExportImage {
    pub(crate) mime: &'static str,
    pub(crate) b64: String,
    pub(crate) external_src: Option<String>,
    pub(crate) css_w: Option<u32>,
}

pub(crate) enum LinkAction {
    Keep(String),
    Unwrap,
}

pub(crate) struct ExportContext<'a> {
    pub(crate) opts: &'a ExportOptions,
    pub(crate) formulas: &'a mut dyn FormulaRenderer,
    pub(crate) highlighter: &'a dyn CodeHighlighter,
    pub(crate) assets: &'a mut dyn ExportAssets,
    pub(crate) heading_table: Option<Arc<crate::slug::HeadingTable>>,
    pub(crate) body_line_base: usize,
    pub(crate) note_src: Option<&'a str>,
    pub(crate) note_doc: Option<crate::Document>,
    pub(crate) footnote_index: Option<FootnoteIndex>,
    pub(crate) own_html_targets: HtmlTargets,
    pub(crate) headings: Vec<HeadingEntry>,
    pub(crate) warnings: Vec<String>,
    /// How many of `warnings`, all at its start, are about pictures left out
    /// (`leave_out_image`).
    pub(crate) left_out_images: usize,
    pub(crate) embedded_images: usize,
    pub(crate) unique_image_reads: usize,
    pub(crate) total_html_bytes: usize,
    /// Whether the text begins with a `#` heading (`outline::leading_h1`).
    pub(crate) starts_with_h1: bool,
    pub(crate) id_prefix: Option<String>,
    pub(crate) heading_title_level: Option<u8>,
    pub(crate) heading_shift: u8,
    pub(crate) footnotes: FootnoteState,
    pub(crate) link_resolver: Option<&'a mut dyn FnMut(&str) -> LinkAction>,
    pub(crate) out_of_set_links: usize,
    pub(crate) image_auth: Option<(&'a crate::images::ImageGrants, &'a [PathBuf])>,
    pub(crate) image_cache: Option<&'a mut HashMap<PathBuf, CachedExportImage>>,
    pub(crate) media_sink: Option<&'a mut dyn FnMut(&[u8], Option<&str>, &str) -> Result<String, ExportError>>,
    pub(crate) media_root_prefix: String,
    pub(crate) max_images: usize,
    pub(crate) max_html_bytes: usize,
    pub(crate) note_label: Option<String>,
    /// Closing tags left out of the inline text being rendered, as nothing in
    /// it opened them (`HtmlBlockState::emit_tag`).
    pub(crate) left_out_closers: Vec<String>,
    /// Byte spans, in the body as `render_markdown_body` reads it (CRLF as
    /// LF), of the note's section headings when some are folded
    /// (`body_section_spans`).
    pub(crate) section_spans: Vec<std::ops::Range<usize>>,
}

#[derive(Debug, Clone)]
pub(crate) struct HeadingEntry {
    pub(crate) id: String,
    pub(crate) level: u8,
    pub(crate) label_html: String,
}

/// What an exported page may say of a picture's address. One that begins at a
/// drive, the root or a network share gives only its file name: the folders on
/// the way are nobody else's business.
fn page_src(src: &str) -> String {
    let path = crate::images::percent_decode(LinkTarget::address(src));
    let file = path.get(..5).is_some_and(|head| head.eq_ignore_ascii_case("file:"));
    if has_drive(&path) || file || path.starts_with(['/', '\\']) {
        path.rsplit(['/', '\\']).next().unwrap_or_default().to_string()
    } else {
        src.to_string()
    }
}

/// `src` without the `user:password@` that may stand before its host.
fn without_login(src: &str) -> String {
    let Some(start) = src.find("//").or_else(|| src.find("\\\\")).map(|at| at + 2) else {
        return src.to_string();
    };
    let end = src[start..].find(['/', '\\']).map_or(src.len(), |at| start + at);
    match src[start..end].rfind('@') {
        Some(at) if src[start..start + at].contains(':') => format!("{}{}", &src[..start], &src[start + at + 1..]),
        _ => src.to_string(),
    }
}

pub(crate) fn is_unc_target(raw: &str) -> bool {
    let path = crate::paths::strip_verbatim_prefix(&crate::images::percent_decode(LinkTarget::address(raw)));
    let starts_double_sep = |t: &str| {
        t.starts_with("//") || t.starts_with("\\\\") || t.starts_with("/\\") || t.starts_with("\\/")
    };
    if starts_double_sep(&path) {
        return true;
    }
    if path
        .as_bytes()
        .get(..5)
        .is_some_and(|b| b.eq_ignore_ascii_case(b"file:"))
    {
        let mut after = &path[5..];
        if after
            .as_bytes()
            .get(..12)
            .is_some_and(|b| b.eq_ignore_ascii_case(b"//localhost/"))
        {
            after = &after["//localhost".len()..];
        } else if let Some(rest) = after.strip_prefix("//") {
            if !rest.starts_with('/') && !has_drive(rest) {
                return true;
            }
            after = rest;
        }
        if starts_double_sep(after) {
            return true;
        }
        if let Some(after_one) = after.strip_prefix('/')
            && (after_one.starts_with('/') || after_one.starts_with('\\'))
        {
            return true;
        }
    }
    false
}

impl<'a> ExportContext<'a> {
    pub(crate) fn interactive_folds(&self) -> bool {
        self.opts.interactive_folds()
    }

    pub(crate) fn prefix_id(&self, raw: &str) -> String {
        match &self.id_prefix {
            Some(prefix) => format!("{prefix}-{raw}"),
            None => raw.to_string(),
        }
    }

    pub(crate) fn resolve_href(&mut self, raw_href: &str) -> LinkAction {
        if let Some(resolver) = self.link_resolver.as_deref_mut() {
            return resolver(raw_href);
        }
        let link = LinkTarget::read(raw_href);
        if link.place == Place::Own
            && let Some(anchor) = link.anchor.as_deref().map(str::trim).filter(|s| !s.is_empty())
            && let Some(table) = self.heading_table.as_deref()
        {
            let fn_index = &self.footnotes.index;
            let res = resolve_exported_fragment(
                &self.own_html_targets,
                |a| fn_index.has_anchor(a),
                table,
                anchor,
            );
            if let FragmentResolution::Exact(real) = res {
                return LinkAction::Keep(format!("#{real}"));
            }
        }
        LinkAction::Keep(raw_href.to_string())
    }

    /// The address a link of the text is written with, or `None` when only
    /// its words are kept.
    pub(crate) fn written_href(&mut self, raw_href: &str) -> Option<String> {
        match self.resolve_href(raw_href) {
            LinkAction::Keep(h) => {
                let kept = self.link_resolver.is_some() || !self.opts.pdf || is_pdf_kept_href(&h);
                kept.then_some(h)
            }
            LinkAction::Unwrap => {
                self.out_of_set_links += 1;
                None
            }
        }
    }

    /// `msg` with the note it is about, in an export of several.
    fn labelled(&self, msg: String) -> String {
        match &self.note_label {
            Some(lbl) if !lbl.is_empty() => tf!("{lbl}：{msg}", lbl => lbl, msg => msg),
            _ => msg,
        }
    }

    fn push_warning(&mut self, msg: String) {
        let msg = self.labelled(msg);
        self.warnings.push(msg);
    }

    /// Stands what `say` makes of its address in for a picture whose file is
    /// too large or cannot be read.
    fn leave_out_image(&mut self, src: &str, say: impl Fn(&str) -> String) -> String {
        self.leave_out_image_as(say(src), &say(&page_src(src)))
    }

    /// Notes why the picture `spec` is left out, for one whose address leads
    /// nowhere. The page shows its description, or the reason without one.
    fn leave_out_unusable_image(&mut self, spec: &ImageSpec, reason: &str) -> String {
        let src = spec.src.trim();
        let is_data = src.get(..5).is_some_and(|head| head.eq_ignore_ascii_case("data:"));
        let name = if is_data || src.len() > 300 { spec.alt.clone() } else { without_login(src) };
        let msg = if name.is_empty() {
            reason.to_string()
        } else {
            tf!("{lbl}：{msg}", lbl => name, msg => reason)
        };
        let shown = if spec.alt.is_empty() { reason } else { &spec.alt };
        self.leave_out_image_as(msg, shown)
    }

    /// Notes with `msg`, which names its file, that a picture is left out; the
    /// page has `shown` in its place. These come before the other warnings, in
    /// their own order: the message after an export quotes only the first.
    fn leave_out_image_as(&mut self, msg: String, shown: &str) -> String {
        let html = format!(r#"<span class="export-image-note">{}</span>"#, escape_html(shown));
        let msg = self.labelled(msg);
        self.warnings.insert(self.left_out_images, msg);
        self.left_out_images += 1;
        html
    }

    fn resolve_and_render_img_with_height(
        &mut self,
        spec: &ImageSpec,
        height: Option<&str>,
    ) -> Result<String, ExportError> {
        if is_unc_target(&spec.src) {
            let msg = tf!("暂不支持网络共享路径图片：{}", without_login(&spec.src));
            let shown = if spec.alt.is_empty() {
                tf!("暂不支持网络共享路径图片：{}", page_src(&spec.src))
            } else {
                tf!("{}（暂不支持网络共享路径图片）", spec.alt)
            };
            return Ok(self.leave_out_image_as(msg, &shown));
        }
        let note_path = self.opts.note_path.as_deref().unwrap_or_else(|| Path::new(""));
        let source = resolve_image_source(note_path, &spec.src);
        let (src_url, cached_css_w, is_external) = match source {
            ImageSource::Local(path) => {
                let canonical = if let Some((grants, lib_roots)) = self.image_auth {
                    let note_dir = self
                        .opts
                        .note_path
                        .as_deref()
                        .and_then(|p| p.parent())
                        .filter(|p| !p.as_os_str().is_empty());
                    let roots = note_dir.into_iter().chain(lib_roots.iter().map(PathBuf::as_path));
                    match crate::images::local_image_info(&path, roots, grants) {
                        Ok(info) if info.authorized => info.path,
                        Ok(_) => {
                            let msg = tf!("未授权访问图片：{}", spec.src);
                            let shown = if spec.alt.is_empty() {
                                tf!("未授权访问图片：{}", page_src(&spec.src))
                            } else {
                                tf!("{}（未授权访问图片）", spec.alt)
                            };
                            return Ok(self.leave_out_image_as(msg, &shown));
                        }
                        Err(LocalImageError::FileTypeOrSize) => {
                            return Ok(self.leave_out_image(&spec.src, |src| tf!("单张导出图片上限为 20 MB：{}", src)));
                        }
                        // Only the kind of error is known, for which there are no words but Rust's own.
                        Err(LocalImageError::Io(_)) => {
                            return Ok(self.leave_out_image(&spec.src, |src| tf!("读取导出图片失败：{}", src)));
                        }
                        Err(LocalImageError::Missing | LocalImageError::Extension) => {
                            let msg = tf!("找不到或不支持的图片：{}", spec.src);
                            let shown = if spec.alt.is_empty() {
                                tf!("找不到或不支持的图片：{}", page_src(&spec.src))
                            } else {
                                spec.alt.clone()
                            };
                            return Ok(self.leave_out_image_as(msg, &shown));
                        }
                    }
                } else {
                    path.clone()
                };

                if let Some(cached) = self.image_cache.as_deref().and_then(|c| c.get(&canonical)) {
                    self.embedded_images += 1;
                    if self.media_sink.is_some()
                        && cached.mime != "image/svg+xml"
                        && let Some(ext) = &cached.external_src
                    {
                        (format!("{}{}", self.media_root_prefix, ext), cached.css_w, true)
                    } else {
                        (format!("data:{};base64,{}", cached.mime, cached.b64), cached.css_w, false)
                    }
                } else {
                    if self.unique_image_reads >= self.max_images {
                        return Err(ExportError::new(t("导出图片数量超过上限（500 张）")));
                    }
                    let Ok(meta) = fs::metadata(&canonical) else {
                        let msg = tf!("找不到图片：{}", spec.src);
                        let shown = if spec.alt.is_empty() {
                            tf!("找不到图片：{}", page_src(&spec.src))
                        } else {
                            spec.alt.clone()
                        };
                        return Ok(self.leave_out_image_as(msg, &shown));
                    };
                    if !meta.is_file() || meta.len() > MAX_IMAGE_BYTES as u64 {
                        return Ok(self.leave_out_image(&spec.src, |src| tf!("单张导出图片上限为 20 MB：{}", src)));
                    }
                    let bytes = match fs::read(&canonical) {
                        Ok(b) => b,
                        Err(e) => {
                            return Ok(self.leave_out_image(&spec.src, |src| {
                                tf!("读取导出图片失败：{}", format!("{src}: {e}"))
                            }));
                        }
                    };
                    if bytes.len() > MAX_IMAGE_BYTES {
                        return Ok(self.leave_out_image(&spec.src, |src| tf!("导出图片过大：{}", src)));
                    }
                    let mime = mime_for_ext(&canonical).unwrap_or("application/octet-stream");
                    let density = image_density(&bytes);
                    let css_w = if density > 1.0 {
                        image_pixel_width(&bytes)
                            .map(|px_w| ((px_w as f32) / density).round() as u32)
                            .filter(|&w| w > 0)
                    } else {
                        None
                    };
                    self.embedded_images += 1;
                    self.unique_image_reads += 1;
                    if mime != "image/svg+xml"
                        && let Some(sink) = self.media_sink.as_deref_mut()
                    {
                        let orig_name = canonical.file_name().and_then(|n| n.to_str());
                        let url = sink(&bytes, orig_name, mime)?;
                        if let Some(cache) = self.image_cache.as_deref_mut() {
                            cache.insert(
                                canonical,
                                CachedExportImage {
                                    mime,
                                    b64: String::new(),
                                    external_src: Some(url.clone()),
                                    css_w,
                                },
                            );
                        }
                        (format!("{}{}", self.media_root_prefix, url), css_w, true)
                    } else {
                        let b64 = base64_encode(&bytes);
                        if let Some(cache) = self.image_cache.as_deref_mut() {
                            cache.insert(
                                canonical,
                                CachedExportImage {
                                    mime,
                                    b64: b64.clone(),
                                    external_src: None,
                                    css_w,
                                },
                            );
                        }
                        (format!("data:{mime};base64,{b64}"), css_w, false)
                    }
                }
            }
            ImageSource::DataUri { mime, bytes } => {
                if bytes.len() > MAX_IMAGE_BYTES {
                    return Err(ExportError::new(t("导出图片过大")));
                }
                let mime = mime.as_str();
                let b64 = base64_encode(&bytes);
                let density = image_density(&bytes);
                let css_w = if density > 1.0 {
                    image_pixel_width(&bytes)
                        .map(|px_w| ((px_w as f32) / density).round() as u32)
                        .filter(|&w| w > 0)
                } else {
                    None
                };
                (format!("data:{mime};base64,{b64}"), css_w, false)
            }
            ImageSource::RemoteDisabled { .. } => {
                let label = if spec.alt.is_empty() {
                    t("有一张图片无法嵌入（远程图片不联网下载）").to_string()
                } else {
                    tf!("{}（远程图片默认禁用）", spec.alt)
                };
                self.push_warning(label.clone());
                return Ok(format!(r#"<span class="export-image-note">{}</span>"#, escape_html(&label)));
            }
            ImageSource::Invalid { reason } => {
                if let Some(svg_res) = decode_svg_data_uri(&spec.src) {
                    match svg_res {
                        Ok(bytes) => {
                            if bytes.len() > MAX_IMAGE_BYTES {
                                return Ok(self.leave_out_unusable_image(spec, t("导出图片过大")));
                            }
                            let b64 = base64_encode(&bytes);
                            (format!("data:image/svg+xml;base64,{b64}"), None, false)
                        }
                        Err(svg_reason) => {
                            return Ok(self.leave_out_unusable_image(spec, svg_reason));
                        }
                    }
                } else {
                    return Ok(self.leave_out_unusable_image(spec, reason));
                }
            }
        };

        if !is_external {
            self.total_html_bytes = self.total_html_bytes.saturating_add(src_url.len());
            if self.total_html_bytes > self.max_html_bytes {
                return Err(html_too_large(self.note_label.is_none()));
            }
        }

        let mut attrs = format!(
            r#"src="{}" alt="{}""#,
            escape_html(&src_url),
            escape_html(&spec.alt)
        );
        if let Some(title) = &spec.title {
            attrs.push_str(&format!(r#" title="{}""#, escape_html(title)));
        }
        if let Some(w) = spec.width {
            let w_str = match w {
                ImageWidth::Percent(p) => {
                    if (p - p.round()).abs() < 0.05 {
                        format!("{}%", p.round() as i64)
                    } else {
                        format!("{p:.1}%")
                    }
                }
                ImageWidth::Pixels(px) => format!("{}", px.round() as i64),
            };
            attrs.push_str(&format!(r#" width="{w_str}""#));
        } else if height.is_none()
            && let Some(css_w) = cached_css_w
        {
            attrs.push_str(&format!(r#" style="width: {css_w}px;""#));
        }
        if let Some(h) = height {
            attrs.push_str(&format!(r#" height="{}""#, escape_html(h)));
        }
        Ok(format!("<img {attrs}>"))
    }
}

// ---------------------------------------------------------------------------
// Body rendering via pulldown-cmark + Electron structure
// ---------------------------------------------------------------------------

pub(crate) fn read_options() -> Options {
    let mut opts = Options::ENABLE_MATH
        | Options::ENABLE_TABLES
        | Options::ENABLE_STRIKETHROUGH
        | Options::ENABLE_TASKLISTS
        | Options::ENABLE_FOOTNOTES;
    if crate::read::cjk_emphasis() {
        opts |= Options::ENABLE_CJK_FRIENDLY_EMPHASIS;
    }
    opts
}

thread_local! {
    static EXPORT_CJK_MAP: std::cell::RefCell<Vec<(char, char)>> = const { std::cell::RefCell::new(Vec::new()) };
}

pub(crate) fn unmask(s: &str, marker: Option<char>) -> String {
    let pipe_fixed = match marker {
        Some(m) if s.contains(m) => std::borrow::Cow::Owned(s.replace(m, "|")),
        _ => std::borrow::Cow::Borrowed(s),
    };
    EXPORT_CJK_MAP.with(|map| {
        let map = map.borrow();
        if map.is_empty() {
            pipe_fixed.into_owned()
        } else {
            crate::read::unmask_cjk_punct(&pipe_fixed, &map)
        }
    })
}

pub(crate) fn skip_event(events: &[(Event<'_>, std::ops::Range<usize>)], i: usize) -> usize {
    let mut depth = 0usize;
    let mut j = i;
    while j < events.len() {
        match events[j].0 {
            Event::Start(_) => depth += 1,
            Event::End(_) => {
                depth -= 1;
                if depth == 0 {
                    return j + 1;
                }
            }
            _ if depth == 0 => return j + 1,
            _ => {}
        }
        j += 1;
    }
    j
}

struct SectionFrame {
    level: u8,
    folded: bool,
    heading_html: String,
    body_html: String,
}

fn flush_section(
    stack: &mut Vec<SectionFrame>,
    top_out: &mut String,
    interactive_folds: bool,
) {
    let Some(frame) = stack.pop() else { return };
    let rendered = if interactive_folds {
        let open = if frame.folded { "" } else { " open=\"\"" };
        format!(
            "<details class=\"note-section\"{open}><summary class=\"section-head\">{}</summary><div class=\"section-body\">{}</div></details>",
            frame.heading_html, frame.body_html
        )
    } else {
        format!(
            "<section class=\"note-section\">{}<div class=\"section-body\">{}</div></section>",
            frame.heading_html, frame.body_html
        )
    };
    if let Some(parent) = stack.last_mut() {
        parent.body_html.push_str(&rendered);
    } else {
        top_out.push_str(&rendered);
    }
}

fn emit_block_html(stack: &mut Vec<SectionFrame>, top_out: &mut String, html: &str) {
    if let Some(top) = stack.last_mut() {
        top.body_html.push_str(html);
    } else {
        top_out.push_str(html);
    }
}

pub(crate) struct CjkMapGuard(Vec<(char, char)>);
impl Drop for CjkMapGuard {
    fn drop(&mut self) {
        let prev = std::mem::take(&mut self.0);
        EXPORT_CJK_MAP.with(|c| c.replace(prev));
    }
}

fn with_prepared_cjk<R>(cjk_map: Vec<(char, char)>, f: impl FnOnce() -> R) -> R {
    let prev = EXPORT_CJK_MAP.with(|c| c.replace(cjk_map));
    let _guard = CjkMapGuard(prev);
    f()
}

fn trim_line_breaks_end(src: &str, from: usize, mut to: usize) -> usize {
    let b = src.as_bytes();
    while to > from && matches!(b[to - 1], b'\n' | b'\r') {
        to -= 1;
    }
    to
}

struct ParseBuf<'a> {
    in_table_cell: bool,
    parse_src: &'a str,
    orig_src: &'a str,
    marker: Option<char>,
    math_tokens: Option<&'a HashMap<usize, crate::mathdelim::MathToken>>,
    columns: &'a ColumnEvents<'a>,
    /// `markdown_labels` of the source.
    markdown_labels: &'a HashSet<usize>,
    /// Line starts of `orig_src`: masking a formula of several lines in `parse_src` takes its line breaks.
    line_starts: &'a crate::places::LineStarts,
    /// 0-based line offset preceding `parse_src` (whole note when `!in_footnote`,
    /// or footnote body when `in_footnote`).
    line_base: Option<usize>,
    in_footnote: bool,
}

impl ParseBuf<'_> {
    pub(crate) fn block_line(&self, byte_off: usize) -> Option<u32> {
        let base = self.line_base?;
        let rel = self.line_starts.line_of(byte_off) as usize;
        Some((base + rel) as u32)
    }

    pub(crate) fn whole_note_line(&self, byte_off: usize) -> Option<u32> {
        (!self.in_footnote).then(|| self.block_line(byte_off)).flatten()
    }
}

pub(crate) struct PreparedExport {
    pub(crate) orig_src: Arc<String>,
    pub(crate) parse_src: Arc<String>,
    pub(crate) marker: Option<char>,
    pub(crate) cjk_map: Vec<(char, char)>,
    pub(crate) math_tokens: Arc<HashMap<usize, crate::mathdelim::MathToken>>,
}

impl PreparedExport {
    fn events(&self) -> Vec<(Event<'_>, std::ops::Range<usize>)> {
        Parser::new_ext(&self.parse_src, read_options()).into_offset_iter().collect()
    }
}

fn prepare_export_source(src: &str) -> PreparedExport {
    let normalized;
    let work = if src.contains('\r') {
        normalized = src.replace("\r\n", "\n").replace('\r', "\n");
        normalized.as_str()
    } else {
        src
    };
    let masked = crate::table::mask_math_pipes(work);
    let base_src = masked.as_ref().map_or(work, |(m, _)| m.as_str());
    let cjk_masked = crate::read::mask_cjk_non_electron_punct(base_src);
    let orig = cjk_masked.as_ref().map_or(base_src, |(m, _)| m.as_str());
    let math_masked = crate::mathdelim::mask_for_export(orig);
    let (parse_s, tokens) = match math_masked {
        Some(m) => restore_raw_html_math(orig, m),
        None => (orig.to_string(), HashMap::new()),
    };
    PreparedExport {
        orig_src: Arc::new(orig.to_string()),
        parse_src: Arc::new(parse_s),
        marker: masked.as_ref().map(|(_, c)| *c),
        cjk_map: cjk_masked.map(|(_, m)| m).unwrap_or_default(),
        math_tokens: Arc::new(tokens),
    }
}

fn try_columns_parse(
    parse_src: &str,
    orig_src: &str,
    events: &[(Event<'_>, std::ops::Range<usize>)],
    scope_end: usize,
    i: usize,
    marker: Option<char>,
    columns: &ColumnEvents<'_>,
) -> Option<(Vec<(crate::columns::Column, usize)>, usize)> {
    if !matches!(events[i].0, Event::Start(Tag::HtmlBlock)) {
        return None;
    }
    let start = events[i].1.start.min(parse_src.len());
    let item = columns.list_columns.get(&start);
    let end_off = match item {
        Some((end, _)) => *end,
        None => start + columns.containers.len_at(start)?,
    };
    let next_i = columns.closing_sibling(parse_src, events, scope_end, i, start, end_off)?;
    let mut cols = match item {
        Some((_, cols)) => cols.clone(),
        None => columns.containers.parse_at_with_offsets(start, orig_src)?,
    };
    for (col, _) in &mut cols {
        col.body = unmask(&col.body, marker);
    }
    Some((cols, next_i))
}

fn try_columns_block(
    buf: &ParseBuf<'_>,
    events: &[(Event<'_>, std::ops::Range<usize>)],
    i: usize,
    ctx: &mut ExportContext<'_>,
) -> Result<Option<(String, usize)>, ExportError> {
    if ctx.footnotes.column_depth >= crate::columns::MAX_COL_DEPTH {
        return Ok(None);
    }
    let Some((cols, next_i)) = try_columns_parse(
        buf.parse_src,
        buf.orig_src,
        events,
        events.len(),
        i,
        buf.marker,
        buf.columns,
    ) else {
        return Ok(None);
    };
    let cols: Vec<(crate::columns::Column, Option<usize>)> = cols
        .into_iter()
        .map(|(col, start)| (col, buf.block_line(start).map(|l| (l - 1) as usize)))
        .collect();
    Ok(Some((render_columns(&cols, ctx)?, next_i)))
}

/// The source offsets of the HTML blocks that open a fold whose summary the
/// reader reads as Markdown. The CJK map of `prep` must be in place.
fn markdown_labels(
    prep: &PreparedExport,
    events: &[(Event<'_>, std::ops::Range<usize>)],
    columns: &ColumnEvents<'_>,
    footnotes: &FootnoteState,
) -> Arc<HashSet<usize>> {
    let folds = match footnotes.column_depth {
        _ if footnotes.inline_depth != 0 || footnotes.quote_depth > crate::quote::MAX_QUOTE_DEPTH => Vec::new(),
        0 => markdown_summary_folds(&prep.orig_src, events, prep.marker, &columns.containers),
        // The reader stops building columns at columns::MAX_COL_DEPTH.
        1..=crate::columns::MAX_COL_DEPTH => container_folds(&prep.orig_src, events, prep.marker, false).unwrap_or_default(),
        _ => Vec::new(),
    };
    Arc::new(folds.into_iter().map(|i| events[i].1.start).collect())
}

fn parse_nested_events<'a>(
    src: &'a str,
    ref_defs: &crate::refdefs::RefDefs,
    marker: Option<char>,
) -> Vec<(Event<'a>, std::ops::Range<usize>)> {
    if ref_defs.is_empty() {
        return Parser::new_ext(src, read_options()).into_offset_iter().collect();
    }
    let mut cb = |broken: pulldown_cmark::BrokenLink<'_>| {
        let key = unmask(&broken.reference, marker);
        ref_defs
            .get(&key)
            .map(|(dest, title)| (dest.to_string().into(), title.to_string().into()))
    };
    let mut events: Vec<_> =
        Parser::new_with_broken_link_callback(src, read_options(), Some(&mut cb))
            .into_offset_iter()
            .collect();
    // Whole-note definitions take precedence over any local definition seen in a reparsed fragment.
    for (event, _) in &mut events {
        if let Event::Start(
            Tag::Link { link_type, dest_url, title, id }
            | Tag::Image { link_type, dest_url, title, id },
        ) = event
            && matches!(link_type, LinkType::Reference | LinkType::Collapsed | LinkType::Shortcut)
        {
            let label = unmask(id, marker);
            if let Some((dest, t)) = ref_defs.get(&label) {
                *dest_url = dest.to_string().into();
                *title = t.to_string().into();
            }
        }
    }
    events
}

/// Whether a summary label can be rendered as Markdown (`is_summary_label`).
fn validate_inline_markdown(src: &str, markdown_label: bool, ref_defs: &crate::refdefs::RefDefs) -> bool {
    let src = src.trim();
    if src.is_empty() {
        return true;
    }
    if !src.contains('`') && has_fold_or_raw_text_html(src) {
        return false;
    }
    if src.contains("^[") && !src.contains(']') {
        return false;
    }
    let wrapped = format!("x {src}");
    let prep = prepare_export_source(&wrapped);
    let _cjk_guard = CjkMapGuard(EXPORT_CJK_MAP.with(|c| c.replace(prep.cjk_map.clone())));
    let events = parse_nested_events(&prep.parse_src, ref_defs, prep.marker);
    matches!(events.first().map(|(e, _)| e), Some(Event::Start(Tag::Paragraph)))
        && events.len() >= 2
        && skip_event(&events, 0) == events.len()
        && is_summary_label(&wrapped, &events[1..events.len() - 1], markdown_label)
}

/// Raw-HTML `<details><summary>` inline check shared with `rawview.rs`.
pub(crate) fn validate_compact_summary(src: &str) -> bool {
    validate_inline_markdown(src, false, &crate::refdefs::RefDefs::default())
}

fn render_inline_markdown(
    src: &str,
    place: Option<crate::footnotes::RefPlace>,
    ctx: &mut ExportContext<'_>,
) -> Result<String, ExportError> {
    let src = src.trim();
    if src.is_empty() {
        return Ok(String::new());
    }
    let wrapped = format!("x {src}");
    let prep = prepare_export_source(&wrapped);
    let prev_cjk = EXPORT_CJK_MAP.with(|c| c.replace(prep.cjk_map.clone()));
    let _cjk_guard = CjkMapGuard(prev_cjk);
    let events = part_events(&prep, &ctx.footnotes);
    let columns = ColumnEvents::new(&prep.parse_src, &prep.orig_src, &events);
    let empty_lines = crate::places::LineStarts::default();
    let buf = ParseBuf {
        in_table_cell: false,
        parse_src: &prep.parse_src,
        orig_src: &prep.orig_src,
        marker: prep.marker,
        math_tokens: Some(&prep.math_tokens),
        columns: &columns,
        markdown_labels: &HashSet::new(),
        line_starts: &empty_lines,
        line_base: None,
        in_footnote: ctx.footnotes.active_owner_is_some(),
    };
    let prev_place = ctx.footnotes.swap_place(place);
    let outer = std::mem::take(&mut ctx.left_out_closers);
    let rendered = render_inlines(&buf, &events[1..events.len() - 1], ctx);
    ctx.left_out_closers = outer;
    ctx.footnotes.restore_place(prev_place);
    let rendered = rendered?;
    Ok(rendered.strip_prefix("x ").unwrap_or(&rendered).to_string())
}

// A part of the note (a column, a quote without its markers, an inline
// footnote) is parsed on its own, and pulldown reads `[^x]` as a reference
// only when its input defines `x`. So each label of the note that the part
// uses but does not define gets a stand-in definition before the part's text
// (where no open fence or HTML block of the text can swallow it); the events
// before the text are left out, and the note's definitions keep the bodies,
// numbers and back links.
fn part_events<'a>(
    prep: &'a PreparedExport,
    footnotes: &FootnoteState,
) -> Vec<(Event<'a>, std::ops::Range<usize>)> {
    let events = parse_nested_events(&prep.parse_src, &footnotes.ref_defs, prep.marker);
    let mut known = HashSet::new();
    for (event, _) in &events {
        if let Event::Start(Tag::FootnoteDefinition(label)) = event {
            known.insert(unmask(label, prep.marker));
        }
    }
    let mut input = String::new();
    for part in prep.parse_src.split_inclusive(']') {
        let Some(at) = part.rfind("[^") else { continue };
        let Some(label) = crate::footnotes::parse_footnote_ref(&part[at..]) else { continue };
        let key = unmask(label, prep.marker);
        if footnotes.index.defined_labels().contains(&key) && known.insert(key) {
            input.push_str(&part[at..]);
            input.push_str(": x\n\n");
        }
    }
    if input.is_empty() {
        return events;
    }
    // A text that starts indented must not continue the last definition.
    input.push_str("---\n\n");
    let base = input.len();
    input.push_str(&prep.parse_src);
    parse_nested_events(&input, &footnotes.ref_defs, prep.marker)
        .into_iter()
        .filter(|(_, range)| range.start >= base)
        .map(|(event, range)| (event.into_static(), range.start - base..range.end - base))
        .collect()
}

pub(super) fn render_nested_markdown(
    src: &str,
    line_base: Option<usize>,
    ctx: &mut ExportContext<'_>,
) -> Result<String, ExportError> {
    if src.trim().is_empty() {
        return Ok(String::new());
    }
    let prep = prepare_export_source(src);
    let prev_cjk = EXPORT_CJK_MAP.with(|c| c.replace(prep.cjk_map.clone()));
    let _cjk_guard = CjkMapGuard(prev_cjk);
    let events = part_events(&prep, &ctx.footnotes);
    let columns = ColumnEvents::new(&prep.parse_src, &prep.orig_src, &events);
    let labels = markdown_labels(&prep, &events, &columns, &ctx.footnotes);
    let line_starts = if line_base.is_some() {
        crate::places::LineStarts::of(&prep.orig_src)
    } else {
        crate::places::LineStarts::default()
    };
    let buf = ParseBuf {
        in_table_cell: false,
        parse_src: &prep.parse_src,
        orig_src: &prep.orig_src,
        marker: prep.marker,
        math_tokens: Some(&prep.math_tokens),
        columns: &columns,
        markdown_labels: &labels,
        line_starts: &line_starts,
        line_base,
        in_footnote: ctx.footnotes.active_owner_is_some(),
    };
    render_block_sequence(&buf, &events, ctx)
}

pub(crate) fn with_export_events<R>(
    src: &str,
    f: impl FnOnce(&[(Event<'_>, std::ops::Range<usize>)]) -> R,
) -> R {
    let prep = prepare_export_source(src);
    with_prepared_cjk(prep.cjk_map.clone(), || f(&prep.events()))
}

pub(crate) fn render_markdown_body(src: &str, ctx: &mut ExportContext<'_>) -> Result<String, ExportError> {
    let ref_defs = crate::refdefs::extract(src);
    let prep = prepare_export_source(src);
    let events = prep.events();
    let columns = ColumnEvents::new(&prep.parse_src, &prep.orig_src, &events);

    ctx.footnotes.ref_defs = Arc::new(ref_defs);
    let prev_cjk = EXPORT_CJK_MAP.with(|c| c.replace(prep.cjk_map.clone()));
    let _cjk_guard = CjkMapGuard(prev_cjk);
    let labels = markdown_labels(&prep, &events, &columns, &ctx.footnotes);
    let owned_doc;
    let (body_doc, full_src) = match ctx.note_doc.as_ref() {
        Some(d) => (d, ctx.note_src.unwrap_or(src)),
        None => {
            owned_doc = crate::Document::open(src);
            (&owned_doc, src)
        }
    };
    let fn_index = ctx.footnote_index.take().unwrap_or_else(|| FootnoteIndex::build(body_doc));
    if ctx.heading_table.is_none() {
        ctx.heading_table = Some(Arc::new(crate::slug::HeadingTable::from_doc_and_source(body_doc, src)));
    }
    if ctx.link_resolver.is_none() {
        ctx.own_html_targets = HtmlTargets::of_with_footnotes(body_doc, &fn_index);
    }
    let leading_h1 = crate::outline::doc_leading_h1(body_doc);
    ctx.starts_with_h1 = leading_h1.is_some();
    let title_line = leading_h1.filter(|h| h.only).and_then(|h1| {
        let headings = ctx.heading_table.as_deref()?.headings();
        headings.iter().find(|h| h.path.steps.is_empty() && h.path.block == h1.block).map(|h| h.line)
    });
    ctx.footnotes.init(fn_index, body_doc, full_src);
    let line_starts = crate::places::LineStarts::of(&prep.orig_src);
    let buf = ParseBuf {
        in_table_cell: false,
        parse_src: &prep.parse_src,
        orig_src: &prep.orig_src,
        marker: prep.marker,
        math_tokens: Some(&prep.math_tokens),
        columns: &columns,
        markdown_labels: &labels,
        line_starts: &line_starts,
        line_base: Some(ctx.body_line_base),
        in_footnote: false,
    };

    let mut top_out = String::new();
    let mut stack: Vec<SectionFrame> = Vec::new();
    let mut pending_anchors: Vec<String> = Vec::new();
    let mut html_state = html_block_state(
        &buf,
        &events,
        ctx.footnotes.column_depth < crate::columns::MAX_COL_DEPTH,
        &ctx.footnotes.ref_defs,
    );
    // Section folds are named by position among the editor's section headings.
    let section_spans = std::mem::take(&mut ctx.section_spans);

    let mut i = 0;
    while i < events.len() {
        match &events[i].0 {
            Event::Start(Tag::Heading { level, .. }) => {
                let end = skip_event(&events, i);
                let lvl = *level as u8;
                let at = events[i].1.start;
                let place = ctx.footnotes.place_at(buf.block_line(at), crate::places::BlockRefKind::Heading);
                let prev_place = ctx.footnotes.swap_place(place);
                let outer = std::mem::take(&mut ctx.left_out_closers);
                let rendered = render_inlines_for_heading(&buf, &events[i + 1..end - 1], ctx);
                let closers = std::mem::replace(&mut ctx.left_out_closers, outer);
                ctx.footnotes.restore_place(prev_place);
                let (inner_html, plain_text, toc_label) = rendered?;
                let line = buf.whole_note_line(at);
                let id = line
                    .and_then(|ln| {
                        ctx.heading_table
                            .as_deref()
                            .and_then(|t| t.by_line(ln))
                            .map(|h| h.id.clone())
                    })
                    .map(|slug| ctx.prefix_id(&slug));
                let folded = section_spans.iter().position(|r| r.contains(&at)).is_some_and(|k| ctx.opts.folded_headings.contains(&k));
                let is_note_title = title_line.is_some() && line == title_line;

                let out_lvl = if is_note_title {
                    ctx.heading_title_level.unwrap_or(1)
                } else {
                    (lvl.saturating_add(ctx.heading_shift)).min(6)
                };

                if let Some(ref hid) = id
                    && (!plain_text.trim().is_empty() || toc_label.contains("<img"))
                {
                    ctx.headings.push(HeadingEntry {
                        id: hid.clone(),
                        level: out_lvl,
                        label_html: toc_label,
                    });
                }
                let id_attr = id
                    .as_deref()
                    .map(|hid| format!(" id=\"{}\"", escape_html(hid)))
                    .unwrap_or_default();

                if is_note_title {
                    for a in pending_anchors.drain(..) {
                        top_out.push_str(&a);
                    }
                    top_out.push_str(&format!(
                        "<h{out_lvl}{id_attr} class=\"note-title\">{}</h{out_lvl}>\n",
                        inner_html
                    ));
                } else if html_state.has_open_wrappers() {
                    for a in pending_anchors.drain(..) {
                        emit_block_html(&mut stack, &mut top_out, &a);
                    }
                    let mut html = format!("<h{out_lvl}{id_attr}>{inner_html}</h{out_lvl}>\n");
                    close_after_text(closers, &mut html_state, &mut html);
                    emit_block_html(&mut stack, &mut top_out, &html);
                } else {
                    let interactive = ctx.interactive_folds();
                    // Nest sections by their Markdown level, not the clamped HTML tag level,
                    // so a heading shift that clamps both H5 and H6 to <h6> keeps H6 inside H5.
                    while stack.last().is_some_and(|f| f.level >= lvl) {
                        flush_section(&mut stack, &mut top_out, interactive);
                    }
                    for a in pending_anchors.drain(..) {
                        emit_block_html(&mut stack, &mut top_out, &a);
                    }
                    let heading_html =
                        format!("<h{out_lvl}{id_attr}>{inner_html}</h{out_lvl}>");
                    stack.push(SectionFrame {
                        level: lvl,
                        folded,
                        heading_html,
                        body_html: String::new(),
                    });
                }
                i = end;
            }
            Event::Start(Tag::FootnoteDefinition(_)) => {
                i = skip_event(&events, i);
            }
            _ => {
                let (block_html, end) = if let Some((cols_html, next_i)) =
                    try_columns_block(&buf, &events, i, ctx)?
                {
                    (cols_html, next_i)
                } else {
                    render_next_block(&buf, &events, i, &mut html_state, ctx)?
                };
                if !block_html.is_empty() {
                    if is_anchor_only_html(&block_html) {
                        pending_anchors.push(block_html);
                    } else {
                        for a in pending_anchors.drain(..) {
                            emit_block_html(&mut stack, &mut top_out, &a);
                        }
                        emit_block_html(&mut stack, &mut top_out, &block_html);
                    }
                }
                i = end;
            }
        }
    }

    for a in pending_anchors.drain(..) {
        emit_block_html(&mut stack, &mut top_out, &a);
    }
    let mut html_tail = String::new();
    html_state.close_all(&mut html_tail);
    emit_block_html(&mut stack, &mut top_out, &html_tail);
    let interactive = ctx.interactive_folds();
    while !stack.is_empty() {
        flush_section(&mut stack, &mut top_out, interactive);
    }

    ctx.footnotes.clear_places();
    let fn_count = ctx.footnotes.index.entries.len();
    let mut fn_bodies = Vec::with_capacity(fn_count);
    for fn_idx in 0..fn_count {
        let n = fn_idx + 1;
        let body = if ctx.footnotes.index.is_inline(n) {
            let blocks = ctx.footnotes.index.entries[fn_idx].blocks.clone();
            render_model_blocks(&blocks, n, ctx)?
        } else if let Some(def_src) = ctx.footnotes.index.def_body(n).map(str::to_owned) {
            ctx.footnotes.enter_footnote_body(n, &def_src);
            let res = render_nested_markdown(&def_src, Some(0), ctx);
            ctx.footnotes.leave_footnote_body();
            res?
        } else {
            String::new()
        };
        fn_bodies.push(body);
    }

    if fn_count > 0 {
        top_out.push_str("<hr class=\"footnotes-sep\">\n<section class=\"footnotes\">\n<ol class=\"footnotes-list\">\n");
        for (idx, body) in fn_bodies.into_iter().enumerate() {
            let n = idx + 1;
            let fn_id = ctx.prefix_id(&FootnoteIndex::note_id(n));
            let backref_html = ctx
                .footnotes
                .index
                .backref_ids(n)
                .into_iter()
                .map(|raw| {
                    let ref_id = ctx.prefix_id(&raw);
                    format!("<a href=\"#{ref_id}\" class=\"footnote-backref\">\u{21a9}\u{fe0e}</a>")
                })
                .collect::<Vec<_>>()
                .join(" ");
            let trimmed_end = body.trim_end();
            let with_backref = if let Some(prefix) = trimmed_end.strip_suffix("</p>") {
                format!("{prefix} {backref_html}</p>{}", &body[trimmed_end.len()..])
            } else {
                format!("{body}{backref_html}")
            };
            top_out.push_str(&format!(
                "<li id=\"{fn_id}\" class=\"footnote-item\">{with_backref}</li>\n"
            ));
        }
        top_out.push_str("</ol>\n</section>\n");
    }

    Ok(top_out)
}

fn is_anchor_only_html(html: &str) -> bool {
    let t = html.trim();
    t.starts_with("<p class=\"anchor-only\">") && t.ends_with("</p>")
}

/// The state to render the HTML blocks of a sequence with, which knows the
/// folds no `</details>` closes. `split_columns` tracks whether column
/// nesting is still below `columns::MAX_COL_DEPTH`.
fn html_block_state(
    buf: &ParseBuf<'_>,
    events: &[(Event<'_>, std::ops::Range<usize>)],
    split_columns: bool,
    ref_defs: &crate::refdefs::RefDefs,
) -> HtmlBlockState {
    let opens_fold = |html: &str| html.as_bytes().windows(8).any(|w| w.eq_ignore_ascii_case(b"<details"));
    if !events.iter().any(|(event, _)| matches!(event, Event::Html(html) if opens_fold(html))) {
        return HtmlBlockState::default();
    }
    let mut state = HtmlBlockState::default();
    let mut i = 0;
    while i < events.len() {
        if !matches!(events[i].0, Event::Start(Tag::HtmlBlock)) {
            let end = skip_event(events, i);
            if matches!(events[i].0, Event::Start(Tag::Paragraph | Tag::Heading { .. })) {
                state.track_text(
                    &events[i + 1..end - 1],
                    buf.marker,
                    matches!(events[i].0, Event::Start(Tag::Heading { .. })),
                );
            }
            i = end;
        } else if split_columns
            && let Some((_, next)) = try_columns_parse(
                buf.parse_src,
                buf.orig_src,
                events,
                events.len(),
                i,
                buf.marker,
                buf.columns,
            )
        {
            i = next;
        } else {
            let (raw, end, _) = joined_html_block(events, i, buf.marker);
            if crate::columns::parse(raw.trim()).is_none() {
                let block = events[i].1.start;
                state.track(&raw, block, buf.markdown_labels.contains(&block), ref_defs);
            }
            i = end;
        }
    }
    state.into_start()
}

fn display_math_block_tex(
    buf: &ParseBuf<'_>,
    ev: &Event<'_>,
    r: &std::ops::Range<usize>,
    tight_item: bool,
    opens: bool,
) -> Option<String> {
    let Event::DisplayMath(tex) = ev else { return None };
    let tok = buf.math_tokens.and_then(|m| m.get(&r.start));
    if !crate::read::math_splits_paragraph(buf.parse_src, r, tok, tight_item, opens) {
        return None;
    }
    match tok {
        Some(tok) => Some(unmask(&tok.tex, buf.marker)),
        None => Some(unmask(tex, buf.marker).trim().to_string()),
    }
}

fn render_split_inlines(
    buf: &ParseBuf<'_>,
    inner_ev: &[(Event<'_>, std::ops::Range<usize>)],
    wrap_p: bool,
    tight_item: bool,
    mut outer_html: Option<&mut HtmlBlockState>,
    ctx: &mut ExportContext<'_>,
) -> Result<String, ExportError> {
    let splits: Vec<(usize, String)> = inner_ev
        .iter()
        .enumerate()
        .filter_map(|(k, (ev, r))| {
            display_math_block_tex(buf, ev, r, tight_item, k == 0).map(|tex| (k, tex))
        })
        .collect();
    if splits.is_empty() {
        if let Some(img_para) = try_render_image_paragraph(buf, inner_ev, ctx, wrap_p)? {
            return Ok(img_para);
        }
        let para_line = inner_ev.first().and_then(|(_, r)| buf.block_line(r.start));
        let place = ctx.footnotes.place_at(para_line, crate::places::BlockRefKind::Paragraph);
        let prev_place = ctx.footnotes.swap_place(place);
        let mut html_state = HtmlBlockState::default();
        let res = if wrap_p {
            render_inlines_with(buf, inner_ev, ctx, &mut html_state, outer_html).map(|html| {
                if is_only_link_targets(&html) {
                    format!("<p class=\"anchor-only\">{html}</p>\n")
                } else {
                    format!("<p>{html}</p>\n")
                }
            })
        } else {
            render_inlines_with(buf, inner_ev, ctx, &mut html_state, outer_html)
        };
        ctx.footnotes.restore_place(prev_place);
        return res;
    }

    let mut out = String::new();
    let mut seg_start = 0usize;
    let mut html_state = HtmlBlockState::default();
    let flush_seg = |slice: &[(Event<'_>, std::ops::Range<usize>)],
                     out: &mut String,
                     ctx: &mut ExportContext<'_>,
                     html_state: &mut HtmlBlockState,
                     outer_html: &mut Option<&mut HtmlBlockState>|
     -> Result<(), ExportError> {
        let mut a = 0usize;
        let mut b = slice.len();
        while a < b && matches!(slice[a].0, Event::SoftBreak | Event::HardBreak) {
            a += 1;
        }
        while b > a && matches!(slice[b - 1].0, Event::SoftBreak | Event::HardBreak) {
            b -= 1;
        }
        if a < b {
            let sub = &slice[a..b];
            if let Some(img_para) = try_render_image_paragraph(buf, sub, ctx, wrap_p)? {
                out.push_str(&img_para);
                return Ok(());
            }
            let para_line = sub.first().and_then(|(_, r)| buf.block_line(r.start));
            let place = ctx.footnotes.place_at(para_line, crate::places::BlockRefKind::Paragraph);
            let prev_place = ctx.footnotes.swap_place(place);
            let res = if wrap_p {
                render_inlines_with(buf, sub, ctx, html_state, outer_html.as_deref_mut()).map(|html| {
                    if is_only_link_targets(&html) {
                        out.push_str(&format!("<p class=\"anchor-only\">{html}</p>\n"));
                    } else {
                        out.push_str(&format!("<p>{html}</p>\n"));
                    }
                })
            } else {
                render_inlines_with(buf, sub, ctx, html_state, outer_html.as_deref_mut()).map(|html| {
                    out.push_str(&html);
                    out.push('\n');
                })
            };
            ctx.footnotes.restore_place(prev_place);
            res?;
        }
        Ok(())
    };

    for (k, tex) in splits {
        flush_seg(&inner_ev[seg_start..k], &mut out, ctx, &mut html_state, &mut outer_html)?;
        let f = ctx.formulas.render(tex.trim(), true);
        if let Some(w) = f.warning {
            ctx.push_warning(w);
        }
        out.push_str(&format!("<div class=\"math-block\">{}</div>\n", f.html));
        seg_start = k + 1;
    }
    flush_seg(&inner_ev[seg_start..], &mut out, ctx, &mut html_state, &mut outer_html)?;
    Ok(out)
}

fn raw_html_block(events: &[(Event<'_>, std::ops::Range<usize>)]) -> String {
    events.iter()
        .filter_map(|(event, _)| match event {
            Event::Html(html) => Some(&**html),
            _ => None,
        })
        .collect()
}

fn joined_html_block(
    events: &[(Event<'_>, std::ops::Range<usize>)],
    start: usize,
    marker: Option<char>,
) -> (String, usize, usize) {
    let mut end = skip_event(events, start);
    let mut raw = unmask(&raw_html_block(&events[start + 1..end - 1]), marker);
    let mut last_block_start = 0;
    let mut joined = 1usize;
    // A blank line can split a details opener from its first child.
    while matches!(events.get(end), Some((Event::Start(Tag::HtmlBlock), _)))
        && ends_with_joinable_details_opener(&raw[last_block_start..])
    {
        let next_end = skip_event(events, end);
        let next_block = unmask(&raw_html_block(&events[end + 1..next_end - 1]), marker);
        if !starts_with_summary_opener(&next_block) {
            break;
        }
        raw.truncate(raw.trim_end().len());
        raw.push('\n');
        last_block_start = raw.len();
        raw.push_str(next_block.trim_start());
        end = next_end;
        joined += 1;
    }
    (raw, end, joined)
}

fn render_next_block(
    buf: &ParseBuf<'_>,
    events: &[(Event<'_>, std::ops::Range<usize>)],
    start: usize,
    html_state: &mut HtmlBlockState,
    ctx: &mut ExportContext<'_>,
) -> Result<(String, usize), ExportError> {
    if matches!(events[start].0, Event::Start(Tag::HtmlBlock)) {
        let (raw, end, _) = joined_html_block(events, start, buf.marker);
        let block = events[start].1.start;
        let markdown_label = buf.markdown_labels.contains(&block);
        let loc = HtmlBlockLoc::ByLine(buf.block_line(block));
        return Ok((render_html_block(&raw, block, markdown_label, html_state, loc, ctx)?, end));
    }
    let end = skip_event(events, start);
    let outer = std::mem::take(&mut ctx.left_out_closers);
    let html = render_single_block(buf, &events[start..end], html_state, ctx);
    let closers = std::mem::replace(&mut ctx.left_out_closers, outer);
    let mut html = html?;
    if matches!(events[start].0, Event::Start(Tag::Paragraph | Tag::Heading { .. })) {
        close_after_text(closers, html_state, &mut html);
    }
    Ok((html, end))
}

/// Closes what the text of a paragraph or heading ended of the blocks before it.
fn close_after_text(closers: Vec<String>, html_state: &mut HtmlBlockState, html: &mut String) {
    for name in closers {
        if html_state.close(&name, html) {
            html.push_str(&format!("</{name}>\n"));
        }
    }
}

fn render_single_block(
    buf: &ParseBuf<'_>,
    events: &[(Event<'_>, std::ops::Range<usize>)],
    html_state: &mut HtmlBlockState,
    ctx: &mut ExportContext<'_>,
) -> Result<String, ExportError> {
    if events.is_empty() {
        return Ok(String::new());
    }
    let marker = buf.marker;
    match &events[0].0 {
        Event::Start(Tag::Paragraph) => {
            let inner_ev = &events[1..events.len() - 1];
            render_split_inlines(buf, inner_ev, true, false, Some(html_state), ctx)
        }
        Event::Start(Tag::Heading { level, .. }) => {
            let lvl = (*level as u8).saturating_add(ctx.heading_shift).min(6);
            let at = events[0].1.start;
            let place = ctx.footnotes.place_at(buf.block_line(at), crate::places::BlockRefKind::Heading);
            let prev_place = ctx.footnotes.swap_place(place);
            let rendered = render_inlines_for_heading(buf, &events[1..events.len() - 1], ctx);
            ctx.footnotes.restore_place(prev_place);
            let (inner_html, plain, toc_label) = rendered?;
            let id = buf
                .whole_note_line(at)
                .and_then(|ln| {
                    ctx.heading_table
                        .as_deref()
                        .and_then(|t| t.by_line(ln))
                        .map(|h| h.id.clone())
                })
                .map(|slug| ctx.prefix_id(&slug));
            if let Some(ref hid) = id
                && (!plain.trim().is_empty() || toc_label.contains("<img"))
            {
                ctx.headings.push(HeadingEntry {
                    id: hid.clone(),
                    level: lvl,
                    label_html: toc_label,
                });
            }
            let id_attr = id
                .as_deref()
                .map(|hid| format!(" id=\"{}\"", escape_html(hid)))
                .unwrap_or_default();
            Ok(format!("<h{lvl}{id_attr}>{inner_html}</h{lvl}>\n"))
        }
        Event::Start(Tag::BlockQuote(_)) => {
            if let Some(html) = try_reparsed_quote(buf, events, 0, events.len(), ctx)? {
                return Ok(html);
            }
            let sub = &events[1..events.len() - 1];
            let split_cols = ctx.footnotes.column_depth < crate::columns::MAX_COL_DEPTH;
            let saved = ctx.footnotes.quote_depth;
            ctx.footnotes.quote_depth = saved + 1;
            let res = run_seq_frames(
                buf,
                SeqFrame::Blocks {
                    events: sub, i: 0, out: String::new(), is_quote: true,
                    html_state: html_block_state(buf, sub, split_cols, &ctx.footnotes.ref_defs),
                },
                ctx,
            );
            ctx.footnotes.quote_depth = saved;
            res
        }
        Event::Start(Tag::CodeBlock(kind)) => {
            let lang = match kind {
                CodeBlockKind::Fenced(info) => {
                    let first = info.split(|c: char| c.is_ascii_whitespace() || c == ',').next().unwrap_or("");
                    unmask(first, marker)
                }
                CodeBlockKind::Indented => String::new(),
            };
            let mut code = String::new();
            for (ev, r) in &events[1..events.len() - 1] {
                if let Event::Text(t) = ev {
                    let mut text = unmask(t, marker);
                    if text.contains("$$")
                        && let Some(tokens) = buf.math_tokens
                    {
                        for (&tok_start, tok) in tokens {
                            if tok_start >= r.start
                                && tok.end <= r.end
                                && let Some(masked_slice) = buf.parse_src.get(tok_start..tok.end)
                                && let Some(orig_slice) = buf.orig_src.get(tok_start..tok.end)
                                && !orig_slice.contains('\n')
                                && text.contains(masked_slice)
                            {
                                text = text.replace(masked_slice, &unmask(orig_slice, marker));
                            }
                        }
                    }
                    code.push_str(&text);
                }
            }
            if lang.get(..7).is_some_and(|head| head.eq_ignore_ascii_case("mermaid"))
                && !lang[7..].chars().next().is_some_and(|c| c.is_alphanumeric() || c == '_')
            {
                let source = escape_html(&code);
                return Ok(match ctx.assets.mermaid_svg(&code) {
                    Some(Ok(svg)) => format!(
                        "<pre class=\"diagram-host\"><code class=\"language-mermaid\" hidden>{source}</code><div class=\"diagram\">{svg}</div></pre>\n"
                    ),
                    Some(Err(message)) => {
                        let error = escape_html(&message);
                        ctx.warnings.push(message);
                        format!(
                            "<pre><code class=\"language-mermaid\">{source}</code><div class=\"diagram-error\">{error}</div></pre>\n"
                        )
                    }
                    None => format!("<pre><code class=\"language-mermaid\">{source}</code></pre>\n"),
                });
            }
            let body = if !lang.is_empty() {
                ctx.highlighter
                    .highlight(&lang, &code)
                    .unwrap_or_else(|| escape_html(&code))
            } else {
                escape_html(&code)
            };
            if lang.is_empty() {
                Ok(format!("<pre><code>{body}</code></pre>\n"))
            } else {
                Ok(format!(
                    "<pre><code class=\"language-{}\">{body}</code></pre>\n",
                    escape_html(&lang)
                ))
            }
        }
        Event::Start(Tag::List(start)) => {
            run_seq_frames(
                buf,
                SeqFrame::List {
                    start: *start, events: &events[1..events.len() - 1],
                    i: 0, items_html: Vec::new(), has_task: false, is_tight: true,
                },
                ctx,
            )
        }
        Event::Start(Tag::Table(aligns)) => {
            let table_path = ctx.footnotes.path_at(
                buf.block_line(events[0].1.start),
                crate::places::BlockRefKind::Table,
            );
            render_table(buf, aligns, &events[1..events.len() - 1], table_path, ctx)
        }
        Event::Rule => Ok("<hr>\n".to_string()),
        Event::Html(h) => {
            let raw = unmask(h, marker);
            let block = events[0].1.start;
            let loc = HtmlBlockLoc::ByLine(buf.block_line(block));
            render_html_block(&raw, block, false, html_state, loc, ctx)
        }
        Event::DisplayMath(tex) => {
            let raw_tex = unmask(tex, marker);
            let f = ctx.formulas.render(raw_tex.trim(), true);
            if let Some(w) = f.warning {
                ctx.warnings.push(w);
            }
            Ok(format!("<div class=\"math-block\">{}</div>\n", f.html))
        }
        Event::Start(Tag::FootnoteDefinition(_)) => Ok(String::new()),
        _ => Ok(String::new()),
    }
}

/// A list item's own blocks (paragraphs, rules, HTML blocks, math blocks,
/// nested lists, code, quotes, tables) as opposed to inline spans, which stay
/// in the item's inline run.
fn is_block_start(ev: &Event<'_>) -> bool {
    matches!(
        ev,
        Event::Rule | Event::Html(_)
    ) || matches!(
        ev,
        Event::Start(tag) if !matches!(
            tag,
            Tag::Emphasis
                | Tag::Strong
                | Tag::Strikethrough
                | Tag::Subscript
                | Tag::Superscript
                | Tag::Link { .. }
                | Tag::Image { .. }
        )
    )
}

fn render_table(
    buf: &ParseBuf<'_>,
    aligns: &[Alignment],
    events: &[(Event<'_>, std::ops::Range<usize>)],
    table_path: Option<crate::edit::TextPath>,
    ctx: &mut ExportContext<'_>,
) -> Result<String, ExportError> {
    // A blank header row is left out and a row-header first column is
    // written as `<th scope="row">`, by the rule the views share
    // (`crate::table`).
    let (blank_header, row_header) = table_head_rules(buf, events);
    let cell_buf = ParseBuf { in_table_cell: true, ..*buf };
    let mut head_html = String::new();
    let mut body_html = String::new();
    let mut cell_rows: Vec<Vec<String>> = Vec::new();
    let mut row_ix = 1usize;
    let mut i = 0;

    let align_attr = |col: usize| -> &'static str {
        match aligns.get(col).copied().unwrap_or(Alignment::None) {
            Alignment::Left => " style=\"text-align:left\"",
            Alignment::Center => " style=\"text-align:center\"",
            Alignment::Right => " style=\"text-align:right\"",
            Alignment::None => "",
        }
    };

    while i < events.len() {
        match &events[i].0 {
            Event::Start(Tag::TableHead) => {
                let end = skip_event(events, i);
                let mut col = 0usize;
                let mut row_cells = Vec::new();
                let mut row_html = String::from("<tr>\n");
                let mut j = i + 1;
                while j < end - 1 {
                    if let Event::Start(Tag::TableCell) = events[j].0 {
                        let cend = skip_event(events, j);
                        let cell_events = &events[j + 1..cend - 1];
                        let cell = match try_render_image_paragraph(&cell_buf, cell_events, ctx, false)? {
                            Some(fig) => fig.trim_end().to_string(),
                            None => {
                                let cell_place = table_path.as_ref().map(|p| {
                                    ctx.footnotes.make_place(crate::edit::TextPath {
                                        cell: Some((0, col)),
                                        ..p.clone()
                                    })
                                });
                                let prev_place = ctx.footnotes.swap_place(cell_place);
                                let outer = std::mem::take(&mut ctx.left_out_closers);
                                let res = render_inlines(&cell_buf, cell_events, ctx);
                                ctx.left_out_closers = outer;
                                ctx.footnotes.restore_place(prev_place);
                                res?
                            }
                        };
                        row_html.push_str(&format!("<th{}>{cell}</th>\n", align_attr(col)));
                        row_cells.push(cell);
                        col += 1;
                        j = cend;
                    } else {
                        j += 1;
                    }
                }
                row_html.push_str("</tr>\n");
                if !blank_header {
                    head_html.push_str(&format!("<thead>\n{row_html}</thead>\n"));
                    cell_rows.push(row_cells);
                }
                i = end;
            }
            Event::Start(Tag::TableRow) => {
                let end = skip_event(events, i);
                let cur_row = row_ix;
                row_ix += 1;
                let mut col = 0usize;
                let mut row_cells = Vec::new();
                let mut row_html = String::from("<tr>\n");
                let mut j = i + 1;
                while j < end - 1 {
                    if let Event::Start(Tag::TableCell) = events[j].0 {
                        let cend = skip_event(events, j);
                        let cell_events = &events[j + 1..cend - 1];
                        let cell = match try_render_image_paragraph(&cell_buf, cell_events, ctx, false)? {
                            Some(fig) => fig.trim_end().to_string(),
                            None => {
                                let cell_place = table_path.as_ref().map(|p| {
                                    ctx.footnotes.make_place(crate::edit::TextPath {
                                        cell: Some((cur_row, col)),
                                        ..p.clone()
                                    })
                                });
                                let prev_place = ctx.footnotes.swap_place(cell_place);
                                let outer = std::mem::take(&mut ctx.left_out_closers);
                                let res = render_inlines(&cell_buf, cell_events, ctx);
                                ctx.left_out_closers = outer;
                                ctx.footnotes.restore_place(prev_place);
                                res?
                            }
                        };
                        if row_header && col == 0 {
                            row_html.push_str(&format!("<th scope=\"row\"{}>{cell}</th>\n", align_attr(col)));
                        } else {
                            row_html.push_str(&format!("<td{}>{cell}</td>\n", align_attr(col)));
                        }
                        row_cells.push(cell);
                        col += 1;
                        j = cend;
                    } else {
                        j += 1;
                    }
                }
                row_html.push_str("</tr>\n");
                body_html.push_str(&row_html);
                cell_rows.push(row_cells);
                i = end;
            }
            _ => i += 1,
        }
    }

    let body = if body_html.is_empty() {
        String::new()
    } else {
        format!("<tbody>\n{body_html}</tbody>\n")
    };
    let full = if ctx.opts.table_width == ExportTableWidth::Full {
        " folio-table-full"
    } else {
        ""
    };
    let compact = ctx.opts.reading_style == ExportReadingStyle::Compact;
    let (table_open, colgroup) = match crate::tablewidths::export_table_layout(&cell_rows, compact) {
        Some(layout) => {
            let cols: String = layout.pcts.iter().map(|p| format!("<col style=\"width:{p:.2}%\">")).collect();
            (
                format!(
                    "<table class=\"reading-columns\" style=\"--table-min-width:{:.2}em;--table-print-scale:{:.3}\">",
                    layout.min_width_em, layout.print_scale
                ),
                format!("<colgroup>{cols}</colgroup>\n"),
            )
        }
        None => ("<table>".to_string(), String::new()),
    };
    Ok(format!(
        "<div class=\"table-scroll folio-table-{}{full}\" role=\"region\" aria-label=\"{}\">{table_open}\n{colgroup}{head_html}{body}</table>\n</div>\n",
        ctx.opts.table_style.as_str(),
        escape_html(t("表格，可横向滚动")),
    ))
}

pub(crate) fn heading_plain_text(
    events: &[(Event<'_>, std::ops::Range<usize>)],
    marker: Option<char>,
    math_tokens: Option<&HashMap<usize, crate::mathdelim::MathToken>>,
) -> String {
    let mut plain = String::new();
    for (ev, r) in events {
        match ev {
            Event::Text(t) | Event::Code(t) | Event::InlineMath(t) => {
                plain.push_str(&unmask(t, marker));
            }
            Event::DisplayMath(t) => {
                if let Some(tok) = math_tokens.and_then(|m| m.get(&r.start)) {
                    if matches!(
                        tok.kind,
                        crate::mathdelim::MathTokenKind::InlineParen
                            | crate::mathdelim::MathTokenKind::Display
                    ) {
                        plain.push_str(&unmask(&tok.tex, marker));
                    }
                } else {
                    plain.push_str(&unmask(t, marker));
                }
            }
            Event::SoftBreak | Event::HardBreak => plain.push(' '),
            _ => {}
        }
    }
    plain
}

fn render_inlines_for_heading(
    buf: &ParseBuf<'_>,
    events: &[(Event<'_>, std::ops::Range<usize>)],
    ctx: &mut ExportContext<'_>,
) -> Result<(String, String, String), ExportError> {
    let mut html_state = HtmlBlockState::in_heading();
    let html = render_inlines_with(buf, events, ctx, &mut html_state, None)?;
    let plain = heading_plain_text(events, buf.marker, buf.math_tokens);
    let toc_label = strip_links_and_ids(&html);
    Ok((html, plain, toc_label))
}

fn strip_links_and_ids(html: &str) -> String {
    let mut out = String::with_capacity(html.len());
    for part in split_tags_and_text(html) {
        if part.starts_with('<') && part.ends_with('>') {
            let lower = part.to_ascii_lowercase();
            if lower.starts_with("<a ") || lower == "<a>" || lower == "</a>" {
                continue;
            }
            out.push_str(&strip_id_attr(part));
        } else {
            out.push_str(part);
        }
    }
    out
}

fn strip_id_attr(tag: &str) -> String {
    if !tag.to_ascii_lowercase().contains("id=") {
        return tag.to_string();
    }
    let mut out = String::with_capacity(tag.len());
    let bytes = tag.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if (bytes[i] == b'i' || bytes[i] == b'I')
            && i > 0
            && bytes[i - 1].is_ascii_whitespace()
            && tag[i..].to_ascii_lowercase().starts_with("id=")
        {
            let mut j = i + 3;
            if j < bytes.len() && (bytes[j] == b'"' || bytes[j] == b'\'') {
                let q = bytes[j];
                j += 1;
                while j < bytes.len() && bytes[j] != q {
                    j += 1;
                }
                if j < bytes.len() {
                    j += 1;
                }
            } else {
                while j < bytes.len() && !bytes[j].is_ascii_whitespace() && bytes[j] != b'>' {
                    j += 1;
                }
            }
            if out.ends_with(' ') {
                out.pop();
            }
            i = j;
            continue;
        }
        let ch = tag[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

fn render_inlines(
    buf: &ParseBuf<'_>,
    events: &[(Event<'_>, std::ops::Range<usize>)],
    ctx: &mut ExportContext<'_>,
) -> Result<String, ExportError> {
    let mut html_state = HtmlBlockState::default();
    render_inlines_with(buf, events, ctx, &mut html_state, None)
}

fn render_inlines_with(
    buf: &ParseBuf<'_>,
    events: &[(Event<'_>, std::ops::Range<usize>)],
    ctx: &mut ExportContext<'_>,
    html_state: &mut HtmlBlockState,
    mut outer_html: Option<&mut HtmlBlockState>,
) -> Result<String, ExportError> {
    let closed_folds = closed_inline_folds(events);
    let marker = buf.marker;
    let mut out = String::new();
    let mut i = 0;
    let mut link_emitted: Vec<bool> = Vec::new();
    let mut link_depth = 0usize;

    while i < events.len() {
        match &events[i].0 {
            Event::Text(t) => {
                let mut s = unmask(t, marker);
                while let Some((Event::Text(next_t), _)) = events.get(i + 1) {
                    s.push_str(&unmask(next_t, marker));
                    i += 1;
                }
                if link_depth == 0 && !html_state.has_live("a") {
                    out.push_str(&linkify_bare_urls(&s));
                } else {
                    out.push_str(&escape_html(&s));
                }
            }
            Event::Code(t) => out.push_str(&format!("<code>{}</code>", escape_html(&unmask(t, marker)))),
            Event::InlineMath(tex) => {
                let raw = unmask(tex, marker);
                let f = ctx.formulas.render(&raw, false);
                if let Some(w) = f.warning {
                    ctx.push_warning(w);
                }
                out.push_str(&format!("<span class=\"formula\">{}</span>", f.html));
            }
            Event::DisplayMath(tex) => {
                let r_start = events[i].1.start;
                match buf.math_tokens.and_then(|m| m.get(&r_start)) {
                    Some(tok) if tok.kind == crate::mathdelim::MathTokenKind::InlineFootnote => {
                        let raw_src = unmask(&buf.orig_src[r_start..tok.end], marker);
                        if let Some(fref) = ctx.footnotes.next_ref_at(&raw_src) {
                            let fn_id = ctx.prefix_id(&FootnoteIndex::note_id(fref.num));
                            let ref_id = ctx.prefix_id(&fref.backref_id);
                            out.push_str(&format!(
                                "<sup class=\"footnote-ref\"><a href=\"#{fn_id}\" id=\"{ref_id}\">[{}]</a></sup>",
                                fref.num
                            ));
                        } else {
                            out.push_str(&escape_html(&raw_src));
                        }
                    }
                    Some(tok) if tok.kind == crate::mathdelim::MathTokenKind::InlineParen => {
                        let raw = unmask(&tok.tex, marker);
                        let f = ctx.formulas.render(&raw, false);
                        if let Some(w) = f.warning {
                            ctx.push_warning(w);
                        }
                        out.push_str(&format!("<span class=\"formula\">{}</span>", f.html));
                    }
                    Some(tok) if tok.kind == crate::mathdelim::MathTokenKind::Display => {
                        let raw = unmask(&tok.tex, marker);
                        let f = ctx.formulas.render(&raw, true);
                        if let Some(w) = f.warning {
                            ctx.push_warning(w);
                        }
                        out.push_str(&format!("<span class=\"formula\">{}</span>", f.html));
                    }
                    _ => {
                        let raw = unmask(tex, marker);
                        let f = ctx.formulas.render(&raw, true);
                        if let Some(w) = f.warning {
                            ctx.push_warning(w);
                        }
                        out.push_str(&format!("<span class=\"formula\">{}</span>", f.html));
                    }
                }
            }
            Event::SoftBreak => out.push('\n'),
            Event::HardBreak => out.push_str("<br>\n"),
            Event::Start(Tag::Emphasis) => out.push_str("<em>"),
            Event::End(TagEnd::Emphasis) => out.push_str("</em>"),
            Event::Start(Tag::Strong) => out.push_str("<strong>"),
            Event::End(TagEnd::Strong) => out.push_str("</strong>"),
            Event::Start(Tag::Strikethrough) => out.push_str("<s>"),
            Event::End(TagEnd::Strikethrough) => out.push_str("</s>"),
            Event::Start(Tag::Link { link_type, dest_url, title, .. }) => {
                link_depth += 1;
                let dest = unmask(dest_url, marker);
                let t = unmask(title, marker);
                let raw_href = if *link_type == LinkType::Email && !dest.starts_with("mailto:") {
                    format!("mailto:{dest}")
                } else {
                    dest
                };
                if let Some(href) = ctx.written_href(&raw_href) {
                    link_emitted.push(true);
                    if is_safe_href(&href) {
                        let title_attr = if t.is_empty() {
                            String::new()
                        } else {
                            format!(r#" title="{}""#, escape_html(&t))
                        };
                        out.push_str(&format!(
                            r#"<a href="{}"{title_attr} rel="noreferrer">"#,
                            escape_html(&href)
                        ));
                    } else {
                        out.push_str("<a>");
                    }
                } else {
                    link_emitted.push(false);
                }
            }
            Event::End(TagEnd::Link) => {
                link_depth = link_depth.saturating_sub(1);
                if link_emitted.pop().unwrap_or(true) {
                    out.push_str("</a>");
                }
            }
            Event::Start(Tag::Image { dest_url, title, .. }) => {
                let end = skip_event(events, i);
                let alt = collect_image_alt(buf, &events[i + 1..end - 1]);
                let t = unmask(title, marker);
                let spec = ImageSpec {
                    src: unmask(dest_url, marker).into(),
                    alt,
                    title: (!t.is_empty()).then(|| t.into()),
                    width: None,
                };
                out.push_str(&ctx.resolve_and_render_img_with_height(&spec, None)?);
                i = end;
                continue;
            }
            Event::InlineHtml(h) => {
                let raw = unmask(h, marker);
                if buf.in_table_cell && export_table::is_table_structure_tag(&raw) {
                    out.push_str(&escape_html(&raw));
                } else if let Some((spec, height)) = parse_export_img_tag(&raw) {
                    out.push_str(&ctx.resolve_and_render_img_with_height(&spec, height.as_deref())?);
                } else {
                    html_state.emit_tag(
                        &raw,
                        (0, i),
                        closed_folds.binary_search(&i).is_err(),
                        link_depth > 0,
                        &mut out,
                        true,
                        outer_html.as_deref_mut(),
                        ctx,
                    );
                }
            }
            Event::FootnoteReference(label) => {
                let key = unmask(label, marker);
                let raw_src = format!("[^{key}]");
                if let Some(fref) = ctx.footnotes.next_ref_at(&raw_src) {
                    let fn_id = ctx.prefix_id(&FootnoteIndex::note_id(fref.num));
                    let ref_id = ctx.prefix_id(&fref.backref_id);
                    out.push_str(&format!(
                        "<sup class=\"footnote-ref\"><a href=\"#{fn_id}\" id=\"{ref_id}\">[{}]</a></sup>",
                        fref.num
                    ));
                } else {
                    out.push_str(&escape_html(&raw_src));
                }
            }
            _ => {}
        }
        i += 1;
    }
    html_state.close_segment(&mut out);
    Ok(out)
}

const OUTLINE_ICON_SVG: &str = r#"<svg class="ui-icon" xmlns="http://www.w3.org/2000/svg" width="16" height="16" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.6" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true" focusable="false"><path d="M8 6h13M8 12h13M8 18h9"/><circle cx="3.5" cy="6" r="0.9" fill="currentColor" stroke="none"/><circle cx="3.5" cy="12" r="0.9" fill="currentColor" stroke="none"/><circle cx="3.5" cy="18" r="0.9" fill="currentColor" stroke="none"/></svg>"#;

pub(crate) fn build_toc_with_title(headings: &[HeadingEntry], label: &str) -> Option<String> {
    if headings.len() < 2 {
        return None;
    }
    let top = headings.iter().map(|h| h.level).min().unwrap_or(1);
    let mut items = String::new();
    for h in headings {
        let depth = (h.level - top) + 1;
        items.push_str(&format!(
            r##"<li class="toc-l{depth}"><a href="#{}">{}</a></li>"##,
            escape_html(&h.id),
            h.label_html
        ));
    }
    let esc_lbl = escape_html(label);
    let toggle_lbl = escape_html(&tf!("切换{label}", label => label));
    let close_lbl = escape_html(&tf!("关闭{label}", label => label));
    Some(format!(
        r#"<nav class="export-toc" aria-label="{esc_lbl}"><button type="button" class="export-toc-toggle" popovertarget="export-toc-panel" popovertargetaction="toggle" aria-label="{toggle_lbl}" title="{toggle_lbl}">{OUTLINE_ICON_SVG}</button><div id="export-toc-panel" class="export-toc-panel" popover="auto"><div class="export-toc-header"><span class="export-toc-heading">{esc_lbl}</span><button type="button" class="export-toc-close" popovertarget="export-toc-panel" popovertargetaction="hide" aria-label="{close_lbl}" title="{toggle_lbl}">{OUTLINE_ICON_SVG}</button></div><ol class="export-toc-list">{items}</ol></div></nav>"#
    ))
}

fn build_toc(headings: &[HeadingEntry]) -> Option<String> {
    build_toc_with_title(headings, t("大纲"))
}

pub(crate) fn collect_used_text(article_html: &str, nav_html: &str) -> (BTreeSet<char>, BTreeSet<char>) {
    let mut used_text = BTreeSet::new();
    let mut heavy_text = BTreeSet::new();
    for (html, all_heavy) in [(article_html, false), (nav_html, true)] {
        let mut heavy = 0usize;
        for part in split_tags_and_text(html) {
            if let Some(tag) = part.strip_prefix('<') {
                let (close, name) = tag.strip_prefix('/').map_or((false, tag), |name| (true, name));
                let name = name.split(|c: char| !c.is_ascii_alphanumeric()).next().unwrap_or("");
                let heavier = ["strong", "b", "th", "h1", "h2", "h3", "h4", "h5", "h6"];
                if heavier.iter().any(|t| t.eq_ignore_ascii_case(name)) && !tag.ends_with("/>") {
                    heavy = if close { heavy.saturating_sub(1) } else { heavy + 1 };
                }
                continue;
            }
            // These are the entities emitted by escape_html and the renderers.
            let text = part
                .replace("&quot;", "\"")
                .replace("&#39;", "'")
                .replace("&apos;", "'")
                .replace("&lt;", "<")
                .replace("&gt;", ">")
                .replace("&amp;", "&");
            used_text.extend(text.chars());
            if all_heavy || heavy > 0 {
                heavy_text.extend(text.chars());
            }
        }
    }
    (used_text, heavy_text)
}

pub(crate) fn build_export_css(
    opts: &ExportOptions,
    extra_css: &str,
    font_css: &str,
) -> Result<String, ExportError> {
    let mut css = String::new();
    css.push_str(extra_css);
    css.push_str(font_css);
    css.push('\n');
    css.push_str(&paper_size_css(opts.paper_size));
    append_fold_css(&mut css, opts.reading_style);
    css.push_str(TABLES_CSS);
    css.push_str(IMAGE_LAYOUT_CSS);
    css.push_str(&math_scale_css(opts.typeface.as_str(), opts.math_scales));
    let family_stack = resolve_export_family_stack(
        opts.typeface.as_str(),
        opts.built_in_cjk,
        &opts.reading_cjk,
        &opts.reading_latin,
        opts.has_literata,
        opts.has_kai,
        opts.has_sans_sc,
    );
    let code_stack = resolve_export_code_stack(&opts.code_font, &opts.code_family, opts.has_maple);
    css.push_str(&font_weight_css_with_stacks(
        opts.built_in_cjk,
        &family_stack,
        code_stack.as_deref(),
        opts.wght,
        opts.static_weight,
        opts.bold_weight,
        opts.heading_weight,
    ));
    css.push_str(reading_style_css(
        opts.reading_style.as_str(),
        opts.typeface.as_str(),
    ));
    css.push_str(&theme_css(opts.theme));
    validate_css(&css)?;
    Ok(css)
}

/// `one_note`: the page holds a single note, so only its pictures can be cut down.
pub(crate) fn html_too_large(one_note: bool) -> ExportError {
    ExportError::new(if one_note {
        t("导出内容过大（上限 96 MB），请减少或压缩笔记中的图片后重试")
    } else {
        t("导出内容过大（上限 96 MB），请减少所选笔记数量后重试")
    })
}

pub(crate) fn assemble_html_document(
    one_note: bool,
    title_raw: &str,
    article_html: &str,
    nav_html: &str,
    body_extra_class: Option<&str>,
    opts: &ExportOptions,
    formulas: &dyn FormulaRenderer,
    assets: &dyn ExportAssets,
) -> Result<String, ExportError> {
    let (used_text, heavy_text) = collect_used_text(article_html, nav_html);
    let css = build_export_css(
        opts,
        &formulas.extra_css(),
        &assets.font_css(opts, &used_text, &heavy_text),
    )?;

    let title_raw = if title_raw.trim().is_empty() { "Untitled" } else { title_raw };
    let title: String = title_raw.chars().take(500).collect();
    let mut body_classes = Vec::new();
    if !nav_html.is_empty() {
        body_classes.push("with-toc");
    }
    if !opts.interactive_folds() {
        body_classes.push("export-folds-expanded");
    }
    if let Some(extra) = body_extra_class.filter(|s| !s.is_empty()) {
        body_classes.push(extra);
    }
    let body_cls = if body_classes.is_empty() {
        String::new()
    } else {
        format!(" class=\"{}\"", body_classes.join(" "))
    };
    let notices = if opts.include_notices {
        escape_html(&opts.notices)
    } else {
        String::new()
    };

    let html_lang = if is_en() { "en" } else { "zh-CN" };
    let html = format!(
        r#"<!doctype html><html lang="{html_lang}"><head><meta charset="utf-8"><meta http-equiv="Content-Security-Policy" content="default-src 'none'; script-src 'none'; style-src 'unsafe-inline'; img-src data:; font-src data:; connect-src 'none'; frame-src 'none'; object-src 'none'; base-uri 'none'; form-action 'none'"><meta name="viewport" content="width=device-width, initial-scale=1"><title>{}</title><style>{css}</style></head><body{body_cls}>{nav_html}<article>{article_html}</article><template id="folio-resource-licenses">{notices}</template></body></html>"#,
        escape_html(&title)
    );

    if html.len() > MAX_EXPORT_BYTES {
        return Err(html_too_large(one_note));
    }
    Ok(html)
}

/// Renders a full standalone HTML document matching Electron's `buildExportDocument`.
pub fn export_html_document(
    markdown: &str,
    opts: &ExportOptions,
    formulas: &mut dyn FormulaRenderer,
    highlighter: &dyn CodeHighlighter,
) -> Result<ExportResult, ExportError> {
    export_html_document_with_assets(markdown, opts, formulas, highlighter, &mut ())
}

pub fn export_html_document_with_assets(
    markdown: &str,
    opts: &ExportOptions,
    formulas: &mut dyn FormulaRenderer,
    highlighter: &dyn CodeHighlighter,
    assets: &mut dyn ExportAssets,
) -> Result<ExportResult, ExportError> {
    let (front, rest_src) = (split_front(markdown), behind_front(markdown));
    let doc = crate::Document::open(markdown);
    let heading_table = Arc::new(crate::slug::HeadingTable::from_doc_and_source(&doc, markdown));
    let section_spans = body_section_spans_from_doc(opts, &doc, markdown, rest_src);
    let body_line_base = crate::properties::front_lines(markdown);

    let mut ctx = ExportContext {
        opts,
        formulas,
        highlighter,
        assets,
        heading_table: Some(heading_table),
        body_line_base,
        note_src: Some(markdown),
        note_doc: Some(doc),
        footnote_index: None,
        own_html_targets: HtmlTargets::default(),
        headings: Vec::new(),
        warnings: Vec::new(),
        left_out_images: 0,
        embedded_images: 0,
        unique_image_reads: 0,
        total_html_bytes: 0,
        starts_with_h1: false,
        id_prefix: None,
        heading_title_level: None,
        heading_shift: 0,
        footnotes: FootnoteState::default(),
        link_resolver: None,
        out_of_set_links: 0,
        image_auth: Some((&opts.image_grants, &opts.library_roots)),
        image_cache: None,
        media_sink: None,
        media_root_prefix: String::new(),
        max_images: MAX_IMAGES,
        max_html_bytes: MAX_EXPORT_BYTES,
        note_label: None,
        left_out_closers: Vec::new(),
        section_spans,
    };

    let body_html = render_markdown_body(rest_src, &mut ctx)?;
    let fm_html = if let Some(front) = front {
        let mode = if ctx.starts_with_h1 { FmTitleMode::KeepAsRow } else { FmTitleMode::ShowAsTitle };
        render_properties_card_with_title_mode(front.yaml, mode, !ctx.interactive_folds())
    } else {
        String::new()
    };

    let mut article_html = format!("{fm_html}{body_html}");
    if opts.pdf {
        article_html = strip_pdf_local_links(&article_html);
    }
    let nav_html = if opts.toc {
        build_toc(&ctx.headings).unwrap_or_default()
    } else {
        String::new()
    };

    let html = assemble_html_document(
        true,
        &opts.name,
        &article_html,
        &nav_html,
        None,
        opts,
        ctx.formulas,
        ctx.assets,
    )?;

    Ok(ExportResult {
        html,
        warnings: ctx.warnings,
        embedded_images: ctx.embedded_images,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_opts() -> ExportOptions {
        ExportOptions {
            name: "sample.md".to_string(),
            notices: "MIT Notice".to_string(),
            ..Default::default()
        }
    }

    #[test]
    fn font_text_splits_heavier_text_from_the_body() {
        struct Record(BTreeSet<char>, BTreeSet<char>);
        // The trait takes &self: record through a cell.
        struct Cell(std::cell::RefCell<Record>);
        impl ExportAssets for Cell {
            fn font_css(&self, _: &ExportOptions, text: &BTreeSet<char>, heavy: &BTreeSet<char>) -> String {
                let mut r = self.0.borrow_mut();
                r.0 = text.clone();
                r.1 = heavy.clone();
                String::new()
            }
        }
        let mut assets = Cell(std::cell::RefCell::new(Record(BTreeSet::new(), BTreeSet::new())));
        let md = "# 题\n\n正文 **粗** <b>乙</b> 尾<br>\n\n| 头 |\n| --- |\n| 格 |\n\n## 二\n";
        let opts = ExportOptions { toc: true, ..test_opts() };
        export_html_document_with_assets(md, &opts, &mut PlainFormulaRenderer, &NoopHighlighter, &mut assets).unwrap();
        let r = assets.0.into_inner();
        for c in ['题', '正', '粗', '乙', '尾', '头', '格', '二'] {
            assert!(r.0.contains(&c), "{c} used");
        }
        for c in ['题', '粗', '乙', '头', '二', '纲'] {
            assert!(r.1.contains(&c), "{c} heavy");
        }
        for c in ['正', '尾', '格'] {
            assert!(!r.1.contains(&c), "{c} body only");
        }
    }

    #[test]
    fn table_header_weight_follows_strong_weight() {
        // `.table-scroll th` wins over `th` and reads --strong-weight.
        let opts = ExportOptions {
            typeface: ExportTypeface::Serif,
            built_in_cjk: true,
            wght: 550,
            bold_weight: 700,
            heading_weight: 675,
            ..test_opts()
        };
        let out = export_html_document("| 名 | B |\n| --- | --- |\n| a | b |\n", &opts, &mut PlainFormulaRenderer, &NoopHighlighter)
            .unwrap();
        assert!(out.html.contains("<th"));
        assert!(out.html.contains("font-weight: var(--strong-weight, 600)"));
        assert!(out.html.contains(":root{--strong-weight:700}"));
        let system = ExportOptions { built_in_cjk: false, typeface: ExportTypeface::Book, bold_weight: 600, ..opts };
        let out = export_html_document("| A |\n| --- |\n| a |\n", &system, &mut PlainFormulaRenderer, &NoopHighlighter).unwrap();
        assert!(out.html.contains(":root{--strong-weight:600}"));
    }

    #[test]
    fn blank_table_header_is_left_out_and_bold_first_column_is_row_headers() {
        let export = |src: &str| {
            export_html_document(src, &test_opts(), &mut PlainFormulaRenderer, &NoopHighlighter).unwrap().html
        };
        let html = export("|   |   |\n| --- | --- |\n| a | b |\n| c | d |\n");
        assert!(!html.contains("<thead>"), "{html}");
        assert!(html.contains("<tbody>\n<tr>\n<td>a</td>"), "{html}");
        let html = export("| A | B |\n| --- | --- |\n| **x** | 1 |\n| __y__ | 2 |\n");
        assert!(html.contains("<thead>"), "{html}");
        assert!(html.contains("<th scope=\"row\"><strong>x</strong></th>\n<td>1</td>"), "{html}");
        assert!(html.contains("<th scope=\"row\"><strong>y</strong></th>"), "{html}");
        // One plain first cell: no row headers.
        let html = export("| A | B |\n| --- | --- |\n| **x** | 1 |\n| y | 2 |\n");
        assert!(!html.contains("<th scope=\"row\">"), "{html}");
        // Row-header cells take the header background in export CSS.
        assert!(html.contains("th[scope=\"row\"]"), "{html}");
        // Bold inside italics is still wholly bold.
        let html = export("| A | B |\n| --- | --- |\n| *__x__* | 1 |\n");
        assert!(html.contains("<th scope=\"row\"><em><strong>x</strong></em></th>"), "{html}");
        // Tables in a quote and in a list follow the same rules.
        for src in [
            "> |   |   |\n> | --- | --- |\n> | **x** | 1 |\n> | **y** | 2 |\n",
            "- item\n\n  |   |   |\n  | --- | --- |\n  | **x** | 1 |\n  | **y** | 2 |\n",
        ] {
            let html = export(src);
            assert!(html.contains("<table"), "{src:?}: {html}");
            assert!(!html.contains("<thead>"), "{src:?}: {html}");
            assert!(html.contains("<th scope=\"row\"><strong>x</strong></th>\n<td>1</td>"), "{src:?}: {html}");
        }
        // A raw table tag in a cell shows as text and closes nothing.
        let html = export("| A | B |\n| --- | --- |\n| **a </th> b** | 1 </td> 2 |\n");
        assert!(html.contains("<th scope=\"row\"><strong>a &lt;/th&gt; b</strong></th>"), "{html}");
        assert!(html.contains("<td>1 &lt;/td&gt; 2</td>"), "{html}");
    }

    #[test]
    fn tight_list_items_keep_inline_formatting() {
        let src = "- a **b** c\n- d *e* [f](https://example.com) ~~g~~ h\n- i <mark>j **k**。</mark>l\n1. m <span style=\"color:red\">n **o** p</span> q\n- r\n  - s **t** u\n";
        let out = export_html_document(src, &test_opts(), &mut PlainFormulaRenderer, &NoopHighlighter).unwrap();
        let html = &out.html;
        assert!(html.contains("<li>a <strong>b</strong> c</li>"), "{html}");
        assert!(html.contains("<li>d <em>e</em> <a href=\"https://example.com\""), "{html}");
        assert!(html.contains("<s>g</s> h</li>"), "{html}");
        assert!(html.contains("<li>i <mark>j <strong>k</strong>。</mark>l</li>"), "{html}");
        assert!(html.contains("n <strong>o</strong> p</span> q</li>"), "{html}");
        assert!(html.contains("<li>s <strong>t</strong> u</li>"), "{html}");
    }

    #[test]
    fn slugger_matches_electron_desktop_slug() {
        let md = "## A\n\n## A-1\n\n## A\n\n## 中文 标题!\n\n## !!!\n\n## ???\n";
        let ids: Vec<String> = crate::slug::HeadingTable::from_doc(&crate::Document::open(md))
            .headings()
            .iter()
            .map(|h| h.id.clone())
            .collect();
        assert_eq!(ids, ["a", "a-1", "a-2", "中文-标题", "section", "section-1"]);
    }

    #[test]
    fn toc_omitted_under_two_headings_and_nested_above_two() {
        let mut formulas = PlainFormulaRenderer;
        let hl = NoopHighlighter;

        let one = export_html_document("# Only\n\ntext\n", &test_opts(), &mut formulas, &hl).unwrap();
        assert!(!one.html.contains(r#"<nav class="export-toc""#));
        assert!(!one.html.contains(r#"class="with-toc""#));

        let md = "## Intro\n\n### With [link](https://example.com) and $x^2$\n\n#### Deep\n";
        let many = export_html_document(md, &test_opts(), &mut formulas, &hl).unwrap();
        assert!(many.html.contains(r#"<body class="with-toc"><nav class="export-toc""#));
        assert!(many.html.contains(r#"class="export-toc-toggle" popovertarget="export-toc-panel""#));
        assert!(many.html.contains(r#"id="export-toc-panel" class="export-toc-panel" popover="auto""#));
        assert!(many.html.contains(r#"class="export-toc-close" popovertarget="export-toc-panel" popovertargetaction="hide""#));
        assert!(many.html.contains(r#"stroke-width="1.6""#));
        assert!(many.html.contains("script-src 'none'"));
        assert!(many.html.contains(r##"<li class="toc-l1"><a href="#intro">Intro</a></li>"##));
        assert!(many.html.contains(r##"<li class="toc-l2"><a href="#with-link-and-x2">With link and <span class="formula"><span class="katex">x^2</span></span></a></li>"##));
        assert!(many.html.contains(r##"<li class="toc-l3"><a href="#deep">Deep</a></li>"##));

        let mut no_toc_opts = test_opts();
        no_toc_opts.toc = false;
        let disabled = export_html_document(md, &no_toc_opts, &mut formulas, &hl).unwrap();
        assert!(!disabled.html.contains(r#"<nav class="export-toc""#));
    }

    #[test]
    fn front_matter_card_and_details_render_open_without_data_attrs() {
        let mut formulas = PlainFormulaRenderer;
        let hl = NoopHighlighter;
        let md = "---\ntitle: 测试文档\ndate: 2026-03-14\ntags: [rust, notes]\ndraft: false\npublished: true\nid: abc-123\n---\n\nBody\n\n<details>\n<summary>Fold</summary>\n\nInside\n\n</details>\n";
        let res = export_html_document(md, &test_opts(), &mut formulas, &hl).unwrap();
        assert!(res.html.contains(r#"<div class="fm-title" role="heading" aria-level="1">测试文档</div>"#));
        assert!(res.html.contains(r#"<details class="front-matter"><summary>"#));
        assert!(res.html.contains(r#"<span class="fm-pill">rust</span>"#));
        assert!(res.html.contains(r#"<span class="fm-check" role="img" aria-label="否"></span>"#));
        assert!(res.html.contains(r#"<span class="fm-check fm-check-on" role="img" aria-label="是"></span>"#));
        assert!(res.html.contains(r#"<details class="fm-more"><summary>"#));
        assert!(res.html.contains("<details data-export-fold=\"\">\n<summary>Fold</summary>"));
        assert!(res.html.contains("details.front-matter"));
        assert!(res.html.contains("grid-template-columns: minmax(7em, 11em) minmax(0, 1fr)"));
        assert!(!res.html.contains("url(data:image/"));
        assert!(!res.html.contains("data-from"));

        let expanded = export_html_document(
            md,
            &ExportOptions { pdf: true, ..test_opts() },
            &mut formulas,
            &hl,
        )
        .unwrap();
        assert!(expanded.html.contains(r#"<details class="front-matter" open="">"#));
        assert!(expanded.html.contains(r#"<details class="fm-more" open="">"#));
        assert!(expanded.html.contains(r#"<details data-export-fold="" open="">"#));
        assert!(expanded.html.contains("export-folds-expanded"));
    }

    #[test]
    fn export_theme_paper_size_and_inline_code_pill_tokens() {
        let md = "Body `code`\n";
        let light = export_html_document(md, &test_opts(), &mut PlainFormulaRenderer, &NoopHighlighter)
            .unwrap()
            .html;
        assert!(light.contains("@page {\n  size: A4;\n  margin: 17mm 16mm;\n}"));
        assert!(light.contains("--reading-paper: #f5f4f0;"));
        assert!(light.contains("--reading-ink: #242424;"));
        assert!(light.contains("--inline-code-bg: #e5e4e0;"));
        assert!(light.contains("border-radius: 3px;\n  box-shadow: inset 0 0 0 1px var(--inline-code-border);"));
        assert!(light.contains("@media print {\n  :root {\n    --reading-paper: #fff;\n  }\n}"));
        assert!(!light.contains("color-scheme: dark;"));

        let dark_letter = export_html_document(
            md,
            &ExportOptions {
                theme: ExportTheme::Dark,
                paper_size: PaperSize::Letter,
                ..test_opts()
            },
            &mut PlainFormulaRenderer,
            &NoopHighlighter,
        )
        .unwrap()
        .html;
        assert!(dark_letter.contains("@page {\n  size: Letter;\n  margin: 17mm 16mm;\n}"));
        assert!(dark_letter.contains("color-scheme: dark;"));
        assert!(dark_letter.contains("--reading-paper: #242428;"));
        assert!(dark_letter.contains("--reading-ink: #d3d0ca;"));
        assert!(dark_letter.contains("--accent: #9ed1b7;"));
        assert!(dark_letter.contains("--inline-code-bg: #333336;"));

        let b5 = export_html_document(
            md,
            &ExportOptions {
                paper_size: PaperSize::B5,
                ..test_opts()
            },
            &mut PlainFormulaRenderer,
            &NoopHighlighter,
        )
        .unwrap()
        .html;
        assert!(b5.contains("@page {\n  size: B5;\n  margin: 17mm 16mm;\n}"));
    }

    #[test]
    fn embeds_local_png_with_density_and_warns_on_remote_and_missing() {
        let dir = std::env::temp_dir().join(format!("marklore-export-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        // Minimal 100x50 PNG with pHYs 144 dpi (5669 px/m -> 2x density)
        let mut png = vec![0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a];
        png.extend_from_slice(&13u32.to_be_bytes());
        png.extend_from_slice(b"IHDR");
        png.extend_from_slice(&100u32.to_be_bytes());
        png.extend_from_slice(&50u32.to_be_bytes());
        png.extend_from_slice(&[8, 2, 0, 0, 0, 0, 0, 0, 0]);
        png.extend_from_slice(&9u32.to_be_bytes());
        png.extend_from_slice(b"pHYs");
        png.extend_from_slice(&5669u32.to_be_bytes());
        png.extend_from_slice(&5669u32.to_be_bytes());
        png.push(1);
        png.extend_from_slice(&0u32.to_be_bytes());

        fs::write(dir.join("shot.png"), &png).unwrap();
        let note_path = dir.join("note.md");
        let md = "![local](shot.png)\n\n![remote](https://example.com/a.png)\n\n![miss](missing.png)\n";
        let mut opts = test_opts();
        opts.note_path = Some(note_path.clone());
        let mut formulas = PlainFormulaRenderer;
        let hl = NoopHighlighter;

        let res = export_html_document(md, &opts, &mut formulas, &hl).unwrap();
        assert_eq!(res.embedded_images, 1);
        assert!(res.html.contains(r#"src="data:image/png;base64,"#));
        assert!(res.html.contains(r#"style="width: 50px;""#));
        assert!(res.html.contains(r#"<span class="export-image-note">remote（远程图片默认禁用）</span>"#));
        assert!(res.html.contains(r#"<span class="export-image-note">miss</span>"#));
        assert_eq!(res.warnings.len(), 2);

        let out_html = dir.join("note.html");
        validate_and_write_html(&out_html, &res.html, std::slice::from_ref(&note_path)).unwrap();
        assert!(out_html.is_file());
        assert!(validate_and_write_html(&note_path, &res.html, std::slice::from_ref(&note_path)).is_err());
        assert!(validate_and_write_html(&out_html, &res.html, std::slice::from_ref(&out_html)).is_err());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_page_names_a_picture_without_its_folders_or_a_login() {
        for (src, page) in [
            ("D:\\Work\\plan\\big.png", "big.png"),
            ("<D:/Work/big one.png>", "big one.png"),
            ("file:///D:/Work/big.png", "big.png"),
            ("/srv/work/big.png", "big.png"),
            ("//host/share/big.png", "big.png"),
            ("img/big.png", "img/big.png"),
            ("../a%20b.png", "../a%20b.png"),
        ] {
            assert_eq!(page_src(src), page, "{src}");
        }
        for (src, message) in [
            ("//me:secret@host/share/a.png", "//host/share/a.png"),
            ("\\\\me:secret@host\\share\\a.png", "\\\\host\\share\\a.png"),
            ("//host@8443/share/a.png", "//host@8443/share/a.png"),
            ("img/a@2x.png", "img/a@2x.png"),
        ] {
            assert_eq!(without_login(src), message, "{src}");
        }
    }

    #[test]
    fn one_note_leaves_out_a_picture_over_the_limit_and_names_it_first() {
        let dir = std::env::temp_dir().join(format!("marklore-export-large-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let limit = MAX_IMAGE_BYTES as u64;
        // Too large for a note to show, too.
        let huge = crate::images::MAX_LOCAL_IMAGE_BYTES + 1;
        for (name, len) in [("big.png", limit + 1), ("huge.png", huge), ("small.png", 9), ("near.png", limit - 1)] {
            fs::File::create(dir.join(name)).unwrap().set_len(len).unwrap();
        }
        let opts = ExportOptions { note_path: Some(dir.join("note.md")), ..test_opts() };
        let export = |md: &str| export_html_document(md, &opts, &mut PlainFormulaRenderer, &NoopHighlighter);

        let res = export("![remote](https://example.com/a.png)\n\n![B](big.png)\n\n![S](small.png)\n").unwrap();
        let named = "单张导出图片上限为 20 MB：big.png";
        assert!(res.html.contains(&format!(r#"<span class="export-image-note">{named}</span>"#)));
        assert_eq!(res.warnings, [named, "remote（远程图片默认禁用）"]);
        assert_eq!(res.embedded_images, 1);

        // A missing one is named too; the page shows its description.
        let res = export("![remote](https://example.com/a.png)\n\n![Chart](gone.png)\n").unwrap();
        assert!(res.html.contains(r#"<span class="export-image-note">Chart</span>"#));
        assert_eq!(res.warnings, ["找不到或不支持的图片：gone.png", "remote（远程图片默认禁用）"]);

        let res = export("![H](huge.png)\n").unwrap();
        assert_eq!(res.warnings, ["单张导出图片上限为 20 MB：huge.png"]);

        // The message says where a picture lies, the page only what it is called.
        let full = dir.join("big.png").to_string_lossy().replace('\\', "/");
        let res = export(&format!("![B](<{full}>)\n")).unwrap();
        assert_eq!(res.warnings, [format!("单张导出图片上限为 20 MB：{full}")]);
        assert!(res.html.contains(&format!(r#"<span class="export-image-note">{named}</span>"#)));
        assert!(!res.html.contains(&full));

        // One that leads nowhere is named with the reason, before the others.
        let res = export("![remote](https://example.com/a.png)\n\n![Chart](notes.txt)\n").unwrap();
        assert!(res.html.contains(r#"<span class="export-image-note">Chart</span>"#));
        assert_eq!(res.warnings, ["notes.txt：不支持的图片类型", "remote（远程图片默认禁用）"]);

        // Four pictures just under the limit are too much for one page.
        let err = export(&"![N](near.png)\n\n".repeat(4)).unwrap_err();
        assert_eq!(err.0, "导出内容过大（上限 96 MB），请减少或压缩笔记中的图片后重试");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn table_styles_alignment_and_csp_sanitization() {
        let mut formulas = PlainFormulaRenderer;
        let hl = NoopHighlighter;
        let mut opts = test_opts();
        opts.table_style = ExportTableStyle::Grid;
        opts.table_width = ExportTableWidth::Full;

        let md = "| A | $a|b$ |\n| :--- | ---: |\n| 1 | 2 |\n\n<script>alert(1)</script>\n\n[x](javascript:alert(1))\n";
        let res = export_html_document(md, &opts, &mut formulas, &hl).unwrap();
        assert!(res.html.contains("folio-table-grid folio-table-full"));
        assert!(res.html.contains(r#"style="text-align:right""#));
        assert!(res.html.contains(r#"<span class="katex">a|b</span>"#));
        assert!(res.html.contains("article :is(td, th) img[width]:not([width$=\"%\"])"));
        assert!(res.html.contains("max-width: none;"));
        assert!(res.html.contains("max-width: 760px;"));
        assert!(res.html.contains("break-inside: avoid;"));
        assert!(!res.html.contains("<script"));
        assert!(!res.html.contains("javascript:"));
        assert!(res.html.contains("script-src 'none'"));
        assert!(res.html.contains("<template id=\"folio-resource-licenses\">MIT Notice</template>"));
    }

    #[test]
    fn cjk_emphasis_respects_toggle_in_export() {
        let mut formulas = PlainFormulaRenderer;
        let hl = NoopHighlighter;
        let md = "**定义：**其中\n\n**定义：**foo\n";

        let off = crate::read::with_cjk_emphasis(false, || {
            export_html_document(md, &test_opts(), &mut formulas, &hl).unwrap()
        });
        assert!(off.html.contains("<p>**定义：**其中</p>"));
        assert!(off.html.contains("<p>**定义：**foo</p>"));

        let on = crate::read::with_cjk_emphasis(true, || {
            export_html_document(md, &test_opts(), &mut formulas, &hl).unwrap()
        });
        assert!(on.html.contains("<p><strong>定义：</strong>其中</p>"));
        assert!(on.html.contains("<p>**定义：**foo</p>"));
    }

    #[test]
    fn export_css_math_scales_padding_and_gaps_match_electron() {
        let mut formulas = PlainFormulaRenderer;
        let hl = NoopHighlighter;
        let serif_opts = ExportOptions {
            typeface: ExportTypeface::Serif,
            built_in_cjk: true,
            ..test_opts()
        };
        let serif_out = export_html_document("Inline $x$ and\n\n$$y$$\n\n$$z$$\n", &serif_opts, &mut formulas, &hl).unwrap();
        assert!(serif_out.html.contains("--exp-math-y: calc(1.05em * var(--gap-scale));"));
        assert!(serif_out.html.contains("--exp-math-pair: calc(1.25em * var(--gap-scale));"));
        assert!(serif_out.html.contains("--pad-math-y: 0.125em;"));
        assert!(serif_out.html.contains("--math-inline-scale: 0.96;"));
        assert!(serif_out.html.contains("--math-display-scale: 1.06;"));
        assert!(serif_out.html.contains(".katex-display > .katex {\n  font-size: calc(1em * var(--math-display-scale));\n  line-height: 1;\n}"));
        assert!(serif_out.html.contains(".math-block + .math-block {\n  margin-top: var(--exp-math-pair);\n}"));
        assert!(serif_out.html.contains("overflow-x: auto;"));
        assert!(serif_out.html.contains(".math-block {\n    overflow-x: visible;\n  }"));
        assert!(!serif_out.html.contains("--math-inline-scale:1.05;--math-display-scale:1.12"));

        let sans_opts = ExportOptions { typeface: ExportTypeface::Balanced, ..serif_opts.clone() };
        let sans_out = export_html_document("Inline $x$", &sans_opts, &mut formulas, &hl).unwrap();
        assert!(sans_out.html.contains(":root{--math-inline-scale:1.05;--math-display-scale:1.12}"));

        let compact_opts = ExportOptions { reading_style: ExportReadingStyle::Compact, ..serif_opts };
        let compact_out = export_html_document("$$x$$", &compact_opts, &mut formulas, &hl).unwrap();
        assert!(compact_out.html.contains("--exp-math-y:0.95em;--exp-math-pair:0.95em;--pad-math-y:0.125em;"));
    }

    #[test]
    fn pdf_export_strips_local_and_relative_links_but_keeps_web_and_anchors() {
        let mut formulas = PlainFormulaRenderer;
        let hl = NoopHighlighter;
        let md = concat!(
            "Web [w](https://example.com) [h](http://example.org) [m](mailto:a@b.com) [t](tel:123) [s](#sec) ",
            "Local [**bold** note](other.md) [rel](../sub/a.md#x) [file](file:///C:/a.md) ",
            "Raw <a href=\"raw.md\">raw local</a> <a href=\"https://ok.test\">raw web</a> <a id=\"pin\"></a>\n",
        );

        let html_out = export_html_document(md, &test_opts(), &mut formulas, &hl).unwrap();
        assert!(html_out.html.contains(r#"<a href="other.md""#));
        assert!(html_out.html.contains(r#"<a href="../sub/a.md#x""#));
        assert!(html_out.html.contains(r#"<a href="raw.md">"#));

        let pdf_opts = ExportOptions { pdf: true, toc: false, ..test_opts() };
        let pdf_out = export_html_document(md, &pdf_opts, &mut formulas, &hl).unwrap();
        assert!(pdf_out.html.contains(r#"<a href="https://example.com""#));
        assert!(pdf_out.html.contains(r#"<a href="http://example.org""#));
        assert!(pdf_out.html.contains(r#"<a href="mailto:a@b.com""#));
        assert!(pdf_out.html.contains(r#"<a href="tel:123""#));
        assert!(pdf_out.html.contains(r##"<a href="#sec""##));
        assert!(pdf_out.html.contains(r#"<a href="https://ok.test">raw web</a>"#));
        assert!(pdf_out.html.contains(r#"<a id="pin"></a>"#));
        assert!(!pdf_out.html.contains("other.md"));
        assert!(!pdf_out.html.contains("../sub/a.md"));
        assert!(!pdf_out.html.contains("file:///C:/a.md"));
        assert!(!pdf_out.html.contains("raw.md"));
        assert!(pdf_out.html.contains("Local <strong>bold</strong> note rel file Raw raw local"));
    }

    #[test]
    fn malformed_anchor_and_aligned_html_do_not_panic() {
        assert!(!is_only_link_targets("<a </a>"));
        assert!(!is_only_link_targets("<a 法</a>"));
        assert!(is_only_link_targets("<a id=\"pin\"></a>"));
        assert_eq!(parse_aligned_img_block("<p align=\"left\"</p>"), None);
        assert_eq!(parse_aligned_img_block("<div center</div>"), None);

        let mut formulas = PlainFormulaRenderer;
        let hl = NoopHighlighter;
        let out = export_html_document(
            "<p align=\"left\"</p>\n\n<div center</div>\n\n<a 法</a>\n",
            &test_opts(),
            &mut formulas,
            &hl,
        )
        .unwrap();
        assert!(out.html.contains("<article>"));
    }

    #[test]
    fn loose_and_empty_task_lists_keep_checkboxes() {
        let md = "- [ ] a\n\n- [x] b\n\n- [ ]\n\n- [x]\n";
        let out = export_html_document(md, &test_opts(), &mut PlainFormulaRenderer, &NoopHighlighter).unwrap();
        let html = &out.html;
        assert!(html.contains(r#"<ul class="contains-task-list">"#), "{html}");
        assert_eq!(html.matches(r#"<input class="task-list-item-checkbox""#).count(), 4, "{html}");
        assert_eq!(html.matches(r#"checked="""#).count(), 2, "{html}");
        assert!(!html.contains("[ ]"), "{html}");
        assert!(!html.contains("[x]"), "{html}");
    }

    #[test]
    fn list_item_thematic_break_renders_hr() {
        let md = "- top\n\n  ***\n\n  bot\n\n- tight\n  ***\n  end\n";
        let out = export_html_document(md, &test_opts(), &mut PlainFormulaRenderer, &NoopHighlighter).unwrap();
        let html = &out.html;
        assert!(html.contains("<li><p>top</p>\n<hr>\n<p>bot</p>\n</li>"), "{html}");
        assert!(html.contains("<hr>"), "{html}");
        assert_eq!(html.matches("<hr>").count(), 2, "{html}");
    }

    #[test]
    fn columns_html_preserves_wrappers_widths_and_tight_markdown() {
        let tight = "<div class=\"columns\">\n<div class=\"column\" data-width=\"60%\">\n**L**\n</div>\n<div class=\"column\" data-width=\"40%\">\n**R**\n</div>\n</div>\n";
        let loose = "<div class=\"columns\">\n<div class=\"column\" data-width=\"60%\">\n\n**L2**\n\n</div>\n<div class=\"column\" data-width=\"40%\">\n\n**R2**\n\n</div>\n</div>\n";
        for (src, l, r) in [(tight, "<strong>L</strong>", "<strong>R</strong>"), (loose, "<strong>L2</strong>", "<strong>R2</strong>")] {
            let out = export_html_document(src, &test_opts(), &mut PlainFormulaRenderer, &NoopHighlighter).unwrap();
            let html = &out.html;
            assert!(html.contains("<div class=\"columns\">"), "{html}");
            assert!(html.contains("<div class=\"column\" style=\"--share: 60\">"), "{html}");
            assert!(html.contains("<div class=\"column\" style=\"--share: 40\">"), "{html}");
            assert!(html.contains(l), "{html}");
            assert!(html.contains(r), "{html}");
            assert_eq!(html.matches("<div class=\"column\"").count(), 2, "{html}");
            assert_eq!(html.matches("</div>").count(), 3, "{html}");
        }
    }

    #[test]
    fn columns_in_list_items_with_text_before_them_render_whole() {
        let cols = "<div class=\"columns\">\n<div class=\"column\" data-width=\"60%\">\n\n**L**\n\n</div>\n<div class=\"column\" data-width=\"40%\">\n\n**R**\n\n</div>\n</div>\n";
        let indented: String = cols.lines().map(|l| if l.is_empty() { "\n".to_string() } else { format!("  {l}\n") }).collect();
        for md in [
            format!("- intro\n\n{indented}"),
            format!("- intro\n{indented}"),
            format!("- [ ] intro\n\n{indented}"),
        ] {
            let parsed = crate::read::parse_blocks(&md);
            let [crate::model::Block::List { items, .. }] = parsed.as_slice() else { panic!("{md:?} -> {parsed:?}") };
            assert!(
                items[0].blocks.iter().any(|b| matches!(b, crate::model::Block::Columns(_))),
                "reader did not parse Columns whole: {md:?} -> {parsed:?}"
            );
            let art = article_of(&md);
            assert!(art.contains("<div class=\"columns\">"), "{md:?}\n{art}");
            assert!(art.contains("<div class=\"column\" style=\"--share: 60\">"), "{md:?}\n{art}");
            assert!(art.contains("<div class=\"column\" style=\"--share: 40\">"), "{md:?}\n{art}");
            assert!(art.contains("<strong>L</strong>") && art.contains("<strong>R</strong>"), "{md:?}\n{art}");
        }
        // An unclosed wrapper in the first column does not leak into the second column inside a list item.
        for (opener, expected) in [
            ("  <section>\n\n  Left\n", "<div class=\"column\">\n<section>\n<p>Left</p>\n</section>\n</div>\n<div class=\"column\">"),
            ("  <div>Left\n", "<div class=\"column\">\n<div>Left\n</div>\n</div>\n<div class=\"column\">"),
        ] {
            let iso = format!(
                "- intro\n\n  <div class=\"columns\">\n  <div class=\"column\">\n\n{opener}\n  </div>\n  <div class=\"column\">\n\n  <details>\n  <summary>Fold</summary>\n\n  Body\n\n  </details>\n\n  </div>\n  </div>\n"
            );
            let parsed = crate::read::parse_blocks(&iso);
            let [crate::model::Block::List { items, .. }] = parsed.as_slice() else { panic!("{iso:?} -> {parsed:?}") };
            assert!(
                items[0].blocks.iter().any(|b| matches!(b, crate::model::Block::Columns(_))),
                "reader did not parse Columns whole: {iso:?} -> {parsed:?}"
            );
            let art = article_of(&iso);
            assert!(art.contains(expected), "{iso:?}\n{art}");
            assert!(art.contains("<details data-export-fold=\"\">"), "{iso:?}\n{art}");
            for name in ["div", "section", "details", "summary", "ul", "li", "p"] {
                let opened = art.matches(&format!("<{name}>")).count() + art.matches(&format!("<{name} ")).count();
                assert_eq!(opened, art.matches(&format!("</{name}>")).count(), "{name}\n{iso:?}\n{art}");
            }
        }
    }

    #[test]
    fn html_blocks_preserve_multiline_imgs_tables_angles_and_entities() {
        let dir = std::env::temp_dir().join(format!("marklore-f8-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let png = [0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a, 0, 0, 0, 13, b'I', b'H', b'D', b'R', 0, 0, 0, 1, 0, 0, 0, 1, 8, 2, 0, 0, 0, 0, 0, 0, 0];
        fs::write(dir.join("a.png"), &png).unwrap();
        fs::write(dir.join("b.png"), &png).unwrap();
        let md = concat!(
            "<img src=\"a.png\" width=\"49%\">\n<img src=\"b.png\" width=\"49%\">\n\n",
            "<table><tr><td>1&amp;2</td><td>x < y > z</td></tr></table>\n\n",
            "<div onclick=\"alert(1)\"><span title=\"a &amp; b\">t</span></div>\n\n",
            "<script>alert(1)</script>\n\n",
            "<a href=\"&#106;avascript:alert(1)\">bad</a>\n\n",
            "<img src=\"https://example.com/x.png\">\n",
        );
        let mut opts = test_opts();
        opts.note_path = Some(dir.join("note.md"));
        let res = export_html_document(md, &opts, &mut PlainFormulaRenderer, &NoopHighlighter).unwrap();
        let html = &res.html;
        assert_eq!(res.embedded_images, 2, "{html}");
        assert!(html.contains("<p class=\"image-row\"><img "), "{html}");
        assert!(html.contains("<table><tr><td>1&amp;2</td><td>x &lt; y &gt; z</td></tr></table>"), "{html}");
        assert!(html.contains(r#"<span title="a &amp; b">t</span>"#), "{html}");
        assert!(!html.contains("&amp;amp;"), "{html}");
        assert!(!html.contains("onclick"), "{html}");
        assert!(!html.contains("<script"), "{html}");
        assert!(!html.contains("alert(1)"), "{html}");
        assert!(!html.contains("javascript:"), "{html}");
        assert!(html.contains("export-image-note"), "{html}");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn footnotes_match_electron_order_filtering_inline_and_backrefs() {
        let md = "A[^b] B[^a] C[^b] D[^no] E^[in \\(x\\)] F[^q].\n\n[^a]: FirstDef\n[^b]: SecondDef\n[^un]: UnusedDef\n> [^q]: QuotedDef\n";
        let res = export_html_document(md, &test_opts(), &mut PlainFormulaRenderer, &NoopHighlighter).unwrap();
        let html = &res.html;
        assert!(html.contains(r#"id="fnref1""#), "{html}");
        assert!(html.contains(r#"id="fnref1:1""#), "{html}");
        assert!(html.contains("D[^no]"), "{html}");
        assert!(!html.contains("UnusedDef"), "{html}");
        let fn1 = html.find(r#"id="fn1""#).unwrap();
        let fn2 = html.find(r#"id="fn2""#).unwrap();
        let fn3 = html.find(r#"id="fn3""#).unwrap();
        let fn4 = html.find(r#"id="fn4""#).unwrap();
        assert!(fn1 < fn2 && fn2 < fn3 && fn3 < fn4, "{html}");
        assert!(html[fn1..fn2].contains("SecondDef"), "{html}");
        assert!(html[fn1..fn2].contains(r##"href="#fnref1""##), "{html}");
        assert!(html[fn1..fn2].contains(r##"href="#fnref1:1""##), "{html}");
        assert!(html[fn2..fn3].contains("FirstDef"), "{html}");
        assert!(html[fn3..fn4].contains(r#"in <span class="formula"><span class="katex">x</span></span>"#), "{html}");
        assert!(html[fn4..].contains("QuotedDef"), "{html}");
    }

    #[test]
    fn footnotes_resolve_inline_refs_relative_links_and_non_para_backrefs() {
        let md = concat!(
            "Inline^[See [RefSite][r] and [Target](target.md)] and tbl[^t].\n\n",
            "[^t]: Intro:\n\n",
            "    | A | B |\n",
            "    | --- | --- |\n",
            "    | **x** | $y^2$ |\n\n",
            "[r]: https://example.org \"Ref Title\"\n",
        );
        let res = export_html_document(md, &test_opts(), &mut PlainFormulaRenderer, &NoopHighlighter).unwrap();
        let html = &res.html;
        let fn1 = html.find(r#"id="fn1""#).unwrap();
        let fn2 = html.find(r#"id="fn2""#).unwrap();
        let fn1_html = &html[fn1..fn2];
        assert!(fn1_html.contains(r#"href="https://example.org""#), "{fn1_html}");
        assert!(fn1_html.contains(r#"href="target.md""#), "{fn1_html}");
        let fn2_html = &html[fn2..];
        let tbl_end = fn2_html.find("</table>").unwrap();
        let backref_pos = fn2_html.find("footnote-backref").unwrap();
        assert!(backref_pos > tbl_end, "backref should follow table, got: {fn2_html}");
    }

    #[test]
    fn display_math_in_quotes_lists_mid_para_and_escaped_text() {
        let md = concat!(
            "> \\[a_1 * a_2\\]\n\n",
            "- \\[\n  b_1 * b_2\n  \\]\n\n",
            "P\n$$\nx^2\n$$\nQ\n\n",
            "\\\\[\\text{a\\_b}\\\\]\n\n",
            "\\\\[\n\\text{c\\_d} \\\\, e\\_1\n\\\\]\n",
        );
        let res = export_html_document(md, &test_opts(), &mut PlainFormulaRenderer, &NoopHighlighter).unwrap();
        let html = &res.html;
        assert_eq!(html.matches("<div class=\"math-block\">").count(), 5, "{html}");
        assert!(!html.contains("<em>"), "{html}");
        assert!(html.contains(r#"\text{a\_b}"#), "{html}");
        assert!(html.contains(r#"\text{c\_d} \, e_1"#), "{html}");
        assert!(html.contains("<p>P</p>\n<div class=\"math-block\">"), "{html}");
        assert!(html.contains("</div>\n<p>Q</p>\n"), "{html}");
    }

    #[test]
    fn inline_paren_math_adjacent_to_digits_and_escaped_dollar() {
        let md = "2\\(z_1\\)2 and \\(\\$5\\)\n";
        let res = export_html_document(md, &test_opts(), &mut PlainFormulaRenderer, &NoopHighlighter).unwrap();
        let html = &res.html;
        assert_eq!(html.matches(r#"<span class="formula">"#).count(), 2, "{html}");
        assert!(html.contains(r#"2<span class="formula"><span class="katex">z_1</span></span>2"#), "{html}");
        assert!(html.contains(r#"<span class="formula"><span class="katex">\$5</span></span>"#), "{html}");
    }

    #[test]
    fn indented_and_quoted_code_blocks_preserve_math_delimiters() {
        let md = "    \\(x^2\\)\n\n> ```tex\n> \\[y^2\\]\n> \\(z^2\\)\n> ```\n";
        let res = export_html_document(md, &test_opts(), &mut PlainFormulaRenderer, &NoopHighlighter).unwrap();
        let html = &res.html;
        assert!(!html.contains(r#"<span class="formula">"#), "{html}");
        assert!(!html.contains(r#"<div class="math-block">"#), "{html}");
        assert!(html.contains(r#"<code>\(x^2\)"#), "{html}");
        assert!(html.contains(r#"\[y^2\]"#), "{html}");
        assert!(html.contains(r#"\(z^2\)"#), "{html}");
    }

    #[test]
    fn frontmatter_title_respects_leading_h1_only() {
        let intro_first = "---\ntitle: T\n---\n\nIntro\n\n# S\n";
        let res_a = export_html_document(intro_first, &test_opts(), &mut PlainFormulaRenderer, &NoopHighlighter).unwrap();
        assert!(res_a.html.contains(r#"<div class="fm-title" role="heading" aria-level="1">T</div>"#), "{}", res_a.html);

        let two_h1 = "---\ntitle: T\n---\n\n# H1\n\n# H2\n";
        let res_b = export_html_document(two_h1, &test_opts(), &mut PlainFormulaRenderer, &NoopHighlighter).unwrap();
        assert!(!res_b.html.contains(r#"<div class="fm-title""#), "{}", res_b.html);
    }

    #[test]
    fn multi_anchor_paragraph_preserves_leading_note_title() {
        let md = "<a id=\"a\"></a> <a id=\"b\"></a>\n\n# Title\n";
        let res = export_html_document(md, &test_opts(), &mut PlainFormulaRenderer, &NoopHighlighter).unwrap();
        assert!(res.html.contains(r#"<h1 id="title" class="note-title">Title</h1>"#), "{}", res.html);
    }

    #[test]
    fn details_summary_and_inner_shallower_heading_keep_valid_dom() {
        let md = "### H3\n\n<details>\n<summary>**B** <code>code</code> $x$</summary>\n\n## H2\n\n</details>\n";
        let res = export_html_document(md, &test_opts(), &mut PlainFormulaRenderer, &NoopHighlighter).unwrap();
        let html = &res.html;
        assert!(html.contains("<summary><strong>B</strong> <code>code</code> <span class=\"formula\">"), "{html}");
        assert!(html.contains("<h2 id=\"h2\">H2</h2>"), "{html}");
        let det_open = html.find("<details data-export-fold=\"\">\n<summary>").unwrap();
        let h2_pos = html.find("<h2 id=\"h2\">H2</h2>").unwrap();
        let det_close = html[det_open..].find("</details>").map(|p| det_open + p).unwrap();
        let sec_close = html[det_close..].find("</div></details>").map(|p| det_close + p).unwrap();
        assert!(det_open < h2_pos && h2_pos < det_close && det_close < sec_close, "{html}");
        assert!(html.contains(r##"<a href="#h2">H2</a>"##), "{html}");
    }

    #[test]
    fn section_folds_emit_zero_js_details_respect_folded_set_and_plain_section_for_pdf() {
        let md = "# Title\n\n## Alpha\n\nIntro\n\n### Beta\n\nSub\n\n## Gamma\n\nEnd\n";
        let mut opts = test_opts();
        opts.folded_headings.insert(1); // Beta
        let html = export_html_document(md, &opts, &mut PlainFormulaRenderer, &NoopHighlighter).unwrap().html;
        let art = &html[html.find("<article>").unwrap()..html.find("</article>").unwrap()];
        assert!(art.contains(r#"<details class="note-section" open=""><summary class="section-head"><h2 id="alpha">Alpha</h2></summary><div class="section-body">"#), "{art}");
        assert!(art.contains(r#"<details class="note-section"><summary class="section-head"><h3 id="beta">Beta</h3></summary><div class="section-body"><p>Sub</p>"#), "{art}");
        assert!(art.contains(r#"<details class="note-section" open=""><summary class="section-head"><h2 id="gamma">Gamma</h2></summary><div class="section-body"><p>End</p>"#), "{art}");
        assert!(html.contains(".note-section .note-section {\n  margin-left: 18px;\n}"));
        assert!(html.contains("left: -13.5px;"));
        assert!(html.contains("left: -19px;"));

        let pdf = export_html_document(
            md,
            &ExportOptions { pdf: true, ..opts.clone() },
            &mut PlainFormulaRenderer,
            &NoopHighlighter,
        )
        .unwrap()
        .html;
        let pdf_art = &pdf[pdf.find("<article>").unwrap()..pdf.find("</article>").unwrap()];
        assert!(pdf_art.contains(r#"<section class="note-section"><h2 id="alpha">Alpha</h2><div class="section-body">"#), "{pdf_art}");
        assert!(pdf_art.contains(r#"<section class="note-section"><h3 id="beta">Beta</h3><div class="section-body">"#), "{pdf_art}");
        assert!(!pdf_art.contains(r#"<details class="note-section""#), "{pdf_art}");
    }

    #[test]
    fn section_spacing_selectors_reach_headings_inside_summary() {
        let md = "## First\n\nOne.\n\n### Child\n\nTwo.\n\n## Next\n\nThree.\n";
        let html = export_html_document(md, &test_opts(), &mut PlainFormulaRenderer, &NoopHighlighter).unwrap().html;
        assert!(html.contains(r#"<details class="note-section" open=""><summary class="section-head"><h3 id="child">"#));
        for lvl in 1..=6 {
            let sel = format!(".note-section:has(> h{lvl}, > .section-head > h{lvl}) {{\n  --sec-h:");
            assert!(html.contains(&sel), "{sel}");
        }
        assert!(!html.contains(".section-head > h2))"));
    }

    #[test]
    fn outline_label_keeps_base_weight() {
        let md = "## 第一节\n\n正文。\n\n## 第二节\n\n正文。\n";
        let html = export_html_document(md, &test_opts(), &mut PlainFormulaRenderer, &NoopHighlighter).unwrap().html;
        assert!(html.contains("<span class=\"export-toc-heading\">"));
        assert!(html.contains(".export-toc-heading {\n  font-size: 11px;\n  line-height: 16px;\n  font-weight: 400;\n"));
    }

    #[test]
    fn dark_theme_prints_on_the_light_palette() {
        let opts = ExportOptions { theme: ExportTheme::Dark, ..test_opts() };
        let html = export_html_document("# Example\n\nBody\n", &opts, &mut PlainFormulaRenderer, &NoopHighlighter)
            .unwrap()
            .html;
        let dark_at = html.rfind("color-scheme: dark;").unwrap();
        let print = &html[dark_at..];
        let print = &print[print.find("@media print {").expect("dark print block")..];
        for decl in [
            "color-scheme: light;",
            "--reading-paper: #fff;",
            "--reading-ink: #242424;",
            "--ink: #292e2d;",
            "--accent: #246d5d;",
            "--inline-code-bg: #e5e4e0;",
            "--folio-color-0: initial;",
            "--folio-highlight-ink: initial;",
        ] {
            assert!(print.contains(decl), "{decl} in {print}");
        }
        assert!(!print.contains("#242428"), "{print}");
    }

    #[test]
    fn multiline_summary_keeps_block_html_label() {
        let md = "<details open>\n<summary>\n<h2>Overview</h2>\n</summary>\n<p>Body</p>\n</details>\n";
        let html = export_html_document(md, &test_opts(), &mut PlainFormulaRenderer, &NoopHighlighter).unwrap().html;
        let art = &html[html.find("<article>").unwrap()..html.find("</article>").unwrap()];
        assert!(art.contains("<summary><h2>Overview</h2></summary>"), "{art}");
        assert!(art.contains("<p>Body</p>"), "{art}");
    }

    fn article_of(md: &str) -> String {
        let html = export_html_document(md, &test_opts(), &mut PlainFormulaRenderer, &NoopHighlighter).unwrap().html;
        html[html.find("<article>").unwrap()..html.find("</article>").unwrap()].to_string()
    }

    /// How many folds of `article` are custom ones, and how many are plain HTML.
    fn folds_of(article: &str) -> (usize, usize) {
        let custom = article.matches("<details data-export-fold=\"\"").count();
        (custom, article.matches("<details").count() - custom)
    }

    /// Exports `md` and checks how many folds are custom and plain, and that
    /// `kept` appears in this order.
    fn assert_folds(md: &str, folds: (usize, usize), kept: &[&str]) -> String {
        let art = article_of(md);
        assert_eq!(folds_of(&art), folds, "{md}\n{art}");
        let mut at = 0;
        for text in kept {
            let found = art[at..].find(text);
            at += found.unwrap_or_else(|| panic!("{text:?} missing or out of order\n{md}\n{art}")) + text.len();
        }
        art
    }

    #[test]
    fn details_in_a_summary_footnote_stay_plain() {
        let md = "<details open>\n<summary>`<span title='` ^[<details>Nested] '>Label</summary>\n<p>Outer body</p>\n</details>\n";
        assert_folds(md, (0, 1), &["<details open=\"\">", "<p>Outer body</p>", "</details>"]);
    }

    #[test]
    fn math_crossing_a_raw_html_boundary_stays_math() {
        let md = "<div>\n<details open>\n<summary>Fold</summary>\n\nEquation: \\(a\n</div>\nb\\)\n\nAfter math.\n\n</details>\n";
        assert_folds(md, (1, 0), &[
            "<details data-export-fold=\"\" open=\"\">", "class=\"formula\"", "&lt;/div&gt;",
            "<p>After math.</p>", "</details>",
        ]);
    }

    #[test]
    fn balanced_summary_code_span_keeps_custom_fold() {
        let art = article_of("<details>\n<summary>Run `cargo test`</summary>\n<p>Body</p>\n</details>");
        assert_eq!(art, concat!(
            "<article><details data-export-fold=\"\">\n",
            "<summary>Run <code>cargo test</code></summary>\n<p>Body</p>\n</details>\n",
        ));
    }

    #[test]
    fn summary_code_span_escapes_redirection() {
        let art = article_of("<details>\n<summary>Run `sort < input.txt`</summary>\n<p>Body</p>\n</details>");
        assert_eq!(art, concat!(
            "<article><details data-export-fold=\"\">\n",
            "<summary>Run <code>sort &lt; input.txt</code></summary>\n<p>Body</p>\n</details>\n",
        ));
    }

    #[test]
    fn summary_code_span_keeps_unspaced_redirection() {
        let art = article_of("<details>\n<summary>Run `sort <input.txt`</summary>\n</details>");
        assert_eq!(art, concat!(
            "<article><details data-export-fold=\"\">\n",
            "<summary>Run <code>sort &lt;input.txt</code></summary>\n</details>\n",
        ));
    }

    #[test]
    fn a_fold_whose_label_is_not_whole_stays_plain() {
        let cases: &[(&str, &[&str])] = &[
            ("<details>\n<summary>\n\n<h2>Overview</h2>\n</summary>\n<p>Body</p>\n</details>",
                &["<h2>Overview</h2>", "<p>Body</p>", "</details>"]),
            ("<details>\n<summary>Use `example\n</details>` here</summary>\n<p>Body</p>\n</details>",
                &["</details>", "<p>Body</p>"]),
            ("<details>\n<summary>Backtick `</summary><p>Write `code`.</p>\n</details>",
                &["Backtick `</summary>", "<p>Write `code`.</p>", "</details>"]),
            ("<details>\n<summary>[Guide](</details>)</summary>\n<p>Body</p>\n</details>", &["<p>Body</p>"]),
            ("<details>\n<summary>When \\(a<p>b\\)</summary>\n<p>Body</p>\n</details>", &["<p>Body</p>", "</details>"]),
            ("> <details>\n> <summary>\\(x\n> + y\\)</summary>\n> </details>", &["</summary>", "</details>"]),
            ("<details open data-标题=\"plan\">\n<summary>Plan</summary>\n<p>Body</p>\n</details>", // i18n-ignore: test data
                &["<details open=\"\">", "Plan", "<p>Body</p>", "</details>"]),
            ("<details open>\n<summary>Overview\n</details>\n<p>After</p>\n</summary>",
                &["<details open=\"\">", "</details>", "<p>After</p>"]),
            ("<details open>\n<summary>Run `\n</details>\n<p>Outside `</p>\n</summary>",
                &["<details open=\"\">", "</details>", "<p>Outside `</p>"]),
            ("<details>\n<summary>[Guide](<team notes.md>)</summary>\n</details>", &["<summary>[Guide](", "</details>"]),
        ];
        for (md, kept) in cases {
            assert_folds(md, (0, 1), kept);
        }
        let unmatched = "^[x ".repeat(2_000);
        assert_folds(&format!("<div>\n```\n<details>\n<summary>{unmatched}X</summary>\n</details>\n</div>"), (0, 1), &["X</summary>"]);
    }

    #[test]
    fn comments_and_raw_text_next_to_a_fold_leave_it_custom() {
        let cases: &[(&str, &[&str])] = &[
            ("<details>\n<summary>Example</summary>\n<style>p::before { content: \"<!--\"; }</style>\n<!-- End style -->\n<p>Keep me</p>\n</details>",
                &["<summary>Example</summary>", "<p>Keep me</p>", "</details>"]),
            ("<details open>\n<summary>Overview</summary>\n<script>/*<!--<script></script><details>-->*/</script>\n<p>Body</p>\n</details>\n\nAfter",
                &["<p>Body</p>", "</details>", "<p>After</p>"]),
            ("<details open>\n<summary>Example</summary>\n<textarea><script><!--<script></script></textarea>\n<p>Keep me</p>\n</details>\n\nAfter",
                &["<p>Keep me</p>", "</details>", "<p>After</p>"]),
            ("<details open>\n<summary>Example</summary>\n<title><script><!--<script></script></title>\n<p>Keep me</p>\n</details>\n\nAfter",
                &["<p>Keep me</p>", "</details>", "<p>After</p>"]),
            ("<details>\n<summary>Example</summary>\n<textarea>Notes\n</details>\n\nAfter", &["Notes", "</details>", "<p>After</p>"]),
            ("<details>\n<summary>Example</summary>\n<title>Notes\n</details>\n\nAfter", &["Notes", "</details>", "<p>After</p>"]),
            ("<details open>\n<summary>Demo</summary>\n<script>const template = \"<!--<script>\";</script>\n<p>Keep me</p>\n</details>\n\nAfter",
                &["<p>Keep me</p>", "</details>", "<p>After</p>"]),
            ("<details open>\n<summary>Example</summary>\n<textarea>Notes\n</details>\n<p title=\"Literal </textarea>\">After</p>",
                &["Notes", "</details>", ">After</p>"]),
            ("<details>\n\n<summary>Overview</summary>\n\n<!-- internal -->\n<p>Body</p>\n</details>",
                &["<summary>Overview</summary>", "<p>Body</p>", "</details>"]),
            ("<details open>\n<summary>Overview</summary>\n<script>\n</script \">\n<p>Keep me</p>\n</details>\n\nAfter",
                &["<p>Keep me</p>", "</details>", "<p>After</p>"]),
            ("<details open>\n<summary>Overview</summary>\n\n<!-- before --> </details> <!-- after -->\n\nBody\n\n</details>",
                &["<summary>Overview</summary>", "</details>", "<p>Body</p>"]),
            ("<details open>\n<summary>Example</summary>\n<textarea>\\(</details>\\)</textarea>\n<p>Body</p>\n</details>",
                &["</details>", "<p>Body</p>"]),
        ];
        for (md, kept) in cases {
            let art = assert_folds(md, (1, 0), kept);
            for hidden in ["<!--", "&lt;!--", "End style", "internal", "content:", "template"] {
                assert!(!art.contains(hidden), "{hidden:?} shown\n{md}\n{art}");
            }
        }
        let art = assert_folds(
            "<details>\n<summary>**Outer**</summary>\n<details>\n\n<summary>**Inner**</summary>\n<!-- hidden -->\n<ScRiPt>hidden</sCrIpT>\n<p>Keep me</p>\n</details>\n</details>\n\nAfter",
            (2, 0),
            &["<strong>Outer</strong>", "<strong>Inner</strong>", "<p>Keep me</p>", "</details>", "</details>", "<p>After</p>"],
        );
        assert!(!art.contains("hidden"), "{art}");
    }

    #[test]
    fn a_fold_nothing_closes_stays_open() {
        for md in [
            "<!-- First --> <details><summary>**Label**</summary><!-- Last -->\n\nAfter",
            "<details>\n<summary>Label</summary>\n\nAfter",
            "- <details>\n  <summary>Label</summary>\n\n  After\n",
            "Before <details><summary>Label</summary>After",
            // An image's alternative text is not written, so this closes nothing.
            "Before <details><summary>Label</summary>Body ![</details>](https://example.com/a.png)\n\nAfter",
            "> <details>\n> <summary>Label</summary>\n>\n> Body\n\nAfter",
            "| A | B |\n|---|---|\n| <details><summary>Label</summary>Body | After |\n",
        ] {
            let art = assert_folds(md, (0, 1), &["<details open=\"\">", "Label", "After"]);
            assert!(!art.contains("<!--") && !art.contains("&lt;!--"), "{art}");
        }
        let note = "Note[^1].\n\n[^1]:\n    <details>\n    <summary>Label</summary>\n\n    Body\n";
        assert_folds(note, (0, 1), &["<details open=\"\">", "Label", "<p>Body"]);
        // A fold that is closed keeps its own state, also next to such a fold.
        assert_folds(
            "<details>\n<summary>One</summary>\n<p>Body</p>\n</details>\n\n<details>\n<summary>Two</summary>\n\nAfter",
            (1, 1),
            &["<details data-export-fold=\"\">", "One", "</details>", "<details open=\"\">", "Two", "<p>After</p>"],
        );
    }

    #[test]
    fn a_tag_in_a_paragraph_ends_no_container_of_the_page() {
        for (md, kept) in [
            // Nothing opened these: the section goes on around the next block.
            ("## Part\n\nOne </div> two </details> three\n\nNext\n", "<p>One  two  three</p>\n<p>Next</p>\n</div></details>"),
            ("> One </blockquote> two\n\nNext\n", "<blockquote>\n<p>One  two</p>\n</blockquote>\n<p>Next</p>"),
            ("- One </li></ul> two\n- Next\n", "<li>One  two</li>\n<li>Next</li>\n</ul>"),
            // An element of the paragraph's own ends with it at the latest.
            ("One <div>two</div> three\n\nNext\n", "<p>One <div>two</div> three</p>\n<p>Next</p>"),
            ("One <div>two\n\nNext\n", "<p>One <div>two</div>\n</p>\n<p>Next</p>"),
            // One a block before it opened ends after it, whatever stands between.
            ("<div align=\"center\">\n\nOne </div>\n\n## Next\n", "<div align=\"center\">\n<p>One </p>\n</div>\n<details class=\"note-section\""),
            ("<div>\n\nOne </div> ^[Two </div> three]\n\nNext\n", "</p>\n</div>\n<p>Next</p>"),
            ("<div align=\"center\">\n\n## Part</div>\n\nNext\n", "Part</h2>\n</div>\n<p>Next</p>"),
            ("> <div>\n>\n> ## Part</div>\n>\n> Next\n", "Part</h2>\n</div>\n<p>Next</p>\n</blockquote>"),
            // A list item of the text's own needs a list of its own.
            ("- One <div>two<li>three\n- Next\n", "<li>One <div>twothree</div>\n</li>\n<li>Next</li>\n</ul>"),
            ("One <ul><li>two</li></ul>\n\nNext\n", "<p>One <ul><li>two</li></ul></p>\n<p>Next</p>"),
        ] {
            let art = article_of(md);
            assert!(art.contains(kept), "{md}\n{art}");
            for name in ["div", "details", "blockquote", "ul", "li"] {
                let opened = art.matches(&format!("<{name}>")).count() + art.matches(&format!("<{name} ")).count();
                assert_eq!(opened, art.matches(&format!("</{name}>")).count(), "{name}\n{md}\n{art}");
            }
        }
    }

    #[test]
    fn raw_html_blocks_cannot_close_outer_quotes_or_lists() {
        for (md, expected) in [
            ("> <div>\n> hi\n> </div>\n>\n> </blockquote>\n>\n> after\n", "<blockquote>\n<div>\nhi\n</div>\n<p>after</p>\n</blockquote>"),
            ("- </li>\n\n  after\n- next\n", "<li><p>after</p>\n</li>\n<li><p>next</p>\n</li>\n</ul>"),
            ("- </ul>\n\n  after\n- next\n", "<li><p>after</p>\n</li>\n<li><p>next</p>\n</li>\n</ul>"),
            ("1. </ol>\n\n   after\n2. next\n", "<li><p>after</p>\n</li>\n<li><p>next</p>\n</li>\n</ol>"),
            ("- <li>stray</li>\n\n  after\n- next\n", "<li>stray\n<p>after</p>\n</li>\n<li><p>next</p>\n</li>\n</ul>"),
            ("> <blockquote><p>inner</p></blockquote></blockquote>\n>\n> after\n", "<blockquote>\n<blockquote><p>inner</p></blockquote>\n<p>after</p>\n</blockquote>"),
            ("- <ul><li>ok</li></ul>\n\n  after\n- next\n", "<li><ul><li>ok</li></ul>\n<p>after</p>\n</li>\n<li><p>next</p>\n</li>\n</ul>"),
        ] {
            let art = article_of(md);
            assert!(art.contains(expected), "{md}\n{art}");
            for name in ["div", "details", "blockquote", "ul", "ol", "li"] {
                let opened = art.matches(&format!("<{name}>")).count() + art.matches(&format!("<{name} ")).count();
                assert_eq!(opened, art.matches(&format!("</{name}>")).count(), "{name}\n{md}\n{art}");
            }
        }
    }

    #[test]
    fn text_after_the_end_of_a_fold_in_the_same_block_is_never_hidden() {
        let fold = "<details>\n<summary>One</summary>\n\n";
        for (rest, open) in [
            ("Body</details> after\n", true),
            ("Body</details> ![](https://example.com/a.png)\n", true),
            ("Body</details> <input type=\"checkbox\">\n", true),
            ("Body</details> <hr>\n", true),
            ("Body</details> <input type=\"text\">\n", false),
            ("Body</details> `after`\n", true),
            ("## Body</details> after\n", true),
            ("Body</div> after\n\n</details>\n", true),
            ("Body</details>\n", false),
            ("Body **more</details>**  \n\nAfter\n", false),
            // The text's own fold ends there, not the one around it.
            ("<b>Two</b> <details><summary>Three</summary>Four</details> after\n\n</details>\n", false),
        ] {
            let art = article_of(&format!("<div>\n{fold}{rest}\n</div>\n\nLast\n"));
            let outer = &art[art.find("<details").unwrap()..art.find("One").unwrap()];
            assert_eq!(outer.contains("open=\"\""), open, "{rest}\n{art}");
            assert_eq!(art.matches("<details").count(), art.matches("</details>").count(), "{rest}\n{art}");
        }
    }

    #[test]
    fn display_math_inside_inline_fold_or_wrapper_keeps_outer_container() {
        let assert_balanced = |md: &str, art: &str| {
            for name in ["div", "details", "ul", "li"] {
                let opened = art.matches(&format!("<{name}>")).count() + art.matches(&format!("<{name} ")).count();
                assert_eq!(opened, art.matches(&format!("</{name}>")).count(), "{name}\n{md}\n{art}");
            }
        };

        // Inner `<details>` across `$$` leaves outer `<details>` closed around following blocks.
        let md = "<details>\n<summary>One</summary>\n\nBefore <details><summary>Inner</summary>\n$$\nx\n$$\nx </details> after\n\nStill inside\n\n</details>\n\nAfter\n";
        let art = article_of(md);
        let outer = &art[art.find("<details").unwrap()..art.find("One").unwrap()];
        assert!(!outer.contains("open=\"\""), "{art}");
        let math_at = art.find("class=\"math-block\"").unwrap();
        let after_at = art.find(" after</p>").unwrap();
        let inside_at = art.find("<p>Still inside</p>").unwrap();
        let outside_at = art.find("<p>After</p>").unwrap();
        assert!(math_at < after_at && after_at < inside_at && inside_at < outside_at, "{art}");
        assert!(art[inside_at..outside_at].contains("</details>"), "{art}");
        assert_balanced(md, &art);

        // Inner `<div>` across `$$` leaves outer `<div align="center">` around following blocks.
        let md = "<div align=\"center\">\n\nBefore <div>\n$$\nx\n$$\nx </div> after\n\nStill centered\n\n</div>\n";
        let art = article_of(md);
        let inside_at = art.find("<p>Still centered</p>").unwrap();
        let outer_close = art.rfind("</div>").unwrap();
        let math_at = art.find("class=\"math-block\"").unwrap();
        let after_at = art.find(" after</p>").unwrap();
        assert!(math_at < after_at && after_at < inside_at && inside_at < outer_close, "{art}");
        assert!(!art[after_at..inside_at].contains("</div>"), "{art}");
        assert!(art[inside_at..].contains("</div>"), "{art}");
        assert_balanced(md, &art);

        // Outer `<details>` closed after `$$` opens so trailing text stays visible.
        let md = "<details>\n<summary>One</summary>\n\nBefore\n$$\nx\n$$\nx </details> after\n\nNext\n";
        let art = article_of(md);
        let outer = &art[art.find("<details").unwrap()..art.find("One").unwrap()];
        assert!(outer.contains("open=\"\""), "{art}");
        let after_at = art.find(" after</p>").unwrap();
        let next_at = art.find("<p>Next</p>").unwrap();
        assert!(art[after_at..next_at].contains("</details>"), "{art}");
        assert_balanced(md, &art);

        // Outer `<details>` closed before `$$` opens so the formula stays visible.
        let md = "<details>\n<summary>One</summary>\n\nBefore </details>\n$$\nx\n$$\n\nNext\n";
        let art = article_of(md);
        let outer = &art[art.find("<details").unwrap()..art.find("One").unwrap()];
        assert!(outer.contains("open=\"\""), "{art}");
        let math_at = art.find("class=\"math-block\"").unwrap();
        let next_at = art.find("<p>Next</p>").unwrap();
        assert!(art[math_at..next_at].contains("</details>"), "{art}");
        assert_balanced(md, &art);

        // Inline `<ul>` across `$$` inside a Markdown list keeps outer list balanced.
        let md = "- Before <ul>\n$$\nx\n$$\nx <li>after</li></ul>\n- Next\n";
        let art = article_of(md);
        assert!(art.contains("after") && art.contains("<li>Next</li>"), "{art}");
        assert_balanced(md, &art);
    }

    #[test]
    fn a_wrapper_closed_inside_a_plain_label_closes_its_folds() {
        // The second label holds a lone backtick, so it is written as HTML and
        // its `</div>` ends both folds and the element around them.
        let md = "<div>\n\n<details>\n<summary>One</summary>\n\nBody\n\n<details>\n<summary>Two `</div>` `</summary>\n\nMore\n\n</details>\n\nAfter\n";
        let art = article_of(md);
        assert!(!art.contains("open=\"\""), "{art}");
        assert!(art.contains("</details></details></div>") && art.contains("<p>After</p>"), "{art}");
    }

    #[test]
    fn a_comment_outside_a_fold_changes_nothing() {
        let nested_footnotes = format!("Label {}x{}", "^[x ".repeat(20_000), "]".repeat(20_000));
        let urls = vec!["https://e.test"; 10_000].join(" ");
        for md in [
            format!("<details>\n<summary>{nested_footnotes}</summary>\n</details>"),
            format!("<details open>\n<summary>{urls}</summary>\n</details>"),
            "<details>\n<summary>Run `cargo test`</summary>\n<p>Body</p>\n</details>".into(),
            "<details>\n\n<summary>Overview</summary>\n<p>Body</p>\n</details>".into(),
            "<details open>\n<summary>Outer</summary>\n<details>\n\n<summary>Inner</summary>\n<p>Body</p>\n</details>\n</details>".into(),
            "<details>\n\n<summary class=\"release\">Overview</summary>\n<p>Body</p>\n</details>".into(),
            "<details>\n<summary>Run `sort < input.txt`</summary>\n<p>Body</p>\n</details>".into(),
            "<details>\n\n<summary>Outer</summary>\n<details>\n\n<summary>Inner</summary>\nBody\n</details>\n</details>".into(),
            "<details>\n<summary>Run `sort <input.txt`</summary>\n</details>".into(),
            "<details>\n<summary>Run `sh <script.sh`</summary>\n</details>".into(),
        ] {
            let art = article_of(&md);
            assert!(folds_of(&art).0 > 0 && folds_of(&art).1 == 0, "{art}");
            assert!(article_of(&format!("{md}\n\n<!-- outside the fold -->\n")) == art, "{md}");
        }
    }

    #[test]
    fn raw_html_markers_elsewhere_leave_folds_custom() {
        for marker in [
            "<!-- hidden -->", "<ScRiPt>", "<StYlE>", "<TeXtArEa>", "<TiTlE>", "<XmP>", "<PlAiNtExT>",
            "<NoScRiPt>", "<iFrAmE>", "<NoEmBeD>", "<NoFrAmEs>", "<DeTaIlSbroken", "<SuMmArYbroken",
        ] {
            let md = format!(concat!(
                "## Heading\n\n<details>\n<summary>**Before**</summary>\n</details>\n\n",
                "<div title='{marker}'>Raw HTML</div>\n\n",
                "<details>\n<summary>**After**</summary>\n</details>\n"
            ), marker = marker);
            // The plain one is the heading's own section.
            assert_folds(&md, (2, 1), &["<strong>Before</strong>", "Raw HTML</div>", "<strong>After</strong>"]);
        }
        let fold = "<details>\n<summary>**Before**</summary>\n</details>\n\n";
        for (rest, kept) in [
            ("Some prose <span title='<iFrAmE>'>with inline HTML</span>.\n", "with inline HTML</span>."),
            ("A reference[^note].\n\n[^note]:\n    <!-- hidden -->\n", "A reference"),
            (concat!(
                "<div class=\"columns\">\n<div class=\"column\">\n\n<!-- hidden -->\n\n",
                "</div>\n<div class=\"column\">\n\nText\n\n</div>\n</div>\n",
            ), "<p>Text</p>"),
        ] {
            let art = assert_folds(&format!("{fold}{rest}"), (1, 0), &["<strong>Before</strong>", kept]);
            assert!(!art.contains("hidden --"), "{art}");
        }
    }

    #[test]
    fn raw_html_markers_in_markdown_code_keep_custom_folds() {
        let art = article_of(concat!(
            "```html\n<!-- fenced --> <SCRIPT> <details></summary>\n```\n\n",
            "    <!-- indented --> <TEXTAREA> <details></summary>\n\n",
            "Inline `<!-- comment --> <IFRAME> <details></summary>`.\n\n",
            "<details>\n<summary>Run `sh <script.sh`</summary>\n</details>\n",
        ));
        assert!(art.contains(concat!(
            "<details data-export-fold=\"\">\n",
            "<summary>Run <code>sh &lt;script.sh</code></summary>\n</details>\n",
        )), "{art}");
    }

    #[test]
    fn blank_line_before_summary_keeps_custom_fold() {
        let art = article_of("<details>\n\n<summary>Overview</summary>\n<p>Body</p>\n</details>");
        assert_eq!(art, concat!(
            "<article><details data-export-fold=\"\">\n",
            "<summary>Overview</summary>\n<p>Body</p>\n</details>\n",
        ));
    }

    #[test]
    fn blank_line_after_nested_details_opener_keeps_custom_fold() {
        let art = article_of(concat!(
            "<details open>\n<summary>Outer</summary>\n<details>\n\n",
            "<summary>Inner</summary>\n<p>Body</p>\n</details>\n</details>",
        ));
        assert_eq!(art, concat!(
            "<article><details data-export-fold=\"\" open=\"\">\n<summary>Outer</summary>\n",
            "<details data-export-fold=\"\">\n<summary>Inner</summary>\n<p>Body</p>\n</details>\n</details>\n",
        ));
    }

    #[test]
    fn consecutive_split_summaries_keep_both_custom_folds() {
        let art = article_of(concat!(
            "<details>\n\n<summary>Outer</summary>\n<details>\n\n",
            "<summary>Inner</summary>\nBody\n</details>\n</details>",
        ));
        assert_eq!(art, concat!(
            "<article><details data-export-fold=\"\">\n<summary>Outer</summary>\n",
            "<details data-export-fold=\"\">\n<summary>Inner</summary>\nBody\n</details>\n</details>\n",
        ));
    }

    #[test]
    fn blank_line_before_summary_with_class_keeps_custom_fold() {
        let art = article_of("<details>\n\n<summary class=\"release\">Overview</summary>\n<p>Body</p>\n</details>");
        assert_eq!(art, concat!(
            "<article><details data-export-fold=\"\">\n",
            "<summary class=\"release\">Overview</summary>\n<p>Body</p>\n</details>\n",
        ));
    }

    #[test]
    fn summary_linkifies_many_bare_https_urls() {
        let urls = vec!["https://e.test"; 10_000].join(" ");
        let md = format!("<details open>\n<summary>{urls}</summary>\n</details>");
        let art = article_of(&md);
        assert!(art.starts_with("<article><details data-export-fold=\"\" open=\"\">\n<summary>"));
        assert_eq!(art.matches("<a href=\"https://e.test\" rel=\"noreferrer\">https://e.test</a>").count(), 10_000);
        assert!(art.ends_with("</summary>\n</details>\n"));
    }

    #[test]
    fn summary_markdown_link_keeps_custom_fold() {
        let md = "<details>\n<summary>[Guide](https://example.test)</summary>\n</details>";
        let art = article_of(md);
        assert!(art.contains(concat!(
            "<details data-export-fold=\"\">\n",
            "<summary><a href=\"https://example.test\" rel=\"noreferrer\">Guide</a></summary>",
        )), "{art}");
    }

    #[test]
    fn an_ambiguous_label_keeps_only_its_own_fold_plain() {
        for label in [
            "<h2>\nUse `<widget>`\n</h2>",
            "Show `` and `</details>`",
            "Show a `",
            "\n<h2>\nShow `</h2>`\n</h2>\n",
            "Before <h2>Label</h2>",
            "<h2>Label</h2> after",
            r"Show \</details> here",
            "Use `this\nthen </summary>` now",
            "[Guide](<span>)",
            "<https://example.test>",
            "Example <STYLE>p { color: red }</style>",
        ] {
            let md = format!("<details>\n<summary>{label}</summary>\n<p>Use `code`</p>\n</details>");
            let art = assert_folds(&md, (0, 1), &["<details>\n<summary>", "<p>Use `code`</p>"]);
            assert!(!art.contains("color: red"), "{art}");
        }
        // The label ends at the first `</summary>`; the rest is text of the body.
        assert_folds("<details>\n<summary>[Guide](</summary>)</summary>\n<p>Body</p>\n</details>", (1, 0),
            &["<summary>[Guide](</summary>)", "<p>Body</p>", "</details>"]);

        let art = assert_folds(concat!(
            "<details data-from=\"editor\" onclick=\"run()\">\n",
            "<summary>Use a ` and **bold**</summary>\n",
            "<p><a href=\"javascript:run()\" onmouseover=\"run()\">Body</a></p>\n</details>",
        ), (0, 1), &["<summary>Use a ` and **bold**</summary>", "Body</a></p>", "</details>"]);
        assert!(!art.contains("run()") && !art.contains("data-from"), "{art}");
        assert_folds(concat!(
            "<details open>\n<summary>Outer</summary>\n<details open>\n",
            "<summary>Use `</details>` here</summary>\n<p>Inner body</p>\n</details>\n",
            "<p>Outer body</p>\n</details>",
        ), (1, 1), &["<summary>Outer</summary>", "<p>Inner body</p>", "</details>", "<p>Outer body</p>"]);
        assert_folds(concat!(
            "<details open>\n<summary>\n<h2 title=\"</h2>\">",
            "See <span title='</h2></summary></details>'>here</span><!-- </details></h2> -->",
            "</h2></summary>\n<p>Body</p>\n</details>",
        ), (0, 1), &["here</span></h2></summary>", "<p>Body</p>", "</details>"]);
        assert_folds(concat!(
            "<details>\n<summary>`native</summary>\n\n",
            "<details>\n<summary>**Nested**</summary>\n<p>Inside</p>\n</details>\n\n",
            "> <details>\n> <summary>**Quoted**</summary>\n> </details>\n\n",
            "</details>\n\n<details>\n<summary>**Sibling**</summary>\n</details>",
        ), (3, 1), &[
            "<details>\n<summary>`native</summary>", "<strong>Nested</strong>", "<p>Inside</p>", "</details>",
            "<strong>Quoted</strong>", "</details>", "</details>", "<strong>Sibling</strong>", "</details>",
        ]);
    }

    #[test]
    fn a_label_split_by_a_blank_line_or_never_closed_stays_plain() {
        for (label, body) in [
            ("More", "Body\n\n"),
            ("", "Body\n\n"),
            ("Show a `", "Use `code` here\n\n"),
            ("", "<h2>Overview</h2>\n</summary>\n<p>Body</p>\n"),
        ] {
            assert_folds(&format!("<details>\n<summary>{label}\n\n{body}</details>\n\nAfter"), (0, 1),
                &["<details>\n<summary>", label, "</details>", "<p>After</p>"]);
        }
        assert_folds("<details>\n<summary>More\n<p>Body</p>\n</details>\n\nAfter\n", (0, 1),
            &["<summary>More", "<p>Body</p>", "</details>", "<p>After</p>"]);
    }

    #[test]
    fn many_ambiguous_tags_are_read_once() {
        let md = format!("<details>\n{}</details>\n", "<summary>\n<h2>X</h2>\n".repeat(300));
        assert_folds(&md, (0, 1), &[]);
        let md = format!("<details>\n<summary>Fold</summary>\n{}{}{}", "<details>\n".repeat(2_000),
            "</div>\n".repeat(2_000), "</details>\n".repeat(2_001));
        let art = assert_folds(&md, (1, 2_000), &[]);
        assert_eq!(art.matches("</details>").count(), 2_001);
        assert!(!art.contains("</div>"));
        let md = format!("<details>\n<summary>{}</summary>\n</details>", "<!--".repeat(10_000));
        let art = assert_folds(&md, (0, 1), &[]);
        assert_eq!(art.matches("&lt;!--").count(), 10_000);
    }

    #[test]
    fn summary_heading_closer_allows_whitespace() {
        let art = article_of(concat!(
            "<details>\r\n<summary>\r\n<H2>**Overview** ",
            "<a href=\"javascript:run()\" onclick=\"run()\">here</a></h2 >\r\n</summary>\r\n</details>",
        ));
        assert!(art.contains("<details data-export-fold=\"\">\n<summary><h2><strong>Overview</strong> <a>here</a></h2></summary>"), "{art}");
    }

    #[test]
    fn inline_footnotes_in_summary_have_bounded_depth() {
        let md = format!("<details>\n<summary>Label {}x & y{}</summary>\n</details>", "^[x ".repeat(20_000), "]".repeat(20_000));
        let art = article_of(&md);
        assert!(art.contains("<summary>Label <sup class=\"footnote-ref\">"));
        assert_eq!(art.matches("class=\"footnote-ref\"").count(), 16);
        assert!(art.contains(&format!("{}x &amp; y{}", "^[x ".repeat(19_984), "]".repeat(19_984))));
    }

    #[test]
    fn summary_paren_math_uses_the_authored_formula() {
        let art = article_of("<details>\n<summary>Area \\(x^2\\)</summary>\n</details>\n\nArea \\(x^2\\)");
        let area = r#"Area <span class="formula"><span class="katex">x^2</span></span>"#;
        assert!(art.contains(&format!("<summary>{area}</summary>")), "{art}");
        assert!(art.contains(&format!("<p>{area}</p>")), "{art}");
    }

    #[test]
    fn summary_many_inline_tags_preserve_the_label() {
        let md = format!("<details>\n<summary>{}</summary>\n</details>", "<span>x</span>".repeat(100_000));
        let art = article_of(&md);
        let (_, label) = art.split_once("<summary>").unwrap();
        let (label, tail) = label.split_once("</summary>").unwrap();
        assert_eq!(label.len(), 100_000 * "<span>x</span>".len());
        assert_eq!(label.matches("<span>x</span>").count(), 100_000);
        assert!(tail.trim().ends_with("</details>"));
    }

    #[test]
    fn interactive_fold_hit_box_covers_the_inset_without_moving_the_triangle() {
        let md = "<details>\n<summary>Label</summary>\n\nBody\n\n</details>\n";
        let out = export_html_document(md, &test_opts(), &mut PlainFormulaRenderer, &NoopHighlighter).unwrap();
        let fold = "details[data-export-fold]:not(.front-matter):not(.fm-more):not(.note-section) > summary";
        let rule = |selector: &str| out.html.split_once(selector).unwrap().1.split_once('}').unwrap().0;
        let hit = rule(&format!("body:not(.export-folds-expanded) {fold}::after {{"));
        assert!(hit.contains("position: absolute;") && hit.contains("content: \"\";"));
        assert!(hit.contains("left: -24px;") && hit.contains("top: calc(var(--exp-lh) * 0.5em - 12px);"));
        assert!(hit.contains("width: 24px;") && hit.contains("height: 24px;"));
        assert!(!hit.contains("clip-path") && !hit.contains("pointer-events: none"));
        let arrow = rule(&format!("{fold}::before {{"));
        assert!(arrow.contains("left: -18px;") && arrow.contains("top: calc(var(--exp-lh) * 0.5em - 6px);"));
        assert!(arrow.contains("width: 12px;") && arrow.contains("height: 12px;"));
    }

    #[test]
    fn details_respect_open_attr_and_match_prose_fold_css() {
        let md = "<details>\n<summary>Closed <code>code</code></summary>\n\nHidden\n\n</details>\n\n<details open>\n<summary>Open **bold**</summary>\n\nShown\n\n</details>\n";
        let interactive = export_html_document(md, &test_opts(), &mut PlainFormulaRenderer, &NoopHighlighter).unwrap();
        let art = &interactive.html[interactive.html.find("<article>").unwrap()..];
        assert!(art.contains("<details data-export-fold=\"\">\n<summary>Closed <code>code</code></summary>"), "{art}");
        assert!(art.contains("<details data-export-fold=\"\" open=\"\">\n<summary>Open <strong>bold</strong></summary>"), "{art}");
        assert!(interactive.html.contains("details[data-export-fold]:not("));
        assert!(!interactive.html.contains("<body class=\"export-folds-expanded\""));
        assert!(!interactive.html.contains(" export-folds-expanded\""));
        assert!(interactive.html.contains("padding: 0 0 0 24px;"));
        assert!(interactive.html.contains("left: 11.5px;"));
        assert!(!interactive.html.contains("strong,b,th,summary{"));

        let pdf = export_html_document(
            md,
            &ExportOptions { pdf: true, ..test_opts() },
            &mut PlainFormulaRenderer,
            &NoopHighlighter,
        )
        .unwrap();
        let pdf_art = &pdf.html[pdf.html.find("<article>").unwrap()..];
        assert_eq!(pdf_art.matches("<details data-export-fold=\"\" open=\"\">").count(), 2, "{pdf_art}");
        assert!(pdf.html.contains("<body class=\"export-folds-expanded\">"));
    }

    #[test]
    fn pdf_keeps_folds_only_when_expand_is_off() {
        let md = "# Title\n\n## Alpha\n\nIntro\n\n## Beta\n\n<details>\n<summary>Closed</summary>\n\nHidden\n\n</details>\n\n<details open>\n<summary>Open</summary>\n\nShown\n\n</details>\n";
        let mut opts = test_opts();
        opts.folded_headings.insert(1); // Beta
        let render = |o: &ExportOptions| {
            export_html_document(md, o, &mut PlainFormulaRenderer, &NoopHighlighter).unwrap().html
        };
        let article = |h: &str| h[h.find("<article>").unwrap()..h.find("</article>").unwrap()].to_string();
        let html = render(&opts);
        let kept = render(&ExportOptions { pdf: true, pdf_expand_folds: false, ..opts.clone() });
        let kept_art = article(&kept);
        assert!(kept_art.contains(r#"<details class="note-section" open=""><summary class="section-head"><h2 id="alpha">"#), "{kept_art}");
        assert!(kept_art.contains(r#"<details class="note-section"><summary class="section-head"><h2 id="beta">"#), "{kept_art}");
        assert!(kept_art.contains("<details data-export-fold=\"\">\n<summary>Closed</summary>"), "{kept_art}");
        assert!(kept_art.contains("<details data-export-fold=\"\" open=\"\">\n<summary>Open</summary>"), "{kept_art}");
        assert_eq!(kept_art, article(&html));
        assert!(!kept.contains("export-folds-expanded\""), "{kept}");

        // Default PDF, and PDF with folds off, still open every fold.
        for o in [
            ExportOptions { pdf: true, ..opts.clone() },
            ExportOptions { pdf: true, pdf_expand_folds: false, interactive_folds: false, ..opts.clone() },
        ] {
            let pdf = render(&o);
            let art = article(&pdf);
            assert!(pdf.contains("export-folds-expanded\">"), "{pdf}");
            assert!(!art.contains("<details class=\"note-section\"") && !art.contains("<details data-export-fold=\"\">\n"), "{art}");
        }
        // HTML ignores the PDF option.
        assert_eq!(render(&ExportOptions { pdf_expand_folds: false, ..opts.clone() }), html);
    }

    #[test]
    fn folded_headings_match_by_position_not_by_slug() {
        // Image alt text does not count in heading slugs, so the first heading
        // gets `plan` and the second gets `plan-sketch` (position 1).
        let md = "## Plan ![sketch](sketch.png)\n\nOne\n\n## Plan sketch\n\nTwo\n";
        let mut opts = test_opts();
        opts.pdf = true;
        opts.pdf_expand_folds = false;
        opts.folded_headings.insert(1);
        let html = export_html_document(md, &opts, &mut PlainFormulaRenderer, &NoopHighlighter).unwrap().html;
        let art = &html[html.find("<article>").unwrap()..html.find("</article>").unwrap()];
        assert!(art.contains(r#"<details class="note-section" open=""><summary class="section-head"><h2 id="plan">"#), "{art}");
        assert!(art.contains(r#"<details class="note-section"><summary class="section-head"><h2 id="plan-sketch">Plan sketch</h2>"#), "{art}");
    }

    #[test]
    fn folded_headings_skip_headings_inside_details() {
        // The editor's sections are A (0) and B (1): the title and the
        // heading inside the fold have none.
        let md = "# Title\n\n<details open>\n<summary>More</summary>\n\n### Inside\n\nInside body.\n\n</details>\n\n## A\n\nA body.\n\n## B\n\nB body.\n";
        let doc = crate::Document::open(md);
        let heads: Vec<String> = crate::outline::section_headings(&doc).into_iter().map(|(_, _, id)| id).collect();
        assert_eq!(heads, ["a", "b"]);
        let mut opts = test_opts();
        opts.pdf = true;
        opts.pdf_expand_folds = false;
        opts.folded_headings.insert(1);
        let html = export_html_document(md, &opts, &mut PlainFormulaRenderer, &NoopHighlighter).unwrap().html;
        let art = &html[html.find("<article>").unwrap()..html.find("</article>").unwrap()];
        assert!(art.contains(r#"<details class="note-section" open=""><summary class="section-head"><h2 id="a">A</h2>"#), "{art}");
        assert!(art.contains(r#"<details class="note-section"><summary class="section-head"><h2 id="b">B</h2>"#), "{art}");
        assert!(art.contains("A body.") && art.contains("B body."), "{art}");
    }

    #[test]
    fn folded_headings_are_read_from_the_whole_note_as_the_editor_reads_it() {
        // The editor reads the second `---` pair as front matter too, so
        // its only section is B (position 0); A has no fold key and prints open.
        let md = "---\ntitle: T\n---\n---\n## A\n---\n\nA body\n\n## B\n\nB body\n";
        let heads: Vec<String> =
            crate::outline::section_headings(&crate::Document::open(md)).into_iter().map(|(_, _, id)| id).collect();
        assert_eq!(heads, ["b"]);
        let mut opts = test_opts();
        opts.pdf = true;
        opts.pdf_expand_folds = false;
        opts.folded_headings.insert(0);
        for src in [md.to_string(), md.replace('\n', "\r\n")] {
            let html = export_html_document(&src, &opts, &mut PlainFormulaRenderer, &NoopHighlighter).unwrap().html;
            let art = &html[html.find("<article>").unwrap()..html.find("</article>").unwrap()];
            assert!(art.contains(r#"<details class="note-section" open=""><summary class="section-head"><h2>A</h2>"#), "{art}");
            assert!(art.contains(r#"<details class="note-section"><summary class="section-head"><h2 id="b">B</h2>"#), "{art}");
            assert!(art.contains("A body") && art.contains("B body"), "{art}");
        }
    }

    #[test]
    fn plain_and_custom_folds_follow_the_pdf_fold_option() {
        let md = concat!(
            "<details>\n<summary>Run `cargo test`</summary>\n<p>Body</p>\n</details>\n\n",
            "<details>\n<summary>Show a `</summary>\n<p>Body</p>\n</details>\n\n",
            "Before <details><summary>Label</summary>Body</details> After\n",
        );
        let render = |o: &ExportOptions| {
            export_html_document(md, o, &mut PlainFormulaRenderer, &NoopHighlighter).unwrap().html
        };
        let article = |h: &str| h[h.find("<article>").unwrap()..h.find("</article>").unwrap()].to_string();
        let html = render(&test_opts());
        assert_eq!(folds_of(&article(&html)), (1, 2));
        let expanded = render(&ExportOptions { pdf: true, ..test_opts() });
        let kept = render(&ExportOptions { pdf: true, pdf_expand_folds: false, ..test_opts() });
        assert!(expanded.contains("export-folds-expanded\">"), "{expanded}");
        assert!(!kept.contains("export-folds-expanded\"") && !html.contains("export-folds-expanded\""));
        assert_eq!(article(&kept), article(&html));
        assert_eq!(article(&html).matches(" open=\"\"").count(), 0);
        assert_eq!(article(&expanded).matches(" open=\"\"").count(), 3);
    }

    #[test]
    fn heading_slugs_and_toc_include_display_math_quotes_and_hardbreaks() {
        let md = "## _A_ [B](b.md)\n\nC\\\nD\n---\n\n## $$x^2$$\n\n> ## Q\n";
        let res = export_html_document(md, &test_opts(), &mut PlainFormulaRenderer, &NoopHighlighter).unwrap();
        let html = &res.html;
        assert!(html.contains(r#"<h2 id="a-b">"#), "{html}");
        assert!(html.contains(r#"<h2 id="c-d">"#), "{html}");
        assert!(html.contains(r#"<h2 id="x2">"#), "{html}");
        assert!(html.contains(r#"<h2 id="q">Q</h2>"#), "{html}");
        assert!(html.contains(r##"<a href="#a-b">"##), "{html}");
        assert!(html.contains(r##"<a href="#c-d">"##), "{html}");
        assert!(html.contains(r##"<a href="#x2">"##), "{html}");
        assert!(html.contains(r##"<a href="#q">Q</a>"##), "{html}");
    }

    #[test]
    fn bare_urls_and_pdf_raw_html_note_links_match_electron() {
        let md = "Visit https://example.com and https://example.com/a_(b). 看 https://example.com，好 [https://example.com](https://example.com) <a href=\"other.md\">Note</a>\n";
        let html_out = export_html_document(md, &test_opts(), &mut PlainFormulaRenderer, &NoopHighlighter).unwrap();
        assert!(html_out.html.contains(r#"<a href="https://example.com" rel="noreferrer">https://example.com</a>"#), "{}", html_out.html);
        assert!(html_out.html.contains(r#"<a href="https://example.com/a_(b)" rel="noreferrer">https://example.com/a_(b)</a>."#), "{}", html_out.html);
        assert!(html_out.html.contains(r#"看 <a href="https://example.com" rel="noreferrer">https://example.com</a>，好"#), "{}", html_out.html);
        assert!(!html_out.html.contains("<a href=\"https://example.com\" rel=\"noreferrer\"><a "), "{}", html_out.html);

        let pdf_opts = ExportOptions { pdf: true, toc: false, ..test_opts() };
        let pdf_out = export_html_document(md, &pdf_opts, &mut PlainFormulaRenderer, &NoopHighlighter).unwrap();
        assert!(!pdf_out.html.contains("other.md"), "{}", pdf_out.html);
        assert!(pdf_out.html.contains(" Note\n") || pdf_out.html.contains(" Note"), "{}", pdf_out.html);
    }

    #[test]
    fn image_export_enforces_grants_svg_alt_math_and_exact_align() {
        let dir = std::env::temp_dir().join(format!("marklore-f15-test-{}", std::process::id()));
        let sub = dir.join("sub");
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&sub).unwrap();
        let png = [0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a, 0, 0, 0, 13, b'I', b'H', b'D', b'R', 0, 0, 0, 1, 0, 0, 0, 1, 8, 2, 0, 0, 0, 0, 0, 0, 0];
        fs::write(dir.join("out.png"), &png).unwrap();
        fs::write(sub.join("a.png"), &png).unwrap();

        let md = concat!(
            "![P $x$](../out.png)\n\n",
            "![](data:image/svg+xml;utf8,<svg/>)\n\n",
            "<div class=\"copyright\"><img src=\"a.png\" height=\"80\"></div>\n\n",
            "![Miss $y$](miss.png)\n",
        );
        let mut opts = test_opts();
        opts.note_path = Some(sub.join("note.md"));
        let res = export_html_document(md, &opts, &mut PlainFormulaRenderer, &NoopHighlighter).unwrap();
        let html = &res.html;
        let article = &html[html.find("<article>").unwrap()..];
        assert!(article.contains(r#"<span class="export-image-note">P x（未授权访问图片）</span>"#), "{article}");
        assert!(article.contains(r#"src="data:image/svg+xml;base64,"#), "{article}");
        assert!(article.contains(r#"<div class="copyright"><img "#), "{article}");
        assert!(article.contains(r#"height="80""#), "{article}");
        assert!(!article.contains("image-align-right"), "{article}");
        assert!(article.contains(r#"<span class="export-image-note">Miss y</span>"#), "{article}");
        assert_eq!(res.embedded_images, 1, "{html}");

        // Granting ../out.png allows embedding it with math in alt preserved.
        opts.image_grants.files.insert(dir.join("out.png").canonicalize().unwrap());
        let granted = export_html_document("![P $x$](../out.png)\n", &opts, &mut PlainFormulaRenderer, &NoopHighlighter).unwrap();
        assert_eq!(granted.embedded_images, 1, "{}", granted.html);
        assert!(granted.html.contains(r#"alt="P x""#), "{}", granted.html);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn captions_export_figures_only_when_titled_outside_prose() {
        let png = [0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a, 0, 0, 0, 13, b'I', b'H', b'D', b'R', 0, 0, 0, 1, 0, 0, 0, 1, 8, 2, 0, 0, 0, 0, 0, 0, 0];
        let dir = std::env::temp_dir().join(format!("marklore-caption-exp-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("a.png"), &png).unwrap();
        let md = concat!(
            "![A](a.png \"Lone cap\")\n\n",
            "![Untitled](a.png)\n\n",
            "<p align=\"right\"><img src=\"a.png\" width=\"40%\" title=\"Right cap\"></p>\n\n",
            "<img src=\"a.png\" width=\"48%\" title=\"R1\"> <img src=\"a.png\" width=\"48%\">\n\n",
            "- ![Li](a.png \"List cap\")\n\n",
            "| L | R |\n| :--- | ---: |\n| ![C1](a.png \"Cell cap\") | Text |\n\n",
            "Prose ![ico](a.png \"Tip\") stays inline.\n",
        );
        let mut opts = test_opts();
        opts.note_path = Some(dir.join("note.md"));
        let res = export_html_document(md, &opts, &mut PlainFormulaRenderer, &NoopHighlighter).unwrap();
        let art = &res.html[res.html.find("<article>").unwrap()..];
        assert!(art.contains("<figcaption>Lone cap</figcaption></figure>"), "{art}");
        assert!(art.contains("image-align-right"), "{art}");
        assert!(art.contains("<figcaption>Right cap</figcaption></figure>"), "{art}");
        assert!(art.contains("<figcaption>R1</figcaption></figure>"), "{art}");
        assert!(art.contains("<li><figure class=\"image-figure\">"), "{art}");
        assert!(art.contains("<figcaption>List cap</figcaption></figure>\n</li>"), "{art}");
        assert!(art.contains("<td style=\"text-align:left\"><figure class=\"image-figure\">"), "{art}");
        assert!(art.contains("<figcaption>Cell cap</figcaption></figure></td>"), "{art}");
        assert!(!art.contains("<figcaption>Tip</figcaption>"), "{art}");
        assert!(!art.contains("<figcaption>Untitled</figcaption>"), "{art}");
        assert!(res.html.contains("figure.image-figure"), "{}", res.html);
        assert!(res.html.contains("break-inside: avoid"), "{}", res.html);
        assert!(res.html.contains("min-width: min(240px, 100%);"), "{}", res.html);
        assert!(res.html.contains("style=\"--fig-w: 40%;\""), "{art}");
        assert!(res.html.contains("max-height: 240mm;"), "{}", res.html);
        assert!(res.html.contains("div[align=\"right\" i] img"), "{}", res.html);
        assert!(res.html.contains("div[align=\"left\" i] img"), "{}", res.html);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn html_wrapper_context_exports_headings_nested_and_unclosed_cleanly() {
        let opts = test_opts();
        let md = concat!(
            "<div align=\"center\">\n\n",
            "# Wrapped Title\n\n",
            "**Area**\n\n",
            "<div align=\"right\">\n\n",
            "Inner\n\n",
            "</div>\n\n",
            "</div>\n\n",
            "## Next Section\n\n",
            "Body\n\n",
            "</div>\n\n",
            "Still in section\n",
        );
        let res = export_html_document(md, &opts, &mut PlainFormulaRenderer, &NoopHighlighter).unwrap();
        let art = &res.html[res.html.find("<article>").unwrap()..res.html.find("</article>").unwrap()];
        // Heading inside <div align="center"> is NOT wrapped in <section class="note-section">.
        assert!(art.contains("<div align=\"center\">\n<h1 id=\"wrapped-title\">Wrapped Title</h1>\n<p><strong>Area</strong></p>\n<div align=\"right\">\n<p>Inner</p>\n</div>\n</div>\n"), "{art}");
        // Following heading starts a clean section and stray </div> does not close section-body.
        assert!(art.contains("<details class=\"note-section\" open=\"\"><summary class=\"section-head\"><h2 id=\"next-section\">Next Section</h2></summary><div class=\"section-body\"><p>Body</p>\n<p>Still in section</p>\n</div></details>"), "{art}");
        let expanded = export_html_document(
            md,
            &ExportOptions { interactive_folds: false, ..opts.clone() },
            &mut PlainFormulaRenderer,
            &NoopHighlighter,
        )
        .unwrap();
        let exp_art = &expanded.html[expanded.html.find("<article>").unwrap()..expanded.html.find("</article>").unwrap()];
        assert!(exp_art.contains("<section class=\"note-section\"><h2 id=\"next-section\">Next Section</h2><div class=\"section-body\"><p>Body</p>\n<p>Still in section</p>\n</div></section>"), "{exp_art}");

        // Unclosed wrapper applies to EOF and closes cleanly before footnotes.
        let unclosed = "<div align=\"center\">\n\nCentered[^1]\n\n[^1]: Note\n";
        let res2 = export_html_document(unclosed, &opts, &mut PlainFormulaRenderer, &NoopHighlighter).unwrap();
        let art2 = &res2.html[res2.html.find("<article>").unwrap()..res2.html.find("</article>").unwrap()];
        let close_pos = art2.find("</div>").expect("unclosed div must close");
        let fn_pos = art2.find("class=\"footnotes\"").expect("footnotes present");
        assert!(close_pos < fn_pos, "unclosed wrapper should close before footnotes: {art2}");
    }

    #[test]
    fn cjk_fallback_font_size_rules_do_not_override_svg_text() {
        let opts = test_opts();
        let res = export_html_document("Inline $x$\n", &opts, &mut PlainFormulaRenderer, &NoopHighlighter).unwrap();
        assert!(res.html.contains(".katex .cjk_fallback:not(text) {\n  font-size: calc(1em / var(--math-inline-scale));"));
        assert!(res.html.contains(".katex-display .cjk_fallback:not(text) {\n  font-size: calc(1em / var(--math-display-scale));"));
        assert!(!res.html.contains(".katex-display .cjk_fallback {\n  font-size:"));
        assert!(res.html.contains(".katex .cjk_fallback{font-family:"));
    }

    #[test]
    fn toc_links_flow_inline_and_dock_on_wide_windows() {
        let md = "# Title\n\n## 一、折叠标题与 `<details>` 折叠块\n\n## 二、公式 $f(x)$\n";
        let res = export_html_document(md, &test_opts(), &mut PlainFormulaRenderer, &NoopHighlighter).unwrap();
        assert!(res.html.contains(".export-toc a {\n  display: block;"));
        assert!(!res.html.contains(".export-toc a {\n  display: flex;"));
        assert!(res.html.contains("@media screen and (min-width: 901px)"));
        assert!(res.html.contains("body.with-toc:not(.export-paged) .export-toc-panel"));
        assert!(res.html.contains("@media screen and (min-width: 1001px)"));
        assert!(res.html.contains("body.with-toc {\n    padding-right: 0;"));
        assert!(res.html.contains("<code>&lt;details&gt;</code>"));
    }

    #[test]
    fn wide_tables_emit_reading_columns_without_dead_sort_markup() {
        let md = concat!(
            "| 编号 | 模块名称 | 负责人 | 所属子系统 | 关键配置项 | 导出状态说明 | 备注信息 |\n",
            "| :--- | :--- | :---: | :--- | :--- | :--- | ---: |\n",
            "| T01 | 独立 HTML 导出 | 核心组 | `marklore-core` | `export_toc` | 单文件内联 CSS 与字体子集，无脚本 CSP | 96 MB 上限 |\n",
            "| T04 | 表格列宽优化 | 排版组 | `tablewidths` | `table_width` | 阅读视图按中文 4em 下限计算可读列宽并横向滚动 | 导出缺失 |\n",
        );
        let res = export_html_document(md, &test_opts(), &mut PlainFormulaRenderer, &NoopHighlighter).unwrap();
        assert!(!res.html.contains("sortable-header"));
        assert!(!res.html.contains("aria-sort="));
        assert!(res.html.contains(r#"<table class="reading-columns" style="--table-min-width:"#));
        assert!(res.html.contains("--table-print-scale:"));
        assert!(res.html.contains("<colgroup><col style=\"width:"));
        assert!(res.html.contains("max-width: none;"));
        assert!(res.html.contains("font-size: calc(1em * var(--table-print-scale, 1));"));
    }

    #[test]
    fn footnotes_use_single_divider_and_hide_backrefs_in_print() {
        let md = "正文[^1]。\n\n[^1]: 脚注说明。\n";
        for style in [ExportReadingStyle::Standard, ExportReadingStyle::Relaxed, ExportReadingStyle::Compact] {
            let mut opts = test_opts();
            opts.reading_style = style;
            let res = export_html_document(md, &opts, &mut PlainFormulaRenderer, &NoopHighlighter).unwrap();
            assert!(res.html.contains("--fn-sep-display: none;"), "{style:?}");
            assert!(!res.html.contains("--fn-sep-display: block;"), "{style:?}");
            assert!(res.html.contains(".footnote-backref {\n    display: none;"), "{style:?}");
            assert!(res.html.contains("class=\"footnote-backref\""), "{style:?}");
        }
    }

    #[test]
    fn many_column_containers_export_in_linear_time() {
        let n = 2_000;
        let opener = "<div class=\"columns\">\n<div class=\"column\">\n\nx\n\n";
        let unclosed = opener.repeat(n);
        let nested = format!("{}{}after\n", opener.repeat(n), "</div>\n</div>\n".repeat(n));
        for (label, src) in [("unclosed", unclosed), ("nested", nested)] {
            crate::columns::reset_steps();
            export_html::reset_col_event_visits();
            let t0 = std::time::Instant::now();
            let res = export_html_document(&src, &test_opts(), &mut PlainFormulaRenderer, &NoopHighlighter).unwrap();
            let elapsed = t0.elapsed();
            let steps = crate::columns::step_count();
            let visits = export_html::col_event_visits();
            let lines = src.split('\n').count();
            eprintln!("T325 {label} ({n} containers, {lines} lines): elapsed={elapsed:?}, steps={steps}, event_visits={visits}");
            assert!(!res.html.is_empty());
            assert!(steps <= 12 * lines, "{label}: {steps} steps for {lines} lines (elapsed={elapsed:?})");
            assert!(visits <= 12 * lines, "{label}: {visits} event visits for {lines} lines (elapsed={elapsed:?})");
        }
    }

    #[test]
    fn table_export_leaves_image_alt_events_intact_while_escaping_cell_table_tags() {
        let img = "data:image/svg+xml;utf8,<svg/>";
        let para_md = format!("![Diagram</td>]({img})\n");
        let para_html = export_html_document(&para_md, &test_opts(), &mut PlainFormulaRenderer, &NoopHighlighter)
            .unwrap()
            .html;
        assert!(para_html.contains("alt=\"Diagram\""), "{para_html}");

        for extra in ["", "\n<!-- note -->\n"] {
            let md = format!(
                "| A | B |\n| --- | --- |\n| ![Diagram</td>]({img}) | x</td>y </th> |\n| ![Cap</th>]({img} \"Cap\") | plain |\n{extra}"
            );
            let html = export_html_document(&md, &test_opts(), &mut PlainFormulaRenderer, &NoopHighlighter)
                .unwrap()
                .html;
            let art = &html[html.find("<article>").unwrap()..html.find("</article>").unwrap()];
            assert!(art.contains("alt=\"Diagram&lt;/td&gt;\""), "extra={extra:?}: {art}");
            assert!(art.contains("alt=\"Cap&lt;/th&gt;\""), "extra={extra:?}: {art}");
            assert!(art.contains("x&lt;/td&gt;y &lt;/th&gt;"), "extra={extra:?}: {art}");
        }
    }

    #[test]
    fn table_row_header_uses_resolved_reference_links() {
        let md = concat!(
            "| Col A | Col B |\n",
            "| --- | --- |\n",
            "| [**Label**][ref] | Value |\n",
            "| **Plain** | Value 2 |\n\n",
            "[ref]: /target\n",
        );
        let html = export_html_document(md, &test_opts(), &mut PlainFormulaRenderer, &NoopHighlighter)
            .unwrap()
            .html;
        let art = &html[html.find("<article>").unwrap()..html.find("</article>").unwrap()];
        assert!(
            art.contains("<th scope=\"row\"><a href=\"/target\" rel=\"noreferrer\"><strong>Label</strong></a></th>"),
            "{art}"
        );
        assert!(art.contains("<th scope=\"row\"><strong>Plain</strong></th>"), "{art}");

        // Without the reference definition, literal brackets are outside strong so it is not a row header.
        let unresolved = "| Col A | Col B |\n| --- | --- |\n| [**Label**][missing] | Value |\n";
        let html2 = export_html_document(unresolved, &test_opts(), &mut PlainFormulaRenderer, &NoopHighlighter)
            .unwrap()
            .html;
        let art2 = &html2[html2.find("<article>").unwrap()..html2.find("</article>").unwrap()];
        assert!(!art2.contains("<th scope=\"row\">"), "{art2}");
    }

    #[test]
    fn unclosed_html_comment_preserves_following_block_content() {
        let md = "<p>Before</p>\n<!--\n<p>Keep me</p>\n<details>\n\n<summary>Label</summary>\n<p>Body</p>\n</details>\n<!-- End -->";
        let art = article_of(md);
        assert!(art.contains("<p>Before</p>"), "{art}");
        assert!(art.contains("&lt;!--"), "{art}");
        assert!(art.contains("<p>Keep me</p>"), "{art}");
        assert!(art.contains("<details>\n"), "{art}");
        assert!(art.contains("<summary>Label</summary>"), "{art}");
        assert!(art.contains("<p>Body</p>"), "{art}");
        assert!(art.contains("</details>"), "{art}");
    }

    #[test]
    fn script_comment_with_nested_script_tags_does_not_end_script_early() {
        let md = "<details open>\n<summary>Overview</summary>\n<script>/*<!--<script></script><details>-->*/</script>\n<p>Body</p>\n</details>\n\nAfter";
        let art = article_of(md);
        assert_eq!(art.matches("<details").count(), 1, "{art}");
        assert!(!art.contains("--&gt;"), "{art}");
        assert!(art.contains("<p>Body</p>"), "{art}");
        let close = art.find("</details>").expect("closing details");
        let after = art.find("<p>After</p>").expect("After paragraph");
        assert!(close < after, "outer details swallowed After: {art}");
    }

    #[test]
    fn script_with_many_comment_openers_before_closer_stays_linear() {
        let md = format!(
            "<script>{}-->\n</script>\n\nAfter\n",
            "<!-- ".repeat(20_000)
        );
        export_html::take_comment_bytes();
        let art = article_of(&md);
        let searched = export_html::take_comment_bytes();
        assert!(art.contains("<p>After</p>"), "{art}");
        assert!(!art.contains("<script"), "{art}");
        assert!(searched > 0 && searched <= 64 * md.len(), "{searched} bytes searched for comment ends in {} bytes", md.len());
    }

    #[test]
    fn repeated_script_blocks_with_comment_openers_stay_linear() {
        for tail in ["", "-->", "<!--\n"] {
            let md = format!("{}{tail}\n\nAfter\n", "<script><!--</script>".repeat(5_000));
            export_html::take_comment_bytes();
            let art = article_of(&md);
            let searched = export_html::take_comment_bytes();
            assert!(art.contains("<p>After</p>"), "{tail:?}: {art}");
            assert!(!art.contains("<script"), "{tail:?}: {art}");
            assert!(searched <= 8 * md.len(), "{tail:?}: {searched} bytes searched in {} bytes", md.len());

            export_html::take_comment_bytes();
            let parts = scan_html_parts(&md, &["script"], |_| true);
            let scan_searched = export_html::take_comment_bytes();
            assert!(!parts.is_empty());
            assert!(scan_searched <= 8 * md.len(), "{tail:?}: scan {scan_searched} bytes searched in {} bytes", md.len());
        }
        let nested = "<script><!--</script><script><!--<script></script>--><details></details></script>\n\nAfter\n";
        let art = article_of(nested);
        assert!(!art.contains("<details"), "{art}");
        assert!(art.contains("<p>After</p>"), "{art}");
    }

    #[test]
    fn unwrapped_raw_anchor_emits_no_stray_close_tag() {
        let render = |md: &str| {
            let opts = test_opts();
            let mut formulas = PlainFormulaRenderer;
            let hl = NoopHighlighter;
            let mut assets = ();
            let mut resolver = |href: &str| {
                if href.contains("drop.md") {
                    LinkAction::Unwrap
                } else {
                    LinkAction::Keep(href.to_string())
                }
            };
            let mut ctx = ExportContext {
                opts: &opts,
                formulas: &mut formulas,
                highlighter: &hl,
                assets: &mut assets,
                heading_table: None,
                body_line_base: 0,
                note_src: None,
                note_doc: None,
                footnote_index: None,
                own_html_targets: HtmlTargets::default(),
                headings: Vec::new(),
                warnings: Vec::new(),
                left_out_images: 0,
                embedded_images: 0,
                unique_image_reads: 0,
                total_html_bytes: 0,
                starts_with_h1: false,
                id_prefix: None,
                heading_title_level: None,
                heading_shift: 0,
                footnotes: FootnoteState::default(),
                link_resolver: Some(&mut resolver),
                out_of_set_links: 0,
                image_auth: None,
                image_cache: None,
                media_sink: None,
                media_root_prefix: String::new(),
                max_images: MAX_IMAGES,
                max_html_bytes: MAX_EXPORT_BYTES,
                note_label: None,
                left_out_closers: Vec::new(),
                section_spans: Vec::new(),
            };
            let html = render_markdown_body(md, &mut ctx).unwrap();
            (html, ctx.out_of_set_links)
        };
        assert_eq!(render("<a href=\"drop.md\">text\n\nAfter\n"), ("<p>text</p>\n<p>After</p>\n".to_string(), 1));
        assert_eq!(render("<a href=\"drop.md\">text</a> <a href=\"keep.md\">ok</a>\n"), ("<p>text <a href=\"keep.md\">ok</a></p>\n".to_string(), 1));
        assert_eq!(render("<a href=\"drop.md\"><b>inner\n\nAfter\n"), ("<p><b>inner</b>\n</p>\n<p>After</p>\n".to_string(), 1));
    }

    #[test]
    fn export_shows_front_matter_as_a_card_and_rules_as_text() {
        for (note, end, inner) in crate::properties::front_samples() {
            let html = export_html_document(&note, &test_opts(), &mut PlainFormulaRenderer, &NoopHighlighter).unwrap().html;
            assert_eq!(html.contains(r#"<details class="front-matter""#), end > 0, "{note:?}");
            assert_eq!(html.contains(r#"id="in-front""#), inner, "{note:?}");
        }
    }

    fn assert_all_fnrefs_exist_and_no_raw_inline(html: &str) {
        let article = &html[html.find("<article>").unwrap()..html.find("</article>").unwrap()];
        assert!(!article.contains("^["), "raw inline footnote left in export: {article}");
        assert!(!article.contains("[^"), "raw named footnote left in export: {article}");
        let mut refs = Vec::new();
        let mut rest = article;
        while let Some(pos) = rest.find("href=\"#fnref") {
            let after = &rest[pos + "href=\"#".len()..];
            let end = after.find('"').unwrap();
            refs.push(&after[..end]);
            rest = &after[end..];
        }
        assert!(!refs.is_empty(), "expected at least one fnref backref link: {article}");
        for id in refs {
            assert!(
                article.contains(&format!("id=\"{id}\"")),
                "backref target id=\"{id}\" missing from export: {article}"
            );
        }
    }

    #[test]
    fn second_yaml_block_does_not_desync_later_footnotes() {
        let md_body = concat!(
            "---\n",
            "title: T\n",
            "---\n",
            "---\n",
            "## A\n",
            "---\n\n",
            "## B^[note]\n\n",
            "After[^x].\n\n",
            "[^x]: Def\n",
        );
        let html = export_html_document(md_body, &test_opts(), &mut PlainFormulaRenderer, &NoopHighlighter)
            .unwrap()
            .html;
        assert_all_fnrefs_exist_and_no_raw_inline(&html);

        let md_fn = concat!(
            "Lead[^a].\n\n",
            "[^a]:\n",
            "    ---\n",
            "    ## X\n",
            "    ---\n\n",
            "    ## Y^[in2]\n",
        );
        let html_fn = export_html_document(md_fn, &test_opts(), &mut PlainFormulaRenderer, &NoopHighlighter)
            .unwrap()
            .html;
        assert_all_fnrefs_exist_and_no_raw_inline(&html_fn);
    }

    #[test]
    fn compact_details_with_leading_comment_matches_index_in_export() {
        let md = "<details><!-- note --><summary>S^[one]</summary>Body</details>\n\nAfter^[two]\n";
        let doc = crate::Document::open(md);
        let idx = FootnoteIndex::build(&doc);
        assert_eq!(idx.entries.len(), 1);
        assert_eq!(idx.inline_body(1), Some("two"));

        let html = export_html_document(md, &test_opts(), &mut PlainFormulaRenderer, &NoopHighlighter)
            .unwrap()
            .html;
        assert!(html.contains("S^[one]"), "expected literal summary text: {html}");
        assert!(html.contains("id=\"fn1\""), "{html}");
        assert!(html.contains("id=\"fnref1\""), "{html}");
        assert!(!html.contains("id=\"fn2\""), "{html}");
    }

    #[test]
    fn export_indexes_each_notes_footnotes_once() {
        use crate::export_multi::{
            MultiExportOptions, MultiExportPlan, PlanItem, PlannedNote,
            export_multi_html_document_with_assets, export_multi_html_folder_with_assets,
        };
        use crate::footnotes::{build_count, reset_build_count};

        let one = "# One\n\nText^[a].\n";
        let two = "# Two\n\nText^[b].\n";

        reset_build_count();
        export_html_document(one, &test_opts(), &mut PlainFormulaRenderer, &NoopHighlighter).unwrap();
        assert_eq!(build_count(), 1, "single-note export must build footnotes once");

        let plan = MultiExportPlan {
            note_count: 2,
            items: vec![
                PlanItem::Note(PlannedNote {
                    path: Some(PathBuf::from("/lib/one.md")),
                    title: "One".into(),
                    index_label: None,
                    depth: 0,
                    listed: true,
                    inline_markdown: Some(one.into()),
                    folded_headings: Default::default(),
                    est_bytes: 0,
                }),
                PlanItem::Note(PlannedNote {
                    path: Some(PathBuf::from("/lib/two.md")),
                    title: "Two".into(),
                    index_label: None,
                    depth: 0,
                    listed: true,
                    inline_markdown: Some(two.into()),
                    folded_headings: Default::default(),
                    est_bytes: 0,
                }),
            ],
            ..Default::default()
        };
        let mopts = MultiExportOptions {
            title: "Book".into(),
            page_breaks: false,
            paged: false,
            library_roots: Vec::new(),
            image_grants: Default::default(),
            export: Default::default(),
        };
        reset_build_count();
        export_multi_html_document_with_assets(
            &plan,
            &HashMap::new(),
            &mopts,
            &mut PlainFormulaRenderer,
            &NoopHighlighter,
            &mut (),
            None,
            |_, _| {},
        )
        .unwrap();
        assert_eq!(build_count(), 2, "multi-note export must build each note's footnotes once");

        let dir = std::env::temp_dir().join(format!("marklore-fn-once-{}", std::process::id()));
        let (src_dir, out_dir) = (dir.join("src"), dir.join("out"));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&src_dir).unwrap();
        fs::write(src_dir.join("one.md"), one).unwrap();
        fs::write(src_dir.join("two.md"), two).unwrap();
        fs::write(src_dir.join("_目录.md"), "# Book\n\nIntro^[idx].\n\n- [One](one.md)\n- [Two](two.md)\n").unwrap();
        let fplan = MultiExportPlan {
            note_count: 2,
            items: vec![
                PlanItem::Note(PlannedNote {
                    path: Some(src_dir.join("one.md")),
                    title: "One".into(),
                    index_label: None,
                    depth: 0,
                    listed: true,
                    inline_markdown: None,
                    folded_headings: Default::default(),
                    est_bytes: 0,
                }),
                PlanItem::Note(PlannedNote {
                    path: Some(src_dir.join("two.md")),
                    title: "Two".into(),
                    index_label: None,
                    depth: 0,
                    listed: true,
                    inline_markdown: None,
                    folded_headings: Default::default(),
                    est_bytes: 0,
                }),
            ],
            ..Default::default()
        };
        let fopts = MultiExportOptions {
            library_roots: vec![src_dir.clone()],
            ..mopts
        };
        reset_build_count();
        export_multi_html_folder_with_assets(
            &fplan,
            &HashMap::new(),
            &out_dir,
            &fopts,
            Some(&src_dir),
            &[],
            &mut PlainFormulaRenderer,
            &NoopHighlighter,
            &mut (),
            None,
            |_, _| {},
        )
        .unwrap();
        let _ = fs::remove_dir_all(&dir);
        assert_eq!(build_count(), 3, "folder export must build each note and index footnotes once");
    }

    #[test]
    fn folder_export_uses_pass1_snapshot_when_file_changes_between_passes() {
        use crate::export_multi::{
            MultiExportOptions, MultiExportPlan, PlanItem, PlannedNote,
            export_multi_html_folder_with_assets,
        };

        let dir = std::env::temp_dir().join(format!("marklore-folder-race-{}", std::process::id()));
        let (src_dir, out_dir) = (dir.join("src"), dir.join("out"));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&src_dir).unwrap();
        let one_path = src_dir.join("one.md");
        let two_path = src_dir.join("two.md");
        fs::write(&one_path, "# One\n\nSee [two](two.md#alias).\n").unwrap();
        fs::write(src_dir.join("_目录.md"), "See [two](two.md#alias).\n").unwrap();
        fs::write(
            &two_path,
            "# Two\n\n<a id=\"old\" name=\"alias\"></a>Text[^a].\n\n[^a]: old-note\n",
        )
        .unwrap();

        let plan = MultiExportPlan {
            note_count: 2,
            items: vec![
                PlanItem::Note(PlannedNote {
                    path: Some(one_path),
                    title: "One".into(),
                    index_label: None,
                    depth: 0,
                    listed: true,
                    inline_markdown: None,
                    folded_headings: Default::default(),
                    est_bytes: 0,
                }),
                PlanItem::Note(PlannedNote {
                    path: Some(two_path.clone()),
                    title: "Two".into(),
                    index_label: None,
                    depth: 0,
                    listed: true,
                    inline_markdown: None,
                    folded_headings: Default::default(),
                    est_bytes: 0,
                }),
            ],
            ..Default::default()
        };
        let opts = MultiExportOptions {
            title: "Book".into(),
            page_breaks: false,
            paged: false,
            library_roots: vec![src_dir.clone()],
            image_grants: Default::default(),
            export: Default::default(),
        };
        export_multi_html_folder_with_assets(
            &plan,
            &HashMap::new(),
            &out_dir,
            &opts,
            Some(&src_dir),
            &[],
            &mut PlainFormulaRenderer,
            &NoopHighlighter,
            &mut (),
            None,
            |done, _| {
                if done == 1 {
                    fs::write(
                        &two_path,
                        "# Two\n\n<a id=\"new\" name=\"alias\"></a>Text[^a].\n\n[^a]: new-note\n",
                    )
                    .unwrap();
                }
            },
        )
        .unwrap();
        assert!(fs::read_to_string(&two_path).unwrap().contains("new-note"));
        let index_html = fs::read_to_string(out_dir.join("index.html")).unwrap();
        assert!(index_html.contains("href=\"two.html#old\""), "{index_html}");
        let one_html = fs::read_to_string(out_dir.join("one.html")).unwrap();
        let two_html = fs::read_to_string(out_dir.join("two.html")).unwrap();
        let leftover_tmp: Vec<_> = fs::read_dir(&out_dir)
            .unwrap()
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().ends_with(".tmp"))
            .collect();
        let _ = fs::remove_dir_all(&dir);
        assert!(one_html.contains("href=\"two.html#old\""), "{one_html}");
        assert!(two_html.contains("id=\"old\""), "{two_html}");
        assert!(two_html.contains("old-note"), "{two_html}");
        assert!(!two_html.contains("id=\"new\""), "{two_html}");
        assert!(!two_html.contains("new-note"), "{two_html}");
        assert!(!two_html.contains("[^a]"), "{two_html}");
        assert!(leftover_tmp.is_empty(), "{leftover_tmp:?}");
        assert_all_fnrefs_exist_and_no_raw_inline(&two_html);
    }

    #[test]
    fn tight_list_formula_keeps_display_and_footnote() {
        for (md, block) in [
            ("- \\[x\\]\n  After^[note]\n", false),
            ("- \\[\n  x\n  \\]\n  After^[note]\n", true),
            ("100. \\[\n     x\n     \\]\n     After^[note]\n", true),
        ] {
            let doc = crate::Document::open(md);
            assert_eq!(doc.save(), md);
            let crate::Block::List { items, .. } = &doc.blocks[0].block else { panic!("{md:?}") };
            let blocks = &items[0].blocks;
            assert_eq!(blocks.len(), if block { 2 } else { 1 }, "{md:?}");
            assert_eq!(matches!(blocks[0], crate::Block::MathDisplay { .. }), block, "{md:?}");
            let res = export_html_document(md, &test_opts(), &mut PlainFormulaRenderer, &NoopHighlighter)
                .unwrap();
            let html = &res.html;
            assert_eq!(html.contains("<div class=\"math-block\">"), block, "{md:?} -> {html}");
            assert_eq!(html.contains("<span class=\"formula\">"), !block, "{md:?} -> {html}");
            assert!(html.contains("href=\"#fn1\""), "{md:?} -> {html}");
            assert!(html.contains("id=\"fnref1\""), "{md:?} -> {html}");
            assert!(html.contains("href=\"#fnref1\""), "{md:?} -> {html}");
            assert!(!html.contains("^[note]"), "{md:?} -> {html}");
            assert_all_fnrefs_exist_and_no_raw_inline(html);
        }
    }
}
