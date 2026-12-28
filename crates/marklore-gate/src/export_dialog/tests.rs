use std::path::PathBuf;

use marklore_core::export::{ExportError, ExportErrorKind};
use marklore_core::export_multi::{PlanItem, PlannedFolder, PlannedNote};

use super::runner::{can_start_multi_export, format_export_error_toast};
use super::{
    FocusOrderParams, FolderCheckState, MultiExportFocus, MultiExportFormat, compute_focus_order,
    format_bytes_est, rebuild_picker_cache, step_choice_index, step_focus_target,
    switch_footer_button,
};

fn base_params() -> FocusOrderParams {
    FocusOrderParams {
        is_single: false,
        can_switch_multi: false,
        is_folder: false,
        is_picker: false,
        has_visible_rows: false,
        show_subfolders: false,
        has_index: false,
        unlisted_count: 0,
        format: MultiExportFormat::Html,
        single_file: true,
        advanced_open: false,
        can_export: true,
        busy: false,
        prompting: false,
        cancelling: false,
    }
}

#[test]
fn cancelled_export_error_is_recognized_by_type_not_text() {
    let cancelled = ExportError::cancelled();
    assert!(cancelled.is_cancelled());
    assert_eq!(format_export_error_toast(cancelled), "已取消导出");

    let en_cancelled = ExportError("Export cancelled".to_string(), ExportErrorKind::Cancelled);
    assert!(en_cancelled.is_cancelled());
    assert_eq!(format_export_error_toast(en_cancelled), "Export cancelled");

    let other_with_same_text = ExportError::new("已取消导出");
    assert!(!other_with_same_text.is_cancelled());
    assert_eq!(
        format_export_error_toast(other_with_same_text),
        "导出失败：已取消导出"
    );

    let other = ExportError::new("disk full");
    assert!(!other.is_cancelled());
    assert_eq!(format_export_error_toast(other), "导出失败：disk full");
}

#[test]
fn multi_export_picker_guard_blocks_reentry_while_prompting() {
    assert!(can_start_multi_export(false, false, false, false));
    assert!(!can_start_multi_export(true, false, false, false));
    assert!(!can_start_multi_export(false, false, true, false));
    assert!(!can_start_multi_export(false, true, false, false));
    assert!(!can_start_multi_export(false, false, false, true));
}

#[test]
fn unified_dialog_tab_order_covers_single_multi_advanced_and_children() {
    // Single note, HTML single-file, advanced collapsed, can switch to multi:
    let single_html = compute_focus_order(FocusOrderParams {
        is_single: true,
        can_switch_multi: true,
        format: MultiExportFormat::Html,
        single_file: true,
        ..base_params()
    });
    assert_eq!(
        single_html,
        vec![
            MultiExportFocus::SwitchToMulti,
            MultiExportFocus::Format,
            MultiExportFocus::Toc,
            MultiExportFocus::Folds,
            MultiExportFocus::FoldsInfo,
            MultiExportFocus::SingleFile,
            MultiExportFocus::SingleFileInfo,
            MultiExportFocus::AdvancedToggle,
            MultiExportFocus::Cancel,
            MultiExportFocus::Export,
        ]
    );

    // Single note, HTML folder mode + advanced open: Zip becomes focusable, Theme & Paper appear.
    let single_folder_adv = compute_focus_order(FocusOrderParams {
        is_single: true,
        format: MultiExportFormat::Html,
        single_file: false,
        advanced_open: true,
        ..base_params()
    });
    assert_eq!(
        single_folder_adv,
        vec![
            MultiExportFocus::Format,
            MultiExportFocus::Toc,
            MultiExportFocus::Folds,
            MultiExportFocus::FoldsInfo,
            MultiExportFocus::SingleFile,
            MultiExportFocus::SingleFileInfo,
            MultiExportFocus::Zip,
            MultiExportFocus::AdvancedToggle,
            MultiExportFocus::Theme,
            MultiExportFocus::PaperSize,
            MultiExportFocus::Cancel,
            MultiExportFocus::Export,
        ]
    );

    // Single note PDF: no PageBreaks, keeps Folds + FoldsInfo + Advanced.
    let single_pdf = compute_focus_order(FocusOrderParams {
        is_single: true,
        format: MultiExportFormat::Pdf,
        ..base_params()
    });
    assert_eq!(
        single_pdf,
        vec![
            MultiExportFocus::Format,
            MultiExportFocus::Folds,
            MultiExportFocus::FoldsInfo,
            MultiExportFocus::AdvancedToggle,
            MultiExportFocus::Cancel,
            MultiExportFocus::Export,
        ]
    );

    // Folder PDF with subfolders + unlisted + page breaks.
    let folder_pdf = compute_focus_order(FocusOrderParams {
        is_folder: true,
        show_subfolders: true,
        has_index: true,
        unlisted_count: 2,
        format: MultiExportFormat::Pdf,
        ..base_params()
    });
    assert_eq!(
        folder_pdf,
        vec![
            MultiExportFocus::Format,
            MultiExportFocus::Subfolders,
            MultiExportFocus::Unlisted,
            MultiExportFocus::Folds,
            MultiExportFocus::FoldsInfo,
            MultiExportFocus::PageBreaks,
            MultiExportFocus::AdvancedToggle,
            MultiExportFocus::Cancel,
            MultiExportFocus::Export,
        ]
    );
    assert_eq!(
        step_focus_target(&folder_pdf, None, false),
        Some(MultiExportFocus::Format)
    );
    assert_eq!(
        step_focus_target(&folder_pdf, None, true),
        Some(MultiExportFocus::Export)
    );
    assert_eq!(
        step_focus_target(&folder_pdf, Some(MultiExportFocus::Export), false),
        Some(MultiExportFocus::Format)
    );
    assert_eq!(
        switch_footer_button(&folder_pdf, MultiExportFocus::Cancel, true),
        MultiExportFocus::Export
    );
    assert_eq!(
        switch_footer_button(&folder_pdf, MultiExportFocus::Export, false),
        MultiExportFocus::Cancel
    );

    // Picker HTML folder mode: Paged is skipped (dimmed) while PagedInfo remains reachable,
    // Zip is enabled, and picker controls follow AdvancedToggle.
    let picker_folder = compute_focus_order(FocusOrderParams {
        is_picker: true,
        has_visible_rows: true,
        format: MultiExportFormat::Html,
        single_file: false,
        ..base_params()
    });
    assert_eq!(
        picker_folder,
        vec![
            MultiExportFocus::Format,
            MultiExportFocus::Toc,
            MultiExportFocus::Folds,
            MultiExportFocus::FoldsInfo,
            MultiExportFocus::SingleFile,
            MultiExportFocus::SingleFileInfo,
            MultiExportFocus::PagedInfo,
            MultiExportFocus::Zip,
            MultiExportFocus::AdvancedToggle,
            MultiExportFocus::Search,
            MultiExportFocus::SelectAll,
            MultiExportFocus::Checklist,
            MultiExportFocus::Cancel,
            MultiExportFocus::Export,
        ]
    );

    assert_eq!(format_bytes_est(512), "512 B");
    assert_eq!(format_bytes_est(2048), "2.0 KB");
    assert_eq!(format_bytes_est(3 * 1024 * 1024), "3.0 MB");

    assert_eq!(
        compute_focus_order(FocusOrderParams {
            busy: true,
            can_export: false,
            ..base_params()
        }),
        vec![MultiExportFocus::Cancel]
    );
    assert!(
        compute_focus_order(FocusOrderParams {
            busy: true,
            prompting: true,
            can_export: false,
            ..base_params()
        })
        .is_empty()
    );

    assert_eq!(step_choice_index(2, 0, 1), 1);
    assert_eq!(step_choice_index(2, 1, 1), 0);
    assert_eq!(step_choice_index(2, 0, -1), 1);
    assert_eq!(step_choice_index(3, 0, -1), 2);
}

#[test]
fn characterize_export_focus_choice_and_footer_stepping() {
    // step_focus_target: empty, single, absent, missing stop, and wrap at both ends.
    assert_eq!(step_focus_target(&[], None, false), None);
    assert_eq!(step_focus_target(&[], Some(MultiExportFocus::Cancel), true), None);
    let single = [MultiExportFocus::Cancel];
    assert_eq!(step_focus_target(&single, None, false), Some(MultiExportFocus::Cancel));
    assert_eq!(step_focus_target(&single, None, true), Some(MultiExportFocus::Cancel));
    assert_eq!(
        step_focus_target(&single, Some(MultiExportFocus::Cancel), false),
        Some(MultiExportFocus::Cancel)
    );
    assert_eq!(
        step_focus_target(&single, Some(MultiExportFocus::Export), true),
        Some(MultiExportFocus::Cancel)
    );
    let multi = [
        MultiExportFocus::Format,
        MultiExportFocus::Cancel,
        MultiExportFocus::Export,
    ];
    assert_eq!(
        step_focus_target(&multi, Some(MultiExportFocus::Format), true),
        Some(MultiExportFocus::Export)
    );
    assert_eq!(
        step_focus_target(&multi, Some(MultiExportFocus::Search), false),
        Some(MultiExportFocus::Format)
    );
    assert_eq!(
        step_focus_target(&multi, Some(MultiExportFocus::Search), true),
        Some(MultiExportFocus::Export)
    );

    // step_choice_index: empty, single, and out-of-range current.
    assert_eq!(step_choice_index(0, 0, 1), 0);
    assert_eq!(step_choice_index(0, 0, -1), 0);
    assert_eq!(step_choice_index(1, 0, 1), 0);
    assert_eq!(step_choice_index(1, 0, -1), 0);
    assert_eq!(step_choice_index(3, 9, 1), 0);
    assert_eq!(step_choice_index(3, 9, -1), 1);

    // switch_footer_button: clamps at ends and when Export is unavailable.
    assert_eq!(
        switch_footer_button(&multi, MultiExportFocus::Cancel, false),
        MultiExportFocus::Cancel
    );
    assert_eq!(
        switch_footer_button(&multi, MultiExportFocus::Export, true),
        MultiExportFocus::Export
    );
    assert_eq!(
        switch_footer_button(&single, MultiExportFocus::Cancel, true),
        MultiExportFocus::Cancel
    );
    assert_eq!(
        switch_footer_button(&multi, MultiExportFocus::Format, true),
        MultiExportFocus::Format
    );
}

