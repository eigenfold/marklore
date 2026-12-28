use marklore_core::model::Block;

fn preview_block(block: &Block, style: &TextStyle) -> AnyElement {
    match block {
        Block::Quote(children) => div().border_l_2().children(children.iter().map(|b| preview_block(b, style))).into_any_element(),
        Block::List { items, .. } => {
            let mut col = div().flex().flex_col();
            for item in items {
                col = col.child(item_row(item, style));
            }
            col.into_any_element()
        }
        _ => div().into_any_element(),
    }
}

fn item_block(block: &Block, open: bool) -> AnyElement {
    match block {
        Block::Quote(children) if matches!(children.first(), Some(Block::Paragraph(_))) => div().border_l_2().into_any_element(),
        Block::List { items, .. } if open => div().child(items.len().to_string()).into_any_element(),
        _ => div().into_any_element(),
    }
}

fn card_columns(shares: &[f32], room: f32) -> AnyElement {
    let widths = marklore_core::columns::widths(shares, room);
    div().children(widths.into_iter().map(|w| div().w(px(w)))).into_any_element()
}

fn quote_ground(p: &Palette) -> Hsla {
    p.bq_bg
}

fn box_ground(p: &Palette) -> Hsla {
    p.task_box_bg
}
