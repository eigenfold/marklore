//! Image import into `assets/` and Markdown insertion matching Electron's
//! `desktop/files.mjs` (`importImage`, `importImageBytes`), `desktop/main.mjs`
//! (`insertImages`), `src/image-insertion.js`, and `src/markdown-edits.js`.

use std::collections::hash_map::RandomState;
use std::fs::{self, OpenOptions};
use std::hash::{BuildHasher, Hasher};
use std::io::Write;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use crate::doc::Document;
use crate::edit::{ATOM, Caret, TextPath};
use crate::i18n::{t, tf};
use crate::model::{Block, Inline};

/// Maximum single-image byte size (32 MB, matching `desktop/files.mjs` `MAX_BYTES`).
pub const MAX_IMAGE_BYTES: usize = 32 * 1024 * 1024;
/// Maximum total bytes in one `insertImages` batch (64 MB, matching `desktop/main.mjs`).
pub const MAX_BATCH_BYTES: usize = 64 * 1024 * 1024;
/// Maximum images in one batch (`desktop/main.mjs`).
pub const MAX_BATCH_COUNT: usize = 20;
/// Maximum decoded pixel count for clipboard bitmaps (`desktop/main.mjs`).
pub const MAX_CLIPBOARD_PIXELS: u64 = 40_000_000;
/// Maximum non-image files in one drop (`desktop/preload.cjs`).
pub const MAX_DROPPED_FILES: usize = 100;

/// Allowed image extensions (lowercase, without leading dot).
pub const ALLOWED_EXTS: &[&str] = &["png", "jpg", "jpeg", "gif", "webp", "bmp", "svg"];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImportedImage {
    pub url: String,
    pub label: String,
}

/// Whether `path` has a supported image extension (case-insensitive).
pub fn is_image_path(path: &Path) -> bool {
    normalized_image_ext(path).is_some()
}

/// Returns the normalized lowercase `.ext` if `path` has an allowed image extension.
pub fn normalized_image_ext(path: &Path) -> Option<String> {
    let ext = path.extension()?.to_str()?.to_ascii_lowercase();
    ALLOWED_EXTS
        .iter()
        .any(|allowed| *allowed == ext)
        .then(|| format!(".{ext}"))
}

/// Whether `ext` (with leading dot, lowercase) is an allowed image extension.
pub fn is_allowed_ext(ext: &str) -> bool {
    let Some(stripped) = ext.strip_prefix('.') else {
        return false;
    };
    !stripped.is_empty() && ALLOWED_EXTS.contains(&stripped)
}

static UUID_COUNTER: AtomicU64 = AtomicU64::new(1);

fn random_u64() -> u64 {
    let mut h = RandomState::new().build_hasher();
    h.write_u64(UUID_COUNTER.fetch_add(1, Ordering::Relaxed));
    h.finish()
}

/// Generates an RFC 4122 version-4 UUID string using standard library OS-seeded randomness.
pub fn generate_uuid_v4() -> String {
    let a = random_u64().to_le_bytes();
    let b = random_u64().to_le_bytes();
    let mut bytes = [0u8; 16];
    bytes[..8].copy_from_slice(&a);
    bytes[8..].copy_from_slice(&b);
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    format!(
        "{:02x}{:02x}{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
        bytes[0], bytes[1], bytes[2], bytes[3],
        bytes[4], bytes[5],
        bytes[6], bytes[7],
        bytes[8], bytes[9],
        bytes[10], bytes[11], bytes[12], bytes[13], bytes[14], bytes[15]
    )
}

/// Checks whether canonical path `child` stays within canonical path `parent`
/// (matching Electron's `within(root, file)`).
pub fn within(parent: &Path, child: &Path) -> bool {
    let mut p_it = parent.components();
    let mut c_it = child.components();
    loop {
        match (p_it.next(), c_it.next()) {
            (None, _) => return true,
            (Some(_), None) => return false,
            (Some(pc), Some(cc)) => {
                if !components_equal(pc, cc) {
                    return false;
                }
            }
        }
    }
}

