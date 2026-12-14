use gpui::{App, Font, FontId, TextRun, WindowTextSystem};
use marklore_core::font_catalog::{
    FAMILY_LITERATA, FAMILY_MAPLE_MONO, FAMILY_SANS_SC, FAMILY_SERIF_SC, FAMILY_WENKAI,
    FONT_PACKS, PackStatus, SERIF_CJK_CANDIDATES, YAHEI_CANDIDATES,
};

use super::ActiveWindow;

fn format_pack_status(st: PackStatus) -> String {
    match st {
        PackStatus::Ready => "ready".to_string(),
        PackStatus::Absent => "absent".to_string(),
        PackStatus::Downloading { progress } => format!("downloading:{progress}%"),
        PackStatus::Failed { error } => format!("failed:{error}"),
    }
}

pub(super) fn try_step(
    handle: &ActiveWindow,
    cmd: &str,
    arg: &str,
    cx: &mut App,
) -> Option<Result<String, String>> {
    try_step!(cmd;
        "fonts-state" => {
            let s = crate::settings::current();
            let packs: Vec<String> = FONT_PACKS
                .iter()
                .map(|p| format!("{}={}", p.id, format_pack_status(crate::fonts::pack_status(p.id))))
                .collect();
            let sys_count = crate::fonts::system_families().map(|v| v.len());
            let scanning = handle.0.read(cx).map(|sh| sh.fonts_store_ref().is_scanning()).unwrap_or(false);
            Ok(format!(
                "offline={} scanning={} sys={sys_count:?} typeface={} cjk={:?} latin={:?} ui={}({}) code={}({}) | {}",
                crate::fonts::is_offline(),
                scanning,
                s.typeface.as_str(),
                s.reading_cjk,
                s.reading_latin,
                s.ui_font.as_str(),
                s.ui_family,
                s.code_font.as_str(),
                s.code_family,
                packs.join(" "),
            ))
        },
        "fonts-scan" => {
            handle.0.update(cx, |shell, _, cx| {
                shell.fonts_store().ensure_system_fonts(cx);
                format!(
                    "scanning={} sys={:?}",
                    shell.fonts_store_ref().is_scanning(),
                    crate::fonts::system_families().map(|v| v.len()),
                )
            }).map_err(|e| e.to_string())
        },
        "fonts-download" => {
            let pack = arg.trim().to_string();
            if pack.is_empty() {
                return Err("expected fonts-download <pack>".into());
            }
            handle.0.update(cx, |shell, window, cx| {
                shell.fonts_store().start_download(&pack, window, cx);
                format!("{pack}={}", format_pack_status(crate::fonts::pack_status(&pack)))
            }).map_err(|e| e.to_string())
        },
        "fonts-cancel" => {
            let pack = arg.trim().to_string();
            handle.0.update(cx, |shell, _, cx| {
                shell.fonts_store().cancel_download(&pack, cx);
                format!("{pack}={}", format_pack_status(crate::fonts::pack_status(&pack)))
            }).map_err(|e| e.to_string())
        },
        "fonts-remove" => {
            let pack = arg.trim().to_string();
            handle.0.update(cx, |shell, window, cx| {
                shell.fonts_store().remove_pack(&pack, window, cx);
                format!("{pack}={}", format_pack_status(crate::fonts::pack_status(&pack)))
            }).map_err(|e| e.to_string())
        },
        "fonts-check-render" => {
            let sample = if arg.trim().is_empty() { "Hello 世界" } else { arg.trim() };
            let ed = handle.read(cx)?;
            let body_font = ed.style.font.clone();
            let mono_font = ed.style.mono.clone();
            let size = ed.style.size;
            let cjk_w = if crate::settings::current().serif_weights_active().is_some() {
                crate::settings::current().serif_weights_active().map(|t| gpui::FontWeight(t.body.cjk as f32))
            } else {
                None
            };
            let ts = cx.text_system().clone();
            let wts = WindowTextSystem::new(ts.clone());

            let run_for_char = |shaped: &gpui::ShapedLine, ch: char| -> Option<FontId> {
                let ix = sample.find(ch)?;
                shaped
                    .runs
                    .iter()
                    .find(|run| run.glyphs.iter().any(|g| g.index == ix))
                    .map(|run| run.font_id)
            };

            let shaped = wts.shape_line(
                sample.to_string().into(),
                size,
                &[TextRun { len: sample.len(), font: body_font.clone(), ..Default::default() }],
                None,
            );
            let mut latin_match = None;
            let mut cjk_match = None;
            let first_latin = sample.chars().find(|c| c.is_ascii_alphabetic());
            let first_cjk = sample.chars().find(|c| ('\u{4E00}'..='\u{9FFF}').contains(c));
            let latin_id = first_latin.and_then(|c| run_for_char(&shaped, c));
            let cjk_id = first_cjk.and_then(|c| run_for_char(&shaped, c));

            let all_names = ts.all_font_names();
            let mut candidates: Vec<String> = vec![
                body_font.family.to_string(),
                FAMILY_WENKAI.to_string(),
                FAMILY_SERIF_SC.to_string(),
                FAMILY_LITERATA.to_string(),
                FAMILY_SANS_SC.to_string(),
                FAMILY_MAPLE_MONO.to_string(),
            ];
            for c in YAHEI_CANDIDATES.iter().chain(SERIF_CJK_CANDIDATES.iter()) {
                if !candidates.iter().any(|x| x == c) {
                    candidates.push((*c).to_string());
                }
            }
            if let Some(fb) = &body_font.fallbacks {
                for f in fb.fallback_list() {
                    if !candidates.iter().any(|c| c == f) {
                        candidates.push(f.clone());
                    }
                }
            }
            for cand in &candidates {
                if !all_names.iter().any(|n| n.eq_ignore_ascii_case(cand)) {
                    continue;
                }
                let id_body = ts.resolve_font(&Font {
                    family: cand.clone().into(),
                    weight: body_font.weight,
                    ..Default::default()
                });
                let id_cjk = cjk_w.map(|w| {
                    ts.resolve_font(&Font {
                        family: cand.clone().into(),
                        weight: w,
                        ..Default::default()
                    })
                });
                if latin_match.is_none() && latin_id == Some(id_body) {
                    latin_match = Some(cand.clone());
                }
                if cjk_match.is_none() && (cjk_id == Some(id_body) || (id_cjk.is_some() && cjk_id == id_cjk)) {
                    cjk_match = Some(cand.clone());
                }
            }
            Ok(format!(
                "primary={:?} mono={:?} latin={:?} ({:?}) cjk={:?} ({:?}) runs={}",
                body_font.family,
                mono_font.family,
                latin_match,
                latin_id,
                cjk_match,
                cjk_id,
                shaped.runs.len(),
            ))
        },
    )
}
