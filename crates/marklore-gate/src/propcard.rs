// Copyright (c) 2026 Ely GPUI Component contributors (MIT License)
// Copyright (c) 2026 s1dashu (quiet-md, MIT License)
//
// In-place editing, key/value row actions, tag pills, and checkbox structure
// adapted from `Ely-GPUI-Components` (`crates/ely-core/src/forms/inline.rs`,
// `pairs.rs`, `check.rs`, `crates/ely-core/src/data_display/badge.rs`) and
// single-line input from `quiet-md` (`src/input.rs`, via `find::FindInput`).

//! Note properties card (`Block::Raw { kind: RawKind::FrontMatter }`) in the
//! editor: page title above the card when no leading H1 names the note, folded
//! date/count summary, unfolded key/value rows with icons, pills, bool toggle,
//! row removal, adding a property, and raw YAML source editing (`编辑源码`).

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use gpui::prelude::*;
use gpui::{
    AnyElement, App, Bounds, Context, CursorStyle, Entity, EntityInputHandler, FocusHandle,
    Focusable, Hsla, KeyBinding, MouseButton, MouseDownEvent, PathBuilder, Pixels, SharedString,
    Stateful, Window, actions, canvas, div, point, px, relative,
};
use marklore_core::Document;
use marklore_core::edit::{Caret, FM_TITLE_SLOT, Flat, TextPath};
use marklore_core::properties::{
    CardLayout, PropIcon, PropKind, PropertyField, add_property, card_layout, edit_text,
    format_date, kind_icon, known_property, read_properties, remove_property, set_property,
    split_frontmatter_block,
};

use crate::editor::Editor;
use crate::find::FindInputEvent;
use crate::icons::{Icon, icon};
use crate::mathedit::bounds_recorder;
use crate::textblock::{TextBlock, TextStyle};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PropEdit {
    Value {
        block: usize,
        key: String,
        orig_edit_text: String,
    },
    Title {
        block: usize,
        key: String,
        orig_text: String,
    },
    Add {
        block: usize,
    },
    First,
}

#[derive(Default)]
pub struct PropCardHits {
    pub title: Option<Bounds<Pixels>>,
    pub summary: Option<Bounds<Pixels>>,
    pub more: Option<Bounds<Pixels>>,
    pub add: Option<Bounds<Pixels>>,
    pub source: Option<Bounds<Pixels>>,
    pub source_done: Option<Bounds<Pixels>>,
    pub rows: Vec<(String, Bounds<Pixels>, Bounds<Pixels>)>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum PropFocusTarget {
    Title,
    Summary,
    Value(String),
    Url(String),
    Delete(String),
    More,
    Add,
    Source,
}

impl PropFocusTarget {
    #[cfg_attr(not(feature = "shot"), allow(dead_code))]
    pub(crate) fn id_str(&self) -> String {
        match self {
            Self::Title => "title".to_string(),
            Self::Summary => "summary".to_string(),
            Self::Value(k) => format!("value:{k}"),
            Self::Url(k) => format!("url:{k}"),
            Self::Delete(k) => format!("delete:{k}"),
            Self::More => "more".to_string(),
            Self::Add => "add".to_string(),
            Self::Source => "source".to_string(),
        }
    }

    #[cfg_attr(not(feature = "shot"), allow(dead_code))]
    pub(crate) fn parse(s: &str) -> Option<Self> {
        let s = s.trim();
        match s {
            "" => None,
            "title" => Some(Self::Title),
            "summary" => Some(Self::Summary),
            "more" => Some(Self::More),
            "add" => Some(Self::Add),
            "source" => Some(Self::Source),
            _ => s
                .strip_prefix("value:")
                .map(|k| Self::Value(k.to_string()))
                .or_else(|| s.strip_prefix("url:").map(|k| Self::Url(k.to_string())))
                .or_else(|| s.strip_prefix("delete:").map(|k| Self::Delete(k.to_string()))),
        }
    }

