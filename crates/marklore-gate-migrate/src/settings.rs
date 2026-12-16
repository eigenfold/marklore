//! Electron settings (`session.json` settings + `desktop-settings.json` +
//! `text-rendering.json`) mapped to `marklore-gate.settings`.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use marklore_core::ctxanchor::DEFAULT_PROPERTY_TEMPLATE;
use marklore_core::excluded::{excluded_key, normalize_excluded};
use marklore_core::paths::strip_verbatim_prefix;
use marklore_core::properties::json_quote;
use serde_json::{Map, Value};

const ZOOM_MIN: u16 = 50;
const ZOOM_MAX: u16 = 200;
const SPLIT_MIN: u16 = 25;
const SPLIT_MAX: u16 = 75;
const SPLIT_DEFAULT: u16 = 50;
const NAV_SIZE_MIN: u16 = 10;
const NAV_SIZE_MAX: u16 = 14;
const TAB_SIZE_MIN: u16 = 10;
const TAB_SIZE_MAX: u16 = 13;
const SIDEBAR_WIDTH_MIN: u16 = 180;
const SIDEBAR_WIDTH_MAX: u16 = 400;
const PROPERTY_TEMPLATE_MAX_UTF16: usize = 2000;

#[derive(Clone, Debug)]
pub struct GateSettings {
    pub zoom: u16,
    pub preview_zoom: u16,
    pub theme: String,
    pub typeface: String,
    pub reading_cjk: String,
    pub reading_latin: String,
    pub ui_font: String,
    pub ui_family: String,
    pub code_font: String,
    pub code_family: String,
    pub weight: String,
    pub reading_style: String,
    pub column_width: String,
    pub wide: bool,
    pub table_style: String,
    pub table_width: String,
    pub library_placement: String,
    pub outline_placement: String,
    pub outline_anchors: String,
    pub show_breadcrumb: bool,
    pub navigation_size: u16,
    pub navigation_current_only: bool,
    pub show_history_buttons: bool,
    pub group_counts: bool,
    pub tab_size: u16,
    pub link_preview: String,
    pub index_excerpt: String,
    pub smooth_scroll: String,
    pub rich_edit: bool,
    pub edit_split: bool,
    pub split: u16,
    pub type_markdown: bool,
    pub formula_edit: String,
    pub export_toc: bool,
    pub reading_format: bool,
    pub new_note_properties: bool,
    pub property_template: String,
    pub stamp_modified: bool,
    pub cjk_emphasis: bool,
    pub text_rendering: String,
    pub other_formats: bool,
    pub close_to_tray: bool,
    pub check_updates: bool,
    pub library_roots: Option<Vec<(PathBuf, bool)>>,
    pub library_width: Option<u16>,
    pub search_exclude: Vec<String>,
    pub ai_libraries: Vec<String>,
}

impl Default for GateSettings {
    fn default() -> Self {
        Self {
            zoom: 100,
            preview_zoom: 100,
            theme: "light".into(),
            typeface: "yahei".into(),
            reading_cjk: String::new(),
            reading_latin: String::new(),
            ui_font: "default".into(),
            ui_family: String::new(),
            code_font: "jetbrains".into(),
            code_family: String::new(),
            weight: "auto".into(),
            reading_style: "standard".into(),
            column_width: "fixed".into(),
            wide: false,
            table_style: "soft".into(),
            table_width: "auto".into(),
            library_placement: "left".into(),
            outline_placement: "right".into(),
            outline_anchors: "referenced".into(),
            show_breadcrumb: true,
            navigation_size: 12,
            navigation_current_only: false,
            show_history_buttons: false,
            group_counts: false,
            tab_size: 11,
            link_preview: "hover".into(),
            index_excerpt: "below".into(),
            smooth_scroll: "all".into(),
            rich_edit: true,
            edit_split: false,
            split: SPLIT_DEFAULT,
            type_markdown: true,
            formula_edit: "popover".into(),
            export_toc: true,
            reading_format: false,
            new_note_properties: false,
            property_template: DEFAULT_PROPERTY_TEMPLATE.into(),
            stamp_modified: false,
            cjk_emphasis: false,
            text_rendering: "auto".into(),
            other_formats: false,
            close_to_tray: false,
            check_updates: false,
            library_roots: None,
            library_width: None,
            search_exclude: Vec::new(),
            ai_libraries: Vec::new(),
        }
    }
}

