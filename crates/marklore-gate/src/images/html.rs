use std::sync::Arc;

use gpui::prelude::*;
use gpui::{
    AnyElement, App, Bounds, Element, ElementId, GlobalElementId, InspectorElementId,
    LayoutId, Pixels, Style, Window, canvas, div, px, relative,
};
use marklore_core::images::ImageWidth;
use marklore_core::rawview::Align;

use crate::textblock::TextStyle;

use crate::imgdecode::{DecodeTarget, ImageProblem};
use super::{
    IMG_GAP_Y, ImageContext, ImageKey, ImageLookup, ImagePaint, LoadSource, LocalProblemCard,
    PaintImage, placeholder_size, render_local_problem_card, resolve_for_display,
};

// ---------------------------------------------------------------------------
// HTML <img> Element for rawdraw.rs (borrows GPUI's `img()` element)
// ---------------------------------------------------------------------------

struct HtmlImageElement {
    src: Arc<str>,
    alt: String,
    title: Option<String>,
    caption_wash: Option<gpui::Hsla>,
    width: Option<ImageWidth>,
    align: Align,
    is_row_item: bool,
    /// The width a percentage is of (the text column, or the row).
    col_w: f32,
    style: TextStyle,
    ctx: Option<ImageContext>,
    child: Option<AnyElement>,
    pending: Option<(ImageKey, LoadSource, usize, DecodeTarget)>,
    loaded_key: Option<ImageKey>,
    hover_id: Option<ElementId>,
}

