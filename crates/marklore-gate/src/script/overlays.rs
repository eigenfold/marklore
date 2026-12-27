use gpui::prelude::*;
use gpui::{AnyWindowHandle, App, Modifiers, MouseMoveEvent, Pixels, PlatformInput, point, px};
use super::{ActiveWindow, send};
use super::mouse::{MOUSE, mouse, point_of};

pub(super) async fn preview_land_trace(
    handle: &super::ActiveWindow,
    any: AnyWindowHandle,
    arg: &str,
    cx: &mut gpui::AsyncApp,
) {
    trace_preview_landing(handle, any, "preview-land-trace", arg, false, cx).await;
}

pub(super) async fn preview_trigger_trace(
    handle: &super::ActiveWindow,
    any: AnyWindowHandle,
    arg: &str,
    cx: &mut gpui::AsyncApp,
) {
    trace_preview_landing(handle, any, "preview-trigger-trace", arg, true, cx).await;
}

async fn trace_preview_landing(
    handle: &super::ActiveWindow,
    any: AnyWindowHandle,
    cmd: &str,
    arg: &str,
    immediate: bool,
    cx: &mut gpui::AsyncApp,
) {
    use crate::log;
    let mut parts = arg.split_whitespace();
    let Some(label) = parts.next() else {
        log(&format!("{cmd} → ERROR expected <label> [first_png] [target_png]"));
        return;
    };
    let first_png = parts.next().map(str::to_string);
    let target_png = parts.next().map(str::to_string);

    let start = std::time::Instant::now();
    if immediate {
        let trig_res: Result<(), String> = cx.update(|cx| {
            handle
                .update(cx, |ed, _, cx| {
                    let p0 = point_of(ed, label, false)?;
                    let p1 = point_of(ed, label, true)?;
                    ed.trigger_link_preview_at(point((p0.x + p1.x) / 2.0, p0.y), cx)
                })
                .and_then(|r| r)
        });
        if let Err(e) = trig_res {
            log(&format!("{cmd} {label} → ERROR {e}"));
            return;
        }
    } else {
        let hover_res = cx.update(|cx| super::overlays::try_step(handle, "hover-link", label, cx));
        match hover_res {
            Some(Ok(_)) => {}
            Some(Err(e)) => {
                log(&format!("{cmd} {label} → ERROR {e}"));
                return;
            }
            None => {
                log(&format!("{cmd} {label} → ERROR hover-link missing"));
                return;
            }
        }
    }

    let mut first_visible_ms: Option<f64> = None;
    let mut first_loaded_ms: Option<f64> = None;
    let mut target_ms: Option<f64> = None;
    let mut loading_frames = 0usize;
    let mut wrong_frames = 0usize;
    let mut first_top: Option<(usize, f32)> = None;
    let mut first_y: Option<f32> = None;
    let mut final_y: Option<f32> = None;
    let mut laid_out: Option<(usize, usize)> = None;
    let mut aligned_streak = 0usize;
    let mut prev_y: Option<f32> = None;
    let mut captured_first = false;

    for _ in 0..300 {
        cx.background_executor().timer(std::time::Duration::from_millis(16)).await;
        cx.update(|cx| super::draw(any, cx));
        let now_ms = start.elapsed().as_secs_f64() * 1000.0;

        #[allow(clippy::type_complexity)]
        let snap = cx.update(|cx| {
            handle.0.read(cx).ok().map(|s| {
                let lp = s.note_peek().read(cx);
                let timing = lp.timing();
                if let Some(loaded) = lp.loaded() {
                    let top = loaded.list.logical_scroll_top();
                    let range = loaded.list.laid_out_item_range();
                    let vb = loaded.list.viewport_bounds();
                    let nested = loaded.target_path.as_ref().is_some_and(|p| !p.steps.is_empty());
                    let tb = loaded.target_bounds.get();
                    let rb = loaded.target_block.and_then(|ix| loaded.list.bounds_for_item(ix));
                    let target_top_y = if nested {
                        tb.map(|b| f32::from(b.origin.y))
                    } else {
                        tb.or(rb).map(|b| f32::from(b.origin.y))
                    };
                    let desired_y = f32::from(vb.origin.y) + crate::shell_style::space::S4;
                    let in_view = target_top_y.is_some_and(|y| {
                        y >= f32::from(vb.origin.y) - 1.0 && y <= f32::from(vb.bottom())
                    });
                    (
                        lp.is_visible(),
                        true,
                        loaded.target_block,
                        loaded.target_path.clone(),
                        (top.item_ix, f32::from(top.offset_in_item)),
                        (range.start, range.end),
                        if in_view { target_top_y } else { None },
                        desired_y,
                        f32::from(vb.size.height),
                        lp.status().to_string(),
                        timing,
                    )
                } else {
                    (
                        lp.is_visible(),
                        false,
                        None,
                        None,
                        (0, 0.0),
                        (0, 0),
                        None,
                        0.0,
                        0.0,
                        lp.status().to_string(),
                        timing,
                    )
                }
            })
        });

        let Some((
            visible,
            has_loaded,
            target_block,
            _target_path,
            top,
            range,
            target_y,
            desired_y,
            vb_h,
            status,
            timing,
        )) = snap
        else {
            continue;
        };

        if visible && first_visible_ms.is_none() {
            first_visible_ms = Some(now_ms);
        }
        if visible && !has_loaded {
            loading_frames += 1;
        }
        if visible && has_loaded {
            if first_loaded_ms.is_none() {
                first_loaded_ms = Some(now_ms);
                first_top = Some(top);
                first_y = target_y;
                laid_out = Some(range);
                if let Some(ref png) = first_png {
                    let _ = cx.update(|cx| {
                        let img = cx
                            .update_window(any, |_, window, _| window.render_to_image())
                            .map_err(|e| e.to_string())?
                            .map_err(|e| e.to_string())?;
                        img.save(png).map_err(|e| e.to_string())
                    });
                }
                captured_first = true;
            }
            if target_block.is_none() {
                // Missing anchor or no anchor: landed at top immediately.
                target_ms.get_or_insert(now_ms);
                final_y = target_y;
                if captured_first {
                    if let Some(ref png) = target_png {
                        let _ = cx.update(|cx| {
                            let img = cx
                                .update_window(any, |_, window, _| window.render_to_image())
                                .map_err(|e| e.to_string())?
                                .map_err(|e| e.to_string())?;
                            img.save(png).map_err(|e| e.to_string())
                        });
                    }
                    log(&format!(
                        "{cmd} {label} → visible_ms={:.1} loaded_ms={:.1} target_ms={:.1} loading_frames={loading_frames} wrong_frames={wrong_frames} target=None first_top={}@{:.1} laid_out={}..{} status={status:?} read={:.2}ms parse={:.2}ms resolve={:.2}ms hints={:.2}ms ui={:.2}ms cache={} bg={}",
                        first_visible_ms.unwrap_or(0.0),
                        first_loaded_ms.unwrap_or(0.0),
                        target_ms.unwrap_or(0.0),
                        first_top.map(|t| t.0).unwrap_or(0),
                        first_top.map(|t| t.1).unwrap_or(0.0),
                        laid_out.map(|r| r.0).unwrap_or(0),
                        laid_out.map(|r| r.1).unwrap_or(0),
                        timing.read_ms,
                        timing.parse_ms,
                        timing.resolve_ms,
                        timing.hints_ms,
                        timing.ui_apply_ms,
                        timing.cache_hit,
                        timing.off_ui_thread,
                    ));
                    return;
                }
            } else {
                let in_band = vb_h > 0.0
                    && target_y.is_some_and(|y| y >= desired_y - 2.0 && y <= desired_y + 64.0);
                let settled = in_band
                    && prev_y.zip(target_y).is_some_and(|(a, b)| (a - b).abs() <= 0.5);
                prev_y = target_y;
                if in_band {
                    if target_ms.is_none() {
                        target_ms = Some(now_ms);
                    }
                    final_y = target_y;
                    if settled {
                        aligned_streak += 1;
                    } else {
                        aligned_streak = 1;
                    }
                    if aligned_streak >= 3 && captured_first {
                        if let Some(ref png) = target_png {
                            let _ = cx.update(|cx| {
                                let img = cx
                                    .update_window(any, |_, window, _| window.render_to_image())
                                    .map_err(|e| e.to_string())?
                                    .map_err(|e| e.to_string())?;
                                img.save(png).map_err(|e| e.to_string())
                            });
                        }
                        let drift = match (first_y, final_y) {
                            (Some(a), Some(b)) => format!("{:.1}", (b - a).abs()),
                            _ => "miss".to_string(),
                        };
                        let err = final_y.map(|y| y - desired_y).unwrap_or(0.0);
                        log(&format!(
                            "{cmd} {label} → visible_ms={:.1} loaded_ms={:.1} target_ms={:.1} loading_frames={loading_frames} wrong_frames={wrong_frames} target={:?} first_top={}@{:.1} laid_out={}..{} first_y={} final_y={:.1} desired_y={:.1} err={err:+.1} drift={drift} read={:.2}ms parse={:.2}ms resolve={:.2}ms hints={:.2}ms ui={:.2}ms cache={} bg={}",
                            first_visible_ms.unwrap_or(0.0),
                            first_loaded_ms.unwrap_or(0.0),
                            target_ms.unwrap_or(0.0),
                            target_block,
                            first_top.map(|t| t.0).unwrap_or(0),
                            first_top.map(|t| t.1).unwrap_or(0.0),
                            laid_out.map(|r| r.0).unwrap_or(0),
                            laid_out.map(|r| r.1).unwrap_or(0),
                            first_y.map(|y| format!("{y:.1}")).unwrap_or_else(|| "none".into()),
                            final_y.unwrap_or(0.0),
                            desired_y,
                            timing.read_ms,
                            timing.parse_ms,
                            timing.resolve_ms,
                            timing.hints_ms,
                            timing.ui_apply_ms,
                            timing.cache_hit,
                            timing.off_ui_thread,
                        ));
                        return;
                    }
                } else {
                    aligned_streak = 0;
                    if target_ms.is_none() {
                        wrong_frames += 1;
                    }
                }
            }
        }
    }

    log(&format!(
        "{cmd} {label} → TIMEOUT visible_ms={:?} loaded_ms={:?} target_ms={:?} loading_frames={loading_frames} wrong_frames={wrong_frames} first_top={:?} first_y={:?} final_y={:?}",
        first_visible_ms, first_loaded_ms, target_ms, first_top, first_y, final_y
    ));
}

