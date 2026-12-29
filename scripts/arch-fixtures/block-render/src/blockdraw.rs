use marklore_core::model::Block;

pub(crate) fn render_block(block: &Block) -> AnyElement {
    match block {
        Block::Quote(_) => div().bg(palette().bq_bg).into_any_element(),
        Block::List { .. } => div().into_any_element(),
        _ => div().into_any_element(),
    }
}
