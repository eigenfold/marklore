//! Prints a formula's display list item by item (for debugging the painter).
//! cargo run -p marklore-math --example dump -- '\left\| x \right\|^2'
fn main() {
    let tex = std::env::args().nth(1).unwrap_or_else(|| r"\left\| \frac{a}{b} \right\|^2".into());
    let f = marklore_math::layout(&tex, true).expect("layout");
    println!("width {:.3} height {:.3} depth {:.3}", f.width(), f.height(), f.depth());
    for item in &f.list.items {
        match item {
            marklore_math::DisplayItem::GlyphPath { x, y, scale, font, char_code, .. } => {
                println!("glyph  x {x:.3} y {y:.3} scale {scale:.3} {font} U+{char_code:04X} {:?}", char::from_u32(*char_code))
            }
            marklore_math::DisplayItem::Line { x, y, width, thickness, .. } => {
                println!("line   x {x:.3} y {y:.3} w {width:.3} t {thickness:.3}")
            }
            marklore_math::DisplayItem::Rect { x, y, width, height, .. } => {
                println!("rect   x {x:.3} y {y:.3} w {width:.3} h {height:.3}")
            }
            marklore_math::DisplayItem::Path { x, y, commands, fill, .. } => {
                println!("path   x {x:.3} y {y:.3} fill {fill} {} commands: {:?}", commands.len(), &commands[..commands.len().min(4)])
            }
        }
    }
}