    fn row_key(&self) -> Option<&str> {
        match self {
            Self::Value(k) | Self::Url(k) | Self::Delete(k) => Some(k.as_str()),
            _ => None,
        }
    }
}

actions!(prop_card, [PropTab, PropShiftTab, PropActivate, PropEscape]);

struct PropCardKeysBound;
impl gpui::Global for PropCardKeysBound {}

pub(crate) fn ensure_keys_bound(cx: &mut App) {
    if cx.has_global::<PropCardKeysBound>() {
        return;
    }
    cx.set_global(PropCardKeysBound);
    let ctx = Some("PropCard");
    crate::keys::bind_keys(cx, [
        KeyBinding::new("tab", PropTab, ctx),
        KeyBinding::new("shift-tab", PropShiftTab, ctx),
        KeyBinding::new("enter", PropActivate, ctx),
        KeyBinding::new("space", PropActivate, ctx),
        KeyBinding::new("escape", PropEscape, ctx),
    ]);
}

thread_local! {
    static PREVIEW_HITS: Rc<RefCell<PropCardHits>> = Rc::default();
}

/// The hits of the card a preview draws now.
pub(crate) fn preview_hits() -> Rc<RefCell<PropCardHits>> {
    PREVIEW_HITS.with(|hits| {
        *hits.borrow_mut() = PropCardHits::default();
        hits.clone()
    })
}

/// Where a click meets a part of the card in the preview, at its start: a link is as wide as its text.
#[cfg(feature = "shot")]
pub(crate) fn preview_prop_hit(target: &str) -> Option<gpui::Point<Pixels>> {
    let bounds = PREVIEW_HITS.with(|hits| {
        let hits = hits.borrow();
        match PropFocusTarget::parse(target)? {
            PropFocusTarget::Title => hits.title,
            PropFocusTarget::Summary => hits.summary,
            PropFocusTarget::More => hits.more,
            PropFocusTarget::Url(key) => hits.rows.iter().find(|(k, ..)| *k == key).map(|(_, value, _)| *value),
            _ => None,
        }
    })?;
    Some(point(bounds.left() + px(4.0), bounds.center().y))
}

/// The parts of a property card from top to bottom, for drawing it and for the keys.
enum CardItem<'a> {
    Title(&'a PropertyField),
    Summary,
    Row(usize, &'a PropertyField),
    /// How many rows stay folded.
    More(usize),
    /// A property to add, and the source.
    Footer,
}

fn card_items(card: &CardLayout, editable: bool, unfolded: bool, more_open: bool) -> Vec<CardItem<'_>> {
    let mut items: Vec<_> = card.title.iter().map(CardItem::Title).collect();
    items.push(CardItem::Summary);
    if !unfolded {
        return items;
    }
    let open = if more_open { card.rows().count() } else { card.shown.len() };
    items.extend(card.rows().take(open).enumerate().map(|(ix, f)| CardItem::Row(ix, f)));
    if !more_open && !card.technical.is_empty() {
        items.push(CardItem::More(card.technical.len()));
    }
    if editable {
        items.push(CardItem::Footer);
    }
    items
}

/// The stops of the keys on the card of block `block_ix`: a part that is being typed is none.
fn focus_order(
    items: &[CardItem<'_>],
    block_ix: usize,
    editable: bool,
    editing: Option<&PropEdit>,
) -> Vec<PropFocusTarget> {
    let mut out = Vec::new();
    for item in items {
        match item {
            CardItem::Title(_) => {
                if editable && !matches!(editing, Some(PropEdit::Title { block, .. }) if *block == block_ix) {
                    out.push(PropFocusTarget::Title);
                }
            }
            CardItem::Summary => out.push(PropFocusTarget::Summary),
            CardItem::Row(_, f) if editable => {
                if !matches!(editing, Some(PropEdit::Value { block, key, .. }) if *block == block_ix && key == &f.key) {
                    out.push(PropFocusTarget::Value(f.key.clone()));
                }
                out.push(PropFocusTarget::Delete(f.key.clone()));
            }
            CardItem::Row(_, f) => {
                if f.kind == PropKind::Url {
                    out.push(PropFocusTarget::Url(f.key.clone()));
                }
            }
            CardItem::More(_) => out.push(PropFocusTarget::More),
            CardItem::Footer => {
                if !matches!(editing, Some(PropEdit::Add { block }) if *block == block_ix) {
                    out.extend([PropFocusTarget::Add, PropFocusTarget::Source]);
                }
            }
        }
    }
    out
}

pub struct PropCardState {
    pub unfolded: bool,
    pub more_open: bool,
    pub editing: Option<PropEdit>,
    pub source_open: Option<usize>,
    /// The source editor closed with nothing left in it, and the block is
    /// still to be taken away (`take_away_emptied_frontmatter`).
    pub(crate) source_emptied: bool,
    pub last_leading_h1: Option<bool>,
    pub edit_saw_focus: bool,
    pub edit_bounds: Rc<Cell<Option<Bounds<Pixels>>>>,
    pub hits: Rc<RefCell<PropCardHits>>,
    pub(crate) focus: RefCell<Option<FocusHandle>>,
    pub(crate) focused_target: Option<PropFocusTarget>,
    draft_key: String,
    draft_val: String,
}

impl Default for PropCardState {
    fn default() -> Self {
        Self {
            unfolded: false,
            more_open: false,
            editing: None,
            source_open: None,
            source_emptied: false,
            last_leading_h1: None,
            edit_saw_focus: false,
            edit_bounds: Rc::new(Cell::new(None)),
            hits: Rc::new(RefCell::new(PropCardHits::default())),
            focus: RefCell::new(None),
            focused_target: None,
            draft_key: String::new(),
            draft_val: String::new(),
        }
    }
}

impl PropCardState {
    /// The property being typed: which one, its name and its value so far.
    pub(crate) fn typed(&self) -> Option<(PropEdit, String, String)> {
        let edit = self.editing.clone()?;
        Some((edit, self.draft_key.clone(), self.draft_val.clone()))
    }
}

fn prop_icon(kind: PropIcon, color: Hsla, size_px: f32) -> AnyElement {
    let ic = match kind {
        PropIcon::Text => Icon::Text,
        PropIcon::Calendar => Icon::Calendar,
        PropIcon::Clock => Icon::Clock,
        PropIcon::Tag => Icon::Tag,
        PropIcon::Notebook => Icon::Notebook,
        PropIcon::Folder => Icon::Folder,
        PropIcon::ListBullet => Icon::ListBullet,
        PropIcon::Link => Icon::Link,
        PropIcon::Check => Icon::Check,
    };
    icon(ic, size_px, color).flex_none().into_any_element()
}

/// Static checkbox matching Electron `.fm-check` (adapted from `Ely-GPUI-Components`
/// `check_mark`, without animation so virtualized list scrolling never triggers
/// `request_animation_frame`).
fn fm_checkbox(on: bool) -> AnyElement {
    let p = crate::theme::palette();
    let pc = crate::theme::props_card();
    let box_el = div()
        .flex_none()
        .size(px(14.0))
        .rounded(px(3.0))
        .border_1()
        .flex()
        .items_center()
        .justify_center();
    if on {
        let ink = pc.check_ink;
        box_el
            .border_color(p.accent)
            .bg(p.accent)
            .child(
                canvas(
                    |_, _, _| (),
                    move |bounds: Bounds<Pixels>, _, window: &mut Window, _| {
                        let o = bounds.origin;
                        let s = f32::from(bounds.size.width) / 24.0;
                        let pt = |vx: f32, vy: f32| point(o.x + px(vx * s), o.y + px(vy * s));
                        let mut b = PathBuilder::stroke(px((2.8 * s).max(1.2)));
                        b.move_to(pt(5.0, 12.0));
                        b.line_to(pt(9.5, 16.5));
                        b.line_to(pt(19.0, 6.5));
                        if let Ok(path) = b.build() {
                            window.paint_path(path, ink);
                        }
                    },
                )
                .size(px(11.0)),
            )
            .into_any_element()
    } else {
        box_el
            .border_color(p.muted)
            .into_any_element()
    }
}

impl Editor {
    pub(crate) fn prop_input_focused(&self, window: &Window, cx: &App) -> bool {
        self.prop_card.editing.is_some()
            && (self.prop_key_input.read(cx).is_focused(window)
                || self.prop_value_input.read(cx).is_focused(window))
    }

    #[cfg_attr(not(feature = "shot"), allow(dead_code))]
    pub(crate) fn prop_type_text(&mut self, text: &str, window: &mut Window, cx: &mut Context<Self>) {
        if self.prop_key_input.read(cx).is_focused(window) {
            self.prop_key_input
                .update(cx, |f, cx| f.replace_text_in_range(None, text, window, cx));
            self.prop_card.draft_key = self.prop_key_input.read(cx).text.clone();
        } else if self.prop_value_input.read(cx).is_focused(window) {
            self.prop_value_input
                .update(cx, |f, cx| f.replace_text_in_range(None, text, window, cx));
            self.prop_card.draft_val = self.prop_value_input.read(cx).text.clone();
        }
    }

    #[cfg_attr(not(feature = "shot"), allow(dead_code))]
    pub(crate) fn prop_compose_text(&mut self, text: &str, window: &mut Window, cx: &mut Context<Self>) {
        if self.prop_key_input.read(cx).is_focused(window) {
            self.prop_key_input
                .update(cx, |f, cx| f.replace_and_mark_text_in_range(None, text, None, window, cx));
            self.prop_card.draft_key = self.prop_key_input.read(cx).text.clone();
        } else if self.prop_value_input.read(cx).is_focused(window) {
            self.prop_value_input
                .update(cx, |f, cx| f.replace_and_mark_text_in_range(None, text, None, window, cx));
            self.prop_card.draft_val = self.prop_value_input.read(cx).text.clone();
        }
    }

    pub(crate) fn prop_edit_bounds(&self) -> Option<Bounds<Pixels>> {
        self.prop_card.edit_bounds.get()
    }

    pub(crate) fn on_prop_key_input_event(
        &mut self,
        ev: FindInputEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match ev {
            FindInputEvent::Changed => {
                self.prop_card.draft_key = self.prop_key_input.read(cx).text.clone();
            }
            FindInputEvent::Submit | FindInputEvent::Tab => {
                let key_empty = self.prop_key_input.read(cx).text.trim().is_empty();
                if !key_empty {
                    let focus = self.prop_value_input.read(cx).focus_handle(cx);
                    window.focus(&focus, cx);
                    cx.notify();
                } else if ev == FindInputEvent::Submit {
                    self.cancel_prop_edit(true, window, cx);
                }
            }
            FindInputEvent::Cancel => self.cancel_prop_edit(true, window, cx),
            FindInputEvent::ShiftSubmit | FindInputEvent::Up | FindInputEvent::Down => {}
        }
    }

    pub(crate) fn on_prop_value_input_event(
        &mut self,
        ev: FindInputEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match ev {
            FindInputEvent::Changed => {
                self.prop_card.draft_val = self.prop_value_input.read(cx).text.clone();
            }
            FindInputEvent::Submit => self.commit_prop_edit_only(true, window, cx),
            FindInputEvent::Cancel => self.cancel_prop_edit(true, window, cx),
            FindInputEvent::Tab => {
                self.commit_prop_edit_only(true, window, cx);
            }
            FindInputEvent::ShiftSubmit | FindInputEvent::Up | FindInputEvent::Down => {}
        }
    }

    pub(crate) fn sync_prop_card_leading_h1(&mut self) {
        let Some(first) = self.doc.blocks.first() else {
            return;
        };
        if !matches!(
            first.block,
            marklore_core::Block::Raw {
                kind: marklore_core::RawKind::FrontMatter,
                ..
            }
        ) {
            self.prop_card.last_leading_h1 = None;
            return;
        }
        let has_h1 = self.doc.frontmatter_has_leading_h1(0);
        if self.prop_card.last_leading_h1.is_some_and(|was| was != has_h1)
            && !self.places.is_empty()
        {
            self.remeasure_doc_block(0);
        }
        self.prop_card.last_leading_h1 = Some(has_h1);
    }

    pub(crate) fn apply_frontmatter_yaml(
        &mut self,
        block: usize,
        next_yaml: &str,
        cx: &mut Context<Self>,
    ) -> bool {
        if !self.editable {
            return false;
        }
        let p = TextPath::top(block);
        let Some(candidate) = frontmatter_with_yaml(&self.doc, block, next_yaml) else {
            return false;
        };
        self.checkpoint_isolated();
        if self.doc.set_frontmatter_source(&p, candidate) {
            if self.doc.frontmatter_emptied() {
                self.remove_frontmatter_block(cx);
            } else {
                self.edited_frontmatter(block, cx);
            }
            true
        } else {
            false
        }
    }

    pub(crate) fn finish_frontmatter_mutation(&mut self, cx: &mut Context<Self>) {
        self.dismiss_link_tooltip(false, cx);
        self.bump_rev();
        self.mark_dirty();
        self.active = None;
        self.upstream = false;
        self.on_find_doc_edited(cx);
        cx.notify();
    }

    pub(crate) fn edited_frontmatter(&mut self, block: usize, cx: &mut Context<Self>) {
        self.remeasure_doc_block(block);
        self.finish_frontmatter_mutation(cx);
    }

    pub(crate) fn begin_prop_edit(
        &mut self,
        block: usize,
        focus_input: &Entity<crate::find::FindInput>,
        edit: PropEdit,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let focus = focus_input.read(cx).focus_handle(cx);
        window.focus(&focus, cx);
        self.prop_card.edit_bounds.set(None);
        self.prop_card.edit_saw_focus = false;
        self.prop_card.editing = Some(edit);
        self.remeasure_doc_block(block);
        cx.notify();
    }

    fn open_prop_value_editor(
        &mut self,
        block: usize,
        size: Option<crate::find::InputTextSize>,
        bold: bool,
        font: Option<gpui::Font>,
        placeholder: &'static str,
        text: &str,
        edit: PropEdit,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let input = self.prop_value_input.clone();
        input.update(cx, |inp, cx| {
            inp.set_text_style(size, bold, cx);
            inp.set_custom_font(font, cx);
            inp.set_placeholder(placeholder, cx);
            inp.set_text(text, cx);
            inp.select_all_text(cx);
        });
        self.prop_card.draft_key.clear();
        self.prop_card.draft_val = text.to_string();
        self.begin_prop_edit(block, &input, edit, window, cx);
    }

    fn start_edit_value(
        &mut self,
        block: usize,
        key: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.editable || self.modal_dialog.is_some() {
            return;
        }
        self.clear_index_focus();
        self.commit_prop_edit_only(false, window, cx);
        let p = TextPath::top(block);
        let Some(src) = self.doc.frontmatter_source(&p) else {
            return;
        };
        let yaml = split_frontmatter_block(src).yaml;
        let fields = read_properties(yaml);
        let Some(field) = fields.iter().find(|f| f.key == key) else {
            return;
        };
        if field.kind == PropKind::Complex {
            self.open_frontmatter_source(block, window, cx);
            return;
        }
        if field.kind == PropKind::Bool {
            let next_val = if field.text.eq_ignore_ascii_case("true") {
                "false"
            } else {
                "true"
            };
            let next = set_property(yaml, key, next_val);
            self.apply_frontmatter_yaml(block, &next, cx);
            return;
        }
        let orig = edit_text(field);
        let placeholder = if field.kind == PropKind::List {
            marklore_core::i18n::t("用逗号分隔")
        } else {
            marklore_core::i18n::t("属性值")
        };
        self.open_prop_value_editor(
            block,
            None,
            false,
            None,
            placeholder,
            &orig,
            PropEdit::Value {
                block,
                key: key.to_string(),
                orig_edit_text: orig.clone(),
            },
            window,
            cx,
        );
    }

    fn start_edit_title(
        &mut self,
        block: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.editable || self.modal_dialog.is_some() {
            return;
        }
        self.clear_index_focus();
        self.commit_prop_edit_only(false, window, cx);
        let p = TextPath::top(block);
        let Some(src) = self.doc.frontmatter_source(&p) else {
            return;
        };
        let yaml = split_frontmatter_block(src).yaml;
        let Some(field) = card_layout(yaml, true).title else {
            return;
        };
        let key = field.key.clone();
        let orig = field.text.clone();
        let title_px = f32::from(self.style.size) * crate::sections::HEAD_SCALE[0];
        let title_lh = (title_px * 1.3).round();
        let font = self.style.font.clone();
        self.open_prop_value_editor(
            block,
            Some(crate::find::InputTextSize::Fixed { size: title_px, line_height: title_lh }),
            true,
            Some(font),
            marklore_core::i18n::t("页面标题"),
            &orig,
            PropEdit::Title {
                block,
                key,
                orig_text: orig.clone(),
            },
            window,
            cx,
        );
    }

    pub(crate) fn open_prop_pair_editor(
        &mut self,
        block: usize,
        edit: PropEdit,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let key_in = self.prop_key_input.clone();
        key_in.update(cx, |inp, cx| {
            inp.set_text_style(None, false, cx);
            inp.set_custom_font(None, cx);
            inp.set_placeholder(marklore_core::i18n::t("属性名"), cx);
            inp.set_text("", cx);
        });
        let val_in = self.prop_value_input.clone();
        val_in.update(cx, |inp, cx| {
            inp.set_text_style(None, false, cx);
            inp.set_custom_font(None, cx);
            inp.set_placeholder(marklore_core::i18n::t("属性值"), cx);
            inp.set_text("", cx);
        });
        self.prop_card.draft_key.clear();
        self.prop_card.draft_val.clear();
        self.begin_prop_edit(block, &key_in, edit, window, cx);
    }

    pub(crate) fn render_prop_pair_row(
        &self,
        row_h: f32,
        pad_x: f32,
        gap: f32,
        input_bg: Hsla,
    ) -> AnyElement {
        let pc = crate::theme::props_card();
        let eb = self.prop_card.edit_bounds.clone();
        div()
            .relative()
            .w_full()
            .min_h(px(row_h))
            .px(px(pad_x))
            .py(px(2.0))
            .mx(px(-pad_x))
            .flex()
            .flex_row()
            .items_center()
            .gap(px(gap))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(
                div()
                    .w(px(128.0))
                    .flex_none()
                    .rounded(px(4.0))
                    .border_1()
                    .border_color(pc.input_border)
                    .bg(input_bg)
                    .px(px(pad_x))
                    .py(px(2.0))
                    .child(self.prop_key_input.clone()),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .rounded(px(4.0))
                    .border_1()
                    .border_color(pc.input_border)
                    .bg(input_bg)
                    .px(px(pad_x))
                    .py(px(2.0))
                    .child(self.prop_value_input.clone()),
            )
            .child(bounds_recorder(move |b| eb.set(Some(b))))
            .into_any_element()
    }

    pub(crate) fn start_add_prop(&mut self, block: usize, window: &mut Window, cx: &mut Context<Self>) {
        if !self.editable || self.modal_dialog.is_some() {
            return;
        }
        self.clear_index_focus();
        self.commit_prop_edit_only(false, window, cx);
        self.prop_card.unfolded = true;
        self.open_prop_pair_editor(block, PropEdit::Add { block }, window, cx);
    }

    fn take_prop_edit(&mut self) -> Option<(PropEdit, usize)> {
        let edit = self.prop_card.editing.take()?;
        self.prop_card.edit_bounds.set(None);
        self.prop_card.edit_saw_focus = false;
        self.prop_card.draft_key.clear();
        self.prop_card.draft_val.clear();
        let block = match &edit {
            PropEdit::Value { block, .. }
            | PropEdit::Title { block, .. }
            | PropEdit::Add { block } => *block,
            PropEdit::First => 0,
        };
        Some((edit, block))
    }

    pub(crate) fn drop_prop_edit(&mut self) {
        let _ = self.take_prop_edit();
    }

    pub(crate) fn pending_prop_note_text(&self) -> Option<String> {
        if !self.editable {
            return None;
        }
        let edit = self.prop_card.editing.as_ref()?;
        apply_pending_prop_to_doc(
            &self.doc,
            edit,
            &self.prop_card.draft_key,
            &self.prop_card.draft_val,
        )
    }

    fn finish_prop_edit(
        &mut self,
        block: usize,
        remeasure: bool,
        refocus: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if remeasure {
            self.remeasure_doc_block(block);
        }
        if refocus {
            window.focus(&self.focus, cx);
        }
        cx.notify();
    }

    pub(crate) fn commit_prop_edit_quiet(&mut self, cx: &mut Context<Self>) -> bool {
        let Some((edit, block)) = self.take_prop_edit() else {
            return false;
        };
        let paths = if matches!(edit, PropEdit::First) { 0..self.doc.blocks.len() } else { block..block };
        self.modes.note_press_change(paths);
        let key = self.prop_key_input.read(cx).text.clone();
        let val = self.prop_value_input.read(cx).text.clone();
        let change = resolve_prop_edit(&self.doc, &edit, &key, &val);
        let remeasure = !matches!(change, Some(PropYamlChange::Insert(_)));
        match change {
            Some(PropYamlChange::Insert(yaml)) => {
                self.checkpoint_isolated();
                self.insert_frontmatter_and_open(&yaml, cx);
            }
            Some(PropYamlChange::Replace { block, yaml }) => {
                self.apply_frontmatter_yaml(block, &yaml, cx);
            }
            None => {}
        }
        if remeasure {
            self.remeasure_doc_block(block);
        }
        cx.notify();
        true
    }

    pub(crate) fn commit_prop_edit_only(
        &mut self,
        refocus: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.commit_prop_edit_quiet(cx) && refocus {
            window.focus(&self.focus, cx);
        }
    }

    pub(crate) fn commit_prop_edit(
        &mut self,
        refocus: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.commit_prop_edit_only(refocus, window, cx);
        if !refocus {
            self.finish_composition(cx);
            self.finish_math_pop(true, cx);
            self.commit_index_inline_edits(window, cx);
        }
    }

    pub(crate) fn cancel_prop_edit(
        &mut self,
        refocus: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some((_, block)) = self.take_prop_edit() else {
            return;
        };
        self.finish_prop_edit(block, true, refocus, window, cx);
    }

    fn remove_prop_row(&mut self, block: usize, key: &str, window: &mut Window, cx: &mut Context<Self>) {
        if !self.editable {
            return;
        }
        self.clear_index_focus();
        let Some(src) = self.doc.frontmatter_source(&TextPath::top(block)) else {
            return;
        };
        let yaml = split_frontmatter_block(src).yaml.to_string();
        let next = remove_property(&yaml, key);
        self.apply_frontmatter_yaml(block, &next, cx);
        // The card went with its last property: the keys go to the note.
        if !self.doc.has_frontmatter() && self.prop_focus_handle(cx).is_focused(window) {
            window.focus(&self.focus, cx);
        }
    }

    pub(crate) fn open_frontmatter_source(
        &mut self,
        block: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.editable {
            return;
        }
        self.clear_index_focus();
        self.cancel_prop_edit(false, window, cx);
        let p = TextPath::top(block);
        if !self.doc.is_frontmatter(&p) {
            return;
        }
        self.prop_card.source_open = Some(block);
        self.stored_marks = None;
        self.anchor = None;
        self.block_gap = None;
        self.quote_gap = None;
        self.caret = Caret { path: p, at: 0 };
        self.active = None;
        self.upstream = false;
        window.focus(&self.focus, cx);
        self.remeasure_doc_block(block);
        cx.notify();
    }

    pub(crate) fn close_frontmatter_source_quiet(&mut self) -> bool {
        if let Some(b) = self.prop_card.source_open.take() {
            self.prop_card.source_emptied = self.doc.frontmatter_emptied();
            self.remeasure_doc_block(b);
            return true;
        }
        false
    }

    pub(crate) fn exit_frontmatter_source(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(block) = self.prop_card.source_open.take() else {
            return;
        };
        self.stored_marks = None;
        self.anchor = None;
        self.active = None;
        self.upstream = false;
        if let Some(next) = (block + 1..self.doc.blocks.len())
            .find_map(|b| self.doc.text_paths_in(b).into_iter().next())
        {
            self.caret = Caret { path: next, at: 0 };
        }
        self.remeasure_doc_block(block);
        self.take_away_emptied_frontmatter(cx);
        window.focus(&self.focus, cx);
        cx.notify();
    }

    pub(crate) fn frontmatter_vertical(&self, down: bool, select: bool) -> Option<Caret> {
        let here = &self.caret.path;
        if !self.doc.is_frontmatter(here) {
            return None;
        }
        let len = self.doc.flat(here).map_or(0, |f| f.text.len());
        if select {
            return Some(Caret {
                path: here.clone(),
                at: if down { len } else { 0 },
            });
        }
        if down {
            if let Some(next) = (here.block + 1..self.doc.blocks.len())
                .find_map(|b| self.doc.text_paths_in(b).into_iter().next())
            {
                return Some(Caret { path: next, at: 0 });
            }
            return Some(Caret {
                path: here.clone(),
                at: len,
            });
        }
        Some(Caret {
            path: here.clone(),
            at: 0,
        })
    }

    pub(crate) fn render_frontmatter_source(
        &self,
        this: &Entity<Editor>,
        path: &TextPath,
        source: &str,
        style: &TextStyle,
    ) -> AnyElement {
        let p = crate::theme::palette();
        let mut code_style = crate::codeedit::readonly_code_style(style);
        code_style.line_height = 1.5;

        let flat = Flat::from_code(source);
        let text = TextBlock::new(this.clone(), path.clone(), code_style)
            .with_flat(flat)
            .as_code(Rc::new(Vec::new()));
        let ed_click = this.clone();
        let click_path = path.clone();
        let ed_done = this.clone();
        let hits = self.prop_card.hits.clone();
        let paint_rev = self.doc_rev();

        let done_btn = div()
            .id("fm-source-done")
            .relative()
            .px(px(6.0))
            .py(px(1.0))
            .rounded(px(4.0))
            .cursor_pointer()
            .text_color(p.code_toolbar_fg)
            .hover(|s| s.bg(gpui::rgba(0xffffff18)))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_click(move |_, window, cx| {
                ed_done.update(cx, |e, cx| {
                    if !e.preview_hit_is_stale(paint_rev) {
                        e.exit_frontmatter_source(window, cx);
                    }
                });
            })
            .child(marklore_core::i18n::t("完成"))
            .child(bounds_recorder(move |b| {
                hits.borrow_mut().source_done = Some(b);
            }));

        div()
            .w_full()
            .rounded(px(7.0))
            .border_1()
            .border_color(p.code_border)
            .bg(p.code_paper)
            .overflow_hidden()
            .flex()
            .flex_col()
            .child(
                div()
                    .w_full()
                    .bg(p.code_toolbar_bg)
                    .border_b_1()
                    .border_color(p.code_toolbar_line)
                    .px(px(14.0))
                    .py(px(3.0))
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .text_size(px(crate::shell_style::ui_scale().xs.size))
                    .text_color(p.code_toolbar_fg)
                    .child("YAML")
                    .child(done_btn)
                    .when(cfg!(feature = "shot"), |d| {
                        #[cfg(feature = "shot")]
                        {
                            d.child(crate::chromefont::probe("fm-source-toolbar"))
                        }
                        #[cfg(not(feature = "shot"))]
                        d
                    }),
            )
            .child(
                crate::rawdraw::codetoolbar::code_padding(div().w_full(), &self.style).child(text).on_mouse_down(
                    MouseButton::Left,
                    move |ev: &MouseDownEvent, window, cx| {
                        ed_click.update(cx, |e, cx| {
                            if !e.preview_hit_is_stale(paint_rev) {
                                e.click_code_padding(&click_path, ev, window, cx);
                            }
                        });
                    },
                ),
            )
            .into_any_element()
    }

    pub(crate) fn copied_selection(&self) -> Option<String> {
        if let Some(cells) = &self.cells.sel {
            if self.sorted_order(&cells.table).is_some() {
                return self.rendered_cells(cells).map(|rc| rc.text);
            }
            return self.doc.copy_cells(cells);
        }
        if let Some(p) = self.node_selection() {
            if p.is_none() && !self.editable {
                return Some(
                    self.doc
                        .copy_read_all_markdown(self.prop_card.unfolded, self.prop_card.more_open),
                );
            }
            return Some(self.doc.copy_node(p));
        }
        self.selection_range().map(|r| {
            self.doc
                .copy_markdown_range_with_fm(&r, self.prop_card.unfolded, self.prop_card.more_open)
        })
    }

    pub(crate) fn clear_fm_card_caret_for_edit(&mut self) {
        let on_card = self.doc.frontmatter_card_slot(&self.caret.path).is_some()
            || self
                .anchor
                .as_ref()
                .is_some_and(|a| self.doc.frontmatter_card_slot(&a.path).is_some());
        if on_card {
            self.anchor = None;
            let path = self.doc.first_text_path().unwrap_or(TextPath::top(0));
            self.caret = Caret { path, at: 0 };
            self.active = None;
        }
    }

    fn clear_folded_fm_value_selection(&mut self) {
        let is_val = |p: &TextPath| {
            self.doc
                .frontmatter_card_slot(p)
                .is_some_and(|(_, slot)| slot > FM_TITLE_SLOT)
        };
        if is_val(&self.caret.path) || self.anchor.as_ref().is_some_and(|a| is_val(&a.path)) {
            self.anchor = None;
            let path = self
                .doc
                .frontmatter_card_slots(0, false, false)
                .into_iter()
                .next()
                .map(|_| Document::frontmatter_card_path(0, FM_TITLE_SLOT))
                .or_else(|| self.doc.first_text_path())
                .unwrap_or(TextPath::top(0));
            self.caret = Caret { path, at: 0 };
            self.active = None;
        }
    }

    pub(crate) fn prop_focus_handle(&self, cx: &App) -> FocusHandle {
        self.prop_card
            .focus
            .borrow_mut()
            .get_or_insert_with(|| cx.focus_handle().tab_stop(true).tab_index(0))
            .clone()
    }

    pub(crate) fn prop_focus_order(&self, block_ix: usize) -> Vec<PropFocusTarget> {
        let Some(src) = self.doc.frontmatter_source(&TextPath::top(block_ix)) else {
            return Vec::new();
        };
        let title_above = !self.doc.frontmatter_has_leading_h1(block_ix);
        let card = card_layout(split_frontmatter_block(src).yaml, title_above);
        let state = &self.prop_card;
        let items = card_items(&card, self.editable, state.unfolded, state.more_open);
        focus_order(&items, block_ix, self.editable, state.editing.as_ref())
    }

    #[cfg_attr(not(feature = "shot"), allow(dead_code))]
    pub(crate) fn focus_prop_card(
        &mut self,
        target: Option<PropFocusTarget>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<PropFocusTarget> {
        ensure_keys_bound(cx);
        let order = self.prop_focus_order(0);
        let picked = target
            .filter(|t| order.contains(t))
            .or_else(|| order.first().cloned())?;
        self.clear_index_focus();
        self.prop_card.focused_target = Some(picked.clone());
        self.reveal = 0;
        self.smooth_scroll.cancel();
        if 0 < self.list.item_count() {
            self.list.scroll_to_reveal_item(0);
        }
        let fh = self.prop_focus_handle(cx);
        window.focus(&fh, cx);
        cx.notify();
        Some(picked)
    }

    pub(crate) fn step_prop_focus(
        &mut self,
        back: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let order = self.prop_focus_order(0);
        if order.is_empty() {
            self.blur_prop_focus(window, cx);
            return;
        }
        let cur = self
            .prop_card
            .focused_target
            .as_ref()
            .and_then(|t| order.iter().position(|x| x == t))
            .unwrap_or(0);
        if back {
            if cur == 0 {
                self.blur_prop_focus(window, cx);
            } else {
                self.prop_card.focused_target = Some(order[cur - 1].clone());
                cx.notify();
            }
        } else if cur + 1 >= order.len() {
            self.blur_prop_focus(window, cx);
        } else {
            self.prop_card.focused_target = Some(order[cur + 1].clone());
            cx.notify();
        }
    }

    pub(crate) fn activate_prop_focus(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let order = self.prop_focus_order(0);
        let target = self
            .prop_card
            .focused_target
            .as_ref()
            .filter(|t| order.contains(t))
            .cloned()
            .or_else(|| order.first().cloned());
        let Some(target) = target else {
            return;
        };
        let cur_ix = order.iter().position(|t| t == &target).unwrap_or(0);
        match target {
            PropFocusTarget::Title => {
                self.prop_card.focused_target = None;
                self.start_edit_title(0, window, cx);
            }
            PropFocusTarget::Summary => {
                self.toggle_prop_rows(0, window, cx);
                self.prop_card.focused_target = Some(PropFocusTarget::Summary);
            }
            PropFocusTarget::Value(key) => {
                let is_bool = self
                    .doc
                    .frontmatter_source(&TextPath::top(0))
                    .map(|src| read_properties(split_frontmatter_block(src).yaml))
                    .and_then(|fields| fields.into_iter().find(|f| f.key == key))
                    .is_some_and(|f| f.kind == PropKind::Bool);
                if !is_bool {
                    self.prop_card.focused_target = None;
                }
                self.start_edit_value(0, &key, window, cx);
                if is_bool {
                    self.prop_card.focused_target = Some(PropFocusTarget::Value(key));
                    cx.notify();
                }
            }
            PropFocusTarget::Url(key) => {
                if let Some(url) = self
                    .doc
                    .frontmatter_source(&TextPath::top(0))
                    .map(|src| read_properties(split_frontmatter_block(src).yaml))
                    .and_then(|fields| fields.into_iter().find(|f| f.key == key))
                    .filter(|f| f.kind == PropKind::Url)
                    .map(|f| f.text)
                {
                    self.open_link(&url, crate::editor::OpenDisposition::Default, window, cx);
                }
            }
            PropFocusTarget::Delete(key) => {
                self.remove_prop_row(0, &key, window, cx);
                let next_order = self.prop_focus_order(0);
                self.prop_card.focused_target = next_order
                    .get(cur_ix.min(next_order.len().saturating_sub(1)))
                    .cloned();
                cx.notify();
            }
            PropFocusTarget::More => {
                self.show_more_props(0, cx);
                let next_order = self.prop_focus_order(0);
                self.prop_card.focused_target = next_order
                    .get(cur_ix.min(next_order.len().saturating_sub(1)))
                    .cloned();
            }
            PropFocusTarget::Add => {
                self.prop_card.focused_target = None;
                self.start_add_prop(0, window, cx);
            }
            PropFocusTarget::Source => {
                self.prop_card.focused_target = None;
                self.open_frontmatter_source(0, window, cx);
            }
        }
    }

    pub(crate) fn blur_prop_focus(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.prop_card.focused_target = None;
        window.focus(&self.focus, cx);
        cx.notify();
    }

    #[cfg(feature = "shot")]
    pub(crate) fn prop_focus_debug_state(&self, window: &Window) -> String {
        let order = self.prop_focus_order(0);
        let order_str = order
            .iter()
            .map(PropFocusTarget::id_str)
            .collect::<Vec<_>>()
            .join(",");
        let card_focused = self
            .prop_card
            .focus
            .borrow()
            .as_ref()
            .is_some_and(|f| f.is_focused(window));
        let active = if card_focused {
            self.prop_card
                .focused_target
                .as_ref()
                .filter(|t| order.contains(t))
                .or_else(|| order.first())
                .map(PropFocusTarget::id_str)
                .unwrap_or_else(|| "none".to_string())
        } else {
            "none".to_string()
        };
        format!("focused={active} card_focused={card_focused} order=[{order_str}]")
    }

    /// The fold of the card; what is typed in it is taken over first.
    fn toggle_prop_rows(&mut self, block_ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        self.commit_prop_edit_only(false, window, cx);
        self.prop_card.unfolded = !self.prop_card.unfolded;
        if !self.prop_card.unfolded {
            self.clear_folded_fm_value_selection();
        }
        self.remeasure_doc_block(block_ix);
        cx.notify();
    }

    fn show_more_props(&mut self, block_ix: usize, cx: &mut Context<Self>) {
        self.prop_card.more_open = true;
        self.remeasure_doc_block(block_ix);
        cx.notify();
    }
}

#[derive(IntoElement)]
pub(crate) struct PropCardRoot {
    pub ed: Entity<Editor>,
    pub block_ix: usize,
    pub source: String,
    pub style: TextStyle,
}

impl RenderOnce for PropCardRoot {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        ensure_keys_bound(cx);
        let fh = self.ed.read(cx).prop_focus_handle(cx);
        let block_ix = self.block_ix;
        let ed = self.ed.read(cx);
        let has_h1 = ed.doc.frontmatter_has_leading_h1(block_ix);
        let state = &ed.prop_card;
        let is_editing = state.editing.is_some() || state.source_open == Some(block_ix);
        let order = ed.prop_focus_order(block_ix);
        let focused = (!is_editing && fh.is_focused(window))
            .then(|| state.focused_target.as_ref().filter(|t| order.contains(t)).or_else(|| order.first()))
            .flatten();
        let editor = PropCardEditor { ed, this: &self.ed, focused };
        let text = |path: TextPath, flat: Flat, style: TextStyle, one_line: bool| {
            TextBlock::new(self.ed.clone(), path, style).with_flat(flat).no_wrap(one_line).into_any_element()
        };
        let card = render_frontmatter(&self.source, &self.style, &PropCardView {
            block_ix,
            has_h1,
            unfolded: state.unfolded,
            more_open: state.more_open,
            on_toggle: Some(editor.press(move |e, window, cx| {
                e.clear_index_focus();
                e.toggle_prop_rows(block_ix, window, cx);
            })),
            on_more: Some(editor.press(move |e, _, cx| {
                e.clear_index_focus();
                e.show_more_props(block_ix, cx);
            })),
            text: if ed.editable { None } else { Some(&text) },
            font: crate::shell_style::ui_font(cx),
            hits: state.hits.clone(),
            editor: Some(editor),
        });
        let mut wrap = div()
            .id(("prop-card-root", block_ix))
            .w_full()
            .track_focus(&fh)
            .tab_index(0)
            .child(card);
        #[cfg(feature = "shot")]
        {
            wrap = wrap.relative().child(crate::chromefont::probe("prop-card"));
        }
        if !is_editing {
            let ed_tab = self.ed.clone();
            let ed_stab = self.ed.clone();
            let ed_act = self.ed.clone();
            let ed_esc = self.ed.clone();
            wrap = wrap
                .key_context("PropCard")
                .on_action(move |_: &PropTab, window, cx| {
                    ed_tab.update(cx, |e, cx| e.step_prop_focus(false, window, cx));
                })
                .on_action(move |_: &PropShiftTab, window, cx| {
                    ed_stab.update(cx, |e, cx| e.step_prop_focus(true, window, cx));
                })
                .on_action(move |_: &PropActivate, window, cx| {
                    ed_act.update(cx, |e, cx| e.activate_prop_focus(window, cx));
                })
                .on_action(move |_: &PropEscape, window, cx| {
                    ed_esc.update(cx, |e, cx| e.blur_prop_focus(window, cx));
                });
        }
        wrap
    }
}

pub(crate) type PropAction = Rc<dyn Fn(&mut Window, &mut App)>;

/// Draws a text of the card that can be selected, on one line or wrapped.
type PropText<'a> = &'a dyn Fn(TextPath, Flat, TextStyle, bool) -> AnyElement;

/// What the views that draw a note's properties do each in their own way.
pub(crate) struct PropCardView<'a> {
    pub block_ix: usize,
    pub has_h1: bool,
    pub unfolded: bool,
    pub more_open: bool,
    /// Without it the card stays as it is.
    pub on_toggle: Option<PropAction>,
    pub on_more: Option<PropAction>,
    /// `None` where a press on a text edits it.
    pub text: Option<PropText<'a>>,
    /// The interface's, in which the values are written.
    pub font: gpui::Font,
    pub hits: Rc<RefCell<PropCardHits>>,
    pub editor: Option<PropCardEditor<'a>>,
}

/// The card of an editor: it has the keys, and in Edit its values are typed in it.
pub(crate) struct PropCardEditor<'a> {
    ed: &'a Editor,
    this: &'a Entity<Editor>,
    focused: Option<&'a PropFocusTarget>,
}