impl GateSettings {
    pub fn serialize(&self) -> String {
        let mut out = format!(
            "zoom={}\n\
             preview_zoom={}\n\
             theme={}\n\
             typeface={}\n\
             reading_cjk={}\n\
             reading_latin={}\n\
             ui_font={}\n\
             ui_family={}\n\
             code_font={}\n\
             code_family={}\n\
             weight={}\n\
             reading_style={}\n\
             column_width={}\n\
             wide={}\n\
             table_style={}\n\
             table_width={}\n\
             library_placement={}\n\
             outline_placement={}\n\
             outline_anchors={}\n\
             show_breadcrumb={}\n\
             navigation_size={}\n\
             navigation_scope={}\n\
             history_buttons={}\n\
             group_counts={}\n\
             tab_size={}\n\
             link_preview={}\n\
             index_excerpt={}\n\
             smooth_scroll={}\n\
             rich_edit={}\n\
             edit_split={}\n\
             split={}\n\
             type_markdown={}\n\
             formula_edit={}\n\
             export_toc={}\n\
             reading_format={}\n\
             new_note_properties={}\n\
             property_template={}\n\
             stamp_modified={}\n\
             cjk_emphasis={}\n\
             text_rendering={}\n\
             other_formats={}\n\
             close_to_tray={}\n\
             check_updates={}\n",
            self.zoom,
            self.preview_zoom,
            self.theme,
            self.typeface,
            self.reading_cjk,
            self.reading_latin,
            self.ui_font,
            self.ui_family,
            self.code_font,
            self.code_family,
            self.weight,
            self.reading_style,
            self.column_width,
            self.wide,
            self.table_style,
            self.table_width,
            self.library_placement,
            self.outline_placement,
            self.outline_anchors,
            self.show_breadcrumb,
            self.navigation_size,
            if self.navigation_current_only { "current" } else { "all" },
            if self.show_history_buttons { "visible" } else { "hidden" },
            self.group_counts,
            self.tab_size,
            self.link_preview,
            self.index_excerpt,
            self.smooth_scroll,
            self.rich_edit,
            self.edit_split,
            self.split,
            self.type_markdown,
            self.formula_edit,
            self.export_toc,
            self.reading_format,
            self.new_note_properties,
            json_quote(&self.property_template),
            self.stamp_modified,
            self.cjk_emphasis,
            self.text_rendering,
            self.other_formats,
            self.close_to_tray,
            self.check_updates,
        );
        if let Some(roots) = &self.library_roots {
            out.push_str(&format!("library_roots={}\n", serde_json::json!(roots)));
        }
        if let Some(w) = self.library_width {
            out.push_str(&format!("library_width={w}\n"));
        }
        for p in &self.search_exclude {
            out.push_str("search_exclude=");
            out.push_str(p);
            out.push('\n');
        }
        for p in &self.ai_libraries {
            out.push_str("ai_libraries=");
            out.push_str(p);
            out.push('\n');
        }
        out
    }
}

#[derive(Default)]
pub struct SettingsImport {
    pub settings: GateSettings,
    pub mapped_count: usize,
    pub unknown_keys: Vec<String>,
    pub dropped_paths: Vec<String>,
    pub unmapped_notes: Vec<String>,
    pub any_source: bool,
}

