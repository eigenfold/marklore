//! Bundled Source Serif 4 Latin faces and on-demand reading/UI/code font
//! state (`fonts\` next to `marklore-gate.settings`), registered into GPUI at
//! startup and as downloads finish.

use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::io::Read;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, LazyLock, RwLock};
use std::time::Instant;

use flate2::read::ZlibDecoder;
use gpui::{App, Context, Task, Window};
use marklore_core::font_cache::{
    DownloadError, download_pack, ensure_prepared_font, load_ready, prune_stale_prepared_fonts,
    remove_pack,
};
use marklore_core::font_catalog::{
    FAMILY_SERIF_LATIN, FAMILY_SERIF_SC, FONT_FILES, FONT_PACKS,
    FileDownloadState, PackStatus, SERIF_CJK_CANDIDATES, SERIF_LATIN_CANDIDATES, feed_url,
    font_file, font_pack, pack_state,
};
use marklore_core::font_sfnt::prepare_downloaded_font;
use marklore_core::system_fonts::{SystemFontFamily, font_folders, scan_system_fonts};

use crate::shell::Shell;

pub const SERIF_LATIN: &str = FAMILY_SERIF_LATIN;
pub const SERIF_CJK: &str = FAMILY_SERIF_SC;

const SERIF_LATIN_ROMAN_Z: &[u8] = include_bytes!("../../../assets/fonts/MarkloreSerifLatin-Roman.ttf.z");
const SERIF_LATIN_ITALIC_Z: &[u8] = include_bytes!("../../../assets/fonts/MarkloreSerifLatin-Italic.ttf.z");

const SERIF_ASSETS: [(&str, &[u8], usize); 2] = [
    ("MarkloreSerifLatin-Roman.ttf.z", SERIF_LATIN_ROMAN_Z, 324_960),
    ("MarkloreSerifLatin-Italic.ttf.z", SERIF_LATIN_ITALIC_Z, 333_344),
];

#[derive(Clone, Debug, Default)]
struct FontSnapshot {
    dir: PathBuf,
    files: BTreeMap<String, FileDownloadState>,
    registered: BTreeSet<String>,
    offline: bool,
    system_families: Option<Vec<SystemFontFamily>>,
}

static SNAPSHOT: LazyLock<RwLock<FontSnapshot>> = LazyLock::new(|| {
    let mut files = BTreeMap::new();
    for spec in FONT_FILES {
        files.insert(spec.id.to_string(), FileDownloadState::Absent);
    }
    RwLock::new(FontSnapshot {
        dir: PathBuf::new(),
        files,
        registered: BTreeSet::new(),
        offline: false,
        system_families: None,
    })
});
static FONT_REV: AtomicU64 = AtomicU64::new(1);

pub fn fonts_dir() -> PathBuf {
    crate::desktop::data_path("fonts")
}

#[allow(dead_code)]
pub fn revision() -> u64 {
    FONT_REV.load(Ordering::Acquire)
}

pub fn is_ready(id: &str) -> bool {
    SNAPSHOT
        .read()
        .unwrap()
        .files
        .get(id)
        .is_some_and(|s| matches!(s, FileDownloadState::Ready))
}

#[cfg(feature = "shot")]
pub fn registered_count() -> usize {
    SNAPSHOT.read().unwrap().registered.len()
}

#[allow(dead_code)]
pub fn file_path(file_name: &str) -> Option<PathBuf> {
    let snap = SNAPSHOT.read().unwrap();
    let spec = FONT_FILES.iter().find(|f| f.file == file_name)?;
    matches!(snap.files.get(spec.id), Some(FileDownloadState::Ready))
        .then(|| snap.dir.join(spec.file))
}

#[allow(dead_code)]
pub fn pack_status(pack_id: &str) -> PackStatus {
    let Some(pack) = FONT_PACKS.iter().find(|p| p.id == pack_id) else {
        return PackStatus::Absent;
    };
    let snap = SNAPSHOT.read().unwrap();
    pack_state(pack, &snap.files)
}

#[allow(dead_code)]
pub fn is_offline() -> bool {
    SNAPSHOT.read().unwrap().offline
}

#[allow(dead_code)]
pub fn system_families() -> Option<Vec<SystemFontFamily>> {
    SNAPSHOT.read().unwrap().system_families.clone()
}

pub(crate) fn update_file_state(id: &str, state: FileDownloadState, offline: Option<bool>) {
    let mut snap = SNAPSHOT.write().unwrap();
    if !matches!(state, FileDownloadState::Ready) {
        snap.registered.remove(id);
    }
    snap.files.insert(id.to_string(), state);
    if let Some(off) = offline {
        snap.offline = off;
    }
    FONT_REV.fetch_add(1, Ordering::AcqRel);
}

#[derive(Default)]
pub(crate) struct FontStore {
    system_scan: Option<Task<()>>,
    active: HashMap<String, ActiveDownload>,
}

struct ActiveDownload {
    cancel: Arc<AtomicBool>,
    _task: Task<()>,
}