impl PropCardEditor<'_> {
    /// A press, unless the note changed since the card was drawn.
    fn press(&self, act: impl Fn(&mut Editor, &mut Window, &mut Context<Editor>) + 'static) -> PropAction {
        let (this, paint_rev) = (self.this.clone(), self.ed.doc_rev());
        Rc::new(move |window: &mut Window, cx: &mut App| {
            this.update(cx, |e, cx| {
                if !e.preview_hit_is_stale(paint_rev) {
                    act(e, window, cx);
                }
            });
        })
    }
}

/// The shared keyboard focus ring (`focus::ring`) on a property control.
fn focus_ring_overlay() -> AnyElement {
    crate::shell_style::focus::ring(crate::shell_style::radius::SM, crate::shell_style::focus::Kind::Button)
        .into_any_element()
}

fn pressable(el: Stateful<gpui::Div>, act: Option<PropAction>) -> Stateful<gpui::Div> {
    el.when_some(act, |d, act| {
        d.cursor_pointer()
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_click(move |_, window, cx| act(window, cx))
    })
}

fn render_prop_key(f: &PropertyField) -> gpui::Div {
    let p = crate::theme::palette();
    let known = known_property(&f.key);
    let label = known.map(|(l, _)| l).unwrap_or(f.key.as_str());
    let ic = known.map(|(_, ic)| ic).unwrap_or_else(|| kind_icon(f.kind));
    div()
        .w(px(128.0))
        .flex_none()
        .flex()
        .flex_row()
        .items_center()
        .gap(px(7.0))
        .text_color(p.muted)
        .overflow_hidden()
        .child(prop_icon(ic, p.muted, 15.0))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .overflow_hidden()
                .whitespace_nowrap()
                .text_ellipsis()
                .child(label.to_string()),
        )
}