#[cfg(feature = "shot")]
#[test]
fn characterize_export_picker_list_cursor_wraps_and_jumps_edges() {
    use std::collections::HashMap;
    use std::rc::Rc;
    use std::sync::Arc;
    use gpui::AppContext;
    use marklore_core::images::ImageGrants;
    use crate::settings::Settings;
    use super::{MultiExportDialog, MultiExportSource};

    // MultiExportDialog picker candidate list wraps (and supports Home/End edges).
    let cx = gpui::TestAppContext::single();
    let make_picker = |n: usize, cx: &mut gpui::App| {
        let open_tabs: Vec<(Option<PathBuf>, String, String)> = (0..n)
            .map(|i| (Some(PathBuf::from(format!("n{i}.md"))), format!("N{i}"), format!("# N{i}\n")))
            .collect();
        cx.new(|cx| {
            MultiExportDialog::new(
                MultiExportSource::LibraryPicker {
                    roots: Vec::new(),
                    open_tabs,
                    open_live: Vec::new(),
                    initial_active: None,
                },
                HashMap::new(),
                HashMap::new(),
                HashMap::new(),
                Vec::new(),
                Vec::new(),
                Arc::new(ImageGrants::default()),
                Settings::default(),
                PathBuf::from("test-export-settings.json"),
                1.0,
                Rc::new(|_, _, _| {}),
                None,
                cx,
            )
        })
    };

    cx.update(|cx| {
        let empty = make_picker(0, cx);
        empty.update(cx, |d, _| {
            assert_eq!(d.list_cursor, None);
            assert!(!d.step_list_cursor(1));
            assert!(!d.step_list_cursor(-1));
            assert!(!d.set_list_edge(false));
            assert!(!d.set_list_edge(true));
            assert_eq!(d.list_cursor, None);
        });

        let one = make_picker(1, cx);
        one.update(cx, |d, _| {
            assert_eq!(d.list_cursor, Some(0));
            assert!(d.step_list_cursor(1));
            assert_eq!(d.list_cursor, Some(0));
            assert!(d.step_list_cursor(-1));
            assert_eq!(d.list_cursor, Some(0));
            assert!(d.set_list_edge(true));
            assert_eq!(d.list_cursor, Some(0));
        });

        let three = make_picker(3, cx);
        three.update(cx, |d, _| {
            assert_eq!(d.list_cursor, Some(0));
            // Wraps backward from 0 -> 2 and forward from 2 -> 0.
            assert!(d.step_list_cursor(-1));
            assert_eq!(d.list_cursor, Some(2));
            assert!(d.step_list_cursor(1));
            assert_eq!(d.list_cursor, Some(0));
            assert!(d.step_list_cursor(1));
            assert_eq!(d.list_cursor, Some(1));
            assert!(d.set_list_edge(true));
            assert_eq!(d.list_cursor, Some(2));
            assert!(d.set_list_edge(false));
            assert_eq!(d.list_cursor, Some(0));
            // Absent cursor steps from 0.
            d.list_cursor = None;
            assert!(d.step_list_cursor(1));
            assert_eq!(d.list_cursor, Some(1));
            d.list_cursor = None;
            assert!(d.step_list_cursor(-1));
            assert_eq!(d.list_cursor, Some(2));
        });
    });
}

#[test]
fn picker_cache_matches_folder_descendants_and_scales_to_5000_notes() {
    let mut items = Vec::new();
    for f in 0..50 {
        items.push(PlanItem::Folder(PlannedFolder {
            path: PathBuf::from(format!("f{f}")),
            title: format!("Folder {f}"),
            depth: 0,
        }));
        for n in 0..100 {
            items.push(PlanItem::Note(PlannedNote {
                path: Some(PathBuf::from(format!("f{f}/n{n}.md"))),
                title: format!("Note {f}-{n}"),
                index_label: None,
                depth: 1,
                listed: true,
                inline_markdown: None,
                est_bytes: 100,
                folded_headings: Default::default(),
            }));
        }
    }

    let mut checked = vec![false; items.len()];
    for slot in &mut checked[1..=100] {
        *slot = true;
    }
    checked[102] = true;

    let all_vis: Vec<usize> = (0..items.len()).collect();
    let cache = rebuild_picker_cache(&items, &checked, &all_vis, false);
    assert_eq!(cache.total_notes, 5_000);
    assert_eq!(cache.selected_notes, 101);
    assert_eq!(cache.est_bytes, 10_100);
    assert!(!cache.all_visible_checked);
    assert_eq!(
        cache.folder_states[0],
        FolderCheckState {
            all_checked: true,
            partial: false,
        }
    );
    assert_eq!(
        cache.folder_states[101],
        FolderCheckState {
            all_checked: false,
            partial: true,
        }
    );
    assert_eq!(
        cache.folder_states[202],
        FolderCheckState {
            all_checked: false,
            partial: false,
        }
    );

    let filtered_vis = vec![101, 102];
    let fcache = rebuild_picker_cache(&items, &checked, &filtered_vis, true);
    assert!(fcache.all_visible_checked);
    assert_eq!(
        fcache.folder_states[101],
        FolderCheckState {
            all_checked: true,
            partial: false,
        }
    );
    assert_eq!(fcache.folder_states[0], FolderCheckState::default());
}

fn kept_folds_multi_opts() -> marklore_core::export_multi::MultiExportOptions {
    let mut export = crate::export::export_options_for(None, &crate::settings::Settings::default(), 1.0);
    export.pdf_expand_folds = false;
    marklore_core::export_multi::MultiExportOptions {
        title: "Book".to_string(),
        page_breaks: false,
        paged: false,
        library_roots: Vec::new(),
        image_grants: Default::default(),
        export,
    }
}

#[test]
fn combined_export_keeps_each_notes_live_heading_folds() {
    let dir = std::env::temp_dir();
    let (a, b) = ("# A\n\n## Budget\n\nKept open\n", "# B\n\n## Budget\n\nNumbers\n");
    // Fold `## Budget` in the second open note only.
    let doc_b = marklore_core::Document::open(b);
    let folded: std::collections::HashSet<String> = ["budget".to_string()].into_iter().collect();
    let live_b = crate::export::LiveNote::of(&doc_b, &folded, b.to_string());
    let (pa, pb) = (dir.join("a.md"), dir.join("b.md"));
    let mut plan = marklore_core::export_multi::plan_tab_group_export(vec![
        (Some(pa), "A".to_string(), a.to_string()),
        (Some(pb.clone()), "B".to_string(), b.to_string()),
    ]);
    let folds = [(marklore_core::backlinks::path_key(&pb), live_b.folded_headings)].into_iter().collect();
    super::runner::apply_live_notes(&mut plan, None, &folds);
    let html = crate::export::render_multi_pdf_html(&plan, &Default::default(), &kept_folds_multi_opts(), None, |_, _| {})
        .unwrap()
        .html;
    assert_eq!(html.matches("<details class=\"note-section\" open=\"\">").count(), 1, "{html}");
    let closed = html.find("<details class=\"note-section\"><summary").expect("B's Budget is closed");
    assert!(html[closed..].contains("Numbers") && !html[closed..].contains("Kept open"), "{html}");
}

#[test]
fn tab_group_export_uses_each_tabs_live_markdown() {
    let src = "<details>\n<summary>Saved closed</summary>\n\nInside\n\n</details>\n";
    let mut doc = marklore_core::Document::open(src);
    let p0 = marklore_core::edit::TextPath { block: 0, steps: Vec::new(), cell: None };
    assert!(doc.set_folded(&p0, false)); // Opened in the (untitled) tab.
    let live = crate::export::LiveNote::of(&doc, &Default::default(), doc.save());
    let mut plan = marklore_core::export_multi::plan_tab_group_export(vec![(None, "Untitled".to_string(), doc.save())]);
    super::runner::apply_live_notes(&mut plan, Some(&[live]), &Default::default());
    let html = crate::export::render_multi_pdf_html(&plan, &Default::default(), &kept_folds_multi_opts(), None, |_, _| {})
        .unwrap()
        .html;
    assert!(html.contains("<details data-export-fold=\"\" open=\"\">\n<summary>Saved closed</summary>"), "{html}");
}