fn components_equal(a: Component<'_>, b: Component<'_>) -> bool {
    #[cfg(windows)]
    {
        match (a, b) {
            (Component::Prefix(pa), Component::Prefix(pb)) => {
                pa.as_os_str().to_string_lossy().eq_ignore_ascii_case(&pb.as_os_str().to_string_lossy())
            }
            (Component::Normal(na), Component::Normal(nb)) => {
                na.to_string_lossy().eq_ignore_ascii_case(&nb.to_string_lossy())
            }
            _ => a == b,
        }
    }
    #[cfg(not(windows))]
    {
        a == b
    }
}

fn check_saved_note(note_path: &Path) -> Result<PathBuf, String> {
    if note_path.as_os_str().is_empty() {
        return Err(t("请先保存笔记，再插入本地图片。").to_string());
    }
    let real = fs::canonicalize(note_path)
        .map_err(|_| t("请先保存笔记，再插入本地图片。").to_string())?;
    if !real.is_file() {
        return Err(t("请先保存笔记，再插入本地图片。").to_string());
    }
    Ok(real)
}

/// Copies raw image `bytes` with extension `ext` (including leading `.`, e.g. `".png"`)
/// into `<note_dir>/assets/image-<uuid><ext>` without overwriting existing files.
pub fn import_image_bytes(
    note_path: &Path,
    bytes: &[u8],
    ext: &str,
    label: &str,
) -> Result<ImportedImage, String> {
    let note_real = check_saved_note(note_path)?;
    let ext_lower = ext.to_ascii_lowercase();
    if bytes.is_empty() || bytes.len() > MAX_IMAGE_BYTES || !is_allowed_ext(&ext_lower) {
        return Err(t("图片类型不支持或超过 32 MB").to_string());
    }
    let parent = note_real
        .parent()
        .ok_or_else(|| t("图片目录位于笔记文件夹之外").to_string())?;
    let folder = parent.join("assets");
    fs::create_dir_all(&folder).map_err(|e| tf!("无法创建图片目录：{e}", e => e))?;
    let resolved = fs::canonicalize(&folder)
        .map_err(|_| t("图片目录位于笔记文件夹之外").to_string())?;
    if !within(parent, &resolved) {
        return Err(t("图片目录位于笔记文件夹之外").to_string());
    }

    for _ in 0..8 {
        let name = format!("image-{}{}", generate_uuid_v4(), ext_lower);
        let dest = resolved.join(&name);
        match OpenOptions::new().write(true).create_new(true).open(&dest) {
            Ok(mut f) => {
                if let Err(e) = f.write_all(bytes) {
                    let _ = fs::remove_file(&dest);
                    return Err(tf!("无法写入图片：{e}", e => e));
                }
                let clean_label = if label.is_empty() {
                    t("图片").to_string()
                } else {
                    label.to_string()
                };
                return Ok(ImportedImage {
                    url: format!("assets/{name}"),
                    label: clean_label,
                });
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(tf!("无法写入图片：{e}", e => e)),
        }
    }
    Err(t("无法生成唯一的图片文件名").to_string())
}

/// Validates and copies `source` image file into `<note_dir>/assets/image-<uuid><ext>`.
pub fn import_image(note_path: &Path, source: &Path) -> Result<ImportedImage, String> {
    let _ = check_saved_note(note_path)?;
    let real = fs::canonicalize(source)
        .map_err(|_| t("请选择 PNG、JPEG、GIF、WebP、BMP 或 SVG 图片").to_string())?;
    let Some(ext) = normalized_image_ext(&real) else {
        return Err(t("请选择 PNG、JPEG、GIF、WebP、BMP 或 SVG 图片").to_string());
    };
    let meta = fs::metadata(&real)
        .map_err(|_| t("文件过大（上限 32 MB）或不是普通文件").to_string())?;
    if !meta.is_file() || meta.len() > MAX_IMAGE_BYTES as u64 {
        return Err(t("文件过大（上限 32 MB）或不是普通文件").to_string());
    }
    let bytes = fs::read(&real)
        .map_err(|_| t("文件过大（上限 32 MB）或不是普通文件").to_string())?;
    if bytes.len() > MAX_IMAGE_BYTES {
        return Err(t("文件过大").to_string());
    }
    if bytes.is_empty() {
        return Err(t("图片类型不支持或超过 32 MB").to_string());
    }
    let label = real
        .file_stem()
        .and_then(|s| s.to_str())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| t("图片"));
    import_image_bytes(note_path, &bytes, &ext, label)
}