impl Element for HtmlImageElement {
    type RequestLayoutState = ();
    type PrepaintState = ();

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, ()) {
        let mut outer = Style::default();
        if !self.is_row_item {
            outer.size.width = relative(1.).into();
        }
        let col_w = self.col_w;
        let alt_title = if self.alt.trim().is_empty() {
            marklore_core::i18n::t("图片").to_string()
        } else {
            self.alt.trim().to_string()
        };

        self.pending = None;
        self.loaded_key = None;
        let mut local_problem = false;
        let mut img_w = col_w;

        let built: AnyElement = if let Some(ctx) = &self.ctx {
            match resolve_for_display(ctx, &self.src) {
                Err(ImageProblem::Remote(url)) => render_problem_card(
                    &marklore_core::i18n::tf!("{alt_title}（远程图片默认禁用）", alt_title => alt_title),
                    &url,
                    &self.style,
                ),
                Err(ImageProblem::Invalid(reason)) => {
                    render_problem_card(&alt_title, reason, &self.style)
                }
                Ok((key, resolved)) => {
                    let scale = window.scale_factor();
                    match ctx.store.read(cx).peek(&key) {
                        ImageLookup::Loaded(image, meta) => {
                            let (w, h) = meta.display_size(self.width, col_w, ctx.viewport_h);
                            img_w = w;
                            let target = DecodeTarget::Display {
                                explicit_width: self.width,
                                col_w,
                                viewport_h: ctx.viewport_h,
                                scale,
                            };
                            self.loaded_key = Some(key.clone());
                            let image = ImagePaint::new(PaintImage::from_source(image, resolved, target), key, ctx);
                            canvas(|_, _, _| (), move |bounds, _, window, cx| {
                                image.paint(bounds, window, cx);
                            }).w(px(w)).h(px(h)).into_any_element()
                        }
                        ImageLookup::Failed(reason) => {
                            if let ImageKey::Local(source) = key {
                                local_problem = true;
                                let card = LocalProblemCard {
                                    title: alt_title,
                                    failure: reason,
                                    source,
                                    owner: ctx.store.read(cx).owner.clone(),
                                };
                                let id = format!("html-image-problem:{}:{}:{}", ctx.block_ix, self.src, self.alt);
                                render_local_problem_card(&card, px(col_w), id.into(), cx)
                            } else {
                                render_problem_card(&alt_title, &reason.reason, &self.style)
                            }
                        }
                        ImageLookup::Loading(meta) => {
                            let (w, h) = placeholder_size(self.width, meta, col_w, ctx.viewport_h);
                            img_w = w;
                            let target = DecodeTarget::Display {
                                explicit_width: self.width,
                                col_w,
                                viewport_h: ctx.viewport_h,
                                scale,
                            };
                            self.pending = Some((key, resolved, ctx.block_ix, target));
                            render_loading_box(&alt_title, w, h, &self.style)
                        }
                        ImageLookup::Unloaded(meta) => {
                            let (w, h) = placeholder_size(self.width, meta, col_w, ctx.viewport_h);
                            img_w = w;
                            let target = DecodeTarget::Display {
                                explicit_width: self.width,
                                col_w,
                                viewport_h: ctx.viewport_h,
                                scale,
                            };
                            self.pending = Some((key, resolved, ctx.block_ix, target));
                            render_loading_box(&alt_title, w, h, &self.style)
                        }
                    }
                }
            }
        } else {
            render_problem_card(&alt_title, &self.src, &self.style)
        };

        let built = match (&self.loaded_key, &self.hover_id) {
            (Some(_), Some(id)) => {
                let id = id.clone();
                let base = div().id(id.clone()).relative().flex_none().child(built);
                if let Some(overlay) = crate::motion::current_hover_overlay(window) {
                    let visual = crate::motion::HoverVisual::Outline {
                        color: crate::theme::palette().accent,
                        max_alpha: 0.25,
                        dilate: 3.0,
                        shadow: false,
                    };
                    crate::motion::attach_note_hover(
                        base,
                        &overlay,
                        crate::motion::OverlayKey::Id(id),
                        visual,
                        crate::shell_style::motion::BASE,
                        false,
                        true,
                    )
                    .into_any_element()
                } else {
                    base.hover(|s| s.shadow(crate::rawdraw::prose_shadow(1.0, 0.0, 0.0, 0.0)))
                        .into_any_element()
                }
            }
            _ => built,
        };

        let cap = if !local_problem {
            let wrap_w = if self.is_row_item {
                img_w
            } else {
                super::caption::lone_caption_wrap_width(img_w, col_w)
            };
            let cap_align = if self.is_row_item {
                gpui::TextAlign::Center
            } else {
                super::caption::html_align_to_text_align(self.align)
            };
            super::caption::build_caption(self.title.as_deref(), wrap_w, cap_align, &self.style, window)
        } else {
            None
        };

        // Where it is drawn, for resizing it (`imgedit.rs`).
        let hits = self.ctx.as_ref().filter(|_| !local_problem)
            .and_then(|c| Some((c.hits.clone()?, c.layout.clone()?)));
        let built = match (cap, hits) {
            (Some(cap), Some((hits, image))) => {
                let room = px(col_w);
                let row = self.is_row_item;
                let fig = div().flex_none().flex().flex_col();
                let fig = if self.is_row_item {
                    fig.items_center()
                } else {
                    match self.align {
                        Align::Left => fig.items_start(),
                        Align::Right => fig.items_end(),
                        Align::Center | Align::None => fig.items_center(),
                    }
                };
                fig.child(built)
                    .child(super::caption::render_caption_canvas(cap, self.caption_wash))
                    .on_children_prepainted(move |b, _, _| {
                        if let Some(img_b) = b.first() {
                            hits.record(image.clone(), *img_b, b.get(1).copied(), room, row);
                        }
                    })
                    .into_any_element()
            }
            (Some(cap), None) => {
                let fig = div().flex_none().flex().flex_col();
                let fig = if self.is_row_item {
                    fig.items_center()
                } else {
                    match self.align {
                        Align::Left => fig.items_start(),
                        Align::Right => fig.items_end(),
                        Align::Center | Align::None => fig.items_center(),
                    }
                };
                fig.child(built)
                    .child(super::caption::render_caption_canvas(cap, self.caption_wash))
                    .into_any_element()
            }
            (None, Some((hits, image))) => {
                let room = px(col_w);
                let row = self.is_row_item;
                div()
                    .flex_none()
                    .child(built)
                    .on_children_prepainted(move |b, _, _| {
                        if let Some(b) = b.first() {
                            hits.record(image.clone(), *b, None, room, row);
                        }
                    })
                    .into_any_element()
            }
            (None, None) => built,
        };
        let wrapped = if local_problem {
            outer.size.width = relative(1.0).into();
            built
        } else if self.is_row_item {
            built
        } else {
            let row = div().w_full().flex().flex_row();
            let row = match self.align {
                Align::Left => row.justify_start(),
                Align::Right => row.justify_end(),
                Align::Center | Align::None => row.justify_center(),
            };
            row.child(built).into_any_element()
        };

        let mut el = wrapped;
        let child_id = el.request_layout(window, cx);
        self.child = Some(el);
        let id = window.request_layout(outer, [child_id], cx);
        (id, ())
    }

    fn prepaint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector: Option<&InspectorElementId>,
        _bounds: Bounds<Pixels>,
        _rl: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) {
        if let Some(ctx) = &self.ctx {
            if let Some((key, source, block_ix, target)) = self.pending.take() {
                ctx.store.update(cx, |s, cx| {
                    s.record_preview_owner(&key);
                    s.request_load(key, source, block_ix, target, cx);
                });
            } else if let Some(key) = &self.loaded_key {
                ctx.store.read(cx).touch_in_block(key, ctx.block_ix);
            }
        }
        if let Some(child) = &mut self.child {
            child.prepaint(window, cx);
        }
    }

    fn paint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector: Option<&InspectorElementId>,
        _bounds: Bounds<Pixels>,
        _rl: &mut (),
        _pp: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) {
        if let Some(child) = &mut self.child {
            child.paint(window, cx);
        }
    }
}

