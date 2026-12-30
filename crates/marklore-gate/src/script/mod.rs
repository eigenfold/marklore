//! Driving the editor from a script, with the window never shown (feature
//! `shot`; ARCHITECTURE.md L14: agents never take the foreground). The frame is
//! drawn and read back from the GPU without presenting, so an agent can see
//! what the owner would see and replay what the owner did.
//!
//! `marklore-gate --script steps.txt note.md`, one step per line:
//!
//! ```text
//! caret-at 第二步          caret before the first "第二步" of the note
//! caret-after 第二步       caret after it
//! extend-at 第三步         the selection extended to before it (Shift+click)
//! word-at 公式             the word there selected (double-click)
//! paste a\n\nb            text pasted (\n: a line break)
//! copy                    the selection as copying gives it, to the log
//! key enter               a keystroke, as GPUI parses it (shift-tab, end…)
//! type 文字               text from the input method (committed)
//! compose zhong           an input method composition (not committed)
//! scroll -200             scroll the note by pixels (negative: down)
//! shot out.png            the window as drawn
//! resize 800x700 out.png  resize the window, optionally capturing the first frame
//! save out.md             the note as saving would write it
//! state                   caret, scroll position and blocks, to the log
//! library-idle            wait for expanded directories to finish loading
//! open-tree folder/a.md   open or activate this library note (open-tab is an alias)
//! ctrl-click-at X Y / middle-click-at X Y / dblclick-at X Y   real window clicks
//! tab-next / tab-prev / tab-close / tab-state
//! expect-tabs 2 ready Note 001.md    count, ready/prompt, active filename (or -)
//! expect-strip narrow full fits      first and active label widths, then scroll edge
//! scroll-at X Y DY                   wheel distance at a logical window point
//! confirm save|discard|cancel
//! ```
//!
//! Mouse steps send the window real mouse events (through GPUI's dispatch,
//! as the system's would arrive) at the place a text is painted:
//!
//! ```text
//! mouse-down 第二项        left button down before the text (mouse-down-after: after it)
//! mouse-move 第四条        moved there with the button held (mouse-move-after)
//! mouse-move-block 3      moved over the middle of top-level block 3
//! mouse-move-to 400 700   moved to a window point, button held
//! wait 600                time passing, frames drawn
//! click-formula 设         a click on the first formula after the text
//! dblclick-formula 设      a double click there
//! mouse-up                released
//! click 第二项             down and up; dblclick, tripleclick, shift-click alike
//! painted                 each painted text block: path, bounds, selected part
//! table-paint             painted cell and image bounds in logical pixels
//! right-click-table 1 2 0 a right click in the middle of a drawn table's cell
//!                         (the 2nd table on screen, row 2, column 0; row 0: header)
//! click-sort 1 2          a click on the sort button of the 2nd table's column 2
//! tables                  each drawn table: path, rows, column widths
//! click-fold 摘要          a click on the marker of the fold whose summary holds the text
//! folds                   each fold: path, folded or open
//! diagram-info 1          the 1st diagram: natural and drawn size, scale, clipped
//! diagram-open 1          its viewer opened (diagram-source 1: its source)
//! diagram-top 1           the view scrolled to it
//! diagram-svg 1 16 a.svg  Ondine's SVG for it at 16 px, as Electron gets it
//! hover-diagram 1         the pointer over it (click-diagram 1: a click)
//! viewer-zoom 200         the viewer at 200 % (viewer-reset, viewer-close, viewer-state)
//! diagram-stats           compiles and bitmaps drawn so far
//! search proof lemma      the library search box typed (results follow)
//! search-wait             its first read, refresh and query done; timings logged
//! search-results          the rows listed (search-state: query, selection, focus)
//! search-open 2           the 2nd row opened (search-focus: Ctrl+Shift+F)
//! mode read|edit|source    Read, Edit or Source (`modes.rs`; also mode-state, sections,
//!                         fold <n>, unfold, fold-level, click-section <n> marker, source-state)
//! disk-state               the active note against the disk: dirty, conflict bar, batches seen
//! conflict load|copy|keep  a conflict bar button (`extsync.rs`)
//! session-save / session-restore / session-state   the session file (`session.rs`)
//! image-grant <src>        open the failed local image's authorization dialog
//! image-retry              reload all failed local images in the active note
//! image-copy <from> | <to> copy a fixture into place before retrying
//! ```

use std::cell::Cell;
use std::time::Duration;

use gpui::prelude::*;
use gpui::{AnyWindowHandle, App, AsyncApp, PlatformInput, WindowHandle, px, size};

use crate::editor::Editor;
use crate::log;
use crate::shell::Shell;

// Each recognized arm keeps its original Result, including early returns.
macro_rules! try_step {
    ($cmd:expr; $($($name:literal)|+ => $body:expr),+ $(,)?) => {
        match $cmd {
            $($($name)|+ => Some((|| -> Result<String, String> { $body })()),)+
            _ => None,
        }
    };
}

mod ai_runs;
mod codetools;
mod crumbscroll;
mod editing;
mod editsplit;
mod exportcrumbs;
mod film;
mod findsource;
mod fonts;
mod indexview;
#[cfg(windows)]
pub(crate) mod latency;
mod media;
mod mem;
mod motion;
mod mouse;
mod overlays;
mod previewchrome;
mod roots;
mod serif;
mod splitsync;
mod tabs;
mod trace_verbs;
mod tree;
mod widetables;
mod frame_trace;
mod frames3_trace;
mod resize_split_trace;
mod submenu_present;
mod srcwiring;
pub(crate) mod i18n;

pub(super) use trace_verbs::{Frame, frame_diff};
use trace_verbs::{drag_record_step, find_type_bench, frames_rec};

thread_local! {
    /// Render the whole window at each step (off: only what the app asked
    /// to redraw, as a shown window would).
    static REFRESH: Cell<bool> = const { Cell::new(true) };
}

/// Resolve the editor for every step, including after a real mouse/keyboard
/// tab switch. The window itself can take clicks and shots with zero tabs.
#[derive(Clone, Copy)]
pub(crate) struct ActiveWindow(pub(crate) WindowHandle<Shell>);

impl From<ActiveWindow> for AnyWindowHandle {
    fn from(handle: ActiveWindow) -> Self { handle.0.into() }
}

impl ActiveWindow {
    pub(crate) fn entity<'a>(&self, cx: &'a App) -> Result<&'a gpui::Entity<Editor>, String> {
        let shell = self.0.read(cx).map_err(|e| e.to_string())?;
        if !shell.accepting_input() { return Err("save confirmation is open".into()); }
        shell.editor().ok_or_else(|| "no active note".into())
    }

    fn read<'a>(&self, cx: &'a App) -> Result<&'a Editor, String> {
        Ok(self.entity(cx)?.read(cx))
    }

    fn update<R>(&self, cx: &mut App, f: impl FnOnce(&mut Editor, &mut gpui::Window, &mut gpui::Context<Editor>) -> R) -> Result<R, String> {
        let entity = self.entity(cx)?.clone();
        cx.update_window(self.0.into(), |_, w,cx| entity.update(cx, |e,cx| f(e,w,cx))).map_err(|e| e.to_string())
    }
}

const STEP_INTERVAL: Duration = Duration::from_millis(5);