/// Imports a batch of 1–20 image files with a 64 MB combined size budget
/// (matching Electron `desktop/main.mjs` `insertImages`).
pub fn import_image_files(
    note_path: &Path,
    sources: &[PathBuf],
) -> Result<(Vec<ImportedImage>, Vec<String>), String> {
    let _ = check_saved_note(note_path)?;
    if sources.is_empty() || sources.len() > MAX_BATCH_COUNT {
        return Err(t("每次可插入 1–20 张图片").to_string());
    }
    let mut images = Vec::new();
    let mut errors = Vec::new();
    let mut total: u64 = 0;
    for path in sources {
        match fs::metadata(path) {
            Ok(meta) if meta.is_file() => {
                total = total.saturating_add(meta.len());
                if total > MAX_BATCH_BYTES as u64 {
                    errors.push(t("图片合计超过 64 MB").to_string());
                    continue;
                }
            }
            _ => {}
        }
        match import_image(note_path, path) {
            Ok(img) => images.push(img),
            Err(e) => errors.push(e),
        }
    }
    Ok((images, errors))
}

fn is_entity_after_amp(rest: &str) -> bool {
    let bytes = rest.as_bytes();
    if bytes.is_empty() {
        return false;
    }
    let start = if bytes[0] == b'#' { 1 } else { 0 };
    let mut len = 0usize;
    for &b in &bytes[start..] {
        if b == b';' {
            return len > 0;
        }
        if !(b.is_ascii_alphanumeric() || b == b'_') {
            return false;
        }
        len += 1;
    }
    false
}

