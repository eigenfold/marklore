use std::path::Path;

use gpui::{AnyWindowHandle, App, AppContext as _, Modifiers, MouseMoveEvent, PlatformInput, point, px};
use marklore_core::export::validate_and_write_html;

use super::ActiveWindow;
use crate::export::{export_options_for, render_pdf_html};

pub(super) fn try_step(
    handle: &ActiveWindow,
    cmd: &str,
    arg: &str,
    cx: &mut App,
) -> Option<Result<String, String>> {
    let any: AnyWindowHandle = (*handle).into();
    try_step!(cmd;
        "export-pdf-html" => {
            let dest = Path::new(arg.trim());
            handle
                .0
                .update(cx, |s, window, cx| {
                    let ed_entity = s
                        .editor()
                        .cloned()
                        .ok_or_else(|| "没有可导出的笔记".to_string())?;
                    let library_roots = s.roots();
                    let image_grants = (*crate::images::grants_snapshot(cx)).clone();
                    let (markdown, options) = {
                        let ed = ed_entity.read(cx);
                        let mut options = export_options_for(
                            Some(&ed.file),
                            &crate::settings::current(),
                            window.scale_factor(),
                        );
                        options.image_grants = image_grants;
                        options.library_roots = library_roots;
                        crate::export_ui::quick_export_payload(
                            crate::export_ui::ExportAction::Pdf,
                            &ed.doc,
                            &ed.modes.folds.folded,
                            ed.file_text(),
                            options,
                        )
                    };
                    let open_paths: Vec<_> = s
                        .tabs
                        .iter()
                        .filter(|t| !t.untitled && !t.path.as_os_str().is_empty())
                        .map(|t| t.path.clone())
                        .collect();
                    let res = render_pdf_html(&markdown, &options).map_err(|e| e.0)?;
                    validate_and_write_html(dest, &res.html, &open_paths).map_err(|e| e.0)?;
                    Ok(format!(
                        "bytes={} warnings={} images={}",
                        res.html.len(),
                        res.warnings.len(),
                        res.embedded_images
                    ))
                })
                .map_err(|e| e.to_string())?
        },
        "breadcrumb-hover" => {
            let trimmed = arg.trim();
            let position = match trimmed {
                "leave" => point(px(0.0), px(0.0)),
                "menu" => handle
                    .read(cx)?
                    .breadcrumb
                    .menu_bounds
                    .get()
                    .ok_or("breadcrumb menu bounds missing")?
                    .center(),
                _ => {
                    let seg_ix: usize = trimmed
                        .parse()
                        .map_err(|_| format!("bad breadcrumb hover target {arg:?}"))?;
                    handle
                        .read(cx)?
                        .breadcrumb
                        .sep_anchors
                        .borrow()
                        .get(&seg_ix)
                        .copied()
                        .ok_or_else(|| format!("breadcrumb separator {seg_ix} not laid out"))?
                        .center()
                }
            };
            cx.update_window(any, |_, window, cx| {
                window.dispatch_event(
                    PlatformInput::MouseMove(MouseMoveEvent {
                        position,
                        pressed_button: None,
                        modifiers: Modifiers::default(),
                    }),
                    cx,
                );
            })
            .map_err(|e| e.to_string())?;
            Ok(format!("hover={trimmed}"))
        },
        "breadcrumb-focus" => {
            let seg_ix: usize = arg
                .trim()
                .parse()
                .map_err(|_| format!("bad sep index {arg:?}"))?;
            handle
                .update(cx, |ed, window, cx| {
                    let has_sep = ed
                        .breadcrumb
                        .data
                        .as_ref()
                        .and_then(|d| d.segments.get(seg_ix))
                        .is_some_and(|s| s.siblings.iter().any(|sib| !sib.current));
                    if !has_sep {
                        return Err(format!("breadcrumb separator {seg_ix} has no siblings"));
                    }
                    let fh = ed.breadcrumb.sep_focus_handle(seg_ix, cx);
                    window.focus(&fh, cx);
                    cx.notify();
                    Ok(format!("focused={seg_ix}"))
                })
                .map_err(|e| e.to_string())?
        },
        "breadcrumb-menu-state" => handle
            .update(cx, |ed, window, _| {
                format!(
                    "open={:?} pinned={} selected={:?} sep_focused={:?} menu_focused={}",
                    ed.breadcrumb.open_menu,
                    ed.breadcrumb.pinned,
                    ed.breadcrumb.selected,
                    ed.breadcrumb.focused_sep(window),
                    ed.breadcrumb.is_menu_focused(window)
                )
            })
            .map_err(|e| e.to_string()),
        "search-detail" => crate::libsearch::script_detail(&handle.0, cx),
        "multi-export-open" => {
            let trimmed = arg.trim();
            if matches!(trimmed, "single" | "note" | "") {
                handle
                    .0
                    .update(cx, |s, window, cx| {
                        s.open_export_dialog(window, cx);
                        Ok::<_, String>("open".to_string())
                    })
                    .map_err(|e| e.to_string())??;
                return Ok("open".to_string());
            }
            if trimmed == "picker" {
                handle
                    .0
                    .update(cx, |s, window, cx| {
                        s.open_multi_export_picker(window, cx);
                        Ok::<_, String>("open".to_string())
                    })
                    .map_err(|e| e.to_string())??;
                return Ok("open".to_string());
            }
            let (kind, rest) = trimmed
                .split_once(char::is_whitespace)
                .ok_or_else(|| format!("expected <single|folder|subpages|group|picker> <arg>, got {arg:?}"))?;
            let target = rest.trim();
            handle
                .0
                .update(cx, |s, window, cx| match kind {
                    "folder" => {
                        let p = Path::new(target);
                        let name = p
                            .file_name()
                            .map(|n| n.to_string_lossy().into_owned())
                            .unwrap_or_else(|| "文件夹".to_string());
                        s.open_multi_export_folder(p.to_path_buf(), name, window, cx);
                        Ok("open".to_string())
                    }
                    "subpages" => {
                        let p = Path::new(target);
                        let folder = p
                            .parent()
                            .ok_or_else(|| format!("invalid note path {target:?}"))?
                            .to_path_buf();
                        let name = p
                            .file_name()
                            .ok_or_else(|| format!("invalid note path {target:?}"))?
                            .to_string_lossy()
                            .into_owned();
                        s.open_multi_export_subpages(folder, p.to_path_buf(), name, window, cx);
                        Ok("open".to_string())
                    }
                    "group" => {
                        let gid = s
                            .tab_groups
                            .iter()
                            .find(|g| g.name == target || g.id == target)
                            .map(|g| g.id.clone())
                            .ok_or_else(|| format!("tab group {target:?} not found"))?;
                        s.open_multi_export_group(&gid, window, cx);
                        Ok("open".to_string())
                    }
                    _ => Err(format!("unknown multi-export-open kind {kind:?}")),
                })
                .map_err(|e| e.to_string())?
        },
        "multi-export-state" => handle
            .0
            .read(cx)
            .map_err(|e| e.to_string())
            .and_then(|s| {
                let dlg = s
                    .multi_export_dialog()
                    .ok_or_else(|| "multi-export dialog is closed".to_string())?;
                let d = dlg.read(cx);
                let items: Vec<String> = d
                    .plan
                    .items
                    .iter()
                    .map(|it| match it {
                        marklore_core::export_multi::PlanItem::Folder(f) => {
                            format!("{}:[F]{}", f.depth, f.title)
                        }
                        marklore_core::export_multi::PlanItem::Note(n) => {
                            format!("{}:{}", n.depth, n.title)
                        }
                    })
                    .collect();
                let fmt = d.format.as_str();
                Ok(format!(
                    "title={:?} single={} format={fmt} running={} notes={} has_index={} unlisted={} subfolders={} include_unlisted={} page_breaks={} toc={} folds={} pdf_expand={} single_file={} paged={} zip={} advanced={} theme={} paper={} items=[{}]",
                    d.title,
                    d.is_single(),
                    d.is_running(),
                    d.plan.note_count,
                    d.plan.has_index,
                    d.plan.unlisted_count,
                    d.include_subfolders,
                    d.include_unlisted,
                    d.page_breaks,
                    d.include_toc,
                    d.interactive_folds,
                    d.pdf_expand_folds,
                    d.single_file,
                    d.paged_html,
                    d.as_zip,
                    d.advanced_open,
                    d.theme_pref.as_str(),
                    d.paper_size.css_value(),
                    items.join(", ")
                ))
            }),
        "multi-export-opt" => {
            let trimmed = arg.trim();
            let (key, val) = trimmed
                .split_once(char::is_whitespace)
                .ok_or_else(|| format!("expected <key> <val>, got {arg:?}"))?;
            let val = val.trim();
            let dlg = handle
                .0
                .read(cx)
                .map_err(|e| e.to_string())?
                .multi_export_dialog()
                .ok_or_else(|| "multi-export dialog is closed".to_string())?;
            let on = matches!(val, "on" | "true" | "1");
            dlg.update(cx, |d, cx| {
                match key {
                    "format" => match val {
                        "pdf" => d.set_format(crate::export_ui::MultiExportFormat::Pdf),
                        "html" => d.set_format(crate::export_ui::MultiExportFormat::Html),
                        "html-folder" => {
                            d.set_format(crate::export_ui::MultiExportFormat::Html);
                            d.set_single_file(false);
                        }
                        _ => return Err(format!("bad format {val:?}")),
                    },
                    "subfolders" => d.set_include_subfolders(on),
                    "unlisted" => d.set_include_unlisted(on),
                    "page-breaks" => d.set_page_breaks(on),
                    "toc" => d.set_include_toc(on),
                    "folds" => d.set_interactive_folds(on),
                    "pdf-expand" => d.set_pdf_expand_folds(on),
                    "single-file" => d.set_single_file(on),
                    "paged" => d.set_paged_html(on),
                    "zip" => d.set_as_zip(on),
                    "advanced" => d.set_advanced_open(on),
                    "theme" => {
                        let pref = match val {
                            "light" => crate::settings::ExportThemePref::Light,
                            "dark" => crate::settings::ExportThemePref::Dark,
                            "follow" => crate::settings::ExportThemePref::Follow,
                            _ => return Err(format!("bad theme {val:?}")),
                        };
                        d.set_theme_pref(pref);
                    }
                    "paper" => {
                        let sz = match val.to_ascii_lowercase().as_str() {
                            "a4" => marklore_core::export::PaperSize::A4,
                            "letter" => marklore_core::export::PaperSize::Letter,
                            "b5" => marklore_core::export::PaperSize::B5,
                            _ => return Err(format!("bad paper {val:?}")),
                        };
                        d.set_paper_size(sz);
                    }
                    _ => return Err(format!("unknown multi-export option {key:?}")),
                }
                cx.notify();
                Ok("ok".to_string())
            })
        },
        "multi-export-run" => {
            let dest = Path::new(arg.trim());
            let dlg = handle
                .0
                .read(cx)
                .map_err(|e| e.to_string())?
                .multi_export_dialog()
                .ok_or_else(|| "multi-export dialog is closed".to_string())?;
            let res = dlg.read(cx).export_sync_to_path(dest)?;
            Ok(format!(
                "bytes={} notes={} images={} unique_reads={} out_links={} warnings={}",
                res.bytes,
                res.note_count,
                res.embedded_images,
                res.unique_image_reads,
                res.out_of_set_links,
                res.warnings
            ))
        },
        "multi-export-run-pdf-html" => {
            let dest = Path::new(arg.trim());
            let dlg = handle
                .0
                .read(cx)
                .map_err(|e| e.to_string())?
                .multi_export_dialog()
                .ok_or_else(|| "multi-export dialog is closed".to_string())?;
            let res = dlg.read(cx).export_pdf_html_sync_to_path(dest)?;
            Ok(format!(
                "bytes={} notes={} images={} unique_reads={} out_links={} warnings={}",
                res.bytes,
                res.note_count,
                res.embedded_images,
                res.unique_image_reads,
                res.out_of_set_links,
                res.warnings
            ))
        },
        "multi-export-close" => handle
            .0
            .update(cx, |s, w, cx| {
                s.close_multi_export(None, w, cx);
                "closed".to_string()
            })
            .map_err(|e| e.to_string()),
        "multi-export-search" => {
            let dlg = handle
                .0
                .read(cx)
                .map_err(|e| e.to_string())?
                .multi_export_dialog()
                .ok_or_else(|| "multi-export dialog is closed".to_string())?;
            dlg.update(cx, |d, cx| {
                d.set_search_query_for_script(arg.trim(), cx);
                cx.notify();
                Ok(format!("visible={}", d.visible_rows.len()))
            })
        },
        "multi-export-select" => {
            let dlg = handle
                .0
                .read(cx)
                .map_err(|e| e.to_string())?
                .multi_export_dialog()
                .ok_or_else(|| "multi-export dialog is closed".to_string())?;
            dlg.update(cx, |d, cx| {
                d.select_picker_for_script(arg.trim())?;
                cx.notify();
                let (sel, total, est) = d.picker_stats();
                Ok(format!("selected={sel}/{total} est={est}"))
            })
        },
        "multi-export-picker-state" => handle
            .0
            .read(cx)
            .map_err(|e| e.to_string())
            .and_then(|s| {
                let dlg = s
                    .multi_export_dialog()
                    .ok_or_else(|| "multi-export dialog is closed".to_string())?;
                let d = dlg.read(cx);
                let (sel, total, est) = d.picker_stats();
                Ok(format!(
                    "picker={} visible={} selected={sel}/{total} est={est} zip={} query={:?}",
                    d.is_picker(),
                    d.visible_rows.len(),
                    d.as_zip,
                    d.search_query
                ))
            }),
        "multi-export-paged-info" => {
            let dlg = handle
                .0
                .read(cx)
                .map_err(|e| e.to_string())?
                .multi_export_dialog()
                .ok_or_else(|| "multi-export dialog is closed".to_string())?;
            let on = matches!(arg.trim(), "on" | "true" | "1");
            dlg.update(cx, |d, cx| {
                d.set_paged_info_for_script(on);
                cx.notify();
                Ok(format!("paged_info={on}"))
            })
        },
    )
}