impl FontStore {
    #[allow(dead_code)]
    pub(crate) fn is_scanning(&self) -> bool {
        self.system_scan.is_some()
    }

    /// Scans installed system font families once per session off the UI thread.
    #[allow(dead_code)]
    pub(crate) fn ensure_system_fonts(&mut self, cx: &mut Context<Shell>) {
        if system_families().is_some() || self.system_scan.is_some() {
            return;
        }
        let folders = font_folders();
        let bg = cx.background_executor().spawn(async move { scan_system_fonts(&folders) });
        self.system_scan = Some(cx.spawn(async move |shell, cx| {
            let list = bg.await;
            let _ = shell.update(cx, |shell, cx| {
                shell.fonts_store().system_scan = None;
                SNAPSHOT.write().unwrap().system_families = Some(list);
                FONT_REV.fetch_add(1, Ordering::AcqRel);
                if let Some(panel) = &mut shell.settings_panel {
                    panel.refresh_open_select();
                }
                cx.notify();
            });
        }));
    }

    #[allow(dead_code)]
    pub(crate) fn start_download(
        &mut self,
        pack_id: &str,
        window: &mut Window,
        cx: &mut Context<Shell>,
    ) {
        let Some(pack) = font_pack(pack_id) else {
            return;
        };
        if self.active.contains_key(pack.id) {
            return;
        }
        let todo: Vec<&'static str> = pack
            .files
            .iter()
            .copied()
            .filter(|id| !is_ready(id))
            .collect();
        if todo.is_empty() {
            return;
        }
        for id in &todo {
            update_file_state(id, FileDownloadState::Downloading { received: 0 }, None);
        }
        cx.notify();

        let dir = {
            let mut snap = SNAPSHOT.write().unwrap();
            if snap.dir.as_os_str().is_empty() {
                snap.dir = fonts_dir();
            }
            snap.dir.clone()
        };
        let feed = feed_url();
        let pack_key = pack.id.to_string();
        let cancel = Arc::new(AtomicBool::new(false));
        let done = Arc::new(AtomicBool::new(false));
        let counters: Arc<Vec<(&'static str, AtomicU64)>> = Arc::new(
            todo.iter()
                .map(|&id| (id, AtomicU64::new(0)))
                .collect(),
        );

        let cancel_bg = cancel.clone();
        let done_bg = done.clone();
        let counters_bg = counters.clone();
        let pack_bg = pack_key.clone();
        let bg = cx.background_executor().spawn(async move {
            let result = download_pack(&dir, &feed, &pack_bg, &cancel_bg, |fid, got| {
                if let Some((_, atom)) = counters_bg.iter().find(|(id, _)| *id == fid) {
                    atom.store(got, Ordering::Relaxed);
                }
            });
            let prepared = match result {
                Ok(paths) => {
                    let mut out = Vec::with_capacity(paths.len());
                    for (id, _) in paths {
                        let Some(spec) = font_file(&id) else {
                            done_bg.store(true, Ordering::Release);
                            return Err(DownloadError::Failed(format!("unknown font id: {id}")));
                        };
                        match ensure_prepared_font(&dir, spec) {
                            Ok(prep_path) => out.push((id, prep_path)),
                            Err(e) => {
                                done_bg.store(true, Ordering::Release);
                                return Err(DownloadError::Failed(e));
                            }
                        }
                    }
                    Ok(out)
                }
                Err(err) => Err(err),
            };
            done_bg.store(true, Ordering::Release);
            prepared
        });

        let pack_ui = pack_key.clone();
        let todo_ui = todo.clone();
        let task = cx.spawn_in(window, async move |shell, cx| {
            while !done.load(Ordering::Acquire) {
                cx.background_executor()
                    .timer(std::time::Duration::from_millis(
                        crate::shell_style::motion::FONT_PROGRESS_MS,
                    ))
                    .await;
                let _ = shell.update(cx, |_, cx| {
                    for (id, atom) in counters.iter() {
                        if !is_ready(id) {
                            update_file_state(
                                id,
                                FileDownloadState::Downloading {
                                    received: atom.load(Ordering::Relaxed),
                                },
                                None,
                            );
                        }
                    }
                    cx.notify();
                });
            }
            let result = bg.await;
            let _ = shell.update_in(cx, |shell, window, cx| {
                shell.fonts_store().active.remove(&pack_ui);
                match result {
                    Ok(loaded) => {
                        let prep_paths: Vec<PathBuf> =
                            loaded.iter().map(|(_, p)| p.clone()).collect();
                        let reg_ok = cx.text_system().add_font_files(prep_paths);
                        if let Err(err) = &reg_ok {
                            crate::log(&format!("fonts add_font_files({pack_ui}) failed: {err}"));
                        }
                        for (id, _) in loaded {
                            update_file_state(&id, FileDownloadState::Ready, Some(false));
                            if reg_ok.is_ok() {
                                SNAPSHOT.write().unwrap().registered.insert(id);
                            }
                        }
                        shell.refresh_fonts(window, cx);
                    }
                    Err(DownloadError::Canceled) => {
                        for id in &todo_ui {
                            if !is_ready(id) {
                                update_file_state(id, FileDownloadState::Absent, None);
                            }
                        }
                        cx.notify();
                    }
                    Err(DownloadError::Offline(msg)) => {
                        for id in &todo_ui {
                            if !is_ready(id) {
                                update_file_state(
                                    id,
                                    FileDownloadState::Failed { error: msg.clone() },
                                    Some(true),
                                );
                            }
                        }
                        shell.show_toast(msg, false, cx);
                        cx.notify();
                    }
                    Err(DownloadError::Failed(msg)) => {
                        for id in &todo_ui {
                            if !is_ready(id) {
                                update_file_state(
                                    id,
                                    FileDownloadState::Failed { error: msg.clone() },
                                    Some(false),
                                );
                            }
                        }
                        shell.show_toast(msg, false, cx);
                        cx.notify();
                    }
                }
            });
        });

        self.active.insert(
            pack_key,
            ActiveDownload {
                cancel,
                _task: task,
            },
        );
    }