/// Escapes image `alt` text to match Electron's `src/markdown-edits.js` + `src/rich/markdown.js`.
pub fn escape_alt(label: &str) -> String {
    let collapsed = collapse_newlines_to_space(if label.is_empty() { t("图片") } else { label });
    let chars: Vec<char> = collapsed.chars().collect();
    let mut out = String::with_capacity(collapsed.len());
    for (i, &c) in chars.iter().enumerate() {
        let escape = match c {
            '`' | '*' | '\\' | '~' | '[' | ']' | '$' | '<' => true,
            '_' => {
                let prev_word = i > 0 && (chars[i - 1].is_ascii_alphanumeric() || chars[i - 1] == '_');
                let next_word = i + 1 < chars.len() && (chars[i + 1].is_ascii_alphanumeric() || chars[i + 1] == '_');
                !(prev_word && next_word)
            }
            '&' => {
                let byte_after = collapsed.char_indices().nth(i).map(|(b, ch)| b + ch.len_utf8()).unwrap_or(collapsed.len());
                is_entity_after_amp(&collapsed[byte_after..])
            }
            _ => false,
        };
        if escape {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

fn collapse_newlines_to_space(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut in_nl = false;
    for c in s.chars() {
        if c == '\r' || c == '\n' {
            if !in_nl {
                out.push(' ');
                in_nl = true;
            }
        } else {
            in_nl = false;
            out.push(c);
        }
    }
    out
}

/// Formats an image destination URL matching Electron's `src/rich/markdown.js` `address()`.
pub fn format_destination(url: &str) -> String {
    let normalized = url.replace('\\', "/");
    if normalized.is_empty() || normalized.chars().any(|c| c.is_whitespace() || c == '<' || c == '>') {
        let mut out = String::with_capacity(normalized.len() + 2);
        out.push('<');
        for c in normalized.chars() {
            match c {
                '\n' | '\r' => out.push(' '),
                '<' | '>' | '\\' => {
                    out.push('\\');
                    out.push(c);
                }
                _ => out.push(c),
            }
        }
        out.push('>');
        out
    } else {
        let mut out = String::with_capacity(normalized.len());
        for c in normalized.chars() {
            if c == '(' || c == ')' {
                out.push('\\');
            }
            out.push(c);
        }
        out
    }
}

/// Formats `![alt](url)` matching Electron's `src/rich/markdown.js` image serializer.
pub fn format_image_markdown(img: &ImportedImage) -> String {
    format!("![{}]({})", escape_alt(&img.label), format_destination(&img.url))
}

impl Document {
    /// The block an image put in at `p` goes after, where the text at `p` is
    /// no place to split: a table cell, a formula, code, or anything else kept
    /// as source. Nothing of such a text makes room for the image.
    pub fn image_goes_after(&self, p: &TextPath) -> Option<TextPath> {
        let raw = |p: &TextPath| matches!(self.node(p), Some(Block::Raw { .. }));
        if p.cell.is_some() {
            return Some(TextPath { cell: None, ..p.clone() });
        }
        if raw(p) || self.is_math_display(p) {
            return Some(p.clone());
        }
        Self::split_raw_html_path(p).map(|(block, _)| block).filter(raw)
    }

    /// Inserts one or more image blocks at `caret`, matching Electron's
    /// `insertImages` / `insertMarkdown("images", …)` (`src/rich/commands.js`).
    pub fn insert_images(&mut self, caret: &Caret, images: &[ImportedImage]) -> Caret {
        if images.is_empty() {
            return caret.clone();
        }
        let sources: Vec<String> = images.iter().map(format_image_markdown).collect();

        let img_blocks: Vec<Block> = sources
            .iter()
            .map(|s| Block::Paragraph(vec![Inline::Raw { source: s.clone() }]))
            .collect();
        let n = img_blocks.len();

        if let Some(target) = self.image_goes_after(&caret.path) {
            self.insert_after_block(&target, img_blocks);
            return Caret {
                path: Self::sibling_after(&target, n),
                at: ATOM.len_utf8(),
            };
        }

        let Some(mut left) = self.flat(&caret.path) else {
            return caret.clone();
        };
        let at = caret.at.min(left.text.len());
        let is_empty_para = left.text.is_empty()
            && matches!(self.node(&caret.path), Some(Block::Paragraph(_)));
        let heading_level = match self.node(&caret.path) {
            Some(Block::Heading { level, .. }) => Some(*level),
            _ => None,
        };

        if is_empty_para {
            self.replace_block_with(&caret.path, img_blocks);
            return Caret {
                path: Self::sibling_after(&caret.path, n - 1),
                at: ATOM.len_utf8(),
            };
        }
        if at == 0 {
            self.insert_blocks_at(&caret.path, true, img_blocks);
            return Caret {
                path: Self::sibling_after(&caret.path, n),
                at: 0,
            };
        }
        if at >= left.text.len() {
            self.insert_after_block(&caret.path, img_blocks);
            return Caret {
                path: Self::sibling_after(&caret.path, n),
                at: ATOM.len_utf8(),
            };
        }
        let right = left.split_off(at);
        self.set_flat(&caret.path, &left);
        let right_block = match heading_level {
            Some(level) => Block::Heading {
                level,
                content: right.to_inlines(),
            },
            None => Block::Paragraph(right.to_inlines()),
        };
        let mut inserted = img_blocks;
        inserted.push(right_block);
        self.insert_after_block(&caret.path, inserted);
        Caret {
            path: Self::sibling_after(&caret.path, n + 1),
            at: 0,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::treeops::is_markdown_path;

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("marklore-imgins-{tag}-{}", generate_uuid_v4()));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn one() -> Vec<ImportedImage> {
        vec![ImportedImage {
            url: "assets/image-UUID1.png".to_string(),
            label: "pic".to_string(),
        }]
    }

    fn two() -> Vec<ImportedImage> {
        vec![
            ImportedImage { url: "assets/image-UUID1.png".to_string(), label: "pic1".to_string() },
            ImportedImage { url: "assets/image-UUID2.jpg".to_string(), label: "pic2".to_string() },
        ]
    }

    fn caret_at(doc: &Document, needle: &str, after: bool) -> Caret {
        for p in doc.text_paths() {
            let f = doc.flat(&p).unwrap();
            if let Some(ix) = f.text.find(needle) {
                return Caret {
                    path: p,
                    at: if after { ix + needle.len() } else { ix },
                };
            }
        }
        for b in 0..doc.blocks.len() {
            for p in doc.places_in(b) {
                if let Some(f) = doc.flat(&p) {
                    if let Some(ix) = f.text.find(needle) {
                        return Caret {
                            path: p,
                            at: if after { ix + needle.len() } else { ix },
                        };
                    }
                }
            }
        }
        panic!("needle {needle:?} not found");
    }

    #[test]
    fn uuid_v4_format_and_uniqueness() {
        let a = generate_uuid_v4();
        let b = generate_uuid_v4();
        assert_ne!(a, b);
        assert_eq!(a.len(), 36);
        assert_eq!(&a[14..15], "4");
        assert!(matches!(&a[19..20], "8" | "9" | "a" | "b"));
    }

    #[test]
    fn extension_and_classification_helpers() {
        for ext in ["png", "PNG", "jpg", "JPEG", "gif", "webp", "bmp", "svg"] {
            assert!(is_image_path(Path::new(&format!("dir/file.{ext}"))), "{ext}");
        }
        for ext in ["md", "markdown", "mdown", "mkd", "txt", "MD"] {
            assert!(is_markdown_path(Path::new(&format!("dir/note.{ext}"))), "{ext}");
            assert!(!is_image_path(Path::new(&format!("dir/note.{ext}"))), "{ext}");
        }
        // AVIF cannot be shown, so it is not taken.
        assert!(!is_image_path(Path::new("dir/file.avif")));
        assert!(!is_image_path(Path::new("dir/file.exe")));
        assert!(!is_markdown_path(Path::new("dir/file.pdf")));
    }

    #[test]
    fn import_validates_note_type_size_and_never_overwrites() {
        // Unsaved / nonexistent note path
        assert_eq!(
            import_image_bytes(Path::new(""), b"png", ".png", "x").unwrap_err(),
            "请先保存笔记，再插入本地图片。"
        );
        let dir = temp_dir("import");
        let missing_note = dir.join("missing.md");
        assert_eq!(
            import_image_bytes(&missing_note, b"png", ".png", "x").unwrap_err(),
            "请先保存笔记，再插入本地图片。"
        );

        let note = dir.join("note.md");
        fs::write(&note, "hello\n").unwrap();

        // Unsupported type or empty bytes
        assert_eq!(
            import_image_bytes(&note, b"", ".png", "x").unwrap_err(),
            "图片类型不支持或超过 32 MB"
        );
        assert_eq!(
            import_image_bytes(&note, b"abc", ".tiff", "x").unwrap_err(),
            "图片类型不支持或超过 32 MB"
        );

        for name in ["bad.tiff", "bad.avif"] {
            let bad_file = dir.join(name);
            fs::write(&bad_file, b"abc").unwrap();
            assert_eq!(
                import_image(&note, &bad_file).unwrap_err(),
                "请选择 PNG、JPEG、GIF、WebP、BMP 或 SVG 图片"
            );
        }

        // Over 32 MB
        let big_file = dir.join("big.png");
        {
            let f = fs::File::create(&big_file).unwrap();
            f.set_len((MAX_IMAGE_BYTES + 1) as u64).unwrap();
        }
        assert_eq!(
            import_image(&note, &big_file).unwrap_err(),
            "文件过大（上限 32 MB）或不是普通文件"
        );

        // Successful import creates assets/image-<uuid>.png with identical bytes
        let src_png = dir.join("My Pic.PNG");
        let payload = b"\x89PNG\r\n\x1a\nfake-png-bytes";
        fs::write(&src_png, payload).unwrap();
        let imp1 = import_image(&note, &src_png).unwrap();
        let imp2 = import_image(&note, &src_png).unwrap();
        assert_ne!(imp1.url, imp2.url);
        assert!(imp1.url.starts_with("assets/image-"));
        assert!(imp1.url.ends_with(".png"));
        assert_eq!(imp1.label, "My Pic");
        assert_eq!(fs::read(dir.join(&imp1.url)).unwrap(), payload);
        assert_eq!(fs::read(dir.join(&imp2.url)).unwrap(), payload);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn within_detects_escape_outside_note_folder() {
        let note_dir = Path::new("/tmp/notes/sub");
        assert!(within(note_dir, Path::new("/tmp/notes/sub/assets")));
        assert!(!within(note_dir, Path::new("/tmp/notes/other")));
        assert!(!within(note_dir, Path::new("/tmp/notes")));

        #[cfg(unix)]
        {
            let dir = temp_dir("escape");
            let note_dir = dir.join("note_dir");
            let outside = dir.join("outside");
            fs::create_dir_all(&note_dir).unwrap();
            fs::create_dir_all(&outside).unwrap();
            let note = note_dir.join("note.md");
            fs::write(&note, "hi\n").unwrap();
            std::os::unix::fs::symlink(&outside, note_dir.join("assets")).unwrap();
            assert_eq!(
                import_image_bytes(&note, b"123", ".png", "x").unwrap_err(),
                "图片目录位于笔记文件夹之外"
            );
            let _ = fs::remove_dir_all(&dir);
        }
    }

    #[test]
    fn batch_import_enforces_count_and_64mb_limit() {
        let dir = temp_dir("batch");
        let note = dir.join("note.md");
        fs::write(&note, "hi\n").unwrap();
        let pic = dir.join("p.png");
        fs::write(&pic, b"123").unwrap();

        assert_eq!(import_image_files(&note, &[]).unwrap_err(), "每次可插入 1–20 张图片");
        let too_many = vec![pic.clone(); 21];
        assert_eq!(import_image_files(&note, &too_many).unwrap_err(), "每次可插入 1–20 张图片");

        // 3 files x 25 MB = 75 MB (> 64 MB) -> first 2 succeed, 3rd hits combined limit
        let mut bigs = Vec::new();
        for i in 0..3 {
            let p = dir.join(format!("b{i}.png"));
            let f = fs::File::create(&p).unwrap();
            f.set_len(25 * 1024 * 1024).unwrap();
            bigs.push(p);
        }
        let (imgs, errs) = import_image_files(&note, &bigs).unwrap();
        assert_eq!(imgs.len(), 2);
        assert_eq!(errs, vec!["图片合计超过 64 MB"]);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn insert_images_matches_electron_markdown_in_all_contexts() {
        // Empty doc
        let mut doc = Document::open("");
        doc.insert_images(&Caret { path: TextPath::top(0), at: 0 }, &one());
        assert_eq!(doc.save(), "![pic](assets/image-UUID1.png)");

        // Paragraph middle
        let mut doc = Document::open("hello world\n");
        let c = caret_at(&doc, "hello", true);
        doc.insert_images(&c, &one());
        assert_eq!(doc.save(), "hello\n\n![pic](assets/image-UUID1.png)\n\n world\n");

        // Paragraph start
        let mut doc = Document::open("hello world\n");
        let c = caret_at(&doc, "hello", false);
        doc.insert_images(&c, &one());
        assert_eq!(doc.save(), "![pic](assets/image-UUID1.png)\n\nhello world\n");

        // Paragraph end
        let mut doc = Document::open("hello world\n");
        let c = caret_at(&doc, "world", true);
        doc.insert_images(&c, &one());
        assert_eq!(doc.save(), "hello world\n\n![pic](assets/image-UUID1.png)\n");

        // Paragraph two images middle & end
        let mut doc = Document::open("hello world\n");
        let c = caret_at(&doc, "hello", true);
        doc.insert_images(&c, &two());
        assert_eq!(
            doc.save(),
            "hello\n\n![pic1](assets/image-UUID1.png)\n\n![pic2](assets/image-UUID2.jpg)\n\n world\n"
        );

        let mut doc = Document::open("hello world\n");
        let c = caret_at(&doc, "world", true);
        doc.insert_images(&c, &two());
        assert_eq!(
            doc.save(),
            "hello world\n\n![pic1](assets/image-UUID1.png)\n\n![pic2](assets/image-UUID2.jpg)\n"
        );

        // List item middle, end, two images
        let mut doc = Document::open("- first item\n- second\n");
        let c = caret_at(&doc, "first", true);
        doc.insert_images(&c, &one());
        assert_eq!(doc.save(), "- first\n\n  ![pic](assets/image-UUID1.png)\n\n   item\n- second\n");

        let mut doc = Document::open("- first item\n- second\n");
        let c = caret_at(&doc, "item", true);
        doc.insert_images(&c, &one());
        assert_eq!(doc.save(), "- first item\n\n  ![pic](assets/image-UUID1.png)\n- second\n");

        let mut doc = Document::open("- first item\n- second\n");
        let c = caret_at(&doc, "item", true);
        doc.insert_images(&c, &two());
        assert_eq!(
            doc.save(),
            "- first item\n\n  ![pic1](assets/image-UUID1.png)\n\n  ![pic2](assets/image-UUID2.jpg)\n- second\n"
        );

        // Quote middle, end, two images
        let mut doc = Document::open("> quote line\n");
        let c = caret_at(&doc, "quote", true);
        doc.insert_images(&c, &one());
        assert_eq!(doc.save(), "> quote\n>\n> ![pic](assets/image-UUID1.png)\n>\n>  line\n");

        let mut doc = Document::open("> quote line\n");
        let c = caret_at(&doc, "line", true);
        doc.insert_images(&c, &one());
        assert_eq!(doc.save(), "> quote line\n>\n> ![pic](assets/image-UUID1.png)\n");

        let mut doc = Document::open("> quote line\n");
        let c = caret_at(&doc, "line", true);
        doc.insert_images(&c, &two());
        assert_eq!(
            doc.save(),
            "> quote line\n>\n> ![pic1](assets/image-UUID1.png)\n>\n> ![pic2](assets/image-UUID2.jpg)\n"
        );

        // Heading middle & end
        let mut doc = Document::open("# Title\n\nBody\n");
        let c = caret_at(&doc, "Title", true);
        doc.insert_images(&c, &one());
        assert_eq!(doc.save(), "# Title\n\n![pic](assets/image-UUID1.png)\n\nBody\n");

        let mut doc = Document::open("# Title\n\nBody\n");
        let c = caret_at(&doc, "Ti", true);
        doc.insert_images(&c, &one());
        assert_eq!(doc.save(), "# Ti\n\n![pic](assets/image-UUID1.png)\n\n# tle\n\nBody\n");

        // Label escaping & empty label
        let mut doc = Document::open("hello\n");
        let c = caret_at(&doc, "hello", true);
        doc.insert_images(
            &c,
            &[ImportedImage {
                url: "assets/image-UUID1.png".to_string(),
                label: "a*b_c$d`e\\f[g]h".to_string(),
            }],
        );
        assert_eq!(
            doc.save(),
            "hello\n\n![a\\*b_c\\$d\\`e\\\\f\\[g\\]h](assets/image-UUID1.png)\n"
        );

        let mut doc = Document::open("hello\n");
        let c = caret_at(&doc, "hello", true);
        doc.insert_images(
            &c,
            &[ImportedImage {
                url: "assets/image-UUID1.png".to_string(),
                label: String::new(),
            }],
        );
        assert_eq!(doc.save(), "hello\n\n![图片](assets/image-UUID1.png)\n");

        // Source is no place to split, wherever the caret is in it.
        for (src, path) in [
            ("```\nabcd\n```\n", TextPath::top(0)),
            ("<div>ab <b>cd</b></div>\n", TextPath::top(0)),
            ("<div>ab <b>cd</b></div>\n", Document::raw_html_path(&TextPath::top(0), 0)),
        ] {
            for at in [0, 2, 100] {
                let mut doc = Document::open(&format!("{src}\nTail\n"));
                doc.insert_images(&Caret { path: path.clone(), at }, &one());
                assert_eq!(doc.save(), format!("{src}\n![pic](assets/image-UUID1.png)\n\nTail\n"), "{path:?} {at}");
            }
        }
    }
}
