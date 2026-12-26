//! Link-target autocomplete picker under `linkbox` (`src/link-picker.js`,
//! `src/link-picker.css`), showing library notes and headings/anchors with
//! keyboard navigation and click picking.

use std::cell::Cell;
use std::rc::Rc;

use gpui::prelude::*;
use gpui::{
    AnyElement, Bounds, Context, Focusable, FontWeight, MouseButton, Pixels, Point, ScrollHandle,
    Size, Window, div, px, size,
};
#[cfg(test)]
use gpui::point;
use marklore_core::backlinks::{
    LinkPickerItem, LinkPickerKind, LinkPickerNote, encode_link_path, filter_link_picker, merge_live_self_target,
};

use crate::editor::Editor;
use crate::find::SearchField;
use crate::floating::{FloatSpec, Side, mount_in_window, place_floating, record_bounds};
use crate::shell_style::{elevation, layout, radius, space, ui_font};

pub struct LinkPickerState {
    pub open: bool,
    pub targets: Vec<LinkPickerNote>,
    pub items: Vec<LinkPickerItem>,
    pub active: Option<usize>,
    /// The label the last choice put in the insert form: the next one may replace it.
    pub(crate) filled_label: Option<String>,
    pub scroll: ScrollHandle,
    pub bounds: Rc<Cell<Option<Bounds<Pixels>>>>,
    #[cfg(feature = "shot")]
    pub(crate) row_bounds: Rc<std::cell::RefCell<Vec<Option<Bounds<Pixels>>>>>,
}

impl Default for LinkPickerState {
    fn default() -> Self {
        Self {
            open: false,
            targets: Vec::new(),
            items: Vec::new(),
            active: None,
            filled_label: None,
            scroll: ScrollHandle::new(),
            bounds: Rc::new(Cell::new(None)),
            #[cfg(feature = "shot")]
            row_bounds: Rc::new(std::cell::RefCell::new(Vec::new())),
        }
    }
}

/// Extracts live headings and explicit anchors from the active note's in-memory text
/// so unsaved, standalone, and untitled notes offer `#anchor` targets immediately.
pub(crate) fn live_self_target(file: &std::path::Path, text: &str) -> LinkPickerNote {
    let body = text.strip_prefix('\u{feff}').unwrap_or(text);
    let label = if file.as_os_str().is_empty() {
        std::borrow::Cow::Borrowed("untitled.md")
    } else {
        file.to_string_lossy()
    };
    let parsed = marklore_index::parse::parse_note(body, &label);
    LinkPickerNote {
        name: file
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default(),
        rel: String::new(),
        anchors: parsed
            .anchors
            .iter()
            .filter(|a| a.heading.is_none())
            .take(300)
            .map(crate::backlinks::anchor_from_index)
            .collect(),
        unavailable: false,
    }
}

pub(crate) fn next_selectable_picker_item(
    items: &[LinkPickerItem],
    current: Option<usize>,
    down: bool,
) -> Option<usize> {
    use crate::ctxmenu::{ListEdge, ListStep, step_list_cursor};
    let step = ListStep::By(if down { 1 } else { -1 });
    step_list_cursor(current, step, items.len(), |i| !items[i].unavailable, ListEdge::Wrap)
}

fn place_link_picker(box_origin: Bounds<Pixels>, item_count: usize, vp: Size<Pixels>) -> (Point<Pixels>, f32, f32) {
    let clamp = layout::POPUP_CLAMP_MARGIN;
    let max_w = 320.0f32.max((f32::from(vp.width) - f32::from(box_origin.left()) - clamp).min(460.0));
    let max_h = (f32::from(vp.height) * 0.5).min(320.0);
    let est_h = (space::S2 + item_count as f32 * crate::shell_style::ui_scale().row_h).min(max_h);
    let mut origin = place_floating(FloatSpec {
        gap: space::S1,
        inside: false,
        flip_on_overflow: true,
        ..FloatSpec::in_window(box_origin, size(px(max_w), px(est_h)), vp, Side::Below)
    })
    .origin;
    origin.y = origin.y.max(px(clamp));
    (origin, max_w, max_h)
}

impl Editor {
    pub(crate) fn render_link_query_field(&self, window: &Window, cx: &gpui::App) -> gpui::Stateful<gpui::Div> {
        let focused = self.link_input.read(cx).is_focused(window);
        SearchField::new("linkbox-input-box", self.link_input.clone(), focused)
            .floating_bar()
            .render(cx)
            .w(px(260.0))
    }

    pub(crate) fn link_picker_bounds(&self) -> Option<Bounds<Pixels>> {
        self.link_picker
            .open
            .then(|| self.link_picker.bounds.get())
            .flatten()
    }

    pub(crate) fn open_link_picker(&mut self, cx: &mut Context<Self>) {
        let live_text = self.note_text();
        let live_self = live_self_target(&self.file, &live_text);
        let targets = if self.file.as_os_str().is_empty() {
            vec![live_self]
        } else if let Some(lib) = &self.library_index {
            merge_live_self_target(lib.read(cx).link_targets(&self.file), live_self)
        } else {
            vec![live_self]
        };
        self.link_picker.targets = targets;
        self.link_picker.filled_label = None;
        self.refresh_link_picker(cx);
    }

    /// The target in the link field. The `#` that lists the headings of a note
    /// is not part of it when no heading follows.
    pub(crate) fn link_field_target(&self, cx: &gpui::App) -> String {
        let text = self.link_input.read(cx).committed_text();
        let text = text.trim();
        let note = text.strip_suffix('#').filter(|note| {
            !note.is_empty()
                && self.link_picker.targets.iter().any(|n| !n.unavailable && encode_link_path(&n.rel) == *note)
        });
        note.unwrap_or(text).to_string()
    }

    pub(crate) fn refresh_link_picker(&mut self, cx: &mut Context<Self>) {
        self.close_contents_peek(crate::linkpreview::ContentsSurface::LinkPicker, cx);
        let query = self.link_input.read(cx).committed_text().into_owned();
        let items = filter_link_picker(&self.link_picker.targets, &query);
        self.link_picker.open = !items.is_empty();
        self.link_picker.items = items;
        self.link_picker.active = None;
        if !self.link_picker.open {
            self.link_picker.bounds.set(None);
        }
        cx.notify();
    }

