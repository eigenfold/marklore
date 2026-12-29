use gpui::App;

use crate::rawdraw::hscroll;
use super::ActiveWindow;

pub(super) fn try_step(handle: &ActiveWindow, cmd: &str, _arg: &str, cx: &mut App) -> Option<Result<String, String>> {
    try_step!(cmd;
        "table-layout-audit" => {
            let ed = handle.read(cx)?;
            let tables = ed.visible_tables();
            if tables.is_empty() {
                return Ok("no visible tables".into());
            }
            let list_w = f32::from(ed.list.viewport_bounds().size.width);
            let col_w = crate::settings::current().column_width_px(f32::from(ed.style.size));
            let base_w = if list_w > 1.0 {
                col_w.min((list_w - crate::shell_style::layout::NOTE_PAD_X * 2.0).max(120.0))
            } else {
                col_w
            };
            let scope = ed.table_hits.scope_id();
            let mut out = Vec::new();
            for (path, boxes) in tables {
                let indent = if path.steps.is_empty() {
                    ed.places.get(path.block).map_or(0.0, |p| p.indent)
                } else {
                    0.0
                };
                let pane_inner_w = (base_w - indent).max(120.0);
                let total_w: f32 = boxes.cols.iter().map(|w| f32::from(*w)).sum();
                let min_col_w = boxes.cols.iter().map(|w| f32::from(*w)).fold(f32::MAX, f32::min);
                let col_str: Vec<String> = boxes.cols.iter().map(|w| format!("{:.1}", f32::from(*w))).collect();

                let mut split_words = 0usize;
                let mut examples: Vec<String> = Vec::new();
                for (cell_path, (_, layout)) in &ed.painted {
                    if cell_path.block != path.block
                        || cell_path.steps != path.steps
                        || cell_path.cell.is_none()
                    {
                        continue;
                    }
                    let text = &layout.flat.text;
                    for pair in layout.lines.windows(2) {
                        let split = pair[0].range.end;
                        if split == 0 || split >= text.len() || pair[1].range.start != split {
                            continue;
                        }
                        let prev = text[..split].chars().next_back();
                        let next = text[split..].chars().next();
                        if let (Some(a), Some(b)) = (prev, next)
                            && a.is_ascii_alphanumeric()
                            && b.is_ascii_alphanumeric()
                        {
                            split_words += 1;
                            if examples.len() < 4 {
                                let lo = text[..split]
                                    .rfind(|c: char| !c.is_ascii_alphanumeric())
                                    .map_or(0, |i| i + text[i..].chars().next().map_or(1, char::len_utf8));
                                let hi = text[split..]
                                    .find(|c: char| !c.is_ascii_alphanumeric())
                                    .map_or(text.len(), |i| split + i);
                                examples.push(format!("{}/{}", &text[lo..split], &text[split..hi]));
                            }
                        }
                    }
                }

                let key = format!("table:{scope}:{path:?}");
                let snap = hscroll::snapshot(&key);
                let hscroll_shown = snap.as_ref().is_some_and(|s| s.shown);
                let hscroll_offset = snap.as_ref().map_or(0.0, |s| s.offset_x);
                let hscroll_max = snap.as_ref().map_or(0.0, |s| s.max_x);
                let view_w = boxes.view.map(|b| f32::from(b.size.width)).unwrap_or(pane_inner_w);
                let clipped_no_scroll = total_w > pane_inner_w + 1.0 && !hscroll_shown;
                let reaches_last_col = total_w <= pane_inner_w + 1.0
                    || (hscroll_shown && view_w + hscroll_max + 2.0 >= total_w);

                out.push(format!(
                    "block={} total={:.1} pane={:.1} min_col={:.1} cols=[{}] splits={} [{}] hscroll={} off={:.1} max={:.1} view={:.1} clipped_no_scroll={} reaches_last={}",
                    path.block,
                    total_w,
                    pane_inner_w,
                    if min_col_w == f32::MAX { 0.0 } else { min_col_w },
                    col_str.join(","),
                    split_words,
                    examples.join(","),
                    hscroll_shown,
                    hscroll_offset,
                    hscroll_max,
                    view_w,
                    clipped_no_scroll,
                    reaches_last_col,
                ));
            }
            Ok(out.join(" | "))
        },
        "image-container-audit" => {
            let ed = handle.read(cx)?;
            let pane_right = f32::from(ed.list.viewport_bounds().right()) - crate::shell_style::layout::NOTE_PAD_X;
            let mut items: Vec<_> = ed.painted.iter().collect();
            items.sort_by(|(a, _), (b, _)| a.cmp(b));
            let mut out = Vec::new();
            for (path, (bounds, layout)) in items {
                let rects = layout.image_rects(bounds.origin);
                if rects.is_empty() {
                    continue;
                }
                let box_w = f32::from(bounds.size.width);
                let box_right = f32::from(bounds.right());
                for (ix, rect) in rects.into_iter().enumerate() {
                    let img_w = f32::from(rect.size.width);
                    let img_right = f32::from(rect.right());
                    let ok = img_w <= box_w + 0.5 && img_right <= pane_right + 0.5 && img_right <= box_right + 0.5;
                    out.push(format!(
                        "b{}:{:?}#{} img_w={:.1} box_w={:.1} img_right={:.1} box_right={:.1} pane_right={:.1} ok={}",
                        path.block,
                        path.steps,
                        ix,
                        img_w,
                        box_w,
                        img_right,
                        box_right,
                        pane_right,
                        ok,
                    ));
                }
            }
            if out.is_empty() {
                Ok("no painted images".into())
            } else {
                Ok(out.join(" | "))
            }
        },
    )
}
