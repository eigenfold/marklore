//! Images in exported HTML: alt text, figures with captions and widths, image rows.

use super::*;

pub(super) fn collect_image_alt(
    buf: &ParseBuf<'_>,
    events: &[(Event<'_>, std::ops::Range<usize>)],
) -> String {
    let mut alt = String::new();
    for (ev, r) in events {
        match ev {
            Event::Text(t) | Event::Code(t) | Event::InlineMath(t) => {
                alt.push_str(&unmask(t, buf.marker));
            }
            Event::DisplayMath(t) => {
                if let Some(tok) = buf.math_tokens.and_then(|m| m.get(&r.start)) {
                    if matches!(
                        tok.kind,
                        crate::mathdelim::MathTokenKind::InlineParen
                            | crate::mathdelim::MathTokenKind::Display
                    ) {
                        alt.push_str(&unmask(&tok.tex, buf.marker));
                    }
                } else {
                    alt.push_str(&unmask(t, buf.marker));
                }
            }
            Event::SoftBreak | Event::HardBreak => alt.push(' '),
            Event::InlineHtml(h) if buf.in_table_cell && export_table::is_table_structure_tag(h) => {
                alt.push_str(&unmask(h, buf.marker));
            }
            _ => {}
        }
    }
    alt
}

pub(super) fn render_image_or_figure(
    img_html: String,
    spec: &ImageSpec,
    figure_class: Option<&str>,
    in_row: bool,
) -> String {
    let Some(title) = spec.title.as_deref().map(str::trim).filter(|t| !t.is_empty()) else {
        return img_html;
    };
    let cls = figure_class.map_or_else(|| "image-figure".to_string(), |c| format!("image-figure {c}"));
    let style = if in_row {
        match spec.width {
            Some(ImageWidth::Percent(p)) => {
                if (p - p.round()).abs() < 0.05 {
                    format!(" style=\"width: {}%;\"", p.round() as i64)
                } else {
                    format!(" style=\"width: {p:.1}%;\"")
                }
            }
            Some(ImageWidth::Pixels(px)) => format!(" style=\"width: {}px;\"", px.round() as i64),
            None => String::new(),
        }
    } else if let Some(ImageWidth::Percent(p)) = spec.width {
        if (p - p.round()).abs() < 0.05 {
            format!(" style=\"--fig-w: {}%;\"", p.round() as i64)
        } else {
            format!(" style=\"--fig-w: {p:.1}%;\"")
        }
    } else {
        String::new()
    };
    format!(
        "<figure class=\"{cls}\"{style}>{img_html}<figcaption>{}</figcaption></figure>",
        escape_html(title)
    )
}

pub(super) fn render_image_group_html(
    specs: &[(ImageSpec, Option<String>)],
    is_row: bool,
    base_cls: Option<&str>,
    align: Option<&str>,
    ctx: &mut ExportContext<'_>,
) -> Result<String, ExportError> {
    let any_caption = specs
        .iter()
        .any(|(s, _)| s.title.as_deref().is_some_and(|t| !t.trim().is_empty()));
    let align_cls = align
        .filter(|a| *a == "left" || *a == "right")
        .map(|a| format!("image-align-{a}"));
    if !any_caption {
        let mut rendered = Vec::with_capacity(specs.len());
        for (spec, height) in specs {
            rendered.push(ctx.resolve_and_render_img_with_height(spec, height.as_deref())?);
        }
        let body = rendered.join(" ");
        let mut cls = base_cls.map(str::to_string);
        if let Some(a) = &align_cls
            && let Some(c) = &mut cls
        {
            c.push(' ');
            c.push_str(a);
        }
        return Ok(match cls {
            Some(c) => format!("<p class=\"{c}\">{body}</p>\n"),
            None => format!("<p>{body}</p>\n"),
        });
    }
    if specs.len() == 1 {
        let (spec, height) = &specs[0];
        let img = ctx.resolve_and_render_img_with_height(spec, height.as_deref())?;
        let extra = match (base_cls, align_cls.as_deref()) {
            (Some(b), Some(a)) => Some(format!("{b} {a}")),
            (Some(b), None) => Some(b.to_string()),
            (None, Some(a)) => Some(a.to_string()),
            (None, None) => None,
        };
        let fig = render_image_or_figure(img, spec, extra.as_deref(), false);
        return Ok(format!("{fig}\n"));
    }
    let mut rendered = Vec::with_capacity(specs.len());
    for (spec, height) in specs {
        let img = ctx.resolve_and_render_img_with_height(spec, height.as_deref())?;
        rendered.push(render_image_or_figure(img, spec, None, is_row));
    }
    let mut cls = base_cls.unwrap_or("image-line").to_string();
    if let Some(a) = &align_cls {
        cls.push(' ');
        cls.push_str(a);
    }
    Ok(format!("<div class=\"{cls}\">{}</div>\n", rendered.join(" ")))
}

pub(super) fn try_render_image_paragraph(
    buf: &ParseBuf<'_>,
    events: &[(Event<'_>, std::ops::Range<usize>)],
    ctx: &mut ExportContext<'_>,
    wrap_p: bool,
) -> Result<Option<String>, ExportError> {
    let marker = buf.marker;
    let mut specs: Vec<(ImageSpec, Option<String>, bool)> = Vec::new();
    let mut i = 0;
    while i < events.len() {
        match &events[i].0 {
            Event::Start(Tag::Image { dest_url, title, .. }) => {
                let end = skip_event(events, i);
                let alt = collect_image_alt(buf, &events[i + 1..end - 1]);
                let t = unmask(title, marker);
                specs.push((
                    ImageSpec {
                        src: unmask(dest_url, marker).into(),
                        alt,
                        title: (!t.is_empty()).then(|| t.into()),
                        width: None,
                    },
                    None,
                    false,
                ));
                i = end;
            }
            Event::InlineHtml(h) => {
                let raw = unmask(h, marker);
                if let Some((spec, height)) = parse_export_img_tag(&raw) {
                    specs.push((spec, height, true));
                    i += 1;
                } else {
                    return Ok(None);
                }
            }
            Event::SoftBreak => i += 1,
            Event::Text(t) if t.trim().is_empty() => i += 1,
            _ => return Ok(None),
        }
    }
    if specs.is_empty() {
        return Ok(None);
    }
    let any_caption = specs
        .iter()
        .any(|(s, _, _)| s.title.as_deref().is_some_and(|t| !t.trim().is_empty()));
    if !wrap_p && !any_caption {
        return Ok(None);
    }
    let all_html = specs.iter().all(|(_, _, is_html)| *is_html);
    let all_width = specs.iter().all(|(s, _, _)| s.width.is_some());
    let is_row = specs.len() > 1 && all_html && all_width;
    let base_cls = if is_row {
        Some("image-row")
    } else if all_html {
        Some("image-line")
    } else {
        None
    };
    let pairs: Vec<(ImageSpec, Option<String>)> = specs.into_iter().map(|(s, h, _)| (s, h)).collect();
    render_image_group_html(&pairs, is_row, base_cls, None, ctx).map(Some)
}