    pub(crate) fn close_link_picker(&mut self, cx: &mut Context<Self>) {
        self.close_contents_peek(crate::linkpreview::ContentsSurface::LinkPicker, cx);
        if self.link_picker.open {
            self.link_picker.open = false;
            self.link_picker.active = None;
            self.link_picker.bounds.set(None);
            cx.notify();
        }
    }

    pub(crate) fn step_link_picker(&mut self, down: bool, cx: &mut Context<Self>) {
        if !self.link_picker.open
            || self.link_picker.items.is_empty()
            || self.link_input.read(cx).marked.is_some()
        {
            return;
        }
        let next = next_selectable_picker_item(&self.link_picker.items, self.link_picker.active, down);
        self.link_picker.active = next;
        if let Some(ix) = next {
            self.link_picker.scroll.scroll_to_item(ix);
        }
        cx.notify();
    }

    pub(crate) fn choose_link_picker(
        &mut self,
        ix: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.link_input.read(cx).marked.is_some() {
            return;
        }
        let Some(item) = self.link_picker.items.get(ix).cloned() else {
            return;
        };
        if item.unavailable {
            return;
        }
        let current_val = self.link_input.read(cx).committed_text().into_owned();
        if item.kind == LinkPickerKind::Note && current_val != item.href {
            let with_hash = format!("{}#", item.href);
            self.link_input.update(cx, |inp, cx| inp.set_text(&with_hash, cx));
            self.fill_toolbar_link_label(item.title.as_ref(), cx);
            self.refresh_link_picker(cx);
            if !self.link_picker.open || self.link_picker.items.is_empty() {
                self.link_input.update(cx, |inp, cx| inp.set_text(&item.href, cx));
                self.close_link_picker(cx);
            }
            return;
        }
        // An anchor (or a note chosen twice) fills the field and closes the
        // list; Enter then applies the link, as in Electron's insert form.
        self.link_input.update(cx, |inp, cx| inp.set_text(&item.href, cx));
        self.fill_toolbar_link_label(item.title.as_ref(), cx);
        self.close_link_picker(cx);
        let focus = self.link_input.read(cx).focus_handle(cx);
        window.focus(&focus, cx);
    }

