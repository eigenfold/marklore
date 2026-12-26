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
    table_head_rules_raw(buf.parse_src, buf.math_tokens, events)
}

fn table_head_rules_raw<'a>(
    parse_src: &str,
    math_tokens: Option<&'a HashMap<usize, crate::mathdelim::MathToken>>,
    events: &[(Event<'a>, std::ops::Range<usize>)],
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
                        (Some((_, first)), Some(last)) => parse_src.get(first.start..last).unwrap_or(""),
                        _ => "",
                    };
                    head.push(text);
                } else if first_pending {
                    if let Some(slot) = first_cells.last_mut() {
                        *slot = Some(crate::table::is_strong_events(inner.iter().map(|(ev, range)| match ev {
                            Event::DisplayMath(_) => math_tokens
                                .and_then(|m| m.get(&range.start))
                                .filter(|tok| tok.kind == crate::mathdelim::MathTokenKind::InlineParen)
                                .map_or_else(|| ev.clone(), |tok| Event::InlineMath(tok.tex.as_str().into())),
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

/// Whether `table`'s first column is a row-header column under the same
/// export rules (`table_head_rules_raw`), resolving active reference links,
/// CJK emphasis masking, and `\(…\)` inline math.
pub(crate) fn table_first_column_is_row_header(table: &crate::table::Table) -> bool {
    if table.rows.len() <= 1 {
        return false;
    }
    let mut md = String::from("| |\n| - |\n");
    for row in table.rows.iter().skip(1) {
        let Some(first) = row.first() else {
            return false;
        };
        let text = first.text.trim();
        if text.is_empty() || text.contains(['\n', '\r']) {
            return false;
        }
        md.push_str("| ");
        md.push_str(text);
        md.push_str(" |\n");
    }
    let prepared = prepare_export_source(&md);
    let opts = read_options();
    let events: Vec<(Event<'_>, std::ops::Range<usize>)> = if crate::read::has_active_ref_defs() {
        let mut cb = |broken: pulldown_cmark::BrokenLink<'_>| {
            let label = crate::read::unmask_cjk_punct(&broken.reference, &prepared.cjk_map);
            crate::read::lookup_active_ref_def(&label)
                .map(|(dest, title)| (pulldown_cmark::CowStr::from(dest.to_string()), pulldown_cmark::CowStr::from(title)))
        };
        Parser::new_with_broken_link_callback(prepared.parse_src.as_str(), opts, Some(&mut cb))
            .into_offset_iter()
            .collect()
    } else {
        Parser::new_ext(prepared.parse_src.as_str(), opts)
            .into_offset_iter()
            .collect()
    };
    let math_tokens = (!prepared.math_tokens.is_empty()).then_some(prepared.math_tokens.as_ref());
    table_head_rules_raw(prepared.parse_src.as_str(), math_tokens, &events).1
}