#[test]
fn characterize_export_dropdown_and_info_tip_placement() {
    use gpui::{Bounds, point, px, size};
    use super::render::{place_advanced_dropdown, place_export_info_tip};

    let b = |x: f32, y: f32, w: f32, h: f32| Bounds::new(point(px(x), px(y)), size(px(w), px(h)));
    let pt = |x: f32, y: f32| point(px(x), px(y));
    let sz = |w: f32, h: f32| size(px(w), px(h));
    let vp = sz(1000.0, 800.0);

    // Export Theme and Paper selects (both 3 options -> menu_h = 8 + 3 * 28 = 92; INSET_HAIR = 2 px gap):
    assert_eq!(crate::settings::ExportThemePref::ALL.len(), 3);
    assert_eq!(super::PAPER_SIZES.len(), 3);

    // Room below + 224 px minimum width on narrow anchors.
    assert_eq!(place_advanced_dropdown(b(400.0, 300.0, 224.0, 32.0), 3, vp), (pt(400.0, 334.0), px(224.0)));
    assert_eq!(place_advanced_dropdown(b(400.0, 300.0, 120.0, 32.0), 3, vp), (pt(400.0, 334.0), px(224.0)));

    // No room below (754 + 92 = 846 > 792): flips above (720 - 92 - 2 = 626).
    assert_eq!(place_advanced_dropdown(b(400.0, 720.0, 224.0, 32.0), 3, vp), (pt(400.0, 626.0), px(224.0)));

    // Near left and right window edges: keeps raw anchor X.
    assert_eq!(place_advanced_dropdown(b(2.0, 300.0, 224.0, 32.0), 3, vp), (pt(2.0, 334.0), px(224.0)));
    assert_eq!(place_advanced_dropdown(b(880.0, 300.0, 224.0, 32.0), 3, vp), (pt(880.0, 334.0), px(224.0)));

    // Long option list (12 options -> menu_h = 344): flips above when room above, stays below when neither fits.
    assert_eq!(place_advanced_dropdown(b(400.0, 500.0, 224.0, 32.0), 12, vp), (pt(400.0, 154.0), px(224.0)));
    assert_eq!(place_advanced_dropdown(b(400.0, 240.0, 224.0, 32.0), 12, sz(1000.0, 500.0)), (pt(400.0, 274.0), px(224.0)));

    // Export info tip (4-line est_h = 4 * 16 + 8 = 72, 280 px wide, 8 px gap, 12 px viewport margin):
    // Room below, flips above near bottom (752 + 72 > 788 -> 720 - 72 - 8 = 640).
    assert_eq!(place_export_info_tip(b(300.0, 200.0, 24.0, 24.0), vp), pt(300.0, 232.0));
    assert_eq!(place_export_info_tip(b(300.0, 720.0, 24.0, 24.0), vp), pt(300.0, 640.0));

    // Near left and right window edges: clamped inside 12 px margin (1000 - 280 - 12 = 708).
    assert_eq!(place_export_info_tip(b(4.0, 200.0, 24.0, 24.0), vp), pt(12.0, 232.0));
    assert_eq!(place_export_info_tip(b(900.0, 200.0, 24.0, 24.0), vp), pt(708.0, 232.0));

    // Long tip text in a short/narrow viewport where neither side fits: X clamps to 12 px, Y stays below.
    for tip in [super::HTML_FOLDS_INFO_TEXT, super::PDF_FOLDS_INFO_TEXT, super::SINGLE_FILE_INFO_TEXT, super::PAGED_INFO_TIP_TEXT] {
        assert!(!tip.is_empty() && !tip.contains('\n'));
    }
    assert_eq!(place_export_info_tip(b(80.0, 60.0, 24.0, 24.0), sz(240.0, 140.0)), pt(12.0, 92.0));
}

#[cfg(feature = "shot")]
mod short_window {
    use super::{MultiExportFocus, MultiExportFormat, PathBuf};
    use super::super::{MultiExportDialog, MultiExportSource, render};
    use gpui::{Bounds, Entity, Pixels, ScrollDelta, ScrollEvent, VisualTestContext, point, px, size};
    use std::{rc::Rc, sync::Arc};

    fn open(cx: &mut gpui::TestAppContext, count: usize, picker: bool, advanced: bool)
        -> (Entity<MultiExportDialog>, &mut VisualTestContext)
    {
        cx.update(|cx| {
            cx.set_reduce_motion(true);
            crate::find::bind_keys(cx);
            crate::export_ui::bind_keys(cx);
        });
        cx.add_window_view(move |w, cx| {
            let tabs = (0..count).map(|i| {
                (Some(PathBuf::from(format!("note-{i}.md"))), format!("Note {i}"), "# Text".into())
            }).collect();
            let source = if picker {
                MultiExportSource::LibraryPicker {
                    roots: vec![], open_tabs: tabs, open_live: vec![], initial_active: None,
                }
            } else {
                MultiExportSource::TabGroup { group_name: "Notes".into(), tabs, live: vec![] }
            };
            let mut d = MultiExportDialog::new(
                source, Default::default(), Default::default(), Default::default(), vec![], vec![],
                Arc::new(marklore_core::images::ImageGrants::default()), crate::settings::Settings::default(),
                PathBuf::from("test-export-height.cfg"), 1.0, Rc::new(|_, _, _| {}), None, cx,
            );
            d.set_format(MultiExportFormat::Html);
            d.set_single_file(false);
            d.set_advanced_open(advanced);
            w.focus(&d.focus.handle, cx);
            d
        })
    }

    fn resize(vcx: &mut VisualTestContext, height: f32) {
        vcx.simulate_resize(size(px(1000.0), px(height)));
        vcx.update(|w, _| w.refresh());
        vcx.run_until_parked();
    }

    /// Draws the frames a control brought into view asks for: one at its new place, one for the
    /// popup beside it. The test window runs no animation frames of its own.
    fn settle(vcx: &mut VisualTestContext) {
        for _ in 0..2 {
            vcx.update(|w, _| w.refresh());
            vcx.run_until_parked();
        }
    }

    fn wheel(vcx: &mut VisualTestContext, area: Bounds<Pixels>, dy: f32) {
        vcx.simulate_mouse_move(area.center(), None, gpui::Modifiers::none());
        vcx.simulate_event(ScrollEvent {
            position: area.center(),
            delta: ScrollDelta::Pixels(point(px(0.0), px(dy))),
            ..Default::default()
        });
        vcx.run_until_parked();
    }

    #[test]
    fn export_shrinks_the_well_before_scrolling_and_keeps_both_buttons() {
        for count in [9, 200] {
            for picker in [false, true] {
                for advanced in [false, true] {
                    let mut cx = gpui::TestAppContext::single();
                    let (dlg, vcx) = open(&mut cx, count, picker, advanced);
                    // Original HTML card: 40 padding, 24 title, 32 format, 152 options,
                    // 28 advanced, 32 buttons and five 16 gaps. Preview adds summary,
                    // its 8 gap and 160 well, or search + summary + gaps + 200 well.
                    let border = if crate::theme::current().is_dark() { 2.0 } else { 0.0 };
                    let natural: f32 = 388.0 + if picker { 268.0 } else { 184.0 }
                        + if advanced { 84.0 } else { 0.0 } + border;
                    let full: f32 = if picker { 200.0 } else { 160.0 };
                    for height in [900.0, 560.0, 400.0, 900.0] {
                        resize(vcx, height);
                        let card = vcx.debug_bounds("multi-export-dialog").unwrap();
                        let ok = vcx.debug_bounds("multi-export-ok").unwrap();
                        let cancel = vcx.debug_bounds("multi-export-cancel").unwrap();
                        assert_eq!(card.size.height, px(natural.min(height - 32.0)));
                        assert!(card.top() >= px(16.0) && card.bottom() <= px(height - 16.0));
                        assert!(card.left() >= px(16.0) && card.right() <= px(984.0));
                        for button in [cancel, ok] {
                            assert_eq!(button.size.height, px(32.0));
                            assert_eq!(button.bottom(), card.bottom() - px(20.0 + border * 0.5));
                            assert_eq!(card.intersect(&button), button);
                        }
                        let list = vcx.update(|_, cx| {
                            assert_eq!(dlg.read(cx).hierarchy.len(), count);
                            dlg.read(cx).list_bounds()
                        });
                        let well = (full - (natural - height + 32.0).max(0.0)).max(92.0);
                        assert_eq!(list.size.height, px(well - 8.0));
                        // A scrolled child's layout may extend past the clip. Check the
                        // actual paint mask, then scroll to expose the whole well.
                        vcx.update(|w, _| {
                            let sf = w.scale_factor();
                            let mut seen = false;
                            for q in w.painted_quads() {
                                if q.bounds.size.width.as_f32() / sf == list.size.width.as_f32() + 8.0
                                    && q.bounds.size.height.as_f32() / sf == well
                                {
                                    seen = true;
                                    let bottom = q.bounds.bottom().as_f32().min(q.content_mask.bounds.bottom().as_f32());
                                    assert!(px(bottom / sf) <= ok.top() - px(16.0));
                                }
                            }
                            if list.top() < ok.top() - px(16.0) { assert!(seen); }
                        });
                        if natural - full + well > height - 32.0 {
                            wheel(vcx, card, -360.0);
                        }
                        let end = vcx.update(|_, cx| dlg.read(cx).list_bounds());
                        assert_eq!(end.bottom() + px(4.0), ok.top() - px(16.0));
                        assert!(end.top() >= card.top() + px(60.0));
                        assert_eq!(vcx.debug_bounds("multi-export-ok").unwrap(), ok);
                        assert_eq!(vcx.debug_bounds("multi-export-cancel").unwrap(), cancel);
                    }
                }
            }
        }
    }

    #[test]
    fn unused_keys_leave_the_body_where_the_wheel_put_it() {
        let mut cx = gpui::TestAppContext::single();
        let (dlg, vcx) = open(&mut cx, 200, true, true);
        resize(vcx, 400.0);
        vcx.update(|_, cx| dlg.update(cx, |d, cx| {
            d.pdf_available = false;
            d.toggle_select_all_visible();
            assert!(!d.can_export());
            cx.notify();
        }));
        let card = vcx.debug_bounds("multi-export-dialog").unwrap();
        for focus in [MultiExportFocus::Format, MultiExportFocus::Toc] {
            vcx.simulate_keystrokes("tab");
            settle(vcx);
            assert_eq!(vcx.update(|_, cx| dlg.read(cx).kb_focus), Some(focus));
            wheel(vcx, card, -720.0);
            settle(vcx);
            let bottom = vcx.update(|_, cx| dlg.read(cx).list_bounds());
            assert!(bottom.bottom() < vcx.debug_bounds("multi-export-ok").unwrap().top());
            let keys = if focus == MultiExportFocus::Format { "space" } else { "left right up down home end enter" };
            for key in keys.split_whitespace() {
                vcx.simulate_keystrokes(key);
                settle(vcx);
                assert_eq!(vcx.update(|_, cx| dlg.read(cx).list_bounds()), bottom, "{key}");
            }
        }
    }