    /// The same keyboard-selected rows can also live inside the insert form.
    pub(crate) fn render_link_picker_list(
        &self,
        max_h: f32,
        popup_bounds: crate::floating::BoundsCell,
        avoid_bounds: Option<crate::floating::BoundsCell>,
        above_modal: bool,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<gpui::Div> {
        let p = crate::theme::palette();
        #[cfg(feature = "shot")]
        {
            let mut rb = self.link_picker.row_bounds.borrow_mut();
            rb.clear();
            rb.resize(self.link_picker.items.len(), None);
        }
        let mut list = div()
            .id("link-picker-list")
            .max_h(px(max_h - crate::shell_style::space::S2))
            .overflow_y_scroll()
            .track_scroll(&self.link_picker.scroll)
            .flex()
            .flex_col();

        let md = crate::shell_style::ui_scale().md;
        let xs = crate::shell_style::ui_scale().xs;
        let peek_entity = self.note_peek();
        let list_id = cx.entity_id();
        for (ix, item) in self.link_picker.items.iter().enumerate() {
            let is_active = self.link_picker.active == Some(ix);
            let pad_l = crate::shell_style::space::S2
                + (item.level.saturating_sub(1) as f32) * crate::shell_style::space::S2;
            let title_col = if item.kind == LinkPickerKind::Explicit {
                p.backlink_snippet_fg
            } else {
                p.ink
            };
            let title_weight = if item.kind == LinkPickerKind::Note {
                FontWeight::SEMIBOLD
            } else {
                FontWeight::NORMAL
            };
            let (peek_row, peek_lit) = if !item.unavailable
                && let Some(pk) = peek_entity
                && let Some((path, anchor)) = crate::links::resolve_note_target_lexical(&self.file, &item.href)
            {
                let key = format!("linkpicker:{ix}:{}", item.href);
                let root = self.library_root_for_path(&path, cx);
                let row = crate::linkpreview::ContentsRow::new(pk, list_id, &key, &path, root, cx).map(|r| {
                    r.with_location(anchor.map_or(
                        crate::linkpreview::PeekLocation::Top,
                        crate::linkpreview::PeekLocation::Anchor,
                    ))
                    .in_popup(
                        crate::linkpreview::ContentsSurface::LinkPicker,
                        popup_bounds.clone(),
                        avoid_bounds.clone(),
                        above_modal,
                    )
                });
                (row, self.prose_peek.is_contents_source(&key))
            } else {
                (None, false)
            };
            let mut row = div()
                .id(("link-option", ix))
                .children(crate::dialog::focus_target(above_modal && is_active))
                .relative()
                .h(px(crate::shell_style::ui_scale().row_h))
                .pl(px(pad_l))
                .pr(px(crate::shell_style::space::S2))
                .rounded(px(crate::shell_style::radius::SM))
                .flex()
                .flex_row()
                .items_center()
                .gap(px(crate::shell_style::space::S2))
                .child(
                    div()
                        .min_w_0()
                        .overflow_hidden()
                        .text_ellipsis()
                        .whitespace_nowrap()
                        .text_size(px(md.size))
                        .line_height(px(md.line_height))
                        .font_weight(title_weight)
                        .text_color(title_col)
                        .child(item.title.clone()),
                )
                .when(!item.detail.is_empty(), |d| {
                    d.child(
                        div()
                            .ml_auto()
                            .flex_none()
                            .max_w(px(180.0))
                            .overflow_hidden()
                            .text_ellipsis()
                            .whitespace_nowrap()
                            .text_size(px(xs.size))
                            .line_height(px(xs.line_height))
                            .text_color(p.muted)
                            .child(item.detail.clone()),
                    )
                });
            #[cfg(feature = "shot")]
            {
                let rb = self.link_picker.row_bounds.clone();
                row = row.child(
                    gpui::canvas(
                        |_, _, _| (),
                        move |bounds, _, _, _| {
                            if let Some(slot) = rb.borrow_mut().get_mut(ix) {
                                *slot = Some(bounds);
                            }
                        },
                    )
                    .absolute()
                    .inset_0(),
                );
            }
            row = if item.unavailable {
                row.opacity(0.45).cursor(gpui::CursorStyle::Arrow)
            } else {
                let ed_weak = cx.weak_entity();
                row.cursor_pointer()
                    .when(is_active || peek_lit, |d| d.bg(p.hover))
                    .hover(move |s| s.bg(p.hover))
                    .when_some(peek_row, |d, pr| {
                        pr.follow_with(d, move |on, _, cx| {
                            if on {
                                let _ = ed_weak.update(cx, |e, cx| e.watch_peek(cx));
                            }
                        })
                    })
                    .on_mouse_down(MouseButton::Left, cx.listener(move |e, _, window, cx| {
                        cx.stop_propagation();
                        e.choose_link_picker(ix, window, cx);
                    }))
            };
            list = list.child(row);
        }

        list.child(crate::smooth_scroll::wheel_for_handle(
            "link-picker-smooth",
            self.link_picker.scroll.clone(),
            None,
        ))
    }

    pub(crate) fn render_link_picker(
        &self,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        if !self.link_picker.open || self.link_picker.items.is_empty() {
            return None;
        }
        let box_state = self.link_box.as_ref()?;
        let p = crate::theme::palette();

        // The list hangs off the box: it waits until the box is measured and placed.
        box_state.slot.measured()?;
        let box_origin = box_state.bounds.get()?;
        let min_w = 320.0f32;
        let (origin, max_w, max_h) = place_link_picker(
            box_origin,
            self.link_picker.items.len(),
            window.viewport_size(),
        );

        let list = self.render_link_picker_list(
            max_h,
            self.link_picker.bounds.clone(),
            Some(box_state.bounds.clone()),
            false,
            cx,
        );

        let panel = elevation::apply_depth(
            div()
                .id("link-picker")
                .occlude()
                .min_w(px(min_w))
                .max_w(px(max_w))
                .max_h(px(max_h))
                .p(px(space::S1))
                .rounded(px(radius::MD))
                .bg(p.paper)
                .text_color(p.ink)
                .font(ui_font(cx)),
            elevation::Elevation::L2,
            crate::theme::current(),
        )
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(list)
            .child(record_bounds(self.link_picker.bounds.clone(), Some("link-picker")));

        Some(mount_in_window(origin, elevation::z::FLOAT_CARD, panel))
    }

    #[cfg(feature = "shot")]
    pub(crate) fn link_picker_ime_debug(&self, cx: &gpui::App) -> String {
        let inp = self.link_input.read(cx);
        let items: Vec<String> = self
            .link_picker
            .items
            .iter()
            .map(|it| format!("{}=>{}", it.title, it.href))
            .collect();
        format!(
            "open={} active={:?} count={} text={:?} committed={:?} marked={:?} items=[{}]",
            self.link_picker.open,
            self.link_picker.active,
            self.link_picker.items.len(),
            inp.text,
            inp.committed_text(),
            inp.marked,
            items.join(",")
        )
    }

    #[cfg(feature = "shot")]
    pub(crate) fn commit_link_input_composition(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> String {
        use gpui::EntityInputHandler as _;
        self.link_input.update(cx, |inp, cx| inp.unmark_text(window, cx));
        self.link_picker_ime_debug(cx)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    #[test]
    fn live_self_target_parses_unsaved_standalone_and_untitled_headings() {
        let unsaved = "\u{feff}# Live Title\n\n## Unsaved Section\n\n<a id=\"mark\"></a>\n\n**Pinned**\n";
        let standalone = live_self_target(Path::new("standalone.md"), unsaved);
        assert_eq!(standalone.name, "standalone.md");
        assert_eq!(standalone.rel, "");
        let items = filter_link_picker(&[standalone], "#");
        assert_eq!(
            items.iter().map(|i| i.href.as_str()).collect::<Vec<_>>(),
            vec!["#live-title", "#unsaved-section", "#mark"]
        );

        let untitled = live_self_target(Path::new(""), "# Draft\n\n## Next\n");
        assert_eq!(untitled.name, "");
        assert_eq!(untitled.rel, "");
        assert!(filter_link_picker(std::slice::from_ref(&untitled), "").is_empty());
        let unt_items = filter_link_picker(&[untitled], "#");
        assert_eq!(
            unt_items.iter().map(|i| i.href.as_str()).collect::<Vec<_>>(),
            vec!["#draft", "#next"]
        );
    }

    #[test]
    fn cross_drive_uri_from_picker_resolves_through_link_resolver_and_skips_unavailable() {
        let from = Path::new(r"C:\Lib1\hub.md");
        let target = Path::new(r"E:\Other Drive\note 1.md");
        let rel = marklore_core::backlinks::link_picker_rel(from, target).unwrap();
        let note = LinkPickerNote {
            name: "note 1.md".into(),
            rel,
            anchors: Vec::new(),
            unavailable: false,
        };
        let items = filter_link_picker(&[note], "");
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].href, "file:///E:/Other%20Drive/note%201.md");

        #[cfg(windows)]
        match crate::links::resolve_link(from, &items[0].href) {
            crate::links::ResolvedLink::MissingNote { path, .. }
            | crate::links::ResolvedLink::Note { path, .. } => {
                assert_eq!(path, Path::new(r"E:\Other Drive\note 1.md"));
            }
            other => panic!("expected cross-drive note resolution, got {other:?}"),
        }
        let (decoded, _) = crate::links::split_link(&items[0].href);
        assert_eq!(decoded, "file:///E:/Other Drive/note 1.md");

        let mix = vec![
            LinkPickerItem {
                href: String::new(),
                label: "unc".into(),
                kind: LinkPickerKind::Note,
                title: "unc".into(),
                detail: "不可链接".into(),
                level: 0,
                unavailable: true,
            },
            LinkPickerItem {
                href: "ok.md".into(),
                label: "ok".into(),
                kind: LinkPickerKind::Note,
                title: "ok".into(),
                detail: "ok.md".into(),
                level: 0,
                unavailable: false,
            },
        ];
        assert_eq!(next_selectable_picker_item(&mix, None, true), Some(1));
        assert_eq!(next_selectable_picker_item(&mix, Some(1), true), Some(1));
        assert_eq!(next_selectable_picker_item(&mix[..1], None, true), None);
    }

    #[test]
    fn committed_text_ignores_active_ime_preedit_when_filtering_picker() {
        let targets = vec![
            LinkPickerNote {
                name: "alpha.md".into(),
                rel: "alpha.md".into(),
                anchors: Vec::new(),
                unavailable: false,
            },
            LinkPickerNote {
                name: "beta.md".into(),
                rel: "beta.md".into(),
                anchors: Vec::new(),
                unavailable: false,
            },
        ];
        // While preedit `"alp"` is unmarked (marked = Some(0..3)), committed text stays empty.
        let preedit_query = crate::find::committed_input_text("alp", &Some(0..3));
        assert_eq!(preedit_query, "");
        assert_eq!(filter_link_picker(&targets, &preedit_query).len(), 2);

        // Once committed, filtering narrows to `"alpha.md"`.
        let committed_query = crate::find::committed_input_text("alp", &None);
        assert_eq!(committed_query, "alp");
        let filtered = filter_link_picker(&targets, &committed_query);
        assert_eq!(filtered.len(), 1);
        assert_eq!(filtered[0].href, "alpha.md");
    }

    #[test]
    fn characterize_link_picker_stepping_policy() {
        let row = |href: &str, unavailable: bool| LinkPickerItem {
            href: href.into(),
            label: href.into(),
            kind: LinkPickerKind::Note,
            title: href.into(),
            detail: href.into(),
            level: 0,
            unavailable,
        };

        let empty: [LinkPickerItem; 0] = [];
        assert_eq!(next_selectable_picker_item(&empty, None, true), None);
        assert_eq!(next_selectable_picker_item(&empty, None, false), None);
        assert_eq!(next_selectable_picker_item(&empty, Some(0), true), None);

        let all_off = [row("u0", true), row("u1", true)];
        assert_eq!(next_selectable_picker_item(&all_off, None, true), None);
        assert_eq!(next_selectable_picker_item(&all_off, None, false), None);
        assert_eq!(next_selectable_picker_item(&all_off, Some(0), true), None);

        let single = [row("only", false)];
        assert_eq!(next_selectable_picker_item(&single, None, true), Some(0));
        assert_eq!(next_selectable_picker_item(&single, None, false), Some(0));
        assert_eq!(next_selectable_picker_item(&single, Some(0), true), Some(0));
        assert_eq!(next_selectable_picker_item(&single, Some(0), false), Some(0));

        let mixed = [
            row("u0", true),
            row("a1", false),
            row("u2", true),
            row("a3", false),
            row("u4", true),
        ];
        assert_eq!(next_selectable_picker_item(&mixed, None, true), Some(1));
        assert_eq!(next_selectable_picker_item(&mixed, None, false), Some(3));
        assert_eq!(next_selectable_picker_item(&mixed, Some(1), true), Some(3));
        assert_eq!(next_selectable_picker_item(&mixed, Some(3), true), Some(1));
        assert_eq!(next_selectable_picker_item(&mixed, Some(3), false), Some(1));
        assert_eq!(next_selectable_picker_item(&mixed, Some(1), false), Some(3));
        assert_eq!(next_selectable_picker_item(&mixed, Some(2), true), Some(3));
        assert_eq!(next_selectable_picker_item(&mixed, Some(2), false), Some(1));
        assert_eq!(next_selectable_picker_item(&mixed, Some(99), true), Some(1));
    }

    #[test]
    fn characterize_link_picker_placement() {
        use gpui::size;
        let b = |x: f32, y: f32, w: f32, h: f32| Bounds::new(point(px(x), px(y)), size(px(w), px(h)));
        let vp = size(px(1000.0), px(800.0));

        // Room below (3 items -> est_h = 8 + 3 * 28 = 92; 4 px gap below link box).
        assert_eq!(
            place_link_picker(b(120.0, 200.0, 280.0, 36.0), 3, vp),
            (point(px(120.0), px(240.0)), 460.0, 320.0)
        );

        // No room below (736 + 4 + 92 = 832 >= 792): flips above (700 - 92 - 4 = 604).
        assert_eq!(
            place_link_picker(b(120.0, 700.0, 280.0, 36.0), 3, vp),
            (point(px(120.0), px(604.0)), 460.0, 320.0)
        );

        // Near left and right window edges: clamped inside 8 px margin; right edge shrinks max_w to 320.
        assert_eq!(
            place_link_picker(b(2.0, 200.0, 280.0, 36.0), 3, vp),
            (point(px(8.0), px(240.0)), 460.0, 320.0)
        );
        assert_eq!(
            place_link_picker(b(750.0, 200.0, 220.0, 36.0), 3, vp),
            (point(px(672.0), px(240.0)), 320.0, 320.0)
        );

        // Long 20-item list (est_h capped at max_h = 320): fits below near top, flips above lower down.
        assert_eq!(
            place_link_picker(b(120.0, 200.0, 280.0, 36.0), 20, vp),
            (point(px(120.0), px(240.0)), 460.0, 320.0)
        );
        assert_eq!(
            place_link_picker(b(120.0, 500.0, 280.0, 36.0), 20, vp),
            (point(px(120.0), px(176.0)), 460.0, 320.0)
        );

        // Tight 1000x650 window where neither Below (690 > 642) nor Above (6 < 8) fits: flips above and clamps at 8 px.
        assert_eq!(
            place_link_picker(b(120.0, 326.0, 280.0, 44.0), 11, size(px(1000.0), px(650.0))),
            (point(px(120.0), px(8.0)), 460.0, 320.0)
        );
    }

    #[cfg(feature = "shot")]
    #[test]
    fn characterize_link_picker_window_geometry_keys_and_focus() {
        use gpui::{prelude::*, size};
        use std::path::PathBuf;

        struct Host(gpui::Entity<Editor>);
        impl gpui::Render for Host {
            fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
                div().size_full().child(self.0.clone())
            }
        }

        let mut cx = gpui::TestAppContext::single();
        cx.update(|cx| {
            cx.set_reduce_motion(true);
            crate::editor::bind_keys(cx);
            crate::find::bind_keys(cx);
        });
        let (host, vcx) = cx.add_window_view(|_, cx| {
            let ed = crate::editor::state_tests::test_editor(
                PathBuf::from("/lib/hub.md"),
                "# Alpha\n\n## Beta\n\nBody word.\n",
                cx,
            );
            cx.observe(&ed, |_, _, cx| cx.notify()).detach();
            Host(ed)
        });
        vcx.simulate_resize(size(px(1000.0), px(800.0)));
        vcx.run_until_parked();

        let ed = vcx.update(|_, cx| host.read(cx).0.clone());
        vcx.update(|w, cx| {
            ed.update(cx, |e, cx| {
                e.set_mode(crate::modes::Mode::Edit, w, cx);
                let p2 = marklore_core::edit::TextPath::top(2);
                e.anchor = Some(marklore_core::edit::Caret { path: p2.clone(), at: 0 });
                e.caret = marklore_core::edit::Caret { path: p2, at: 4 };
                assert!(e.open_link_box(w, cx));
                // Before the link box's first paint, its slot is unmeasured so picker bounds wait.
                assert!(e.link_box.as_ref().unwrap().slot.measured().is_none());
                assert!(e.link_picker_bounds().is_none());
                e.link_input.update(cx, |inp, cx| inp.set_text("", cx));
                e.link_picker.targets = vec![
                    LinkPickerNote {
                        name: "unc.md".into(),
                        rel: String::new(),
                        anchors: Vec::new(),
                        unavailable: true,
                    },
                    LinkPickerNote {
                        name: "alpha.md".into(),
                        rel: "alpha.md".into(),
                        anchors: Vec::new(),
                        unavailable: false,
                    },
                    LinkPickerNote {
                        name: "beta.md".into(),
                        rel: "beta.md".into(),
                        anchors: Vec::new(),
                        unavailable: false,
                    },
                ];
                e.refresh_link_picker(cx);
            });
        });
        vcx.run_until_parked();
        // Frame 1 measured the link box invisibly, while the picker waited for that measurement.
        vcx.update(|_, cx| {
            let e = ed.read(cx);
            assert!(e.link_box.as_ref().unwrap().slot.measured().is_some());
            assert!(e.link_picker_bounds().is_none());
        });
        vcx.update(|w, _| w.refresh());
        vcx.run_until_parked();

        // Frame 2: measured link box -> picker lands 4 px below, aligned to left edge; link_input keeps focus.
        let (box_b, picker_b) = vcx.update(|w, cx| {
            let e = ed.read(cx);
            assert!(e.link_input.read(cx).focus_handle(cx).is_focused(w));
            let bb = e.link_box.as_ref().unwrap().bounds.get().expect("link box painted");
            let pb = e.link_picker_bounds().expect("link picker painted");
            (bb, pb)
        });
        let round_px = |v: Pixels| px(f32::from(v).round());
        assert_eq!(
            picker_b.origin,
            point(round_px(box_b.origin.x), round_px(box_b.bottom() + px(4.0)))
        );

        // Arrows wrap past disabled item 0 (items: [0=unavailable, 1=alpha.md, 2=beta.md]); input keeps focus.
        vcx.simulate_keystrokes("down");
        assert_eq!(vcx.update(|_, cx| ed.read(cx).link_picker.active), Some(1));
        vcx.simulate_keystrokes("up");
        assert_eq!(vcx.update(|_, cx| ed.read(cx).link_picker.active), Some(2));
        vcx.simulate_keystrokes("down");
        assert_eq!(vcx.update(|_, cx| ed.read(cx).link_picker.active), Some(1));
        assert!(vcx.update(|w, cx| ed.read(cx).link_input.read(cx).focus_handle(cx).is_focused(w)));

        // Home/End stay inside the text input rather than changing picker selection.
        vcx.simulate_keystrokes("home");
        assert_eq!(vcx.update(|_, cx| ed.read(cx).link_picker.active), Some(1));
        vcx.simulate_keystrokes("end");
        assert_eq!(vcx.update(|_, cx| ed.read(cx).link_picker.active), Some(1));

        // Enter chooses active note target (no anchors -> fills "alpha.md" and closes picker); input keeps focus.
        vcx.simulate_keystrokes("enter");
        vcx.run_until_parked();
        vcx.update(|w, cx| {
            let e = ed.read(cx);
            assert!(!e.link_picker.open);
            assert_eq!(e.link_input.read(cx).text, "alpha.md");
            assert!(e.link_input.read(cx).focus_handle(cx).is_focused(w));
        });

        // Reopen picker near bottom-right and test flip-above + Escape dismissal keeping link_input focused.
        vcx.update(|_, cx| {
            ed.update(cx, |e, cx| {
                e.link_input.update(cx, |inp, cx| inp.set_text("", cx));
                if let Some(lb) = &mut e.link_box {
                    lb.anchor_rect = Bounds::new(point(px(760.0), px(720.0)), size(px(80.0), px(24.0)));
                    lb.slot.reset();
                }
                e.refresh_link_picker(cx);
            });
        });
        vcx.run_until_parked();
        vcx.update(|w, _| w.refresh());
        vcx.run_until_parked();
        let (low_box, low_picker) = vcx.update(|_, cx| {
            let e = ed.read(cx);
            (
                e.link_box.as_ref().unwrap().bounds.get().unwrap(),
                e.link_picker_bounds().unwrap(),
            )
        });
        assert_eq!(round_px(low_picker.bottom()), round_px(low_box.top() - px(4.0)));
        assert!(low_picker.right() <= px(1000.0 - 8.0));

        // First Escape closes only the suggestion list; link_input keeps focus.
        vcx.simulate_keystrokes("escape");
        vcx.run_until_parked();
        vcx.update(|w, cx| {
            let e = ed.read(cx);
            assert!(!e.link_picker.open);
            assert!(e.link_box.is_some());
            assert!(e.link_input.read(cx).focus_handle(cx).is_focused(w));
        });

        // Second Escape closes the link box and returns focus to the editor.
        vcx.simulate_keystrokes("escape");
        vcx.run_until_parked();
        vcx.update(|w, cx| {
            let e = ed.read(cx);
            assert!(e.link_box.is_none());
            assert!(e.focus.is_focused(w));
        });
    }