/// The page title above the card, also while it is typed.
fn title_style(style: &TextStyle) -> TextStyle {
    TextStyle { color: crate::theme::palette().reading_ink, ..style.heading(1) }
}

/// The values of the card. Those to select take the paths of `Document::frontmatter_card_slots`,
/// so they are drawn in its order.
struct PropValues<'a> {
    block_ix: usize,
    text: Option<PropText<'a>>,
    next_slot: Cell<usize>,
    value: TextStyle,
    url: TextStyle,
    pill: TextStyle,
}

impl<'a> PropValues<'a> {
    fn new(style: &TextStyle, view: &PropCardView<'a>) -> Self {
        let p = crate::theme::palette();
        let ui = crate::shell_style::ui_scale();
        let mut value = style.clone();
        value.font = view.font.clone();
        value.size = px(ui.md.size);
        value.line_height = ui.md.line_height / ui.md.size;
        value.color = p.ink;
        let url = TextStyle { color: p.accent, ..value.clone() };
        let pill = TextStyle {
            size: px(ui.sm.size),
            line_height: ui.sm.line_height / ui.sm.size,
            color: crate::theme::props_card().pill_fg,
            ..value.clone()
        };
        Self { block_ix: view.block_ix, text: view.text, next_slot: Cell::new(FM_TITLE_SLOT + 1), value, url, pill }
    }

