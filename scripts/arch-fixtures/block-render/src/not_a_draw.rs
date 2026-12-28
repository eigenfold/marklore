use marklore_core::model::Block;

// Counts what is in a block, and draws nothing.
fn texts(block: &Block) -> usize {
    match block {
        Block::Quote(children) | Block::Details { children, .. } => children.iter().map(texts).sum(),
        Block::List { items, .. } => items.len(),
        _ => 1,
    }
}

// One kind alone: the title row of a fold.
fn fold_title(block: &Block) -> AnyElement {
    match block {
        Block::Details { summary, .. } => div().child(plain(summary)).into_any_element(),
        _ => div().into_any_element(),
    }
}

// Lays a ground under an element that is drawn already.
fn selected(block: &Block, el: AnyElement, ground: Hsla) -> AnyElement {
    let shell = matches!(block, Block::List { .. } | Block::Quote(_) | Block::Details { .. });
    let columns = matches!(block, Block::Columns(_));
    if shell || columns { div().bg(ground).child(el).into_any_element() } else { el }
}

// The same question over several lines.
fn has_ground(block: &Block, el: AnyElement) -> AnyElement {
    let shell = matches!(
        block,
        Block::List { .. }
            | Block::Quote(_)
            | Block::Details { .. }
    );
    if shell { el } else { div().child(el).into_any_element() }
}

#[cfg(test)]
mod tests {
    fn drawn(block: &Block) -> AnyElement {
        match block {
            Block::Quote(_) => div().into_any_element(),
            Block::List { .. } => div().into_any_element(),
            _ => panic!(),
        }
    }
}
