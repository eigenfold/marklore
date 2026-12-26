//! The table picker (`插入表格`): a grid of cells that grows with the
//! selection, a line saying the size, the `首行为表头` and `首列为表头` check
//! rows and `自定义尺寸…`, which opens the size form. It opens from the
//! toolbar's table button and from the context menu's `插入表格` row.
//!
//! The grid shows 8 × 8 cells and one more than the selection on each axis,
//! up to 12 × 12; the selection counts the header row when there is one
//! (`markdown::table`). Both check rows are one remembered choice, shared
//! with the form (`table_insert_header`, `table_insert_row_header`). `H` in
//! the grid toggles `首行为表头` without moving the focus.

use gpui::prelude::*;
use gpui::{App, Context, CursorStyle, Div, EventEmitter, FocusHandle, KeyBinding, MouseButton, Pixels, Size, Window, actions, div, px, size};
use marklore_core::i18n::{t, tf};

use crate::editor::toolbar::markdown::TableShape;
use crate::icons::{self, Icon};
use crate::shell_style::{elevation, layout, radius, space, tabular_nums, ui_font};

actions!(table_picker, [PickUp, PickDown, PickLeft, PickRight, PickHome, PickConfirm, PickTab, PickShiftTab, PickClose, PickHeader]);

pub(crate) fn bind_keys(cx: &mut App) {
    let c = Some("TablePicker");
    crate::keys::bind_keys(cx, [
        KeyBinding::new("up", PickUp, c),
        KeyBinding::new("down", PickDown, c),
        KeyBinding::new("left", PickLeft, c),
        KeyBinding::new("right", PickRight, c),
        KeyBinding::new("home", PickHome, c),
        KeyBinding::new("enter", PickConfirm, c),
        KeyBinding::new("space", PickConfirm, c),
        KeyBinding::new("tab", PickTab, c),
        KeyBinding::new("shift-tab", PickShiftTab, c),
        KeyBinding::new("escape", PickClose, c),
        KeyBinding::new("h", PickHeader, c),
        KeyBinding::new("shift-h", PickHeader, c),
    ]);
}

/// Largest grid and the size it starts at.
pub(crate) const MAX_GRID: usize = 12;
const MIN_GRID: usize = 8;
const CELL: f32 = space::S4;
const GAP: f32 = space::S1;
const PAD: f32 = space::S2;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PickFocus {
    Grid,
    Header,
    RowHeader,
    Custom,
}

const STOPS: [PickFocus; 4] = [PickFocus::Grid, PickFocus::Header, PickFocus::RowHeader, PickFocus::Custom];

/// A key the picker takes, from its own bindings or from the context menu.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PickKey {
    Up,
    Down,
    Left,
    Right,
    Home,
    Confirm,
    Tab,
    ShiftTab,
    /// `H`: toggles `首行为表头` from the grid.
    Header,
    Close,
}

/// What a key or a click did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PickerEvent {
    /// Insert a table of this shape.
    Insert(TableShape),
    /// Open the size form.
    Custom,
    /// Close the picker (Esc).
    Close,
    /// Left from the first column: back to the menu row that opened it.
    Back,
}

/// The picker's state, without any UI.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Picker {
    pub cols: usize,
    pub rows: usize,
    pub focus: PickFocus,
    pub header: bool,
    pub row_header: bool,
}

/// How a grid cell is drawn.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CellLook {
    Rest,
    Range,
    Head,
}

impl Picker {
    /// Opens on 3 × 3 with the remembered header choices.
    pub(crate) fn new(header: bool, row_header: bool) -> Self {
        Picker { cols: 3, rows: 3, focus: PickFocus::Grid, header, row_header }
    }

    pub(crate) fn remembered() -> Self {
        let s = crate::settings::current();
        Self::new(s.table_insert_header, s.table_insert_row_header)
    }

    /// The grid shown: 8 cells, one more than the selection, at most 12.
    pub(crate) fn grid(&self) -> (usize, usize) {
        let axis = |n: usize| MAX_GRID.min(MIN_GRID.max(n + 1));
        (axis(self.cols), axis(self.rows))
    }