    #[test]
    fn scrolling_a_clicked_menu_away_releases_the_arrow_and_escape_keys() {
        let mut cx = gpui::TestAppContext::single();
        let (dlg, vcx) = open(&mut cx, 200, true, true);
        resize(vcx, 400.0);
        let closed = Rc::new(std::cell::Cell::new(false));
        vcx.update(|_, cx| dlg.update(cx, |d, cx| {
            let closed = closed.clone();
            d.on_close = Rc::new(move |_, _, _| closed.set(true));
            cx.notify();
        }));
        for stop in vcx.update(|_, cx| dlg.read(cx).focus_order()) {
            vcx.simulate_keystrokes("tab");
            settle(vcx);
            if stop == MultiExportFocus::Theme {
                break;
            }
        }
        assert_eq!(vcx.update(|_, cx| dlg.read(cx).kb_focus), Some(MultiExportFocus::Theme));
        let anchor = vcx.update(|_, cx| dlg.read(cx).theme_select_bounds.get().unwrap());
        vcx.simulate_click(anchor.center(), gpui::Modifiers::none());
        settle(vcx);
        assert!(vcx.debug_bounds("export-advanced-popup").is_some());
        let highlight = vcx.update(|_, cx| dlg.read(cx).dropdown_highlight);
        let card = vcx.debug_bounds("multi-export-dialog").unwrap();
        let side = Bounds::new(card.origin, size(px(40.0), card.size.height));
        wheel(vcx, side, 720.0);
        settle(vcx);
        assert!(vcx.update(|_, cx| dlg.read(cx).theme_select_bounds.get()).is_none());
        assert!(vcx.debug_bounds("export-advanced-popup").is_none());
        vcx.simulate_keystrokes("down");
        vcx.run_until_parked();
        assert_eq!(vcx.update(|_, cx| dlg.read(cx).dropdown_highlight), highlight);
        vcx.simulate_keystrokes("escape");
        vcx.run_until_parked();
        assert!(closed.get());
    }

    #[test]
    fn nested_wheel_tab_and_arrows_reveal_controls_and_refresh_popup_anchors() {
        let mut cx = gpui::TestAppContext::single();
        let (dlg, vcx) = open(&mut cx, 200, true, true);
        resize(vcx, 400.0);
        let card = vcx.debug_bounds("multi-export-dialog").unwrap();
        let footer = vcx.debug_bounds("multi-export-ok").unwrap();
        let list = |v: &mut VisualTestContext| v.update(|_, cx| dlg.read(cx).list_bounds());
        let inner = |v: &mut VisualTestContext| v.update(|_, cx| dlg.read(cx).scroll.0.borrow().base_handle.offset().y);
        wheel(vcx, card, -360.0);
        let bottom = list(vcx);
        assert!(bottom.bottom() < footer.top());
        assert_eq!(inner(vcx), px(0.0));
        wheel(vcx, bottom, -28.0);
        assert_eq!(inner(vcx), px(-28.0));
        assert_eq!(list(vcx), bottom);
        wheel(vcx, bottom, 28.0);
        wheel(vcx, bottom, 28.0);
        assert!(list(vcx).top() > bottom.top());

        let order = vcx.update(|_, cx| dlg.read(cx).focus_order());
        for stop in order {
            vcx.simulate_keystrokes("tab");
            vcx.run_until_parked();
            settle(vcx);
            assert_eq!(vcx.update(|_, cx| dlg.read(cx).kb_focus), Some(stop));
            match stop {
                MultiExportFocus::FoldsInfo => {
                    let anchor = vcx.update(|_, cx| dlg.read(cx).folds_info_bounds.get().unwrap());
                    assert!(anchor.top() >= card.top() + px(60.0));
                    let tip = vcx.debug_bounds("export-info-tooltip").unwrap();
                    assert_eq!(tip.origin, render::place_export_info_tip(anchor, size(px(1000.0), px(400.0))));
                    let side = Bounds::new(card.origin, size(px(40.0), card.size.height));
                    wheel(vcx, side, -720.0);
                    settle(vcx);
                    assert!(vcx.update(|_, cx| dlg.read(cx).folds_info_bounds.get()).is_none());
                    assert!(vcx.debug_bounds("export-info-tooltip").is_none());
                    vcx.simulate_keystrokes("enter");
                    settle(vcx);
                    assert!(vcx.debug_bounds("export-info-tooltip").is_some());
                }
                MultiExportFocus::Theme => {
                    let anchor = vcx.update(|_, cx| dlg.read(cx).theme_select_bounds.get().unwrap());
                    assert!(anchor.bottom() < footer.top());
                    vcx.simulate_keystrokes("enter");
                    vcx.run_until_parked();
                    let popup = vcx.debug_bounds("export-advanced-popup").unwrap();
                    let (origin, _) = render::place_advanced_dropdown(anchor, 3, size(px(1000.0), px(400.0)));
                    assert_eq!(popup.origin, origin);
                    vcx.simulate_keystrokes("escape");
                    vcx.run_until_parked();

                    // Wheeled out of the body, the open popup goes too, and Enter
                    // brings the control back before it opens again.
                    vcx.simulate_keystrokes("enter");
                    vcx.run_until_parked();
                    // Beside the popup, which keeps the wheel over it to itself.
                    let side = Bounds::new(card.origin, size(px(40.0), card.size.height));
                    let hidden = [720.0, -720.0].into_iter().any(|dy| {
                        wheel(vcx, side, dy);
                        settle(vcx);
                        vcx.update(|_, cx| dlg.read(cx).theme_select_bounds.get()).is_none()
                    });
                    assert!(hidden);
                    assert!(vcx.debug_bounds("export-advanced-popup").is_none());
                    assert!(vcx.update(|_, cx| dlg.read(cx).open_dropdown).is_none());
                    vcx.simulate_keystrokes("enter");
                    vcx.run_until_parked();
                    settle(vcx);
                    let anchor = vcx.update(|_, cx| dlg.read(cx).theme_select_bounds.get().unwrap());
                    let popup = vcx.debug_bounds("export-advanced-popup").unwrap();
                    let (origin, _) = render::place_advanced_dropdown(anchor, 3, size(px(1000.0), px(400.0)));
                    assert_eq!(popup.origin, origin);
                    vcx.simulate_keystrokes("escape");
                    vcx.run_until_parked();
                }
                MultiExportFocus::Checklist => break,
                _ => {}
            }
        }
        assert!(list(vcx).bottom() < footer.top());
        wheel(vcx, card, 360.0);
        assert!(list(vcx).top() > footer.top());
        vcx.simulate_keystrokes("up");
        vcx.run_until_parked();
        settle(vcx);
        assert_eq!(vcx.update(|_, cx| dlg.read(cx).list_cursor), Some(199));
        assert_eq!(list(vcx).bottom(), bottom.bottom());
        assert_eq!(inner(vcx) + px(200.0 * 28.0), bottom.size.height);
    }
}