pub fn run(root: WindowHandle<Shell>, steps: Vec<String>, cx: &mut App) {
    if steps.iter().any(|step| step.trim_start().starts_with("toolbar-")) {
        crate::editor::toolbar::enable_toolbar_control_recording();
    }
    crate::editor::enable_test_clipboard();
    crate::links::enable_script_mode();
    let handle = ActiveWindow(root);
    cx.spawn(async move |cx: &mut AsyncApp| {
        let any: AnyWindowHandle = handle.into();
        let _ = cx.update(|cx| cx.update_window(any, |_, window, _| window.set_script_active(true)));
        if !submenu_present::skips_initial_warmup(&steps) {
            for _ in 0..3 { cx.update(|cx| draw(any, cx)); }
        }
        for (idx, line) in steps.iter().enumerate() {
            // Trailing spaces may be part of the text (`paste`, `type`).
            let line = line
                .trim_start_matches('\u{feff}')
                .trim_start()
                .trim_end_matches(['\r', '\n']);
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let (cmd, arg) = line.split_once(' ').unwrap_or((line, ""));
            if cmd == "library-idle" {
                let start = std::time::Instant::now();
                loop {
                    if cx.update(|cx| {
                        root.read(cx).is_ok_and(|s| {
                            !s.tree_ops_running() && s.tree.as_ref().is_none_or(|t| t.idle())
                        })
                    }) {
                        // Hit-test the completed tree even if the scan finished between frames.
                        cx.update(|cx| draw(any, cx));
                        log(&format!("library-idle → {:.2}ms", start.elapsed().as_secs_f64()*1000.));
                        break;
                    }
                    if start.elapsed() > Duration::from_secs(30) { log("library-idle → ERROR timed out"); break; }
                    cx.background_executor().timer(STEP_INTERVAL).await;
                    cx.update(|cx| draw(any, cx));
                }
                continue;
            }
            if cmd == "search-wait" {
                // The library search idle: its first read, a refresh and the query typed.
                let start = std::time::Instant::now();
                loop {
                    let status = cx.update(|cx| crate::libsearch::script_status(&root, cx));
                    match status {
                        Some((true, note)) => {
                            cx.update(|cx| draw(any, cx));
                            log(&format!("search-wait → {:.2}ms {note}", start.elapsed().as_secs_f64() * 1000.0));
                            break;
                        }
                        None => { log("search-wait → ERROR no library search"); break; }
                        Some((false, _)) if start.elapsed() > Duration::from_secs(60) => { log("search-wait → ERROR timed out"); break; }
                        _ => {}
                    }
                    cx.background_executor().timer(STEP_INTERVAL).await;
                    cx.update(|cx| draw(any, cx));
                }
                continue;
            }
            if cmd == "backlinks-wait" {
                let start = std::time::Instant::now();
                loop {
                    let (done, count, scan_ms) = cx.update(|cx| {
                        root.read(cx)
                            .ok()
                            .and_then(|s| s.library_index.as_ref())
                            .map(|l| {
                                let r = l.read(cx);
                                (!r.is_indexing(), r.size(), r.last_scan_ms())
                            })
                            .unwrap_or((true, 0, 0))
                    });
                    if done {
                        cx.update(|cx| draw(any, cx));
                        log(&format!(
                            "backlinks-wait → {:.2}ms indexed={count} scan_ms={scan_ms}",
                            start.elapsed().as_secs_f64() * 1000.0
                        ));
                        break;
                    }
                    if start.elapsed() > Duration::from_secs(30) {
                        log("backlinks-wait → ERROR timed out");
                        break;
                    }
                    cx.background_executor().timer(Duration::from_millis(10)).await;
                    cx.update(|cx| draw(any, cx));
                }
                continue;
            }
            if cmd == "wait-image-insert" {
                let start = std::time::Instant::now();
                loop {
                    let (busy, pending) = cx.update(|cx| {
                        handle
                            .read(cx)
                            .map(|ed| (ed.img_insert.busy, ed.img_insert.pending_count()))
                            .unwrap_or((false, 0))
                    });
                    if !busy && pending == 0 {
                        cx.update(|cx| draw(any, cx));
                        log(&format!(
                            "wait-image-insert → {:.2}ms",
                            start.elapsed().as_secs_f64() * 1000.0
                        ));
                        break;
                    }
                    if start.elapsed() > Duration::new(30, 0) {
                        log("wait-image-insert → ERROR timed out");
                        break;
                    }
                    cx.background_executor().timer(STEP_INTERVAL * 2).await;
                    cx.update(|cx| draw(any, cx));
                }
                continue;
            }
            if cmd == "peek-wait-loaded" {
                let start = std::time::Instant::now();
                let max_wait = STEP_INTERVAL * 600;
                loop {
                    let (done, state) = cx.update(|cx| {
                        draw(any, cx);
                        root.read(cx)
                            .ok()
                            .map(|s| {
                                let pk = s.note_peek().read(cx);
                                (!pk.is_visible() || !pk.is_loading(), pk.peek_debug_state())
                            })
                            .unwrap_or((true, "closed".to_string()))
                    });
                    if done {
                        cx.update(|cx| draw(any, cx));
                        log(&format!(
                            "peek-wait-loaded → {:.2}ms {state}",
                            start.elapsed().as_secs_f64() * 1000.0
                        ));
                        break;
                    }
                    if start.elapsed() > max_wait {
                        log("peek-wait-loaded → ERROR timed out");
                        break;
                    }
                    cx.background_executor().timer(STEP_INTERVAL).await;
                }
                continue;
            }
            if cmd == "multi-export-wait" {
                let start = std::time::Instant::now();
                let max_wait = STEP_INTERVAL * 6000;
                loop {
                    cx.update(|cx| draw(any, cx));
                    let status = cx.update(|cx| {
                        root.read(cx)
                            .ok()
                            .and_then(|s| s.multi_export_dialog())
                            .map(|dlg| {
                                let d = dlg.read(cx);
                                (!d.is_planning(), d.plan.note_count)
                            })
                    });
                    match status {
                        Some((true, notes)) => {
                            log(&format!(
                                "multi-export-wait → {:.2}ms notes={notes}",
                                start.elapsed().as_secs_f64() * 1000.0
                            ));
                            break;
                        }
                        None => {
                            log("multi-export-wait → closed");
                            break;
                        }
                        Some((false, _)) if start.elapsed() > max_wait => {
                            log("multi-export-wait → ERROR timed out");
                            break;
                        }
                        _ => {}
                    }
                    cx.background_executor().timer(STEP_INTERVAL).await;
                }
                continue;
            }
            if cmd == "fonts-wait" {
                let mut parts = arg.split_whitespace();
                let pack = parts.next().unwrap_or("").to_string();
                let timeout_ms: u64 = parts.next().and_then(|s| s.parse().ok()).unwrap_or(15_000);
                let start = std::time::Instant::now();
                loop {
                    let st = crate::fonts::pack_status(&pack);
                    let scanning = cx.update(|cx| {
                        root.read(cx)
                            .ok()
                            .map(|s| s.fonts_store_ref().is_scanning())
                            .unwrap_or(false)
                    });
                    if pack == "scan" {
                        if !scanning {
                            let count = crate::fonts::system_families().map(|v| v.len()).unwrap_or(0);
                            log(&format!("fonts-wait scan → {:.2}ms sys={count}", start.elapsed().as_secs_f64() * 1000.0));
                            break;
                        }
                    } else if let Some(msg) = match &st {
                        marklore_core::font_catalog::PackStatus::Ready => Some(format!(
                            "fonts-wait {pack} → {:.2}ms ready",
                            start.elapsed().as_secs_f64() * 1000.0
                        )),
                        marklore_core::font_catalog::PackStatus::Failed { error } => Some(format!(
                            "fonts-wait {pack} → {:.2}ms failed:{error}",
                            start.elapsed().as_secs_f64() * 1000.0
                        )),
                        _ => None,
                    } {
                        log(&msg);
                        break;
                    }
                    if start.elapsed() > Duration::from_millis(timeout_ms) {
                        log(&format!("fonts-wait {pack} → ERROR timed out"));
                        break;
                    }
                    cx.background_executor().timer(Duration::from_millis(20)).await;
                    cx.update(|cx| draw(any, cx));
                }
                continue;
            }
            if cmd == "wait-images" {
                let start = std::time::Instant::now();
                loop {
                    let loading = cx.update(|cx| {
                        handle
                            .read(cx)
                            .map(|ed| ed.images.read(cx).stats().1)
                            .unwrap_or(0)
                    });
                    if loading == 0 {
                        log(&format!(
                            "wait-images → {:.2}ms",
                            start.elapsed().as_secs_f64() * 1000.0
                        ));
                        break;
                    }
                    if start.elapsed() > Duration::from_secs(10) {
                        log("wait-images → ERROR timed out");
                        break;
                    }
                    cx.background_executor().timer(Duration::from_millis(10)).await;
                    cx.update(|cx| draw(any, cx));
                }
                continue;
            }
            if cmd == "wait-image-insert" {
                let start = std::time::Instant::now();
                loop {
                    let (busy, pending) = cx.update(|cx| {
                        handle
                            .read(cx)
                            .map(|ed| (ed.img_insert.busy, ed.img_insert.pending_count()))
                            .unwrap_or((false, 0))
                    });
                    if !busy && pending == 0 {
                        cx.update(|cx| draw(any, cx));
                        log(&format!(
                            "wait-image-insert → {:.2}ms",
                            start.elapsed().as_secs_f64() * 1000.0
                        ));
                        break;
                    }
                    if start.elapsed() > Duration::new(30, 0) {
                        log("wait-image-insert → ERROR timed out");
                        break;
                    }
                    cx.background_executor().timer(STEP_INTERVAL * 2).await;
                    cx.update(|cx| draw(any, cx));
                }
                continue;
            }
            if cmd == "preview-wait-images" {
                let start = std::time::Instant::now();
                let mut timed_out = true;
                for _ in 0..2000 {
                    let loading = cx.update(|cx| {
                        handle
                            .0
                            .read(cx)
                            .ok()
                            .and_then(|s| s.note_peek().read(cx).images().map(|st| st.read(cx).stats().1))
                            .unwrap_or(0)
                    });
                    if loading == 0 {
                        log(&format!(
                            "preview-wait-images → {:.2}ms",
                            start.elapsed().as_secs_f64() * 1000.0
                        ));
                        timed_out = false;
                        break;
                    }
                    cx.background_executor().timer(STEP_INTERVAL).await;
                    cx.update(|cx| draw(any, cx));
                }
                if timed_out {
                    log("preview-wait-images → ERROR timed out");
                }
                continue;
            }
            if cmd == "preview-land-trace" {
                overlays::preview_land_trace(&handle, any, arg, cx).await;
                continue;
            }
            if cmd == "ix-wait" {
                indexview::wait_idle(root, any, cx).await;
                continue;
            }
            if cmd == "ix-open-trace" {
                indexview::open_trace(root, &handle, any, arg, cx).await;
                continue;
            }
            if cmd == "frames" {
                trace_verbs::frames(&handle, any, arg, cx).await;
                continue;
            }
            if cmd == "hold" {
                trace_verbs::hold(handle, any, arg, cx).await;
                continue;
            }
            if cmd == "close-window" {
                // Closes the window as the title bar's button ends up doing,
                // then lets the platform's destroy messages and timers run.
                let _ = cx.update_window(any, |_, window, _| window.remove_window());
                cx.background_executor().timer(Duration::from_millis(300)).await;
                log(line);
                break;
            }
            if cmd == "motion-idle" {
                log(&motion::idle(any, cx).await);
                continue;
            }
            if cmd == "present-measure" {
                log(&motion::present_measure(handle, any, arg, cx).await);
                continue;
            }
            if cmd == "wait" {
                // Time passes with frames drawn, timers (autoscroll) running.
                let until = std::time::Instant::now() + Duration::from_millis(arg.parse().unwrap_or(600));
                while std::time::Instant::now() < until {
                    cx.background_executor().timer(Duration::from_millis(16)).await;
                    cx.update(|cx| draw(any, cx));
                }
                log(line);
                continue;
            }
            if cmd == "resize" {
                let (extent, shot) = arg.split_once(' ').unwrap_or((arg, ""));
                let Some((width, height)) = extent.split_once('x').and_then(|(w, h)| {
                    Some((w.parse::<u32>().ok()?, h.parse::<u32>().ok()?))
                }).filter(|&(w, h)| w > 0 && h > 0) else {
                    log(&format!("{line} → ERROR expected a positive WxH"));
                    continue;
                };
                let target = size(px(width as f32), px(height as f32));
                let before = match cx.update(|cx| cx.update_window(any, |_, window, _| {
                    let before = window.viewport_size();
                    window.resize(target);
                    before
                })) {
                    Ok(before) => before,
                    Err(e) => { log(&format!("{line} → ERROR {e}")); continue; }
                };
                // Windows applies the resize asynchronously. Draw and capture as
                // soon as GPUI sees the new bounds, before yielding to raster jobs.
                let until = std::time::Instant::now() + Duration::from_secs(2);
                loop {
                    let result = cx.update(|cx| {
                        let actual = cx.update_window(any, |_, window, _| window.viewport_size())
                            .map_err(|e| e.to_string())?;
                        if actual == before && actual != target {
                            return Ok(None);
                        }
                        // The platform may constrain the requested size.
                        let extent = format!("viewport {:.1}x{:.1}", f32::from(actual.width), f32::from(actual.height));
                        if shot.is_empty() {
                            draw(any, cx);
                            Ok(Some(extent))
                        } else {
                            capture(any, shot, cx).map(|png| Some(format!("{extent}, shot {png}")))
                        }
                    });
                    match result {
                        Ok(Some(note)) => { log(&format!("{line} → {note}")); break; }
                        Ok(None) if std::time::Instant::now() < until => {}
                        Ok(None) => { log(&format!("{line} → ERROR resize timed out")); break; }
                        Err(e) => { log(&format!("{line} → ERROR {e}")); break; }
                    }
                    cx.background_executor().timer(STEP_INTERVAL).await;
                }
                continue;
            }
            if matches!(
                cmd,
                "tree-dialog-state"
                    | "tree-dialog-press"
                    | "tree-dialog-pick"
                    | "tree-undo-move"
                    | "tree-state"
                    | "tab-state"
                    | "tree-index-repair"
                    | "tree-index-repair-pick"
            ) {
                wait_tree_ops_idle(root, any, cx).await;
            }
            let result = match cx.update(|cx| step(handle, cmd, arg, cx)) {
                Some(result) => result,
                None => match ai_runs::try_step(cmd, arg, cx.background_executor()).await {
                    Some(result) => result.map_err(|error| error.to_string()),
                    None => match media::try_async_step(handle, cmd, arg, cx).await {
                        Some(result) => result,
                        None if cmd == "sleep" => match arg.trim().parse::<u64>() {
                            Ok(ms) => {
                                cx.background_executor().timer(Duration::from_millis(ms)).await;
                                Ok(format!("{ms}ms"))
                            }
                            Err(_) => Err(format!("bad sleep duration {arg:?}")),
                        },
                        #[cfg(windows)]
                        None if cmd == "latency-measure" => {
                            latency::measure(root, handle, any, arg, cx).await
                        }
                        #[cfg(not(windows))]
                        None if cmd == "latency-measure" => Err("latency-measure requires windows".into()),
                        None if cmd == "preview-trigger-trace" => {
                            overlays::preview_trigger_trace(&handle, any, arg, cx).await;
                            Ok("ok".to_string())
                        }
                        None if cmd == "ai-run-wait" => {
                            wait_ai_run(root, any, arg, cx).await
                        }
                        None if cmd == "film-hold" => film::hold(any, arg, cx).await,
                        None if cmd == "record-frames" => {
                            Ok(motion::record_frames(handle, any, arg, cx).await)
                        }
                        None if cmd == "frames-rec" => {
                            frames_rec(&handle, any, arg, cx).await
                        }
                        None if cmd == "breadcrumb-trace" => {
                            crumbscroll::trace(&handle, any, arg, cx).await
                        }
                        None if cmd == "fold-trace" => {
                            motion::fold_trace(&handle, any, arg, cx).await
                        }
                        None if cmd == "tab-strip-trace" => {
                            tabs::tab_strip_trace(&handle, any, arg, cx).await
                        }
                        None if cmd == "find-type-bench" => {
                            find_type_bench(&handle, any, arg, cx).await
                        }
                        None if cmd == "breadcrumb-wait" => {
                            breadcrumb_wait(&handle, any, cx).await
                        }
                        None if cmd == "gif-play-trace" => {
                            gif_play_trace(any, arg, cx).await
                        }
                        None if cmd == "gif-leak-check" => {
                            gif_leak_check(&handle, any, arg, cx).await
                        }
                        None if cmd == "multi-export-done" => {
                            multi_export_done(root, any, cx).await
                        }
                        None if cmd == "multi-export-cancel" => {
                            cx.update(|cx| multi_export_cancel(root, any, cx))
                        }
                        None if cmd == "multi-export-picker-trace" => {
                            multi_export_picker_trace(root, any, arg, cx).await
                        }
                        None if cmd == "hover-task" => {
                            cx.update(|cx| {
                                let n: usize = arg
                                    .trim()
                                    .parse()
                                    .map_err(|_| format!("expected task_index, got {arg:?}"))?;
                                let position = handle
                                    .read(cx)
                                    .map_err(|e| e.to_string())?
                                    .task_hits
                                    .borrow()
                                    .get(n)
                                    .map(|(_, _, b)| b.center())
                                    .ok_or_else(|| format!("task {n} is not on screen"))?;
                                send(
                                    any,
                                    PlatformInput::MouseMove(gpui::MouseMoveEvent {
                                        position,
                                        pressed_button: None,
                                        modifiers: gpui::Modifiers::default(),
                                    }),
                                    cx,
                                )?;
                                draw(any, cx);
                                let owner = handle.entity(cx).map_err(|e| e.to_string())?.entity_id();
                                cx.update_window(any, |_, window, cx| {
                                    let snap = crate::motion::hover_overlay_snapshot(owner, window, cx);
                                    format!(
                                        "pos=({:.1},{:.1}) {snap}",
                                        f32::from(position.x),
                                        f32::from(position.y)
                                    )
                                })
                                .map_err(|e| e.to_string())
                            })
                        }
                        None if cmd == "taskbox-state" => {
                            cx.update(|cx| {
                                let ed_ent = handle.entity(cx).map_err(|e| e.to_string())?.clone();
                                cx.update_window(any, |_, window, cx| {
                                    let ed = ed_ent.read(cx);
                                    let top = ed.list.logical_scroll_top();
                                    let (ctx_open, ctx_sel, ctx_bounds) = match &ed.ctx_menu {
                                        Some(m) => {
                                            let b = m
                                                .bounds
                                                .get()
                                                .map(|b| {
                                                    format!(
                                                        "{:.0},{:.0},{:.0},{:.0}",
                                                        f32::from(b.origin.x),
                                                        f32::from(b.origin.y),
                                                        f32::from(b.size.width),
                                                        f32::from(b.size.height)
                                                    )
                                                })
                                                .unwrap_or_else(|| "none".into());
                                            (true, m.view.read(cx).state().0, b)
                                        }
                                        None => (false, None, "none".into()),
                                    };
                                    let src_focus = ed
                                        .modes
                                        .source
                                        .as_ref()
                                        .is_some_and(|s| s.read(cx).focus.is_focused(window));
                                    let tasks: Vec<String> = ed
                                        .task_hits
                                        .borrow()
                                        .iter()
                                        .enumerate()
                                        .map(|(i, (p, ix, b))| {
                                            format!("{i}:b{}#{ix}@({:.0},{:.0})", p.block, f32::from(b.center().x), f32::from(b.center().y))
                                        })
                                        .collect();
                                    format!(
                                        "scroll_top={}:{:.2} dirty={} mode={} editable={} ctx_open={ctx_open} ctx_sel={ctx_sel:?} ctx_bounds={ctx_bounds} ed_focus={} src_focus={src_focus} tasks=[{}]",
                                        top.item_ix,
                                        f32::from(top.offset_in_item),
                                        ed.is_dirty(),
                                        ed.modes.mode.name(),
                                        ed.editable,
                                        ed.focus.is_focused(window),
                                        tasks.join(","),
                                    )
                                })
                                .map_err(|e| e.to_string())
                            })
                        }
                        None => match frames3_trace::try_async_step(root, handle, any, cmd, arg, cx).await {
                            Some(result) => result,
                            None => match resize_split_trace::try_async_step(root, handle, any, cmd, arg, cx).await {
                                Some(result) => result,
                                None => match frame_trace::try_async_step(root, handle, any, cmd, arg, cx).await {
                                    Some(result) => result,
                                    None => match submenu_present::try_async_step(root, handle, any, cmd, arg, cx).await {
                                        Some(result) => result,
                                        None => match previewchrome::try_async_step(&handle, any, cmd, arg, cx).await {
                                            Some(result) => result,
                                            None => match srcwiring::try_async_step(&handle, cmd, arg, cx).await {
                                                Some(result) => result,
                                                None => Err(format!("unknown step {cmd:?}")),
                                            },
                                        },
                                    },
                                },
                            },
                        },
                    },
                },
            };
            if cmd == "tree-undo-move" {
                wait_tree_ops_idle(root, any, cx).await;
            }
            let result = if cmd == "confirm" && arg == "save" && result.is_ok() {
                wait_tree_ops_idle(root, any, cx).await;
                cx.update(|cx| {
                    root.read(cx)
                        .map_err(|e| e.to_string())
                        .and_then(|s| {
                            if let Some(message) = &s.message {
                                return Err(message.clone());
                            }
                            Ok(format!(
                                "tabs={} active={:?} confirming={}",
                                s.tabs.len(),
                                s.active_path().and_then(|p| p.file_name()),
                                !s.accepting_input()
                            ))
                        })
                })
            } else {
                result
            };
            log(&match result {
                Ok(note) => format!("{line}{}", if note.is_empty() { String::new() } else { format!(" → {note}") }),
                Err(e) => format!("{line} → ERROR {e}"),
            });
            // Let layout settle: measuring, revealing the caret, scrolling.
            let next_is_rec = steps.get(idx + 1).is_some_and(|l| {
                let t = l.trim_start();
                t.starts_with("record-frames")
                    || t.starts_with("fold-trace")
                    || t.starts_with("fold-probe")
                    || t.starts_with("tab-strip-trace")
                    || t.starts_with("present-frames")
            });
            if !next_is_rec {
                for _ in 0..4 {
                    cx.update(|cx| draw(any, cx));
                    cx.background_executor().timer(STEP_INTERVAL).await;
                }
            }
        }
        cx.update(|cx| {
            crate::trace::flush();
            cx.quit();
        });
    })
    .detach();
}

