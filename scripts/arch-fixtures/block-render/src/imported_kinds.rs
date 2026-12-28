use marklore_core::model::{
    Block::{self, List, Quote},
    Inline,
};

// The kinds are told apart under the names the file imported.
fn preview_block(block: &Block, style: &TextStyle) -> AnyElement {
    match block {
        Quote(children) => div().border_l_2().children(children.iter().map(|b| preview_block(b, style))).into_any_element(),
        List { items, .. } => div().children(items.iter().map(|item| item_row(item, style))).into_any_element(),
        _ => div().into_any_element(),
    }
}

// Asks about an element that is drawn already.
fn selected(block: &Block, el: AnyElement, ground: Hsla) -> AnyElement {
    if matches!(block, List { .. } | Quote(_)) { div().bg(ground).child(el).into_any_element() } else { el }
}