    fn text(&self, flat: Flat, style: &TextStyle, one_line: bool) -> AnyElement {
        let is_link = !flat.link_ranges().is_empty();
        let Some(text) = self.text else {
            return div()
                .text_color(style.color)
                .when(is_link, |d| d.underline())
                .child(flat.text)
                .into_any_element();
        };
        let slot = self.next_slot.get();
        self.next_slot.set(slot + 1);
        div()
            .cursor(if is_link { CursorStyle::PointingHand } else { CursorStyle::IBeam })
            .child(text(Document::frontmatter_card_path(self.block_ix, slot), flat, style.clone(), one_line))
            .into_any_element()
    }

    /// Pill tag matching Electron `.fm-pill` (adapted from `Ely-GPUI-Components` `Tag`).
    fn pill(&self, text: &str) -> gpui::Div {
        let pc = crate::theme::props_card();
        let sm = crate::shell_style::ui_scale().sm;
        div()
            .flex_none()
            .px(px(7.0))
            .py(px(1.0))
            .rounded(px(4.0))
            .bg(pc.pill_bg)
            .text_size(px(sm.size))
            .line_height(px(sm.line_height))
            .child(self.text(Flat::from_code(text), &self.pill, true))
    }

    fn render(&self, f: &PropertyField) -> AnyElement {
        let empty = || {
            div()
                .text_color(crate::theme::palette().muted)
                .opacity(0.7)
                .child(marklore_core::i18n::t("空"))
                .into_any_element()
        };
        match f.kind {
            PropKind::List if f.items.is_empty() => empty(),
            PropKind::List => div()
                .flex()
                .flex_row()
                .flex_wrap()
                .items_center()
                .gap_x(px(4.0))
                .gap_y(px(2.0))
                .children(f.items.iter().map(|item| self.pill(item)))
                .into_any_element(),
            PropKind::Bool => {
                let on = f.text.eq_ignore_ascii_case("true");
                div().flex().items_center().py(px(2.0)).child(fm_checkbox(on)).into_any_element()
            }
            PropKind::Date => self.text(Flat::from_code(&format_date(&f.text, false)), &self.value, false),
            PropKind::Url => {
                let link = Flat::from_inlines(&[marklore_core::Inline::Link {
                    dest: f.text.clone(),
                    title: String::new(),
                    ref_label: None,
                    children: vec![marklore_core::Inline::Text {
                        text: f.text.clone(),
                        marks: Default::default(),
                    }],
                }]);
                self.text(link, &self.url, false)
            }
            PropKind::Complex | PropKind::Text if f.text.is_empty() => empty(),
            PropKind::Complex | PropKind::Text
                if f.key.eq_ignore_ascii_case("notebook") || f.key.eq_ignore_ascii_case("section") =>
            {
                div().flex().items_center().child(self.pill(&f.text)).into_any_element()
            }
            PropKind::Complex | PropKind::Text => self.text(Flat::from_code(&f.text), &self.value, false),
        }
    }
}