async fn wait_ai_run(
    root: WindowHandle<Shell>,
    any: AnyWindowHandle,
    arg: &str,
    cx: &mut AsyncApp,
) -> Result<String, String> {
    let mut parts = arg.split_whitespace();
    let target = parts.next().filter(|s| !s.is_empty()).unwrap_or("done");
    let timeout_ms: u64 = parts
        .next()
        .and_then(|s| s.parse().ok())
        .unwrap_or(10_000);
    let start = std::time::Instant::now();
    loop {
        let res = cx.update(|cx| {
            root.read(cx)
                .map_err(|e| e.to_string())
                .and_then(|s| crate::aimarks::run_wait_reached(s, target, cx))
        });
        match res {
            Ok(Some(out)) => {
                cx.update(|cx| draw(any, cx));
                return Ok(out);
            }
            Ok(None) if start.elapsed() > Duration::from_millis(timeout_ms) => {
                return Err(format!("ai-run-wait {target:?} timed out after {timeout_ms}ms"));
            }
            Ok(None) => {}
            Err(e) => return Err(e),
        }
        cx.background_executor().timer(STEP_INTERVAL).await;
        cx.update(|cx| draw(any, cx));
    }
}

async fn wait_tree_ops_idle(root: WindowHandle<Shell>, any: AnyWindowHandle, cx: &mut AsyncApp) {
    const MAX_TREE_WAIT_ITERS: usize = 6000;
    for _ in 0..MAX_TREE_WAIT_ITERS {
        let busy = cx.update(|cx| root.read(cx).is_ok_and(|s| s.tree_ops_running()));
        if !busy {
            return;
        }
        cx.background_executor().timer(STEP_INTERVAL).await;
        cx.update(|cx| draw(any, cx));
    }
}

fn draw(any: AnyWindowHandle, cx: &mut App) {
    let _ = cx.update_window(any, |_, window, cx| {
        // A hidden window gets no frame callbacks (`request_animation_frame`),
        // so render everything again each time, as the next frame would.
        // Nor the frame callbacks (`on_next_frame`, which drive smooth
        // scrolling): deliver them as the platform would before a frame.
        window.simulate_next_frame(cx);
        if REFRESH.with(Cell::get) {
            window.refresh();
        }
        let t = crate::trace::begin();
        let token = window.draw(cx);
        token.clear(cx);
        film::after_draw(window);
        crate::trace::end(t, "frame", "");
    });
}

pub(super) fn capture(any: AnyWindowHandle, path: &str, cx: &mut App) -> Result<String, String> {
    draw(any, cx);
    let img = cx.update_window(any, |_, window, _| window.render_to_image())
        .map_err(|e| e.to_string())?.map_err(|e| e.to_string())?;
    let (w, h) = (img.width(), img.height());
    img.save(path).map_err(|e| e.to_string())?;
    Ok(format!("{w}x{h}"))
}

fn send(any: AnyWindowHandle, event: PlatformInput, cx: &mut App) -> Result<String, String> {
    cx.update_window(any, |_, window, cx| {
        window.dispatch_event(event, cx);
    })
    .map_err(|e| e.to_string())?;
    Ok(String::new())
}

type StepHandler = fn(&ActiveWindow, &str, &str, &mut App) -> Option<Result<String, String>>;

const STEP_HANDLERS: &[StepHandler] = &[
    mouse::try_step,
    tabs::try_step,
    editing::try_step,
    overlays::try_step,
    previewchrome::try_step,
    media::try_step,
    tree::try_step,
    crate::libsearch::try_step,
    crate::session::try_step,
    crate::modes::try_step,
    crate::extsync::try_step,
    crate::appshell::try_step,
    roots::try_step,
    editsplit::try_step,
    indexview::try_step,
    serif::try_step,
    splitsync::try_step,
    try_step,
    codetools::try_step,
    exportcrumbs::try_step,
    findsource::try_step,
    crumbscroll::try_step,
    crate::ctxprops::try_step,
    widetables::try_step,
    crate::tabbar_ext::try_step,
    crate::colorpicker::try_step,
    crate::formula::try_step,
    crate::rawdraw::codetoolbar::try_diagram_step,
    crate::linkbox::try_step,
    crate::ctxmenu::try_step,
    crate::tree::try_step,
    crate::editor::toolbar::try_step,
    crate::indexview::try_step,
    resize_split_trace::try_step,
    srcwiring::try_step,
    i18n::try_step,
];

fn step(handle: ActiveWindow, cmd: &str, arg: &str, cx: &mut App) -> Option<Result<String, String>> {
    STEP_HANDLERS
        .iter()
        .find_map(|handler| handler(&handle, cmd, arg, cx))
}