#[cfg(feature = "shot")]
#[test]
fn characterize_export_dialog_frame_scrim_popups_focus_and_keys() {
    use gpui::{Bounds, Modifiers, MouseButton, Pixels, point, px, size};
    use super::{ExportInfoTip, MultiExportFocus, MultiExportFormat};

    let mut cx = gpui::TestAppContext::single();
    cx.update(|cx| {
        cx.set_reduce_motion(true);
        crate::editor::bind_keys(cx);
        crate::find::bind_keys(cx);
        crate::export_ui::bind_keys(cx);
    });
    let font = gpui::font("sans");
    let style = crate::textblock::TextStyle {
        font: font.clone(),
        mono: font,
        size: px(16.0),
        color: gpui::Hsla::default(),
        muted: gpui::Hsla::default(),
        link: gpui::Hsla::default(),
        code_bg: gpui::Hsla::default(),
        caret: gpui::Hsla::default(),
        selection: gpui::Hsla::default(),
        line_height: 1.7,
        cjk: "".into(),
        dpr: 1.0,
        page_scale: 1.0,
    };
    let settings_path = std::env::temp_dir().join(format!(
        "marklore-export-frame-test-{}.cfg",
        std::process::id()
    ));
    let (shell, vcx) = cx.add_window_view(move |window, cx| {
        crate::shell::Shell::new(
            None,
            Default::default(),
            style,
            "test",
            18,
            settings_path,
            window,
            cx,
        )
    });
    vcx.simulate_resize(size(px(1280.0), px(800.0)));
    let (tab0_id, ed_focus) = vcx.update(|w, cx| {
        shell.update(cx, |s, cx| {
            s.new_note(w, cx);
            s.new_note(w, cx);
            let fh = s.tabs[1].editor().unwrap().read(cx).focus.clone();
            w.focus(&fh, cx);
            (s.tabs[0].id, fh)
        })
    });
    vcx.run_until_parked();
    let tab0_center = vcx.update(|_, cx| {
        shell.read(cx).tab_bounds_of(tab0_id).expect("tab0 bounds").center()
    });

    // Open single-note Export dialog: focus moves into MultiExportDialog's focus handle.
    vcx.update(|w, cx| {
        shell.update(cx, |s, cx| s.open_export_dialog(w, cx));
    });
    vcx.run_until_parked();
    vcx.update(|w, cx| {
        let dlg = shell.read(cx).multi_export_dialog().expect("export dialog open");
        dlg.update(cx, |d, cx| {
            d.set_format(MultiExportFormat::Html);
            cx.notify();
        });
        assert!(dlg.read(cx).focus.handle.is_focused(w));
    });
    vcx.run_until_parked();

    let near = |a: Pixels, b: f32| (f32::from(a) - b).abs() <= 0.5;

    // Single-note geometry across 1280x800, 800x600, and narrow 420x600 (< 440 + 32 = 472).
    let scrim_1280 = vcx.debug_bounds("dialog-scrim").expect("export scrim 1280x800");
    let card_1280 = vcx.debug_bounds("multi-export-dialog").expect("export card 1280x800");
    assert_eq!(scrim_1280, Bounds::new(point(px(0.0), px(0.0)), size(px(1280.0), px(800.0))));
    assert_eq!(card_1280.size.width, px(440.0));
    assert_eq!(card_1280.origin.x, px(420.0));
    let base_h = f32::from(card_1280.size.height);
    assert!(base_h > 240.0);
    assert!(near(card_1280.origin.y, (800.0 - base_h) * 0.5));

    vcx.simulate_resize(size(px(800.0), px(600.0)));
    vcx.update(|w, _| w.refresh());
    vcx.run_until_parked();
    let card_800 = vcx.debug_bounds("multi-export-dialog").expect("export card 800x600");
    assert_eq!(card_800.size, size(px(440.0), px(base_h)));
    assert_eq!(card_800.origin.x, px(180.0));
    assert!(near(card_800.origin.y, (600.0 - base_h) * 0.5));

    vcx.simulate_resize(size(px(420.0), px(600.0)));
    vcx.update(|w, _| w.refresh());
    vcx.run_until_parked();
    let card_420 = vcx.debug_bounds("multi-export-dialog").expect("export card 420x600");
    assert_eq!(card_420.origin.x, px(16.0));
    assert_eq!(card_420.size.width, px(388.0));
    assert!(near(card_420.origin.y, (600.0 - f32::from(card_420.size.height)) * 0.5));

    vcx.simulate_resize(size(px(1280.0), px(800.0)));
    vcx.update(|w, _| w.refresh());
    vcx.run_until_parked();

    // Multi-note picker geometry (520 px wide card, centered at x = 380 in 1280x800).
    vcx.simulate_keystrokes("escape");
    vcx.run_until_parked();
    assert!(vcx.update(|w, cx| shell.read(cx).multi_export_dialog().is_none() && ed_focus.is_focused(w)));

    vcx.update(|w, cx| {
        shell.update(cx, |s, cx| s.open_multi_export_picker(w, cx));
    });
    vcx.run_until_parked();
    let picker_card = vcx.debug_bounds("multi-export-dialog").expect("picker card 1280x800");
    assert_eq!(picker_card.size.width, px(520.0));
    assert_eq!(picker_card.origin.x, px(380.0));
    assert!(near(picker_card.origin.y, (800.0 - f32::from(picker_card.size.height)) * 0.5));

    vcx.simulate_keystrokes("escape");
    vcx.run_until_parked();

    // Reopen single-note Export: Tab & Shift+Tab order, info tooltip & dropdown stacking, non-closing scrim.
    vcx.update(|w, cx| {
        shell.update(cx, |s, cx| s.open_export_dialog(w, cx));
    });
    vcx.run_until_parked();
    let order = vcx.update(|_, cx| {
        let dlg = shell.read(cx).multi_export_dialog().unwrap();
        dlg.update(cx, |d, cx| {
            d.set_format(MultiExportFormat::Html);
            cx.notify();
        });
        dlg.read(cx).focus_order()
    });
    vcx.run_until_parked();
    assert!(!order.is_empty());

    for &expected in &order {
        vcx.simulate_keystrokes("tab");
        vcx.run_until_parked();
        vcx.update(|_, cx| {
            let dlg = shell.read(cx).multi_export_dialog().unwrap();
            assert_eq!(dlg.read(cx).kb_focus, Some(expected));
        });
        if expected == MultiExportFocus::FoldsInfo {
            assert!(vcx.debug_bounds("export-info-tooltip").is_some());
        }
    }
    // Wrap forward to first stop, then backward to last stop.
    vcx.simulate_keystrokes("tab");
    vcx.run_until_parked();
    assert_eq!(
        vcx.update(|_, cx| shell.read(cx).multi_export_dialog().unwrap().read(cx).kb_focus),
        Some(order[0])
    );
    vcx.simulate_keystrokes("shift-tab");
    vcx.run_until_parked();
    assert_eq!(
        vcx.update(|_, cx| shell.read(cx).multi_export_dialog().unwrap().read(cx).kb_focus),
        order.last().copied()
    );

    // Focus AdvancedToggle -> Enter opens Advanced; Tab to Theme -> Enter opens dropdown.
    vcx.update(|_, cx| {
        let dlg = shell.read(cx).multi_export_dialog().unwrap();
        dlg.update(cx, |d, cx| {
            d.kb_focus = Some(MultiExportFocus::AdvancedToggle);
            cx.notify();
        });
    });
    vcx.run_until_parked();
    vcx.simulate_keystrokes("enter");
    vcx.run_until_parked();
    assert!(vcx.update(|_, cx| shell.read(cx).multi_export_dialog().unwrap().read(cx).advanced_open));

    vcx.simulate_keystrokes("tab enter");
    vcx.run_until_parked();
    assert!(vcx.debug_bounds("export-advanced-popup").is_some());

    // Escape closes open dropdown first without closing Export dialog.
    vcx.simulate_keystrokes("escape");
    vcx.run_until_parked();
    vcx.update(|_, cx| {
        let dlg = shell.read(cx).multi_export_dialog().expect("still open after dropdown escape");
        assert!(dlg.read(cx).open_dropdown.is_none());
    });

    // Reopen dropdown, click outside card on scrim (over tab0): dismisses dropdown, keeps Export open, occludes tab0.
    vcx.simulate_keystrokes("enter");
    vcx.run_until_parked();
    assert!(vcx.debug_bounds("export-advanced-popup").is_some());

    vcx.simulate_mouse_down(tab0_center, MouseButton::Right, Modifiers::none());
    vcx.simulate_mouse_up(tab0_center, MouseButton::Right, Modifiers::none());
    vcx.run_until_parked();
    assert!(vcx.update(|_, cx| shell.read(cx).tab_ext.menu.is_none()));

    vcx.simulate_click(tab0_center, Modifiers::none());
    vcx.run_until_parked();
    vcx.update(|_, cx| {
        let s = shell.read(cx);
        let dlg = s.multi_export_dialog().expect("scrim click must NOT close Export dialog");
        assert!(dlg.read(cx).open_dropdown.is_none());
        assert_eq!(s.active, Some(1));
    });

    // Open info tip, click outside card on scrim: dismisses info tip, keeps Export open; Escape closes dialog & returns focus.
    vcx.update(|_, cx| {
        let dlg = shell.read(cx).multi_export_dialog().unwrap();
        dlg.update(cx, |d, cx| {
            d.toggle_info_tip(ExportInfoTip::Folds);
            cx.notify();
        });
    });
    vcx.run_until_parked();
    assert!(vcx.debug_bounds("export-info-tooltip").is_some());
    vcx.simulate_click(tab0_center, Modifiers::none());
    vcx.run_until_parked();
    vcx.update(|_, cx| {
        let dlg = shell.read(cx).multi_export_dialog().expect("still open after info scrim click");
        assert!(dlg.read(cx).active_info.is_none());
    });

    // Focus Cancel and press Enter -> closes Export dialog and restores editor focus.
    vcx.update(|_, cx| {
        let dlg = shell.read(cx).multi_export_dialog().unwrap();
        dlg.update(cx, |d, cx| {
            d.kb_focus = Some(MultiExportFocus::Cancel);
            cx.notify();
        });
    });
    vcx.run_until_parked();
    vcx.simulate_keystrokes("enter");
    vcx.run_until_parked();
    assert!(vcx.update(|w, cx| shell.read(cx).multi_export_dialog().is_none() && ed_focus.is_focused(w)));
}

#[test]
fn pin_export_filter_matching_order_unicode_and_mixed_case() {
    use marklore_core::export_multi::visible_picker_indices;

    let folder = |path: &str, title: &str, depth: usize| {
        PlanItem::Folder(PlannedFolder {
            path: PathBuf::from(path),
            title: title.to_string(),
            depth,
        })
    };
    let note = |path: &str, title: &str, depth: usize| {
        PlanItem::Note(PlannedNote {
            path: Some(PathBuf::from(path)),
            title: title.to_string(),
            index_label: None,
            depth,
            listed: true,
            inline_markdown: None,
            est_bytes: 64,
            folded_headings: Default::default(),
        })
    };

    let items = vec![
        folder("docs", "Docs", 0),                       // 0
        note("docs/alpha-design.md", "Alpha Design", 1), // 1
        note("docs/aepfel.md", "Äpfel Note", 1),         // 2
        folder("ch2", "第二章 推导", 0),                  // 3
        note("ch2/sec1.md", "第一节 引理", 1),            // 4
        folder("ch2/app", "附录", 1),                     // 5
        note("ch2/app/table.md", "公式表", 2),            // 6
    ];

    assert_eq!(visible_picker_indices(&items, ""), vec![0, 1, 2, 3, 4, 5, 6]);
    assert_eq!(visible_picker_indices(&items, "   "), vec![0, 1, 2, 3, 4, 5, 6]);
    // Mixed-case note match includes its ancestor folder in tree order.
    assert_eq!(visible_picker_indices(&items, "aLpHa"), vec![0, 1]);
    assert_eq!(visible_picker_indices(&items, "ÄPFEL"), vec![0, 2]);
    // Unicode folder match includes the folder and all descendants in tree order.
    assert_eq!(visible_picker_indices(&items, "第二章"), vec![3, 4, 5, 6]);
    // Deep Unicode note match includes its full ancestor chain in tree order.
    assert_eq!(visible_picker_indices(&items, "公式表"), vec![3, 5, 6]);
    assert!(visible_picker_indices(&items, "no-such-item").is_empty());
}