pub(super) fn try_step(handle: &ActiveWindow, cmd: &str, arg: &str, cx: &mut App) -> Option<Result<String, String>> {
    let any: AnyWindowHandle = (*handle).into();
    try_step!(cmd;
        "toolbar-click" | "toolbar-right-click" => {
            let at = handle.read(cx)?.toolbar_control_at(arg).ok_or_else(|| format!("toolbar control {arg:?} is not painted"))?;
            let point = format!("{} {}", f32::from(at.x), f32::from(at.y));
            mouse(handle, if cmd == "toolbar-click" { "click-at" } else { "right-click-at" }, &point, cx)
        },
        "toolbar-image-file" => handle.update(cx, |ed, _, _| {
            ed.img_insert.script_pick = Some(std::path::PathBuf::from(arg));
            String::new()
        }),
        "toolbar-hidden" => {
            if handle.read(cx)?.toolbar_control_at("bold").is_some() {
                Err("editing toolbar is visible".into())
            } else {
                Ok(String::new())
            }
        },
        "toolbar-viewport" => handle.update(cx, |_, window, _| {
            let size = window.viewport_size();
            format!("{:.0}x{:.0} at {:.2}x", f32::from(size.width), f32::from(size.height), window.scale_factor())
        }),
        "expect-strip" => {
            use crate::shell_style::tabs as css;
            let shell = handle.0.read(cx).map_err(|e| e.to_string())?;
            let scroll = &shell.tab_scroll;
            let label = |ix| {
                let bounds = scroll.bounds_for_item(ix).ok_or_else(|| format!("tab {ix} has no layout"))?;
                let width = f32::from(bounds.size.width) - 2. * css::BORDER;
                Ok::<_, String>(if width <= css::INITIAL_ONLY { "initial" }
                    else if width <= css::NARROW { "narrow" } else { "full" })
            };
            let left = -scroll.offset().x;
            let max = scroll.max_offset().x;
            let edge = if max <= px(css::OVERFLOW_EPSILON) { "fits" }
                else if left < px(css::OVERFLOW_EPSILON) { "start" }
                else if max - left <= px(css::OVERFLOW_EPSILON) { "end" } else { "middle" };
            let active = shell.active.ok_or("no active tab")?;
            let actual = format!("{} {} {edge}", label(0)?, label(active)?);
            if actual != arg { return Err(format!("expected {arg:?}, got {actual:?}")); }
            Ok(actual)
        },
        "tooltip-state" => handle.read(cx).map(|ed| ed.tooltip_debug_state()).map_err(|e| e.to_string()),
        "backlinks-state" => {
            let count = handle.0.read(cx).ok().and_then(|s| s.library_index.as_ref().map(|l| l.read(cx).size())).unwrap_or(0);
            handle.read(cx).map(|ed| {
                let targets: Vec<String> = ed.backlinks.targets.iter().map(|t| format!("{}:{}{}", t.block_ix, t.count, if t.has_missing { "!" } else { "" })).collect();
                let mut broken: Vec<String> = ed.backlinks.broken_links.iter().map(|(h, st)| format!("{h}:{st:?}")).collect();
                broken.sort();
                let card = match &ed.backlinks.card {
                    Some(c) => format!("open(block={},pinned={})", c.block_ix, c.pinned),
                    None => "closed".to_string(),
                };
                format!("indexed={count} targets=[{}] broken=[{}] card={card}", targets.join(","), broken.join(","))
            }).map_err(|e| e.to_string())
        },
        "open-backlinks" => handle.update(cx, |ed, window, cx| {
            let target_ix = if arg.trim().is_empty() {
                ed.backlinks.targets.first().map(|t| t.block_ix).ok_or_else(|| "no backlink targets".to_string())?
            } else {
                arg.trim().parse::<usize>().map_err(|_| format!("bad block {arg:?}"))?
            };
            let bounds = ed.backlinks.badge_hits.borrow().get(&target_ix).copied()
                .unwrap_or_else(|| gpui::Bounds::new(gpui::point(px(620.0), px(120.0)), gpui::size(px(36.0), px(18.0))));
            if let Some(focus) = ed.open_backlinks_card(target_ix, true, bounds, cx) {
                window.focus(&focus, cx);
            }
            Ok(format!("open block={target_ix}"))
        }).map_err(|e| e.to_string())?,
        "follow-backlink" => handle.update(cx, |ed, window, cx| {
            let ix: usize = if arg.trim().is_empty() { 0 } else { arg.trim().parse().map_err(|_| format!("bad index {arg:?}"))? };
            let open = ed.backlinks.card.as_ref().ok_or_else(|| "backlinks card is closed".to_string())?;
            let target = ed.backlinks.target_for_block(open.block_ix).ok_or_else(|| "target missing".to_string())?;
            let entry = target.groups.iter().flat_map(|(_, v)| v.iter()).nth(ix).cloned().ok_or_else(|| format!("entry {ix} not found"))?;
            ed.follow_backlink_entry(&entry, crate::editor::OpenDisposition::Default, window, cx);
            Ok(format!("{}#L{}C{}", entry.name, entry.line, entry.column))
        }).map_err(|e| e.to_string())?,
        "repair-state" => handle.read(cx).map(|ed| match &ed.backlinks.repair_dialog {
            Some(d) => {
                let cands: Vec<String> = d.opts.candidates.iter().map(|c| format!("{}:{:?}", c.rel, c.reason)).collect();
                format!("open title={:?} candidates=[{}] selected={:?} creatable={}", d.opts.name, cands.join(","), d.selected, d.opts.creatable)
            }
            None => "closed".to_string(),
        }).map_err(|e| e.to_string()),
        "repair-select" => handle.update(cx, |ed, _, cx| {
            let ix: usize = arg.trim().parse().map_err(|_| format!("bad index {arg:?}"))?;
            let dlg = ed.backlinks.repair_dialog.as_ref().ok_or_else(|| "repair dialog closed".to_string())?;
            if ix >= dlg.opts.candidates.len() {
                return Err(format!("candidate {ix} out of range"));
            }
            ed.select_repair_candidate(ix, cx);
            Ok(format!("selected={ix}"))
        }).map_err(|e| e.to_string())?,
        // 「显示更多」 under the backlinks card.
        "backlinks-more" => handle.update(cx, |ed, _, cx| {
            ed.show_more_backlinks(cx);
            let open = ed.backlinks.card.as_ref().ok_or_else(|| "backlinks card is closed".to_string())?;
            let total: usize = ed.backlinks.target_for_block(open.block_ix).map_or(0, |t| t.groups.iter().map(|(_, v)| v.len()).sum());
            Ok(format!("shown={}/{total}", open.shown.min(total)))
        }).map_err(|e| e.to_string())?,
        "backlinks-scroll-end" => handle.update(cx, |ed, _, cx| {
            let open = ed.backlinks.card.as_ref().ok_or_else(|| "backlinks card is closed".to_string())?;
            open.scroll.scroll_to_bottom();
            cx.notify();
            // Where the card is, for clicks on what it shows.
            Ok(open.bounds.get().map_or(String::new(), |b| {
                format!("card={:.0},{:.0} {:.0}x{:.0}", f32::from(b.origin.x), f32::from(b.origin.y), f32::from(b.size.width), f32::from(b.size.height))
            }))
        }).map_err(|e| e.to_string())?,
        "repair-action" => handle.update(cx, |ed, window, cx| {
            let act = arg.trim().to_ascii_lowercase();
            match act.as_str() {
                "cancel" => { ed.close_repair_dialog(window, cx); Ok("cancelled".to_string()) }
                "remove" => { ed.apply_repair_action(marklore_core::backlinks::RepairAction::Remove, window, cx); Ok("removed".to_string()) }
                "create" => { ed.apply_repair_action(marklore_core::backlinks::RepairAction::Create, window, cx); Ok("created".to_string()) }
                "relocate" => {
                    let to = ed.backlinks.repair_dialog.as_ref()
                        .and_then(|d| d.selected.and_then(|ix| d.opts.candidates.get(ix)))
                        .map(|c| c.path.clone())
                        .ok_or_else(|| "no selected candidate".to_string())?;
                    ed.apply_repair_action(marklore_core::backlinks::RepairAction::Relocate { to }, window, cx);
                    Ok("relocated".to_string())
                }
                _ => Err(format!("unknown repair action {arg:?}")),
            }
        }).map_err(|e| e.to_string())?,
        "linkpicker-state" => handle.read(cx).map(|ed| {
            if !ed.link_picker.open {
                return "closed".to_string();
            }
            let items: Vec<String> = ed.link_picker.items.iter().map(|it| format!("{}=>{}", it.title, it.href)).collect();
            format!("open active={:?} items=[{}]", ed.link_picker.active, items.join(","))
        }).map_err(|e| e.to_string()),
        "linkpicker-pick" => handle.update(cx, |ed, window, cx| {
            let ix: usize = arg.trim().parse().map_err(|_| format!("bad index {arg:?}"))?;
            if !ed.link_picker.open || ix >= ed.link_picker.items.len() {
                return Err(format!("linkpicker item {ix} unavailable"));
            }
            ed.choose_link_picker(ix, window, cx);
            Ok(String::new())
        }).map_err(|e| e.to_string())?,
        "hover-link" | "ctrl-hover-link" => {
            let ctrl = cmd == "ctrl-hover-link";
            let position = handle.read(cx).map_err(|e| e.to_string()).and_then(|ed| {
                let p0 = point_of(ed, arg, false)?;
                let p1 = point_of(ed, arg, true)?;
                Ok(point((p0.x + p1.x) / 2.0, p0.y))
            })?;
            MOUSE.with(|m| m.set(position));
            let modifiers = Modifiers { control: ctrl, ..Default::default() };
            send(any, PlatformInput::MouseMove(MouseMoveEvent { position, pressed_button: None, modifiers }), cx)
        },
        "preview-state" => handle.0.read(cx).map(|s| {
            let pk = s.note_peek().read(cx);
            if !pk.is_visible() {
                return Ok("closed".to_string());
            }
            let b = pk.card_bounds().map(|r| format!("{:.0},{:.0},{:.0},{:.0}", f32::from(r.origin.x), f32::from(r.origin.y), f32::from(r.size.width), f32::from(r.size.height))).unwrap_or_else(|| "none".into());
            let target = pk.loaded().and_then(|l| l.target_block);
            Ok(format!("open title={:?} status={:?} target={target:?} preview_size={} bounds={b}", pk.title(), pk.status(), pk.preview_size()))
        }).map_err(|e| e.to_string())?,
        "preview-zoom" => {
            let delta = if arg.trim() == "reset" { 0 } else { arg.trim().parse::<i16>().map_err(|_| format!("bad size delta {arg:?}"))? };
            let pk = handle.0.read(cx).map_err(|e| e.to_string())?.note_peek().clone();
            Ok(pk.update(cx, |p, cx| {
                p.step_preview_size(delta, cx);
                format!("{} px", p.preview_size())
            }))
        },
        "preview-scroll" => {
            let dy: f32 = arg.trim().parse().map_err(|_| format!("bad scroll {arg:?}"))?;
            let pk = handle.0.read(cx).map_err(|e| e.to_string())?.note_peek().clone();
            handle.0.update(cx, |_, window, cx| {
                pk.update(cx, |p, cx| p.scroll_by_dy(dy, window, cx));
                String::new()
            }).map_err(|e| e.to_string())
        },
        "preview-open" => {
            let pk = handle.0.read(cx).map_err(|e| e.to_string())?.note_peek().clone();
            handle.0.update(cx, |_, window, cx| {
                pk.update(cx, |p, cx| p.open_current(crate::editor::OpenDisposition::Default, window, cx));
                String::new()
            }).map_err(|e| e.to_string())
        },
        "theme" => {
            let next = match arg.trim() {
                "light" => crate::theme::Theme::Light,
                "dark" => crate::theme::Theme::Dark,
                _ => return Err(format!("expected light or dark, got {arg:?}")),
            };
            handle
                .0
                .update(cx, |s, w, cx| {
                    s.set_theme(next, w, cx);
                    s.theme().as_str().to_string()
                })
                .map_err(|e| e.to_string())
        },
        "theme-state" => handle
            .0
            .read(cx)
            .map(|s| s.theme().as_str().to_string())
            .map_err(|e| e.to_string()),
        "kern-probe" => {
            let family = arg.trim().to_string();
            handle
                .0
                .update(cx, |_, window, _| {
                    let shape_w = |text: &'static str, size: gpui::Pixels, kern: Option<u32>| -> f32 {
                        let mut f = gpui::font(family.clone());
                        if let Some(v) = kern {
                            f.features = crate::shell_style::font_features(&[(*b"kern", v)]);
                        }
                        let run = gpui::TextRun {
                            len: text.len(),
                            font: f,
                            color: gpui::black(),
                            background_color: None,
                            underline: None,
                            strikethrough: None,
                        };
                        f32::from(window.text_system().shape_line(text.into(), size, &[run], None).width)
                    };
                    let mut parts = Vec::new();
                    let base = crate::settings::BODY_SIZE_DEFAULT;
                    for sz_u16 in [base, base + 6] {
                        let sz = px(f32::from(sz_u16));
                        for sample in ["AVATAR", "To"] {
                            let w_def = shape_w(sample, sz, None);
                            let w_on = shape_w(sample, sz, Some(1));
                            let w_off = shape_w(sample, sz, Some(0));
                            parts.push(format!("{sample}@{sz_u16}:def={w_def:.3},on={w_on:.3},off={w_off:.3}"));
                        }
                    }
                    format!("family={family} {}", parts.join(" "))
                })
                .map_err(|e| e.to_string())
        },
        "settings-open" => handle
            .0
            .update(cx, |s, w, cx| {
                let page = if arg.trim().is_empty() {
                    None
                } else {
                    Some(
                        crate::settings_ui::PageId::from_name(arg)
                            .ok_or_else(|| format!("unknown settings page {arg:?}"))?,
                    )
                };
                s.open_settings(page, w, cx);
                let active = s
                    .settings_panel
                    .as_ref()
                    .map(|p| p.active_page.id())
                    .unwrap_or("closed");
                Ok(format!("open page={active}"))
            })
            .map_err(|e| e.to_string())?,
        "settings-close" => handle
            .0
            .update(cx, |s, w, cx| {
                s.close_settings(w, cx);
                "closed".to_string()
            })
            .map_err(|e| e.to_string()),
        "settings-page" => handle
            .0
            .update(cx, |s, w, cx| {
                let page = crate::settings_ui::PageId::from_name(arg)
                    .ok_or_else(|| format!("unknown settings page {arg:?}"))?;
                if s.settings_panel.is_none() {
                    s.open_settings(Some(page), w, cx);
                } else {
                    s.select_settings_page(page, w, cx);
                }
                Ok(format!("page={}", page.id()))
            })
            .map_err(|e| e.to_string())?,
        "settings-set" => {
            let (key, val) = arg
                .trim()
                .split_once(' ')
                .unwrap_or((arg.trim(), ""));
            handle
                .0
                .update(cx, |s, w, cx| {
                    let mut next = crate::settings::current();
                    crate::settings_ui::apply_setting_kv(&mut next, key, val)?;
                    s.apply_settings(next, w, cx);
                    if let Some(panel) = &s.settings_panel {
                        panel.sync_template_input(&crate::settings::current().property_template, w, cx);
                    }
                    Ok(format!("{key}={val}"))
                })
                .map_err(|e| e.to_string())?
        },
        "settings-search" => handle
            .0
            .update(cx, |s, w, cx| {
                if s.settings_panel.is_none() {
                    s.open_settings(None, w, cx);
                }
                let q = arg.trim();
                s.settings_search.update(cx, |f, cx| f.set_text(q, cx));
                s.on_settings_search_change(cx);
                let groups =
                    crate::settings_ui::search_rows(q, &crate::settings::current(), &s.desktop.status);
                let hits: usize = groups.iter().map(|g| g.rows.len()).sum();
                format!("groups={} hits={hits}", groups.len())
            })
            .map_err(|e| e.to_string()),
        "settings-pick-hit" => handle
            .0
            .update(cx, |s, w, cx| {
                let key = arg.trim();
                let row = crate::settings_ui::ROWS
                    .iter()
                    .find(|r| r.key == key)
                    .ok_or_else(|| format!("unknown setting row {key:?}"))?;
                if s.settings_panel.is_none() {
                    s.open_settings(Some(row.page), w, cx);
                }
                s.pick_settings_search_hit(row.page, row.key, w, cx);
                Ok(format!("page={} hit={}", row.page.id(), row.key))
            })
            .map_err(|e| e.to_string())?,
        "settings-select-open" => handle
            .0
            .update(cx, |s, w, cx| {
                let key = arg.trim();
                let row = crate::settings_ui::ROWS
                    .iter()
                    .find(|r| r.key == key)
                    .ok_or_else(|| format!("unknown setting row {key:?}"))?;
                if s.settings_panel.is_none() {
                    s.open_settings(Some(row.page), w, cx);
                    return Err("select anchor not painted yet; draw one frame first".to_string());
                }
                s.toggle_settings_select(row.key, cx);
                let count = s
                    .settings_panel
                    .as_ref()
                    .and_then(|p| p.open_select.as_ref())
                    .map(|o| o.options.len())
                    .unwrap_or(0);
                Ok(format!("select={key} options={count}"))
            })
            .map_err(|e| e.to_string())?,
        "settings-state" => handle
            .0
            .read(cx)
            .map(|s| {
                let cfg = crate::settings::current();
                let panel = match &s.settings_panel {
                    Some(p) => format!(
                        "open page={} query={:?} highlight={:?} select={:?}",
                        p.active_page.id(),
                        s.settings_search.read(cx).text,
                        p.highlighted_row,
                        p.open_select.as_ref().map(|o| o.row_key),
                    ),
                    None => "closed".to_string(),
                };
                format!(
                    "{panel} | body_size={} preview_size={} ui_size={} theme={} language={} active_lang={} typeface={} weight={} reading_style={} column_width={} table_style={} table_width={} library_placement={} outline_placement={} show_breadcrumb={} link_preview={} smooth_scroll={} type_markdown={} export_toc={} reading_format={} new_note_properties={} stamp_modified={} property_template={:?}",
                    cfg.body_size,
                    cfg.preview_size,
                    cfg.ui_size,
                    cfg.theme.as_str(),
                    cfg.language.as_str(),
                    marklore_core::i18n::lang().as_str(),
                    cfg.typeface.as_str(),
                    cfg.weight.as_setting(),
                    cfg.reading_style.as_str(),
                    cfg.column_width.as_str(),
                    cfg.table_style.as_str(),
                    cfg.table_width.as_str(),
                    cfg.library_placement.as_str(),
                    cfg.outline_placement.as_str(),
                    cfg.show_breadcrumb,
                    cfg.link_preview.as_str(),
                    cfg.smooth_scroll.as_str(),
                    cfg.type_markdown,
                    cfg.export_toc,
                    cfg.reading_format,
                    cfg.new_note_properties,
                    cfg.stamp_modified,
                    cfg.property_template,
                )
            })
            .map_err(|e| e.to_string()),
        "desktop-register" => handle
            .0
            .update(cx, |s, _, cx| {
                s.desktop.register(crate::settings::current().other_formats)?;
                cx.notify();
                Ok(s.desktop.status.markdown_summary())
            })
            .map_err(|e| e.to_string())?,
        "desktop-unregister" => handle
            .0
            .update(cx, |s, _, cx| {
                s.desktop.unregister()?;
                cx.notify();
                Ok(s.desktop.status.markdown_summary())
            })
            .map_err(|e| e.to_string())?,
        "desktop-defaults" => handle
            .0
            .update(cx, |s, _, cx| {
                s.desktop.open_defaults()?;
                cx.notify();
                Ok("ok".to_string())
            })
            .map_err(|e| e.to_string())?,
        "desktop-log" => handle
            .0
            .read(cx)
            .map(|s| s.desktop.dry_run_log().join(" | "))
            .map_err(|e| e.to_string()),
        "jumplist-state" => handle
            .0
            .read(cx)
            .map(|s| {
                let items = s.desktop.last_jump_list();
                let titles: Vec<&str> = items.iter().map(|i| i.title.as_str()).collect();
                format!("jumplist={} [{}]", items.len(), titles.join(", "))
            })
            .map_err(|e| e.to_string()),
        "dialog-state" => handle
            .read(cx)
            .map(|ed| match &ed.modal_dialog {
                Some(d) => d.debug_state(),
                None => "closed".to_string(),
            })
            .map_err(|e| e.to_string()),
        "dialog-press" => {
            let dlg = handle
                .read(cx)
                .map_err(|e| e.to_string())?
                .modal_dialog
                .clone()
                .ok_or_else(|| "dialog is closed".to_string())?;
            let ix = dlg
                .find_button(arg)
                .ok_or_else(|| format!("dialog button {arg:?} not found"))?;
            cx.update_window(any, |_, window, cx| {
                dlg.press_index(ix, window, cx);
            })
            .map_err(|e| e.to_string())?;
            Ok(String::new())
        },
        "toast-state" => handle
            .0
            .read(cx)
            .map(|s| {
                s.editor()
                    .and_then(|ed| ed.read(cx).img_insert.toast.clone())
                    .or_else(|| s.toast.as_ref().map(|t| t.message.clone()))
                    .unwrap_or_else(|| "none".to_string())
            })
            .map_err(|e| e.to_string()),
        "export-html" => handle
            .0
            .update(cx, |s, window, cx| {
                let dest = std::path::PathBuf::from(arg.trim());
                let res = s.export_html_to_path(&dest, window.scale_factor(), cx)?;
                Ok(format!("bytes={} warnings={} images={}", res.html.len(), res.warnings.len(), res.embedded_images))
            })
            .map_err(|e| e.to_string())?,
        "icon-sheet" => handle
            .0
            .update(cx, |s, _, cx| {
                s.icon_sheet = matches!(arg.trim(), "on" | "1" | "true");
                cx.notify();
                format!("icon_sheet={}", s.icon_sheet)
            })
            .map_err(|e| e.to_string()),
        "chrome-fonts" => {
            if arg.trim() == "reset" {
                crate::chromefont::clear();
                return Ok("cleared".to_string());
            }
            let ui_family = crate::shell_style::ui_font(cx).family.to_string();
            let mono_family = crate::shell_style::mono_font(cx).family.to_string();
            let reading_family = handle
                .0
                .read(cx)
                .map(|s| {
                    s.editor()
                        .map(|ed| ed.read(cx).style.font.family.to_string())
                        .unwrap_or_else(|| s.style.font.family.to_string())
                })
                .map_err(|e| e.to_string())?;
            crate::chromefont::check(&ui_family, &mono_family, &reading_family)
        },
        "winchrome-state" => {
            let (fullscreen, maximized) = handle
                .0
                .update(cx, |s, w, _| (s.is_fullscreen_ui(w), w.is_maximized()))
                .map_err(|e| e.to_string())?;
            handle
                .0
                .read(cx)
                .map(|s| {
                    let b = s.win_chrome.bounds.borrow().clone();
                    let overlap = match crate::winchrome::check_no_overlap(&b, s.last_vp_w) {
                        Ok(()) => "ok".to_string(),
                        Err(e) => format!("ERR({e})"),
                    };
                    let fb = |opt: Option<gpui::Bounds<Pixels>>| -> String {
                        match opt {
                            Some(r) => format!(
                                "({:.0},{:.0},{:.0}x{:.0})",
                                f32::from(r.origin.x),
                                f32::from(r.origin.y),
                                f32::from(r.size.width),
                                f32::from(r.size.height)
                            ),
                            None => "none".to_string(),
                        }
                    };
                    format!(
                        "own={} fs={} max={} overlap={} topbar={} drag={} tabs={} mode={} fs_btn={} min={} max_btn={} close={}",
                        crate::winchrome::own_window_controls(),
                        fullscreen,
                        maximized,
                        overlap,
                        fb(b.topbar),
                        fb(b.drag_space),
                        fb(b.tabs_strip),
                        fb(b.mode_switch),
                        fb(b.fullscreen_btn),
                        fb(b.min_btn),
                        fb(b.max_btn),
                        fb(b.close_btn),
                    )
                })
                .map_err(|e| e.to_string())
        },
        "winchrome-hittest" => {
            let (fullscreen, maximized) = handle
                .0
                .update(cx, |s, w, _| (s.is_fullscreen_ui(w), w.is_maximized()))
                .map_err(|e| e.to_string())?;
            handle
                .0
                .read(cx)
                .map(|s| -> Result<String, String> {
                    let b = s.win_chrome.bounds.borrow().clone();
                    let modal_open = s.has_l3_modal(cx);
                    let top_px = crate::shell_style::winchrome::TOP_RESIZE_FRAME_PX;
                    let tokens: Vec<&str> = arg.split_whitespace().collect();
                    if tokens.len() == 2 {
                        if let (Ok(x), Ok(y)) = (tokens[0].parse::<f32>(), tokens[1].parse::<f32>()) {
                            let pt = point(px(x), px(y));
                            let zone = crate::winchrome::hit_test_point(
                                &b,
                                pt,
                                fullscreen,
                                maximized,
                                modal_open,
                                top_px,
                            );
                            return Ok(format!(
                                "({x:.1},{y:.1})->zone={} nchittest={}",
                                zone.as_str(),
                                zone.wm_nchittest(fullscreen)
                            ));
                        }
                    }
                    let probes: Vec<&str> = if tokens.is_empty() || tokens == ["all"] {
                        vec!["top-edge", "drag", "tab0", "mode", "fs", "min", "max", "close", "editor"]
                    } else {
                        tokens
                    };
                    let mut out = Vec::with_capacity(probes.len());
                    for probe in probes {
                        let pt = match probe {
                            "top-edge" => {
                                let x = b.drag_space.map(|r| r.center().x).unwrap_or(px(s.last_vp_w * 0.5));
                                point(x, px(2.0))
                            }
                            "drag" => b.drag_space.ok_or("drag_space bounds missing")?.center(),
                            "tab0" => s
                                .tab_ext
                                .tab_bounds
                                .borrow()
                                .first()
                                .map(|(_, r)| r.center())
                                .ok_or("tab0 bounds missing")?,
                            "mode" => b.mode_switch.ok_or("mode_switch bounds missing")?.center(),
                            "fs" => b.fullscreen_btn.ok_or("fullscreen_btn bounds missing")?.center(),
                            "min" => b.min_btn.ok_or("min_btn bounds missing")?.center(),
                            "max" => b.max_btn.ok_or("max_btn bounds missing")?.center(),
                            "close" => b.close_btn.ok_or("close_btn bounds missing")?.center(),
                            "editor" => point(px(s.last_vp_w * 0.5), px(200.0)),
                            other => return Err(format!("unknown winchrome-hittest probe {other:?}")),
                        };
                        let zone = crate::winchrome::hit_test_point(
                            &b,
                            pt,
                            fullscreen,
                            maximized,
                            modal_open,
                            top_px,
                        );
                        out.push(format!(
                            "{probe}@({:.1},{:.1})->zone={} nchittest={}",
                            f32::from(pt.x),
                            f32::from(pt.y),
                            zone.as_str(),
                            zone.wm_nchittest(fullscreen)
                        ));
                    }
                    Ok(out.join(" | "))
                })
                .map_err(|e| e.to_string())?
        },
        "winchrome-title" => handle
            .0
            .read(cx)
            .map(|s| s.win_chrome.last_title.clone())
            .map_err(|e| e.to_string()),
        "winchrome-zones" => handle
            .0
            .read(cx)
            .map(|s| -> Result<String, String> {
                let topbar_h = s
                    .win_chrome
                    .bounds
                    .borrow()
                    .topbar
                    .map(|b| f32::from(b.size.height))
                    .unwrap_or(0.0);
                let ed = s.editor().ok_or("no active editor")?.read(cx);
                let insets = ed.chrome_insets.get();
                let find = match ed.find_bar_bounds() {
                    Some(b) => format!(
                        "({:.0},{:.0},{:.0}x{:.0})",
                        f32::from(b.origin.x),
                        f32::from(b.origin.y),
                        f32::from(b.size.width),
                        f32::from(b.size.height)
                    ),
                    None => "closed".to_string(),
                };
                Ok(format!(
                    "topbar_h={topbar_h:.0} left_clear={:.0} right_clear={:.0} editor_w={:.0} find={find}",
                    insets.left_toggle_clear,
                    insets.right_toggle_clear,
                    insets.editor_w,
                ))
            })
            .map_err(|e| e.to_string())?,
        "export-pdf" => handle
            .0
            .update(cx, |s, window, cx| {
                let dest = std::path::Path::new(arg.trim());
                let res = s.export_to_path(crate::export_ui::ExportAction::Pdf, dest, window.scale_factor(), cx)?;
                let bytes = std::fs::metadata(dest).map_err(|e| e.to_string())?.len();
                Ok(format!("bytes={bytes} warnings={} images={}", res.warnings.len(), res.embedded_images))
            })
            .map_err(|e| e.to_string())?,
        "tray-close" => handle.0.update(cx, |shell, window, cx| {
            shell.set_close_to_tray(true, window, cx);
            let close = shell.request_tray_close(window, cx);
            let dirty = shell.tabs.iter().filter(|tab| tab.has_changes(cx)).count();
            format!("dry_run={} close={close} hidden={} window={:?} tabs={} dirty={dirty}",
                shell.desktop.dry_run, shell.desktop.hidden_in_tray(), window.visibility(), shell.tabs.len())
        }).map_err(|e| e.to_string()),
        "tray-show" => handle.0.update(cx, |shell, _, _| {
            shell.desktop.show_from_tray();
            format!("hidden={} tabs={}", shell.desktop.hidden_in_tray(), shell.tabs.len())
        }).map_err(|e| e.to_string()),
        "app-menus" => {
            let summary = cx
                .get_menus()
                .map(|menus| {
                    let names: Vec<String> =
                        menus.iter().map(|m| m.name.to_string()).collect();
                    format!("menus={} names={}", menus.len(), names.join("|"))
                })
                .unwrap_or_else(|| "menus=0 names=".to_string());
            crate::log(&format!("app-menus: {summary}"));
            Ok(summary)
        },
        "tray-quit" => {
            handle.0.update(cx, |shell, window, cx| shell.quit_from_tray(window, cx))
                .map_err(|e| e.to_string())?;
            Ok(format!("quit requested window_open={}", handle.0.read(cx).is_ok()))
        },
        "desktop-startup" => handle.0.update(cx, |shell, _, cx| {
            match arg.trim() {
                "" => {}
                "on" => shell.desktop.set_startup(true)?,
                "off" => shell.desktop.set_startup(false)?,
                "other" => shell.desktop.status.startup = crate::desktop::LoginStatus::OtherCopy,
                "disabled" => shell.desktop.status.startup = crate::desktop::LoginStatus::Disabled,
                "manage" => shell.desktop.open_startup_settings()?,
                _ => return Err("expected on, off, other, disabled or manage".into()),
            }
            cx.notify();
            Ok(format!("dry_run={} startup={:?}", shell.desktop.dry_run, shell.desktop.status.startup))
        }).map_err(|e| e.to_string())?,
        "desktop-info" => handle.0.update(cx, |shell, _, cx| {
            let key = crate::settings_ui::ROWS.iter()
                .find(|row| row.page == crate::settings_ui::PageId::System && row.key == arg.trim())
                .ok_or_else(|| format!("unknown desktop row {arg:?}"))?.key;
            shell.show_settings_info(key, false, cx);
            Ok(format!("info={key}"))
        }).map_err(|e| e.to_string())?,
        "settings-info" => handle.0.update(cx, |shell, _, cx| {
            let target = arg.trim();
            let key = crate::settings_ui::ROWS
                .iter()
                .map(|row| row.key)
                .chain(crate::settings_ui::ai_info_keys().iter().copied())
                .find(|k| *k == target)
                .ok_or_else(|| format!("unknown settings info key {arg:?}"))?;
            shell.show_settings_info(key, false, cx);
            Ok(format!("info={key}"))
        }).map_err(|e| e.to_string())?,
        "preview-images-state" => handle
            .0
            .read(cx)
            .map(|s| match s.note_peek().read(cx).images() {
                Some(store) => {
                    let s = store.read(cx);
                    let (loaded, loading, evicted, failed, bytes) = s.stats();
                    let (done, started) = s.svg_rasters;
                    let parsed_svgs = s.parsed_svg_count();
                    format!(
                        "loaded={loaded} loading={loading} evicted={evicted} failed={failed} bytes={bytes} svg={done}/{started} parsed_svgs={parsed_svgs}"
                    )
                }
                None => "none".to_string(),
            })
            .map_err(|e| e.to_string()),
        "preview-image-grant" => handle
            .update(cx, |ed, window, cx| ed.script_preview_image_grant(arg, window, cx))
            .map_err(|e| e.to_string())?
            .map(|()| String::new()),
        "tree-lock-hold" => {
            // Holds the tree write lock for MS ms on another thread, as a slow
            // tree write would: a rewrite of FILE that changes nothing.
            let (ms, file) = arg.trim().split_once(' ').ok_or("expected MS FILE")?;
            let ms: u64 = ms.parse().map_err(|_| "expected MS FILE")?;
            let file = std::path::PathBuf::from(file.trim());
            let (held, rx) = std::sync::mpsc::channel();
            std::thread::spawn(move || {
                let _ = marklore_core::treeops::rewrite_note(&file, &file, |_| {
                    let _ = held.send(());
                    std::thread::sleep(std::time::Duration::from_millis(ms));
                    None
                });
            });
            rx.recv().map_err(|_| "lock not taken: FILE unreadable".to_string())?;
            Ok(format!("held={ms}ms"))
        },
        "scroll-x-at" => {
            let values = arg
                .split_whitespace()
                .map(str::parse::<f32>)
                .collect::<Result<Vec<_>, _>>()
                .map_err(|e| e.to_string())?;
            let [x, y, dx] = values[..] else {
                return Err("expected X Y DX".into());
            };
            let any: gpui::AnyWindowHandle = (*handle).into();
            super::send(
                any,
                gpui::PlatformInput::Scroll(gpui::ScrollEvent {
                    position: point(px(x), px(y)),
                    delta: gpui::ScrollDelta::Pixels(point(px(dx), px(0.0))),
                    modifiers: gpui::Modifiers::default(),
                    touch_phase: gpui::TouchPhase::Moved,
                    source: gpui::ScrollSource::Pointer,
                }),
                cx,
            )
        },
        "settings-inspect" => handle
            .0
            .read(cx)
            .map(|s| {
                let pages: Vec<&str> = crate::settings_ui::PageId::visible()
                    .into_iter()
                    .map(|p| p.id())
                    .collect();
                let Some(panel) = &s.settings_panel else {
                    return format!("pages={} closed", pages.join(","));
                };
                let cfg = crate::settings::current();
                let row_bounds = panel.row_bounds.borrow();
                let mut rows: Vec<(f32, f32, &str, bool, &str)> = crate::settings_ui::ROWS
                    .iter()
                    .filter_map(|r| {
                        let b = row_bounds.get(r.key)?;
                        let dis = crate::settings_ui::is_row_disabled(r, &cfg);
                        Some((f32::from(b.origin.y), f32::from(b.origin.x), r.key, dis, r.name))
                    })
                    .collect();
                rows.sort_by(|a, b| a.0.total_cmp(&b.0).then_with(|| a.1.total_cmp(&b.1)));
                let rows_str: Vec<String> = rows
                    .iter()
                    .map(|(y, x, k, dis, name)| format!("{k}@{x:.0},{y:.0}|dis={}|name={name}", usize::from(*dis)))
                    .collect();
                let mut expanded: Vec<&str> = panel.expanded_groups.iter().copied().collect();
                expanded.sort_unstable();
                let mut switches: Vec<&str> = panel.switch_anchors.borrow().keys().copied().collect();
                switches.sort_unstable();
                let mut selects: Vec<&str> = panel.select_anchors.borrow().keys().copied().collect();
                selects.sort_unstable();
                format!(
                    "pages={} page={} expanded=[{}] rows=[{}] switches=[{}] selects=[{}]",
                    pages.join(","),
                    panel.active_page.id(),
                    expanded.join(","),
                    rows_str.join(", "),
                    switches.join(","),
                    selects.join(","),
                )
            })
            .map_err(|e| e.to_string()),
        "settings-group" => {
            let mut parts = arg.trim().split_whitespace();
            let id = parts.next().unwrap_or("");
            let op = parts.next().unwrap_or("toggle");
            let group = crate::settings_ui::find_group(id)
                .filter(|g| g.collapsible)
                .ok_or_else(|| format!("unknown collapsible settings group {id:?}"))?;
            handle
                .0
                .update(cx, |s, _, cx| {
                    let panel = s
                        .settings_panel
                        .as_mut()
                        .ok_or_else(|| "settings dialog is closed".to_string())?;
                    match op {
                        "open" => {
                            panel.set_group_expanded(group.id, true);
                            panel.open_select = None;
                            panel.clear_anchors();
                            cx.notify();
                        }
                        "close" => {
                            panel.set_group_expanded(group.id, false);
                            panel.open_select = None;
                            panel.clear_anchors();
                            cx.notify();
                        }
                        "toggle" => s.toggle_settings_group(group.id, cx),
                        _ => return Err(format!("invalid settings-group op {op:?}")),
                    }
                    let expanded = s
                        .settings_panel
                        .as_ref()
                        .is_some_and(|p| p.is_group_expanded(group.id));
                    Ok(format!("group={} expanded={expanded}", group.id))
                })
                .map_err(|e| e.to_string())?
        },
    )
}
