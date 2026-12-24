//! The gate prototype window (see ARCHITECTURE.md). Opens the note given as the
//! first argument (dropping a file on the exe does that), or a sample note
//! next to the exe, and edits it: typing and input methods in the caret's
//! block, Enter, Backspace, Tab and Shift+Tab, arrows, Ctrl+S to save.
#![cfg_attr(windows, windows_subsystem = "windows")]

#[cfg(feature = "fast")]
extern crate gpui_fast as gpui;
#[cfg(feature = "fast")]
extern crate gpui_fast_platform as gpui_platform;
#[cfg(all(feature = "pre", not(feature = "fast")))]
extern crate gpui_pre as gpui;
#[cfg(all(feature = "pre", not(feature = "fast")))]
extern crate gpui_pre_platform as gpui_platform;

mod ai_runs;
#[allow(unsafe_code)]
mod ai_settings;
mod aimarks;
#[cfg(test)]
mod appicon_tests;
mod appshell;
mod backlinks;
mod bubble;
mod breadcrumb;
mod chromefont;
mod codeedit;
mod colorpicker;
mod ctxmenu;
mod ctxprops;
// Disk-write channel named in ARCHITECTURE.md ("Side effects").
#[allow(clippy::disallowed_methods)]
#[cfg_attr(windows, allow(unsafe_code))]
mod desktop;
mod diagram;
mod diagram_view;
mod diffview;
mod detailsedit;
mod dialog;
mod editor;
mod editsplit;
mod export;
mod export_ui;
mod extsync;
mod find;
mod find_replace;
mod floating;
mod fonts;
mod formula;
mod highlight;
mod history;
#[cfg_attr(windows, allow(unsafe_code))]
mod htmlclip;
mod htmlstyle;
mod icons;
mod images;
#[cfg_attr(windows, allow(unsafe_code))]
mod imgdecode;
mod imgedit;
mod imginsert;
mod indexrow;
mod indexview;
mod inlinelabel;
mod keys;
mod linkbox;
mod linkpicker;
mod linkpreview;
mod libsearch;
#[cfg_attr(windows, allow(unsafe_code))]
mod links;
mod mathedit;
mod mathpop;
#[cfg_attr(feature = "shot", allow(unsafe_code))]
mod memprof;
mod menu_bar;
mod modes;
mod outline;
#[cfg(unix)]
#[allow(unsafe_code)]
mod pdf_print_unix;
#[cfg(windows)]
#[allow(unsafe_code)]
mod pdf_print_windows;
#[cfg_attr(windows, allow(unsafe_code))]
mod pdf_save_dialog;
mod pickers;
mod propcard;
mod quoteedit;
mod rawdraw;
#[cfg(windows)]
#[cfg_attr(feature = "fast", allow(dead_code))]
#[allow(unsafe_code)]
mod save_dialog_pre;
mod scroll_prefetch;
mod scroll_trace;
mod scrollbar;
mod sectionfold;
mod sections;
// Disk-write channel named in ARCHITECTURE.md ("Side effects").
#[allow(clippy::disallowed_methods)]
mod session;
// Disk-write channel named in ARCHITECTURE.md ("Side effects").
#[allow(clippy::disallowed_methods)]
mod settings;
mod settings_ui;
mod shell;
mod shell_style;
mod showcase;
mod tablecell;
mod tablesort;
mod tablewidths;
mod tablemenu;
mod tablepicker;
mod tabbar_ext;
mod tabgroups;
mod tabs;
mod theme;
mod tooltip;
mod tree;
mod undo;
mod treedialogs;
// Disk-write channel named in ARCHITECTURE.md ("Side effects").
#[allow(clippy::disallowed_methods)]
#[cfg(feature = "shot")]
#[cfg_attr(windows, allow(unsafe_code))]
mod script;
mod smooth_scroll;
mod startup_tabs;
mod motion;
mod source;
mod sourcebuf;
mod sourceedit;
mod startcontents;
mod textblock;
#[cfg_attr(windows, allow(unsafe_code))]
mod watch;
mod winchrome;
#[cfg(windows)]
#[allow(unsafe_code)]
mod win_ime;
mod winresize;
mod words;

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use gpui::prelude::*;
use gpui::{App, Bounds, FontStyle, FontWeight, TitlebarOptions, WindowBounds, WindowOptions, px, size};

use crate::shell::Shell;
use crate::textblock::TextStyle;

pub(crate) const ZOOM_MIN: u16 = 50;
pub(crate) const ZOOM_MAX: u16 = 200;

fn log_path() -> PathBuf {
    desktop::data_path("marklore-gate.log")
}

fn prev_log_path() -> PathBuf {
    desktop::data_path("marklore-gate.prev.log")
}

// Disk-write channel named in ARCHITECTURE.md ("Side effects": log writer).
#[allow(clippy::disallowed_methods)]
fn open_log_file(path: &Path, truncate: bool) -> std::io::Result<std::fs::File> {
    let mut opts = std::fs::OpenOptions::new();
    opts.create(true);
    if truncate {
        opts.write(true).truncate(true);
    } else {
        opts.append(true);
    }
    opts.open(path)
}

/// `marklore-gate.log` in the active data folder: what happened at start, and
/// any panic (the window build has no console, so errors would vanish).
fn write_log_to(path: &Path, line: &str, sync: bool) {
    use std::io::Write;
    if let Ok(mut f) = open_log_file(path, false) {
        let _ = writeln!(f, "{line}");
        let _ = f.flush();
        if sync {
            let _ = f.sync_all();
        }
    }
}

pub(crate) fn log(line: &str) {
    write_log_to(&log_path(), line, false);
}

fn log_panic(line: &str) {
    write_log_to(&log_path(), line, true);
}

// Disk-write channel named in ARCHITECTURE.md ("Side effects": log writer).
#[allow(clippy::disallowed_methods)]
fn rotate_log(current: &Path, previous: &Path) {
    if std::fs::symlink_metadata(current).is_ok() && std::fs::rename(current, previous).is_err() {
        let _ = open_log_file(current, true);
    }
}

fn reset_log() {
    rotate_log(&log_path(), &prev_log_path());
}

pub(crate) mod trace {
    use std::cell::RefCell;
    use std::sync::OnceLock;
    use std::time::Instant;

    #[inline]
    pub fn enabled() -> bool {
        static ON: OnceLock<bool> = OnceLock::new();
        *ON.get_or_init(|| std::env::var_os("MARKLORE_TRACE").is_some_and(|v| v == "1"))
    }

    #[derive(Default)]
    struct Stat {
        count: u64,
        total_ns: u128,
        max_ns: u128,
        samples_us: Vec<u64>,
    }

    impl Stat {
        fn record(&mut self, ns: u128) {
            self.count += 1;
            self.total_ns += ns;
            if ns > self.max_ns {
                self.max_ns = ns;
            }
            if self.samples_us.len() < 20_000 {
                self.samples_us.push((ns / 1_000) as u64);
            }
        }

        #[cfg_attr(not(feature = "shot"), allow(dead_code))]
        fn summary(&mut self, name: &str) -> String {
            if self.count == 0 {
                return format!("{name}: n=0");
            }
            self.samples_us.sort_unstable();
            let avg_us = (self.total_ns / self.count as u128) as f64 / 1000.0;
            let p50 = self.samples_us[(self.samples_us.len() * 50 / 100).min(self.samples_us.len() - 1)];
            let p95 = self.samples_us[(self.samples_us.len() * 95 / 100).min(self.samples_us.len() - 1)];
            let max_us = self.max_ns as f64 / 1000.0;
            let tot_ms = self.total_ns as f64 / 1_000_000.0;
            format!("{name}: n={} total={tot_ms:.2}ms avg={avg_us:.1}us p50={p50}us p95={p95}us max={max_us:.1}us", self.count)
        }
    }

    #[derive(Default)]
    struct TraceState {
        render: Stat,
        places: Stat,
        render_blocks: Stat,
        text_build: Stat,
        text_layout: Stat,
        raw_render: Stat,
        table_measure: Stat,
        key_action: Stat,
        settle: Stat,
        neighbour: Stat,
        frame: Stat,
        input_to_frame: Stat,
        type_action: Stat,
        formula_paint: Stat,
        reveal_anim: u64,
        scroll_adjust: u64,
        table_miss: u64,
        raw_miss: u64,
        text_miss: u64,
        hl_miss: u64,
        formula_miss: u64,
        lines: Vec<String>,
    }

    thread_local! {
        static TRACE: RefCell<TraceState> = RefCell::new(TraceState::default());
    }

    pub fn begin() -> Option<Instant> {
        enabled().then(Instant::now)
    }

    pub fn end(start: Option<Instant>, kind: &str, detail: &str) {
        let Some(t0) = start else { return };
        let ns = t0.elapsed().as_nanos();
        TRACE.with(|cell| {
            let mut s = cell.borrow_mut();
            match kind {
                "render" => s.render.record(ns),
                "places" => s.places.record(ns),
                "render_blocks" => s.render_blocks.record(ns),
                "text_build" => s.text_build.record(ns),
                "text_layout" => s.text_layout.record(ns),
                "raw_render" => s.raw_render.record(ns),
                "table_measure" => s.table_measure.record(ns),
                "key_action" => s.key_action.record(ns),
                "settle" => s.settle.record(ns),
                "neighbour" => s.neighbour.record(ns),
                "frame" => s.frame.record(ns),
                "input_to_frame" => s.input_to_frame.record(ns),
                "type_action" => s.type_action.record(ns),
                "formula_paint" => s.formula_paint.record(ns),
                _ => {}
            }
            if !detail.is_empty() && s.lines.len() < 4000 {
                s.lines.push(format!("TRACE {kind} {:.1}us {detail}", ns as f64 / 1000.0));
            }
        });
    }

    #[cfg_attr(not(feature = "shot"), allow(dead_code))]
    pub fn reset() {
        TRACE.with(|c| *c.borrow_mut() = TraceState::default());
    }

    #[cfg_attr(not(feature = "shot"), allow(dead_code))]
    pub fn counts() -> [u64; 5] {
        TRACE.with(|c| {
            let s = c.borrow();
            [s.text_layout.count, s.text_build.count, s.places.count, s.raw_render.count, s.formula_paint.count]
        })
    }

    pub fn count_miss(kind: &str) {
        if !enabled() {
            return;
        }
        TRACE.with(|c| {
            let mut s = c.borrow_mut();
            match kind {
                "table" => s.table_miss += 1,
                "raw" => s.raw_miss += 1,
                "text" => s.text_miss += 1,
                "hl" => s.hl_miss += 1,
                "formula" => s.formula_miss += 1,
                _ => {}
            }
        });
    }