    pub(crate) fn shape(&self) -> TableShape {
        TableShape { columns: self.cols, rows: self.rows, header: self.header, row_header: self.row_header }
    }

    pub(crate) fn cell(&self, col: usize, row: usize) -> CellLook {
        if col >= self.cols || row >= self.rows {
            CellLook::Rest
        } else if (self.header && row == 0) || (self.row_header && col == 0) {
            CellLook::Head
        } else {
            CellLook::Range
        }
    }

    /// `4 列 × 3 行 · 含表头`.
    pub(crate) fn label(&self) -> String {
        let size = tf!("{cols} 列 × {rows} 行", cols => self.cols, rows => self.rows);
        format!("{size} · {}", if self.header { t("含表头") } else { t("无表头") })
    }

    /// The cell under the pointer (1-based) becomes the selection.
    pub(crate) fn hover(&mut self, cols: usize, rows: usize) -> bool {
        let next = (cols.clamp(1, MAX_GRID), rows.clamp(1, MAX_GRID));
        let changed = (self.cols, self.rows) != next;
        (self.cols, self.rows) = next;
        changed
    }

    fn toggle(&mut self, which: PickFocus) {
        match which {
            PickFocus::Header => self.header = !self.header,
            PickFocus::RowHeader => self.row_header = !self.row_header,
            PickFocus::Grid | PickFocus::Custom => {}
        }
    }

    fn moved(&mut self, cols: usize, rows: usize) -> Result<bool, PickerEvent> {
        self.hover(cols, rows);
        Ok(false)
    }

    fn step_focus(&mut self, forward: bool) {
        let ix = STOPS.iter().position(|&s| s == self.focus).unwrap_or(0);
        let n = STOPS.len();
        self.focus = STOPS[if forward { (ix + 1) % n } else { (ix + n - 1) % n }];
    }

    /// Applies `key`; the event for the host, if any. A toggle is reported
    /// as `Ok(true)` so the host can remember it.
    pub(crate) fn key(&mut self, key: PickKey) -> Result<bool, PickerEvent> {
        use PickFocus::*;
        match (key, self.focus) {
            (PickKey::Close, _) => Err(PickerEvent::Close),
            (PickKey::Tab, _) => {
                self.step_focus(true);
                Ok(false)
            }
            (PickKey::ShiftTab, _) => {
                self.step_focus(false);
                Ok(false)
            }
            (PickKey::Left, Grid) if self.cols == 1 => Err(PickerEvent::Back),
            (PickKey::Left, Grid) => self.moved(self.cols - 1, self.rows),
            (PickKey::Right, Grid) => self.moved(self.cols + 1, self.rows),
            (PickKey::Up, Grid) => self.moved(self.cols, self.rows.saturating_sub(1)),
            (PickKey::Down, Grid) => self.moved(self.cols, self.rows + 1),
            (PickKey::Home, Grid) => self.moved(1, 1),
            (PickKey::Confirm, Grid) => Err(PickerEvent::Insert(self.shape())),
            (PickKey::Header, Grid) => {
                self.toggle(Header);
                Ok(true)
            }
            (PickKey::Header, _) => Ok(false),
            (PickKey::Confirm, Custom) => Err(PickerEvent::Custom),
            (PickKey::Confirm, which) => {
                self.toggle(which);
                Ok(true)
            }
            (PickKey::Down, Custom) | (PickKey::Right | PickKey::Left, _) => Ok(false),
            (PickKey::Down, _) => {
                self.step_focus(true);
                Ok(false)
            }
            (PickKey::Up | PickKey::Home, _) => {
                if key == PickKey::Home {
                    self.focus = Grid;
                } else {
                    self.step_focus(false);
                }
                Ok(false)
            }
        }
    }

    /// The panel's outer size, for placing it beside a menu row.
    pub(crate) fn panel_size(&self) -> Size<Pixels> {
        let (gc, gr) = self.grid();
        let span = |n: usize| n as f32 * CELL + (n.saturating_sub(1)) as f32 * GAP;
        let label_h = crate::shell_style::ui_scale().sm.line_height;
        let border = 2.0;
        size(
            px(span(gc) + 2.0 * PAD + border),
            px(span(gr) + 2.0 * PAD + GAP + label_h + GAP + 3.0 * crate::shell_style::ui_scale().row_h + border),
        )
    }
}