fn try_step(handle: &ActiveWindow, cmd: &str, arg: &str, cx: &mut App) -> Option<Result<String, String>> {
    let any: AnyWindowHandle = (*handle).into();
    try_step!(cmd;
        "trace-reset" => {
            crate::trace::reset();
            Ok(String::new())
        },
        "trace-flush" => {
            crate::trace::flush();
            Ok(String::new())
        },
        "refresh" => {
            REFRESH.with(|r| r.set(arg != "off"));
            Ok(String::new())
        },
        "shot" => capture(any, arg, cx),
        "film" => film::start(arg),
        "film-stop" => film::stop(),
        // block-y first|BLOCK[:LINE] [PNG] [MODE]
        // Switching and capturing in one step samples the first drawn frame.
        "block-y" => trace_verbs::block_y(handle, any, arg, cx),
        "ai-marks-state" | "ai-mark-type" | "ai-mark-assistant" => {
            crate::aimarks::script_step(handle, cmd, arg, cx)
        },
        "nodraw" => {
            let mut notes = Vec::new();
            for sub in arg.split(';') {
                let sub = sub.trim();
                if sub.is_empty() {
                    continue;
                }
                let (sub_cmd, sub_arg) = sub.split_once(' ').unwrap_or((sub, ""));
                let out = match step(*handle, sub_cmd, sub_arg, cx) {
                    Some(res) => res?,
                    None => return Err(format!("unknown step {sub_cmd:?}")),
                };
                if !out.is_empty() {
                    notes.push(out);
                }
            }
            Ok(notes.join(" ; "))
        },
        "bench-op" => trace_verbs::bench_op(handle, any, arg, cx),
        "dock-header-sample" => motion::dock_header_sample(any, arg, cx),
        "proposals-store" | "proposals-seed" | "proposals-wait" | "proposals-state"
        | "proposals-review" | "proposals-look" | "proposals-go" | "proposals-decide"
        | "proposals-menu" => {
            crate::aimarks::script_step(handle, cmd, arg, cx)
        },
        "rail-hover-state" => handle
            .update(cx, |ed, w, _| crate::sectionfold::rail_hover_state(ed, w, arg))
            .map_err(|e| e.to_string()),
        // Updates (desktop_update.rs) against MARKLORE_UPDATE_FEED: the start
        // (settle the last one), the Settings row's button, and its state.
        "update-start" | "update-check" | "update-action" | "update-state" => handle.0.update(cx, |shell, window, cx| {
            match cmd {
                "update-start" => shell.start_updates(cx),
                "update-check" => shell.check_for_update(false, cx),
                "update-action" => shell.update_action(window, cx),
                _ => {}
            }
            shell.desktop.status.update.summary()
        }).map_err(|e| e.to_string()),
        "fonts-state" | "fonts-scan" | "fonts-download" | "fonts-cancel" | "fonts-remove"
        | "fonts-check-render" => {
            fonts::try_step(&handle, cmd, arg, cx)
                .unwrap_or_else(|| Err(format!("unknown font step {cmd:?}")))
        },
        "ai-marks-panel" | "ai-run-start" | "ai-run-stop" | "ai-run-dismiss" => {
            crate::aimarks::script_step(handle, cmd, arg, cx)
        },
        "sel-paint-check" => Ok(handle.read(cx)?.sel_paint_summary()),
        "drag-record" => drag_record_step(handle, arg, cx),
        "panel-scroll-offset" => handle
            .0
            .read(cx)
            .map_err(|e| e.to_string())
            .and_then(|s| s.panel_scroll_offset(arg, cx))
            .map(|y| format!("{y:.2}")),
        "hover-state" => motion::hover_state(&handle, cx),
        "reduce-motion" => motion::set_reduce_motion(arg, cx),
        "fold-probe" => motion::fold_probe(&handle, arg, cx),
        "nav-visible" => motion::nav_visible(&handle, arg, cx),
        "outline-key" => motion::outline_key(&handle, arg, cx),
        "mem-stats" | "mem-assert-private" | "mem-assert-subsystem" => {
            mem::try_step(&handle, cmd, arg, cx)
                .unwrap_or_else(|| Err(format!("unknown mem step {cmd:?}")))
        },
        "proposals-review-dump" => crate::aimarks::script_step(handle, cmd, arg, cx),
        "window-icon" => window_icon_step(),
        "quit-prompt-state" => handle
            .0
            .update(cx, |s, _, cx| s.quit_prompt_debug_state(cx))
            .map_err(|e| e.to_string()),
        "quit-prompt-press" => {
            let label = handle
                .0
                .update(cx, |s, w, cx| s.press_quit_prompt(arg, w, cx))
                .map_err(|e| e.to_string())??;
            Ok(format!("pressed={label} window_open={}", handle.0.read(cx).is_ok()))
        },
        "tray-hide" => handle
            .0
            .update(cx, |s, w, cx| {
                s.hide_to_tray_with_flush(w, cx);
                format!("hidden={}", s.desktop.hidden_in_tray())
            })
            .map_err(|e| e.to_string()),
        "preview-zoom-buttons" => handle
            .0
            .read(cx)
            .map(|s| {
                let items: Vec<String> = s
                    .note_peek()
                    .read(cx)
                    .zoom_buttons_snapshot()
                    .iter()
                    .map(|(id, label, tip, disabled, bounds)| {
                        let sz = bounds.map_or_else(
                            || "none".to_string(),
                            |b| format!("{:.0}x{:.0}", f32::from(b.size.width), f32::from(b.size.height)),
                        );
                        format!("{id}={label:?}(tip={tip:?},disabled={disabled},sz={sz})")
                    })
                    .collect();
                items.join(" ")
            })
            .map_err(|e| e.to_string()),
        "preview-zoom-click" => {
            let target = arg.trim();
            let pos = {
                let shell = handle.0.read(cx).map_err(|e| e.to_string())?;
                let btns = shell.note_peek().read(cx).zoom_buttons_snapshot();
                btns.iter()
                    .find(|(id, _, _, _, _)| *id == target)
                    .and_then(|(_, _, _, _, b)| b.map(|r| r.center()))
                    .ok_or_else(|| format!("zoom button {target:?} not painted"))?
            };
            let modifiers = gpui::Modifiers::default();
            let button = gpui::MouseButton::Left;
            send(
                any,
                PlatformInput::MouseDown(gpui::MouseDownEvent {
                    button,
                    position: pos,
                    modifiers,
                    click_count: 1,
                    first_mouse: false,
                }),
                cx,
            )?;
            send(
                any,
                PlatformInput::MouseUp(gpui::MouseUpEvent {
                    button,
                    position: pos,
                    modifiers,
                    click_count: 1,
                }),
                cx,
            )?;
            draw(any, cx);
            let size_px = handle.0.read(cx).map_err(|e| e.to_string())?.note_peek().read(cx).preview_size();
            Ok(format!("{size_px} px"))
        },
        "breadcrumb-layout" => handle
            .read(cx)
            .map(|ed| {
                let items: Vec<String> = ed
                    .breadcrumb
                    .layout_items
                    .borrow()
                    .iter()
                    .map(|(tag, bounds)| match bounds {
                        Some(b) => format!("{tag}@{:.0}..{:.0}", f32::from(b.origin.x), f32::from(b.right())),
                        None => format!("{tag}@none"),
                    })
                    .collect();
                items.join(" | ")
            })
            .map_err(|e| e.to_string()),
        "settings-focus" => handle
            .0
            .update(cx, |s, window, cx| {
                crate::settings_ui::script_focus_state(s, window, cx)
            })
            .map_err(|e| e.to_string()),
        "settings-focus-order" => handle
            .0
            .read(cx)
            .map(|s| crate::settings_ui::script_focus_order(s))
            .map_err(|e| e.to_string()),
        "prop-focus" => handle
            .update(cx, |ed, window, cx| {
                let target = crate::propcard::PropFocusTarget::parse(arg);
                ed.focus_prop_card(target, window, cx)
                    .map(|t| t.id_str())
                    .unwrap_or_else(|| "none".to_string())
            })
            .map_err(|e| e.to_string()),
        "prop-focus-state" => handle
            .0
            .update(cx, |s, window, cx| {
                s.editor()
                    .ok_or_else(|| "no active note".to_string())
                    .map(|ed| ed.read(cx).prop_focus_debug_state(window))
            })
            .map_err(|e| e.to_string())?,
        "preview-click-prop" => {
            let position = crate::propcard::preview_prop_hit(arg.trim())
                .ok_or_else(|| format!("preview prop target {arg:?} not painted"))?;
            let modifiers = gpui::Modifiers::default();
            send(
                any,
                PlatformInput::MouseDown(gpui::MouseDownEvent {
                    button: gpui::MouseButton::Left,
                    position,
                    modifiers,
                    click_count: 1,
                    first_mouse: false,
                }),
                cx,
            )?;
            send(
                any,
                PlatformInput::MouseUp(gpui::MouseUpEvent {
                    button: gpui::MouseButton::Left,
                    position,
                    modifiers,
                    click_count: 1,
                }),
                cx,
            )
        },
        "bubble-tooltips" => Ok(handle.read(cx)?.bubble_color_tooltips()),
        "export-dialog-answer" => {
            let trimmed = arg.trim();
            let ans = (trimmed != "cancel").then(|| std::path::PathBuf::from(trimmed));
            crate::export_ui::push_script_export_answer(ans);
            Ok(String::new())
        },
        "export-prompt" => handle
            .0
            .update(cx, |s, w, cx| {
                let action = match arg.trim() {
                    "html" => crate::export_ui::ExportAction::Html,
                    "pdf" => crate::export_ui::ExportAction::Pdf,
                    other => return Err(format!("unknown export-prompt format {other:?}")),
                };
                s.export_via_prompt(action, w.scale_factor(), cx);
                Ok(format!("title={:?} ext=.{}", action.dialog_title(), action.extension()))
            })
            .map_err(|e| e.to_string())?,
        "multi-export-prompt" => {
            let (dlg, title, ext) = handle
                .0
                .read(cx)
                .map_err(|e| e.to_string())
                .and_then(|s| {
                    let dlg = s
                        .multi_export_dialog()
                        .ok_or_else(|| "multi-export dialog is closed".to_string())?;
                    let d = dlg.read(cx);
                    Ok((dlg, d.prompt_dialog_title(), d.prompt_extension()))
                })?;
            cx.update_window(any, |_, w, cx| {
                dlg.update(cx, |d, cx| d.prompt_and_start(w, cx));
            })
            .map_err(|e| e.to_string())?;
            Ok(format!("title={title:?} ext=.{ext}"))
        },
        "focus-pane" => handle
            .0
            .update(cx, |shell, window, cx| {
                if shell.search.as_ref().is_some_and(|s| s.input.read(cx).is_focused(window)) {
                    return "search".to_string();
                }
                let Some(ed_entity) = shell.editor() else {
                    return "no-editor".to_string();
                };
                let ed = ed_entity.read(cx);
                if ed.find_input.read(cx).is_focused(window) {
                    "find".to_string()
                } else if ed.find.as_ref().is_some_and(|f| f.replace_input.read(cx).is_focused(window)) {
                    "replace".to_string()
                } else if ed.modes.source.as_ref().is_some_and(|s| s.read(cx).focus.is_focused(window)) {
                    "source".to_string()
                } else if ed.focus.is_focused(window) {
                    "editor".to_string()
                } else {
                    "other".to_string()
                }
            })
            .map_err(|e| e.to_string()),
        "toolbar-form-state" => handle
            .read(cx)
            .map(|ed| ed.toolbar_form_debug_state(cx))
            .map_err(|e| e.to_string()),
        "save-file-direct" => handle
            .0
            .update(cx, |s, _, cx| {
                let Some(ed_entity) = s.editor().cloned() else {
                    return "no-editor".to_string();
                };
                ed_entity.update(cx, |ed, cx| {
                    let res = ed.save_file(cx);
                    let root = ed
                        .library_root
                        .as_ref()
                        .map(|p| p.display().to_string())
                        .unwrap_or_else(|| "none".to_string());
                    format!(
                        "ok={} file={} root={} status={}",
                        res.is_ok(),
                        ed.file.display(),
                        root,
                        ed.status
                    )
                })
            })
            .map_err(|e| e.to_string()),
        "extsync-set-path" => handle
            .0
            .update(cx, |s, _, cx| {
                let raw = std::path::PathBuf::from(arg.trim());
                let to = raw.canonicalize().unwrap_or(raw);
                let Some(ix) = s.active else {
                    return "no-active-tab".to_string();
                };
                s.tabs[ix].path = to.clone();
                let Some(ed_entity) = s.tabs[ix].editor().cloned() else {
                    return "no-editor".to_string();
                };
                ed_entity.update(cx, |ed, cx| {
                    ed.set_file_path(to, cx);
                    let root = ed
                        .library_root
                        .as_ref()
                        .map(|p| p.display().to_string())
                        .unwrap_or_else(|| "none".to_string());
                    format!("file={} root={root}", ed.file.display())
                })
            })
            .map_err(|e| e.to_string()),
        "update-fake-release" => handle
            .0
            .update(cx, |shell, _, cx| {
                let ver = arg.trim();
                shell
                    .desktop
                    .status
                    .update
                    .set_fake_release((!ver.is_empty()).then_some(ver), true);
                cx.notify();
                shell.desktop.status.update.summary()
            })
            .map_err(|e| e.to_string()),
        "remove-root" => {
            let needle = arg.trim();
            handle
                .0
                .update(cx, |s, _, cx| {
                    let target = std::path::Path::new(needle)
                        .canonicalize()
                        .unwrap_or_else(|_| std::path::PathBuf::from(needle));
                    s.remove_library_root(&target, cx);
                    format!("roots={}", s.roots().len())
                })
                .map_err(|e| e.to_string())
        },
        "input-ime" => {
            use gpui::EntityInputHandler as _;

            let field = handle
                .0
                .update(cx, |s, window, cx| {
                    if let Some(search) = &s.search
                        && search.input.read(cx).is_focused(window)
                    {
                        return Some(search.input.clone());
                    }
                    if s.settings_panel.is_some() && s.settings_search.read(cx).is_focused(window) {
                        return Some(s.settings_search.clone());
                    }
                    if s.tree_dialog.is_some() && s.tree_input.read(cx).is_focused(window) {
                        return Some(s.tree_input.clone());
                    }
                    s.editor().and_then(|ed| ed.read(cx).find_focused_input(window, cx))
                })
                .map_err(|e| e.to_string())?
                .ok_or_else(|| "no FindInput is focused".to_string())?;
            let trimmed = arg.trim_start();
            let (op, text) = match trimmed.split_once(char::is_whitespace) {
                Some((op, rest)) => (op, rest),
                None => (trimmed, ""),
            };
            cx.update_window(any, |_, window, cx| {
                field.update(cx, |f, cx| match op {
                    "compose" => {
                        f.replace_and_mark_text_in_range(None, text, None, window, cx);
                        Ok(String::new())
                    }
                    "clear" => {
                        f.replace_and_mark_text_in_range(None, "", None, window, cx);
                        Ok(String::new())
                    }
                    "commit" => {
                        f.replace_text_in_range(None, text, window, cx);
                        Ok(String::new())
                    }
                    "unmark" => {
                        f.unmark_text(window, cx);
                        Ok(String::new())
                    }
                    "state" => Ok(format!(
                        "text={:?} marked={:?} committed={:?}",
                        f.text,
                        f.marked,
                        f.committed_text().as_ref()
                    )),
                    _ => Err(format!("unknown input-ime op {op:?}")),
                })
            })
            .map_err(|e| e.to_string())?
        },
        "reload-file" => handle
            .update(cx, |ed, _window, cx| {
                ed.reload_from_disk(cx);
                format!("reloaded rev={}", ed.doc_rev())
            })
            .map_err(|e| e.to_string()),
        "start-open-keep" => handle
            .0
            .update(cx, |s, w, cx| {
                s.open_files_dialog_with(crate::editor::OpenDisposition::NewTab, w, cx);
                format!(
                    "tabs={} active={:?}",
                    s.tabs.len(),
                    s.active_path().and_then(|p| p.file_name())
                )
            })
            .map_err(|e| e.to_string()),
        "shell-message-state" => handle
            .0
            .read(cx)
            .map(|s| s.message.clone().unwrap_or_default())
            .map_err(|e| e.to_string()),
        "second-instance-test" => {
            let mut parts = arg.split_whitespace();
            let bg = match parts.next() {
                Some("bg") => true,
                Some("fg") => false,
                other => return Err(format!("expected bg|fg, got {other:?}")),
            };
            let paths: Vec<std::path::PathBuf> = parts.map(std::path::PathBuf::from).collect();
            handle
                .0
                .update(cx, |s, w, cx| {
                    s.handle_second_instance(paths, bg, w, cx);
                    format!("hidden={} tabs={}", s.desktop.hidden_in_tray(), s.tabs.len())
                })
                .map_err(|e| e.to_string())
        },
        "tray-icon" => crate::desktop::tray_icon_info(),
        "update-found-toast" => handle
            .0
            .update(cx, |s, _, cx| {
                let ver = arg.trim();
                let msg = crate::desktop::update_found_toast(if ver.is_empty() { "0.8.0" } else { ver });
                s.show_toast(msg.clone(), false, cx);
                msg
            })
            .map_err(|e| e.to_string()),
        "update-ready-restart" => handle
            .0
            .update(cx, |s, window, cx| {
                let ver = arg.trim();
                s.desktop.status.update.ready = Some(if ver.is_empty() { "0.9.9" } else { ver }.into());
                let restarted = s.restart_when_saved(window, cx);
                let toast = s.toast.as_ref().map(|t| t.message.as_str()).unwrap_or("");
                format!("restarted={restarted} toast={toast}")
            })
            .map_err(|e| e.to_string()),
        "open-repair" => handle
            .update(cx, |ed, window, cx| {
                ed.open_repair_dialog(arg.trim().to_string(), window, cx);
                "opened".to_string()
            })
            .map_err(|e| e.to_string()),
        "settings-search-submit" => handle
            .0
            .update(cx, |s, w, cx| {
                s.on_settings_search_submit(w, cx);
                settings_panel_summary(s, cx)
            })
            .map_err(|e| e.to_string()),
        "settings-search-escape" => handle
            .0
            .update(cx, |s, w, cx| {
                s.on_settings_escape(w, cx);
                settings_panel_summary(s, cx)
            })
            .map_err(|e| e.to_string()),
        "settings-panel-state" => handle
            .0
            .read(cx)
            .map(|s| settings_panel_summary(s, cx))
            .map_err(|e| e.to_string()),
        "select-node" => {
            let path = parse_details_path(arg)?;
            handle
                .update(cx, |ed, _, cx| {
                    ed.apply_node_landing_opts(path, false, cx);
                    format!("node={:?}", ed.node_selected())
                })
                .map_err(|e| e.to_string())
        },
        "open-raw-block" => {
            let path = parse_details_path(arg)?;
            handle
                .update(cx, |ed, window, cx| {
                    ed.open_raw_block(path, window, cx);
                    format!("raw={:?}", ed.raw_block_open())
                })
                .map_err(|e| e.to_string())
        },
        "fold-debug-state" => handle
            .read(cx)
            .map(|ed| {
                format!(
                    "caret={:?} node={:?} raw={:?} math={:?}",
                    ed.caret.path,
                    ed.node_selected(),
                    ed.raw_block_open(),
                    ed.math_edit.open
                )
            })
            .map_err(|e| e.to_string()),
        "start-focus" => handle
            .0
            .read(cx)
            .map(|s| s.start_contents.read(cx).script_focus())
            .map_err(|e| e.to_string()),
        "ix-focus" => handle
            .read(cx)
            .map(|ed| {
                let Some(ix) = &ed.index_view else {
                    return "not an index view".to_string();
                };
                format!(
                    "focus={:?} action={:?} relocate={:?} caret=({:?},{})",
                    ix.focused_ix_id,
                    ix.focused_action,
                    ix.relocate.as_ref().map(|m| (m.loading, m.selected, m.choices.len())),
                    ed.caret.path,
                    ed.caret.at,
                )
            })
            .map_err(|e| e.to_string()),
        "ix-compose" => {
            use gpui::EntityInputHandler as _;
            let any: AnyWindowHandle = (*handle).into();
            let ed_ent = handle.read(cx)?;
            let _ = ed_ent;
            let ent = cx.update_window(any, |_, _, cx| handle.entity(cx).cloned())
                .map_err(|e| e.to_string())??;
            cx.update_window(any, |_, window, cx| {
                ent.update(cx, |ed, cx| {
                    ed.replace_and_mark_text_in_range(None, arg, None, window, cx);
                    format!(
                        "text={:?} caret={} marked={:?}",
                        ed.doc.flat(&ed.caret.path).map(|f| f.text).unwrap_or_default(),
                        ed.caret.at,
                        ed.marked
                    )
                })
            })
            .map_err(|e| e.to_string())
        },
        "multi-export-plan-state" => handle
            .0
            .read(cx)
            .map_err(|e| e.to_string())
            .map(|s| match s.multi_export_dialog() {
                Some(dlg) => {
                    let d = dlg.read(cx);
                    format!(
                        "planning={} notes={} unlisted={}",
                        d.is_planning(),
                        d.plan.note_count,
                        d.plan.unlisted_count
                    )
                }
                None => "closed".to_string(),
            }),
        "multi-export-kbd-state" => handle
            .0
            .read(cx)
            .map_err(|e| e.to_string())
            .map(|s| match s.multi_export_dialog() {
                Some(dlg) => {
                    let d = dlg.read(cx);
                    let focus = d.kb_focus.map_or("none", |f| f.as_str());
                    let fmt = d.format.as_str();
                    let dd = d.open_dropdown.map_or("none", |k| k.as_str());
                    format!(
                        "focus={focus} dropdown={dd} highlight={} format={fmt} single={} subfolders={} unlisted={} page_breaks={} toc={} folds={} pdf_expand={} single_file={} advanced={} theme={} paper={} planning={} running={}",
                        d.dropdown_highlight,
                        d.is_single(),
                        d.include_subfolders,
                        d.include_unlisted,
                        d.page_breaks,
                        d.include_toc,
                        d.interactive_folds,
                        d.pdf_expand_folds,
                        d.single_file,
                        d.advanced_open,
                        d.theme_pref.as_str(),
                        d.paper_size.css_value(),
                        d.is_planning(),
                        d.is_running()
                    )
                }
                None => "closed".to_string(),
            }),
        "peek-state" => handle
            .0
            .read(cx)
            .map(|s| s.note_peek().read(cx).peek_debug_state())
            .map_err(|e| e.to_string()),
        "peek-pin" => handle
            .0
            .update(cx, |s, w, cx| {
                let pinned = s.note_peek().clone().update(cx, |pk, cx| pk.toggle_pin(Some(w), cx));
                format!("pinned={pinned}")
            })
            .map_err(|e| e.to_string()),
        "peek-step" => {
            let delta: isize = match arg.trim() {
                "prev" | "-1" => -1,
                "next" | "1" => 1,
                other => return Err(format!("expected prev|next, got {other:?}")),
            };
            let ok = handle
                .0
                .update(cx, |s, w, cx| {
                    s.note_peek().clone().update(cx, |pk, cx| pk.step_item(delta, w, cx))
                })
                .map_err(|e| e.to_string())?;
            draw(any, cx);
            let state = handle
                .0
                .read(cx)
                .map(|s| s.note_peek().read(cx).peek_debug_state())
                .map_err(|e| e.to_string())?;
            Ok(format!("stepped={ok} {state}"))
        },
        "peek-reset-count" => handle
            .0
            .update(cx, |s, _, cx| {
                s.note_peek().clone().update(cx, |pk, _| pk.reset_load_count());
                "ok".to_string()
            })
            .map_err(|e| e.to_string()),
        "peek-hover-search" => {
            let (row_s, ctrl) = match arg.trim().strip_suffix(" ctrl") {
                Some(rest) => (rest.trim(), true),
                None => (arg.trim(), false),
            };
            let row: usize = row_s.parse().map_err(|_| format!("bad search row {arg:?}"))?;
            let position = {
                let s = handle.0.read(cx).map_err(|e| e.to_string())?;
                s.search_row_bounds(row)
                    .map(|b| b.center())
                    .ok_or_else(|| format!("search row {row} not painted"))?
            };
            let modifiers = gpui::Modifiers {
                control: ctrl,
                ..Default::default()
            };
            send(
                any,
                PlatformInput::MouseMove(gpui::MouseMoveEvent {
                    position,
                    pressed_button: None,
                    modifiers,
                }),
                cx,
            )?;
            Ok(format!("row={row} ctrl={ctrl}"))
        },
        "peek-click-search-btn" => {
            let row: usize = arg
                .trim()
                .parse()
                .map_err(|_| format!("bad search row {arg:?}"))?;
            let position = {
                let s = handle.0.read(cx).map_err(|e| e.to_string())?;
                s.search_peek_btn_bounds(row)
                    .map(|b| b.center())
                    .ok_or_else(|| format!("search peek button for row {row} not painted"))?
            };
            let modifiers = gpui::Modifiers::default();
            let button = gpui::MouseButton::Left;
            send(
                any,
                PlatformInput::MouseDown(gpui::MouseDownEvent {
                    button,
                    position,
                    modifiers,
                    click_count: 1,
                    first_mouse: false,
                }),
                cx,
            )?;
            send(
                any,
                PlatformInput::MouseUp(gpui::MouseUpEvent {
                    button,
                    position,
                    modifiers,
                    click_count: 1,
                }),
                cx,
            )?;
            draw(any, cx);
            handle
                .0
                .read(cx)
                .map(|s| s.note_peek().read(cx).peek_debug_state())
                .map_err(|e| e.to_string())
        },
        "backlinks-card-state" => handle
            .0
            .update(cx, |s, w, cx| {
                let Some(ed) = s.editor() else {
                    return "no-editor".to_string();
                };
                let e = ed.read(cx);
                let Some(card) = &e.backlinks.card else {
                    return "closed".to_string();
                };
                let total = e
                    .backlinks
                    .target_for_block(card.block_ix)
                    .map_or(0, |t| t.count);
                format!(
                    "open(block={},pinned={},focused={},selected={:?},shown={},total={})",
                    card.block_ix,
                    card.pinned,
                    card.focus.is_focused(w),
                    card.selected.map(|i| i + 1),
                    card.shown,
                    total
                )
            })
            .map_err(|e| e.to_string()),
        "peek-hover-backlink" => {
            let (entry_s, ctrl) = match arg.trim().strip_suffix(" ctrl") {
                Some(rest) => (rest.trim(), true),
                None => (arg.trim(), false),
            };
            let entry_1based: usize = entry_s
                .parse()
                .map_err(|_| format!("bad backlink entry {arg:?}"))?;
            let ix = entry_1based
                .checked_sub(1)
                .ok_or_else(|| format!("bad 1-based backlink entry {arg:?}"))?;
            let position = {
                let s = handle.0.read(cx).map_err(|e| e.to_string())?;
                let ed = s.editor().ok_or("no active editor")?;
                let card = ed.read(cx).backlinks.card.as_ref().ok_or("backlinks card closed")?;
                card.row_bounds
                    .borrow()
                    .get(&ix)
                    .map(|b| b.center())
                    .ok_or_else(|| format!("backlink entry {entry_1based} not painted"))?
            };
            let modifiers = gpui::Modifiers {
                control: ctrl,
                ..Default::default()
            };
            send(
                any,
                PlatformInput::MouseMove(gpui::MouseMoveEvent {
                    position,
                    pressed_button: None,
                    modifiers,
                }),
                cx,
            )?;
            Ok(format!("entry={entry_1based} ctrl={ctrl}"))
        },
        "peek-hover-peek-card" => {
            let position = {
                let s = handle.0.read(cx).map_err(|e| e.to_string())?;
                s.note_peek()
                    .read(cx)
                    .card_bounds()
                    .map(|b| b.center())
                    .ok_or("peek card not painted")?
            };
            send(
                any,
                PlatformInput::MouseMove(gpui::MouseMoveEvent {
                    position,
                    pressed_button: None,
                    modifiers: gpui::Modifiers::default(),
                }),
                cx,
            )?;
            Ok("ok".to_string())
        },
        "peek-click-backlink-btn" => {
            let entry_1based: usize = arg
                .trim()
                .parse()
                .map_err(|_| format!("bad backlink entry {arg:?}"))?;
            let ix = entry_1based
                .checked_sub(1)
                .ok_or_else(|| format!("bad 1-based backlink entry {arg:?}"))?;
            let position = {
                let s = handle.0.read(cx).map_err(|e| e.to_string())?;
                let ed = s.editor().ok_or("no active editor")?;
                let card = ed.read(cx).backlinks.card.as_ref().ok_or("backlinks card closed")?;
                card.peek_btn_bounds
                    .borrow()
                    .get(&ix)
                    .map(|b| b.center())
                    .ok_or_else(|| format!("backlink peek button {entry_1based} not painted"))?
            };
            let modifiers = gpui::Modifiers::default();
            let button = gpui::MouseButton::Left;
            send(
                any,
                PlatformInput::MouseDown(gpui::MouseDownEvent {
                    button,
                    position,
                    modifiers,
                    click_count: 1,
                    first_mouse: false,
                }),
                cx,
            )?;
            send(
                any,
                PlatformInput::MouseUp(gpui::MouseUpEvent {
                    button,
                    position,
                    modifiers,
                    click_count: 1,
                }),
                cx,
            )?;
            draw(any, cx);
            handle
                .0
                .read(cx)
                .map(|s| s.note_peek().read(cx).peek_debug_state())
                .map_err(|e| e.to_string())
        },
        "image-box-state" => handle
            .0
            .update(cx, |s, window, cx| {
                let ed = s.editor().ok_or_else(|| "no active note".to_string())?;
                Ok::<_, String>(ed.read(cx).image_box_script_state(window, cx))
            })
            .map_err(|e| e.to_string())?,
        "image-box-input" => {
            let (which, value) = arg
                .split_once(' ')
                .ok_or_else(|| format!("expected <src|alt> <text>, got {arg:?}"))?;
            let (field, focus) = handle
                .update(cx, |ed, _, cx| ed.image_box_script_field(which, cx))
                .map_err(|e| e.to_string())??;
            cx.update_window(any, |_, window, cx| {
                window.focus(&focus, cx);
                field.update(cx, |inp, cx| {
                    use gpui::EntityInputHandler as _;
                    inp.select_all_text(cx);
                    inp.replace_text_in_range(None, value, window, cx);
                });
            })
            .map_err(|e| e.to_string())?;
            draw(any, cx);
            Ok(String::new())
        },
        "image-box-remove" => {
            let pos = handle
                .read(cx)?
                .image_box_remove_center()
                .ok_or("image remove button not painted")?;
            let modifiers = gpui::Modifiers::default();
            let button = gpui::MouseButton::Left;
            send(
                any,
                PlatformInput::MouseDown(gpui::MouseDownEvent {
                    button,
                    position: pos,
                    modifiers,
                    click_count: 1,
                    first_mouse: false,
                }),
                cx,
            )?;
            send(
                any,
                PlatformInput::MouseUp(gpui::MouseUpEvent {
                    button,
                    position: pos,
                    modifiers,
                    click_count: 1,
                }),
                cx,
            )?;
            draw(any, cx);
            Ok(String::new())
        },
        "paste-image-file" => {
            let bytes = std::fs::read(arg.trim()).map_err(|e| e.to_string())?;
            let img = gpui::Image::from_bytes(gpui::ImageFormat::Png, bytes);
            handle
                .update(cx, |ed, _, cx| {
                    ed.insert_clipboard_image(&img, cx);
                    format!(
                        "busy={} pending={} status={:?}",
                        ed.img_insert.busy,
                        ed.img_insert.pending_count(),
                        ed.img_insert.status_text()
                    )
                })
                .map_err(|e| e.to_string())
        },
        "drop-image-files" => {
            let paths: Vec<std::path::PathBuf> = arg
                .split('|')
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(std::path::PathBuf::from)
                .collect();
            handle
                .update(cx, |ed, _, cx| {
                    ed.insert_image_paths(&paths, cx);
                    format!(
                        "busy={} pending={} status={:?}",
                        ed.img_insert.busy,
                        ed.img_insert.pending_count(),
                        ed.img_insert.status_text()
                    )
                })
                .map_err(|e| e.to_string())
        },
        "image-insert-state" => handle
            .read(cx)
            .map(|ed| {
                    format!(
                        "busy={} pending={} status={:?} toast={:?}",
                        ed.img_insert.busy,
                        ed.img_insert.pending_count(),
                        ed.img_insert.status_text(),
                        ed.img_insert.toast
                    )
                })
                .map_err(|e| e.to_string()),
        "breadcrumb-resolve-async" => handle
            .update(cx, |ed, _, cx| {
                let trimmed = arg.trim();
                if !trimmed.is_empty() {
                    ed.file = std::path::PathBuf::from(trimmed);
                }
                let t = crate::trace::begin();
                let t0 = std::time::Instant::now();
                ed.schedule_breadcrumb_resolve(cx);
                let ui_ms = t0.elapsed().as_secs_f64() * 1000.0;
                crate::trace::end(t, "settle", "breadcrumb-resolve");
                if crate::trace::enabled() {
                    crate::trace::log_line(format!(
                        "TRACE breadcrumb_resolve_ui ui_ms={ui_ms:.3} gen={} resolving={}",
                        ed.breadcrumb.resolve_gen,
                        ed.breadcrumb.resolving
                    ));
                }
                let segs = ed.breadcrumb.data.as_ref().map_or(0, |d| d.segments.len());
                format!(
                    "ui_ms={ui_ms:.3} gen={} resolving={} segs={segs}",
                    ed.breadcrumb.resolve_gen,
                    ed.breadcrumb.resolving
                )
            })
            .map_err(|e| e.to_string()),
        "breadcrumb-invalidate" => {
            let trimmed = arg.trim();
            if trimmed.is_empty() || trimmed == "all" {
                crate::breadcrumb::invalidate_breadcrumb_cache(None);
            } else {
                let paths = vec![std::path::PathBuf::from(trimmed)];
                crate::breadcrumb::invalidate_breadcrumb_cache(Some(&paths));
            }
            Ok(format!("cached={}", crate::breadcrumb::shared_cache().cached_folder_count()))
        },
        "breadcrumb-seg-focus" => {
            let seg_ix: usize = arg
                .trim()
                .parse()
                .map_err(|_| format!("bad seg index {arg:?}"))?;
            handle
                .update(cx, |ed, window, cx| {
                    let len = ed.breadcrumb.data.as_ref().map_or(0, |d| d.segments.len());
                    if seg_ix >= len {
                        return Err(format!("breadcrumb segment {seg_ix} out of range (len={len})"));
                    }
                    ed.focus_breadcrumb_segment(seg_ix, window, cx);
                    Ok(format!("seg_focused={seg_ix}"))
                })
                .map_err(|e| e.to_string())?
        },
        "breadcrumb-kbd-state" => handle
            .update(cx, |ed, window, cx| {
                let seg = ed.breadcrumb.focused_seg(window);
                let sep = ed.breadcrumb.focused_sep(window);
                let menu = ed.breadcrumb.is_menu_focused(window);
                let note = ed.focus.is_focused(window)
                    || ed
                        .modes
                        .source
                        .as_ref()
                        .is_some_and(|s| s.read(cx).focus.is_focused(window));
                let segs = ed.breadcrumb.data.as_ref().map_or(0, |d| d.segments.len());
                format!("seg={seg:?} sep={sep:?} menu={menu} note={note} segs={segs}")
            })
            .map_err(|e| e.to_string()),
        "outline-focus" => {
            let target = arg.trim();
            handle
                .0
                .update(cx, |s, window, cx| {
                    let ov = s.outline_view.clone();
                    match target {
                        "list" => {
                            let fh = ov.update(cx, |v, cx| {
                                v.focus_list_for_script(cx)
                            });
                            window.focus(&fh, cx);
                            window.refresh();
                            Ok("focused=list".to_string())
                        }
                        "expand" | "collapse" => {
                            let fh = ov.read(cx).fold_focus_handle(target == "expand", cx);
                            window.focus(&fh, cx);
                            window.refresh();
                            Ok(format!("focused={target}"))
                        }
                        _ => Err(format!("expected list|expand|collapse, got {target:?}")),
                    }
                })
                .map_err(|e| e.to_string())?
        },
        "outline-kbd-state" => handle
            .0
            .update(cx, |s, window, cx| {
                let ov = s.outline_view.read(cx);
                let fold_st = crate::sectionfold::outline_fold_state();
                let list_focused = ov.list_focus_handle(cx).is_focused(window);
                let expand_focused = ov.fold_focus_handle(true, cx).is_focused(window);
                let collapse_focused = ov.fold_focus_handle(false, cx).is_focused(window);
                format!(
                    "list_focused={list_focused} expand_focused={expand_focused} collapse_focused={collapse_focused} focused_row={:?} active={:?} scroll_y={:.1} count={} can_expand={} can_collapse={}",
                    ov.focused_row(),
                    ov.active_index(),
                    ov.scroll_offset_y(),
                    ov.items().len(),
                    fold_st.can_expand,
                    fold_st.can_collapse
                )
            })
            .map_err(|e| e.to_string()),
        "request-quit" => handle
            .0
            .update(cx, |s, w, cx| {
                let close = s.request_window_close(w, cx);
                if close {
                    w.remove_window();
                }
                format!(
                    "close={close} quit_prompt={}",
                    s.disk.quit_prompt.is_some()
                )
            })
            .map_err(|e| e.to_string()),
        "dialog-focus-state" => handle
            .0
            .update(cx, |s, _, cx| {
                if let Some(prompt) = s.disk.quit_prompt.clone() {
                    let dlg = s.build_quit_dialog(&prompt, cx);
                    let ix = s.dialog_focus.focused_button_index(dlg.default_ix, dlg.buttons.len());
                    let label = ix.and_then(|i| dlg.buttons.get(i)).map(|b| b.label.as_ref()).unwrap_or("-");
                    format!("kind=quit focus={ix:?} label={label:?}")
                } else if s.pending.is_some() {
                    let labels = ["取消", "放弃修改", "保存"];
                    let ix = s.dialog_focus.focused_button_index(2, labels.len());
                    let label = ix.and_then(|i| labels.get(i)).copied().unwrap_or("-");
                    format!("kind=discard focus={ix:?} label={label:?}")
                } else if let Some(dlg) = &s.tree_dialog {
                    match dlg {
                        crate::treedialogs::TreeDialog::ConfirmTrash { .. } => {
                            let labels = if cfg!(target_os = "macos") {
                                ["取消", "移到废纸篓"]
                            } else {
                                ["取消", "移到回收站"]
                            };
                            let ix = s.tree_dialog_focus.focused_button_index(0, labels.len());
                            let label = ix.and_then(|i| labels.get(i)).copied().unwrap_or("-");
                            format!("kind=trash focus={ix:?} label={label:?}")
                        }
                        crate::treedialogs::TreeDialog::AskCreateIndex { .. } => {
                            let labels = ["取消", "建立 _目录.md"];
                            let ix = s.tree_dialog_focus.focused_button_index(1, labels.len());
                            let label = ix.and_then(|i| labels.get(i)).copied().unwrap_or("-");
                            format!("kind=create-index focus={ix:?} label={label:?}")
                        }
                        crate::treedialogs::TreeDialog::PickFolder { kb_focus, .. } => {
                            format!(
                                "kind=pick-folder focus={} marked={:?}",
                                kb_focus.label(),
                                s.tree_input.read(cx).marked
                            )
                        }
                        crate::treedialogs::TreeDialog::AskLinks { kb_focus, .. } => {
                            format!("kind=ask-links focus={}", kb_focus.label())
                        }
                        crate::treedialogs::TreeDialog::AskUnify { kb_focus, .. } => {
                            format!("kind=ask-unify focus={}", kb_focus.label())
                        }
                        crate::treedialogs::TreeDialog::PickIndexIssue { kb_focus, .. } => {
                            format!("kind=pick-index-issue focus={}", kb_focus.label())
                        }
                        crate::treedialogs::TreeDialog::AskIndexRepair { kb_focus, .. } => {
                            format!("kind=ask-index-repair focus={}", kb_focus.label())
                        }
                        _ => "kind=tree-other".to_string(),
                    }
                } else if let Some(ed) = s.editor() {
                    let e = ed.read(cx);
                    if let Some(dlg) = &e.modal_dialog {
                        let ix = e.dialog_focus.focused_button_index(dlg.default_ix, dlg.buttons.len());
                        let label = ix.and_then(|i| dlg.buttons.get(i)).map(|b| b.label.as_ref()).unwrap_or("-");
                        format!("kind=editor title={:?} focus={ix:?} label={label:?}", dlg.title.as_ref())
                    } else {
                        "closed".to_string()
                    }
                } else {
                    "closed".to_string()
                }
            })
            .map_err(|e| e.to_string()),
        "tree-input-compose" => handle
            .0
            .update(cx, |s, window, cx| {
                use gpui::EntityInputHandler as _;
                s.tree_input.update(cx, |f, cx| {
                    f.replace_and_mark_text_in_range(None, arg, None, window, cx);
                    format!("text={:?} marked={:?}", f.text, f.marked)
                })
            })
            .map_err(|e| e.to_string()),
        "tree-menu-probe-state" => handle
            .0
            .read(cx)
            .map(|s| match &s.tree_menu {
                Some(m) => format!(
                    "open pending={} heading={:?} mismatch={} missing={} subpages={}",
                    m.probe_pending,
                    m.target.heading,
                    m.target.mismatch,
                    m.target.missing_count,
                    m.target.has_subpages
                ),
                None => "closed".to_string(),
            })
            .map_err(|e| e.to_string()),
        "open-dialog-guard-test" => {
            #[cfg(windows)]
            {
                crate::open_dialog::test_open_dialog_reentrancy_guard()?;
                Ok("ok".to_string())
            }
            #[cfg(not(windows))]
            {
                Ok("skipped (non-windows)".to_string())
            }
        },
        "source-click" => {
            let any: AnyWindowHandle = (*handle).into();
            let pos = {
                let ed = handle.read(cx)?;
                let src = ed.modes.source.as_ref().ok_or("no SourceView")?.read(cx);
                let at = if arg.trim().is_empty() {
                    src.buf.head
                } else {
                    src.buf
                        .text
                        .find(arg)
                        .ok_or_else(|| format!("source text {arg:?} not found"))?
                };
                src.point_for_offset(at)
                    .ok_or("source target offset not painted")?
            };
            let modifiers = gpui::Modifiers::default();
            send(
                any,
                PlatformInput::MouseDown(gpui::MouseDownEvent {
                    button: gpui::MouseButton::Left,
                    position: pos,
                    modifiers,
                    click_count: 1,
                    first_mouse: false,
                }),
                cx,
            )?;
            send(
                any,
                PlatformInput::MouseUp(gpui::MouseUpEvent {
                    button: gpui::MouseButton::Left,
                    position: pos,
                    modifiers,
                    click_count: 1,
                }),
                cx,
            )?;
            Ok(format!("at {:.0},{:.0}", f32::from(pos.x), f32::from(pos.y)))
        },
        "source-type-bench" => {
            use gpui::EntityInputHandler as _;

            let count: usize = arg.trim().parse().ok().filter(|&n| n > 0).unwrap_or(20);
            let src = handle
                .read(cx)?
                .modes
                .source
                .clone()
                .ok_or_else(|| "no SourceView".to_string())?;
            let any: AnyWindowHandle = (*handle).into();
            let mut times_us = Vec::with_capacity(count);
            for _ in 0..count {
                let t0 = std::time::Instant::now();
                cx.update_window(any, |_, window, cx| {
                    src.update(cx, |s, cx| {
                        s.replace_text_in_range(None, "a", window, cx);
                    });
                })
                .map_err(|e| e.to_string())?;
                draw(any, cx);
                times_us.push(t0.elapsed().as_micros() as u64);
            }
            let total_us: u128 = times_us.iter().map(|&t| t as u128).sum();
            times_us.sort_unstable();
            let avg_ms = (total_us as f64 / times_us.len() as f64) / 1000.0;
            let p95_ms = times_us[(times_us.len() * 95 / 100).min(times_us.len() - 1)] as f64 / 1000.0;
            let max_ms = *times_us.last().unwrap_or(&0) as f64 / 1000.0;
            let total_ms = total_us as f64 / 1000.0;
            Ok(format!(
                "n={} avg={avg_ms:.2}ms p95={p95_ms:.2}ms max={max_ms:.2}ms total={total_ms:.2}ms",
                times_us.len()
            ))
        },
        "find-focus-state" => {
            let any: AnyWindowHandle = (*handle).into();
            let ed = handle
                .0
                .read(cx)
                .map_err(|e| e.to_string())?
                .editor()
                .cloned()
                .ok_or_else(|| "no active note".to_string())?;
            cx.update_window(any, |_, window, cx| {
                let e = ed.read(cx);
                match &e.find {
                    None => "closed".to_string(),
                    Some(f) => {
                        let focused = if e.find_input.read(cx).is_focused(window) {
                            "query"
                        } else if e.find_replace_open() && f.replace_input.read(cx).is_focused(window) {
                            "replace"
                        } else if f.bar_focus.is_focused(window) {
                            f.focused_control.map(|c| c.name()).unwrap_or("bar")
                        } else {
                            "outside"
                        };
                        format!(
                            "focused={focused} replace_open={} case={} word={} regex={} cur={:?}/{}",
                            e.find_replace_open(),
                            f.case_sensitive,
                            f.whole_word,
                            f.regex,
                            f.current.map(|i| i + 1),
                            f.count(),
                        )
                    }
                }
            })
            .map_err(|e| e.to_string())
        },
        "find-input-click" => {
            let any: AnyWindowHandle = (*handle).into();
            let bounds = handle
                .read(cx)?
                .find_input
                .read(cx)
                .bounds_for_script()
                .ok_or("find_input not painted")?;
            let pos = bounds.center();
            let modifiers = gpui::Modifiers::default();
            send(
                any,
                PlatformInput::MouseDown(gpui::MouseDownEvent {
                    button: gpui::MouseButton::Left,
                    position: pos,
                    modifiers,
                    click_count: 1,
                    first_mouse: false,
                }),
                cx,
            )?;
            send(
                any,
                PlatformInput::MouseUp(gpui::MouseUpEvent {
                    button: gpui::MouseButton::Left,
                    position: pos,
                    modifiers,
                    click_count: 1,
                }),
                cx,
            )?;
            Ok(format!("at {:.0},{:.0}", f32::from(pos.x), f32::from(pos.y)))
        },
        "gif-state" => gif_state_summary(handle, any, cx),
        "showcase-open" => handle
            .0
            .update(cx, |s, w, cx| {
                if s.showcase().is_busy() {
                    return "busy".to_string();
                }
                s.open_showcase(w, cx);
                "started".to_string()
            })
            .map_err(|e| e.to_string()),
        "showcase-state" => handle
            .0
            .update(cx, |s, _, cx| {
                let busy = s.showcase().is_busy();
                let weak = cx.weak_entity();
                let dialog = s.showcase().prompt.as_ref().map_or_else(
                    || "closed".to_string(),
                    |p| crate::showcase::build_conflict_dialog(p, weak).debug_state(),
                );
                let roots: Vec<String> = s
                    .roots()
                    .iter()
                    .filter_map(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()))
                    .collect();
                let active = s
                    .active_path()
                    .and_then(|p| p.file_name())
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_else(|| "-".into());
                let toast = s.toast.as_ref().map(|t| t.message.as_str()).unwrap_or("");
                format!(
                    "busy={busy} dialog={dialog} roots=[{}] active={active} toast={toast:?}",
                    roots.join(",")
                )
            })
            .map_err(|e| e.to_string()),
        "showcase-dialog-press" => handle
            .0
            .update(cx, |s, w, cx| {
                let Some(prompt) = s.showcase().prompt.as_ref() else {
                    return Err("showcase dialog is closed".to_string());
                };
                let dlg = crate::showcase::build_conflict_dialog(prompt, cx.weak_entity());
                let needle = arg.trim();
                let lower = needle.to_ascii_lowercase();
                let ix = dlg
                    .find_button(needle)
                    .or_else(|| match lower.as_str() {
                        "existing" | "open-existing" => Some(1),
                        "copy" | "new-copy" => Some(2),
                        _ => None,
                    })
                    .ok_or_else(|| format!("button {arg:?} not found in showcase dialog"))?;
                let label = dlg.buttons[ix].label.to_string();
                let choice = match ix {
                    0 => crate::showcase::ShowcaseChoice::Cancel,
                    1 => crate::showcase::ShowcaseChoice::OpenExisting,
                    2 => crate::showcase::ShowcaseChoice::NewCopy,
                    _ => return Err("unexpected showcase button index".to_string()),
                };
                s.answer_showcase_prompt(choice, w, cx);
                Ok(format!("pressed={label}"))
            })
            .map_err(|e| e.to_string())?,
        "showcase-set-source" => handle
            .0
            .update(cx, |s, _, _| {
                let trimmed = arg.trim();
                if trimmed == "reset" {
                    s.showcase_mut().test_source = None;
                    Ok("reset".to_string())
                } else if let Some(dir) = trimmed.strip_prefix("portable ") {
                    s.showcase_mut().test_source = Some((
                        marklore_core::showcase::ShowcaseDataSource::Portable,
                        Some(std::path::PathBuf::from(dir.trim())),
                    ));
                    Ok("portable".to_string())
                } else {
                    Err(format!("expected 'portable <dir>' or 'reset', got {arg:?}"))
                }
            })
            .map_err(|e| e.to_string())?,
        "linkpicker-ime-state" => handle.read(cx).map(|ed| ed.link_picker_ime_debug(cx)).map_err(|e| e.to_string()),
        "linkpicker-commit" => handle.update(cx, |ed, window, cx| ed.commit_link_input_composition(window, cx)).map_err(|e| e.to_string()),
        "repair-focus-state" => handle.update(cx, |ed, window, cx| ed.repair_dialog_focus_debug(window, cx)).map_err(|e| e.to_string()),
        "window-bounds-state" => {
            let any: AnyWindowHandle = (*handle).into();
            cx.update_window(any, |_, w, _| {
                let vp = w.viewport_size();
                let wb = w.window_bounds();
                let (b, max) = match wb {
                    gpui::WindowBounds::Windowed(b) => (b, false),
                    gpui::WindowBounds::Maximized(b) => (b, true),
                    gpui::WindowBounds::Fullscreen(b) => (b, false),
                };
                format!(
                    "vp={:.0}x{:.0} bounds={:.0},{:.0},{:.0}x{:.0} max={} saved={:?}",
                    f32::from(vp.width),
                    f32::from(vp.height),
                    f32::from(b.origin.x),
                    f32::from(b.origin.y),
                    f32::from(b.size.width),
                    f32::from(b.size.height),
                    max,
                    crate::settings::current().window_bounds.map(|s| s.serialize()),
                )
            })
            .map_err(|e| e.to_string())
        },
        "tab-preview-bounds" => handle
            .0
            .read(cx)
            .map(|s| {
                format!(
                    "shown={} has_page={} bounds={}",
                    s.tab_ext.preview_shown.get().is_some(),
                    s.tab_ext.preview_has_page.get(),
                    s.tab_ext.preview_bounds.get().is_some(),
                )
            })
            .map_err(|e| e.to_string()),
        "middle-click-tab" => {
            let ix: usize = arg.trim().parse().map_err(|_| format!("bad tab index {arg:?}"))?;
            let pos = {
                let s = handle.0.read(cx).map_err(|e| e.to_string())?;
                let id = s.tabs.get(ix.wrapping_sub(1)).ok_or_else(|| format!("no tab {ix}"))?.id;
                s.tab_bounds_of(id).ok_or_else(|| format!("tab {ix} not painted"))?.center()
            };
            mouse::MOUSE.with(|m| m.set(pos));
            send(
                any,
                PlatformInput::MouseDown(gpui::MouseDownEvent {
                    button: gpui::MouseButton::Middle,
                    position: pos,
                    modifiers: gpui::Modifiers::default(),
                    click_count: 1,
                    first_mouse: false,
                }),
                cx,
            )?;
            send(
                any,
                PlatformInput::MouseUp(gpui::MouseUpEvent {
                    button: gpui::MouseButton::Middle,
                    position: pos,
                    modifiers: gpui::Modifiers::default(),
                    click_count: 1,
                }),
                cx,
            )
        },
        "focus-state" => handle
            .0
            .update(cx, |s, w, cx| {
                if s.tree.as_ref().is_some_and(|t| t.focus.is_focused(w)) {
                    return "tree".to_string();
                }
                if s.tree.as_ref().is_some_and(|t| t.resize_focus.is_focused(w)) {
                    return "library-resize".to_string();
                }
                if s.split_drag.divider_focus.is_focused(w) {
                    return "split-divider".to_string();
                }
                let ov = s.outline_view.read(cx);
                if ov.list_focus_handle(cx).is_focused(w) {
                    return "outline-list".to_string();
                }
                if ov.fold_focus_handle(true, cx).is_focused(w) {
                    return "outline-expand".to_string();
                }
                if ov.fold_focus_handle(false, cx).is_focused(w) {
                    return "outline-collapse".to_string();
                }
                if let Some(ed) = s.editor() {
                    let e = ed.read(cx);
                    if e.breadcrumb.is_menu_focused(w) {
                        return "bc-menu".to_string();
                    }
                    if let Some(ix) = e.breadcrumb.focused_seg(w) {
                        return format!("bc-seg:{ix}");
                    }
                    if let Some(ix) = e.breadcrumb.focused_sep(w) {
                        return format!("bc-sep:{ix}");
                    }
                    if e.modes.source.as_ref().is_some_and(|src| src.read(cx).focus.is_focused(w)) {
                        return "source".to_string();
                    }
                    if e.focus.is_focused(w) {
                        return "editor".to_string();
                    }
                }
                if w.focused(cx).is_some() { "other".to_string() } else { "none".to_string() }
            })
            .map_err(|e| e.to_string()),
        "focus-target" => {
            let target = arg.trim();
            handle
                .0
                .update(cx, |s, w, cx| {
                    let fh = match target {
                        "tree" => s.tree.as_ref().map(|t| t.focus.clone()).ok_or("no tree")?,
                        "library-resize" => s.tree.as_ref().map(|t| t.resize_focus.clone()).ok_or("no tree")?,
                        "split-divider" => s.split_drag.divider_focus.clone(),
                        "source" => s
                            .editor()
                            .and_then(|e| e.read(cx).modes.source.as_ref().map(|src| src.read(cx).focus.clone()))
                            .ok_or("no source view")?,
                        "editor" => s.editor().map(|e| e.read(cx).focus.clone()).ok_or("no editor")?,
                        _ => return Err(format!("unknown focus-target {target:?}")),
                    };
                    w.focus(&fh, cx);
                    s.capture_focus_origin(w, cx);
                    w.refresh();
                    Ok(format!("focused={target}"))
                })
                .map_err(|e| e.to_string())?
        },
        "image-caption-click" => {
            let ix: usize = arg.trim().parse().unwrap_or(0);
            let pos = handle.read(cx)?.image_caption_center(ix).ok_or("image caption not painted")?;
            let modifiers = gpui::Modifiers::default();
            let button = gpui::MouseButton::Left;
            send(any, PlatformInput::MouseDown(gpui::MouseDownEvent { button, position: pos, modifiers, click_count: 1, first_mouse: false }), cx)?;
            send(any, PlatformInput::MouseUp(gpui::MouseUpEvent { button, position: pos, modifiers, click_count: 1 }), cx)
        }
    )
}

