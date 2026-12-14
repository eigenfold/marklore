//! Tables in exported HTML: header rules read from the parsed table, and
//! table-structure tag detection for safe cell rendering.

use super::*;

/// Whether `html` is a raw HTML table-structure tag (`</td>`, `<tr>`, …) that
/// must be escaped when rendering a table cell so it cannot break the table.
pub(super) fn is_table_structure_tag(html: &str) -> bool {
    const TABLE_TAGS: &[&str] = &["table", "caption", "colgroup", "col", "thead", "tbody", "tfoot", "tr", "th", "td"];
    export_html::tag_name_and_rest(html.trim())
        .is_some_and(|(_, tag, _, _)| TABLE_TAGS.contains(&tag.as_str()))
}

/// A table's header rules (`crate::table`) read from its parsed events: whether
/// the header row is blank and whether the first column is row headers. Row
/// headers are classified from the resolved cell events via
/// `crate::table::is_strong_events`, mapping export's masked inline math back
/// to `Event::InlineMath` at the boundary.
pub(super) fn table_head_rules(
    buf: &ParseBuf<'_>,
    events: &[(Event<'_>, std::ops::Range<usize>)],
) -> (bool, bool) {
    let mut head: Vec<&str> = Vec::new();
    let mut first_cells: Vec<Option<bool>> = Vec::new();
    let mut in_head = false;
    let mut first_pending = false;
    let mut i = 0;
    while i < events.len() {
        match &events[i].0 {
            Event::Start(Tag::TableHead) => in_head = true,
            Event::End(TagEnd::TableHead) => in_head = false,
            Event::Start(Tag::TableRow) if !in_head => {
                first_cells.push(None);
                first_pending = true;
            }
            Event::Start(Tag::TableCell) => {
                let end = skip_event(events, i);
                let inner = &events[i + 1..end - 1];
                if in_head {
                    let text = match (inner.first(), inner.iter().map(|(_, r)| r.end).max()) {
                        (Some((_, first)), Some(last)) => buf.parse_src.get(first.start..last).unwrap_or(""),
                        _ => "",
                    };
                    head.push(text);
                } else if first_pending {
                    if let Some(slot) = first_cells.last_mut() {
                        *slot = Some(crate::table::is_strong_events(inner.iter().map(|(ev, range)| match ev {
                            Event::DisplayMath(_)
                                if buf
                                    .math_tokens
                                    .and_then(|m| m.get(&range.start))
                                    .is_some_and(|tok| tok.kind == crate::mathdelim::MathTokenKind::InlineParen) =>
                            {
                                Event::InlineMath(buf.math_tokens.unwrap()[&range.start].tex.as_str().into())
                            }
                            _ => ev.clone(),
                        })));
                    }
                    first_pending = false;
                }
                i = end;
                continue;
            }
            _ => {}
        }
        i += 1;
    }
    (
        !head.is_empty() && crate::table::cells_are_blank(head),
        !first_cells.is_empty() && first_cells.into_iter().all(|c| c == Some(true)),
    )
}