/// Remembers the header choices (`table_insert_header`,
/// `table_insert_row_header`).
pub(crate) fn remember(header: bool, row_header: bool) {
    // Tests keep the choice in memory and write no settings file.
    let path = if cfg!(test) { std::path::PathBuf::new() } else { crate::settings_path() };
    let _ = crate::settings::save_table_insert_headers(&path, header, row_header);
}

/// The middle of the `首行为表头` row in a painted panel: the first of the
/// three rows at its foot.
#[cfg(all(test, feature = "shot"))]
pub(crate) fn header_row_center(panel: gpui::Bounds<Pixels>) -> gpui::Point<Pixels> {
    gpui::point(
        panel.left() + px(1.0 + PAD + space::S6),
        panel.bottom() - px(1.0 + PAD + 2.5 * crate::shell_style::ui_scale().row_h),
    )
}

/// A 16 px check box: an accent fill and a paper check when checked, a
/// muted border (3:1 against the paper) when not.
pub(crate) fn checkbox(checked: bool) -> Div {
    let p = crate::theme::palette();
    div()
        .relative()
        .flex_none()
        .size(px(space::S4))
        .rounded(px(radius::SM))
        .border_1()
        .border_color(if checked { p.accent } else { p.muted })
        .bg(if checked { p.accent } else { p.paper })
        .flex()
        .items_center()
        .justify_center()
        .when(checked, |b| b.child(icons::icon(Icon::Check, icons::COMPACT_GLYPH, p.paper)))
}

/// A 28 px check row: the box and its label.
pub(crate) fn check_row(id: &'static str, checked: bool, label: &'static str, focused: bool) -> gpui::Stateful<Div> {
    let p = crate::theme::palette();
    div()
        .id(id)
        .relative()
        .flex_none()
        .h(px(crate::shell_style::ui_scale().row_h))
        .px(px(space::S2))
        .rounded(px(radius::SM))
        .flex()
        .items_center()
        .gap(px(space::S2))
        .cursor_pointer()
        .hover(|s| s.bg(p.hover))
        .when(focused, |d| d.bg(p.hover).child(crate::ctxmenu::menu_row_focus_ring()))
        .child(checkbox(checked))
        .child(div().whitespace_nowrap().child(label))
}

/// The picker as a view: hosted by the toolbar (it takes focus and keys
/// itself) or by the context menu (which keeps focus and passes keys on).
pub(crate) struct TablePicker {
    pub(crate) model: Picker,
    focus: FocusHandle,
    standalone: bool,
}

impl EventEmitter<PickerEvent> for TablePicker {}

impl TablePicker {
    pub(crate) fn new(standalone: bool, cx: &mut Context<Self>) -> Self {
        TablePicker { model: Picker::remembered(), focus: cx.focus_handle(), standalone }
    }

    pub(crate) fn focus_handle(&self) -> &FocusHandle {
        &self.focus
    }

    pub(crate) fn key(&mut self, key: PickKey, cx: &mut Context<Self>) {
        match self.model.key(key) {
            Ok(toggled) => {
                if toggled {
                    remember(self.model.header, self.model.row_header);
                }
            }
            Err(ev) => cx.emit(ev),
        }
        cx.notify();
    }

    fn click_toggle(&mut self, which: PickFocus, cx: &mut Context<Self>) {
        self.model.focus = which;
        self.key(PickKey::Confirm, cx);
    }
}