    #[test]
    fn pin_link_picker_matching_order_unicode_mixed_case_and_cap() {
        use marklore_core::backlinks::{AnchorInfo, AnchorKind};

        let mut targets = vec![
            LinkPickerNote {
                name: "unc.md".into(),
                rel: String::new(),
                anchors: Vec::new(),
                unavailable: true,
            },
            LinkPickerNote {
                name: "Äpfel Guide.md".into(),
                rel: "Docs/Äpfel Guide.md".into(),
                anchors: Vec::new(),
                unavailable: false,
            },
            LinkPickerNote {
                name: "第一章 导论.md".into(),
                rel: "第一章 导论.md".into(),
                anchors: vec![
                    AnchorInfo {
                        id: "梯度下降".into(),
                        kind: AnchorKind::Heading,
                        level: 2,
                        label: "梯度下降".into(),
                        heading: None,
                    },
                    AnchorInfo {
                        id: "aepfel-sec".into(),
                        kind: AnchorKind::Heading,
                        level: 2,
                        label: "Äpfel Section".into(),
                        heading: None,
                    },
                    AnchorInfo {
                        id: "mark-1".into(),
                        kind: AnchorKind::Explicit,
                        level: 0,
                        label: String::new(),
                        heading: None,
                    },
                ],
                unavailable: false,
            },
        ];
        for i in 0..8 {
            targets.push(LinkPickerNote {
                name: format!("Extra{i}.md"),
                rel: format!("Extra{i}.md"),
                anchors: Vec::new(),
                unavailable: false,
            });
        }

        // Empty query returns first 8 eligible entries in targets order (including unavailable row 0).
        let empty_items = filter_link_picker(&targets, "");
        assert_eq!(empty_items.len(), 8);
        assert!(empty_items[0].unavailable);
        assert_eq!(empty_items[1].title, "Äpfel Guide");
        assert_eq!(empty_items[2].title, "第一章 导论");
        assert_eq!(empty_items[7].title, "Extra4");

        // Mixed-case query matches both note titles/paths and heading anchors, notes first then anchors.
        let aepfel = filter_link_picker(&targets, "äPfEl");
        assert_eq!(
            aepfel.iter().map(|i| i.title.as_str()).collect::<Vec<_>>(),
            vec!["Äpfel Guide", "Äpfel Section"]
        );

        let cjk = filter_link_picker(&targets, "导论");
        assert_eq!(cjk.len(), 1);
        assert_eq!(cjk[0].title, "第一章 导论");

        // Note#anchor queries match Unicode and mixed-case headings in anchor order.
        let all_anchors = filter_link_picker(&targets, "第一章 导论.md#");
        assert_eq!(
            all_anchors.iter().map(|i| i.title.as_str()).collect::<Vec<_>>(),
            vec!["梯度下降", "Äpfel Section", "◇ mark-1"]
        );
        let cjk_anchor = filter_link_picker(&targets, "第一章 导论.md#梯度");
        assert_eq!(cjk_anchor.len(), 1);
        assert_eq!(cjk_anchor[0].title, "梯度下降");
        let mixed_anchor = filter_link_picker(&targets, "第一章 导论.md#ÄPFEL");
        assert_eq!(mixed_anchor.len(), 1);
        assert_eq!(mixed_anchor[0].title, "Äpfel Section");
    }

