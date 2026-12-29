use Node::{List, Quote};
use marklore_core::model::Block as Node;

// The names of the file, though `Node` is explained below its first use.
fn preview_block(block: &Node) -> AnyElement {
    match block {
        Quote(_) => div().border_l_2().into_any_element(),
        List { .. } => div().into_any_element(),
        _ => div().into_any_element(),
    }
}

// An inner import hides them.
fn step_label(step: &marklore_core::edit::Step) -> AnyElement {
    use marklore_core::edit::Step::{List, Quote};
    match step {
        Quote(_) => div().child("quote").into_any_element(),
        List(item, _) => div().child(item.to_string()).into_any_element(),
        _ => div().into_any_element(),
    }
}