impl Render for TablePicker {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = crate::theme::current();
        let p = crate::theme::palette_for(theme);
        let m = &self.model;
        let (gc, gr) = m.grid();
        let keyboard = window.last_input_was_keyboard();
        let mut grid = div().flex().flex_col().gap(px(GAP));
        for r in 0..gr {
            let mut row = div().flex().flex_row().gap(px(GAP));
            for c in 0..gc {
                let (bg, border) = match m.cell(c, r) {
                    CellLook::Rest => (gpui::transparent_black(), p.line),
                    CellLook::Range => (p.accent_soft, p.accent),
                    CellLook::Head => (p.accent_mid, p.accent),
                };
                row = row.child(
                    div()
                        .id(("table-picker-cell", r * MAX_GRID + c))
                        .size(px(CELL))
                        .rounded(px(space::INSET_HAIR))
                        .border_1()
                        .border_color(border)
                        .bg(bg)
                        .on_mouse_move(cx.listener(move |v, _, _, cx| {
                            if v.model.hover(c + 1, r + 1) {
                                cx.notify();
                            }
                        }))
                        .on_click(cx.listener(move |v, _, _, cx| {
                            v.model.hover(c + 1, r + 1);
                            cx.emit(PickerEvent::Insert(v.model.shape()));
                        })),
                );
            }
            grid = grid.child(row);
        }
        let sm = crate::shell_style::ui_scale().sm;
        let label = div()
            .text_size(px(sm.size))
            .line_height(px(sm.line_height))
            .font_features(tabular_nums())
            .text_color(p.muted)
            .child(m.label());
        let ring = |f: PickFocus| keyboard && m.focus == f;
        let header = check_row("table-picker-header", m.header, t("首行为表头"), ring(PickFocus::Header))
            .on_click(cx.listener(|v, _, _, cx| v.click_toggle(PickFocus::Header, cx)));
        let row_header = check_row("table-picker-row-header", m.row_header, t("首列为表头"), ring(PickFocus::RowHeader))
            .on_click(cx.listener(|v, _, _, cx| v.click_toggle(PickFocus::RowHeader, cx)));
        let custom = div()
            .id("table-picker-custom")
            .relative()
            .flex_none()
            .h(px(crate::shell_style::ui_scale().row_h))
            .px(px(space::S2))
            .rounded(px(radius::SM))
            .flex()
            .items_center()
            .cursor_pointer()
            .hover(|s| s.bg(p.hover))
            .when(ring(PickFocus::Custom), |d| d.bg(p.hover).child(crate::ctxmenu::menu_row_focus_ring()))
            .child(div().whitespace_nowrap().child(t("自定义尺寸…")))
            .on_click(cx.listener(|_, _, _, cx| cx.emit(PickerEvent::Custom)));
        let md = crate::shell_style::ui_scale().md;
        let panel = elevation::apply_depth(
            div()
                .id("table-picker")
                .occlude()
                .p(px(PAD))
                .bg(p.paper)
                .rounded(px(radius::MD))
                .font(ui_font(cx))
                .text_size(px(md.size))
                .line_height(px(md.line_height))
                .text_color(p.ink)
                .cursor(CursorStyle::Arrow)
                .flex()
                .flex_col()
                .gap(px(GAP))
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation()),
            elevation::Elevation::L2,
            theme,
        )
        .child(grid)
        .child(label)
        .child(div().flex().flex_col().child(header).child(row_header).child(custom));
        if !self.standalone {
            return panel;
        }
        panel
            .key_context("TablePicker")
            .track_focus(&self.focus)
            .on_action(cx.listener(|v, _: &PickUp, _, cx| v.key(PickKey::Up, cx)))
            .on_action(cx.listener(|v, _: &PickDown, _, cx| v.key(PickKey::Down, cx)))
            .on_action(cx.listener(|v, _: &PickLeft, _, cx| v.key(PickKey::Left, cx)))
            .on_action(cx.listener(|v, _: &PickRight, _, cx| v.key(PickKey::Right, cx)))
            .on_action(cx.listener(|v, _: &PickHome, _, cx| v.key(PickKey::Home, cx)))
            .on_action(cx.listener(|v, _: &PickConfirm, _, cx| v.key(PickKey::Confirm, cx)))
            .on_action(cx.listener(|v, _: &PickTab, _, cx| v.key(PickKey::Tab, cx)))
            .on_action(cx.listener(|v, _: &PickShiftTab, _, cx| v.key(PickKey::ShiftTab, cx)))
            .on_action(cx.listener(|v, _: &PickClose, _, cx| v.key(PickKey::Close, cx)))
            .on_action(cx.listener(|v, _: &PickHeader, _, cx| v.key(PickKey::Header, cx)))
            .on_key_down(|_, _, cx| cx.stop_propagation())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn grid_grows_with_the_selection_up_to_twelve() {
        let mut m = Picker::new(true, false);
        assert_eq!(m.grid(), (8, 8));
        m.hover(8, 3);
        assert_eq!(m.grid(), (9, 8));
        m.hover(20, 20);
        assert_eq!((m.cols, m.rows), (12, 12));
        assert_eq!(m.grid(), (12, 12));
    }

    #[test]
    fn keys_move_the_selection_toggle_and_insert() {
        let mut m = Picker::new(true, false);
        assert_eq!(m.key(PickKey::Right), Ok(false));
        assert_eq!(m.key(PickKey::Up), Ok(false));
        assert_eq!((m.cols, m.rows), (4, 2));
        assert_eq!(m.key(PickKey::Home), Ok(false));
        assert_eq!((m.cols, m.rows), (1, 1));
        assert_eq!(m.key(PickKey::Up), Ok(false));
        assert_eq!(m.rows, 1);
        assert_eq!(m.key(PickKey::Left), Err(PickerEvent::Back));
        m.hover(4, 3);
        // Tab order: grid, 首行为表头, 首列为表头, 自定义尺寸…, back to the grid.
        assert_eq!(m.key(PickKey::Tab), Ok(false));
        assert_eq!(m.focus, PickFocus::Header);
        assert_eq!(m.key(PickKey::Confirm), Ok(true));
        assert!(!m.header);
        assert_eq!(m.label(), "4 列 × 3 行 · 无表头");
        assert_eq!(m.key(PickKey::Down), Ok(false));
        assert_eq!(m.focus, PickFocus::RowHeader);
        assert_eq!(m.key(PickKey::Confirm), Ok(true));
        assert!(m.row_header);
        assert_eq!(m.key(PickKey::Tab), Ok(false));
        assert_eq!(m.key(PickKey::Confirm), Err(PickerEvent::Custom));
        assert_eq!(m.key(PickKey::Tab), Ok(false));
        assert_eq!(m.focus, PickFocus::Grid);
        assert_eq!(
            m.key(PickKey::Confirm),
            Err(PickerEvent::Insert(TableShape { columns: 4, rows: 3, header: false, row_header: true }))
        );
        assert_eq!(m.key(PickKey::ShiftTab), Ok(false));
        assert_eq!(m.focus, PickFocus::Custom);
        assert_eq!(m.key(PickKey::Close), Err(PickerEvent::Close));
    }

    #[test]
    fn h_in_the_grid_toggles_the_header_row() {
        let mut m = Picker::new(true, false);
        assert_eq!(m.key(PickKey::Header), Ok(true));
        assert!(!m.header);
        assert_eq!(m.focus, PickFocus::Grid);
        assert_eq!(m.key(PickKey::Header), Ok(true));
        assert!(m.header);
        // Away from the grid it does nothing; the check row keeps its own keys.
        assert_eq!(m.key(PickKey::Tab), Ok(false));
        assert_eq!(m.key(PickKey::Header), Ok(false));
        assert!(m.header && !m.row_header);
        assert_eq!(m.key(PickKey::Confirm), Ok(true));
        assert!(!m.header);
        assert_eq!(m.focus, PickFocus::Header);
    }

    #[test]
    fn preview_tints_the_header_row_and_first_column() {
        let mut m = Picker::new(true, false);
        assert_eq!(m.label(), "3 列 × 3 行 · 含表头");
        assert_eq!(m.cell(1, 0), CellLook::Head);
        assert_eq!(m.cell(0, 1), CellLook::Range);
        assert_eq!(m.cell(3, 0), CellLook::Rest);
        m.header = false;
        m.row_header = true;
        assert_eq!(m.cell(1, 0), CellLook::Range);
        assert_eq!(m.cell(0, 2), CellLook::Head);
        assert_eq!(m.cell(0, 3), CellLook::Rest);
    }

    #[test]
    fn panel_is_172_wide_at_eight_columns() {
        let m = Picker::new(true, false);
        assert_eq!(f32::from(m.panel_size().width), 172.0 + 2.0);
    }
}
