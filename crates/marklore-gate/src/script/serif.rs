use std::collections::HashSet;

use gpui::{App, Font, FontFallbacks, FontId, FontStyle, FontWeight, ShapedLine, TextRun, WindowTextSystem, px};

use crate::fonts::{SERIF_CJK, SERIF_LATIN};
use crate::script::ActiveWindow;

fn serif_font(weight: u16, has_cjk: bool) -> Font {
    Font {
        family: SERIF_LATIN.into(),
        weight: FontWeight(weight as f32),
        style: FontStyle::Normal,
        fallbacks: has_cjk.then(|| FontFallbacks::from_fonts(vec![SERIF_CJK.to_string()])),
        ..Default::default()
    }
}

fn run_font_for_char(shaped: &ShapedLine, text: &str, target: char) -> Result<FontId, String> {
    let byte_ix = text.find(target).ok_or_else(|| format!("missing {target:?} in {text:?}"))?;
    shaped
        .runs
        .iter()
        .find(|run| run.glyphs.iter().any(|g| g.index == byte_ix))
        .map(|run| run.font_id)
        .ok_or_else(|| format!("no shaped run for {target:?}"))
}

pub(crate) fn try_step(
    _handle: &ActiveWindow,
    cmd: &str,
    _arg: &str,
    cx: &mut App,
) -> Option<Result<String, String>> {
    try_step!(cmd;
        "serif-fonts" => {
            let ts = cx.text_system().clone();
            let names = ts.all_font_names();
            if !names.iter().any(|n| n == SERIF_LATIN) {
                return Err(format!("missing font family {SERIF_LATIN:?}"));
            }
            let has_cjk = crate::fonts::is_ready("noto-serif-sc") && names.iter().any(|n| n == SERIF_CJK);

            let latin_weights: Vec<u16> = (300..=800).step_by(25).collect();
            let unique_count = |family: &str, weights: &[u16]| -> usize {
                weights
                    .iter()
                    .map(|&w| {
                        ts.resolve_font(&Font {
                            family: family.to_string().into(),
                            weight: FontWeight(w as f32),
                            ..Default::default()
                        })
                    })
                    .collect::<HashSet<_>>()
                    .len()
            };

            let u_latin = unique_count(SERIF_LATIN, &latin_weights);
            if u_latin != latin_weights.len() {
                return Err(format!("expected distinct 25-unit Latin faces: {u_latin}/{}", latin_weights.len()));
            }

            let wts = WindowTextSystem::new(ts.clone());
            let sample = "Hello 世界";
            let role_fonts = [
                ("body", serif_font(400, has_cjk)),
                ("heading", serif_font(725, has_cjk)),
                ("strong", serif_font(750, has_cjk)),
            ];
            let mut shaped_latin = Vec::with_capacity(3);
            for (role, font) in role_fonts {
                let expected_latin = ts.resolve_font(&font);
                let shaped = wts.shape_line(
                    sample.into(),
                    px(f32::from(crate::settings::BODY_SIZE_DEFAULT)),
                    &[TextRun { len: sample.len(), font, ..Default::default() }],
                    None,
                );
                let actual_latin = run_font_for_char(&shaped, sample, 'H')?;
                if actual_latin != expected_latin {
                    return Err(format!("{role}: Latin resolved to {actual_latin:?}, expected {expected_latin:?}"));
                }
                shaped_latin.push(actual_latin);
            }
            let distinct_latin = shaped_latin.into_iter().collect::<HashSet<_>>().len();
            if distinct_latin != 3 {
                return Err(format!("expected 3 distinct Latin role faces: {distinct_latin}"));
            }
            Ok(format!("latin={u_latin}/{} has_cjk={has_cjk} roles=3/3", latin_weights.len()))
        },
    )
}