async fn breadcrumb_wait(
    handle: &ActiveWindow,
    any: AnyWindowHandle,
    cx: &mut AsyncApp,
) -> Result<String, String> {
    let start = std::time::Instant::now();
    let max_wait = STEP_INTERVAL * 2000;
    loop {
        let done = cx.update(|cx| {
            handle
                .read(cx)
                .map(|ed| !ed.breadcrumb.resolving)
                .unwrap_or(true)
        });
        if done {
            cx.update(|cx| draw(any, cx));
            return cx.update(|cx| {
                handle
                    .read(cx)
                    .map(|ed| {
                        let segs = ed.breadcrumb.data.as_ref().map_or(0, |d| d.segments.len());
                        let root_sibs = ed
                            .breadcrumb
                            .data
                            .as_ref()
                            .and_then(|d| d.segments.first())
                            .map_or(0, |s| s.siblings.len());
                        let leaf_sibs = ed
                            .breadcrumb
                            .data
                            .as_ref()
                            .and_then(|d| d.segments.last())
                            .map_or(0, |s| s.siblings.len());
                        format!(
                            "{:.2}ms gen={} stale_drops={} segs={segs} root_sibs={root_sibs} leaf_sibs={leaf_sibs}",
                            start.elapsed().as_secs_f64() * 1000.0,
                            ed.breadcrumb.resolve_gen,
                            ed.breadcrumb.stale_drops,
                        )
                    })
                    .map_err(|e| e.to_string())
            });
        }
        if start.elapsed() > max_wait {
            return Err("breadcrumb-wait timed out".into());
        }
        cx.background_executor().timer(STEP_INTERVAL).await;
        cx.update(|cx| draw(any, cx));
    }
}