/// The properties of a note, in every view: the page title when no heading of the note says it,
/// the line that sums them up, and the rows below it.
pub(crate) fn render_frontmatter(source: &str, style: &TextStyle, view: &PropCardView<'_>) -> AnyElement {
    let p = crate::theme::palette();
    let pc = crate::theme::props_card();
    let ui = crate::shell_style::ui_scale();
    let block_ix = view.block_ix;
    let layout = card_layout(split_frontmatter_block(source).yaml, !view.has_h1);

    // Where its values are typed.
    let edit = view.editor.as_ref().filter(|e| e.ed.editable);
    let focused = |target: &PropFocusTarget| view.editor.as_ref().is_some_and(|e| e.focused == Some(target));
    let record = |set: fn(&mut PropCardHits, Bounds<Pixels>)| {
        let hits = view.hits.clone();
        bounds_recorder(move |b| set(&mut hits.borrow_mut(), b))
    };
    let (hover_bg, ink) = (p.hover, p.ink);

    let page_title = |tf: &PropertyField| -> AnyElement {
        let title = div().relative().w_full().mb(px(0.3 * f32::from(style.size)));
        let typed = edit.filter(|e| {
            matches!(&e.ed.prop_card.editing, Some(PropEdit::Title { block, .. }) if *block == block_ix)
        });
        if let Some(e) = typed {
            let eb = e.ed.prop_card.edit_bounds.clone();
            title
                .ml(px(-5.0))
                .px(px(4.0))
                .rounded(px(4.0))
                .border_1()
                .border_color(pc.input_border)
                .bg(p.paper)
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .child(e.ed.prop_value_input.clone())
                .child(bounds_recorder(move |b| eb.set(Some(b))))
                .into_any_element()
        } else {
            let style = title_style(style);
            let title = pressable(
                title.id(("fm-title", block_ix)),
                edit.map(|e| e.press(move |e, window, cx| e.start_edit_title(block_ix, window, cx))),
            )
            .cursor(CursorStyle::IBeam)
            .child(record(|h, b| h.title = Some(b)));
            match view.text {
                Some(text) => title.child(text(
                    Document::frontmatter_card_path(block_ix, FM_TITLE_SLOT),
                    Flat::from_code(&tf.text),
                    style,
                    false,
                )),
                None => title
                    .font(style.font.clone())
                    .text_size(style.size)
                    .line_height(relative(style.line_height))
                    .text_color(style.color)
                    .child(tf.text.clone())
                    .when(focused(&PropFocusTarget::Title), |d| d.child(focus_ring_overlay())),
            }
            .into_any_element()
        }
    };

    // The line that sums it up: the date, `N 项属性` and the arrow.
    let summary = || {
        let when_text = layout.when().map(|wf| {
            if wf.kind == PropKind::Date { format_date(&wf.text, true) } else { wf.text.clone() }
        });
        let count_label = marklore_core::i18n::t_plural(layout.rows().count(), "{n} 项属性", "{n} property", "{n} properties");
        let arrow = if view.unfolded { Icon::ChevronDown } else { Icon::ChevronRight };
        let summary = div()
            .id(("fm-summary", block_ix))
            .relative()
            .self_start()
            .flex()
            .flex_row()
            .flex_wrap()
            .items_center()
            .gap_x(px(14.0))
            .gap_y(px(2.0))
            .px(px(6.0))
            .py(px(2.0))
            .ml(px(-6.0))
            .rounded(px(5.0))
            .text_size(px(ui.md.size))
            .text_color(p.muted)
            .hover(move |s| s.bg(hover_bg).text_color(ink))
            .children(when_text.map(|when| div().text_color(ink).opacity(0.78).child(when)))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(4.0))
                    .child(count_label)
                    .child(icon(arrow, 10.0, p.muted).flex_none()),
            )
            .when(focused(&PropFocusTarget::Summary), |d| {
                d.bg(hover_bg).text_color(ink).child(focus_ring_overlay())
            })
            .child(record(|h, b| h.summary = Some(b)));
        pressable(summary, view.on_toggle.clone())
    };

    let values = PropValues::new(style, view);
    let row = |row_ix: usize, f: &PropertyField| -> AnyElement {
        let row_group = SharedString::from(format!("fm-row-{block_ix}-{row_ix}"));
        let val_bounds = Rc::new(Cell::new(Bounds::default()));
        let del_bounds = Rc::new(Cell::new(Bounds::default()));
        let focus = view.editor.as_ref().and_then(|e| e.focused).filter(|t| t.row_key() == Some(f.key.as_str()));
        let del_focused = matches!(focus, Some(PropFocusTarget::Delete(_)));
        // A press beside the texts to select leaves the caret of the note where it is.
        let quiet = view.editor.is_some() && edit.is_none();

        let val_hits = val_bounds.clone();
        let typed = edit.filter(|e| {
            matches!(
                &e.ed.prop_card.editing,
                Some(PropEdit::Value { block, key, .. }) if *block == block_ix && key == &f.key
            )
        });
        let value = div().relative().flex_1().min_w_0().rounded(px(4.0));
        let value: AnyElement = if let Some(e) = typed {
            let eb = e.ed.prop_card.edit_bounds.clone();
            value
                .border_1()
                .border_color(pc.input_border)
                .bg(p.paper)
                .px(px(6.0))
                .py(px(2.0))
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .child(e.ed.prop_value_input.clone())
                .child(bounds_recorder(move |b| {
                    eb.set(Some(b));
                    val_hits.set(b);
                }))
                .into_any_element()
        } else {
            let key = f.key.clone();
            let act = edit.map(|e| e.press(move |e, window, cx| e.start_edit_value(block_ix, &key, window, cx)));
            let has_text = !marklore_core::edit::frontmatter_field_texts(f).is_empty();
            let value = value
                .id(("fm-val", row_ix))
                .py(px(1.0))
                .child(values.render(f))
                .when(focus.is_some() && !del_focused, |d| d.child(focus_ring_overlay()))
                .child(bounds_recorder(move |b| val_hits.set(b)))
                .when(quiet && !has_text, |d| {
                    d.on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                });
            pressable(value, act)
                .when(edit.is_some() && !matches!(f.kind, PropKind::Bool | PropKind::Complex), |d| {
                    d.cursor(CursorStyle::IBeam)
                })
                .into_any_element()
        };

        let delete = edit.map(|e| {
            let key = f.key.clone();
            let danger = p.danger;
            let del_hits = del_bounds.clone();
            let el = div()
                .id(("fm-del", row_ix))
                .relative()
                .flex_none()
                .size(px(22.0))
                .rounded(px(4.0))
                .flex()
                .items_center()
                .justify_center()
                .opacity(if focus.is_some() { 1.0 } else { 0.0 })
                .group_hover(row_group.clone(), |s| s.opacity(1.0))
                .hover(move |s| s.bg(hover_bg).text_color(danger))
                .child(icon(Icon::Close, 13.0, if del_focused { danger } else { p.muted }).flex_none())
                .when(del_focused, |d| d.child(focus_ring_overlay()))
                .child(bounds_recorder(move |b| del_hits.set(b)));
            pressable(el, Some(e.press(move |e, window, cx| e.remove_prop_row(block_ix, &key, window, cx))))
        });

        let hits = view.hits.clone();
        let key = f.key.clone();
        div()
            .group(row_group)
            .relative()
            .w_full()
            .min_h(px(ui.prop_row_h))
            .px(px(6.0))
            .py(px(2.0))
            .mx(px(-6.0))
            .rounded(px(5.0))
            .text_size(px(ui.md.size))
            .line_height(px(ui.md.line_height))
            .flex()
            .flex_row()
            .items_center()
            .gap(px(10.0))
            .when(focus.is_some(), |d| d.bg(hover_bg))
            .hover(move |s| s.bg(hover_bg))
            .child(render_prop_key(f).when(quiet, |d| {
                d.on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            }))
            .child(value)
            .children(delete)
            .child(
                canvas(
                    |_, _, _| (),
                    move |_, _, _, _| {
                        hits.borrow_mut().rows.push((key.clone(), val_bounds.get(), del_bounds.get()));
                    },
                )
                .absolute()
                .size_0(),
            )
            .into_any_element()
    };

    let more = |folded: usize| {
        let more = div()
            .id(("fm-more", block_ix))
            .relative()
            .self_start()
            .px(px(6.0))
            .py(px(2.0))
            .mt(px(2.0))
            .ml(px(-6.0))
            .rounded(px(5.0))
            .text_size(px(ui.sm.size))
            .text_color(p.muted)
            .hover(move |s| s.bg(hover_bg))
            .child(marklore_core::i18n::tf!("另 {} 项", folded))
            .when(focused(&PropFocusTarget::More), |d| d.bg(hover_bg).child(focus_ring_overlay()))
            .child(record(|h, b| h.more = Some(b)));
        pressable(more, view.on_more.clone())
    };

    let footer = |e: &PropCardEditor<'_>| -> AnyElement {
        let is_adding =
            matches!(&e.ed.prop_card.editing, Some(PropEdit::Add { block }) if *block == block_ix);
        if is_adding {
            e.ed.render_prop_pair_row(30.0, 6.0, 10.0, p.paper)
        } else {
            let button = |id: &'static str, lit: bool, act: PropAction| {
                let el = div()
                    .id((id, block_ix))
                    .relative()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(5.0))
                    .px(px(6.0))
                    .py(px(3.0))
                    .rounded(px(5.0))
                    .text_size(px(ui.md.size))
                    .text_color(if lit { ink } else { p.muted })
                    .hover(move |s| s.bg(hover_bg).text_color(ink))
                    .when(lit, |d| d.bg(hover_bg).child(focus_ring_overlay()));
                pressable(el, Some(act))
            };
            let add = e.press(move |e, window, cx| e.start_add_prop(block_ix, window, cx));
            let open_source = e.press(move |e, window, cx| e.open_frontmatter_source(block_ix, window, cx));
            div()
                .w_full()
                .mt(px(4.0))
                .ml(px(-6.0))
                .flex()
                .flex_row()
                .items_center()
                .gap(px(4.0))
                .child(
                    button("fm-add", focused(&PropFocusTarget::Add), add)
                        .child(icon(Icon::Plus, 14.0, p.muted).flex_none())
                        .child(marklore_core::i18n::t("添加属性"))
                        .child(record(|h, b| h.add = Some(b))),
                )
                .child(
                    button("fm-source", focused(&PropFocusTarget::Source), open_source)
                        .child(marklore_core::i18n::t("编辑源码"))
                        .child(record(|h, b| h.source = Some(b))),
                )
                .into_any_element()
        }
    };

    let mut root = div().w_full().relative().flex().flex_col().cursor(CursorStyle::Arrow);
    let mut rows = div()
        .w_full()
        .mt(px(6.0))
        .pt(px(2.0))
        .pb(px(6.0))
        .border_b_1()
        .border_color(p.line)
        .flex()
        .flex_col();
    for item in card_items(&layout, edit.is_some(), view.unfolded, view.more_open) {
        match item {
            CardItem::Title(f) => root = root.child(page_title(f)),
            CardItem::Summary => root = root.child(summary()),
            CardItem::Row(ix, f) => rows = rows.child(row(ix, f)),
            CardItem::More(folded) => rows = rows.child(more(folded)),
            CardItem::Footer => rows = rows.children(edit.map(&footer)),
        }
    }
    root.when(view.unfolded, |d| d.child(rows)).into_any_element()
}

