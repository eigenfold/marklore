use marklore_core::edit::Step::{List, Quote};

// Steps of a path that are called as the kinds of block are.
fn step_label(step: &Step) -> AnyElement {
    match step {
        Quote(_) => div().child("quote").into_any_element(),
        List(item, _) => div().child(item.to_string()).into_any_element(),
        _ => div().into_any_element(),
    }
}