    #[allow(dead_code)]
    pub(crate) fn cancel_download(&mut self, pack_id: &str, cx: &mut Context<Shell>) {
        if let Some(active) = self.active.remove(pack_id) {
            active.cancel.store(true, Ordering::Release);
            drop(active._task);
        }
        if let Some(pack) = font_pack(pack_id) {
            for id in pack.files {
                if matches!(
                    SNAPSHOT.read().unwrap().files.get(*id),
                    Some(FileDownloadState::Downloading { .. })
                ) {
                    update_file_state(id, FileDownloadState::Absent, None);
                }
            }
            cx.notify();
        }
    }

    #[allow(dead_code)]
    pub(crate) fn remove_pack(
        &mut self,
        pack_id: &str,
        window: &mut Window,
        cx: &mut Context<Shell>,
    ) {
        self.cancel_download(pack_id, cx);
        let Some(pack) = font_pack(pack_id) else {
            return;
        };
        let dir = {
            let mut snap = SNAPSHOT.write().unwrap();
            if snap.dir.as_os_str().is_empty() {
                snap.dir = fonts_dir();
            }
            snap.dir.clone()
        };
        for id in pack.files {
            update_file_state(id, FileDownloadState::Absent, None);
        }
        let pack_key = pack.id.to_string();
        let bg = cx
            .background_executor()
            .spawn(async move { remove_pack(&dir, &pack_key) });
        cx.spawn_in(window, async move |shell, cx| {
            let res = bg.await;
            let _ = shell.update_in(cx, |shell, window, cx| {
                if let Err(err) = res {
                    shell.show_toast(err, false, cx);
                }
                shell.refresh_fonts(window, cx);
            });
        })
        .detach();
        cx.notify();
    }

    #[allow(dead_code)]
    pub(crate) fn has_active(&self) -> bool {
        !self.active.is_empty()
    }
}

#[cfg(test)]
#[allow(dead_code)]
pub(crate) fn seed_ready_for_test(ids: &[&str]) {
    let mut snap = SNAPSHOT.write().unwrap();
    for spec in FONT_FILES {
        let st = if ids.contains(&spec.id) {
            FileDownloadState::Ready
        } else {
            FileDownloadState::Absent
        };
        snap.files.insert(spec.id.to_string(), st);
    }
    FONT_REV.fetch_add(1, Ordering::AcqRel);
}

fn decompress_font(name: &str, compressed: &[u8], expected_len: usize) -> Result<Vec<u8>, String> {
    let mut decoder = ZlibDecoder::new(compressed);
    let mut out = Vec::with_capacity(expected_len);
    decoder
        .read_to_end(&mut out)
        .map_err(|e| format!("{name}: zlib decode failed: {e}"))?;
    Ok(out)
}

/// Decompresses the bundled Source Serif 4 Latin fonts for registration with GPUI.
pub fn serif_font_bytes() -> Result<Vec<Cow<'static, [u8]>>, String> {
    let mut fonts = Vec::with_capacity(SERIF_ASSETS.len());
    for (name, compressed, expected_len) in SERIF_ASSETS {
        let bytes = decompress_font(name, compressed, expected_len)?;
        fonts.push(Cow::Owned(bytes));
    }
    Ok(fonts)
}

pub struct PreloadData {
    bundled: Vec<Cow<'static, [u8]>>,
    prepared_files: Vec<(String, PathBuf)>,
    dir: PathBuf,
    ready: BTreeSet<String>,
    bg_ms: f64,
}