/// What an edit of the properties makes of the YAML of the note.
enum PropYamlChange {
    /// The first property of a note without front matter.
    Insert(String),
    Replace { block: usize, yaml: String },
}

/// What `key` and `val`, as typed in the fields of `edit`, change; `None` when they change nothing.
fn resolve_prop_edit(doc: &Document, edit: &PropEdit, key: &str, val: &str) -> Option<PropYamlChange> {
    let yaml_of = |block: usize| Some(split_frontmatter_block(doc.frontmatter_source(&TextPath::top(block))?).yaml);
    let (block, yaml) = match edit {
        PropEdit::First | PropEdit::Add { .. } if key.trim().is_empty() => return None,
        PropEdit::First => return Some(PropYamlChange::Insert(add_property("", key, val))),
        PropEdit::Add { block } => (*block, add_property(yaml_of(*block)?, key, val)),
        PropEdit::Value { orig_edit_text, .. } if val == orig_edit_text => return None,
        PropEdit::Title { orig_text, .. } if val.trim() == orig_text => return None,
        PropEdit::Value { block, key, .. } | PropEdit::Title { block, key, .. } => {
            (*block, set_property(yaml_of(*block)?, key, val.trim()))
        }
    };
    Some(PropYamlChange::Replace { block, yaml })
}

/// The front matter `block` with `yaml` in it; `None` when that is what it holds.
pub(crate) fn frontmatter_with_yaml(doc: &Document, block: usize, yaml: &str) -> Option<String> {
    let src = doc.frontmatter_source(&TextPath::top(block))?;
    let parts = split_frontmatter_block(src);
    let next = marklore_core::properties::join_frontmatter_block(parts.lead, yaml, parts.tail);
    (next != src).then_some(next)
}

