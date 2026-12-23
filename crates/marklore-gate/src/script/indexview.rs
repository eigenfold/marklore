use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::time::Duration;

use gpui::{AnyWindowHandle, AppContext, AsyncApp, EntityInputHandler, Modifiers, MouseMoveEvent, PlatformInput, WindowHandle};

use crate::indexview::{IndexSlot, LoadStatus};
use crate::log;
use crate::shell::Shell;

use super::{ActiveWindow, STEP_INTERVAL, draw};

pub(super) fn try_step(
    handle: &ActiveWindow,
    cmd: &str,
    arg: &str,
    cx: &mut gpui::App,
) -> Option<Result<String, String>> {
    try_step!(cmd;
        "ix-state" => {
            use crate::indexview::IndexSlot;
            let ed = handle.read(cx)?;
            let Some(ix) = &ed.index_view else {
                return Ok("not an index view".into());
            };
            let folder_status = ix.folder.as_ref().map(|f| format!("{:?}", f.status)).unwrap_or_else(|| "None".into());
            let mut entries = Vec::new();
            let mut unlisted_count = 0usize;
            let mut unlisted_open = ix.tray_open;
            for slot in &ix.slots {
                match slot {
                    IndexSlot::Entry(r) => {
                        let ex = r.excerpt_key.as_ref().and_then(|ek| ix.folder.as_ref()?.excerpts.get(ek)).map(String::as_str).unwrap_or("");
                        entries.push(format!(
                            "{}@L{}(lv={},fold={},miss={},ex={:?})",
                            r.title, r.level, r.line.map(|l| l.to_string()).unwrap_or_else(|| "-".into()),
                            if !r.expandable { "-" } else if r.closed { "closed" } else { "open" },
                            r.missing,
                            ex
                        ));
                    }
                    IndexSlot::UnlistedHeader { count, open } => {
                        unlisted_count = *count;
                        unlisted_open = *open;
                    }
                    _ => {}
                }
            }
            Ok(format!(
                "mode={} slots={} folder={} unlisted={}({}) focus={:?} [{}]",
                ed.modes.mode.name(),
                ix.slots.len(),
                folder_status,
                unlisted_count,
                if unlisted_open { "open" } else { "closed" },
                ix.focused_ix_id,
                entries.join("; ")
            ))
        },
        "ix-bounds" => {
            use crate::indexview::IndexSlot;
            use gpui::{Bounds, Pixels};
            let ed = handle.read(cx)?;
            let ix = ed.index_view.as_ref().ok_or("not an index view")?;
            let (kind, target) = arg.trim().split_once(' ').unwrap_or((arg.trim(), ""));
            let bounds: Bounds<Pixels> = match kind {
                // The new page / new folder buttons moved from the run footer to the run
                // header; the old names resolve to them.
                "footer-new" => {
                    ix.shot_bounds.borrow().actions.get("run-add:0").copied().ok_or("footer-new not painted")?
                }
                "run-header" => {
                    let ri: usize = target.parse().unwrap_or(0);
                    ix.shot_bounds.borrow().run_headers.get(&ri).copied().ok_or("run-header not painted")?
                }
                "run-footer" => {
                    let ri: usize = target.parse().unwrap_or(0);
                    ix.shot_bounds.borrow().run_footers.get(&ri).copied().ok_or("run-footer not painted")?
                }
                "run-new-page" => {
                    let ri: usize = target.parse().unwrap_or(0);
                    ix.shot_bounds.borrow().actions.get(&format!("run-add:{ri}")).copied().ok_or("run-new-page not painted")?
                }
                "run-new-folder" | "run-add-folder" => {
                    let ri: usize = target.parse().unwrap_or(0);
                    ix.shot_bounds.borrow().actions.get(&format!("run-add-folder:{ri}")).copied().ok_or("run-new-folder not painted")?
                }
                "run-fold" => {
                    let ri: usize = target.parse().unwrap_or(0);
                    ix.shot_bounds.borrow().actions.get(&format!("run-fold:{ri}")).copied().ok_or("run-fold not painted")?
                }
                "run-add" => {
                    let ri: usize = target.parse().unwrap_or(0);
                    ix.shot_bounds.borrow().actions.get(&format!("run-add:{ri}")).copied().ok_or("run-add not painted")?
                }
                "create-index-cta" => ix.shot_bounds.borrow().create_index_cta.ok_or("create-index-cta not painted")?,
                "unlisted-toggle" => ix.shot_bounds.borrow().unlisted_toggle.ok_or("unlisted-toggle not painted")?,
                "unlisted" => {
                    let b = ix.shot_bounds.borrow();
                    b.unlisted_rows.get(target).copied().ok_or_else(|| format!("unlisted {target:?} not painted"))?
                }
                "unlisted-add" => {
                    let b = ix.shot_bounds.borrow();
                    b.actions.get(&format!("unlisted-add:{target}")).copied().ok_or_else(|| format!("unlisted-add {target:?} not painted"))?
                }
                "prose" => {
                    let bi: usize = target.parse().map_err(|_| "bad block index")?;
                    ix.shot_bounds.borrow().prose.get(&bi).copied().ok_or("prose block not painted")?
                }
                "comment" => {
                    let ci: usize = target.parse().map_err(|_| "bad comment index")?;
                    ix.shot_bounds.borrow().comments.get(&ci).copied().ok_or("comment block not painted")?
                }
                "row" | "twisty" | "rail" | "action" => {
                    let (act_prefix, lookup) = if kind == "action" {
                        target.split_once(':').ok_or("expected action <kind>:<title>")?
                    } else {
                        ("", target)
                    };
                    let row_id = ix.slots.iter().find_map(|s| match s {
                        IndexSlot::Entry(r) if r.ix_id == lookup || r.title == lookup => Some(r.ix_id.clone()),
                        _ => None,
                    }).ok_or_else(|| format!("entry {lookup:?} not found"))?;
                    let key_for_fold = ix.slots.iter().find_map(|s| match s {
                        IndexSlot::Entry(r) if r.ix_id == row_id => Some(r.fold_key.clone()),
                        _ => None,
                    }).unwrap_or_default();
                    let b = ix.shot_bounds.borrow();
                    match kind {
                        "row" => b.rows.get(&row_id).copied().ok_or("row not painted")?,
                        "twisty" => b.twisties.get(&row_id).copied().ok_or("twisty not painted")?,
                        "rail" => b.rails.get(&key_for_fold).copied().ok_or("rail not painted")?,
                        "action" => b.actions.get(&format!("{act_prefix}:{row_id}")).copied().ok_or("action not painted")?,
                        _ => unreachable!(),
                    }
                }
                _ => return Err(format!("unknown ix-bounds kind {kind:?}")),
            };
            let cx_p = f32::from(bounds.center().x);
            let cy_p = f32::from(bounds.center().y);
            let x0 = f32::from(bounds.origin.x);
            let y0 = f32::from(bounds.origin.y);
            let w = f32::from(bounds.size.width);
            let h = f32::from(bounds.size.height);
            Ok(format!("center=({cx_p:.1},{cy_p:.1}) rect=({x0:.1},{y0:.1},{w:.1},{h:.1})"))
        },
        "ix-pick-relocate" => {
            let n: usize = arg.trim().parse().map_err(|_| "expected choice index")?;
            let ok = handle.update(cx, |ed, _, cx| ed.apply_relocate_choice(n, cx))?;
            if !ok { return Err("relocate choice failed".into()); }
            Ok(format!("relocated to #{n}"))
        },
        "ix-invalidate" => {
            handle.update(cx, |ed, _, cx| {
                if let Some(ix) = &mut ed.index_view {
                    ix.invalidate_folder();
                }
                cx.notify();
            })?;
            Ok("invalidated".into())
        },
        "ix-raw" => {
            let ed = handle.read(cx)?;
            Ok(ed.note_text().replace("\r\n", "\n"))
        },
        "ix-type" => {
            let any: AnyWindowHandle = (*handle).into();
            let target = {
                let ed = handle.read(cx)?;
                let ix = ed.index_view.as_ref().ok_or("not an index view")?;
                if let Some(t) = &ix.title_edit {
                    Some(t.input.clone())
                } else {
                    ix.new_page.as_ref().map(|n| n.input.clone())
                }
            }
            .ok_or("no active index inline editor")?;
            let text = arg.replace("\\n", "\n");
            cx.update_window(any, |_, window, cx| {
                target.update(cx, |f, cx| f.replace_text_in_range(None, &text, window, cx));
            })
            .map_err(|e| e.to_string())?;
            Ok(String::new())
        },
        "ix-hover-row" => {
            use crate::indexview::IndexSlot;
            let lookup = arg.trim();
            let center = {
                let ed = handle.read(cx)?;
                let ix = ed.index_view.as_ref().ok_or("not an index view")?;
                let row_id = ix
                    .slots
                    .iter()
                    .find_map(|s| match s {
                        IndexSlot::Entry(r) if r.ix_id == lookup || r.title == lookup => {
                            Some(r.ix_id.clone())
                        }
                        _ => None,
                    })
                    .ok_or_else(|| format!("entry {lookup:?} not found"))?;
                let bounds = ix
                    .shot_bounds
                    .borrow()
                    .rows
                    .get(&row_id)
                    .copied()
                    .ok_or("row not painted")?;
                bounds.center()
            };
            super::mouse::MOUSE.set(center);
            super::send(
                (*handle).into(),
                PlatformInput::MouseMove(MouseMoveEvent {
                    position: center,
                    pressed_button: None,
                    modifiers: Modifiers::default(),
                }),
                cx,
            )?;
            Ok(format!(
                "hovering {lookup:?} at ({:.1},{:.1})",
                f32::from(center.x),
                f32::from(center.y)
            ))
        },
        "ix-touch" => {
            super::send(
                (*handle).into(),
                PlatformInput::Touch(gpui::TouchEvent {
                    id: gpui::TouchId(1),
                    phase: gpui::TouchPhase::Cancelled,
                    position: gpui::point(gpui::px(0.0), gpui::px(0.0)),
                    predicted_position: None,
                    force: None,
                }),
                cx,
            )?;
            Ok("touch modality active".into())
        },
        "ix-view-kind" => {
            let ed = handle.read(cx)?;
            let kind = if ed.is_generated_index() {
                "generated"
            } else if ed.is_index_view() {
                "index"
            } else {
                "none"
            };
            Ok(kind.into())
        },
        "toolbar-state" => {
            let ed = handle.read(cx)?;
            Ok(ed.toolbar_debug_state(cx))
        },
        "ix-block-edit-state" => {
            let ed = handle.read(cx)?;
            let _ix = ed.index_view.as_ref().ok_or("not an index view")?;
            Ok("closed".to_string())
        },
        "ix-scroll-top" => {
            let ed = handle.read(cx)?;
            let top = ed.list.logical_scroll_top();
            Ok(format!("{}:{:.1}", top.item_ix, f32::from(top.offset_in_item)))
        },
        "list-font" => {
            let variant = crate::indexrow::RowFontVariant::parse(arg)?;
            crate::indexrow::set_row_font_variant(variant);
            handle
                .0
                .update(cx, |s, w, cx| {
                    s.start_contents.update(cx, |sc, cx| sc.remeasure_and_notify(cx));
                    for tab in &s.tabs {
                        if let Some(ed) = tab.editor() {
                            ed.update(cx, |e, cx| {
                                e.list.remeasure();
                                cx.notify();
                            });
                        }
                    }
                    cx.notify();
                    w.refresh();
                })
                .map_err(|e| e.to_string())?;
            Ok(format!("list-font={}", variant.as_str()))
        },
        "start-toggle" => {
            let closed = handle
                .0
                .update(cx, |s, _, cx| {
                    s.start_contents.update(cx, |sc, cx| sc.toggle_by_title(arg.trim(), cx))
                })
                .map_err(|e| e.to_string())??;
            Ok(format!("closed={closed}"))
        },
        "ix-toggle" => handle.update(cx, |ed, _, cx| ed.toggle_index_fold_by_title(arg.trim(), cx))?,
    )
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct OpenTraceCapture {
    rows: usize,
    prose: usize,
    visible_rows: usize,
    no_visible_rows: bool,
}

fn snapshot_rects(ed: &crate::editor::Editor) -> (BTreeMap<String, (f32, f32)>, Option<(f32, f32)>) {
    let mut rects = BTreeMap::new();
    let Some(ix) = &ed.index_view else {
        return (rects, None);
    };
    let b = ix.shot_bounds.borrow();
    for (k, rect) in &b.rows {
        rects.insert(format!("row:{k}"), (f32::from(rect.origin.y), f32::from(rect.bottom())));
    }
    for (k, rect) in &b.prose {
        rects.insert(format!("prose:{k}"), (f32::from(rect.origin.y), f32::from(rect.bottom())));
    }
    if let Some(rect) = b.unlisted_toggle {
        rects.insert("unlisted".into(), (f32::from(rect.origin.y), f32::from(rect.bottom())));
    }
    let vp = ed.list.viewport_bounds();
    let viewport = (f32::from(vp.size.height) > 0.0)
        .then(|| (f32::from(vp.origin.y), f32::from(vp.bottom())));
    (rects, viewport)
}

fn index_is_idle(ed: &crate::editor::Editor) -> bool {
    let Some(ix) = &ed.index_view else { return true };
    let folder_done = ix
        .folder
        .as_ref()
        .is_none_or(|f| matches!(f.status, LoadStatus::Ready | LoadStatus::Error) && !f.stale);
    folder_done
        && ix.folder_task.is_none()
        && ix.excerpt_task.is_none()
        && ix.excerpt_queue.is_empty()
        && ix.status_task.is_none()
        && ix.status_queue.is_empty()
        && ix.relocate_task.is_none()
        && ix.sub_tasks.is_empty()
}

fn validate_open_trace_capture(
    slots: &[IndexSlot],
    rects: &BTreeMap<String, (f32, f32)>,
    viewport: Option<(f32, f32)>,
) -> Result<OpenTraceCapture, String> {
    if rects.is_empty() {
        return Err("no index rows or blocks captured on frame 1".into());
    }
    let mut valid_slots: HashMap<String, usize> = HashMap::new();
    let mut first_entry_slot: Option<usize> = None;
    for (idx, slot) in slots.iter().enumerate() {
        match slot {
            IndexSlot::Entry(r) => {
                first_entry_slot.get_or_insert(idx);
                valid_slots.insert(format!("row:{}", r.ix_id), idx);
            }
            IndexSlot::Prose { block_ix, .. } => {
                valid_slots.insert(format!("prose:{block_ix}"), idx);
            }
            IndexSlot::UnlistedHeader { .. } => {
                valid_slots.insert("unlisted".into(), idx);
            }
            _ => {}
        }
    }
    let mut rows = 0usize;
    let mut prose = 0usize;
    let mut visible_rows = 0usize;
    let mut max_bottom_before_entry: Option<f32> = None;
    for (key, &(top, bottom)) in rects {
        let Some(&slot_ix) = valid_slots.get(key) else {
            return Err(format!("captured unexpected key {key:?}"));
        };
        if key.starts_with("row:") {
            rows += 1;
            let in_vp = viewport.is_none_or(|(vp_top, vp_bottom)| bottom > vp_top && top < vp_bottom);
            if in_vp {
                visible_rows += 1;
            }
        } else {
            if key.starts_with("prose:") {
                prose += 1;
            }
            if first_entry_slot.is_some_and(|fi| slot_ix < fi) {
                max_bottom_before_entry = Some(max_bottom_before_entry.map_or(bottom, |m| m.max(bottom)));
            }
        }
    }
    if first_entry_slot.is_some() && rows == 0 {
        let covered_by_earlier = viewport
            .filter(|&(vp_top, vp_bottom)| vp_bottom > vp_top)
            .is_some_and(|(_, vp_bottom)| max_bottom_before_entry.is_some_and(|b| b >= vp_bottom - 1.0));
        if !covered_by_earlier {
            return Err("expected painted index rows within viewport, captured 0".into());
        }
    }
    Ok(OpenTraceCapture {
        rows,
        prose,
        visible_rows,
        no_visible_rows: visible_rows == 0,
    })
}

fn loading_placeholder_drawn(
    loading_rects: &[(f32, f32)],
    viewport: Option<(f32, f32)>,
) -> bool {
    loading_rects.iter().any(|&(top, bottom)| {
        bottom > top
            && viewport.is_none_or(|(vp_top, vp_bottom)| bottom > vp_top && top < vp_bottom)
    })
}

fn frame_drew_loading_slot(ed: &crate::editor::Editor) -> bool {
    let Some(ix) = &ed.index_view else {
        return false;
    };
    let rects: Vec<(f32, f32)> = ix
        .shot_bounds
        .borrow()
        .loading
        .iter()
        .map(|r| (f32::from(r.origin.y), f32::from(r.bottom())))
        .collect();
    let vp = ed.list.viewport_bounds();
    let viewport = (f32::from(vp.size.height) > 0.0)
        .then(|| (f32::from(vp.origin.y), f32::from(vp.bottom())));
    loading_placeholder_drawn(&rects, viewport)
}

fn is_preparing_content(ed: &crate::editor::Editor) -> bool {
    ed.index_view.as_ref().is_some_and(|ix| {
        ix.folder
            .as_ref()
            .is_some_and(|f| f.status == LoadStatus::Loading && !f.has_presented)
            || ix.slots.iter().any(|s| matches!(s, IndexSlot::Loading))
    })
}

#[allow(clippy::too_many_arguments)]
fn format_open_trace_line(
    arg: &str,
    placeholder_ms: Option<f64>,
    content_ms: f64,
    content_frame: usize,
    settled_ms: f64,
    frames: usize,
    cap: OpenTraceCapture,
    max_delta: f32,
    moved: &BTreeSet<String>,
    keys_changed: &BTreeSet<String>,
) -> String {
    let ph = placeholder_ms.map_or_else(|| "none".to_string(), |ms| format!("{ms:.2}ms"));
    let mut msg = format!(
        "ix-open-trace {arg} → placeholder={ph} content={content_ms:.2}ms(f{content_frame}) settled={settled_ms:.2}ms frames={frames} rows={} prose={} max_delta={max_delta:.2}px moved={} keys_changed={}",
        cap.rows,
        cap.prose,
        moved.len(),
        keys_changed.len()
    );
    if cap.no_visible_rows {
        msg.push_str(&format!(" (no visible rows to verify; visible_rows={})", cap.visible_rows));
    }
    if !moved.is_empty() || !keys_changed.is_empty() {
        let m: Vec<_> = moved.iter().take(6).cloned().collect();
        let kc: Vec<_> = keys_changed.iter().take(6).cloned().collect();
        msg.push_str(&format!(" detail=(moved:{m:?}, keys:{kc:?})"));
    }
    msg
}

pub(super) async fn open_trace(
    root: WindowHandle<Shell>,
    handle: &super::ActiveWindow,
    any: AnyWindowHandle,
    arg: &str,
    cx: &mut AsyncApp,
) {
    let expected_path = match cx.update(|cx| {
        let shell = root.read(cx).map_err(|e| e.to_string())?;
        let tree = shell.tree.as_ref().ok_or("expected a library window")?;
        marklore_core::library::resolve(&tree.root, std::path::Path::new(arg))
            .map_err(|e| e.to_string())
    }) {
        Ok(p) => p,
        Err(e) => {
            log(&format!("ix-open-trace {arg} → ERROR {e}"));
            return;
        }
    };
    let start = std::time::Instant::now();
    let open_res = cx.update(|cx| super::tabs::try_step(handle, "open-tree", arg, cx));
    if let Some(Err(e)) = open_res {
        log(&format!("ix-open-trace {arg} → ERROR {e}"));
        return;
    }
    cx.update(|cx| draw(any, cx));
    let frame1_ms = start.elapsed().as_secs_f64() * 1000.0;
    let active_ok = cx.update(|cx| -> Result<(bool, bool), String> {
        let ed = handle.read(cx)?;
        if !marklore_core::backlinks::same_path(&ed.file, &expected_path) {
            return Err(format!(
                "active note {:?} does not match requested index {:?}",
                ed.file.file_name().unwrap_or_default(),
                expected_path.file_name().unwrap_or_default()
            ));
        }
        if !ed.is_index_view() {
            return Err("active note is not an index view".into());
        }
        Ok((frame_drew_loading_slot(ed), is_preparing_content(ed)))
    });
    let (drew_loading, mut preparing) = match active_ok {
        Ok(state) => state,
        Err(e) => {
            log(&format!("ix-open-trace {arg} → ERROR {e}"));
            return;
        }
    };
    let mut placeholder_ms = drew_loading.then_some(frame1_ms);
    let mut content_ms = frame1_ms;
    let mut content_frame = 1usize;
    let mut frames = 1usize;
    while preparing {
        if start.elapsed() > Duration::from_secs(WAIT_TIMEOUT_SECS) {
            log(&format!("ix-open-trace {arg} → ERROR timed out"));
            return;
        }
        cx.background_executor().timer(STEP_INTERVAL).await;
        cx.update(|cx| draw(any, cx));
        let frame_ms = start.elapsed().as_secs_f64() * 1000.0;
        frames += 1;
        let (drew_loading, still_preparing) = cx
            .update(|cx| {
                handle
                    .read(cx)
                    .map(|ed| (frame_drew_loading_slot(ed), is_preparing_content(ed)))
                    .unwrap_or((false, false))
            });
        if placeholder_ms.is_none() && drew_loading {
            placeholder_ms = Some(frame_ms);
        }
        preparing = still_preparing;
        if !preparing {
            content_ms = frame_ms;
            content_frame = frames;
        }
    }

    let frame1_check = cx.update(|cx| -> Result<(BTreeMap<String, (f32, f32)>, OpenTraceCapture), String> {
        let ed = handle.read(cx)?;
        if !marklore_core::backlinks::same_path(&ed.file, &expected_path) {
            return Err(format!(
                "active note {:?} does not match requested index {:?}",
                ed.file.file_name().unwrap_or_default(),
                expected_path.file_name().unwrap_or_default()
            ));
        }
        if !ed.is_index_view() {
            return Err("active note is not an index view".into());
        }
        let ix = ed.index_view.as_ref().ok_or("missing index_view state")?;
        let (rects, viewport) = snapshot_rects(ed);
        let cap = validate_open_trace_capture(&ix.slots, &rects, viewport)?;
        Ok((rects, cap))
    });
    let (base_rects, cap) = match frame1_check {
        Ok(ok) => ok,
        Err(e) => {
            log(&format!("ix-open-trace {arg} → ERROR {e}"));
            return;
        }
    };
    let mut max_delta = 0.0f32;
    let mut moved = BTreeSet::new();
    let mut keys_changed = BTreeSet::new();
    let mut settled_ms: Option<f64> = None;
    let mut post_settle_frames = 0usize;

    loop {
        let idle = cx.update(|cx| {
            let Ok(shell) = root.read(cx) else { return true };
            if shell.tree_ops_busy() {
                return false;
            }
            let Some(ed_ent) = shell.editor() else { return true };
            index_is_idle(ed_ent.read(cx))
        });
        if idle && settled_ms.is_none() {
            settled_ms = Some(start.elapsed().as_secs_f64() * 1000.0);
        }
        if settled_ms.is_some() && post_settle_frames >= 2 {
            break;
        }
        if start.elapsed() > Duration::from_secs(WAIT_TIMEOUT_SECS) {
            log(&format!("ix-open-trace {arg} → ERROR timed out"));
            return;
        }
        cx.background_executor().timer(STEP_INTERVAL).await;
        cx.update(|cx| draw(any, cx));
        frames += 1;
        if settled_ms.is_some() {
            post_settle_frames += 1;
        }
        let (cur_rects, _) = cx
            .update(|cx| handle.read(cx).map(snapshot_rects).unwrap_or_default());
        for (k, &(cur_y, _)) in &cur_rects {
            if let Some(&(base_y, _)) = base_rects.get(k) {
                let d = (cur_y - base_y).abs();
                if d > max_delta {
                    max_delta = d;
                }
                if d > 0.5 {
                    moved.insert(k.clone());
                }
            } else {
                keys_changed.insert(k.clone());
            }
        }
        for k in base_rects.keys() {
            if !cur_rects.contains_key(k) {
                keys_changed.insert(k.clone());
            }
        }
    }

    let active_ok = cx.update(|cx| {
        handle.read(cx).is_ok_and(|ed| {
            ed.is_index_view() && marklore_core::backlinks::same_path(&ed.file, &expected_path)
        })
    });
    if !active_ok {
        log(&format!("ix-open-trace {arg} → ERROR active note left requested index view"));
        return;
    }
    let settled = settled_ms.unwrap_or(content_ms);
    let msg = format_open_trace_line(
        arg,
        placeholder_ms,
        content_ms,
        content_frame,
        settled,
        frames,
        cap,
        max_delta,
        &moved,
        &keys_changed,
    );
    log(&msg);
}

const WAIT_TIMEOUT_SECS: u64 = 15;

pub(super) async fn wait_start_idle(
    root: gpui::WindowHandle<Shell>,
    any: AnyWindowHandle,
    cx: &mut AsyncApp,
) {
    let start = std::time::Instant::now();
    cx.update(|cx| draw(any, cx));
    loop {
        let ready = cx.update(|cx| {
            root.read(cx)
                .ok()
                .is_none_or(|s| s.start_contents.read(cx).is_idle())
        });
        if ready {
            cx.update(|cx| draw(any, cx));
            log(&format!("start-wait → {:.2}ms", start.elapsed().as_secs_f64() * 1000.0));
            return;
        }
        if start.elapsed() > Duration::from_secs(WAIT_TIMEOUT_SECS) {
            log("start-wait → ERROR timed out");
            return;
        }
        cx.background_executor().timer(STEP_INTERVAL).await;
        cx.update(|cx| draw(any, cx));
    }
}

pub(super) async fn wait_idle(
    root: gpui::WindowHandle<Shell>,
    any: AnyWindowHandle,
    cx: &mut AsyncApp,
) {
    let start = std::time::Instant::now();
    loop {
        let ready = cx.update(|cx| {
            let Ok(shell) = root.read(cx) else { return true };
            if shell.tree_ops_busy() {
                return false;
            }
            let Some(ed_ent) = shell.editor() else { return true };
            let ed = ed_ent.read(cx);
            let Some(ix) = &ed.index_view else { return true };
            let folder_done = ix
                .folder
                .as_ref()
                .is_none_or(|f| matches!(f.status, LoadStatus::Ready | LoadStatus::Error) && !f.stale);
            folder_done
                && ix.folder_task.is_none()
                && ix.excerpt_task.is_none()
                && ix.excerpt_queue.is_empty()
                && ix.status_task.is_none()
        && ix.status_queue.is_empty()
                && ix.relocate_task.is_none()
                && ix.sub_tasks.is_empty()
        });
        if ready {
            cx.update(|cx| draw(any, cx));
            log(&format!("ix-wait → {:.2}ms", start.elapsed().as_secs_f64() * 1000.0));
            return;
        }
        if start.elapsed() > Duration::from_secs(WAIT_TIMEOUT_SECS) {
            log("ix-wait → ERROR timed out");
            return;
        }
        cx.background_executor().timer(STEP_INTERVAL).await;
        cx.update(|cx| draw(any, cx));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::indexview::EntryRowData;
    use std::path::PathBuf;

    fn dummy_entry(ix_id: &str) -> IndexSlot {
        IndexSlot::Entry(Box::new(EntryRowData {
            ix_id: ix_id.into(),
            level: 1,
            line: Some(0),
            line_start: Some(0),
            entry_index: Some(0),
            href: "A.md".into(),
            title: "A".into(),
            folder_name: None,
            written: "A.md".into(),
            rest: String::new(),
            excerpt_key: None,
            is_folder: false,
            missing: false,
            can_create_missing: false,
            can_unify: false,
            expandable: false,
            closed: false,
            default_closed: false,
            fold_key: String::new(),
            total_count: 0,
            own_folder: true,
            child_path: None,
            child_name: None,
            owner_folder: PathBuf::from("/kb"),
            first_top_in_run: true,
            ancestor_rails: Vec::new(),
            block_ix: None,
            run_idx: None,
            run_entry_ord: None,
        }))
    }

    #[test]
    fn open_trace_capture_validation_rejects_empty_missing_rows_and_unknown_keys() {
        let slots = vec![
            IndexSlot::Prose {
                block_ix: 0,
                space_above: 0.0,
            },
            dummy_entry("own:2"),
        ];
        let vp = Some((0.0, 250.0));
        assert!(validate_open_trace_capture(&slots, &BTreeMap::new(), vp).is_err());

        // Short prose block leaves viewport space uncovered -> error when 0 rows painted.
        let mut short_prose = BTreeMap::new();
        short_prose.insert("prose:0".into(), (10.0, 40.0));
        assert!(validate_open_trace_capture(&slots, &short_prose, vp).is_err());

        // Tall prose block filling the viewport before the first entry slot is valid and reports no_visible_rows.
        let mut tall_prose = BTreeMap::new();
        tall_prose.insert("prose:0".into(), (10.0, 300.0));
        assert_eq!(
            validate_open_trace_capture(&slots, &tall_prose, vp),
            Ok(OpenTraceCapture {
                rows: 0,
                prose: 1,
                visible_rows: 0,
                no_visible_rows: true,
            })
        );

        let mut unknown = BTreeMap::new();
        unknown.insert("row:ghost".into(), (40.0, 72.0));
        assert!(validate_open_trace_capture(&slots, &unknown, vp).is_err());

        // Row painted entirely below viewport reports no_visible_rows = true.
        let mut offscreen_row = BTreeMap::new();
        offscreen_row.insert("prose:0".into(), (10.0, 40.0));
        offscreen_row.insert("row:own:2".into(), (300.0, 332.0));
        assert_eq!(
            validate_open_trace_capture(&slots, &offscreen_row, vp),
            Ok(OpenTraceCapture {
                rows: 1,
                prose: 1,
                visible_rows: 0,
                no_visible_rows: true,
            })
        );

        let mut valid = BTreeMap::new();
        valid.insert("prose:0".into(), (10.0, 36.0));
        valid.insert("row:own:2".into(), (40.0, 72.0));
        assert_eq!(
            validate_open_trace_capture(&slots, &valid, vp),
            Ok(OpenTraceCapture {
                rows: 1,
                prose: 1,
                visible_rows: 1,
                no_visible_rows: false,
            })
        );
    }

    #[test]
    fn open_trace_line_reports_placeholder_and_content_separately() {
        let cap = OpenTraceCapture {
            rows: 5,
            prose: 1,
            visible_rows: 5,
            no_visible_rows: false,
        };
        let empty = BTreeSet::new();
        let warm = format_open_trace_line(
            "_目录.md",
            None,
            1.25,
            1,
            3.50,
            4,
            cap,
            0.0,
            &empty,
            &empty,
        );
        assert_eq!(
            warm,
            "ix-open-trace _目录.md → placeholder=none content=1.25ms(f1) settled=3.50ms frames=4 rows=5 prose=1 max_delta=0.00px moved=0 keys_changed=0"
        );

        let cold = format_open_trace_line(
            "_目录.md",
            Some(0.80),
            18.40,
            2,
            24.00,
            5,
            cap,
            0.0,
            &empty,
            &empty,
        );
        assert_eq!(
            cold,
            "ix-open-trace _目录.md → placeholder=0.80ms content=18.40ms(f2) settled=24.00ms frames=5 rows=5 prose=1 max_delta=0.00px moved=0 keys_changed=0"
        );
    }

    #[test]
    fn loading_placeholder_drawn_requires_visible_nonempty_loading_slot() {
        let vp = Some((0.0, 400.0));
        // Folded/suppressed loading slot paints nothing -> false.
        assert!(!loading_placeholder_drawn(&[], vp));
        // Zero-height rect -> false.
        assert!(!loading_placeholder_drawn(&[(10.0, 10.0)], vp));
        // Overdraw-only rect below viewport -> false.
        assert!(!loading_placeholder_drawn(&[(410.0, 448.0)], vp));
        // Visible rect inside viewport -> true.
        assert!(loading_placeholder_drawn(&[(40.0, 78.0)], vp));
        // First visible + second below viewport -> true.
        assert!(loading_placeholder_drawn(&[(40.0, 78.0), (450.0, 488.0)], vp));
    }
}
