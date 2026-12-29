use marklore_core::edit::Step;

// The kinds of block under the names this function alone imports; `Node` is
// told what it is only below.
fn preview_block(block: &marklore_core::model::Block) -> AnyElement {
    use Node::{List, Quote};
    use marklore_core::model::Block as Node;
    match block {
        Quote(_) => div().border_l_2().into_any_element(),
        List { .. } => div().into_any_element(),
        _ => div().into_any_element(),
    }
}

// The same names, and here they are steps of a path.
fn step_label(step: &Step) -> AnyElement {
    use marklore_core::edit::Step::{List, Quote};
    match step {
        Quote(_) => div().child("quote").into_any_element(),
        List(item, _) => div().child(item.to_string()).into_any_element(),
        _ => div().into_any_element(),
    }
}

// A kind under another name, next to one under its own.
fn card_block(block: &marklore_core::model::Block) -> AnyElement {
    use marklore_core::model::Block::{Details, Quote as Cited};
    match block {
        Cited(_) => div().border_l_2().into_any_element(),
        Details { summary, .. } => div().child(plain(summary)).into_any_element(),
        _ => div().into_any_element(),
    }
}

// All kinds at once, in the scope of one arm.
fn peek_block(peek: &Peek) -> AnyElement {
    match peek {
        Peek::Block(block) => {
            use marklore_core::model::Block::*;
            match block {
                Quote(_) => div().border_l_2().into_any_element(),
                Columns(_) => div().flex().into_any_element(),
                _ => div().into_any_element(),
            }
        }
        // Outside that scope the names are not those of the kinds.
        Peek::Path(Quote | List) => div().into_any_element(),
    }
}

fn path_label(crumb: &Crumb) -> AnyElement {
    match crumb {
        Quote(name) | List(name) => div().child(name.clone()).into_any_element(),
        Columns(at) => div().child(at.to_string()).into_any_element(),
    }
}