/// Returns the on-demand font file IDs needed by `settings` (typeface, UI, code, and custom stacks).
pub fn needed_font_ids(settings: &crate::settings::Settings) -> Vec<&'static str> {
    use crate::settings::{CodeFont, Typeface, UiFont};
    let mut out = Vec::new();
    let push = |out: &mut Vec<&'static str>, id: &'static str| {
        if !out.contains(&id) {
            out.push(id);
        }
    };
    match settings.typeface {
        Typeface::Serif => push(&mut out, "noto-serif-sc"),
        Typeface::SerifLiterata => {
            push(&mut out, "noto-serif-sc");
            push(&mut out, "literata");
            push(&mut out, "literata-italic");
        }
        Typeface::Kai => push(&mut out, "lxgw-wenkai-screen"),
        Typeface::Balanced => push(&mut out, "noto-sans-sc"),
        Typeface::Yahei | Typeface::Classic | Typeface::Book | Typeface::System => {}
    }
    if settings.ui_font == UiFont::Default {
        push(&mut out, "noto-sans-sc");
    }
    if settings.code_font == CodeFont::Maple {
        push(&mut out, "maple-mono-cn");
        push(&mut out, "maple-mono-cn-italic");
    }
    for custom in [
        settings.reading_cjk.as_str(),
        settings.reading_latin.as_str(),
        settings.ui_family.as_str(),
        settings.code_family.as_str(),
    ] {
        if custom.is_empty() {
            continue;
        }
        for spec in FONT_FILES {
            if custom.eq_ignore_ascii_case(spec.family) {
                push(&mut out, spec.id);
            }
        }
    }
    out
}

/// Background handle for decompressing bundled Latin fonts and preparing needed
/// on-demand font files in `fonts\` off the UI thread.
pub struct Preload(std::thread::JoinHandle<Result<PreloadData, String>>);

/// Starts preloading bundled Latin fonts and file-backed on-demand fonts active in settings.
pub fn start_preload(dir: PathBuf, needed: Vec<&'static str>) -> Preload {
    Preload(std::thread::spawn(move || {
        let _mem = crate::memprof::scope(crate::memprof::TAG_FONTS);
        let t0 = Instant::now();
        let bundled = serif_font_bytes()?;
        let (_, ready) = load_ready(&dir, FONT_FILES);
        prune_stale_prepared_fonts(&dir, FONT_FILES);
        let mut prepared_files = Vec::new();
        for spec in FONT_FILES {
            if ready.contains(spec.id) && needed.contains(&spec.id) {
                match ensure_prepared_font(&dir, spec) {
                    Ok(path) => prepared_files.push((spec.id.to_string(), path)),
                    Err(err) => crate::log(&format!("fonts prepare {} failed: {err}", spec.id)),
                }
            }
        }
        Ok(PreloadData {
            bundled,
            prepared_files,
            dir,
            ready,
            bg_ms: t0.elapsed().as_secs_f64() * 1000.0,
        })
    }))
}

/// Finishes background loading and registers only bundled + active needed fonts with GPUI.
pub fn finish_preload(preload: Preload, cx: &App) -> Result<String, String> {
    let _mem = crate::memprof::scope(crate::memprof::TAG_FONTS);
    let t_wait = Instant::now();
    let data = preload
        .0
        .join()
        .map_err(|_| "font preload thread panicked".to_string())??;
    let wait_ms = t_wait.elapsed().as_secs_f64() * 1000.0;

    let reg_ids: Vec<String> = data.prepared_files.iter().map(|(id, _)| id.clone()).collect();
    let reg_paths: Vec<PathBuf> = data.prepared_files.into_iter().map(|(_, p)| p).collect();

    {
        let mut snap = SNAPSHOT.write().unwrap();
        snap.dir = data.dir;
        for spec in FONT_FILES {
            let st = if data.ready.contains(spec.id) {
                FileDownloadState::Ready
            } else {
                FileDownloadState::Absent
            };
            snap.files.insert(spec.id.to_string(), st);
        }
        snap.registered.clear();
        FONT_REV.fetch_add(1, Ordering::AcqRel);
    }

    let loaded_downloaded = data.ready.len();
    let registered_downloaded = reg_paths.len();
    let t1 = Instant::now();
    cx.text_system()
        .add_fonts(data.bundled)
        .map_err(|e| format!("add_fonts failed: {e}"))?;
    if !reg_paths.is_empty() {
        cx.text_system()
            .add_font_files(reg_paths)
            .map_err(|e| format!("add_font_files failed: {e}"))?;
        let mut snap = SNAPSHOT.write().unwrap();
        for id in reg_ids {
            snap.registered.insert(id);
        }
        FONT_REV.fetch_add(1, Ordering::AcqRel);
    }
    let add_ms = t1.elapsed().as_secs_f64() * 1000.0;

    Ok(format!(
        "loaded (ready={loaded_downloaded}, registered={registered_downloaded}, bg_load={:.1}ms, ui_wait={wait_ms:.1}ms, add_fonts={add_ms:.1}ms)",
        data.bg_ms
    ))
}