fn settings_panel_summary(s: &Shell, cx: &App) -> String {
    let search = s.settings_search.read(cx);
    let page = s.settings_panel.as_ref().map(|p| p.active_page.id());
    let hi = s.settings_panel.as_ref().and_then(|p| p.highlighted_row);
    let info = s.settings_panel.as_ref().and_then(|p| p.info_open);
    format!(
        "open={} page={:?} hi={hi:?} info={info:?} text={:?} marked={:?}",
        s.settings_panel.is_some(),
        page,
        search.text,
        search.marked
    )
}

fn parse_details_path(arg: &str) -> Result<marklore_core::edit::TextPath, String> {
    let trimmed = arg.trim();
    let (blk, steps_str) = trimmed.split_once(':').unwrap_or((trimmed, ""));
    let block: usize = blk.parse().map_err(|_| format!("bad block {blk:?}"))?;
    let mut steps = Vec::new();
    if !steps_str.is_empty() {
        for part in steps_str.split(',') {
            let ix: usize = part.trim().parse().map_err(|_| format!("bad step {part:?}"))?;
            steps.push(marklore_core::edit::Step::Details(ix));
        }
    }
    Ok(marklore_core::edit::TextPath { block, steps, cell: None })
}

#[cfg(not(windows))]
fn window_icon_step() -> Result<String, String> {
    Err("window-icon: not on this platform".into())
}