    /// A note with headings, chosen and confirmed: a link to the note itself, with
    /// its name as the label, unless one of its headings is chosen after it.
    #[cfg(feature = "shot")]
    #[test]
    fn a_note_confirmed_without_a_heading_links_to_the_note() {
        use crate::find::FindInputEvent;
        use marklore_core::backlinks::{AnchorInfo, AnchorKind};
        use marklore_core::edit::{Caret, TextPath};

        // (in the insert form, typed, rows chosen one after the other, link written)
        for (in_form, typed, chosen, link) in [
            (false, "my", 1, "[Body](my%20guide.md)"),
            (false, "my", 2, "[Body](my%20guide.md#intro)"),
            (false, "#", 0, "[Body](#)"),
            (true, "my", 1, "[my guide](my%20guide.md)"),
            (true, "my", 2, "[Intro](my%20guide.md#intro)"),
        ] {
            let mut cx = gpui::TestAppContext::single();
            let (ed, vcx) = cx.add_window_view(|_, cx| {
                let style = crate::editor::state_tests::test_style();
                Editor::from_text("/lib/hub.md".into(), "Body word.\n".into(), None, style, "test", 18, Default::default(), cx)
            });
            vcx.simulate_resize(size(px(1000.0), px(800.0)));
            vcx.run_until_parked();
            vcx.update(|w, cx| {
                ed.update(cx, |e, cx| {
                    e.set_mode(crate::modes::Mode::Edit, w, cx);
                    e.caret = Caret { path: TextPath::top(0), at: 4 };
                    if in_form {
                        e.open_toolbar_form_by_name("link", w, cx).unwrap();
                    } else {
                        e.anchor = Some(Caret { path: TextPath::top(0), at: 0 });
                        assert!(e.open_link_box(w, cx));
                    }
                    e.link_picker.targets = vec![LinkPickerNote {
                        name: "my guide.md".into(),
                        rel: "my guide.md".into(),
                        anchors: vec![AnchorInfo {
                            id: "intro".into(),
                            kind: AnchorKind::Heading,
                            level: 1,
                            label: "Intro".into(),
                            heading: None,
                        }],
                        unavailable: false,
                    }];
                    e.link_input.update(cx, |inp, cx| inp.set_text(typed, cx));
                    e.refresh_link_picker(cx);
                    for _ in 0..chosen {
                        e.choose_link_picker(0, w, cx);
                    }
                    e.on_link_input_event(FindInputEvent::Submit, w, cx);
                })
            });
            vcx.run_until_parked();
            let text = ed.read_with(vcx, |e, _| e.note_text());
            assert!(text.contains(link), "{link}: {text}");
        }
    }