/// Lazily registers any `Ready` on-demand font files needed by `settings` that
/// were not yet registered into GPUI/DirectWrite in this session.
pub fn ensure_registered_for_settings(settings: &crate::settings::Settings, cx: &App) {
    let _mem = crate::memprof::scope(crate::memprof::TAG_FONTS);
    let needed = needed_font_ids(settings);
    let (dir, missing): (PathBuf, Vec<&'static str>) = {
        let snap = SNAPSHOT.read().unwrap();
        if snap.dir.as_os_str().is_empty() {
            return;
        }
        let missing = needed
            .into_iter()
            .filter(|id| {
                matches!(snap.files.get(*id), Some(FileDownloadState::Ready))
                    && !snap.registered.contains(*id)
            })
            .collect();
        (snap.dir.clone(), missing)
    };
    if missing.is_empty() {
        return;
    }
    let mut ids = Vec::with_capacity(missing.len());
    let mut paths = Vec::with_capacity(missing.len());
    for id in missing {
        let Some(spec) = font_file(id) else { continue };
        match ensure_prepared_font(&dir, spec) {
            Ok(path) => {
                ids.push(id.to_string());
                paths.push(path);
            }
            Err(err) => crate::log(&format!("fonts lazy prepare {id} failed: {err}")),
        }
    }
    if paths.is_empty() {
        return;
    }
    if let Err(err) = cx.text_system().add_font_files(paths) {
        crate::log(&format!("fonts lazy add_font_files failed: {err}"));
        return;
    }
    let mut snap = SNAPSHOT.write().unwrap();
    for id in ids {
        snap.registered.insert(id);
    }
    FONT_REV.fetch_add(1, Ordering::AcqRel);
}

/// Loads a newly verified font file into GPUI on the UI thread.
#[allow(dead_code)]
pub(crate) fn register_verified_file(id: &str, bytes: Vec<u8>, cx: &App) -> Result<(), String> {
    let prepared = prepare_downloaded_font(id, &bytes);
    cx.text_system()
        .add_fonts(vec![Cow::Owned(prepared)])
        .map_err(|e| format!("add_fonts failed: {e}"))?;
    update_file_state(id, FileDownloadState::Ready, Some(false));
    Ok(())
}

/// Resolves `(primary, fallbacks, cjk)` for `Typeface::Serif`, preferring the
/// bundled Latin face and downloaded `Marklore Serif SC` when ready, else
/// falling through to system Song faces.
pub fn serif_stack<F: Fn(&str) -> bool>(
    has: F,
    noto_serif_ready: bool,
    fallback_cjk: &'static str,
) -> (String, Vec<String>, &'static str) {
    let primary = SERIF_LATIN_CANDIDATES
        .iter()
        .copied()
        .chain(noto_serif_ready.then_some(SERIF_CJK))
        .chain(SERIF_CJK_CANDIDATES.iter().copied())
        .find(|c| has(c))
        .unwrap_or(fallback_cjk)
        .to_string();

    let cjk = noto_serif_ready
        .then_some(SERIF_CJK)
        .filter(|c| has(c))
        .or_else(|| SERIF_CJK_CANDIDATES.iter().copied().find(|c| has(c)))
        .unwrap_or(fallback_cjk);

    let mut fallbacks = Vec::new();
    for cand in noto_serif_ready
        .then_some(SERIF_CJK)
        .into_iter()
        .chain(SERIF_CJK_CANDIDATES.iter().copied())
        .chain(std::iter::once(fallback_cjk))
    {
        if cand != primary && has(cand) && !fallbacks.iter().any(|f| f == cand) {
            fallbacks.push(cand.to_string());
        }
    }
    (primary, fallbacks, cjk)
}

pub fn is_serif_cjk_char(ch: char) -> bool {
    matches!(
        u32::from(ch),
        0x2E80..=0x9FFF | 0xF900..=0xFAFF | 0xFE30..=0xFE4F | 0xFF00..=0xFFEF | 0x20000..=0x2FFFF
    )
}