pub fn import_settings(
    session_val: Option<&Value>,
    desktop_val: Option<&Value>,
    text_rendering_val: Option<&Value>,
    surviving_roots: &[PathBuf],
) -> SettingsImport {
    let mut out = SettingsImport::default();
    let s = &mut out.settings;
    let mut unknown = BTreeSet::new();

    if let Some(obj) = session_val.and_then(|v| v.get("settings")).and_then(Value::as_object) {
        out.any_source = true;
        apply_session_settings(obj, s, &mut out.mapped_count, &mut unknown, &mut out.unmapped_notes, &mut out.dropped_paths);
    }

    if let Some(obj) = desktop_val.and_then(Value::as_object) {
        out.any_source = true;
        for (k, v) in obj {
            match k.as_str() {
                "closeToTray" => {
                    s.close_to_tray = v.as_bool() == Some(true);
                    out.mapped_count += 1;
                }
                "otherFormats" => {
                    s.other_formats = v.as_bool() == Some(true);
                    out.mapped_count += 1;
                }
                "checkUpdates" => {
                    s.check_updates = v.as_bool() == Some(true);
                    out.mapped_count += 1;
                }
                _ => {
                    unknown.insert(format!("desktop-settings.{k}"));
                }
            }
        }
    }

    if let Some(obj) = text_rendering_val.and_then(Value::as_object) {
        out.any_source = true;
        if let Some(mode) = obj.get("mode").and_then(Value::as_str) {
            s.text_rendering = match mode.trim() {
                "grayscale" => "grayscale".into(),
                "subpixel" => "subpixel".into(),
                _ => "auto".into(),
            };
            out.mapped_count += 1;
        }
        if obj.get("scale").is_some_and(|v| !v.is_null()) {
            out.unmapped_notes.push("text-rendering.scale (machine display DPI cache)".into());
        }
        for k in obj.keys() {
            if !matches!(k.as_str(), "mode" | "scale") {
                unknown.insert(format!("text-rendering.{k}"));
            }
        }
    }

    if !surviving_roots.is_empty() {
        let mut seen = Vec::new();
        let mut list = Vec::new();
        for p in surviving_roots {
            let plain = strip_verbatim_prefix(&p.to_string_lossy());
            let key = excluded_key(&plain);
            if !seen.contains(&key) {
                seen.push(key);
                list.push((PathBuf::from(plain), false));
            }
        }
        s.library_roots = Some(list);
    }

    out.unknown_keys = unknown.into_iter().collect();
    out
}