    #[cfg(feature = "shot")]
    #[test]
    fn pin_link_picker_ime_clear_and_tab_focus() {
        use gpui::{EntityInputHandler as _, prelude::*, size};
        use std::path::PathBuf;

        struct Host(gpui::Entity<Editor>);
        impl gpui::Render for Host {
            fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
                div().size_full().child(self.0.clone())
            }
        }

        let mut cx = gpui::TestAppContext::single();
        cx.update(|cx| {
            cx.set_reduce_motion(true);
            crate::editor::bind_keys(cx);
            crate::find::bind_keys(cx);
        });
        let (host, vcx) = cx.add_window_view(|_, cx| {
            let ed = crate::editor::state_tests::test_editor(
                PathBuf::from("/lib/hub.md"),
                "# Alpha\n\nBody word.\n",
                cx,
            );
            cx.observe(&ed, |_, _, cx| cx.notify()).detach();
            Host(ed)
        });
        vcx.simulate_resize(size(px(1000.0), px(800.0)));
        vcx.run_until_parked();

        let ed = vcx.update(|_, cx| host.read(cx).0.clone());
        vcx.update(|w, cx| {
            ed.update(cx, |e, cx| {
                e.set_mode(crate::modes::Mode::Edit, w, cx);
                let p1 = marklore_core::edit::TextPath::top(1);
                e.anchor = Some(marklore_core::edit::Caret { path: p1.clone(), at: 0 });
                e.caret = marklore_core::edit::Caret { path: p1, at: 4 };
                assert!(e.open_link_box(w, cx));
                e.link_input.update(cx, |inp, cx| inp.set_text("", cx));
                e.link_picker.targets = vec![
                    LinkPickerNote {
                        name: "Äpfel Guide.md".into(),
                        rel: "Äpfel Guide.md".into(),
                        anchors: Vec::new(),
                        unavailable: false,
                    },
                    LinkPickerNote {
                        name: "第一章 导论.md".into(),
                        rel: "第一章 导论.md".into(),
                        anchors: Vec::new(),
                        unavailable: false,
                    },
                ];
                e.refresh_link_picker(cx);
            });
        });
        vcx.run_until_parked();
        vcx.update(|w, _| w.refresh());
        vcx.run_until_parked();

