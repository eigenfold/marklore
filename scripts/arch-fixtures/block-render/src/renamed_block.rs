use marklore_core::model::Block as Node;

type Kind = marklore_core::model::Block;

fn card_block(block: &Node) -> AnyElement {
    match block {
        Node::Quote(_) => div().border_l_2().into_any_element(),
        Node::Details { summary, .. } => div().child(plain(summary)).into_any_element(),
        _ => div().into_any_element(),
    }
}

fn card_kind(block: &Kind) -> AnyElement {
    match block {
        Kind::Quote(_) => div().border_l_2().into_any_element(),
        Kind::List { .. } => div().into_any_element(),
        _ => div().into_any_element(),
    }
}