fn apply_session_settings(
    obj: &Map<String, Value>,
    s: &mut GateSettings,
    mapped: &mut usize,
    unknown: &mut BTreeSet<String>,
    unmapped_notes: &mut Vec<String>,
    dropped_paths: &mut Vec<String>,
) {
    let has_typo_v = obj.get("typographyVersion").is_some_and(|v| !v.is_null() && v != &Value::Bool(false) && v != &Value::from(0));

    let sidebar_on = obj.get("sidebar").and_then(Value::as_bool).unwrap_or(true);
    let lib_side = match obj.get("librarySide").and_then(Value::as_str) {
        Some("right") => "right",
        _ => "left",
    };
    s.library_placement = if sidebar_on { lib_side.into() } else { "hidden".into() };
    if obj.contains_key("sidebar") {
        *mapped += 1;
    }
    if obj.contains_key("librarySide") {
        *mapped += 1;
    }

    let outline_on = obj.get("outline").and_then(Value::as_bool).unwrap_or(true);
    let out_side = match obj.get("outlineSide").and_then(Value::as_str) {
        Some("left") => "left",
        _ => "right",
    };
    s.outline_placement = if outline_on { out_side.into() } else { "hidden".into() };
    if obj.contains_key("outline") {
        *mapped += 1;
    }
    if obj.contains_key("outlineSide") {
        *mapped += 1;
    }

    for (k, v) in obj {
        match k.as_str() {
            "zoom" => {
                s.zoom = clamp_u16(v, ZOOM_MIN, ZOOM_MAX, 100);
                *mapped += 1;
            }
            "previewZoom" => {
                s.preview_zoom = clamp_u16(v, ZOOM_MIN, ZOOM_MAX, 100);
                *mapped += 1;
            }
            "theme" => {
                s.theme = if v.as_str() == Some("dark") { "dark" } else { "light" }.into();
                *mapped += 1;
            }
            "typeface" => {
                let raw = v.as_str().unwrap_or("yahei").trim();
                let resolved = if !has_typo_v && raw == "balanced" {
                    "serif"
                } else if raw == "literata" {
                    "serif"
                } else if matches!(
                    raw,
                    "serif" | "serif-literata" | "kai" | "balanced" | "yahei" | "classic" | "book" | "system"
                ) {
                    raw
                } else {
                    "yahei"
                };
                s.typeface = resolved.into();
                *mapped += 1;
            }
            "readingCjk" => {
                s.reading_cjk = normalize_family_name(v.as_str().unwrap_or(""));
                *mapped += 1;
            }
            "readingLatin" => {
                s.reading_latin = normalize_family_name(v.as_str().unwrap_or(""));
                *mapped += 1;
            }
            "uiFont" => {
                s.ui_font = if v.as_str() == Some("system") { "system" } else { "default" }.into();
                *mapped += 1;
            }
            "uiFamily" => {
                s.ui_family = normalize_family_name(v.as_str().unwrap_or(""));
                *mapped += 1;
            }
            "codeFont" => {
                s.code_font = match v.as_str() {
                    Some("maple") => "maple",
                    Some("system") => "system",
                    _ => "jetbrains",
                }
                .into();
                *mapped += 1;
            }
            "codeFamily" => {
                s.code_family = normalize_family_name(v.as_str().unwrap_or(""));
                *mapped += 1;
            }
            "weight" => {
                s.weight = parse_weight(v);
                *mapped += 1;
            }
            "readingStyle" => {
                s.reading_style = match v.as_str() {
                    Some("relaxed") => "relaxed",
                    Some("compact") => "compact",
                    _ => "standard",
                }
                .into();
                *mapped += 1;
            }
            "columnWidth" => {
                s.column_width = match v.as_str() {
                    Some("window") => "window",
                    Some("measure") => "measure",
                    _ => "fixed",
                }
                .into();
                *mapped += 1;
            }
            "wide" => {
                s.wide = v.as_bool() == Some(true);
                *mapped += 1;
            }
            "tableStyle" => {
                s.table_style = match v.as_str() {
                    Some("plain") => "plain",
                    Some("grid") => "grid",
                    _ => "soft",
                }
                .into();
                *mapped += 1;
            }
            "tableWidth" => {
                s.table_width = if v.as_str() == Some("full") { "full" } else { "auto" }.into();
                *mapped += 1;
            }
            "sidebar" | "librarySide" | "outline" | "outlineSide" => {}
            "sidebarWidth" => {
                if let Some(w) = parse_f64(v) {
                    s.library_width = Some(w.round().clamp(SIDEBAR_WIDTH_MIN as f64, SIDEBAR_WIDTH_MAX as f64) as u16);
                    *mapped += 1;
                }
            }
            "outlineAnchors" => {
                s.outline_anchors = match v.as_str() {
                    Some("off") => "off",
                    Some("all") => "all",
                    _ => "referenced",
                }
                .into();
                *mapped += 1;
            }
            "showBreadcrumb" => {
                s.show_breadcrumb = v.as_bool() != Some(false);
                *mapped += 1;
            }
            "navigationSize" => {
                s.navigation_size = clamp_u16(v, NAV_SIZE_MIN, NAV_SIZE_MAX, 12);
                *mapped += 1;
            }
            "navigationScope" => {
                s.navigation_current_only = v.as_str() == Some("current");
                *mapped += 1;
            }
            "showHistoryButtons" => {
                s.show_history_buttons = v.as_bool() == Some(true);
                *mapped += 1;
            }
            "groupCounts" => {
                s.group_counts = v.as_bool() == Some(true);
                *mapped += 1;
            }
            "tabSize" => {
                s.tab_size = clamp_u16(v, TAB_SIZE_MIN, TAB_SIZE_MAX, 11);
                *mapped += 1;
            }
            "linkPreview" => {
                s.link_preview = match v.as_str() {
                    Some("ctrl") => "ctrl",
                    Some("off") => "off",
                    _ => "hover",
                }
                .into();
                *mapped += 1;
            }
            "indexExcerpt" => {
                s.index_excerpt = if v.as_str() == Some("hover") { "hover" } else { "below" }.into();
                *mapped += 1;
            }
            "smoothScroll" => {
                s.smooth_scroll = match v.as_str() {
                    Some("off") => "off",
                    Some("touchpad") => "touchpad",
                    _ => "all",
                }
                .into();
                *mapped += 1;
            }
            "touchpadScroll" => {
                // Legacy pre-0.1.35 field migrated by Electron normalizeSettings.
                if v.as_str() == Some("smooth") && !obj.contains_key("smoothScroll") {
                    s.smooth_scroll = "touchpad".into();
                }
                *mapped += 1;
            }
            "richEdit" => {
                s.rich_edit = v.as_bool() != Some(false);
                *mapped += 1;
            }
            "editSplit" => {
                s.edit_split = v.as_bool() == Some(true);
                *mapped += 1;
            }
            "split" => {
                s.split = clamp_u16(v, SPLIT_MIN, SPLIT_MAX, SPLIT_DEFAULT);
                *mapped += 1;
            }
            "typeMarkdown" => {
                s.type_markdown = v.as_bool() != Some(false);
                *mapped += 1;
            }
            "exportToc" => {
                s.export_toc = v.as_bool() != Some(false);
                *mapped += 1;
            }
            "readingFormat" => {
                s.reading_format = v.as_bool() == Some(true);
                *mapped += 1;
            }
            "newNoteProperties" => {
                s.new_note_properties = v.as_bool() == Some(true);
                *mapped += 1;
            }
            "propertyTemplate" => {
                if let Some(raw) = v.as_str() {
                    s.property_template = normalize_property_template(raw);
                    *mapped += 1;
                }
            }
            "stampModified" => {
                s.stamp_modified = v.as_bool() == Some(true);
                *mapped += 1;
            }
            "cjkEmphasis" => {
                s.cjk_emphasis = v.as_bool() == Some(true);
                *mapped += 1;
            }
            "searchExclude" => {
                let (kept, dropped) = filter_existing_dirs(v);
                s.search_exclude = kept;
                for p in dropped {
                    dropped_paths.push(format!("searchExclude: {p}"));
                }
                *mapped += 1;
            }
            "aiLibraries" => {
                let (kept, dropped) = filter_existing_dirs(v);
                s.ai_libraries = kept;
                for p in dropped {
                    dropped_paths.push(format!("aiLibraries: {p}"));
                }
                *mapped += 1;
            }
            // Handled in session migration or consumed as Electron schema markers:
            "tabGroups" | "typographyVersion" => {}
            "aiTarget" => {
                unmapped_notes.push("settings.aiTarget (legacy Electron field, dropped)".into());
            }
            "language" => {
                if let Some(lang) = v.as_str()
                    && lang != "auto"
                {
                    unmapped_notes.push(format!("settings.language={lang} (gate UI is fixed Chinese)"));
                }
            }
            other => {
                unknown.insert(format!("settings.{other}"));
            }
        }
    }
    if s.typeface == "system" && s.reading_cjk.is_empty() {
        s.typeface = "yahei".into();
    }
    if s.ui_font == "system" && s.ui_family.is_empty() {
        s.ui_font = "default".into();
    }
    if s.code_font == "system" && s.code_family.is_empty() {
        s.code_font = "jetbrains".into();
    }
}