#[cfg(windows)]
fn window_icon_step() -> Result<String, String> {
    use std::ffi::c_void;
    use std::mem::size_of;

    #[repr(C)]
    struct IconInfo {
        f_icon: i32,
        x_hotspot: u32,
        y_hotspot: u32,
        hbm_mask: isize,
        hbm_color: isize,
    }

    #[repr(C)]
    struct Bitmap {
        bm_type: i32,
        bm_width: i32,
        bm_height: i32,
        bm_width_bytes: i32,
        bm_planes: u16,
        bm_bits_pixel: u16,
        bm_bits: *mut c_void,
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetCurrentThreadId() -> u32;
    }

    #[link(name = "user32")]
    unsafe extern "system" {
        fn EnumThreadWindows(
            thread: u32,
            callback: unsafe extern "system" fn(isize, isize) -> i32,
            data: isize,
        ) -> i32;
        fn GetClassNameW(window: isize, name: *mut u16, capacity: i32) -> i32;
        fn GetClassLongPtrW(window: isize, index: i32) -> isize;
        fn SendMessageW(window: isize, msg: u32, wparam: usize, lparam: isize) -> isize;
        fn LoadIconW(instance: isize, name: *const u16) -> isize;
        fn GetIconInfo(icon: isize, info: *mut IconInfo) -> i32;
    }

    #[link(name = "gdi32")]
    unsafe extern "system" {
        fn GetObjectW(h: isize, size: i32, out: *mut Bitmap) -> i32;
        fn DeleteObject(h: isize) -> i32;
    }

    const GPUI_CLASS: &str = "GpuiFast::Window";
    const GCLP_HICON: i32 = -14;
    const GCLP_HICONSM: i32 = -34;
    const WM_GETICON: u32 = 0x007F;
    const ICON_SMALL: usize = 0;
    const ICON_BIG: usize = 1;
    const IDI_APPLICATION: usize = 32512;

    unsafe extern "system" fn find_window(window: isize, data: isize) -> i32 {
        let mut class = [0u16; 32];
        // SAFETY: `class` holds `class.len()` (32) writable `u16` elements for the call.
        let len = unsafe { GetClassNameW(window, class.as_mut_ptr(), class.len() as i32) };
        if len > 0 && class[..len as usize].iter().copied().eq(GPUI_CLASS.encode_utf16()) {
            // SAFETY: `EnumThreadWindows` below passes `&mut hwnd as *mut isize` as `data`, live for the call.
            unsafe { *(data as *mut isize) = window };
            return 0;
        }
        1
    }

    let mut hwnd: isize = 0;
    // SAFETY: `GetCurrentThreadId` takes no pointers; `find_window` matches the callback ABI and `hwnd` outlives the call.
    unsafe { EnumThreadWindows(GetCurrentThreadId(), find_window, (&mut hwnd as *mut isize) as isize); }
    if hwnd == 0 { return Err("GPUI window not found".into()); }

    // SAFETY: `hwnd` is a live window on this thread; `IDI_APPLICATION` is an integer resource ID, not a pointer.
    let (class_hicon, class_hiconsm, wm_big, wm_small, default_app) = unsafe { (
        GetClassLongPtrW(hwnd, GCLP_HICON),
        GetClassLongPtrW(hwnd, GCLP_HICONSM),
        SendMessageW(hwnd, WM_GETICON, ICON_BIG, 0),
        SendMessageW(hwnd, WM_GETICON, ICON_SMALL, 0),
        LoadIconW(0, IDI_APPLICATION as *const u16),
    ) };

    let effective = if wm_big != 0 { wm_big } else { class_hicon };
    if effective == 0 || effective == default_app {
        return Err(format!("missing or default window icon (hwnd={hwnd:#x} class_hicon={class_hicon:#x} class_hiconsm={class_hiconsm:#x} wm_big={wm_big:#x} wm_small={wm_small:#x})"));
    }

    let mut info = IconInfo { f_icon: 0, x_hotspot: 0, y_hotspot: 0, hbm_mask: 0, hbm_color: 0 };
    // SAFETY: `effective` is a non-zero HICON; `&mut info` is a valid stack `ICONINFO`.
    if unsafe { GetIconInfo(effective, &mut info) } == 0 {
        return Err(format!("GetIconInfo failed (hwnd={hwnd:#x} effective={effective:#x})"));
    }

    let hbm = if info.hbm_color != 0 { info.hbm_color } else { info.hbm_mask };
    let mut bmp = Bitmap { bm_type: 0, bm_width: 0, bm_height: 0, bm_width_bytes: 0, bm_planes: 0, bm_bits_pixel: 0, bm_bits: std::ptr::null_mut() };
    // SAFETY: `hbm` is a live HBITMAP owned by `info`; `bmp` matches `BITMAP` with exact byte size.
    let obj_bytes = if hbm != 0 { unsafe { GetObjectW(hbm, size_of::<Bitmap>() as i32, &mut bmp) } } else { 0 };
    // SAFETY: `GetIconInfo` returned new HBITMAP handles in `info`; each non-zero handle is deleted once here.
    unsafe {
        if info.hbm_color != 0 { DeleteObject(info.hbm_color); }
        if info.hbm_mask != 0 { DeleteObject(info.hbm_mask); }
    }
    if info.f_icon == 0 || obj_bytes == 0 || bmp.bm_width <= 0 || bmp.bm_height <= 0 {
        return Err(format!(
            "invalid window icon bitmap (hwnd={hwnd:#x} f_icon={} obj_bytes={obj_bytes} {}x{})",
            info.f_icon, bmp.bm_width, bmp.bm_height
        ));
    }

    Ok(format!(
        "hwnd={hwnd:#x} class_hicon={class_hicon:#x} class_hiconsm={class_hiconsm:#x} wm_big={wm_big:#x} wm_small={wm_small:#x} bitmap={}x{} bpp={}",
        bmp.bm_width, bmp.bm_height, bmp.bm_bits_pixel
    ))
}

