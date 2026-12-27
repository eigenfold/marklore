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
    Focusable, FontWeight, Hsla, KeyBinding, MouseButton, MouseDownEvent, PathBuilder, Pixels,
    SharedString, Window, actions, canvas, div, point, px, relative,
};
use marklore_core::Document;
use marklore_core::edit::{Caret, FM_TITLE_SLOT, Flat, TextPath};
use marklore_core::properties::{
    PropIcon, PropKind, PropertyField, add_property, edit_text, format_date, is_technical,
    kind_icon, known_property, read_properties, remove_property, set_property,
    split_frontmatter_block, summary_when_field, title_field,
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

#[cfg(feature = "shot")]
thread_local! {
    static PREVIEW_PROP_HITS: RefCell<std::collections::HashMap<String, Bounds<Pixels>>> = RefCell::new(std::collections::HashMap::new());
}

#[cfg(feature = "shot")]
pub(crate) fn preview_prop_hit(target: &str) -> Option<Bounds<Pixels>> {
    PREVIEW_PROP_HITS.with(|h| h.borrow().get(target).copied())
}

pub(crate) fn focus_order(
    source: &str,
    has_h1: bool,
    editable: bool,
    unfolded: bool,
    more_open: bool,
    editing: Option<&PropEdit>,
) -> Vec<PropFocusTarget> {
    let parts = split_frontmatter_block(source);
    let all = read_properties(parts.yaml);
    let title_f = (!has_h1).then(|| title_field(&all)).flatten();
    let mut out = Vec::new();
    if editable && title_f.is_some() && !matches!(editing, Some(PropEdit::Title { .. })) {
        out.push(PropFocusTarget::Title);
    }
    out.push(PropFocusTarget::Summary);
    if !unfolded {
        return out;
    }
    let fields: Vec<&PropertyField> = all
        .iter()
        .filter(|f| title_f.is_none_or(|tf| !std::ptr::eq(*f, tf)))
        .collect();
    let push_row = |out: &mut Vec<PropFocusTarget>, f: &PropertyField| {
        if editable {
            if !matches!(editing, Some(PropEdit::Value { key, .. }) if key == &f.key) {
                out.push(PropFocusTarget::Value(f.key.clone()));
            }
            out.push(PropFocusTarget::Delete(f.key.clone()));
        } else if f.kind == PropKind::Url {
            out.push(PropFocusTarget::Url(f.key.clone()));
        }
    };
    for f in fields.iter().copied().filter(|f| !is_technical(&f.key)) {
        push_row(&mut out, f);
    }
    let tools: Vec<&PropertyField> = fields
        .iter()
        .copied()
        .filter(|f| is_technical(&f.key))
        .collect();
    if !tools.is_empty() {
        if !more_open {
            out.push(PropFocusTarget::More);
        } else {
            for f in tools {
                push_row(&mut out, f);
            }
        }
    }
    if editable && !matches!(editing, Some(PropEdit::Add { .. })) {
        out.push(PropFocusTarget::Add);
        out.push(PropFocusTarget::Source);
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

fn fm_pill_box() -> gpui::Div {
    let pc = crate::theme::props_card();
    div()
        .flex_none()
        .px(px(7.0))
        .py(px(1.0))
        .rounded(px(4.0))
        .bg(pc.pill_bg)
        .text_color(pc.pill_fg)
        .text_size(px(crate::shell_style::ui_scale().sm.size))
        .line_height(px(crate::shell_style::ui_scale().sm.line_height))
}

/// Pill tag matching Electron `.fm-pill` (adapted from `Ely-GPUI-Components` `Tag`).
fn fm_pill(text: &str) -> AnyElement {
    fm_pill_box().child(text.to_string()).into_any_element()
}

fn fm_pill_selectable(
    text: &str,
    editor: &Entity<Editor>,
    path: TextPath,
    pill_style: &TextStyle,
) -> AnyElement {
    fm_pill_box()
        .cursor(CursorStyle::IBeam)
        .child(
            TextBlock::new(editor.clone(), path, pill_style.clone())
                .with_flat(Flat::from_code(text))
                .no_wrap(true),
        )
        .into_any_element()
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
        let Some(src) = self.doc.frontmatter_source(&p) else {
            return false;
        };
        let parts = split_frontmatter_block(src);
        let candidate =
            marklore_core::properties::join_frontmatter_block(parts.lead, next_yaml, parts.tail);
        if candidate == src {
            return false;
        }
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
        let fields = read_properties(yaml);
        let Some(field) = title_field(&fields) else {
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
        let mut remeasure = true;
        match edit {
            PropEdit::First | PropEdit::Add { .. } => {
                let key = self.prop_key_input.read(cx).text.clone();
                let val = self.prop_value_input.read(cx).text.clone();
                if !key.trim().is_empty() {
                    if matches!(edit, PropEdit::First) {
                        let next = add_property("", &key, &val);
                        self.checkpoint_isolated();
                        self.insert_frontmatter_and_open(&next, cx);
                        remeasure = false;
                    } else if let Some(src) = self.doc.frontmatter_source(&TextPath::top(block)) {
                        let yaml = split_frontmatter_block(src).yaml;
                        let next = add_property(yaml, &key, &val);
                        self.apply_frontmatter_yaml(block, &next, cx);
                    }
                }
            }
            PropEdit::Value {
                key,
                orig_edit_text,
                ..
            } => {
                let raw_val = self.prop_value_input.read(cx).text.clone();
                if raw_val != orig_edit_text {
                    if let Some(src) = self.doc.frontmatter_source(&TextPath::top(block)) {
                        let yaml = split_frontmatter_block(src).yaml;
                        let next = set_property(yaml, &key, raw_val.trim());
                        self.apply_frontmatter_yaml(block, &next, cx);
                    }
                }
            }
            PropEdit::Title { key, orig_text, .. } => {
                let trimmed = self.prop_value_input.read(cx).text.trim().to_string();
                if trimmed != orig_text {
                    if let Some(src) = self.doc.frontmatter_source(&TextPath::top(block)) {
                        let yaml = split_frontmatter_block(src).yaml;
                        let next = set_property(yaml, &key, &trimmed);
                        self.apply_frontmatter_yaml(block, &next, cx);
                    }
                }
            }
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

    fn render_frontmatter_source(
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
                crate::codeedit::code_body_box(text.into_any_element()).on_mouse_down(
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
        focus_order(
            src,
            self.doc.frontmatter_has_leading_h1(block_ix),
            self.editable,
            self.prop_card.unfolded,
            self.prop_card.more_open,
            self.prop_card.editing.as_ref(),
        )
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
                self.commit_prop_edit_only(false, window, cx);
                self.prop_card.unfolded = !self.prop_card.unfolded;
                if !self.prop_card.unfolded {
                    self.clear_folded_fm_value_selection();
                }
                self.remeasure_doc_block(0);
                self.prop_card.focused_target = Some(PropFocusTarget::Summary);
                cx.notify();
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
                self.prop_card.more_open = true;
                self.remeasure_doc_block(0);
                let next_order = self.prop_focus_order(0);
                self.prop_card.focused_target = next_order
                    .get(cur_ix.min(next_order.len().saturating_sub(1)))
                    .cloned();
                cx.notify();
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

    pub(crate) fn render_frontmatter_block(
        &self,
        this: &Entity<Editor>,
        path: &TextPath,
        source: &str,
    ) -> AnyElement {
        if self.prop_card.source_open == Some(path.block) {
            return self.render_frontmatter_source(this, path, source, &self.style);
        }
        PropCardRoot {
            ed: this.clone(),
            block_ix: path.block,
            source: source.to_string(),
            style: self.style.clone(),
        }
        .into_any_element()
    }
}

#[derive(IntoElement)]
struct PropCardRoot {
    ed: Entity<Editor>,
    block_ix: usize,
    source: String,
    style: TextStyle,
}

impl RenderOnce for PropCardRoot {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        ensure_keys_bound(cx);
        let fh = self.ed.read(cx).prop_focus_handle(cx);
        let (has_h1, editable, unfolded, more_open, editing, source_open, stored_focus) = {
            let ed = self.ed.read(cx);
            (
                ed.doc.frontmatter_has_leading_h1(self.block_ix),
                ed.editable,
                ed.prop_card.unfolded,
                ed.prop_card.more_open,
                ed.prop_card.editing.clone(),
                ed.prop_card.source_open,
                ed.prop_card.focused_target.clone(),
            )
        };
        let is_editing = editing.is_some() || source_open == Some(self.block_ix);
        let order = focus_order(
            &self.source,
            has_h1,
            editable,
            unfolded,
            more_open,
            editing.as_ref(),
        );
        let active_focus = (!is_editing && fh.is_focused(window))
            .then(|| {
                stored_focus
                    .filter(|t| order.contains(t))
                    .or_else(|| order.first().cloned())
            })
            .flatten();
        let card = render_prop_card(
            &self.source,
            has_h1,
            unfolded,
            more_open,
            &self.style,
            PropCardMode::Editor {
                ed: self.ed.read(cx),
                this: &self.ed,
                block_ix: self.block_ix,
                focused: active_focus.as_ref(),
            },
        );
        let mut wrap = div()
            .id(("prop-card-root", self.block_ix))
            .w_full()
            .track_focus(&fh)
            .tab_index(0)
            .child(card);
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

enum PropCardMode<'a> {
    Editor {
        ed: &'a Editor,
        this: &'a Entity<Editor>,
        block_ix: usize,
        focused: Option<&'a PropFocusTarget>,
    },
    Preview {
        on_toggle: Option<Rc<dyn Fn(&mut Window, &mut App)>>,
        on_more: Option<Rc<dyn Fn(&mut Window, &mut App)>>,
        on_open_url: Option<Rc<dyn Fn(String, &mut Window, &mut App)>>,
    },
}

/// The shared keyboard focus ring (`focus::ring`) on a property control.
fn focus_ring_overlay() -> AnyElement {
    crate::shell_style::focus::ring(crate::shell_style::radius::SM, crate::shell_style::focus::Kind::Button)
        .into_any_element()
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

struct PropValCtx<'a> {
    this: &'a Entity<Editor>,
    block_ix: usize,
    val_style: TextStyle,
    url_style: TextStyle,
    pill_style: TextStyle,
    next_slot: &'a mut usize,
}

impl<'a> PropValCtx<'a> {
    fn new(this: &'a Entity<Editor>, block_ix: usize, style: &TextStyle, next_slot: &'a mut usize) -> Self {
        let p = crate::theme::palette();
        let pc = crate::theme::props_card();
        let mut val_style = style.clone();
        val_style.font = crate::shell_style::cached_ui_font().unwrap_or_else(|| style.font.clone());
        let ui = crate::shell_style::ui_scale();
        val_style.size = px(ui.md.size);
        val_style.line_height = ui.md.line_height / ui.md.size;
        val_style.color = p.ink;
        let mut url_style = val_style.clone();
        url_style.color = p.accent;
        let mut pill_style = val_style.clone();
        pill_style.size = px(ui.sm.size);
        pill_style.line_height = ui.sm.line_height / ui.sm.size;
        pill_style.color = pc.pill_fg;
        Self { this, block_ix, val_style, url_style, pill_style, next_slot }
    }

    fn take_path(&mut self) -> TextPath {
        let slot = *self.next_slot;
        *self.next_slot += 1;
        Document::frontmatter_card_path(self.block_ix, slot)
    }
}

fn render_prop_value(
    f: &PropertyField,
    row_ix: usize,
    mut sel: Option<&mut PropValCtx<'_>>,
    preview_open_url: Option<&Rc<dyn Fn(String, &mut Window, &mut App)>>,
) -> AnyElement {
    let p = crate::theme::palette();
    match f.kind {
        PropKind::List => {
            if f.items.is_empty() {
                div().text_color(p.muted).opacity(0.7).child(marklore_core::i18n::t("空")).into_any_element()
            } else {
                div()
                    .flex()
                    .flex_row()
                    .flex_wrap()
                    .items_center()
                    .gap_x(px(4.0))
                    .gap_y(px(2.0))
                    .children(f.items.iter().map(|item| match sel.as_deref_mut() {
                        Some(ctx) => {
                            let path = ctx.take_path();
                            fm_pill_selectable(item, ctx.this, path, &ctx.pill_style)
                        }
                        None => fm_pill(item),
                    }))
                    .into_any_element()
            }
        }
        PropKind::Bool => {
            let on = f.text.eq_ignore_ascii_case("true");
            div().flex().items_center().py(px(2.0)).child(fm_checkbox(on)).into_any_element()
        }
        PropKind::Date => {
            let text = format_date(&f.text, false);
            match sel {
                Some(ctx) => {
                    let path = ctx.take_path();
                    div()
                        .cursor(CursorStyle::IBeam)
                        .child(
                            TextBlock::new(ctx.this.clone(), path, ctx.val_style.clone())
                                .with_flat(Flat::from_code(&text)),
                        )
                        .into_any_element()
                }
                None => div().text_color(p.ink).child(text).into_any_element(),
            }
        }
        PropKind::Url => match sel {
            Some(ctx) => {
                let path = ctx.take_path();
                let link_flat = Flat::from_inlines(&[marklore_core::Inline::Link {
                    dest: f.text.clone(),
                    title: String::new(),
                    ref_label: None,
                    children: vec![marklore_core::Inline::Text {
                        text: f.text.clone(),
                        marks: Default::default(),
                    }],
                }]);
                div()
                    .cursor_pointer()
                    .child(
                        TextBlock::new(ctx.this.clone(), path, ctx.url_style.clone())
                            .with_flat(link_flat),
                    )
                    .into_any_element()
            }
            None => {
                if let Some(cb) = preview_open_url {
                    let cb = cb.clone();
                    let url = f.text.clone();
                    #[cfg(feature = "shot")]
                    let hit_key = format!("url:{}", f.key);
                    div()
                        .id(("preview-fm-url", row_ix))
                        .relative()
                        .self_start()
                        .cursor_pointer()
                        .text_color(p.accent)
                        .hover(|s| s.underline())
                        .tooltip(crate::tooltip::Tooltip::text(url.clone()))
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .on_click(move |_, window, cx| cb(url.clone(), window, cx))
                        .child(f.text.clone())
                        .when(cfg!(feature = "shot"), |d| {
                            #[cfg(feature = "shot")]
                            {
                                d.child(bounds_recorder(move |b| {
                                    PREVIEW_PROP_HITS.with(|h| {
                                        h.borrow_mut().insert(hit_key.clone(), b);
                                    });
                                }))
                            }
                            #[cfg(not(feature = "shot"))]
                            d
                        })
                        .into_any_element()
                } else {
                    div()
                        .text_color(p.accent)
                        .underline()
                        .child(f.text.clone())
                        .into_any_element()
                }
            }
        },
        PropKind::Complex | PropKind::Text => {
            if f.text.is_empty() {
                div().text_color(p.muted).opacity(0.7).child(marklore_core::i18n::t("空")).into_any_element()
            } else if f.key.eq_ignore_ascii_case("notebook") || f.key.eq_ignore_ascii_case("section") {
                let pill = match sel {
                    Some(ctx) => {
                        let path = ctx.take_path();
                        fm_pill_selectable(&f.text, ctx.this, path, &ctx.pill_style)
                    }
                    None => fm_pill(&f.text),
                };
                div().flex().items_center().child(pill).into_any_element()
            } else {
                match sel {
                    Some(ctx) => {
                        let path = ctx.take_path();
                        div()
                            .cursor(CursorStyle::IBeam)
                            .child(
                                TextBlock::new(ctx.this.clone(), path, ctx.val_style.clone())
                                    .with_flat(Flat::from_code(&f.text)),
                            )
                            .into_any_element()
                    }
                    None => div().text_color(p.ink).child(f.text.clone()).into_any_element(),
                }
            }
        }
    }
}

fn render_prop_card(
    source: &str,
    has_h1: bool,
    unfolded: bool,
    more_open: bool,
    style: &TextStyle,
    mode: PropCardMode<'_>,
) -> AnyElement {
    let p = crate::theme::palette();
    let pc = crate::theme::props_card();
    let n = f32::from(style.size);
    let parts = split_frontmatter_block(source);
    let all = read_properties(parts.yaml);
    let title_f = (!has_h1).then(|| title_field(&all)).flatten();

    // Fields shown inside the card (excludes `title` when displayed above).
    let fields: Vec<(usize, &PropertyField)> = all
        .iter()
        .enumerate()
        .filter(|(_, f)| match title_f {
            Some(tf) => !std::ptr::eq(*f, tf),
            None => true,
        })
        .collect();

    let mut root = div().w_full().relative().flex().flex_col();
    if matches!(mode, PropCardMode::Preview { .. }) {
        #[cfg(feature = "shot")]
        PREVIEW_PROP_HITS.with(|h| h.borrow_mut().clear());
    }
    if matches!(mode, PropCardMode::Editor { .. }) {
        root = root
            .cursor(CursorStyle::Arrow)
            .when(cfg!(feature = "shot"), |d| {
                #[cfg(feature = "shot")]
                {
                    d.child(crate::chromefont::probe("prop-card"))
                }
                #[cfg(not(feature = "shot"))]
                d
            });
    }

    // 1. Page title above the card when no leading H1 names the note.
    if let Some(tf) = title_f {
        let title_size = px(n * crate::sections::HEAD_SCALE[0]);
        let title_mb = px(0.3 * n);
        let is_editing_title = matches!(
            &mode,
            PropCardMode::Editor { ed, block_ix, .. }
                if matches!(&ed.prop_card.editing, Some(PropEdit::Title { block, .. }) if *block == *block_ix)
        );
        if is_editing_title {
            if let PropCardMode::Editor { ed, .. } = &mode {
                let eb = ed.prop_card.edit_bounds.clone();
                root = root.child(
                    div()
                        .relative()
                        .w_full()
                        .mb(title_mb)
                        .ml(px(-5.0))
                        .px(px(4.0))
                        .rounded(px(4.0))
                        .border_1()
                        .border_color(pc.input_border)
                        .bg(p.paper)
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .child(ed.prop_value_input.clone())
                        .child(bounds_recorder(move |b| eb.set(Some(b)))),
                );
            }
        } else if let PropCardMode::Editor { ed, this, block_ix, focused } = &mode {
            let block_ix = *block_ix;
            let paint_rev = ed.doc_rev();
            let hits_t = ed.prop_card.hits.clone();
            if ed.editable {
                let ed_c = (*this).clone();
                let is_focused = *focused == Some(&PropFocusTarget::Title);
                root = root.child(
                    div()
                        .id(("fm-title", block_ix))
                        .relative()
                        .w_full()
                        .mb(title_mb)
                        .font(style.font.clone())
                        .text_size(title_size)
                        .line_height(relative(1.3))
                        .font_weight(FontWeight::BOLD)
                        .text_color(p.reading_ink)
                        .rounded(px(4.0))
                        .cursor(CursorStyle::IBeam)
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .on_click(move |_, window, cx| {
                            ed_c.update(cx, |e, cx| {
                                if !e.preview_hit_is_stale(paint_rev) {
                                    e.start_edit_title(block_ix, window, cx);
                                }
                            });
                        })
                        .child(tf.text.clone())
                        .when(is_focused, |d| d.child(focus_ring_overlay()))
                        .child(bounds_recorder(move |b| {
                            hits_t.borrow_mut().title = Some(b);
                        })),
                );
            } else {
                let mut title_style = style.heading(1);
                title_style.color = p.reading_ink;
                let title_path = Document::frontmatter_card_path(block_ix, FM_TITLE_SLOT);
                root = root.child(
                    div()
                        .id(("fm-title", block_ix))
                        .relative()
                        .w_full()
                        .mb(title_mb)
                        .cursor(CursorStyle::IBeam)
                        .child(
                            TextBlock::new((*this).clone(), title_path, title_style)
                                .with_flat(Flat::from_code(&tf.text)),
                        )
                        .child(bounds_recorder(move |b| {
                            hits_t.borrow_mut().title = Some(b);
                        })),
                );
            }
        } else {
            root = root.child(
                div()
                    .w_full()
                    .mb(title_mb)
                    .font(style.font.clone())
                    .text_size(title_size)
                    .line_height(relative(1.3))
                    .font_weight(FontWeight::BOLD)
                    .text_color(p.reading_ink)
                    .child(tf.text.clone()),
            );
        }
    }

    // 2. Summary row (`when` + `N 项属性` + chevron).
    let field_refs: Vec<&PropertyField> = fields.iter().map(|(_, f)| *f).collect();
    let when_field = summary_when_field(&field_refs);
    let count_label = marklore_core::i18n::t_plural(fields.len(), "{n} 项属性", "{n} property", "{n} properties");
    let hover_bg = p.hover;
    let ink_col = p.ink;
    let muted_col = p.muted;

    let mut summary_content = Vec::new();
    if let Some(wf) = when_field {
        let when_text = if wf.kind == PropKind::Date {
            format_date(&wf.text, true)
        } else {
            wf.text.clone()
        };
        summary_content.push(
            div()
                .text_color(p.ink)
                .opacity(0.78)
                .child(when_text)
                .into_any_element(),
        );
    }
    summary_content.push(
        div()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(4.0))
            .child(count_label)
            .child(
                icon(
                    if unfolded {
                        Icon::ChevronDown
                    } else {
                        Icon::ChevronRight
                    },
                    10.0,
                    muted_col,
                )
                .flex_none(),
            )
            .into_any_element(),
    );

    let summary_base = div()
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
        .text_size(px(crate::shell_style::ui_scale().md.size))
        .text_color(muted_col)
        .hover(move |s| s.bg(hover_bg).text_color(ink_col))
        .children(summary_content);

    let summary_el = match &mode {
        PropCardMode::Editor { ed, this, block_ix, focused } => {
            let block_ix = *block_ix;
            let paint_rev = ed.doc_rev();
            let ed_toggle = (*this).clone();
            let hits_sum = ed.prop_card.hits.clone();
            let is_focused = *focused == Some(&PropFocusTarget::Summary);
            summary_base
                .id(("fm-summary", block_ix))
                .relative()
                .cursor_pointer()
                .when(is_focused, |d| d.bg(hover_bg).text_color(ink_col))
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_click(move |_, window, cx| {
                    ed_toggle.update(cx, |e, cx| {
                        if e.preview_hit_is_stale(paint_rev) {
                            return;
                        }
                        e.clear_index_focus();
                        e.commit_prop_edit_only(false, window, cx);
                        e.prop_card.unfolded = !e.prop_card.unfolded;
                        if !e.prop_card.unfolded {
                            e.clear_folded_fm_value_selection();
                        }
                        e.remeasure_doc_block(block_ix);
                        cx.notify();
                    });
                })
                .when(is_focused, |d| d.child(focus_ring_overlay()))
                .child(bounds_recorder(move |b| {
                    hits_sum.borrow_mut().summary = Some(b);
                }))
                .into_any_element()
        }
        PropCardMode::Preview { on_toggle, .. } => {
            let mut s = summary_base.id("preview-fm-summary").relative();
            if let Some(cb) = on_toggle {
                let cb = cb.clone();
                s = s
                    .cursor_pointer()
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_click(move |_, window, cx| cb(window, cx));
            }
            #[cfg(feature = "shot")]
            {
                s = s.child(bounds_recorder(|b| {
                    PREVIEW_PROP_HITS.with(|h| {
                        h.borrow_mut().insert("summary".to_string(), b);
                    });
                }));
            }
            s.into_any_element()
        }
    };
    root = root.child(summary_el);

    // 3. Unfolded rows + technical fold + optional bottom actions/add row.
    if unfolded {
        let shown: Vec<(usize, &PropertyField)> = fields
            .iter()
            .copied()
            .filter(|(_, f)| !is_technical(&f.key))
            .collect();
        let tools: Vec<(usize, &PropertyField)> = fields
            .iter()
            .copied()
            .filter(|(_, f)| is_technical(&f.key))
            .collect();

        let mut rows_col = div()
            .w_full()
            .mt(px(6.0))
            .pt(px(2.0))
            .pb(px(6.0))
            .border_b_1()
            .border_color(p.line)
            .flex()
            .flex_col();

        let mut next_slot = 1usize;
        let render_row = |row_ix: usize, f: &PropertyField, next_slot: &mut usize| -> AnyElement {
            let key_el = render_prop_key(f);
            let PropCardMode::Editor { ed, this, block_ix, focused } = &mode else {
                let preview_open_url = match &mode {
                    PropCardMode::Preview { on_open_url, .. } => on_open_url.as_ref(),
                    PropCardMode::Editor { .. } => None,
                };
                return div()
                    .w_full()
                    .min_h(px(crate::shell_style::ui_scale().prop_row_h))
                    .px(px(6.0))
                    .py(px(2.0))
                    .mx(px(-6.0))
                    .rounded(px(5.0))
                    .text_size(px(crate::shell_style::ui_scale().md.size))
                    .line_height(px(crate::shell_style::ui_scale().md.line_height))
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(10.0))
                    .child(key_el)
                    .child(div().flex_1().min_w_0().child(render_prop_value(f, row_ix, None, preview_open_url)))
                    .into_any_element();
            };
            let editable = ed.editable;
            let row_base = div()
                .w_full()
                .min_h(px(crate::shell_style::ui_scale().prop_row_h))
                .px(px(6.0))
                .py(px(2.0))
                .mx(px(-6.0))
                .rounded(px(5.0))
                .text_size(px(crate::shell_style::ui_scale().md.size))
                .line_height(px(crate::shell_style::ui_scale().md.line_height))
                .flex()
                .flex_row()
                .items_center()
                .gap(px(10.0))
                .child(key_el.when(!editable, |d| {
                    d.on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                }));

            let block_ix = *block_ix;
            let paint_rev = ed.doc_rev();
            let hits = ed.prop_card.hits.clone();
            let is_editing_val = matches!(
                &ed.prop_card.editing,
                Some(PropEdit::Value { block, key, .. }) if *block == block_ix && key == &f.key
            );
            let row_group = SharedString::from(format!("fm-row-{block_ix}-{row_ix}"));
            let val_bounds_cell = Rc::new(Cell::new(Bounds::default()));
            let del_bounds_cell = Rc::new(Cell::new(Bounds::default()));
            let val_hits_cell = val_bounds_cell.clone();
            let del_hits_cell = del_bounds_cell.clone();
            let row_has_focus = focused
                .and_then(|t| t.row_key())
                .is_some_and(|k| k == f.key);
            let val_focused = focused.is_some_and(|t| {
                matches!(t, PropFocusTarget::Value(k) | PropFocusTarget::Url(k) if k == &f.key)
            });
            let del_focused = focused.is_some_and(|t| {
                matches!(t, PropFocusTarget::Delete(k) if k == &f.key)
            });

            let value_el: AnyElement = if is_editing_val {
                let eb = ed.prop_card.edit_bounds.clone();
                div()
                    .relative()
                    .flex_1()
                    .min_w_0()
                    .rounded(px(4.0))
                    .border_1()
                    .border_color(pc.input_border)
                    .bg(p.paper)
                    .px(px(6.0))
                    .py(px(2.0))
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .child(ed.prop_value_input.clone())
                    .child(bounds_recorder(move |b| {
                        eb.set(Some(b));
                        val_hits_cell.set(b);
                    }))
                    .into_any_element()
            } else {
                let ed_val = (*this).clone();
                let key_click = f.key.clone();
                let val_cursor = match f.kind {
                    PropKind::Bool | PropKind::Complex => CursorStyle::PointingHand,
                    PropKind::Url if !editable => CursorStyle::PointingHand,
                    _ => CursorStyle::IBeam,
                };
                let mut val_ctx = (!editable).then(|| PropValCtx::new(this, block_ix, style, next_slot));
                let val_has_slots = !marklore_core::edit::frontmatter_field_texts(f).is_empty();
                let mut val_btn = div()
                    .id(("fm-val", row_ix))
                    .relative()
                    .flex_1()
                    .min_w_0()
                    .rounded(px(4.0))
                    .py(px(1.0))
                    .child(render_prop_value(f, row_ix, val_ctx.as_mut(), None))
                    .when(val_focused, |d| d.child(focus_ring_overlay()))
                    .child(bounds_recorder(move |b| val_hits_cell.set(b)));
                if editable {
                    val_btn = val_btn
                        .cursor(val_cursor)
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .on_click(move |_, window, cx| {
                            ed_val.update(cx, |e, cx| {
                                if !e.preview_hit_is_stale(paint_rev) {
                                    e.start_edit_value(block_ix, &key_click, window, cx);
                                }
                            });
                        });
                } else if !val_has_slots {
                    val_btn = val_btn
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation());
                }
                val_btn.into_any_element()
            };

            let mut row = row_base
                .group(row_group.clone())
                .relative()
                .when(row_has_focus, |d| d.bg(hover_bg))
                .hover(move |s| s.bg(hover_bg))
                .child(value_el);

            if editable {
                let ed_del = (*this).clone();
                let key_del = f.key.clone();
                let danger_col = p.danger;
                let del_hover = p.hover;
                row = row.child(
                    div()
                        .id(("fm-del", row_ix))
                        .relative()
                        .flex_none()
                        .size(px(22.0))
                        .rounded(px(4.0))
                        .flex()
                        .items_center()
                        .justify_center()
                        .cursor_pointer()
                        .opacity(if row_has_focus { 1.0 } else { 0.0 })
                        .group_hover(row_group, |s| s.opacity(1.0))
                        .hover(move |s| s.bg(del_hover).text_color(danger_col))
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .on_click(move |_, window, cx| {
                            ed_del.update(cx, |e, cx| {
                                if !e.preview_hit_is_stale(paint_rev) {
                                    e.remove_prop_row(block_ix, &key_del, window, cx);
                                }
                            });
                        })
                        .child(icon(Icon::Close, 13.0, if del_focused { danger_col } else { p.muted }).flex_none())
                        .when(del_focused, |d| d.child(focus_ring_overlay()))
                        .child(bounds_recorder(move |b| del_hits_cell.set(b))),
                );
            }

            let key_hit = f.key.clone();
            row.child(
                canvas(
                    |_, _, _| (),
                    move |_, _, _, _| {
                        hits.borrow_mut().rows.push((
                            key_hit.clone(),
                            val_bounds_cell.get(),
                            del_bounds_cell.get(),
                        ));
                    },
                )
                .absolute()
                .size_0(),
            )
            .into_any_element()
        };

        for (ix, f) in shown {
            rows_col = rows_col.child(render_row(ix, f, &mut next_slot));
        }

        if !tools.is_empty() {
            if !more_open {
                let more_base = div()
                    .self_start()
                    .px(px(6.0))
                    .py(px(2.0))
                    .mt(px(2.0))
                    .ml(px(-6.0))
                    .rounded(px(5.0))
                    .text_size(px(crate::shell_style::ui_scale().sm.size))
                    .text_color(p.muted)
                    .hover(move |s| s.bg(hover_bg))
                    .child(marklore_core::i18n::tf!("另 {} 项", tools.len()));
                let more_el = match &mode {
                    PropCardMode::Editor { ed, this, block_ix, focused } => {
                        let block_ix = *block_ix;
                        let paint_rev = ed.doc_rev();
                        let ed_more = (*this).clone();
                        let hits_more = ed.prop_card.hits.clone();
                        let is_focused = *focused == Some(&PropFocusTarget::More);
                        more_base
                            .id(("fm-more", block_ix))
                            .relative()
                            .cursor_pointer()
                            .when(is_focused, |d| d.bg(hover_bg))
                            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                            .on_click(move |_, _, cx| {
                                ed_more.update(cx, |e, cx| {
                                    if e.preview_hit_is_stale(paint_rev) {
                                        return;
                                    }
                                    e.clear_index_focus();
                                    e.prop_card.more_open = true;
                                    e.remeasure_doc_block(block_ix);
                                    cx.notify();
                                });
                            })
                            .when(is_focused, |d| d.child(focus_ring_overlay()))
                            .child(bounds_recorder(move |b| {
                                hits_more.borrow_mut().more = Some(b);
                            }))
                            .into_any_element()
                    }
                    PropCardMode::Preview { on_more, .. } => {
                        let mut m = more_base.id("preview-fm-more").relative();
                        if let Some(cb) = on_more {
                            let cb = cb.clone();
                            m = m
                                .cursor_pointer()
                                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                                .on_click(move |_, window, cx| cb(window, cx));
                        }
                        #[cfg(feature = "shot")]
                        {
                            m = m.child(bounds_recorder(|b| {
                                PREVIEW_PROP_HITS.with(|h| {
                                    h.borrow_mut().insert("more".to_string(), b);
                                });
                            }));
                        }
                        m.into_any_element()
                    }
                };
                rows_col = rows_col.child(more_el);
            } else {
                for (ix, f) in tools {
                    rows_col = rows_col.child(render_row(ix, f, &mut next_slot));
                }
            }
        }

        if let PropCardMode::Editor { ed, this, block_ix, focused } = &mode {
            if ed.editable {
                let block_ix = *block_ix;
                let paint_rev = ed.doc_rev();
                let hits = &ed.prop_card.hits;
                let add_focused = *focused == Some(&PropFocusTarget::Add);
                let src_focused = *focused == Some(&PropFocusTarget::Source);
                let is_adding = matches!(
                    &ed.prop_card.editing,
                    Some(PropEdit::Add { block }) if *block == block_ix
                );
                if is_adding {
                    rows_col = rows_col.child(ed.render_prop_pair_row(30.0, 6.0, 10.0, p.paper));
                } else {
                    let ed_add = (*this).clone();
                    let ed_src = (*this).clone();
                    let hits_add = hits.clone();
                    let hits_src = hits.clone();
                    let btn_hover = p.hover;
                    let btn_ink = p.ink;
                    let btn_muted = p.muted;

                    rows_col = rows_col.child(
                        div()
                            .w_full()
                            .mt(px(4.0))
                            .ml(px(-6.0))
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(4.0))
                            .child(
                                div()
                                    .id(("fm-add", block_ix))
                                    .relative()
                                    .flex()
                                    .flex_row()
                                    .items_center()
                                    .gap(px(5.0))
                                    .px(px(6.0))
                                    .py(px(3.0))
                                    .rounded(px(5.0))
                                    .text_size(px(crate::shell_style::ui_scale().md.size))
                                    .text_color(if add_focused { btn_ink } else { btn_muted })
                                    .when(add_focused, |d| d.bg(btn_hover))
                                    .cursor_pointer()
                                    .hover(move |s| s.bg(btn_hover).text_color(btn_ink))
                                    .on_mouse_down(MouseButton::Left, |_, _, cx| {
                                        cx.stop_propagation()
                                    })
                                    .on_click(move |_, window, cx| {
                                        ed_add.update(cx, |e, cx| {
                                            if !e.preview_hit_is_stale(paint_rev) {
                                                e.start_add_prop(block_ix, window, cx);
                                            }
                                        });
                                    })
                                    .child(icon(Icon::Plus, 14.0, btn_muted).flex_none())
                                    .child(marklore_core::i18n::t("添加属性"))
                                    .when(add_focused, |d| d.child(focus_ring_overlay()))
                                    .child(bounds_recorder(move |b| {
                                        hits_add.borrow_mut().add = Some(b);
                                    })),
                            )
                            .child(
                                div()
                                    .id(("fm-source", block_ix))
                                    .relative()
                                    .px(px(6.0))
                                    .py(px(3.0))
                                    .rounded(px(5.0))
                                    .text_size(px(crate::shell_style::ui_scale().md.size))
                                    .text_color(if src_focused { btn_ink } else { btn_muted })
                                    .when(src_focused, |d| d.bg(btn_hover))
                                    .cursor_pointer()
                                    .hover(move |s| s.bg(btn_hover).text_color(btn_ink))
                                    .on_mouse_down(MouseButton::Left, |_, _, cx| {
                                        cx.stop_propagation()
                                    })
                                    .on_click(move |_, window, cx| {
                                        ed_src.update(cx, |e, cx| {
                                            if !e.preview_hit_is_stale(paint_rev) {
                                                e.open_frontmatter_source(block_ix, window, cx);
                                            }
                                        });
                                    })
                                    .child(marklore_core::i18n::t("编辑源码"))
                                    .when(src_focused, |d| d.child(focus_ring_overlay()))
                                    .child(bounds_recorder(move |b| {
                                        hits_src.borrow_mut().source = Some(b);
                                    })),
                            ),
                    );
                }
            }
        }

        root = root.child(rows_col);
    }

    root.into_any_element()
}

/// Read-only properties card for link preview (`render_frontmatter_block` layout).
pub(crate) fn render_frontmatter_readonly(
    source: &str,
    has_h1: bool,
    unfolded: bool,
    more_open: bool,
    style: &TextStyle,
    on_toggle: Option<Rc<dyn Fn(&mut Window, &mut App)>>,
    on_more: Option<Rc<dyn Fn(&mut Window, &mut App)>>,
    on_open_url: Option<Rc<dyn Fn(String, &mut Window, &mut App)>>,
) -> AnyElement {
    render_prop_card(
        source,
        has_h1,
        unfolded,
        more_open,
        style,
        PropCardMode::Preview { on_toggle, on_more, on_open_url },
    )
}

pub(crate) fn apply_pending_prop_to_doc(
    doc: &Document,
    edit: &PropEdit,
    draft_key: &str,
    draft_val: &str,
) -> Option<String> {
    match edit {
        PropEdit::First => {
            if draft_key.trim().is_empty() {
                return None;
            }
            let next = add_property("", draft_key, draft_val);
            let mut cloned = doc.clone();
            cloned.insert_frontmatter(&next).then(|| cloned.save())
        }
        PropEdit::Add { block } => {
            if draft_key.trim().is_empty() {
                return None;
            }
            let p = TextPath::top(*block);
            let src = doc.frontmatter_source(&p)?;
            let parts = split_frontmatter_block(src);
            let next = add_property(parts.yaml, draft_key, draft_val);
            let candidate =
                marklore_core::properties::join_frontmatter_block(parts.lead, &next, parts.tail);
            if candidate == src {
                return None;
            }
            let mut cloned = doc.clone();
            cloned
                .set_frontmatter_source(&p, candidate)
                .then(|| cloned.save())
        }
        PropEdit::Value {
            block,
            key,
            orig_edit_text,
        } => {
            if draft_val == orig_edit_text {
                return None;
            }
            let p = TextPath::top(*block);
            let src = doc.frontmatter_source(&p)?;
            let parts = split_frontmatter_block(src);
            let next = set_property(parts.yaml, key, draft_val.trim());
            let candidate =
                marklore_core::properties::join_frontmatter_block(parts.lead, &next, parts.tail);
            if candidate == src {
                return None;
            }
            let mut cloned = doc.clone();
            cloned
                .set_frontmatter_source(&p, candidate)
                .then(|| cloned.save())
        }
        PropEdit::Title {
            block,
            key,
            orig_text,
        } => {
            let trimmed = draft_val.trim();
            if trimmed == orig_text {
                return None;
            }
            let p = TextPath::top(*block);
            let src = doc.frontmatter_source(&p)?;
            let parts = split_frontmatter_block(src);
            let next = set_property(parts.yaml, key, trimmed);
            let candidate =
                marklore_core::properties::join_frontmatter_block(parts.lead, &next, parts.tail);
            if candidate == src {
                return None;
            }
            let mut cloned = doc.clone();
            cloned
                .set_frontmatter_source(&p, candidate)
                .then(|| cloned.save())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prop_card_focus_order_matches_electron_across_read_and_edit() {
        let yaml = "---\ntitle: Demo\ndate: 2026-04-01\nsource: https://example.com/a\ntags: [x]\nuuid: t-1\nhome: https://example.org/b\n---";
        assert_eq!(
            focus_order(yaml, false, false, false, false, None),
            vec![PropFocusTarget::Summary]
        );
        assert_eq!(
            focus_order(yaml, false, false, true, false, None),
            vec![
                PropFocusTarget::Summary,
                PropFocusTarget::Url("source".into()),
                PropFocusTarget::Url("home".into()),
                PropFocusTarget::More,
            ]
        );
        assert_eq!(
            focus_order(yaml, false, false, true, true, None),
            vec![
                PropFocusTarget::Summary,
                PropFocusTarget::Url("source".into()),
                PropFocusTarget::Url("home".into()),
            ]
        );
        assert_eq!(
            focus_order(yaml, false, true, true, false, None),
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
            focus_order(yaml, true, true, true, true, Some(&PropEdit::Value {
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
        let src = "---\na: 1\nb: 2\n---\n\n# Title\n\nBody.\n";
        let mut cx = gpui::TestAppContext::single();
        let (ed, vcx) = editing_window(&mut cx, src);
        vcx.update(|w, cx| ed.update(cx, |e, cx| {
            e.caret = Caret { path: TextPath::top(2), at: 3 };
            e.anchor = Some(Caret { path: TextPath::top(1), at: 1 });
            e.set_code_open(&TextPath::top(2), true);
            e.remove_prop_row(0, "a", w, cx);
            assert_eq!(e.note_text(), "---\nb: 2\n---\n\n# Title\n\nBody.\n");
            e.remove_prop_row(0, "b", w, cx);
            assert_eq!(e.note_text(), "# Title\n\nBody.\n");
            assert_eq!(e.caret, Caret { path: TextPath::top(1), at: 3 });
            assert_eq!(e.anchor, Some(Caret { path: TextPath::top(0), at: 1 }));
            assert!(e.is_code_open(&TextPath::top(1)) && !e.is_code_open(&TextPath::top(2)));
            assert_eq!(e.list.item_count(), e.doc.blocks.len());
        }));
        vcx.run_until_parked();
        vcx.update(|w, cx| ed.update(cx, |e, cx| {
            e.undo(&crate::editor::Undo, w, cx);
            assert_eq!(e.note_text(), "---\nb: 2\n---\n\n# Title\n\nBody.\n");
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
}