fn render_loading_box(label: &str, w: f32, h: f32, style: &TextStyle) -> AnyElement {
    let p = crate::theme::palette();
    div()
        .relative()
        .w(px(w))
        .h(px(h))
        .rounded(px(6.0))
        .border_1()
        .border_color(p.line)
        .bg(p.image_loading_bg)
        .flex()
        .items_center()
        .justify_center()
        .px(px(8.0))
        .text_size(px(crate::shell_style::ui_scale().md.size))
        .text_color(style.muted)
        .child(label.to_string())
        .when(cfg!(feature = "shot"), |d| {
            #[cfg(feature = "shot")]
            {
                d.child(crate::chromefont::probe("image-loading"))
            }
            #[cfg(not(feature = "shot"))]
            d
        })
        .into_any_element()
}

fn render_problem_card(title: &str, reason: &str, style: &TextStyle) -> AnyElement {
    let p = crate::theme::palette();
    div()
        .relative()
        .w_full()
        .max_w(px(680.0))
        .p(px(14.0))
        .rounded(px(6.0))
        .border_1()
        .border_color(p.line)
        .bg(p.image_card_bg)
        .flex()
        .flex_col()
        .gap(px(4.0))
        .child(
            div()
                .text_size(px(crate::shell_style::ui_scale().md.size))
                .text_color(style.color)
                .child(title.to_string()),
        )
        .child(
            div()
                .text_size(px(crate::shell_style::ui_scale().sm.size))
                .text_color(style.muted)
                .child(reason.to_string()),
        )
        .when(cfg!(feature = "shot"), |d| {
            #[cfg(feature = "shot")]
            {
                d.child(crate::chromefont::probe("image-problem-card"))
            }
            #[cfg(not(feature = "shot"))]
            d
        })
        .into_any_element()
}

pub fn render_html_image(
    src: &Arc<str>,
    alt: &str,
    title: Option<&str>,
    caption_wash: Option<gpui::Hsla>,
    width: Option<ImageWidth>,
    align: Align,
    is_row_item: bool,
    col_w: f32,
    margins: bool,
    style: &TextStyle,
    ctx: Option<&ImageContext>,
    (flow, index): (usize, usize),
) -> AnyElement {
    let el = HtmlImageElement {
        src: src.clone(),
        alt: alt.to_string(),
        title: title.map(str::to_string),
        caption_wash,
        width,
        align,
        is_row_item,
        col_w: col_w.max(40.0),
        style: style.clone(),
        ctx: ctx.cloned(),
        child: None,
        pending: None,
        loaded_key: None,
        hover_id: ctx.map(|ctx| format!("html-image-hover:{}:{}:{flow}:{index}", ctx.store.entity_id(), ctx.block_ix).into()),
    }
    .into_any_element();
    if is_row_item || !margins {
        el
    } else {
        div().w_full().my(px(IMG_GAP_Y)).child(el).into_any_element()
    }
}