#[cfg(feature = "shot")]
#[test]
fn pin_export_filter_ime_clear_escape_and_checklist_handoff() {
    use std::cell::Cell;
    use std::collections::HashMap;
    use std::rc::Rc;
    use std::sync::Arc;
    use gpui::{EntityInputHandler as _, Focusable as _, px, size};
    use marklore_core::images::ImageGrants;
    use crate::settings::Settings;
    use super::{MultiExportDialog, MultiExportSource};

    let mut cx = gpui::TestAppContext::single();
    cx.update(|cx| {
        cx.set_reduce_motion(true);
        crate::find::bind_keys(cx);
        crate::export_ui::bind_keys(cx);
    });
    let closed = Rc::new(Cell::new(false));
    let closed_cb = closed.clone();
    let (dlg, vcx) = cx.add_window_view(move |_, cx| {
        MultiExportDialog::new(
            MultiExportSource::LibraryPicker {
                roots: Vec::new(),
                open_tabs: vec![
                    (Some(PathBuf::from("alpha.md")), "Alpha Note".into(), "# Alpha Note\n".into()),
                    (Some(PathBuf::from("梯度笔记.md")), "梯度笔记".into(), "# 梯度笔记\n".into()),
                    (Some(PathBuf::from("äpfel.md")), "Äpfel".into(), "# Äpfel\n".into()),
                ],
                open_live: Vec::new(),
                initial_active: None,
            },
            HashMap::new(),
            HashMap::new(),
            HashMap::new(),
            Vec::new(),
            Vec::new(),
            Arc::new(ImageGrants::default()),
            Settings::default(),
            PathBuf::from("test-export-filter-pin.cfg"),
            1.0,
            Rc::new(move |_, _, _| closed_cb.set(true)),
            None,
            cx,
        )
    });
    vcx.simulate_resize(size(px(1280.0), px(800.0)));
    vcx.run_until_parked();

    // Focus the filter input (MultiExportFocus::Search).
    vcx.update(|w, cx| {
        dlg.update(cx, |d, cx| {
            d.kb_focus = Some(MultiExportFocus::Search);
            let fh = d.search_input.as_ref().unwrap().read(cx).focus_handle(cx);
            w.focus(&fh, cx);
            cx.notify();
        });
    });
    vcx.run_until_parked();

    // 1. IME composition: uncommitted preedit leaves search_query and visible_rows untouched.
    vcx.update(|w, cx| {
        let inp = dlg.read(cx).search_input.clone().unwrap();
        inp.update(cx, |f, cx| f.replace_and_mark_text_in_range(None, "tidu", None, w, cx));
    });
    vcx.run_until_parked();
    vcx.update(|_, cx| {
        let d = dlg.read(cx);
        assert_eq!(d.search_query, "");
        assert_eq!(d.visible_rows, vec![0, 1, 2]);
    });
    // Escape during preedit cancels preedit only, keeping dialog open and input focused.
    vcx.simulate_keystrokes("escape");
    vcx.run_until_parked();
    assert!(!closed.get());
    vcx.update(|w, cx| {
        let inp = dlg.read(cx).search_input.as_ref().unwrap();
        assert_eq!(inp.read(cx).text, "");
        assert!(inp.read(cx).marked.is_none());
        assert!(inp.read(cx).is_focused(w));
    });

    // Commit Unicode query "梯度": filters to row 1, clamps list_cursor to Some(0).
    vcx.update(|w, cx| {
        let inp = dlg.read(cx).search_input.clone().unwrap();
        inp.update(cx, |f, cx| f.replace_text_in_range(None, "梯度", w, cx));
    });
    vcx.run_until_parked();
    vcx.update(|_, cx| {
        let d = dlg.read(cx);
        assert_eq!(d.search_query, "梯度");
        assert_eq!(d.visible_rows, vec![1]);
        assert_eq!(d.list_cursor, Some(0));
    });

    // 2. Escape clears non-empty filter while keeping dialog open and search_input focused.
    vcx.simulate_keystrokes("escape");
    vcx.run_until_parked();
    assert!(!closed.get());
    vcx.update(|w, cx| {
        let d = dlg.read(cx);
        assert_eq!(d.search_query, "");
        assert_eq!(d.visible_rows, vec![0, 1, 2]);
        assert!(d.search_input.as_ref().unwrap().read(cx).is_focused(w));
    });

    // 3. Keys moving focus into and out of Checklist: Up/Down in Search stay put; Tab -> SelectAll -> Checklist.
    vcx.simulate_keystrokes("down up");
    vcx.run_until_parked();
    vcx.update(|w, cx| {
        let d = dlg.read(cx);
        assert_eq!(d.list_cursor, Some(0));
        assert!(d.search_input.as_ref().unwrap().read(cx).is_focused(w));
    });

    vcx.simulate_keystrokes("tab");
    vcx.run_until_parked();
    assert_eq!(vcx.update(|_, cx| dlg.read(cx).kb_focus), Some(MultiExportFocus::SelectAll));
    vcx.simulate_keystrokes("tab");
    vcx.run_until_parked();
    vcx.update(|w, cx| {
        let d = dlg.read(cx);
        assert_eq!(d.kb_focus, Some(MultiExportFocus::Checklist));
        assert!(d.focus.handle.is_focused(w));
    });
    vcx.simulate_keystrokes("down");
    vcx.run_until_parked();
    assert_eq!(vcx.update(|_, cx| dlg.read(cx).list_cursor), Some(1));
    vcx.simulate_keystrokes("up up");
    vcx.run_until_parked();
    assert_eq!(vcx.update(|_, cx| dlg.read(cx).list_cursor), Some(2));

    // Shift+Tab twice returns from Checklist -> SelectAll -> Search (focusing search_input).
    vcx.simulate_keystrokes("shift-tab shift-tab");
    vcx.run_until_parked();
    vcx.update(|w, cx| {
        let d = dlg.read(cx);
        assert_eq!(d.kb_focus, Some(MultiExportFocus::Search));
        assert!(d.search_input.as_ref().unwrap().read(cx).is_focused(w));
    });

    // Empty filter match skips SelectAll and Checklist on Tab -> goes straight to Cancel.
    vcx.update(|w, cx| {
        let inp = dlg.read(cx).search_input.clone().unwrap();
        inp.update(cx, |f, cx| f.replace_text_in_range(None, "no-match-xyz", w, cx));
    });
    vcx.run_until_parked();
    vcx.simulate_keystrokes("tab");
    vcx.run_until_parked();
    assert_eq!(vcx.update(|_, cx| dlg.read(cx).kb_focus), Some(MultiExportFocus::Cancel));
    vcx.simulate_keystrokes("shift-tab");
    vcx.run_until_parked();

    // First Escape clears "no-match-xyz", second Escape triggers on_close.
    vcx.simulate_keystrokes("escape");
    vcx.run_until_parked();
    assert!(!closed.get());
    vcx.simulate_keystrokes("escape");
    vcx.run_until_parked();
    assert!(closed.get());
}