fn filter_existing_dirs(v: &Value) -> (Vec<String>, Vec<String>) {
    let raw: Vec<String> = v
        .as_array()
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default();
    let normalized = normalize_excluded(&raw);
    let mut kept = Vec::new();
    let mut dropped = Vec::new();
    for p in normalized {
        if Path::new(&p).is_dir() {
            kept.push(p);
        } else {
            dropped.push(p);
        }
    }
    (kept, dropped)
}

fn parse_f64(v: &Value) -> Option<f64> {
    match v {
        Value::Number(n) => n.as_f64().filter(|f| f.is_finite()),
        Value::String(s) => s.trim().parse::<f64>().ok().filter(|f| f.is_finite()),
        _ => None,
    }
}

fn clamp_u16(v: &Value, min: u16, max: u16, fallback: u16) -> u16 {
    match parse_f64(v) {
        Some(n) if n != 0.0 => n.clamp(min as f64, max as f64).round() as u16,
        _ => fallback,
    }
}

fn parse_weight(v: &Value) -> String {
    if v.as_str() == Some("auto") {
        return "auto".into();
    }
    let num = match v {
        Value::Number(n) => n.as_u64().and_then(|u| u16::try_from(u).ok()),
        Value::String(s) => s.trim().parse::<u16>().ok(),
        _ => None,
    };
    match num {
        Some(600) => "550".into(),
        Some(n) if [300, 350, 400, 450, 500, 550].contains(&n) => n.to_string(),
        _ => "auto".into(),
    }
}

fn normalize_family_name(value: &str) -> String {
    let trimmed = value.trim();
    let len = trimmed.chars().count();
    if (1..=100).contains(&len)
        && !trimmed
            .chars()
            .any(|c| matches!(c, '"' | '\'' | '\\' | ';' | '{' | '}' | '<' | '>' | '(' | ')' | '\r' | '\n'))
    {
        trimmed.to_string()
    } else {
        String::new()
    }
}

fn normalize_property_template(raw: &str) -> String {
    let normalized = if raw.contains('\r') {
        raw.replace("\r\n", "\n").replace('\r', "\n")
    } else {
        raw.to_string()
    };
    let mut utf16 = 0usize;
    let mut end = 0usize;
    for (idx, ch) in normalized.char_indices() {
        let units = ch.len_utf16();
        if utf16 + units > PROPERTY_TEMPLATE_MAX_UTF16 {
            break;
        }
        utf16 += units;
        end = idx + ch.len_utf8();
    }
    normalized[..end].to_string()
}