/// Splits serif CJK runs onto `SERIF_CJK` at the role's exact CJK weight when
/// the downloaded `Noto Serif SC` face is active in `run.font.fallbacks`.
pub(crate) fn apply_serif_cjk_weights(
    text: &str,
    runs: &[gpui::TextRun],
    serif_weights: Option<crate::settings::SerifWeights>,
) -> Option<Vec<gpui::TextRun>> {
    let sw = serif_weights?;
    let mut out: Option<Vec<gpui::TextRun>> = None;
    let mut offset = 0usize;
    for (run_ix, run) in runs.iter().enumerate() {
        let end = (offset + run.len).min(text.len());
        let slice = &text[offset..end];
        let has_serif_cjk = run
            .font
            .fallbacks
            .as_ref()
            .is_some_and(|fb| fb.fallback_list().iter().any(|f| f == SERIF_CJK));
        if has_serif_cjk && slice.chars().any(is_serif_cjk_char) {
            let lat_w = run.font.weight.0.round() as u16;
            let cjk_target = if lat_w == sw.strong.weight {
                sw.strong.cjk
            } else if lat_w == sw.heading.weight {
                sw.heading.cjk
            } else if lat_w == sw.body.weight {
                sw.body.cjk
            } else {
                lat_w.clamp(200, 800).saturating_add(100).min(900)
            };
            let out = out.get_or_insert_with(|| runs[..run_ix].to_vec());
            let mut cjk_font = run.font.clone();
            cjk_font.family = SERIF_CJK.into();
            cjk_font.weight = gpui::FontWeight(cjk_target as f32);
            let mut cur_start = 0usize;
            let mut cur_is_cjk: Option<bool> = None;
            for (ix, ch) in slice.char_indices() {
                let is_cjk = is_serif_cjk_char(ch);
                if cur_is_cjk.is_some_and(|prev| prev != is_cjk) {
                    let seg_len = ix - cur_start;
                    if seg_len > 0 {
                        let mut seg = run.clone();
                        seg.len = seg_len;
                        if cur_is_cjk == Some(true) {
                            seg.font = cjk_font.clone();
                        }
                        out.push(seg);
                    }
                    cur_start = ix;
                }
                cur_is_cjk = Some(is_cjk);
            }
            let tail_len = slice.len() - cur_start;
            if tail_len > 0 {
                let mut seg = run.clone();
                seg.len = tail_len;
                if cur_is_cjk == Some(true) {
                    seg.font = cjk_font;
                }
                out.push(seg);
            }
        } else if let Some(out) = out.as_mut() {
            out.push(run.clone());
        }
        offset = end;
    }
    out
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use gpui::{
        Font, FontFallbacks, FontId, FontStyle, FontWeight, PlatformTextSystem, ShapedGlyph, TextRun,
        TextSystem, WindowTextSystem, px,
    };

    use super::*;
    use crate::settings::{SERIF_AUTO_DARK, SERIF_AUTO_LIGHT, Settings, TextWeight, Typeface, serif_weights_for};
    use crate::theme::Theme;

    fn platform_text_system() -> Arc<dyn PlatformTextSystem> {
        #[cfg(target_os = "linux")]
        {
            Arc::new(gpui_fast_wgpu::CosmicTextSystem::new_without_system_fonts(""))
        }
        // The headless Windows platform shapes nothing (`NoopTextSystem`); the
        // windowed one has DirectWrite, which needs no open window or GPU.
        #[cfg(target_os = "windows")]
        {
            gpui_platform::current_platform(false).text_system()
        }
        #[cfg(not(any(target_os = "linux", target_os = "windows")))]
        {
            gpui_platform::current_platform(true).text_system()
        }
    }

    fn test_text_systems() -> (Arc<dyn PlatformTextSystem>, WindowTextSystem) {
        let pts = platform_text_system();
        pts.add_fonts(serif_font_bytes().expect("decompress bundled serif fonts"))
            .expect("register bundled serif fonts");
        let ts = Arc::new(TextSystem::new(pts.clone()));
        (pts, WindowTextSystem::new(ts))
    }

    fn serif_font(weight: u16, style: FontStyle) -> Font {
        Font {
            family: SERIF_LATIN.into(),
            weight: FontWeight(weight as f32),
            style,
            fallbacks: Some(FontFallbacks::from_fonts(vec![SERIF_CJK.to_string()])),
            ..Default::default()
        }
    }

    fn run_font_for_char(
        shaped: &gpui::ShapedLine,
        text: &str,
        target: char,
    ) -> FontId {
        let byte_ix = text.find(target).expect("target char in text");
        shaped
            .runs
            .iter()
            .find(|run| run.glyphs.iter().any(|g| g.index == byte_ix))
            .map(|run| run.font_id)
            .expect("shaped run containing target char")
    }

    #[test]
    #[cfg_attr(target_os = "macos", ignore = "gpui's macOS platform must be created on the main thread; a test runs on a worker")]
    fn bundled_serif_latin_decompresses_and_registers() {
        let pts = platform_text_system();
        pts.add_fonts(serif_font_bytes().expect("decompress bundled serif fonts"))
            .expect("register bundled serif fonts");
        let names = pts.all_font_names();
        assert!(names.iter().any(|n| n == SERIF_LATIN), "missing {SERIF_LATIN} in {names:?}");
        assert!(!names.iter().any(|n| n == SERIF_CJK), "bundled CJK should be absent");
    }

    #[test]
    fn serif_stack_prefers_downloaded_cjk_and_falls_back_when_absent() {
        let (primary, fallbacks, cjk) =
            serif_stack(|name| matches!(name, SERIF_LATIN | SERIF_CJK | "SimSun"), true, "Microsoft YaHei");
        assert_eq!(primary, SERIF_LATIN);
        assert_eq!(cjk, SERIF_CJK);
        assert_eq!(fallbacks.first().map(String::as_str), Some(SERIF_CJK));

        let (absent_primary, absent_fb, absent_cjk) =
            serif_stack(|name| matches!(name, SERIF_LATIN | SERIF_CJK | "SimSun"), false, "Microsoft YaHei");
        assert_eq!(absent_primary, SERIF_LATIN);
        assert_eq!(absent_cjk, "SimSun");
        assert!(!absent_fb.iter().any(|f| f == SERIF_CJK));

        let (fallback_primary, _, fallback_cjk) =
            serif_stack(|name| name == "SimSun", false, "Microsoft YaHei");
        assert_eq!(fallback_primary, "SimSun");
        assert_eq!(fallback_cjk, "SimSun");
    }

    /// #T457: a cluster that asks for emoji presentation (a keycap, a symbol
    /// with U+FE0F) and the usual emoji and sequences shape as colour glyphs
    /// under each of Marklore's fallback stacks, while plain digits and
    /// letters stay in the text font. A keycap is one glyph, whichever way
    /// round its marks are. Fails with a table of every glyph.
    #[test]
    #[cfg(target_os = "windows")]
    fn emoji_clusters_shape_as_colour_glyphs_under_each_fallback_stack() {
        let (pts, wts) = test_text_systems();
        // (name, text, must be colour); the others are only reported.
        let samples: [(&str, &str, bool); 19] = [
            ("keycap1", "1\u{FE0F}\u{20E3}", true),
            ("keycap#", "#\u{FE0F}\u{20E3}", true),
            ("keycap-marks-swapped", "1\u{20E3}\u{FE0F}", true),
            ("keycap-bare", "2\u{20E3}", false), // text presentation without U+FE0F; both glyphs come from Segoe UI Emoji
            ("smile", "\u{1F600}", true),
            ("person-zwj", "\u{1F468}\u{200D}\u{1F4BB}", true),
            ("family", "\u{1F468}\u{200D}\u{1F469}\u{200D}\u{1F467}\u{200D}\u{1F466}", true),
            ("thumb-tone", "\u{1F44D}\u{1F3FD}", true),
            ("heart-fe0f", "\u{2764}\u{FE0F}", true),
            ("copyright-fe0f", "\u{00A9}\u{FE0F}", true),
            ("tm-fe0f", "\u{2122}\u{FE0F}", true),
            ("check-fe0f", "\u{2714}\u{FE0F}", true),
            ("warning-fe0f", "\u{26A0}\u{FE0F}", true),
            ("smiley-fe0f", "\u{263A}\u{FE0F}", true),
            ("rainbow-flag", "\u{1F3F3}\u{FE0F}\u{200D}\u{1F308}", true),
            ("heart-fire", "\u{2764}\u{FE0F}\u{200D}\u{1F525}", false), // Emoji 13.1; older Segoe UI Emoji draws a heart and a fire
            ("flag-cn", "\u{1F1E8}\u{1F1F3}", false), // Windows draws country flags as two letters
            ("flag-england", "\u{1F3F4}\u{E0067}\u{E0062}\u{E0065}\u{E006E}\u{E0067}\u{E007F}", true),
            ("heart-bare", "\u{2764}", true),
        ];
        let mut text = String::from("x7");
        let mut ranges = Vec::new();
        for (name, sample, must) in samples {
            text.push(' ');
            ranges.push((name, text.len(), sample.len(), must));
            text.push_str(sample);
        }
        let families = ["Segoe UI Emoji", "SimSun", "Microsoft YaHei", "Segoe UI", SERIF_LATIN];
        let mut known = Vec::new();
        for family in families {
            let id = pts.font_id(&Font { family: family.into(), ..Default::default() });
            known.push(format!("{family}={id:?}"));
        }
        let stacks: [(&str, &[&str]); 5] = [
            ("Segoe UI", &[]),
            ("Segoe UI", &["SimSun"]),
            ("Segoe UI", &["Microsoft YaHei"]),
            (SERIF_LATIN, &[SERIF_CJK]),
            (SERIF_LATIN, &["SimSun", SERIF_CJK]),
        ];
        let mut table = Vec::new();
        let mut bad = Vec::new();
        for (primary, fallbacks) in stacks {
            for weight in [FontWeight(400.0), FontWeight(700.0)] {
                let font = Font {
                    family: primary.into(),
                    weight,
                    fallbacks: (!fallbacks.is_empty())
                        .then(|| FontFallbacks::from_fonts(fallbacks.iter().map(|f| f.to_string()).collect())),
                    ..Default::default()
                };
                let shaped = wts.shape_line(
                    text.clone().into(),
                    px(16.0),
                    &[TextRun { len: text.len(), font, ..Default::default() }],
                    None,
                );
                let stack = format!("{primary} + {fallbacks:?} @{}", weight.0);
                let glyphs_in = |start: usize, len: usize| -> Vec<(FontId, &ShapedGlyph)> {
                    shaped
                        .runs
                        .iter()
                        .flat_map(|run| run.glyphs.iter().map(move |g| (run.font_id, g)))
                        .filter(|(_, g)| (start..start + len).contains(&g.index))
                        .collect()
                };
                if glyphs_in(0, 2).iter().any(|(_, g)| g.is_emoji) {
                    bad.push(format!("{stack} plain x7 is emoji"));
                }
                let mut parts = Vec::new();
                for &(name, start, len, must) in &ranges {
                    let glyphs = glyphs_in(start, len);
                    let ok = !glyphs.is_empty()
                        && glyphs.iter().all(|(_, g)| g.is_emoji)
                        && (glyphs.len() == 1 || !name.starts_with("keycap"));
                    if must && !ok {
                        bad.push(format!("{stack} {name}"));
                    }
                    let list: Vec<_> = glyphs
                        .iter()
                        .map(|(font, g)| format!("{}:{}@{}{}", font.0, g.id.0, g.index - start, if g.is_emoji { "e" } else { "-" }))
                        .collect();
                    parts.push(format!("{name}{}={}", if ok { "" } else { "!" }, list.join(",")));
                }
                table.push(format!("ERROR emoji {stack}: {}", parts.join(" ")));
            }
        }
        if !bad.is_empty() {
            println!("ERROR emoji fonts: {}", known.join(", "));
            for line in &table {
                println!("{line}");
            }
        }
        assert!(bad.is_empty(), "not colour glyphs: {bad:?}");
    }

    #[test]
    #[cfg_attr(target_os = "macos", ignore = "gpui's macOS platform must be created on the main thread; a test runs on a worker")]
    fn latin_serif_weights_resolve_at_all_steps_and_italic() {
        let (pts, wts) = test_text_systems();
        let text = "Hello world";

        let mut light_auto = Settings::default();
        light_auto.typeface = Typeface::Serif;
        assert_eq!(light_auto.body_font_weight_px(1.0), FontWeight(400.0));
        assert_eq!(light_auto.emphasis_font_weight(1.0), FontWeight(750.0));
        assert_eq!(light_auto.heading_font_weight(1.0), FontWeight(725.0));

        light_auto.theme = Theme::Dark;
        assert_eq!(light_auto.body_font_weight_px(1.0), FontWeight(350.0));

        let body_weights = [300u16, 350, 400, 450, 500, 550];
        let mut latin_ids = Vec::with_capacity(body_weights.len());
        for &w in &body_weights {
            let font = serif_font(w, FontStyle::Normal);
            let expected_latin = pts.font_id(&font).expect("resolve serif Latin font");
            let shaped = wts.shape_line(
                text.into(),
                px(16.0),
                &[TextRun { len: text.len(), font, ..Default::default() }],
                None,
            );
            assert_eq!(run_font_for_char(&shaped, text, 'H'), expected_latin);
            latin_ids.push(expected_latin);
        }

        let italic_font = serif_font(400, FontStyle::Italic);
        let italic_shaped = wts.shape_line(
            text.into(),
            px(16.0),
            &[TextRun { len: text.len(), font: italic_font, ..Default::default() }],
            None,
        );
        assert_ne!(run_font_for_char(&italic_shaped, text, 'H'), latin_ids[2]);

        if cfg!(target_os = "windows") {
            let unique: std::collections::HashSet<_> = latin_ids.iter().copied().collect();
            assert_eq!(unique.len(), body_weights.len());
        }
    }

    #[test]
    fn apply_serif_cjk_weights_splits_cjk_runs_at_unshifted_weights() {
        let text = "Hello 世界!";
        let light_body = TextRun {
            len: text.len(),
            font: serif_font(400, FontStyle::Normal),
            ..Default::default()
        };
        assert!(apply_serif_cjk_weights(text, &[light_body.clone()], None).is_none());
        let split_body = apply_serif_cjk_weights(text, &[light_body], Some(SERIF_AUTO_LIGHT)).unwrap();
        assert_eq!(split_body.len(), 3);
        assert_eq!(split_body[1].font.family.as_ref(), SERIF_CJK);
        assert_eq!(split_body[1].font.weight, FontWeight(500.0));

        let dark_body = TextRun {
            len: text.len(),
            font: serif_font(350, FontStyle::Normal),
            ..Default::default()
        };
        let split_dark = apply_serif_cjk_weights(text, &[dark_body], Some(SERIF_AUTO_DARK)).unwrap();
        assert_eq!(split_dark[1].font.weight, FontWeight(450.0));

        let heading_run = TextRun {
            len: text.len(),
            font: serif_font(725, FontStyle::Normal),
            ..Default::default()
        };
        let split_head = apply_serif_cjk_weights(text, &[heading_run], Some(SERIF_AUTO_LIGHT)).unwrap();
        assert_eq!(split_head[1].font.weight, FontWeight(875.0));

        let strong_run = TextRun {
            len: text.len(),
            font: serif_font(750, FontStyle::Normal),
            ..Default::default()
        };
        let split_strong = apply_serif_cjk_weights(text, &[strong_run], Some(SERIF_AUTO_LIGHT)).unwrap();
        assert_eq!(split_strong[1].font.weight, FontWeight(900.0));

        let step_head = TextRun {
            len: text.len(),
            font: serif_font(525, FontStyle::Normal),
            ..Default::default()
        };
        let step = serif_weights_for(TextWeight::Step(400), Theme::Light);
        let split_step = apply_serif_cjk_weights(text, &[step_head], Some(step)).unwrap();
        assert_eq!(split_step[1].font.weight, FontWeight(700.0));

        // Without SERIF_CJK in fallbacks, no split occurs.
        let system_fallback = TextRun {
            len: text.len(),
            font: Font {
                family: SERIF_LATIN.into(),
                weight: FontWeight(400.0),
                fallbacks: Some(FontFallbacks::from_fonts(vec!["SimSun".to_string()])),
                ..Default::default()
            },
            ..Default::default()
        };
        assert!(apply_serif_cjk_weights(text, &[system_fallback], Some(SERIF_AUTO_LIGHT)).is_none());
    }
}