#[cfg(feature = "shot")]
#[test]
fn pin_export_plan_depth_indent_filter_tristate_reveal_and_busy_cancel() {
    use std::cell::Cell;
    use std::collections::HashMap;
    use std::rc::Rc;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use gpui::{px, size};
    use marklore_core::export_multi::MultiExportPlan;
    use marklore_core::images::ImageGrants;
    use crate::settings::Settings;
    use crate::shell_style::space;
    use super::{
        MultiExportDialog, MultiExportFocus, MultiExportSource, PlanningState, RunningExport,
    };

    let folder = |path: &str, title: &str, depth: usize| {
        PlanItem::Folder(PlannedFolder {
            path: PathBuf::from(path),
            title: title.to_string(),
            depth,
        })
    };
    let note = |path: &str, title: &str, depth: usize| {
        PlanItem::Note(PlannedNote {
            path: Some(PathBuf::from(path)),
            title: title.to_string(),
            index_label: None,
            depth,
            listed: true,
            inline_markdown: None,
            est_bytes: 64,
            folded_headings: Default::default(),
        })
    };

    let mut items = vec![
        folder("lib/f0", "f0", 0),
        folder("lib/f0/f1", "f1", 1),
        folder("lib/f0/f1/f2", "f2", 2),
        folder("lib/f0/f1/f2/f3", "f3", 3),
        folder("lib/f0/f1/f2/f3/f4", "f4", 4),
        folder("lib/f0/f1/f2/f3/f4/f5", "f5", 5),
        folder("lib/f0/f1/f2/f3/f4/f5/f6", "f6", 6),
        note("lib/f0/f1/f2/f3/f4/f5/f6/deep7.md", "Deep7", 7),
        folder("lib/g0", "g0", 0),
        folder("lib/g0/sub", "sub", 1),
        note("lib/g0/sub/gamma.md", "Gamma", 2),
        note("lib/g0/alpha.md", "Alpha", 1),
        note("lib/g0/beta.md", "Beta", 1),
    ];
    for i in 1..=18usize {
        items.push(note(&format!("lib/n{i:02}.md"), &format!("Note {i:02}"), 0));
    }
    let sample_plan = MultiExportPlan {
        items,
        note_count: 22,
        estimated_bytes: 22 * 64,
        has_index: false,
        unlisted_count: 0,
    };

    let mut cx = gpui::TestAppContext::single();
    cx.update(|cx| {
        cx.set_reduce_motion(true);
        crate::find::bind_keys(cx);
        crate::export_ui::bind_keys(cx);
    });

    // 1. Busy planning cancellation: focus order reduces to [Cancel], Escape sets cancel flag and closes.
    {
        let plan_closed = Rc::new(Cell::new(false));
        let plan_closed_cb = plan_closed.clone();
        let cancel_flag = Arc::new(AtomicBool::new(false));
        let cancel_for_dlg = cancel_flag.clone();
        let (plan_dlg, plan_vcx) = cx.add_window_view(move |w, cx| {
            let mut dlg = MultiExportDialog::new(
                MultiExportSource::LibraryPicker {
                    roots: Vec::new(),
                    open_tabs: Vec::new(),
                    open_live: Vec::new(),
                    initial_active: None,
                },
                HashMap::new(),
                HashMap::new(),
                HashMap::new(),
                Vec::new(),
                Vec::new(),
                Arc::new(ImageGrants::default()),
                Settings::default(),
                PathBuf::from("test-export-plan-busy.cfg"),
                1.0,
                Rc::new(move |_, _, _| plan_closed_cb.set(true)),
                None,
                cx,
            );
            dlg.planning = Some(PlanningState {
                scanned: Arc::new(AtomicUsize::new(3)),
                cancel: cancel_for_dlg,
                _task: cx.spawn(async move |_, _| {}),
            });
            w.focus(&dlg.focus.handle, cx);
            dlg
        });
        plan_vcx.update(|_, cx| {
            let d = plan_dlg.read(cx);
            assert!(d.is_planning());
            assert_eq!(d.focus_order(), vec![MultiExportFocus::Cancel]);
        });
        plan_vcx.simulate_keystrokes("escape");
        plan_vcx.run_until_parked();
        assert!(cancel_flag.load(Ordering::Relaxed));
        assert!(plan_closed.get());
    }

    // 2. Main batch picker dialog: row order, per-depth indentation (with depth.min(6) cap),
    //    wrap + Home/End keyboard traversal, off-screen reveal, tri-state check propagation,
    //    filtered-ancestor rule, and running-export busy cancellation.
    let closed = Rc::new(Cell::new(false));
    let closed_cb = closed.clone();
    let picker_plan = sample_plan.clone();
    let (dlg, vcx) = cx.add_window_view(move |w, cx| {
        w.set_scroll_layers(false);
        let mut dlg = MultiExportDialog::new(
            MultiExportSource::LibraryPicker {
                roots: Vec::new(),
                open_tabs: Vec::new(),
                open_live: Vec::new(),
                initial_active: None,
            },
            HashMap::new(),
            HashMap::new(),
            HashMap::new(),
            Vec::new(),
            Vec::new(),
            Arc::new(ImageGrants::default()),
            Settings::default(),
            PathBuf::from("test-export-pin.cfg"),
            1.0,
            Rc::new(move |_, _, _| closed_cb.set(true)),
            None,
            cx,
        );
        dlg.plan = picker_plan;
        dlg.init_picker_selection();
        for c in &mut dlg.checked {
            *c = false;
        }
        dlg.refresh_picker_cache();
        w.focus(&dlg.focus.handle, cx);
        dlg
    });
    vcx.simulate_resize(size(px(1280.0), px(900.0)));
    vcx.run_until_parked();

    let total_rows = vcx.update(|w, cx| {
        w.draw(cx).clear(cx);
        let d = dlg.read(cx);
        assert!(!d.is_planning());
        let rows: Vec<(String, usize, bool)> = d
            .visible_rows
            .iter()
            .map(|&ix| match &d.plan.items[ix] {
                PlanItem::Folder(f) => (f.title.clone(), f.depth, true),
                PlanItem::Note(n) => (n.title.clone(), n.depth, false),
            })
            .collect();
        let expected_head = vec![
            ("f0".into(), 0, true),
            ("f1".into(), 1, true),
            ("f2".into(), 2, true),
            ("f3".into(), 3, true),
            ("f4".into(), 4, true),
            ("f5".into(), 5, true),
            ("f6".into(), 6, true),
            ("Deep7".into(), 7, false),
            ("g0".into(), 0, true),
            ("sub".into(), 1, true),
            ("Gamma".into(), 2, false),
            ("Alpha".into(), 1, false),
            ("Beta".into(), 1, false),
            ("Note 01".into(), 0, false),
        ];
        assert_eq!(&rows[..expected_head.len()], expected_head.as_slice());
        assert_eq!(rows.len(), 31);
        assert_eq!(rows.last().unwrap(), &("Note 18".into(), 0, false));

        let lb = d.list_bounds();
        let item_sz = d.scroll.0.borrow().last_item_size.expect("uniform_list measured");
        assert_eq!(item_sz.contents.height, px(rows.len() as f32 * crate::shell_style::ui_scale().row_h));

        // Checkbox quads (16x16 logical px) inside list_bounds pin rendered indentation for depths 0..=6.
        let sf = w.scale_factor();
        let mut chk_quads: Vec<(f32, f32)> = w
            .painted_quads()
            .into_iter()
            .filter_map(|q| {
                let (w_px, h_px) = (q.bounds.size.width.as_f32() / sf, q.bounds.size.height.as_f32() / sf);
                let (qx, qy) = (q.bounds.origin.x.as_f32() / sf, q.bounds.origin.y.as_f32() / sf);
                ((w_px - space::S4).abs() < 0.5
                    && (h_px - space::S4).abs() < 0.5
                    && q.border_widths.left.as_f32() > 0.0
                    && qx >= f32::from(lb.left())
                    && qx < f32::from(lb.right())
                    && qy >= f32::from(lb.top()) - 1.0
                    && qy <= f32::from(lb.bottom()) + crate::shell_style::ui_scale().row_h)
                    .then_some((qx - f32::from(lb.left()), qy))
            })
            .collect();
        chk_quads.sort_by(|a, b| a.1.partial_cmp(&b.1).unwrap());
        chk_quads.dedup_by(|a, b| (a.0 - b.0).abs() < 0.5 && (a.1 - b.1).abs() < 0.5);
        assert!(chk_quads.len() >= 7, "expected >=7 visible checkbox quads, got {}", chk_quads.len());
        for depth in 0..=6usize {
            let expected_indent = space::S2 + (depth as f32) * space::S3;
            assert!(
                (chk_quads[depth].0 - expected_indent).abs() < 0.5,
                "depth {depth}: got x={}, expected {expected_indent}, all={chk_quads:?}, lb={lb:?}",
                chk_quads[depth].0
            );
            if depth > 0 {
                assert!(((chk_quads[depth].1 - chk_quads[depth - 1].1) - crate::shell_style::ui_scale().row_h).abs() < 0.5);
            }
        }
        rows.len()
    });

    // Focus Checklist and step Down to row 7 (Deep7 at depth 7) to verify depth.min(6) indent cap.
    vcx.update(|w, cx| {
        dlg.update(cx, |d, cx| {
            d.kb_focus = Some(MultiExportFocus::Checklist);
            w.focus(&d.focus.handle, cx);
            cx.notify();
        });
    });
    vcx.run_until_parked();
    for _ in 0..7 {
        vcx.simulate_keystrokes("down");
    }
    vcx.run_until_parked();
    vcx.update(|w, cx| {
        w.draw(cx).clear(cx);
        let d = dlg.read(cx);
        assert_eq!(d.list_cursor, Some(7));
        let lb = d.list_bounds();
        let off_y = f32::from(d.scroll.0.borrow().base_handle.offset().y);
        let row7_y = f32::from(lb.top()) + 7.0 * crate::shell_style::ui_scale().row_h + off_y;
        let sf = w.scale_factor();
        let deep7_x = w
            .painted_quads()
            .into_iter()
            .find_map(|q| {
                let (w_px, h_px) = (q.bounds.size.width.as_f32() / sf, q.bounds.size.height.as_f32() / sf);
                let (qx, qy) = (q.bounds.origin.x.as_f32() / sf, q.bounds.origin.y.as_f32() / sf);
                ((w_px - space::S4).abs() < 0.5
                    && (h_px - space::S4).abs() < 0.5
                    && q.border_widths.left.as_f32() > 0.0
                    && qx >= f32::from(lb.left())
                    && (qy - row7_y).abs() < crate::shell_style::ui_scale().row_h * 0.5)
                    .then_some(qx - f32::from(lb.left()))
            })
            .expect("depth-7 checkbox quad painted");
        let capped_indent = space::S2 + 6.0 * space::S3;
        assert!(
            (deep7_x - capped_indent).abs() < 0.5,
            "depth 7 indent must cap at depth 6 ({capped_indent}), got {deep7_x}"
        );
    });

    // Step further off screen to row 20: scroll reveals row 20 inside list_bounds.
    for _ in 0..13 {
        vcx.simulate_keystrokes("down");
    }
    vcx.run_until_parked();
    vcx.update(|_, cx| {
        let d = dlg.read(cx);
        assert_eq!(d.list_cursor, Some(20));
        let h = f32::from(d.list_bounds().size.height);
        let off_y = f32::from(d.scroll.0.borrow().base_handle.offset().y);
        assert!(off_y < 0.0, "scrolled down to reveal row 20");
        let top = 20.0 * crate::shell_style::ui_scale().row_h + off_y;
        assert!(top >= -1.0 && top + crate::shell_style::ui_scale().row_h <= h + 1.0, "row 20 revealed: top={top}, h={h}");
    });

    // Home -> 0 (revealed at top); Up wraps 0 -> last (revealed at bottom); Down wraps last -> 0; End -> last.
    vcx.simulate_keystrokes("home");
    vcx.run_until_parked();
    vcx.update(|_, cx| {
        let d = dlg.read(cx);
        assert_eq!(d.list_cursor, Some(0));
        assert_eq!(d.scroll.0.borrow().base_handle.offset().y, px(0.0));
    });

    let last = total_rows - 1;
    vcx.simulate_keystrokes("up");
    vcx.run_until_parked();
    vcx.update(|_, cx| {
        let d = dlg.read(cx);
        assert_eq!(d.list_cursor, Some(last), "Up from 0 wraps to last row");
        let h = f32::from(d.list_bounds().size.height);
        let off_y = f32::from(d.scroll.0.borrow().base_handle.offset().y);
        let top = last as f32 * crate::shell_style::ui_scale().row_h + off_y;
        assert!(top >= -1.0 && top + crate::shell_style::ui_scale().row_h <= h + 1.0, "wrapped last row revealed: top={top}, h={h}");
    });

    vcx.simulate_keystrokes("down");
    vcx.run_until_parked();
    vcx.update(|_, cx| {
        let d = dlg.read(cx);
        assert_eq!(d.list_cursor, Some(0), "Down from last wraps to row 0");
        assert_eq!(d.scroll.0.borrow().base_handle.offset().y, px(0.0));
    });

    vcx.simulate_keystrokes("end");
    vcx.run_until_parked();
    assert_eq!(vcx.update(|_, cx| dlg.read(cx).list_cursor), Some(last));
    vcx.simulate_keystrokes("home");
    vcx.run_until_parked();
    assert_eq!(vcx.update(|_, cx| dlg.read(cx).list_cursor), Some(0));

    // 3. Tri-state check propagation and filtered-ancestor rule.
    vcx.update(|_, cx| {
        dlg.update(cx, |d, cx| {
            let ix_of = |d: &MultiExportDialog, title: &str| {
                d.plan
                    .items
                    .iter()
                    .position(|it| match it {
                        PlanItem::Folder(f) => f.title == title,
                        PlanItem::Note(n) => n.title == title,
                    })
                    .unwrap()
            };
            let (g0, sub, gamma, alpha, beta) = (
                ix_of(d, "g0"),
                ix_of(d, "sub"),
                ix_of(d, "Gamma"),
                ix_of(d, "Alpha"),
                ix_of(d, "Beta"),
            );
            assert_eq!(d.folder_check_state(g0), (false, false));

            // Check Alpha: g0 becomes partial, sub stays unchecked.
            d.toggle_picker_row(alpha);
            assert_eq!(d.folder_check_state(g0), (false, true));
            assert_eq!(d.folder_check_state(sub), (false, false));

            // Toggle folder sub: checks Gamma, sub becomes all_checked, g0 stays partial (Beta unchecked).
            d.toggle_picker_row(sub);
            assert!(d.checked[gamma]);
            assert_eq!(d.folder_check_state(sub), (true, false));
            assert_eq!(d.folder_check_state(g0), (false, true));

            // Toggle partial folder g0: promotes all descendants to checked; toggle again clears all three.
            d.toggle_picker_row(g0);
            assert!(d.checked[alpha] && d.checked[beta] && d.checked[gamma]);
            assert_eq!(d.folder_check_state(g0), (true, false));
            d.toggle_picker_row(g0);
            assert!(!d.checked[alpha] && !d.checked[beta] && !d.checked[gamma]);
            assert_eq!(d.folder_check_state(g0), (false, false));

            // Leave only Beta checked (g0 partial).
            d.toggle_picker_row(beta);
            assert_eq!(d.folder_check_state(g0), (false, true));

            // Filter matching folder "sub": keeps ancestor g0 and exposes descendant Gamma.
            d.set_search_query_for_script("sub", cx);
            assert_eq!(d.visible_rows, vec![g0, sub, gamma]);
            // Filtered-ancestor rule: hidden Beta is ignored for visible folder state of g0.
            assert_eq!(d.folder_check_state(g0), (false, false));

            // Filter matching deep note "Deep7": keeps full ancestor chain f0..f6 -> Deep7.
            d.set_search_query_for_script("Deep7", cx);
            assert_eq!(d.visible_rows, (0..=7).collect::<Vec<_>>());

            // Filter matching "Alpha": visible is [g0, Alpha]; toggling g0 touches only visible Alpha, sparing hidden Beta.
            d.set_search_query_for_script("Alpha", cx);
            assert_eq!(d.visible_rows, vec![g0, alpha]);
            assert_eq!(d.folder_check_state(g0), (false, false));
            d.toggle_picker_row(g0);
            assert!(d.checked[alpha] && d.checked[beta]);
            assert_eq!(d.folder_check_state(g0), (true, false));
            assert!(d.all_visible_checked());
            d.toggle_picker_row(g0);
            assert!(!d.checked[alpha] && d.checked[beta], "hidden Beta must stay checked");

            // Clear filter: full 31-row tree restored, g0 reflects hidden Beta again as partial.
            d.set_search_query_for_script("", cx);
            assert_eq!(d.visible_rows.len(), 31);
            assert_eq!(d.folder_check_state(g0), (false, true));
        });
    });

    // 4. Running-export busy cancellation: disables Checklist toggling, Escape marks cancelling without closing.
    let run_cancel = Arc::new(AtomicBool::new(false));
    vcx.update(|_, cx| {
        let rc = run_cancel.clone();
        dlg.update(cx, |d, cx| {
            d.kb_focus = Some(MultiExportFocus::Checklist);
            d.list_cursor = Some(0);
            d.running = Some(RunningExport {
                done: Arc::new(AtomicUsize::new(1)),
                total: 5,
                cancel: rc,
                cancelling: false,
                _task: cx.spawn(async move |_, _| {}),
            });
            d.sanitize_focus();
            cx.notify();
        });
    });
    vcx.run_until_parked();
    vcx.update(|w, cx| {
        let checked_before = dlg.read(cx).checked.clone();
        assert_eq!(dlg.read(cx).focus_order(), vec![MultiExportFocus::Cancel]);
        assert!(!dlg.update(cx, |d, cx| d.toggle_focused_control(w, cx)));
        assert_eq!(dlg.read(cx).checked, checked_before);
    });
    vcx.simulate_keystrokes("escape");
    vcx.run_until_parked();
    assert!(run_cancel.load(Ordering::Relaxed));
    assert!(!closed.get(), "running export Escape requests cancel without immediate close");
    vcx.update(|_, cx| {
        let d = dlg.read(cx);
        assert!(d.running.as_ref().unwrap().cancelling);
        assert!(d.focus_order().is_empty());
    });

    // 5. Non-picker Folder preview renders the same plan items at fixed 28 px row height.
    let (folder_dlg, folder_vcx) = cx.add_window_view(move |_, cx| {
        let mut dlg = MultiExportDialog::new(
            MultiExportSource::Folder {
                folder: PathBuf::from("lib"),
                name: "lib".into(),
            },
            HashMap::new(),
            HashMap::new(),
            HashMap::new(),
            Vec::new(),
            Vec::new(),
            Arc::new(ImageGrants::default()),
            Settings::default(),
            PathBuf::from("test-export-folder-pin.cfg"),
            1.0,
            Rc::new(|_, _, _| {}),
            None,
            cx,
        );
        dlg.planning = None;
        dlg.plan = sample_plan;
        dlg.init_picker_selection();
        dlg
    });
    folder_vcx.simulate_resize(size(px(1280.0), px(900.0)));
    folder_vcx.run_until_parked();
    folder_vcx.update(|_, cx| {
        let d = folder_dlg.read(cx);
        assert!(!d.is_planning());
        assert_eq!(d.plan.items.len(), 31);
        assert_eq!(
            d.scroll.0.borrow().last_item_size.expect("folder preview measured").contents.height,
            px(31.0 * crate::shell_style::ui_scale().row_h)
        );
    });
}

