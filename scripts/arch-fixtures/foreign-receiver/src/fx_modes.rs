// ModeState writes from another file through renamed bindings: each marked line counts.
use crate::modes::ModeState;

fn pane(ed: &mut Editor) {
    let m = &mut ed.modes;
    m.last_pane = ActivePane::Source; // counts: let m = &mut x.modes
}

fn pending(m: &mut ModeState) {
    m.source_pending = true; // counts: typed parameter
}