    #[cfg_attr(not(feature = "shot"), allow(dead_code))]
    pub fn span_totals_us() -> [u64; 7] {
        TRACE.with(|c| {
            let s = c.borrow();
            [
                (s.render.total_ns / 1_000) as u64,
                (s.render_blocks.total_ns / 1_000) as u64,
                (s.text_layout.total_ns / 1_000) as u64,
                (s.raw_render.total_ns / 1_000) as u64,
                (s.table_measure.total_ns / 1_000) as u64,
                (s.formula_paint.total_ns / 1_000) as u64,
                (s.text_build.total_ns / 1_000) as u64,
            ]
        })
    }

    #[cfg_attr(not(feature = "shot"), allow(dead_code))]
    pub fn miss_counts() -> [u64; 5] {
        TRACE.with(|c| {
            let s = c.borrow();
            [s.table_miss, s.raw_miss, s.text_miss, s.hl_miss, s.formula_miss]
        })
    }

    #[cfg_attr(not(feature = "shot"), allow(dead_code))]
    pub fn log_line(line: String) {
        if !enabled() {
            return;
        }
        TRACE.with(|c| {
            let mut s = c.borrow_mut();
            if s.lines.len() < 4000 {
                s.lines.push(line);
            }
        });
    }

    pub fn count_reveal_anim() {
        if !enabled() {
            return;
        }
        TRACE.with(|c| c.borrow_mut().reveal_anim += 1);
    }

    pub fn count_scroll_adjust() {
        if !enabled() {
            return;
        }
        TRACE.with(|c| c.borrow_mut().scroll_adjust += 1);
    }

    #[cfg_attr(not(feature = "shot"), allow(dead_code))]
    pub fn flush() {
        if !enabled() {
            return;
        }
        use std::io::Write;
        let Ok(mut f) = crate::open_log_file(&crate::log_path(), false) else { return };
        TRACE.with(|cell| {
            let mut s = cell.borrow_mut();
            for line in s.lines.drain(..) {
                let _ = writeln!(f, "{line}");
            }
            let summary = [
                s.render.summary("Editor::render"),
                s.places.summary("sections::places"),
                s.render_blocks.summary("list_render_blocks"),
                s.text_build.summary("textblock::build"),
                s.text_layout.summary("textblock::layout"),
                s.raw_render.summary("rawdraw::render"),
                s.table_measure.summary("TableElement::measure"),
                s.key_action.summary("key_action"),
                s.settle.summary("Editor::settle"),
                s.neighbour.summary("Editor::neighbour"),
                s.frame.summary("frame(window.draw)"),
                s.input_to_frame.summary("input_to_frame"),
                s.type_action.summary("type_action"),
                s.formula_paint.summary("formula::paint"),
            ];
            let _ = writeln!(f, "TRACE_SUMMARY reveal_anim={} scroll_adjust={}", s.reveal_anim, s.scroll_adjust);
            let [bypass, repaint, composite] = gpui::scroll_layer_decisions();
            let _ = writeln!(f, "TRACE_SUMMARY scroll_layer bypass={bypass} repaint={repaint} composite={composite}");
            let _ = writeln!(f, "TRACE_SUMMARY scroll_layer bypass_reasons={:?}", gpui::scroll_layer_bypass_reasons());
            for line in summary {
                let _ = writeln!(f, "TRACE_SUMMARY {line}");
            }
        });
    }
}

/// Startup milestones in the log (`startup <what>: <ms>`), counted from the
/// start of `main`; each is written once.
pub(crate) mod startup {
    use std::sync::OnceLock;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::Instant;

    static START: OnceLock<Instant> = OnceLock::new();
    static NOTE_PAINTED: AtomicBool = AtomicBool::new(false);

    pub fn begin() {
        START.get_or_init(Instant::now);
    }

    pub fn mark(what: &str) {
        if let Some(t0) = START.get() {
            crate::log(&format!("startup {what}: {:.1} ms", t0.elapsed().as_secs_f64() * 1000.0));
        }
    }

    #[cfg(feature = "shot")]
    pub fn elapsed_ms() -> f64 {
        START.get().map_or(0.0, |t0| t0.elapsed().as_secs_f64() * 1000.0)
    }

    /// The first paint of a note's text block.
    pub fn note_painted() {
        if !NOTE_PAINTED.swap(true, Ordering::Relaxed) {
            mark("note text painted");
        }
    }

    /// Next-frame callbacks run as a frame begins: the second one runs once
    /// the first frame has been drawn and presented.
    pub fn watch_first_frame(window: &gpui::Window) {
        window.on_next_frame(|window, _| window.on_next_frame(|_, _| mark("first frame presented")));
    }
}

pub(crate) fn settings_path() -> PathBuf {
    desktop::data_path("marklore-gate.settings")
}

/// Copies of notes taken before a save, a rename or move, a link repair or
/// an undo writes over them (Electron's `backups` folder in its data folder).
pub(crate) fn backups_dir() -> PathBuf {
    desktop::data_path("marklore-gate-backups")
}

/// The last rename or move, for its undo after a restart (Electron's
/// `last-move.json`).
#[cfg(not(test))]
pub(crate) fn last_move_path() -> PathBuf {
    desktop::data_path("marklore-gate.last-move")
}
#[cfg(test)]
pub(crate) use tests::last_move_path;

#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn parse_zoom_setting(contents: &str) -> u16 {
    for line in contents.lines() {
        let trimmed = line.trim();
        if let Some(val) = trimmed.strip_prefix("zoom=") {
            if let Ok(pct) = val.trim().parse::<u16>() {
                if (ZOOM_MIN..=ZOOM_MAX).contains(&pct) {
                    return pct;
                }
            }
            return 100;
        }
    }
    100
}

pub(crate) fn load_settings(path: &Path) -> (u16, theme::Theme) {
    let s = settings::Settings::load(path);
    (s.zoom, s.theme)
}

pub(crate) fn save_settings(path: &Path, zoom_pct: u16, theme: theme::Theme) -> std::io::Result<()> {
    let mut s = settings::current();
    s.zoom = zoom_pct.clamp(ZOOM_MIN, ZOOM_MAX);
    s.theme = theme;
    settings::set(s.clone());
    s.save(path).inspect_err(|e| log(&format!("save settings failed: {e}")))
}

#[allow(dead_code)]
pub(crate) fn load_zoom(path: &Path) -> u16 {
    load_settings(path).0
}

pub(crate) fn save_zoom(path: &Path, zoom_pct: u16) -> std::io::Result<()> {
    save_settings(path, zoom_pct, theme::current())
}

/// GPUI reports renderer and platform errors through `log`: into the file too.
struct FileLog;
impl ::log::Log for FileLog {
    fn enabled(&self, m: &::log::Metadata) -> bool {
        m.level() <= ::log::Level::Warn
    }
    fn log(&self, r: &::log::Record) {
        if self.enabled(r.metadata()) {
            log(&format!("{} {}: {}", r.level(), r.target(), r.args()));
        }
    }
    fn flush(&self) {}
}

/// Command line: `[--background] [--script steps.txt] [--size 1000x780] [note.md ...]`.
#[derive(Debug, PartialEq)]
struct Args {
    paths: Vec<PathBuf>,
    script: Option<PathBuf>,
    size: Option<(f32, f32)>,
    background: bool,
    /// An in-app restart: bring every saved tab back (`startup_tabs.rs`).
    restarted: bool,
}

fn parse_args<I>(iter: I) -> Result<Args, String>
where
    I: IntoIterator<Item = std::ffi::OsString>,
{
    let mut a = Args { paths: Vec::new(), script: None, size: None, background: false, restarted: false };
    let mut it = iter.into_iter();
    while let Some(x) = it.next() {
        match x.to_str() {
            Some(desktop::BACKGROUND_ARG) => a.background = true,
            Some(startup_tabs::RESTORE_SESSION_ARG) => a.restarted = true,
            Some("--script") => a.script = it.next().map(PathBuf::from),
            Some("--size") => {
                if let Some((w, h)) = it.next().and_then(|s| s.to_str().and_then(|s| s.split_once('x')).and_then(|(w, h)| Some((w.parse().ok()?, h.parse().ok()?)))) {
                    a.size = Some((w, h));
                }
            }
            // An unknown switch is a mistake, not a note to open in a window.
            Some(s) if s.starts_with("--") => {
                return Err(format!("unknown option {s}; usage: [--background] [--script steps.txt] [--size 1000x780] [note.md ...]"));
            }
            // macOS LaunchServices passes flags such as `-psn_0_12345`; ignore single-dash flags.
            Some(s) if s.starts_with('-') => {
                eprintln!("ignoring unrecognized argument {s}");
            }
            _ => a.paths.push(PathBuf::from(x)),
        }
    }
    Ok(a)
}

fn args() -> Args {
    match parse_args(std::env::args_os().skip(1)) {
        Ok(a) => a,
        Err(msg) => {
            eprintln!("{msg}");
            std::process::exit(2);
        }
    }
}

fn split_startup_paths(paths: &[PathBuf], scripted: bool) -> (Option<PathBuf>, Vec<PathBuf>) {
    if scripted {
        let first = paths.first().cloned();
        let rest = if paths.len() > 1 { paths[1..].to_vec() } else { Vec::new() };
        return (first, rest);
    }
    let dir_ix = paths.iter().position(|p| p.is_dir());
    let initial = dir_ix.map(|i| paths[i].clone());
    let incoming = paths
        .iter()
        .enumerate()
        .filter(|&(i, _)| Some(i) != dir_ix)
        .map(|(_, p)| p.clone())
        .collect();
    (initial, incoming)
}

const DEFAULT_WINDOW_SIZE: (f32, f32) = (1360.0, 920.0);
const SCRIPT_DEFAULT_WINDOW_SIZE: (f32, f32) = (1000.0, 780.0);
const MIN_WINDOW_SIZE: (f32, f32) = (480.0, 360.0);

fn resolve_window_size(explicit: Option<(f32, f32)>, scripted: bool) -> (f32, f32) {
    explicit.unwrap_or(if scripted {
        SCRIPT_DEFAULT_WINDOW_SIZE
    } else {
        DEFAULT_WINDOW_SIZE
    })
}

fn window_min_size() -> Option<gpui::Size<gpui::Pixels>> {
    Some(size(px(MIN_WINDOW_SIZE.0), px(MIN_WINDOW_SIZE.1)))
}