#[cfg(test)]
mod single_note_title_tests {
    #[cfg(feature = "shot")]
    #[test]
    fn single_note_dialog_export_uses_draft_title_for_unsaved_index_page() {
        use std::collections::HashMap;
        use std::path::PathBuf;
        use std::rc::Rc;
        use std::sync::Arc;
        use marklore_core::images::ImageGrants;
        use crate::settings::Settings;
        use super::super::{MultiExportDialog, MultiExportFormat, MultiExportSource};

        let dir = std::env::temp_dir().join(format!("marklore-export-dlg-idx-title-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let titled = dir.join("Titled");
        std::fs::create_dir_all(&titled).unwrap();
        let idx = titled.join("SUMMARY.md");
        let note = dir.join("note.md");
        std::fs::write(&idx, "# Old Disk Title\n\n- [A](a.md)\n").unwrap();
        std::fs::write(&note, "# Old Note\n\nBody\n").unwrap();
        let settings_path = dir.join("settings.cfg");

        let mut cx = gpui::TestAppContext::single();
        let export_single = |cx: &mut gpui::TestAppContext,
                             note_path: PathBuf,
                             title: &str,
                             draft: &str,
                             dest: &std::path::Path| {
            let sp = settings_path.clone();
            let title = title.to_string();
            let draft = draft.to_string();
            let (dlg, vcx) = cx.add_window_view(move |_, cx| {
                let mut dlg = MultiExportDialog::new(
                    MultiExportSource::SingleNote {
                        note_path: Some(note_path),
                        title,
                        raw_markdown: draft.clone(),
                        live_markdown: draft,
                        folded_headings: Default::default(),
                        can_pick_multi: false,
                    },
                    HashMap::new(),
                    HashMap::new(),
                    HashMap::new(),
                    Vec::new(),
                    Vec::new(),
                    Arc::new(ImageGrants::default()),
                    Settings::default(),
                    sp,
                    1.0,
                    Rc::new(|_, _, _| {}),
                    None,
                    cx,
                );
                dlg.format = MultiExportFormat::Html;
                dlg.single_file = true;
                dlg
            });
            vcx.update(|_, cx| dlg.read(cx).export_sync_to_path(dest)).unwrap();
            std::fs::read_to_string(dest).unwrap()
        };

        let dest_deleted = dir.join("deleted.html");
        let html_deleted = export_single(&mut cx, idx.clone(), "Titled", "- [A](a.md)\n", &dest_deleted);
        assert!(html_deleted.contains("<title>Titled</title>"), "{html_deleted}");
        assert!(!html_deleted.contains("Old Disk Title"), "{html_deleted}");

        let dest_renamed = dir.join("renamed.html");
        let html_renamed = export_single(
            &mut cx,
            idx,
            "Draft Heading",
            "# Draft Heading\n\n- [A](a.md)\n",
            &dest_renamed,
        );
        assert!(html_renamed.contains("<title>Draft Heading</title>"), "{html_renamed}");
        assert!(!html_renamed.contains("Old Disk Title"), "{html_renamed}");

        let dest_note = dir.join("note.html");
        let html_note = export_single(&mut cx, note, "Draft Note", "# Draft Note\n\nBody\n", &dest_note);
        assert!(html_note.contains("<title>note.md</title>"), "{html_note}");

        drop(cx);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