        // 1. IME composition: uncommitted preedit leaves picker unfiltered and blocks Down/Tab;
        // Escape cancels preedit only, keeping both picker and link box open.
        vcx.update(|w, cx| {
            let inp = ed.read(cx).link_input.clone();
            inp.update(cx, |f, cx| f.replace_and_mark_text_in_range(None, "daolun", None, w, cx));
        });
        vcx.run_until_parked();
        vcx.simulate_keystrokes("down tab");
        vcx.run_until_parked();
        vcx.update(|w, cx| {
            let e = ed.read(cx);
            assert_eq!(e.link_picker.items.len(), 2);
            assert_eq!(e.link_picker.active, None);
            assert!(e.link_input.read(cx).is_focused(w));
        });
        vcx.simulate_keystrokes("escape");
        vcx.run_until_parked();
        vcx.update(|w, cx| {
            let e = ed.read(cx);
            assert!(e.link_box.is_some());
            assert!(e.link_picker.open);
            assert_eq!(e.link_input.read(cx).text, "");
            assert!(e.link_input.read(cx).is_focused(w));
        });

        // Commit Unicode query "导论" -> filters to 1 item; Ctrl+A Backspace clears and restores 2 items.
        vcx.update(|w, cx| {
            let inp = ed.read(cx).link_input.clone();
            inp.update(cx, |f, cx| f.replace_text_in_range(None, "导论", w, cx));
        });
        vcx.run_until_parked();
        assert_eq!(vcx.update(|_, cx| ed.read(cx).link_picker.items.len()), 1);

        vcx.simulate_keystrokes("ctrl-a backspace");
        vcx.run_until_parked();
        assert_eq!(vcx.update(|_, cx| ed.read(cx).link_picker.items.len()), 2);