/// The text of the note with what is typed in the fields of `edit` taken in, as leaving them
/// writes it; `None` when nothing changes.
fn apply_pending_prop_to_doc(doc: &Document, edit: &PropEdit, draft_key: &str, draft_val: &str) -> Option<String> {
    let mut next = doc.clone();
    let changed = match resolve_prop_edit(doc, edit, draft_key, draft_val)? {
        PropYamlChange::Insert(yaml) => next.insert_frontmatter(&yaml),
        PropYamlChange::Replace { block, yaml } => {
            let source = frontmatter_with_yaml(doc, block, &yaml)?;
            next.set_frontmatter_source(&TextPath::top(block), source)
        }
    };
    changed.then(|| next.save())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn order(
        source: &str,
        has_h1: bool,
        editable: bool,
        unfolded: bool,
        more_open: bool,
        editing: Option<&PropEdit>,
    ) -> Vec<PropFocusTarget> {
        let card = card_layout(split_frontmatter_block(source).yaml, !has_h1);
        focus_order(&card_items(&card, editable, unfolded, more_open), 0, editable, editing)
    }

    /// A field of another block that is being typed takes no stop from this card.
    #[test]
    fn typing_in_another_block_leaves_the_stops_of_the_card() {
        let yaml = "---\ntitle: Demo\na: 1\n---";
        let all = order(yaml, false, true, true, false, None);
        for edit in [
            PropEdit::Title { block: 1, key: "title".into(), orig_text: "Demo".into() },
            PropEdit::Value { block: 1, key: "a".into(), orig_edit_text: "1".into() },
            PropEdit::Add { block: 1 },
        ] {
            assert_eq!(order(yaml, false, true, true, false, Some(&edit)), all, "{edit:?}");
        }
    }

    /// The parts are drawn in the order the keys go through them, every one of them.
    #[test]
    #[cfg(feature = "shot")]
    fn the_card_is_drawn_in_the_order_of_its_stops() {
        let yaml = "---\nuuid: t-1\ntitle: Demo\nsource: https://example.com/a\nsection: s\ndate: 2026-04-01\n---\n\n";
        for body in ["Body.\n", "# Head\n"] {
            let mut cx = gpui::TestAppContext::single();
            let (ed, vcx) = editing_window(&mut cx, &format!("{yaml}{body}"));
            for (editable, unfolded, more_open) in [
                (true, false, false),
                (true, true, false),
                (true, true, true),
                (false, false, false),
                (false, true, false),
                (false, true, true),
            ] {
                vcx.update(|_, cx| ed.update(cx, |e, cx| {
                    e.editable = editable;
                    e.prop_card.unfolded = unfolded;
                    e.prop_card.more_open = more_open;
                    e.remeasure_doc_block(0);
                    cx.notify();
                }));
                vcx.run_until_parked();
                vcx.update(|_, cx| {
                    let e = ed.read(cx);
                    let hits = e.prop_card.hits.borrow();
                    let row = |key: &String| hits.rows.iter().find(|(k, ..)| k == key).unwrap_or_else(|| panic!("{key}"));
                    let state = format!("{body:?} {editable} {unfolded} {more_open}");
                    let stops = e.prop_focus_order(0);
                    let mut places = Vec::new();
                    for stop in &stops {
                        let place = match stop {
                            PropFocusTarget::Title => hits.title.unwrap(),
                            PropFocusTarget::Summary => hits.summary.unwrap(),
                            PropFocusTarget::Value(key) | PropFocusTarget::Url(key) => row(key).1,
                            PropFocusTarget::Delete(key) => row(key).2,
                            PropFocusTarget::More => hits.more.unwrap(),
                            PropFocusTarget::Add => hits.add.unwrap(),
                            PropFocusTarget::Source => hits.source.unwrap(),
                        };
                        places.push((place.center().y, place.left()));
                    }
                    assert!(
                        places.windows(2).all(|w| w[0].0 + px(2.0) < w[1].0 || ((w[0].0 - w[1].0).abs() <= px(2.0) && w[0].1 < w[1].1)),
                        "{state}: {stops:?} at {places:?}"
                    );
                    let rows = match (unfolded, more_open) {
                        (false, _) => 0,
                        (true, false) => 2,
                        (true, true) => 4,
                    } + usize::from(unfolded && body.starts_with('#'));
                    assert_eq!(hits.rows.len(), rows, "{state}");
                    if editable {
                        let deletes = stops.iter().filter(|s| matches!(s, PropFocusTarget::Delete(_))).count();
                        assert_eq!(deletes, rows, "{state}");
                    }
                });
            }
        }
    }

    /// What is typed in a field is in the text of the note before it is left just as after.
    #[test]
    #[cfg(feature = "shot")]
    fn a_property_being_typed_reads_as_it_will_be_written() {
        #[derive(Clone, Copy, Debug)]
        enum Field {
            First,
            Add,
            Value,
            Title,
        }
        let one = "---\nnote: old\n---\n\nBody.\n";
        let titled = "---\ntitle: Old\n---\n\nBody.\n";
        for (field, src, key, val, want) in [
            (Field::First, "Body.\n", "", "v", "Body.\n"),
            (Field::First, "Body.\n", "  ", "v", "Body.\n"),
            (Field::First, "Body.\n", " by ", " Ann ", "---\nby: Ann\n---\n\nBody.\n"),
            (Field::Add, one, "", "v", one),
            (Field::Add, one, " by ", " Ann ", "---\nnote: old\nby: Ann\n---\n\nBody.\n"),
            (Field::Value, one, "", "old", one),
            (Field::Value, one, "", " new ", "---\nnote: new\n---\n\nBody.\n"),
            (Field::Value, one, "", " ", "---\nnote:\n---\n\nBody.\n"),
            (Field::Title, titled, "", "Old", titled),
            (Field::Title, titled, "", " Old ", titled),
            (Field::Title, titled, "", " New ", "---\ntitle: New\n---\n\nBody.\n"),
            (Field::Title, titled, "", "", "---\ntitle:\n---\n\nBody.\n"),
        ] {
            let mut cx = gpui::TestAppContext::single();
            let (ed, vcx) = editing_window(&mut cx, src);
            vcx.update(|w, cx| ed.update(cx, |e, cx| {
                match field {
                    Field::First => e.open_prop_pair_editor(0, PropEdit::First, w, cx),
                    Field::Add => e.start_add_prop(0, w, cx),
                    Field::Value => e.start_edit_value(0, "note", w, cx),
                    Field::Title => e.start_edit_title(0, w, cx),
                }
                assert!(e.prop_card.editing.is_some(), "{field:?}");
                e.prop_key_input.update(cx, |input, cx| input.set_text(key, cx));
                e.prop_value_input.update(cx, |input, cx| input.set_text(val, cx));
                e.on_prop_key_input_event(FindInputEvent::Changed, w, cx);
                e.on_prop_value_input_event(FindInputEvent::Changed, w, cx);
                assert_eq!(e.note_text(), want, "typing: {field:?} {key:?} {val:?}");
                assert!(e.commit_prop_edit_quiet(cx));
                assert_eq!(e.note_text(), want, "written: {field:?} {key:?} {val:?}");
            }));
        }
    }

    #[test]
    fn prop_card_focus_order_matches_electron_across_read_and_edit() {
        let yaml = "---\ntitle: Demo\ndate: 2026-04-01\nsource: https://example.com/a\ntags: [x]\nuuid: t-1\nhome: https://example.org/b\n---";
        assert_eq!(
            order(yaml, false, false, false, false, None),
            vec![PropFocusTarget::Summary]
        );
        assert_eq!(
            order(yaml, false, false, true, false, None),
            vec![
                PropFocusTarget::Summary,
                PropFocusTarget::Url("source".into()),
                PropFocusTarget::Url("home".into()),
                PropFocusTarget::More,
            ]
        );
        assert_eq!(
            order(yaml, false, false, true, true, None),
            vec![
                PropFocusTarget::Summary,
                PropFocusTarget::Url("source".into()),
                PropFocusTarget::Url("home".into()),
            ]
        );
        assert_eq!(
            order(yaml, false, true, true, false, None),
            vec![
                PropFocusTarget::Title,
                PropFocusTarget::Summary,
                PropFocusTarget::Value("date".into()),
                PropFocusTarget::Delete("date".into()),
                PropFocusTarget::Value("source".into()),
                PropFocusTarget::Delete("source".into()),
                PropFocusTarget::Value("tags".into()),
                PropFocusTarget::Delete("tags".into()),
                PropFocusTarget::Value("home".into()),
                PropFocusTarget::Delete("home".into()),
                PropFocusTarget::More,
                PropFocusTarget::Add,
                PropFocusTarget::Source,
            ]
        );
        assert_eq!(
            order(yaml, true, true, true, true, Some(&PropEdit::Value {
                block: 0,
                key: "source".into(),
                orig_edit_text: String::new(),
            })),
            vec![
                PropFocusTarget::Summary,
                PropFocusTarget::Value("title".into()),
                PropFocusTarget::Delete("title".into()),
                PropFocusTarget::Value("date".into()),
                PropFocusTarget::Delete("date".into()),
                PropFocusTarget::Delete("source".into()),
                PropFocusTarget::Value("tags".into()),
                PropFocusTarget::Delete("tags".into()),
                PropFocusTarget::Value("home".into()),
                PropFocusTarget::Delete("home".into()),
                PropFocusTarget::Value("uuid".into()),
                PropFocusTarget::Delete("uuid".into()),
                PropFocusTarget::Add,
                PropFocusTarget::Source,
            ]
        );
    }

    #[test]
    fn pending_prop_edit_synthesizes_value_title_add_and_first_edits() {
        let doc = Document::open("---\ntitle: OrigTitle\ntags: old\n---\n\nBody\n");
        let val_edit = PropEdit::Value {
            block: 0,
            key: "tags".into(),
            orig_edit_text: "old".into(),
        };
        assert_eq!(apply_pending_prop_to_doc(&doc, &val_edit, "", "old"), None);
        let updated_val = apply_pending_prop_to_doc(&doc, &val_edit, "", "newtag").unwrap();
        assert!(updated_val.contains("tags: newtag"), "got {updated_val:?}");

        let title_edit = PropEdit::Title {
            block: 0,
            key: "title".into(),
            orig_text: "OrigTitle".into(),
        };
        assert_eq!(apply_pending_prop_to_doc(&doc, &title_edit, "", "OrigTitle"), None);
        let updated_title = apply_pending_prop_to_doc(&doc, &title_edit, "", "NextTitle").unwrap();
        assert!(updated_title.contains("title: NextTitle"), "got {updated_title:?}");

        let add_edit = PropEdit::Add { block: 0 };
        assert_eq!(apply_pending_prop_to_doc(&doc, &add_edit, "   ", "v"), None);
        let added = apply_pending_prop_to_doc(&doc, &add_edit, "author", "Alice").unwrap();
        assert!(added.contains("author: Alice"), "got {added:?}");

        let plain = Document::open("Just body\n");
        let first_edit = PropEdit::First;
        assert_eq!(apply_pending_prop_to_doc(&plain, &first_edit, "", "v"), None);
        let with_fm = apply_pending_prop_to_doc(&plain, &first_edit, "tags", "alpha").unwrap();
        assert!(with_fm.starts_with("---\ntags: [alpha]\n---"), "got {with_fm:?}");
    }

    #[cfg(feature = "shot")]
    fn editing_window<'a>(
        cx: &'a mut gpui::TestAppContext,
        text: &str,
    ) -> (gpui::Entity<Editor>, &'a mut gpui::VisualTestContext) {
        let text = text.to_string();
        let (ed, vcx) = cx.add_window_view(|_, cx| {
            let style = crate::editor::state_tests::test_style();
            Editor::from_text("a.md".into(), text, None, style, "test", 18, std::path::PathBuf::new(), cx)
        });
        vcx.simulate_resize(gpui::size(px(1000.0), px(700.0)));
        vcx.update(|w, cx| ed.update(cx, |e, cx| e.set_mode(crate::modes::Mode::Edit, w, cx)));
        vcx.run_until_parked();
        (ed, vcx)
    }

    /// The last property takes the front matter along: the note begins with its
    /// text, caret and selection stay on their words, and one undo brings the
    /// property back.
    #[test]
    #[cfg(feature = "shot")]
    fn removing_the_last_property_takes_the_front_matter_away() {
        let src = "---\na: 1\nb: 2\n---\n\n# Title\n\nBody.\n\n```\ncode\n```\n";
        let mut cx = gpui::TestAppContext::single();
        let (ed, vcx) = editing_window(&mut cx, src);
        vcx.update(|w, cx| ed.update(cx, |e, cx| {
            e.caret = Caret { path: TextPath::top(2), at: 3 };
            e.anchor = Some(Caret { path: TextPath::top(1), at: 1 });
            e.set_code_open(&TextPath::top(3), true);
            e.remove_prop_row(0, "a", w, cx);
            assert_eq!(e.note_text(), "---\nb: 2\n---\n\n# Title\n\nBody.\n\n```\ncode\n```\n");
            e.remove_prop_row(0, "b", w, cx);
            assert_eq!(e.note_text(), "# Title\n\nBody.\n\n```\ncode\n```\n");
            assert_eq!(e.caret, Caret { path: TextPath::top(1), at: 3 });
            assert_eq!(e.anchor, Some(Caret { path: TextPath::top(0), at: 1 }));
            assert!(e.is_code_open(&TextPath::top(2)) && !e.is_code_open(&TextPath::top(3)));
            assert_eq!(e.list.item_count(), e.doc.blocks.len());
        }));
        vcx.run_until_parked();
        vcx.update(|w, cx| ed.update(cx, |e, cx| {
            e.undo(&crate::editor::Undo, w, cx);
            assert_eq!(e.note_text(), "---\nb: 2\n---\n\n# Title\n\nBody.\n\n```\ncode\n```\n");
            assert_eq!(e.caret, Caret { path: TextPath::top(2), at: 3 });
            e.undo(&crate::editor::Undo, w, cx);
            assert_eq!(e.note_text(), src);
        }));
    }

    /// Removing it with the keys gives the note the focus the card had.
    #[test]
    #[cfg(feature = "shot")]
    fn the_keys_go_to_the_note_when_its_property_card_goes() {
        let mut cx = gpui::TestAppContext::single();
        let (ed, vcx) = editing_window(&mut cx, "---\na: 1\n---\n\nBody.\n");
        vcx.update(|w, cx| ed.update(cx, |e, cx| {
            e.prop_card.unfolded = true;
            let del = PropFocusTarget::Delete("a".into());
            assert_eq!(e.focus_prop_card(Some(del.clone()), w, cx), Some(del));
            e.activate_prop_focus(w, cx);
            assert_eq!(e.note_text(), "Body.\n");
            assert!(e.focus.is_focused(w));
        }));
    }

    /// A note of properties only is left with an empty line to type in.
    #[test]
    #[cfg(feature = "shot")]
    fn a_note_of_properties_only_stays_a_note_without_them() {
        let mut cx = gpui::TestAppContext::single();
        let (ed, vcx) = editing_window(&mut cx, "---\na: 1\n---\n");
        vcx.update(|w, cx| ed.update(cx, |e, cx| {
            e.remove_prop_row(0, "a", w, cx);
            assert_eq!(e.note_text(), "\n");
            assert_eq!(e.caret, Caret { path: TextPath::top(0), at: 0 });
            assert_eq!(e.list.item_count(), 1);
        }));
        vcx.run_until_parked();
        vcx.update(|w, cx| ed.update(cx, |e, cx| {
            gpui::EntityInputHandler::replace_text_in_range(e, None, "x", w, cx);
            assert_eq!(e.note_text(), "x\n");
        }));
    }

    /// YAML emptied in the source editor goes when the editor is left, and with
    /// a save while it is open; one undo brings the property back however many
    /// steps emptied it.
    #[test]
    #[cfg(feature = "shot")]
    fn front_matter_emptied_in_its_source_goes_away() {
        let src = "---\na: 1\n---\n\nFirst.\n\nSecond.\n";
        for by_save in [false, true] {
            let mut cx = gpui::TestAppContext::single();
            let (ed, vcx) = editing_window(&mut cx, src);
            vcx.update(|w, cx| ed.update(cx, |e, cx| {
                e.open_frontmatter_source(0, w, cx);
                e.anchor = Some(Caret { path: TextPath::top(0), at: 4 });
                e.caret = Caret { path: TextPath::top(0), at: 8 };
                e.delete_back(cx);
                assert_eq!(e.note_text(), "---\n\n---\n\nFirst.\n\nSecond.\n");
                e.undo.close();
                e.delete_back(cx);
                assert_eq!(e.note_text(), "---\n---\n\nFirst.\n\nSecond.\n");
                if by_save {
                    e.commit_edits_quiet(cx);
                    assert_eq!(e.caret, Caret { path: TextPath::top(0), at: 0 });
                } else {
                    e.move_to(Caret { path: TextPath::top(2), at: 2 }, false, cx);
                }
            }));
            vcx.run_until_parked();
            vcx.update(|w, cx| ed.update(cx, |e, cx| {
                assert_eq!(e.note_text(), "First.\n\nSecond.\n", "by_save {by_save}");
                assert_eq!(e.prop_card.source_open, None);
                if !by_save {
                    assert_eq!(e.caret, Caret { path: TextPath::top(1), at: 2 });
                }
                e.undo(&crate::editor::Undo, w, cx);
                assert_eq!(e.note_text(), src, "by_save {by_save}");
            }));
        }
    }

    /// Properties emptied in their source are gone when the note is shown as
    /// text, and until then no second front matter goes in front of them.
    #[test]
    #[cfg(feature = "shot")]
    fn emptied_front_matter_takes_no_second_one_and_is_gone_in_the_source_view() {
        let mut cx = gpui::TestAppContext::single();
        let (ed, vcx) = editing_window(&mut cx, "---\na: 1\n---\n\nBody.\n");
        vcx.update(|w, cx| ed.update(cx, |e, cx| {
            e.open_frontmatter_source(0, w, cx);
            e.anchor = Some(Caret { path: TextPath::top(0), at: 3 });
            e.caret = Caret { path: TextPath::top(0), at: 8 };
            e.delete_back(cx);
            assert_eq!(e.note_text(), "---\n---\n\nBody.\n");
            e.insert_frontmatter_and_open("b: 2", cx);
            assert_eq!(e.note_text(), "---\n---\n\nBody.\n");
            e.set_mode(crate::modes::Mode::Source, w, cx);
            assert_eq!(e.note_text(), "Body.\n");
        }));
    }
}