fn gif_state_summary(
    handle: &ActiveWindow,
    any: AnyWindowHandle,
    cx: &mut App,
) -> Result<String, String> {
    let ed = handle.read(cx)?;
    let store = ed.images.read(cx);
    let (loaded, _loading, _evicted, _failed, bytes) = store.stats();
    let mem = store.mem_detail();
    let decoded_bytes = mem.decoded_bytes;
    let variant_bytes = mem.variant_bytes;
    let reduce_motion = cx.reduce_motion();
    let (count, frames, next_delay, timer_armed, visible, bounds_len) = cx
        .update_window(any, |_, w, cx| {
            let (count, frames, next_delay, timer_armed) = w.image_animation_debug_state(cx);
            let visible = w.is_visible();
            let bounds_len = w.image_animation_bounds().len();
            (count, frames, next_delay, timer_armed, visible, bounds_len)
        })
        .map_err(|e| e.to_string())?;
    let next_ms = next_delay.map_or(-1_i64, |d| d.as_millis() as i64);
    Ok(format!(
        "count={count} bounds={bounds_len} frames={frames:?} next_ms={next_ms} timer={timer_armed} visible={visible} reduce_motion={reduce_motion} loaded={loaded} bytes={bytes} decoded_bytes={decoded_bytes} variant_bytes={variant_bytes}"
    ))
}

fn diff_image_regions(
    prev: &image::RgbaImage,
    curr: &image::RgbaImage,
    bounds: &[gpui::Bounds<gpui::ScaledPixels>],
) -> (usize, usize) {
    let (w, h) = prev.dimensions();
    if curr.dimensions() != (w, h) {
        return (0, (w as usize) * (h as usize));
    }
    let rects: Vec<(u32, u32, u32, u32)> = bounds
        .iter()
        .map(|b| {
            let x0 = (b.origin.x.0.floor().max(0.0) as u32).min(w);
            let y0 = (b.origin.y.0.floor().max(0.0) as u32).min(h);
            let x1 = ((b.origin.x.0 + b.size.width.0).ceil().max(0.0) as u32).min(w);
            let y1 = ((b.origin.y.0 + b.size.height.0).ceil().max(0.0) as u32).min(h);
            (x0, y0, x1, y1)
        })
        .collect();
    let mut inside = 0usize;
    let mut outside = 0usize;
    for y in 0..h {
        for x in 0..w {
            if prev.get_pixel(x, y) != curr.get_pixel(x, y) {
                if rects
                    .iter()
                    .any(|&(x0, y0, x1, y1)| x >= x0 && x < x1 && y >= y0 && y < y1)
                {
                    inside += 1;
                } else {
                    outside += 1;
                }
            }
        }
    }
    (inside, outside)
}

async fn gif_play_trace(
    any: AnyWindowHandle,
    arg: &str,
    cx: &mut AsyncApp,
) -> Result<String, String> {
    let parts: Vec<&str> = arg.split_whitespace().collect();
    let dir = parts.first().copied().ok_or("gif-play-trace needs <dir> [<count> <step_ms>]")?;
    let count: usize = parts.get(1).and_then(|s| s.parse().ok()).unwrap_or(6);
    let step_ms: u64 = parts.get(2).and_then(|s| s.parse().ok()).unwrap_or(150);

    let (mut prev_img, mut prev_frames, initial_count, bounds) = cx
        .update(|cx| {
            cx.update_window(any, |_, w, cx| {
                let (c, frames, _, _) = w.image_animation_debug_state(cx);
                let bounds = w.image_animation_bounds();
                let img = w.render_to_image().map_err(|e| e.to_string())?;
                Ok::<_, String>((img, frames, c, bounds))
            })
            .map_err(|e| e.to_string())
            .and_then(|r| r)
        })?;
    let path0 = std::path::Path::new(dir).join("frame-0000.png");
    prev_img.save(&path0).map_err(|e| e.to_string())?;

    crate::trace::reset();
    let mut transitions = 0usize;
    let mut max_inside_diff = 0usize;
    let mut max_outside_diff = 0usize;

    for i in 1..=count {
        cx.background_executor()
            .timer(std::time::Duration::from_millis(step_ms))
            .await;
        let (advanced, frames, next_delay, timer_armed, cur_bounds, img) = cx.update(|cx| {
            cx.update_window(any, |_, w, cx| {
                let advanced = w.advance_image_animations_now(cx);
                let (_c, frames, next_delay, timer_armed) = w.image_animation_debug_state(cx);
                let cur_bounds = w.image_animation_bounds();
                let img = w.render_to_image().map_err(|e| e.to_string())?;
                Ok::<_, String>((advanced, frames, next_delay, timer_armed, cur_bounds, img))
            })
            .map_err(|e| e.to_string())
            .and_then(|r| r)
        })?;
        let active_bounds = if cur_bounds.is_empty() {
            &bounds
        } else {
            &cur_bounds
        };
        let (inside_diff, outside_diff) = diff_image_regions(&prev_img, &img, active_bounds);
        if inside_diff > 0 || frames != prev_frames {
            transitions += 1;
        }
        max_inside_diff = max_inside_diff.max(inside_diff);
        max_outside_diff = max_outside_diff.max(outside_diff);
        let path = std::path::Path::new(dir).join(format!("frame-{i:04}.png"));
        img.save(&path).map_err(|e| e.to_string())?;
        let next_ms = next_delay.map_or(-1_i64, |d| d.as_millis() as i64);
        log(&format!(
            "gif-play-trace f={i:04} advanced={advanced} timer={timer_armed} next_ms={next_ms} frames={frames:?} inside_diff={inside_diff} outside_diff={outside_diff}"
        ));
        prev_img = img;
        prev_frames = frames;
    }

    let totals = crate::trace::span_totals_us();
    crate::trace::flush();
    Ok(format!(
        "frames={} initial_count={initial_count} bounds={} transitions={transitions} max_inside_diff={max_inside_diff} max_outside_diff={max_outside_diff} editor_render_us={} final_frames={prev_frames:?}",
        count + 1,
        bounds.len(),
        totals[0]
    ))
}

async fn multi_export_done(
    root: WindowHandle<Shell>,
    any: AnyWindowHandle,
    cx: &mut AsyncApp,
) -> Result<String, String> {
    let start = std::time::Instant::now();
    loop {
        let done = cx.update(|cx| {
            draw(any, cx);
            let shell = root.read(cx).map_err(|e| e.to_string())?;
            if shell.multi_export_dialog().is_none() {
                Ok::<_, String>(Some(format!("toast={:?}", shell.toast.as_ref().map(|t| &t.message))))
            } else {
                Ok(None)
            }
        })?;
        if let Some(out) = done {
            return Ok(out);
        }
        if start.elapsed().as_secs() >= 30 {
            return Err("multi-export-done timed out".to_string());
        }
        cx.background_executor().timer(STEP_INTERVAL).await;
    }
}

fn multi_export_cancel(
    root: WindowHandle<Shell>,
    any: AnyWindowHandle,
    cx: &mut App,
) -> Result<String, String> {
    let dlg = root
        .read(cx)
        .map_err(|e| e.to_string())?
        .multi_export_dialog()
        .ok_or_else(|| "multi-export dialog is closed".to_string())?;
    cx.update_window(any, |_, w, cx| dlg.update(cx, |d, cx| d.cancel_for_script(w, cx)))
        .map_err(|e| e.to_string())?;
    Ok("cancelling".to_string())
}

async fn multi_export_picker_trace(
    root: WindowHandle<Shell>,
    any: AnyWindowHandle,
    arg: &str,
    cx: &mut AsyncApp,
) -> Result<String, String> {
    let frames: usize = arg.trim().parse().ok().unwrap_or(24).max(1);
    let (rows, bounds) = cx.update(|cx| {
        draw(any, cx);
        let shell = root.read(cx).map_err(|e| e.to_string())?;
        let dlg = shell
            .multi_export_dialog()
            .ok_or_else(|| "multi-export dialog is closed".to_string())?;
        let d = dlg.read(cx);
        Ok::<_, String>((d.visible_rows.len(), d.list_bounds()))
    })?;
    let cx_pt = bounds.center();
    let row_h = crate::shell_style::ui_scale().row_h;
    let top_y = f32::from(bounds.top()) + row_h;
    let bot_y = f32::from(bounds.bottom()) - row_h;
    let span_y = (bot_y - top_y).max(1.0);
    let mut times = Vec::with_capacity(frames);
    for i in 0..frames {
        let y = top_y + ((i % 8) as f32 / 8.0) * span_y;
        cx.update(|cx| {
            let _ = send(
                any,
                PlatformInput::Scroll(gpui::ScrollEvent {
                    position: cx_pt,
                    delta: gpui::ScrollDelta::Lines(gpui::point(0.0, -3.0)),
                    modifiers: gpui::Modifiers::default(),
                    touch_phase: gpui::TouchPhase::Moved,
                    source: gpui::ScrollSource::Pointer,
                }),
                cx,
            );
            let _ = send(
                any,
                PlatformInput::MouseMove(gpui::MouseMoveEvent {
                    position: gpui::point(cx_pt.x, px(y)),
                    pressed_button: None,
                    modifiers: gpui::Modifiers::default(),
                }),
                cx,
            );
            let t0 = std::time::Instant::now();
            draw(any, cx);
            times.push(t0.elapsed().as_secs_f64() * 1000.0);
        });
        cx.background_executor().timer(STEP_INTERVAL).await;
    }
    times.sort_by(|a, b| a.total_cmp(b));
    let p50 = times[times.len() / 2];
    let p95 = times[((times.len() * 95) / 100).min(times.len() - 1)];
    let max = *times.last().unwrap_or(&0.0);
    Ok(format!(
        "rows={rows} frames={frames} list_h={:.0} p50={p50:.2}ms p95={p95:.2}ms max={max:.2}ms",
        f32::from(bounds.size.height)
    ))
}

async fn gif_leak_check(handle: &ActiveWindow, any: AnyWindowHandle, arg: &str, cx: &mut AsyncApp) -> Result<String, String> {
    let mut parts = arg.split_whitespace();
    let path = std::path::PathBuf::from(parts.next().ok_or("gif-leak-check needs <note_path> [<cycles>]")?);
    let cycles: usize = parts.next().and_then(|s| s.parse().ok()).unwrap_or(50);
    let stats = |cx: &mut App| -> Result<(usize, usize, usize), String> {
        cx.update_window(any, |_, w, _| {
            let a = w.mem_stats().atlas;
            (a.poly_textures, a.poly_bytes, a.tiles)
        }).map_err(|e| e.to_string())
    };
    let (b_tex, b_bytes, b_tiles) = cx.update(&stats)?;
    for _ in 0..cycles {
        cx.update(|cx| handle.0.update(cx, |s, w, cx| s.open_paths(vec![path.clone()], w, cx))).map_err(|e| e.to_string())?;
        for _ in 0..80 {
            cx.update(|cx| draw(any, cx));
            if cx.update(|cx| cx.update_window(any, |_, w, cx| w.image_animation_debug_state(cx).0)).map_err(|e| e.to_string())? >= 1 {
                break;
            }
            cx.background_executor().timer(Duration::from_millis(15)).await;
        }
        cx.background_executor().timer(Duration::from_millis(110)).await;
        cx.update(|cx| cx.update_window(any, |_, w, cx| { w.advance_image_animations_now(cx); let _ = w.render_to_image(); })).map_err(|e| e.to_string())?;
        cx.update(|cx| handle.0.update(cx, |s, w, cx| if let Some(ix) = s.active { s.close(ix, w, cx); })).map_err(|e| e.to_string())?;
        // Exercise the race window after deferred drop_image and before the next draw.
        cx.update(|cx| cx.update_window(any, |_, w, cx| w.advance_image_animations_now(cx))).map_err(|e| e.to_string())?;
        cx.update(|cx| draw(any, cx));
    }
    let (a_tex, a_bytes, a_tiles) = cx.update(&stats)?;
    Ok(format!("cycles={cycles} before=({b_tex},{b_bytes},{b_tiles}) after=({a_tex},{a_bytes},{a_tiles})"))
}

#[cfg(test)]
mod platform_guard_tests {
    #[cfg(not(windows))]
    #[test]
    fn window_icon_step_reports_not_on_this_platform_off_windows() {
        let err = super::window_icon_step().unwrap_err();
        assert!(err.contains("not on this platform"), "{err}");
    }
}