        // Tab / Shift+Tab steps out of link_input to Apply button and back into link_input.
        vcx.simulate_keystrokes("tab");
        vcx.run_until_parked();
        vcx.update(|w, cx| {
            let e = ed.read(cx);
            assert!(!e.link_input.read(cx).is_focused(w));
            assert!(e.link_box.as_ref().unwrap().focus.is_focused(w));
        });
        vcx.simulate_keystrokes("shift-tab");
        vcx.run_until_parked();
        assert!(vcx.update(|w, cx| ed.read(cx).link_input.read(cx).is_focused(w)));
    }

    #[cfg(feature = "shot")]
    #[test]
    fn link_picker_row_previews_beside_popup_keeps_keys_and_blocks_behind() {
        use std::path::PathBuf;
        use gpui::{Modifiers, VisualTestContext, size};
        use crate::linkpreview::ContentsSurface;
        use crate::shell_style::motion;

        struct TempDir(PathBuf);
        impl Drop for TempDir {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }

        let dir = TempDir(std::env::temp_dir().join(format!(
            "marklore-linkpicker-peek-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        )));
        let folder = dir.0.join("Vault");
        std::fs::create_dir_all(&folder).unwrap();
        let folder = folder.canonicalize().unwrap_or(folder);
        let hub = folder.join("hub.md");
        let a_path = folder.join("a.md");
        std::fs::write(&hub, "# Hub\n\nBody word.\n").unwrap();
        std::fs::write(&a_path, "# Alpha\n\nAlpha text.\n").unwrap();
        std::fs::write(folder.join("b.md"), "# Beta\n\nBeta text.\n").unwrap();

        let mut cx = gpui::TestAppContext::single();
        cx.update(|cx| {
            cx.set_reduce_motion(true);
            crate::editor::bind_keys(cx);
            crate::shell::bind_keys(cx);
            crate::find::bind_keys(cx);
        });
        let style = crate::initial_text_style(&crate::settings::current(), 1280.0);
        let settings_path = dir.0.join("settings.cfg");
        let (shell, vcx) = cx.add_window_view(move |window, cx| {
            window.set_scroll_layers(false);
            crate::shell::Shell::new(Some(hub), Default::default(), style, "test-linkpicker-peek", 18, settings_path, window, cx)
        });
        vcx.simulate_resize(size(px(1280.0), px(800.0)));
        vcx.run_until_parked();
        let ed = vcx.update(|_, cx| shell.read(cx).editor().cloned().expect("editor open"));
        vcx.update(|w, cx| {
            ed.update(cx, |e, cx| {
                e.set_mode(crate::modes::Mode::Edit, w, cx);
                let p1 = marklore_core::edit::TextPath::top(1);
                e.anchor = Some(marklore_core::edit::Caret { path: p1.clone(), at: 0 });
                e.caret = marklore_core::edit::Caret { path: p1, at: 4 };
                assert!(e.open_link_box(w, cx));
                e.link_input.update(cx, |inp, cx| inp.set_text("", cx));
                e.link_picker.targets = vec![
                    LinkPickerNote { name: "a.md".into(), rel: "a.md".into(), anchors: Vec::new(), unavailable: false },
                    LinkPickerNote { name: "b.md".into(), rel: "b.md".into(), anchors: Vec::new(), unavailable: false },
                ];
                e.refresh_link_picker(cx);
            });
        });
        vcx.run_until_parked();
        vcx.update(|w, _| w.refresh());
        vcx.run_until_parked();

        let overlaps = |a: Bounds<Pixels>, b: Bounds<Pixels>| {
            a.left() < b.right() && a.right() > b.left() && a.top() < b.bottom() && a.bottom() > b.top()
        };
        let rest = |vcx: &mut VisualTestContext, time| {
            vcx.executor().advance_clock(time);
            vcx.run_until_parked();
        };
        let ctrl = Modifiers { control: true, ..Default::default() };
        let (row0, picker_b, box_b) = vcx.update(|_, cx| {
            let e = ed.read(cx);
            let s = shell.read(cx);
            assert!(s.is_peek_blocked(cx));
            let r0 = e.link_picker.row_bounds.borrow()[0].expect("row 0 painted");
            let pb = e.link_picker_bounds().expect("picker painted");
            let bb = e.link_box.as_ref().unwrap().bounds.get().expect("link box painted");
            assert!(!s.allows_contents_peek(ContentsSurface::Page, r0.center(), cx));
            assert!(s.allows_contents_peek(ContentsSurface::LinkPicker, r0.center(), cx));
            (r0, pb, bb)
        });

        // Hover without Ctrl opens nothing.
        vcx.simulate_mouse_move(row0.center(), None, Modifiers::default());
        rest(vcx, motion::LINK_PREVIEW_CTRL * 2);
        assert!(!vcx.update(|_, cx| shell.read(cx).note_peek().read(cx).is_visible()));

        // Ctrl opens the preview beside the picker and link box, without stealing focus or keys.
        vcx.simulate_modifiers_change(ctrl);
        rest(vcx, motion::LINK_PREVIEW_CTRL);
        vcx.update(|w, cx| w.draw(cx).clear(cx));
        let card_b = vcx.update(|w, cx| {
            let s = shell.read(cx);
            let pk = s.note_peek().read(cx);
            assert!(pk.is_visible());
            assert!(pk.is_surface_active(ContentsSurface::LinkPicker));
            assert_eq!(pk.active_path(), Some(a_path.as_path()));
            let e = ed.read(cx);
            assert!(e.link_input.read(cx).is_focused(w));
            pk.card_bounds().expect("card painted")
        });
        assert!(!overlaps(card_b, picker_b));
        assert!(!overlaps(card_b, box_b));
        assert!(!overlaps(card_b, row0));

        // Arrow keys keep stepping the picker while the preview is open.
        vcx.simulate_keystrokes("down");
        assert_eq!(vcx.update(|_, cx| ed.read(cx).link_picker.active), Some(0));
        vcx.simulate_keystrokes("down");
        assert_eq!(vcx.update(|_, cx| ed.read(cx).link_picker.active), Some(1));

        // Escape closes the card first while keeping the picker open.
        vcx.simulate_modifiers_change(Modifiers::default());
        vcx.simulate_keystrokes("escape");
        vcx.run_until_parked();
        vcx.update(|_, cx| {
            assert!(!shell.read(cx).note_peek().read(cx).is_visible());
            assert!(ed.read(cx).link_picker.open);
        });

        // After visiting the card the same input receives the next character.
        vcx.simulate_mouse_move(point(px(2.0), px(2.0)), None, Modifiers::default());
        vcx.simulate_keystrokes("a");
        let first = vcx.update(|w, cx| {
            w.draw(cx).clear(cx);
            let e = ed.read(cx);
            assert_eq!(e.link_input.read(cx).text, "a");
            e.link_picker.row_bounds.borrow()[0].expect("filtered row painted")
        });
        vcx.simulate_mouse_move(first.center(), None, ctrl);
        rest(vcx, motion::LINK_PREVIEW_CTRL);
        vcx.simulate_modifiers_change(Modifiers::default());
        vcx.simulate_keystrokes("f2");
        assert!(vcx.update(|w, cx| shell.read(cx).note_peek().read(cx).is_card_focused(w)));
        vcx.simulate_keystrokes("escape");
        vcx.update(|w, cx| {
            w.draw(cx).clear(cx);
            assert!(!shell.read(cx).note_peek().read(cx).is_visible());
            assert!(ed.read(cx).link_input.read(cx).is_focused(w));
        });
        vcx.simulate_keystrokes(".");
        assert_eq!(vcx.update(|_, cx| ed.read(cx).link_input.read(cx).text.clone()), "a.");
        vcx.simulate_keystrokes("ctrl-a backspace");
        vcx.run_until_parked();

        // Closing the picker also closes an open card from its rows.
        vcx.simulate_mouse_move(point(px(2.0), px(2.0)), None, Modifiers::default());
        vcx.simulate_mouse_move(row0.center(), None, ctrl);
        rest(vcx, motion::LINK_PREVIEW_CTRL);
        assert!(vcx.update(|_, cx| shell.read(cx).note_peek().read(cx).is_surface_active(ContentsSurface::LinkPicker)));
        vcx.update(|_, cx| ed.update(cx, |e, cx| e.close_link_picker(cx)));
        vcx.run_until_parked();
        assert!(!vcx.update(|_, cx| shell.read(cx).note_peek().read(cx).is_visible()));

        // A modal dialog blocks LinkPicker previews as well.
        vcx.update(|w, cx| {
            ed.update(cx, |e, cx| {
                e.refresh_link_picker(cx);
                e.open_dialog(
                    crate::dialog::ModalDialog {
                        title: "Wait".into(),
                        message: "Modal".into(),
                        buttons: Vec::new(),
                        default_ix: 0,
                        cancel_ix: 0,
                    },
                    w,
                    cx,
                );
            });
        });
        vcx.run_until_parked();
        assert!(!vcx.update(|_, cx| shell.read(cx).allows_contents_peek(ContentsSurface::LinkPicker, row0.center(), cx)));
    }
}