fn initial_window_bounds(
    requested: (f32, f32),
    work_area: Option<Bounds<gpui::Pixels>>,
) -> Bounds<gpui::Pixels> {
    let mut w = requested.0.max(MIN_WINDOW_SIZE.0);
    let mut h = requested.1.max(MIN_WINDOW_SIZE.1);
    match work_area {
        Some(area) => {
            w = w.min(f32::from(area.size.width));
            h = h.min(f32::from(area.size.height));
            Bounds::centered_at(area.center(), size(px(w), px(h)))
        }
        None => Bounds::new(gpui::point(px(0.0), px(0.0)), size(px(w), px(h))),
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct RestoredPlacement {
    bounds: WindowBounds,
    display_ix: Option<usize>,
    layout_width: f32,
}

fn overlap_area(a: Bounds<gpui::Pixels>, b: Bounds<gpui::Pixels>) -> f32 {
    let ax0 = f32::from(a.origin.x);
    let ay0 = f32::from(a.origin.y);
    let ax1 = ax0 + f32::from(a.size.width);
    let ay1 = ay0 + f32::from(a.size.height);
    let bx0 = f32::from(b.origin.x);
    let by0 = f32::from(b.origin.y);
    let bx1 = bx0 + f32::from(b.size.width);
    let by1 = by0 + f32::from(b.size.height);
    let ow = (ax1.min(bx1) - ax0.max(bx0)).max(0.0);
    let oh = (ay1.min(by1) - ay0.max(by0)).max(0.0);
    ow * oh
}

fn restore_window_bounds(
    saved: settings::SavedWindowBounds,
    work_areas: &[Bounds<gpui::Pixels>],
    primary_ix: Option<usize>,
) -> RestoredPlacement {
    let raw_w = (saved.width as f32).max(MIN_WINDOW_SIZE.0);
    let raw_h = (saved.height as f32).max(MIN_WINDOW_SIZE.1);
    let raw_rect = Bounds::new(
        gpui::point(px(saved.x as f32), px(saved.y as f32)),
        size(px(raw_w), px(raw_h)),
    );
    let wrap = |rect: Bounds<gpui::Pixels>| {
        if saved.maximized {
            WindowBounds::Maximized(rect)
        } else {
            WindowBounds::Windowed(rect)
        }
    };
    if work_areas.is_empty() {
        return RestoredPlacement {
            bounds: wrap(raw_rect),
            display_ix: None,
            layout_width: raw_w,
        };
    }

    let center = raw_rect.center();
    let best_ix = work_areas
        .iter()
        .enumerate()
        .filter_map(|(ix, &area)| {
            let overlap = overlap_area(raw_rect, area);
            (overlap > 0.0).then_some((ix, area.contains(&center), overlap))
        })
        .max_by(|a, b| {
            a.2.total_cmp(&b.2)
                .then_with(|| a.1.cmp(&b.1))
                .then_with(|| b.0.cmp(&a.0))
        })
        .map(|(ix, _, _)| ix);

    if let Some(ix) = best_ix {
        let area = work_areas[ix];
        let area_w = f32::from(area.size.width).max(1.0);
        let area_h = f32::from(area.size.height).max(1.0);
        let w = raw_w.min(area_w);
        let h = raw_h.min(area_h);
        let min_x = f32::from(area.origin.x);
        let min_y = f32::from(area.origin.y);
        let max_x = (min_x + area_w - w).max(min_x);
        let max_y = (min_y + area_h - h).max(min_y);
        let x = (saved.x as f32).clamp(min_x, max_x);
        let y = (saved.y as f32).clamp(min_y, max_y);
        let rect = Bounds::new(gpui::point(px(x), px(y)), size(px(w), px(h)));
        return RestoredPlacement {
            bounds: wrap(rect),
            display_ix: Some(ix),
            layout_width: if saved.maximized { area_w } else { w },
        };
    }

    let fallback_ix = primary_ix.filter(|&i| i < work_areas.len()).unwrap_or(0);
    let area = work_areas[fallback_ix];
    let rect = initial_window_bounds((saved.width as f32, saved.height as f32), Some(area));
    let area_w = f32::from(area.size.width).max(1.0);
    RestoredPlacement {
        bounds: wrap(rect),
        display_ix: Some(fallback_ix),
        layout_width: if saved.maximized {
            area_w
        } else {
            f32::from(rect.size.width)
        },
    }
}

/// Monitors with different scales can share logical coordinates, so the monitor the window was
/// closed on is taken by its id; the bounds choose only when that monitor is not connected.
fn restore_window_on_display(
    saved: settings::SavedWindowBounds,
    saved_display: Option<&str>,
    display_ids: &[Option<String>],
    work_areas: &[Bounds<gpui::Pixels>],
    primary_ix: Option<usize>,
) -> RestoredPlacement {
    let same = saved_display
        .and_then(|id| display_ids.iter().position(|d| d.as_deref() == Some(id)))
        .filter(|&ix| ix < work_areas.len());
    match same {
        Some(ix) => RestoredPlacement {
            display_ix: Some(ix),
            ..restore_window_bounds(saved, &work_areas[ix..=ix], Some(0))
        },
        None => restore_window_bounds(saved, work_areas, primary_ix),
    }
}

fn resolve_startup_style_width(viewport_w: f32, fallback_w: f32) -> f32 {
    if viewport_w > 1.0 { viewport_w } else { fallback_w }
}

const STARTUP_SETTLE_BUDGET_MS: u64 = 300;
const STARTUP_SETTLE_MAX_PASSES: usize = 64;
const STARTUP_SETTLE_POLL_MS: u64 = 4;

fn has_startup_note(
    file: Option<&Path>,
    restore_at_start: bool,
    session: Option<&session::Session>,
    start_incoming: &[PathBuf],
) -> bool {
    file.is_some_and(Path::is_file)
        || (restore_at_start
            && (session.is_some_and(|s| !s.tabs.is_empty())
                || start_incoming.iter().any(|p| p.is_file())))
}

fn should_defer_startup_show(hidden: bool, visible_noactivate: bool, has_note: bool) -> bool {
    !hidden && !visible_noactivate && has_note
}

/// Yields once to the GPUI foreground executor so completed background tasks
/// (breadcrumb, local images, Mermaid compiles) can apply their updates before
/// we sleep on a timer.
async fn yield_foreground_once() {
    struct YieldOnce(bool);
    impl std::future::Future for YieldOnce {
        type Output = ();
        fn poll(mut self: std::pin::Pin<&mut Self>, cx: &mut std::task::Context<'_>) -> std::task::Poll<()> {
            if self.0 {
                std::task::Poll::Ready(())
            } else {
                self.0 = true;
                cx.waker().wake_by_ref();
                std::task::Poll::Pending
            }
        }
    }
    YieldOnce(false).await;
}

/// Finishes idle block measurements, outline-spy sync, and in-flight visible
/// media/diagram/breadcrumb tasks for a restored startup note before showing
/// the window or presenting Frame 0, bounded by `STARTUP_SETTLE_BUDGET_MS`
/// (300 ms). Large notes (`> 256` blocks, `idle_unmeasured() == 0`) and notes
/// with no visible async work exit immediately.
async fn settle_startup_note(handle: gpui::WindowHandle<Shell>, cx: &mut gpui::AsyncApp) {
    let any: gpui::AnyWindowHandle = handle.into();
    let budget = std::time::Duration::from_millis(STARTUP_SETTLE_BUDGET_MS);
    let poll_tick = std::time::Duration::from_millis(STARTUP_SETTLE_POLL_MS);
    let started = std::time::Instant::now();
    let mut passes = 0usize;
    let mut draws = 0usize;
    let mut last_rem = (0usize, false, 0usize, false);
    let mut prev_async: Option<(bool, usize, bool)> = None;
    let mut yielded = false;

    while started.elapsed() < budget {
        let step = cx.update(|cx| {
            let Some(ed) = handle.read(cx).ok().and_then(|s| s.editor().cloned()) else {
                return None;
            };
            let _ = cx.update_window(any, |_, window, cx| {
                // Redraw once whenever previously in-flight async work completed
                // (e.g. breadcrumb, SVG decode, or Mermaid compile/raster) so the
                // scene reflects it and any follow-up raster is queued now.
                let cur_async = {
                    let e = ed.read(cx);
                    (
                        e.images.read(cx).has_pending_loads(),
                        crate::diagram_view::pending_count(),
                        e.breadcrumb.resolving,
                    )
                };
                let mut need_async_draw = prev_async.is_some_and(|p| p != cur_async);
                loop {
                    let idle_before = ed.read(cx).list.idle_unmeasured();
                    let run_idle = idle_before > 0 && passes < STARTUP_SETTLE_MAX_PASSES;
                    if (!run_idle && !need_async_draw) || started.elapsed() >= budget {
                        break;
                    }
                    crate::diagram_view::clear_active_fades();
                    ed.update(cx, |_, cx| cx.notify());
                    let clear = window.draw(cx);
                    clear.clear(cx);
                    draws += 1;
                    need_async_draw = false;
                    if run_idle {
                        passes += 1;
                        if ed.read(cx).list.idle_unmeasured() >= idle_before {
                            break;
                        }
                    }
                }
            });
            let e = ed.read(cx);
            let idle_after = e.list.idle_unmeasured();
            let img_pending = e.images.read(cx).has_pending_loads();
            let diag_pending = crate::diagram_view::pending_count();
            let bc_pending = e.breadcrumb.resolving;
            let async_state = (img_pending, diag_pending, bc_pending);
            let async_pending = img_pending || diag_pending > 0 || bc_pending;
            Some((async_pending, async_state, (idle_after, img_pending, diag_pending, bc_pending)))
        });
        let Some((async_pending, async_state, rem)) = step else {
            break;
        };
        prev_async = Some(async_state);
        last_rem = rem;
        if !async_pending {
            break;
        }
        if !yielded {
            yielded = true;
            yield_foreground_once().await;
        } else {
            cx.background_executor().timer(poll_tick).await;
        }
    }

    cx.update(|cx| {
        crate::diagram_view::clear_active_fades();
        let ed = handle.read(cx).ok().and_then(|s| s.editor().cloned());
        let _ = cx.update_window(any, |_, window, cx| {
            if let Some(ed) = ed {
                let spy_changed = ed.update(cx, |e, cx| {
                    if e.spy_needs_update() {
                        e.step_outline_spy(cx);
                        true
                    } else {
                        false
                    }
                });
                if spy_changed || draws > 0 {
                    ed.update(cx, |_, cx| cx.notify());
                    let clear = window.draw(cx);
                    clear.clear(cx);
                    draws += 1;
                }
            }
            smooth_scroll::set_startup_settling(false);
            startup::watch_first_frame(window);
        });
    });
    let (idle, img, diag, bc) = last_rem;
    startup::mark(&format!(
        "startup settled (passes={passes} draws={draws} ms={:.1} rem=idle:{idle}/img:{}/diag:{diag}/bc:{})",
        started.elapsed().as_secs_f64() * 1000.0,
        usize::from(img),
        usize::from(bc),
    ));
}

/// Registration order matters: later bindings can override earlier ones (e.g. LinkBox).
fn bind_all(cx: &mut App) {
    crate::editor::bind_keys(cx);
    crate::shell::bind_keys(cx);
    crate::appshell::bind_keys(cx);
    crate::history::bind_keys(cx);
    crate::treedialogs::bind_keys(cx);
    crate::find::bind_keys(cx);
    crate::libsearch::bind_keys(cx);
    crate::ctxmenu::bind_keys(cx);
    crate::tablepicker::bind_keys(cx);
    crate::export_ui::bind_keys(cx);
    crate::diagram_view::bind_keys(cx);
    crate::modes::bind_keys(cx);
    crate::tabbar_ext::bind_keys(cx);
    crate::htmlclip::bind_keys(cx);
    crate::winchrome::bind_keys(cx);
    crate::indexview::bind_keys(cx);
    crate::breadcrumb::bind_keys(cx);
    crate::settings_ui::bind_keys(cx);
    crate::colorpicker::ensure_keys_bound(cx);
    crate::linkbox::ensure_keys_bound(cx);
    crate::editor::toolbar::ensure_form_keys_bound(cx);
    crate::imgedit::ensure_keys_bound(cx);
    crate::outline::bind_keys(cx);
    crate::rawdraw::codetoolbar::ensure_zoom_keys_bound(cx);
    crate::menu_bar::bind_keys(cx);
}

fn main() {
    startup::begin();
    if std::env::args_os().skip(1).any(|arg| arg == "--mcp") {
        marklore_ai::mcp::run_headless(env!("CARGO_PKG_VERSION"));
        return;
    }
    if std::env::args_os().skip(1).any(|arg| arg == desktop::QUIT_ARG) {
        let _ = desktop::request_quit_running();
        return;
    }
    let args = args();
    if args.script.is_some() && !cfg!(feature = "shot") {
        let _ = desktop::init_data(true);
        log("scripted runs require the shot feature");
        return;
    }
    desktop::init_app_user_model_id(args.script.is_some());
    if desktop::init_data(args.script.is_some()).is_err() {
        std::process::exit(1);
    }
    let single_instance = desktop::try_acquire_single_instance(args.script.is_some(), args.background, &args.paths);
    match single_instance {
        desktop::SingleInstance::Forwarded => return,
        desktop::SingleInstance::Contended => {
            desktop::notify_already_running(args.script.is_some());
            std::process::exit(1);
        }
        desktop::SingleInstance::Primary(_, _) | desktop::SingleInstance::Disabled => {}
    }
    reset_log();
    let _ = ::log::set_logger(&FileLog).map(|()| ::log::set_max_level(::log::LevelFilter::Warn));
    std::panic::set_hook(Box::new(|info| {
        let at = info.location().map(|l| format!("{}:{}", l.file(), l.line())).unwrap_or_default();
        let msg = info
            .payload()
            .downcast_ref::<&str>()
            .map(|s| s.to_string())
            .or_else(|| info.payload().downcast_ref::<String>().cloned())
            .unwrap_or_default();
        log_panic(&format!("PANIC at {at}: {msg}"));
        log_panic(&format!("{}", std::backtrace::Backtrace::force_capture()));
    }));
    let settings = settings_path();
    let mut initial_settings = settings::Settings::load(&settings);
    let serif_preload = fonts::start_preload(fonts::fonts_dir(), fonts::needed_font_ids(&initial_settings));
    let legacy_diagram_cache = desktop::data_path(marklore_core::backups::LEGACY_DIAGRAM_CACHE_DIR);
    if legacy_diagram_cache.symlink_metadata().is_ok()
        && let Some(data_dir) = legacy_diagram_cache.parent().map(Path::to_path_buf)
    {
        std::thread::spawn(move || {
            marklore_core::backups::retire_legacy_diagram_cache(&data_dir);
        });
    }
    log(&format!("start {}", env!("CARGO_PKG_VERSION")));
    let data_info = desktop::data_dir_info();
    log(&format!("data_dir: {} ({})", data_info.path, data_info.source.label()));
    if let Some(notice) = data_info.foreign_appdata_notice {
        log(&format!("WARN: {notice}"));
    }
    // MARKLORE_OPEN_READ=1 lets a scripted run open notes in Read, as a user gets them.
    modes::set_scripted(args.script.is_some() && std::env::var_os("MARKLORE_OPEN_READ").is_none());
    appshell::set_scripted(args.script.is_some());
    let script: Option<Vec<String>> = match args.script.as_ref().map(std::fs::read_to_string).transpose() {
        Ok(source) => source.map(|s| s.lines().map(String::from).collect()),
        Err(e) => { log(&format!("cannot read script: {e}")); return; }
    };
    // Scripted runs restore tabs only when asked, but still load their settings.
    let restore_at_start = script.is_none()
        || (cfg!(feature = "shot")
            && std::env::var_os("MARKLORE_STARTUP_SESSION").is_some_and(|v| v == "1"));
    let session = if restore_at_start {
        session::Session::load(&session::session_path())
    } else {
        None
    };
    if let Some(s) = &session {
        diagram_view::seed_known_sizes(&s.diagram_sizes);
    }
    let explicit_size = args.size;
    let background = args.background && args.paths.is_empty() && cfg!(windows);
    if initial_settings.migrate_library(session.as_ref().and_then(|s| s.root.as_deref())) {
        if let Err(e) = initial_settings.save(&settings) {
            log(&format!("save settings failed: {e}"));
        }
    }
    settings::set(initial_settings.clone());
    let zoom_pct = initial_settings.zoom;
    let initial_theme = initial_settings.theme;
    theme::set(initial_theme);
    let initial_lang = initial_settings.language.resolve_startup();
    marklore_core::i18n::set_lang(initial_lang);
    let shown_target = args.paths.first().map(|p| p.display().to_string()).unwrap_or_else(|| "(start page)".into());
    log(&format!("note: {} (zoom={}%, theme={}, lang={}, settings={})", shown_target, zoom_pct, initial_theme.as_str(), initial_lang.as_str(), settings.display()));
    let scripted = script.is_some();
    let app = gpui_platform::application();
    // An in-app restart (update, portable mode) brings every tab back.
    let app = if script.is_none() {
        app.with_restart_arguments(vec![startup_tabs::RESTORE_SESSION_ARG.into()])
    } else {
        app
    };
    // An update restarts a scripted run into the script named here, never
    // into a shown window (desktop_update.rs).
    #[cfg(feature = "shot")]
    let app = match (&script, std::env::var_os(desktop::RESTART_SCRIPT_ENV)) {
        (Some(_), Some(next)) => app.with_restart_arguments(vec!["--script".into(), next]),
        _ => app,
    };
    let startup_urls: Arc<Mutex<Option<Vec<PathBuf>>>> = Arc::new(Mutex::new(Some(Vec::new())));
    let url_inbox = desktop::HandoffInbox::default();
    {
        let startup_urls = Arc::clone(&startup_urls);
        let url_inbox = url_inbox.clone();
        app.on_open_urls(move |urls| {
            let paths = desktop::resolve_open_urls(&urls);
            if paths.is_empty() {
                return;
            }
            log(&format!(
                "open-urls: {} path(s): {}",
                paths.len(),
                paths.iter().map(|p| p.display().to_string()).collect::<Vec<_>>().join(", "),
            ));
            let mut early = startup_urls.lock().unwrap();
            if let Some(pending) = early.as_mut() {
                pending.extend(paths);
            } else {
                url_inbox.push(desktop::Handoff {
                    paths,
                    background: false,
                    quit: false,
                });
            }
        });
    }
    app.on_reopen(move |cx: &mut App| {
        if cx.try_global::<AppHost>().is_some_and(|h| !h.scripted) {
            open_or_activate_shell_window(Vec::new(), None, cx);
        }
    });
    let mut cli_paths = args.paths;
    let restarted = args.restarted;
    let (mut single_guard, single_inbox) = match single_instance {
        desktop::SingleInstance::Primary(guard, inbox) => (Some(guard), Some(inbox)),
        _ => (None, None),
    };
    let initial_session = session;
    let mut initial_recent = if !scripted {
        Some(appshell::Recent::load(&appshell::recent_path()))
    } else {
        Some(appshell::Recent::default())
    };
    app.run(move |cx: &mut App| {
        startup::mark("app running");
        ai_runs::recover(cx);
        scroll_trace::start(cx);
        // Notes hold rows that are costly to render, so lists keep fewer of
        // them ready past the viewport than GPUI does, within a time budget.
        #[cfg(feature = "fast")]
        cx.set_list_overscan(gpui::ListOverscan {
            viewports: 1.0,
            frame_budget: Some(std::time::Duration::from_micros(1500)),
        });
        let guard = single_guard.take();
        let backend = if cfg!(feature = "fast") { "gpui-fast 0.1.24" } else { "gpui-pre 0.3.16" };
        cx.set_global(AppHost {
            active_window: None,
            opening_window: true,
            pending_open_paths: Vec::new(),
            pending_open_action: None,
            single_instance: guard,
            settings_path: settings.clone(),
            backend,
            scripted,
        });
        cx.on_window_closed(|cx, wid| {
            if cx.has_global::<AppHost>() {
                let host = cx.global_mut::<AppHost>();
                if host.active_window.is_some_and(|h| h.window_id() == wid) {
                    host.active_window = None;
                }
            }
        })
        .detach();
        cx.on_app_quit(|cx| {
            if let Some(handle) = active_shell_window(cx) {
                let _ = handle.update(cx, |shell, window, cx| {
                    shell.flush_for_app_quit(window, cx);
                });
            }
            if cx.has_global::<AppHost>() {
                drop(cx.global_mut::<AppHost>().single_instance.take());
            }
            ai_runs::close(cx)
        })
        .detach();
        cx.set_text_rendering_mode(initial_settings.text_rendering.to_gpui_mode());
        theme::apply_window_theme(initial_theme, cx);
        let font_errors = formula::load_katex_fonts(cx);
        log(&format!("KaTeX fonts: {}", if font_errors.is_empty() { "all loaded".into() } else { font_errors.join("; ") }));
        startup::mark("KaTeX fonts loaded");
        bind_all(cx);
        menu_bar::register_global_actions(cx);
        menu_bar::install(cx);

        let early_url_paths = startup_urls.lock().unwrap().take().unwrap_or_default();
        if !early_url_paths.is_empty() {
            cli_paths.extend(early_url_paths);
        }
        let (file, incoming) = split_startup_paths(&cli_paths, scripted);
        let recent = initial_recent.take().unwrap_or_default();
        let session = initial_session;

        // A scripted run never shows its window (L14), unless visibly non-foreground
        // for present_stats measurement.
        let hidden = scripted || background;
        #[cfg(feature = "shot")]
        let visible_noactivate = scripted
            && std::env::var_os("MARKLORE_VISIBLE_NOACTIVATE").is_some_and(|v| v == "1");
        #[cfg(not(feature = "shot"))]
        let visible_noactivate = false;
        let (window_bounds, display_id, w) = resolve_open_placement(explicit_size, scripted, &initial_settings, cx);
        let mut style = initial_text_style(&initial_settings, w);
        let initial_name = initial_window_name(&cli_paths);
        let title = winchrome::window_title(initial_name.as_deref(), false);
        let ed_settings = settings.clone();
        let (start_incoming, script_incoming) = if restore_at_start {
            (incoming, Vec::new())
        } else {
            (Vec::new(), incoming)
        };
        let (session, kept_session) = startup_tabs::startup_sessions(
            session,
            initial_settings.startup_tabs,
            &start_incoming,
            restarted,
        );
        let startup_has_note = has_startup_note(
            file.as_deref(),
            restore_at_start,
            session.as_ref(),
            &start_incoming,
        );
        let defer_show = should_defer_startup_show(hidden, visible_noactivate, startup_has_note);
        if startup_has_note {
            smooth_scroll::set_startup_settling(true);
        }
        let open_task = cx.open_window(
            WindowOptions {
                window_bounds: Some(window_bounds),
                display_id,
                window_min_size: window_min_size(),
                titlebar: Some(TitlebarOptions {
                    title: Some(title.into()),
                    appears_transparent: winchrome::transparent_titlebar(),
                    traffic_light_position: winchrome::traffic_light_position(),
                }),
                show: (!hidden && !defer_show) || visible_noactivate,
                focus: !hidden && !defer_show,
                // gpui-fast caps frames at 30 fps in Windows power saving and when
                // inactive, and at 60 fps under thermal pressure; Electron does
                // not, and a capped glide looked smeared next to it.
                inactive_frame_interval: None,
                low_power_frame_interval: None,
                thermal_frame_interval: None,
                ..Default::default()
            },
            move |window, cx| {
                startup::mark("window created");
                if !startup_has_note {
                    startup::watch_first_frame(window);
                }
                match fonts::finish_preload(serif_preload, cx) {
                    Ok(msg) => log(&format!("serif fonts: {msg}")),
                    Err(err) => log(&format!("serif fonts ERROR: {err}")),
                }
                let actual_dpr = window.scale_factor();
                let style_w = resolve_startup_style_width(f32::from(window.viewport_size().width), w);
                settings::apply_to_text_style(&mut style, &initial_settings, actual_dpr, style_w, cx);
                cx.new(|cx| {
                    let mut shell = Shell::new(file, recent, style, backend, zoom_pct, ed_settings, window, cx);
                    if restore_at_start {
                        shell.restore_startup_tabs(session.as_ref(), kept_session, start_incoming, window, cx);
                    }
                    shell
                })
            },
        );
        cx.spawn(async move |cx: &mut gpui::AsyncApp| {
            let opened = open_task.await;
            let (handle, pending_paths, pending_action) = match opened {
                Ok(handle) => {
                    log("window open");
                    startup::mark("window open");
                    let (pending_paths, pending_action) = cx.update(|cx| {
                        if cx.has_global::<AppHost>() {
                            let host = cx.global_mut::<AppHost>();
                            host.opening_window = false;
                            host.active_window = Some(handle);
                            (std::mem::take(&mut host.pending_open_paths), host.pending_open_action.take())
                        } else {
                            Default::default()
                        }
                    });
                    (handle, pending_paths, pending_action)
                }
                Err(e) => {
                    smooth_scroll::set_startup_settling(false);
                    log(&format!("open_window failed: {e:?}"));
                    let _ = cx.update(|cx| {
                        if cx.has_global::<AppHost>() {
                            cx.global_mut::<AppHost>().opening_window = false;
                        }
                        cx.quit();
                    });
                    return;
                }
            };
            let has_editor = cx
                .update(|cx| handle.read(cx).is_ok_and(|s| s.editor().is_some()));
            if has_editor {
                settle_startup_note(handle, cx).await;
            } else if startup_has_note {
                smooth_scroll::set_startup_settling(false);
                let _ = handle.update(cx, |_, window, _| startup::watch_first_frame(window));
            }
            cx.update(|cx| {
                let _ = handle.update(cx, |shell, _, _| ai_settings::sync_access(shell));
                if !pending_paths.is_empty() || pending_action.is_some() {
                    let _ = handle.update(cx, |shell, window, cx| {
                        if !pending_paths.is_empty() {
                            shell.handle_second_instance(pending_paths, false, window, cx);
                        }
                        if let Some(cb) = pending_action {
                            cb(shell, window, cx);
                        }
                    });
                }
                if !scripted {
                    spawn_app_url_listener(url_inbox, cx);
                }
                if let Some(inbox) = single_inbox {
                    spawn_single_instance_listeners(inbox, cx);
                }
                if script.is_some() && !script_incoming.is_empty() {
                    let _ = handle.update(cx, |shell, window, cx| {
                        shell.handle_second_instance(script_incoming.clone(), false, window, cx);
                    });
                }
                #[cfg(feature = "shot")]
                if let Some(steps) = script {
                    script::run(handle, steps, cx);
                    return;
                }
                #[cfg(not(feature = "shot"))]
                let _ = script;
                let started_in_tray = handle.update(cx, |shell, window, cx| {
                    shell.start_session_services(window, cx);
                    if !background {
                        return false;
                    }
                    if shell.desktop.hide_to_tray() {
                        return true;
                    }
                    shell.desktop.show_from_tray();
                    window.activate_window();
                    false
                }).unwrap_or(false);
                if started_in_tray {
                    return;
                }
                if defer_show {
                    let _ = handle.update(cx, |_, window, _| window.activate_window());
                }
                cx.activate(true);
            });
        })
        .detach();
    });
}

type AfterWindowOpen = Box<dyn FnOnce(&mut Shell, &mut gpui::Window, &mut gpui::Context<Shell>) + 'static>;

pub(crate) struct AppHost {
    active_window: Option<gpui::WindowHandle<Shell>>,
    opening_window: bool,
    pending_open_paths: Vec<PathBuf>,
    pending_open_action: Option<AfterWindowOpen>,
    single_instance: Option<desktop::SingleInstanceGuard>,
    settings_path: PathBuf,
    backend: &'static str,
    scripted: bool,
}

impl gpui::Global for AppHost {}

pub(crate) fn active_shell_window(cx: &App) -> Option<gpui::WindowHandle<Shell>> {
    cx.try_global::<AppHost>()
        .and_then(|host| host.active_window)
        .filter(|handle| handle.read(cx).is_ok())
}

fn resolve_open_placement(
    explicit_size: Option<(f32, f32)>,
    scripted: bool,
    cfg: &settings::Settings,
    cx: &App,
) -> (WindowBounds, Option<gpui::DisplayId>, f32) {
    let requested = resolve_window_size(explicit_size, scripted);
    let displays = cx.displays();
    let work_areas: Vec<_> = displays.iter().map(|d| d.visible_bounds()).collect();
    let primary_ix = cx
        .primary_display()
        .and_then(|pd| displays.iter().position(|d| d.id() == pd.id()));
    if explicit_size.is_none()
        && let Some(saved) = cfg.window_bounds
    {
        let display_ids: Vec<_> =
            displays.iter().map(|d| d.uuid().ok().map(|id| id.to_string())).collect();
        let restored = restore_window_on_display(
            saved,
            cfg.window_display.as_deref(),
            &display_ids,
            &work_areas,
            primary_ix,
        );
        (
            restored.bounds,
            restored.display_ix.map(|i| displays[i].id()),
            restored.layout_width,
        )
    } else if scripted {
        let (w, h) = requested;
        (WindowBounds::Windowed(Bounds::centered(None, size(px(w), px(h)), cx)), None, w)
    } else {
        let work_area = cx.primary_display().map(|d| d.visible_bounds());
        let bounds = initial_window_bounds(requested, work_area);
        (WindowBounds::Windowed(bounds), None, f32::from(bounds.size.width))
    }
}

fn initial_text_style(cfg: &settings::Settings, layout_w: f32) -> TextStyle {
    let mut body = gpui::font("Microsoft YaHei");
    body.weight = FontWeight::NORMAL;
    body.style = FontStyle::Normal;
    let mut mono = gpui::font("Consolas");
    mono.features = shell_style::font_features(&[(*b"kern", 0), (*b"liga", 0), (*b"calt", 0)]);
    let p = theme::palette_for(cfg.theme);
    TextStyle {
        font: body,
        mono,
        size: px(settings::note_size_px(cfg.typeface, cfg.zoom, layout_w)),
        color: p.reading_ink,
        muted: p.muted,
        link: p.accent,
        code_bg: p.inline_code_bg,
        caret: p.accent,
        selection: p.selection,
        line_height: 1.8,
        cjk: "Microsoft YaHei".into(),
        dpr: 1.0,
    }
}

fn spawn_app_url_listener(inbox: desktop::HandoffInbox, cx: &mut App) {
    cx.spawn(async move |cx: &mut gpui::AsyncApp| {
        while let Some(handoff) = inbox.next().await {
            let _ = cx.update(|cx| {
                open_or_activate_shell_window(handoff.paths, None, cx);
            });
        }
    })
    .detach();
}

fn spawn_single_instance_listeners(inbox: desktop::HandoffInbox, cx: &mut App) {
    let handoff_inbox = inbox.clone();
    cx.spawn(async move |cx: &mut gpui::AsyncApp| {
        while let Some(handoff) = handoff_inbox.next().await {
            let _ = cx.update(|cx| {
                if let Some(handle) = active_shell_window(cx) {
                    let _ = handle.update(cx, |shell, window, cx| {
                        shell.handle_second_instance(handoff.paths, handoff.background, window, cx);
                    });
                } else if desktop::should_show_on_second_instance(handoff.background, &handoff.paths) {
                    open_or_activate_shell_window(handoff.paths, None, cx);
                } else {
                    log("second-instance: background no-op");
                }
            });
        }
    })
    .detach();

    cx.spawn(async move |cx: &mut gpui::AsyncApp| {
        while inbox.next_quit().await {
            let _ = cx.update(|cx| {
                if let Some(handle) = active_shell_window(cx) {
                    let _ = handle.update(cx, |shell, window, cx| {
                        shell.quit_from_pipe(window, cx);
                    });
                } else {
                    cx.quit();
                }
            });
        }
    })
    .detach();
}

pub(crate) fn open_or_activate_shell_window(
    paths: Vec<PathBuf>,
    after_open: Option<AfterWindowOpen>,
    cx: &mut App,
) {
    if let Some(handle) = active_shell_window(cx) {
        let _ = handle.update(cx, |shell, window, cx| {
            if !paths.is_empty() {
                shell.handle_second_instance(paths, false, window, cx);
            } else {
                shell.desktop.restore_hidden_window();
                window.activate_window();
            }
            if let Some(cb) = after_open {
                cb(shell, window, cx);
            }
        });
        cx.activate(true);
        return;
    }

    let mut after_open = after_open;
    let (settings_path, backend) = {
        if !cx.has_global::<AppHost>() {
            return;
        }
        let host = cx.global_mut::<AppHost>();
        if host.opening_window {
            host.pending_open_paths.extend(paths);
            if let Some(cb) = after_open.take() {
                host.pending_open_action = Some(cb);
            }
            return;
        }
        host.opening_window = true;
        (host.settings_path.clone(), host.backend)
    };

    let cfg = settings::current();
    let session = session::Session::load(&session::session_path());
    if let Some(s) = &session {
        diagram_view::seed_known_sizes(&s.diagram_sizes);
    }
    let (file, incoming) = split_startup_paths(&paths, false);
    let (session, kept_session) =
        startup_tabs::startup_sessions(session, cfg.startup_tabs, &incoming, false);
    let recent = appshell::Recent::load(&appshell::recent_path());
    let (window_bounds, display_id, w) = resolve_open_placement(None, false, &cfg, cx);
    let mut style = initial_text_style(&cfg, w);
    let initial_name = initial_window_name(&paths);
    let title = winchrome::window_title(initial_name.as_deref(), false);
    let zoom_pct = cfg.zoom;
    let ed_settings = settings_path;

    let open_task = cx.open_window(
        WindowOptions {
            window_bounds: Some(window_bounds),
            display_id,
            window_min_size: window_min_size(),
            titlebar: Some(TitlebarOptions {
                title: Some(title.into()),
                appears_transparent: winchrome::transparent_titlebar(),
                traffic_light_position: winchrome::traffic_light_position(),
            }),
            show: true,
            focus: true,
            inactive_frame_interval: None,
            low_power_frame_interval: None,
            thermal_frame_interval: None,
            ..Default::default()
        },
        move |window, cx| {
            let actual_dpr = window.scale_factor();
            let style_w = resolve_startup_style_width(f32::from(window.viewport_size().width), w);
            settings::apply_to_text_style(&mut style, &cfg, actual_dpr, style_w, cx);
            cx.new(|cx| {
                let mut shell = Shell::new(file, recent, style, backend, zoom_pct, ed_settings, window, cx);
                shell.restore_startup_tabs(session.as_ref(), kept_session, incoming, window, cx);
                shell
            })
        },
    );

    cx.spawn(async move |cx: &mut gpui::AsyncApp| {
        let opened = open_task.await;
        let _ = cx.update(|cx| {
            let (pending_paths, mut pending_action) = if cx.has_global::<AppHost>() {
                let host = cx.global_mut::<AppHost>();
                host.opening_window = false;
                (std::mem::take(&mut host.pending_open_paths), host.pending_open_action.take())
            } else {
                Default::default()
            };
            if pending_action.is_none() {
                pending_action = after_open;
            }
            match opened {
                Ok(handle) => {
                    log("window reopened");
                    if cx.has_global::<AppHost>() {
                        cx.global_mut::<AppHost>().active_window = Some(handle);
                    }
                    let _ = handle.update(cx, |shell, window, cx| {
                        ai_settings::sync_access(shell);
                        shell.start_session_services(window, cx);
                        if !pending_paths.is_empty() {
                            shell.handle_second_instance(pending_paths, false, window, cx);
                        }
                        if let Some(cb) = pending_action {
                            cb(shell, window, cx);
                        }
                        window.activate_window();
                    });
                    cx.activate(true);
                }
                Err(e) => {
                    log(&format!("reopen open_window failed: {e:?}"));
                }
            }
        });
    })
    .detach();
}

fn initial_window_name(paths: &[PathBuf]) -> Option<String> {
    let path = paths.first().filter(|f| !f.is_dir())?;
    marklore_core::library::index_page_label(path).or_else(|| {
        path.file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .filter(|s| !s.is_empty())
    })
}

#[cfg(test)]
mod tests {
    use super::{
        Args, RestoredPlacement, has_startup_note, initial_window_bounds, initial_window_name,
        load_settings, parse_args, parse_zoom_setting, resolve_startup_style_width,
        resolve_window_size, restore_window_bounds, restore_window_on_display, save_settings,
        should_defer_startup_show, split_startup_paths, window_min_size,
    };
    use crate::settings::SavedWindowBounds;
    use crate::theme::Theme;
    use gpui::{Bounds, WindowBounds, point, px, size};
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicUsize, Ordering};

    // Tests run side by side, each on a thread of its own: a move in one must
    // not become the undo entry of another's window.
    struct LastMoveDir(PathBuf);
    impl Drop for LastMoveDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
    static LAST_MOVE_DIRS: AtomicUsize = AtomicUsize::new(0);
    thread_local! {
        static LAST_MOVE_DIR: LastMoveDir = {
            let n = LAST_MOVE_DIRS.fetch_add(1, Ordering::Relaxed);
            let dir = std::env::temp_dir().join(format!("marklore-last-move-{}-{n}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            LastMoveDir(dir)
        };
    }

    pub(crate) fn last_move_path() -> PathBuf {
        LAST_MOVE_DIR.with(|dir| dir.0.join("marklore-gate.last-move"))
    }

    fn rect(x: f32, y: f32, w: f32, h: f32) -> Bounds<gpui::Pixels> {
        Bounds::new(point(px(x), px(y)), size(px(w), px(h)))
    }

    #[test]
    fn first_window_size_and_min_size_match_electron() {
        assert_eq!(resolve_window_size(None, false), (1360.0, 920.0));
        assert_eq!(resolve_window_size(None, true), (1000.0, 780.0));
        assert_eq!(resolve_window_size(Some((800.0, 600.0)), true), (800.0, 600.0));
        assert_eq!(resolve_window_size(Some((800.0, 600.0)), false), (800.0, 600.0));
        assert_eq!(window_min_size(), Some(size(px(480.0), px(360.0))));
        assert_eq!(resolve_startup_style_width(1920.0, 1360.0), 1920.0);
        assert_eq!(resolve_startup_style_width(0.0, 1360.0), 1360.0);
    }

    #[test]
    fn initial_window_name_names_index_pages_by_heading_or_folder() {
        let dir = std::env::temp_dir().join(format!("marklore-init-win-name-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let titled = dir.join("Titled");
        let plain_dir = dir.join("Plain");
        std::fs::create_dir_all(&titled).unwrap();
        std::fs::create_dir_all(&plain_dir).unwrap();
        let titled_idx = titled.join("_目录.md");
        let plain_idx = plain_dir.join("SUMMARY.md");
        let note = dir.join("note.md");
        std::fs::write(&titled_idx, "# Window Heading\n\n- [A](a.md)\n").unwrap();
        std::fs::write(&plain_idx, "- [A](a.md)\n").unwrap();
        std::fs::write(&note, "# Note\n").unwrap();

        assert_eq!(initial_window_name(&[titled_idx]).as_deref(), Some("Window Heading"));
        let plain_name = initial_window_name(&[plain_idx]);
        assert_eq!(plain_name.as_deref(), Some("Plain"));
        assert_eq!(crate::winchrome::window_title(plain_name.as_deref(), false), "Plain — Marklore");
        assert_eq!(initial_window_name(&[note]).as_deref(), Some("note.md"));
        assert_eq!(initial_window_name(&[dir.clone()]), None);
        assert_eq!(initial_window_name(&[]), None);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn initial_window_bounds_clamps_to_work_area_and_minimum() {
        assert_eq!(
            initial_window_bounds((1360.0, 920.0), Some(rect(0.0, 0.0, 1920.0, 1040.0))),
            rect(280.0, 60.0, 1360.0, 920.0),
        );
        assert_eq!(
            initial_window_bounds((1360.0, 920.0), Some(rect(0.0, 0.0, 1440.0, 860.0))),
            rect(40.0, 0.0, 1360.0, 860.0),
        );
        assert_eq!(
            initial_window_bounds((1360.0, 920.0), Some(rect(100.0, 40.0, 1097.0, 577.0))),
            rect(100.0, 40.0, 1097.0, 577.0),
        );
        assert_eq!(
            initial_window_bounds((300.0, 200.0), Some(rect(0.0, 0.0, 1920.0, 1040.0))),
            rect(720.0, 340.0, 480.0, 360.0),
        );
        assert_eq!(
            initial_window_bounds((1360.0, 920.0), Some(rect(0.0, 0.0, 400.0, 300.0))),
            rect(0.0, 0.0, 400.0, 300.0),
        );
        assert_eq!(
            initial_window_bounds((1360.0, 920.0), None),
            rect(0.0, 0.0, 1360.0, 920.0),
        );
    }

    #[test]
    fn restore_window_bounds_clamps_to_existing_monitor_or_centers_on_primary() {
        let primary = rect(0.0, 0.0, 1920.0, 1040.0);
        let right = rect(1920.0, 0.0, 2560.0, 1400.0);
        let left = rect(-1920.0, 0.0, 1920.0, 1040.0);
        let areas = [primary, right, left];

        // Exact windowed restore on primary monitor.
        let win = SavedWindowBounds { x: 100, y: 50, width: 1000, height: 700, maximized: false };
        assert_eq!(
            restore_window_bounds(win, &areas, Some(0)),
            RestoredPlacement {
                bounds: WindowBounds::Windowed(rect(100.0, 50.0, 1000.0, 700.0)),
                display_ix: Some(0),
                layout_width: 1000.0,
            }
        );

        // Maximized restore preserves restore rect and uses monitor work-area width for layout.
        let max_saved = SavedWindowBounds { x: 2000, y: 100, width: 1200, height: 800, maximized: true };
        assert_eq!(
            restore_window_bounds(max_saved, &areas, Some(0)),
            RestoredPlacement {
                bounds: WindowBounds::Maximized(rect(2000.0, 100.0, 1200.0, 800.0)),
                display_ix: Some(1),
                layout_width: 2560.0,
            }
        );

        // Secondary monitor with negative coordinates.
        let neg = SavedWindowBounds { x: -1500, y: 120, width: 900, height: 640, maximized: false };
        assert_eq!(
            restore_window_bounds(neg, &areas, Some(0)),
            RestoredPlacement {
                bounds: WindowBounds::Windowed(rect(-1500.0, 120.0, 900.0, 640.0)),
                display_ix: Some(2),
                layout_width: 900.0,
            }
        );

        // Partially off-edge and oversized window clamps inside the monitor's work area.
        let off_edge = SavedWindowBounds { x: 1700, y: 800, width: 3000, height: 2000, maximized: false };
        assert_eq!(
            restore_window_bounds(off_edge, &[primary], Some(0)),
            RestoredPlacement {
                bounds: WindowBounds::Windowed(rect(0.0, 0.0, 1920.0, 1040.0)),
                display_ix: Some(0),
                layout_width: 1920.0,
            }
        );
        let partial_right = SavedWindowBounds { x: 1500, y: 900, width: 800, height: 500, maximized: false };
        assert_eq!(
            restore_window_bounds(partial_right, &[primary], Some(0)),
            RestoredPlacement {
                bounds: WindowBounds::Windowed(rect(1120.0, 540.0, 800.0, 500.0)),
                display_ix: Some(0),
                layout_width: 800.0,
            }
        );

        // Undersized bounds are raised to MIN_WINDOW_SIZE.
        let tiny = SavedWindowBounds { x: 20, y: 20, width: 200, height: 150, maximized: false };
        assert_eq!(
            restore_window_bounds(tiny, &[primary], Some(0)),
            RestoredPlacement {
                bounds: WindowBounds::Windowed(rect(20.0, 20.0, 480.0, 360.0)),
                display_ix: Some(0),
                layout_width: 480.0,
            }
        );

        // Unplugged monitor: falls back to primary monitor, centered and clamped.
        let unplugged = SavedWindowBounds { x: 2200, y: 150, width: 1000, height: 700, maximized: false };
        assert_eq!(
            restore_window_bounds(unplugged, &[primary], Some(0)),
            RestoredPlacement {
                bounds: WindowBounds::Windowed(rect(460.0, 170.0, 1000.0, 700.0)),
                display_ix: Some(0),
                layout_width: 1000.0,
            }
        );

        // Empty display list keeps clamped min size without panicking.
        assert_eq!(
            restore_window_bounds(tiny, &[], None),
            RestoredPlacement {
                bounds: WindowBounds::Windowed(rect(20.0, 20.0, 480.0, 360.0)),
                display_ix: None,
                layout_width: 480.0,
            }
        );
    }

    #[test]
    fn window_opens_on_the_monitor_it_was_closed_on() {
        // A 4K monitor at 200% right of a 1920 px one at 100%: each is measured in its own
        // scale, so both hold the logical columns from 960 to 1920.
        let left = rect(0.0, 0.0, 1920.0, 1040.0);
        let right = rect(960.0, 0.0, 1920.0, 1040.0);
        let ids = [Some("left".to_string()), Some("right".to_string()), None];
        let areas = [left, right];
        let saved = SavedWindowBounds { x: 1000, y: 50, width: 900, height: 700, maximized: false };
        let place = |id: Option<&str>| {
            restore_window_on_display(saved, id, &ids[..2], &areas, Some(0))
        };
        let at = |ix| RestoredPlacement {
            bounds: WindowBounds::Windowed(rect(1000.0, 50.0, 900.0, 700.0)),
            display_ix: Some(ix),
            layout_width: 900.0,
        };
        assert_eq!(place(Some("right")), at(1));
        assert_eq!(place(Some("left")), at(0));

        // Without an id, or with one no connected monitor has, the bounds choose as before.
        assert_eq!(place(None), at(0));
        assert_eq!(place(Some("unplugged")), at(0));
        assert_eq!(restore_window_on_display(saved, None, &ids[2..], &[right], Some(0)), at(0));

        // The bounds are clamped into that monitor's work area.
        let edge = SavedWindowBounds { x: 100, y: 900, ..saved };
        assert_eq!(
            restore_window_on_display(edge, Some("right"), &ids[..2], &areas, Some(0)),
            RestoredPlacement {
                bounds: WindowBounds::Windowed(rect(960.0, 340.0, 900.0, 700.0)),
                display_ix: Some(1),
                layout_width: 900.0,
            }
        );
    }

    #[test]
    fn zoom_setting_parses_valid_and_falls_back_to_100() {
        assert_eq!(parse_zoom_setting("zoom=90\n"), 90);
        assert_eq!(parse_zoom_setting("# comment\nzoom=200\n"), 200);
        assert_eq!(parse_zoom_setting("zoom=50"), 50);
        assert_eq!(parse_zoom_setting(""), 100);
        assert_eq!(parse_zoom_setting("zoom=abc"), 100);
        assert_eq!(parse_zoom_setting("zoom=10"), 100);
        assert_eq!(parse_zoom_setting("zoom=250"), 100);
    }

    #[test]
    fn settings_round_trip_preserves_zoom_and_theme() {
        let dir = std::env::temp_dir();
        let path = dir.join(format!("marklore-gate-settings-test-{}.settings", std::process::id()));
        save_settings(&path, 120, Theme::Dark).unwrap();
        assert_eq!(load_settings(&path), (120, Theme::Dark));
        save_settings(&path, 90, Theme::Light).unwrap();
        assert_eq!(load_settings(&path), (90, Theme::Light));
        let _ = std::fs::write(&path, "zoom=110\ntheme=unknown\n");
        assert_eq!(load_settings(&path), (110, Theme::Light));
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn rotate_log_renames_existing_replaces_previous_and_preserves_prev_when_missing() {
        let dir = std::env::temp_dir().join(format!("marklore-log-rotate-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let cur = dir.join("marklore-gate.log");
        let prev = dir.join("marklore-gate.prev.log");

        std::fs::write(&cur, "run1\n").unwrap();
        super::rotate_log(&cur, &prev);
        assert!(!cur.exists());
        assert_eq!(std::fs::read_to_string(&prev).unwrap(), "run1\n");

        std::fs::write(&cur, "run2\n").unwrap();
        super::rotate_log(&cur, &prev);
        assert!(!cur.exists());
        assert_eq!(std::fs::read_to_string(&prev).unwrap(), "run2\n");

        super::rotate_log(&cur, &prev);
        assert!(!cur.exists());
        assert_eq!(std::fs::read_to_string(&prev).unwrap(), "run2\n");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn rotate_log_truncates_current_when_rename_fails() {
        let dir = std::env::temp_dir().join(format!("marklore-log-trunc-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let cur = dir.join("marklore-gate.log");
        let prev = dir.join("marklore-gate.prev.log");

        // Make `prev` a non-empty directory so rename(cur, prev) fails on both Windows and Unix.
        std::fs::create_dir_all(prev.join("blocker")).unwrap();
        std::fs::write(&cur, "stale run\n").unwrap();
        super::rotate_log(&cur, &prev);
        assert_eq!(std::fs::read_to_string(&cur).unwrap(), "");
        super::write_log_to(&cur, "fresh run", false);
        assert_eq!(std::fs::read_to_string(&cur).unwrap(), "fresh run\n");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn write_log_to_flushes_and_syncs_panic_lines() {
        let dir = std::env::temp_dir().join(format!("marklore-log-write-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let log_file = dir.join("marklore-gate.log");

        super::write_log_to(&log_file, "PANIC at test.rs:1: boom", true);
        super::write_log_to(&log_file, "stack trace", true);
        let text = std::fs::read_to_string(&log_file).unwrap();
        assert!(text.contains("PANIC at test.rs:1: boom"));
        assert!(text.contains("stack trace"));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn split_startup_paths_defers_cli_files_until_after_session_restore() {
        let dir = std::env::temp_dir().join(format!("marklore-split-startup-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let folder = dir.join("lib");
        std::fs::create_dir_all(&folder).unwrap();
        let a = dir.join("a.md");
        let b = dir.join("b.md");
        std::fs::write(&a, "a").unwrap();
        std::fs::write(&b, "b").unwrap();

        assert_eq!(split_startup_paths(&[], false), (None, vec![]));
        assert_eq!(
            split_startup_paths(std::slice::from_ref(&a), false),
            (None, vec![a.clone()])
        );
        assert_eq!(
            split_startup_paths(&[folder.clone(), a.clone(), b.clone()], false),
            (Some(folder.clone()), vec![a.clone(), b.clone()])
        );
        assert_eq!(
            split_startup_paths(&[a.clone(), b.clone()], true),
            (Some(a), vec![b])
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn defer_startup_show_only_for_visible_launch_with_restored_note() {
        assert!(should_defer_startup_show(false, false, true));
        assert!(!should_defer_startup_show(false, false, false));
        assert!(!should_defer_startup_show(true, false, true));
        assert!(!should_defer_startup_show(true, true, true));

        let dir = std::env::temp_dir().join(format!("marklore-startup-note-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let note = dir.join("a.md");
        std::fs::write(&note, "# A").unwrap();

        assert!(!has_startup_note(None, true, None, &[]));
        assert!(!has_startup_note(Some(&dir), true, None, &[]));
        assert!(has_startup_note(Some(&note), false, None, &[]));
        assert!(has_startup_note(None, true, None, std::slice::from_ref(&note)));
        assert!(!has_startup_note(None, false, None, std::slice::from_ref(&note)));

        let mut sess = crate::session::Session::default();
        assert!(!has_startup_note(None, true, Some(&sess), &[]));
        sess.tabs.push(crate::session::TabState {
            path: note.clone(),
            mode: crate::modes::Mode::Read,
            block: 0,
            offset_y: 0.0,
            caret: None,
            source_top: None,
            folds: Vec::new(),
            details: None,
            generated: false,
            group_id: None,
            draft: None,
            file_draft: None,
        });
        assert!(has_startup_note(None, true, Some(&sess), &[]));
        assert!(!has_startup_note(None, false, Some(&sess), &[]));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn parse_args_ignores_single_dash_and_rejects_unknown_double_dash() {
        let os = |items: &[&str]| -> Vec<std::ffi::OsString> {
            items.iter().map(std::ffi::OsString::from).collect()
        };

        assert_eq!(
            parse_args(os(&["-psn_0_12345", "note.md", "-v", "-"])).unwrap(),
            Args {
                paths: vec![std::path::PathBuf::from("note.md")],
                script: None,
                size: None,
                background: false,
                restarted: false,
            }
        );

        assert_eq!(
            parse_args(os(&[
                "--background",
                "--restore-session",
                "--script",
                "s.txt",
                "--size",
                "800x600",
                "-psn_0_99",
                "a.md",
                "b.md",
            ]))
            .unwrap(),
            Args {
                paths: vec![std::path::PathBuf::from("a.md"), std::path::PathBuf::from("b.md")],
                script: Some(std::path::PathBuf::from("s.txt")),
                size: Some((800.0, 600.0)),
                background: true,
                restarted: true,
            }
        );

        let err1 = parse_args(os(&["--unknown"])).unwrap_err();
        assert!(err1.contains("unknown option --unknown"));

        let err2 = parse_args(os(&["-psn_0_1", "--bad"])).unwrap_err();
        assert!(err2.contains("unknown option --bad"));
    }
}

#[cfg(all(test, feature = "shot"))]
mod keymap_tests {
    use super::bind_all;
    use crate::keys::{KeyOs, KeyOsOverride, bind_keys};
    use gpui::{KeyBinding, OperatingSystem};

    // One action per registration, in precedence order. Other bindings can change freely.
    fn assert_registration_order(bindings: &[(String, String, String)], os: KeyOs) {
        let mut actions = bindings.iter().map(|(_, _, action)| action.as_str());
        for expected in [
            "gate::ToggleBold",
            "library_shell::NextTab",
            "app_shell::OpenFile",
            "nav_history::NavBack",
            "tree_menu::TreeMenuUp",
            "find_input::OpenReplace",
            "library_search::SearchLibrary",
            "ctx_menu::CtxMenuUp",
            "table_picker::PickUp",
            "multi_export::MultiExportTab",
            "diagram_viewer::ViewerClose",
            "modes::ReadMode",
            "tab_bar::TabMenuUp",
            "htmlclip::CopyRendered",
            "window_chrome::ToggleFullScreen",
            "indexview::IxIndent",
            "breadcrumb::BreadcrumbSegActivate",
            "settings_ui::SettingsShiftTab",
            "colorpicker::PickerLeft",
            "link_box::LinkBoxTab",
            "insert_form::FormTab",
            "marklore_image_box::ImageBoxTab",
            "outline::OutlineUp",
            "diagram_toolbar::DiagramZoomTab",
        ] {
            assert!(
                actions.any(|action| action == expected),
                "{os:?}: missing or out-of-order binding for {expected}"
            );
        }
        if os == KeyOs::Mac {
            assert!(actions.any(|action| action == "app_menu::QuitApp"));
        }
    }

    #[test]
    fn macos_bindings_have_no_collisions_and_match_conventions() {
        use std::collections::BTreeMap;

        let cx = gpui::TestAppContext::single();
        cx.update(|cx| {
            cx.set_global(KeyOsOverride(KeyOs::Mac));
            bind_all(cx);
        });

        let keymap = cx.update(|cx| cx.key_bindings());
        let guard = keymap.borrow();
        let mut seen: BTreeMap<(String, String), String> = BTreeMap::new();
        let mut all = Vec::new();
        for binding in guard.bindings() {
            let stroke = binding
                .keystrokes()
                .iter()
                .map(|k| k.unparse(KeyOs::Mac.gpui_os()))
                .collect::<Vec<_>>()
                .join(" ");
            let pred = binding
                .predicate()
                .map_or_else(|| "<global>".to_string(), |p| p.to_string());
            let action = binding.action().name().to_string();
            all.push((stroke.clone(), pred.clone(), action.clone()));
            if let Some(prev) = seen.insert((stroke.clone(), pred.clone()), action.clone()) {
                panic!(
                    "duplicate macOS binding for ({stroke:?}, {pred:?}): {prev} vs {action}"
                );
            }
        }
        assert_registration_order(&all, KeyOs::Mac);
        assert!(all.len() > 300, "expected full keymap, got {}", all.len());

        // Check system clashes: no Cmd+Tab, no Cmd+Space; Cmd+H/M/Q only on app menu actions.
        for (stroke, _pred, action) in &all {
            assert_ne!(stroke, "cmd-tab", "Cmd+Tab clash on {action}");
            assert_ne!(stroke, "cmd-space", "Cmd+Space clash on {action}");
            if stroke == "cmd-h" {
                assert_eq!(action, "app_menu::HideApp");
            }
            if stroke == "cmd-m" {
                assert_eq!(action, "app_menu::MinimizeWindow");
            }
            if stroke == "cmd-q" {
                assert_eq!(action, "app_menu::QuitApp");
            }
        }

        let has = |stroke: &str, pred: &str, action: &str| {
            all.iter()
                .any(|(s, p, a)| s == stroke && p == pred && a == action)
        };
        assert!(has("cmd-b", "Editor", "gate::ToggleBold"));
        assert!(has("ctrl-tab", "Library", "library_shell::NextTab"));
        assert!(has("ctrl-shift-tab", "Library", "library_shell::PreviousTab"));
        assert!(has("alt-left", "Editor", "gate::WordLeft"));
        assert!(has("cmd-left", "Editor", "gate::Home"));
        assert!(has("cmd-up", "Editor", "gate::DocStart"));
        assert!(has("alt-up", "Editor", "gate::ParaUp"));
        assert!(has("alt-backspace", "Editor", "gate::DeleteWordLeft"));
        assert!(has("ctrl-cmd-f", "<global>", "window_chrome::ToggleFullScreen"));
        assert!(has("alt-cmd-f", "Editor", "find_input::OpenReplace"));
        assert!(has("alt-cmd-shift-f", "Editor", "toolbar::InsertFootnote"));
        assert!(has("cmd-[", "Library", "nav_history::NavBack"));
        assert!(has("cmd-]", "Library", "nav_history::NavForward"));
    }

    #[test]
    fn listed_shortcuts_are_registered() {
        for os in [KeyOs::WindowsLinux, KeyOs::Mac] {
            let cx = gpui::TestAppContext::single();
            cx.update(|cx| {
                cx.set_global(KeyOsOverride(os));
                bind_all(cx);
            });
            let keymap = cx.update(|cx| cx.key_bindings());
            let keymap = keymap.borrow();
            for entry in crate::settings_ui::SHORTCUTS {
                for (spec, action) in entry.keys.iter().filter(|(_, action)| !action.is_empty()) {
                    let strokes = crate::keys::binding_strokes(spec, action, os);
                    assert!(!strokes.is_empty(), "{os:?}: {spec}");
                    for stroke in strokes {
                        assert!(
                            keymap.bindings().any(|b| {
                                b.action().name() == *action
                                    && matches!(b.keystrokes(), [k] if *k.modifiers() == stroke.modifiers && k.key() == stroke.key)
                            }),
                            "{os:?}: {} lists {stroke:?}, but {action} has no such key",
                            entry.key
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn windows_linux_bindings_are_unchanged_byte_for_byte() {
        let cx = gpui::TestAppContext::single();
        cx.update(|cx| {
            cx.set_global(KeyOsOverride(KeyOs::WindowsLinux));
            bind_all(cx);
        });
        let keymap = cx.update(|cx| cx.key_bindings());
        let guard = keymap.borrow();
        let mut pairs: Vec<(String, String, String)> = Vec::new();
        for binding in guard.bindings() {
            let stroke = binding
                .keystrokes()
                .iter()
                .map(|k| k.unparse(KeyOs::WindowsLinux.gpui_os()))
                .collect::<Vec<_>>()
                .join(" ");
            let pred = binding
                .predicate()
                .map_or_else(|| "<global>".to_string(), |p| p.to_string());
            let action = binding.action().name().to_string();
            assert!(
                !binding.keystrokes().iter().any(|k| k.modifiers().platform),
                "unexpected platform modifier on Windows/Linux: {stroke:?} -> {action}"
            );
            pairs.push((stroke, pred, action));
        }
        assert_registration_order(&pairs, KeyOs::WindowsLinux);
        assert!(pairs.iter().any(|(s, p, a)| s == "ctrl-b" && p == "Editor" && a == "gate::ToggleBold"));
        assert!(pairs.iter().any(|(s, p, a)| s == "ctrl-h" && p == "Editor" && a == "find_input::OpenReplace"));
        assert!(pairs.iter().any(|(s, p, a)| s == "ctrl-left" && p == "Editor" && a == "gate::WordLeft"));
        assert!(pairs.iter().any(|(s, p, a)| s == "ctrl-home" && p == "Editor" && a == "gate::DocStart"));
        assert!(pairs.iter().any(|(s, p, a)| s == "f11" && p == "<global>" && a == "window_chrome::ToggleFullScreen"));
        assert!(!pairs.iter().any(|(_, _, a)| a.starts_with("app_menu::")));

        // Verify `bind_keys` on WindowsLinux passes raw KeyBinding::new specs untouched.
        let sample = [
            KeyBinding::new("ctrl-b", crate::editor::ToggleBold, Some("Editor")),
            KeyBinding::new("ctrl-tab", crate::shell::NextTab, Some("Library")),
            KeyBinding::new("f11", crate::winchrome::ToggleFullScreen, None),
        ];
        let ref_cx = gpui::TestAppContext::single();
        ref_cx.update(|cx| cx.bind_keys(sample.clone()));
        let via_keys_cx = gpui::TestAppContext::single();
        via_keys_cx.update(|cx| {
            cx.set_global(KeyOsOverride(KeyOs::WindowsLinux));
            bind_keys(cx, sample);
        });
        let raw_km = ref_cx.update(|cx| cx.key_bindings());
        let routed_km = via_keys_cx.update(|cx| cx.key_bindings());
        let dump = |km: &std::rc::Rc<std::cell::RefCell<gpui::Keymap>>| -> Vec<(String, String, String)> {
            km.borrow()
                .bindings()
                .map(|b| {
                    (
                        b.keystrokes()
                            .iter()
                            .map(|k| k.unparse(OperatingSystem::Windows))
                            .collect::<Vec<_>>()
                            .join(" "),
                        b.predicate().map_or_else(String::new, |p| p.to_string()),
                        b.action().name().to_string(),
                    )
                })
                .collect()
        };
        assert_eq!(dump(&routed_km), dump(&raw_km));
    }
}
