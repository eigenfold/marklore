//! Interface language state and compile-time English translation table.
//!
//! Chinese source text is the key: `t("保存")` returns `"保存"` in Chinese (one
//! relaxed atomic load, zero allocation) and binary-searches the sorted static
//! table compiled from `locales/en.tsv` in English (also zero allocation).
//! Missing keys fall back to the Chinese text without panicking.

use std::fmt::{self, Write as _};
use std::sync::atomic::{AtomicU8, Ordering};

include!(concat!(env!("OUT_DIR"), "/i18n_en.rs"));

/// Active interface language.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(u8)]
pub enum Lang {
    #[default]
    Zh = 0,
    En = 1,
}

impl Lang {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Zh => "zh",
            Self::En => "en",
        }
    }
}

/// The active language: one for the process, or one per thread in unit tests (of the crates
/// above through the feature `lang-per-thread`), which run in parallel and must not see each
/// other's `set_lang`.
#[inline]
fn with_active_lang<R>(f: impl FnOnce(&AtomicU8) -> R) -> R {
    #[cfg(not(any(test, feature = "lang-per-thread")))]
    {
        static ACTIVE_LANG: AtomicU8 = AtomicU8::new(Lang::Zh as u8);
        f(&ACTIVE_LANG)
    }
    #[cfg(any(test, feature = "lang-per-thread"))]
    {
        thread_local! {
            static ACTIVE_LANG: AtomicU8 = const { AtomicU8::new(Lang::Zh as u8) };
        }
        ACTIVE_LANG.with(f)
    }
}

/// Returns the active interface language.
#[inline]
pub fn lang() -> Lang {
    if with_active_lang(|active| active.load(Ordering::Relaxed)) == Lang::En as u8 {
        Lang::En
    } else {
        Lang::Zh
    }
}

/// Switches the active interface language.
#[inline]
pub fn set_lang(next: Lang) {
    with_active_lang(|active| active.store(next as u8, Ordering::Relaxed));
}

/// Returns `true` when English UI is active.
#[inline]
pub fn is_en() -> bool {
    lang() == Lang::En
}

/// Parses an explicit language tag (`zh`, `zh-*`, `en`, `en-*`).
/// Returns `None` for `"auto"` or unrecognized values.
pub fn parse_lang(raw: &str) -> Option<Lang> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let low = trimmed.to_ascii_lowercase();
    if low == "zh" || low.starts_with("zh-") || low.starts_with("zh_") {
        Some(Lang::Zh)
    } else if low == "en" || low.starts_with("en-") || low.starts_with("en_") {
        Some(Lang::En)
    } else {
        None
    }
}

/// Resolves a BCP-47 / POSIX locale tag: `zh*` -> Chinese, anything else -> English.
pub fn resolve_locale_tag(tag: &str) -> Lang {
    let low = tag.trim().to_ascii_lowercase();
    if low == "zh" || low.starts_with("zh-") || low.starts_with("zh_") {
        Lang::Zh
    } else {
        Lang::En
    }
}

/// Resolves a stored language choice (`"auto" | "zh" | "en"`) against `system_locale`.
pub fn resolve_choice(choice: &str, system_locale: &str) -> Lang {
    match choice.trim().to_ascii_lowercase().as_str() {
        "zh" => Lang::Zh,
        "en" => Lang::En,
        _ => resolve_locale_tag(system_locale),
    }
}

/// Reads the optional `MARKLORE_LANG` environment override (for tests and screenshots).
pub fn env_override() -> Option<Lang> {
    std::env::var("MARKLORE_LANG").ok().and_then(|v| parse_lang(&v))
}

/// Detects the user's OS UI language tag (e.g. `"zh-CN"`, `"en-US"`).
#[cfg(windows)]
pub fn system_locale() -> String {
    const MUI_LANGUAGE_NAME: u32 = 0x08;
    const LANG_CHINESE: u16 = 0x04;

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetUserPreferredUILanguages(
            dw_flags: u32,
            pul_num_languages: *mut u32,
            pwsz_languages_buffer: *mut u16,
            pcch_languages_buffer: *mut u32,
        ) -> i32;
        fn GetUserDefaultUILanguage() -> u16;
    }

    let mut num_langs: u32 = 0;
    let mut buf_len: u32 = 0;
    // SAFETY: Standard Win32 two-call size query; null buffer is documented when buf_len == 0.
    let ok = unsafe {
        GetUserPreferredUILanguages(
            MUI_LANGUAGE_NAME,
            &mut num_langs,
            std::ptr::null_mut(),
            &mut buf_len,
        )
    };
    if ok != 0 && buf_len > 1 && buf_len <= 4096 {
        let mut buf = vec![0u16; buf_len as usize];
        // SAFETY: `buf` has length `buf_len` as reported by the previous query.
        let ok2 = unsafe {
            GetUserPreferredUILanguages(
                MUI_LANGUAGE_NAME,
                &mut num_langs,
                buf.as_mut_ptr(),
                &mut buf_len,
            )
        };
        if ok2 != 0 {
            let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
            let first = String::from_utf16_lossy(&buf[..end]);
            if !first.is_empty() {
                return first;
            }
        }
    }

    // SAFETY: `GetUserDefaultUILanguage` takes no pointers and always returns a LANGID.
    let lang_id = unsafe { GetUserDefaultUILanguage() };
    if (lang_id & 0x03FF) == LANG_CHINESE {
        "zh".to_string()
    } else {
        "en".to_string()
    }
}

/// Extracts the first language tag from `defaults read -g AppleLanguages` output.
pub fn parse_apple_languages(raw: &str) -> Option<String> {
    raw.split(['\n', ',']).find_map(|part| {
        let trimmed = part
            .trim()
            .trim_matches(|c| matches!(c, '(' | ')' | '"' | '\'' | ' ' | '\t' | '\r'));
        (!trimmed.is_empty()).then(|| trimmed.to_string())
    })
}

#[cfg(target_os = "macos")]
fn macos_apple_languages() -> Option<String> {
    let out = std::process::Command::new("/usr/bin/defaults")
        .args(["read", "-g", "AppleLanguages"])
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    parse_apple_languages(&String::from_utf8_lossy(&out.stdout))
}

/// Detects the user's OS UI language tag from POSIX locale env vars (and macOS `AppleLanguages`).
#[cfg(not(windows))]
pub fn system_locale() -> String {
    for key in ["LC_ALL", "LC_MESSAGES", "LANG"] {
        if let Ok(val) = std::env::var(key) {
            let trimmed = val.trim();
            if !trimmed.is_empty() {
                return trimmed.to_string();
            }
        }
    }
    #[cfg(target_os = "macos")]
    if let Some(lang) = macos_apple_languages() {
        return lang;
    }
    String::new()
}

/// Resolves the startup language (`MARKLORE_LANG` override, else stored choice / OS UI language).
pub fn resolve_startup_lang(choice: &str) -> Lang {
    if let Some(ov) = env_override() {
        return ov;
    }
    resolve_choice(choice, &system_locale())
}

/// Looks up the English entry for `zh` regardless of the active language.
#[inline]
pub fn lookup_en(zh: &str) -> Option<&'static str> {
    EN.binary_search_by_key(&zh, |&(k, _)| k).ok().map(|i| EN[i].1)
}

/// Allocation-free lookup: returns `zh` in Chinese, or the static English string in English
/// (falling back to `zh` if missing).
#[inline]
pub fn t(zh: &'static str) -> &'static str {
    if lang() == Lang::Zh {
        return zh;
    }
    lookup_en(zh).unwrap_or(zh)
}

/// Returns the compiled English translation table (sorted by UTF-8 key).
pub fn table() -> &'static [(&'static str, &'static str)] {
    EN
}

/// Formats a translated template with positional `{}` or indexed `{0}`, `{1}` placeholders.
pub fn format_positional(tpl: &str, args: &[&dyn fmt::Display]) -> String {
    let mut out = String::with_capacity(tpl.len() + args.len() * 8);
    let bytes = tpl.as_bytes();
    let mut i = 0;
    let mut next_arg = 0usize;
    while i < bytes.len() {
        match bytes[i] {
            b'{' => {
                if i + 1 < bytes.len() && bytes[i + 1] == b'{' {
                    out.push('{');
                    i += 2;
                    continue;
                }
                if let Some(rel_end) = tpl[i + 1..].find('}') {
                    let inner = &tpl[i + 1..i + 1 + rel_end];
                    let slot = if inner.is_empty() {
                        let idx = next_arg;
                        next_arg += 1;
                        Some(idx)
                    } else {
                        inner.parse::<usize>().ok()
                    };
                    if let Some(val) = slot.and_then(|idx| args.get(idx)) {
                        let _ = write!(out, "{val}");
                    } else {
                        out.push_str(&tpl[i..=i + 1 + rel_end]);
                    }
                    i += rel_end + 2;
                } else {
                    out.push('{');
                    i += 1;
                }
            }
            b'}' if i + 1 < bytes.len() && bytes[i + 1] == b'}' => {
                out.push('}');
                i += 2;
            }
            _ => {
                let ch = tpl[i..].chars().next().unwrap();
                out.push(ch);
                i += ch.len_utf8();
            }
        }
    }
    out
}

/// Formats a translated template with named `{key}` placeholders.
pub fn format_named(tpl: &str, args: &[(&str, &dyn fmt::Display)]) -> String {
    let mut out = String::with_capacity(tpl.len() + args.len() * 8);
    let bytes = tpl.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'{' => {
                if i + 1 < bytes.len() && bytes[i + 1] == b'{' {
                    out.push('{');
                    i += 2;
                    continue;
                }
                if let Some(rel_end) = tpl[i + 1..].find('}') {
                    let key = &tpl[i + 1..i + 1 + rel_end];
                    if let Some((_, val)) = args.iter().find(|&&(k, _)| k == key) {
                        let _ = write!(out, "{val}");
                    } else {
                        out.push_str(&tpl[i..=i + 1 + rel_end]);
                    }
                    i += rel_end + 2;
                } else {
                    out.push('{');
                    i += 1;
                }
            }
            b'}' if i + 1 < bytes.len() && bytes[i + 1] == b'}' => {
                out.push('}');
                i += 2;
            }
            _ => {
                let ch = tpl[i..].chars().next().unwrap();
                out.push(ch);
                i += ch.len_utf8();
            }
        }
    }
    out
}

/// Formats a count string with English singular/plural forms (`1 note` / `2 notes`).
/// Replaces `{n}` or `{}` in the chosen template with `n`.
pub fn t_plural(n: usize, zh: &'static str, en_one: &'static str, en_other: &'static str) -> String {
    let tpl = match lang() {
        Lang::Zh => zh,
        Lang::En => {
            if n == 1 {
                en_one
            } else {
                en_other
            }
        }
    };
    if tpl.contains("{n}") {
        format_named(tpl, &[("n", &n)])
    } else if tpl.contains("{}") {
        format_positional(tpl, &[&n])
    } else {
        tpl.to_string()
    }
}

/// Translates a template with placeholders in one allocation.
///
/// Supports named (`tf!("已下载 {ready}/{total}", ready => r, total => tot)`)
/// and positional (`tf!("保存设置失败：{}", err)`) arguments.
#[macro_export]
macro_rules! tf {
    ($key:expr $(,)?) => {
        $crate::i18n::t($key).to_string()
    };
    ($key:expr, $($name:ident => $val:expr),+ $(,)?) => {
        $crate::i18n::format_named(
            $crate::i18n::t($key),
            &[ $( (::core::stringify!($name), &$val as &dyn ::core::fmt::Display) ),+ ],
        )
    };
    ($key:expr, $($val:expr),+ $(,)?) => {
        $crate::i18n::format_positional(
            $crate::i18n::t($key),
            &[ $( &$val as &dyn ::core::fmt::Display ),+ ],
        )
    };
}

pub use crate::tf;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn table_is_sorted_and_seeded_with_electron_entries() {
        assert!(EN.len() >= 790, "expected seeded table, got {}", EN.len());
        for pair in EN.windows(2) {
            assert!(pair[0].0 < pair[1].0, "table not strictly sorted at {:?}", pair[0].0);
        }
        assert_eq!(lookup_en("界面语言"), Some("Language"));
        assert_eq!(lookup_en("跟随系统"), Some("System default"));
        assert_eq!(lookup_en("未命名.md"), Some("Untitled.md"));
        assert_eq!(lookup_en("起始页"), Some("Start"));
        assert_eq!(lookup_en("最近打开"), Some("Recent"));
        assert_eq!(lookup_en("搜索设置"), Some("Search settings"));
    }

    #[test]
    fn a_language_switch_in_one_test_thread_is_not_seen_by_another() {
        let prev = lang();
        set_lang(Lang::En);
        let other = std::thread::spawn(|| t("界面语言")).join().unwrap();
        assert_eq!((t("界面语言"), other), ("Language", "界面语言"));
        set_lang(prev);
    }

    #[test]
    fn t_switches_language_and_falls_back_on_missing_key() {
        let prev = lang();
        set_lang(Lang::Zh);
        assert_eq!(t("界面语言"), "界面语言");
        assert_eq!(t("不存在的键"), "不存在的键");

        set_lang(Lang::En);
        assert_eq!(t("界面语言"), "Language");
        assert_eq!(t("不存在的键"), "不存在的键");
        set_lang(prev);
    }

    #[test]
    fn tf_formats_named_positional_and_reordered_args() {
        let prev = lang();

        set_lang(Lang::Zh);
        assert_eq!(tf!("共 {} 篇笔记", 5), "共 5 篇笔记");
        assert_eq!(tf!("已下载 {ready}/{total}", ready => 2, total => 4), "已下载 2/4");

        set_lang(Lang::En);
        assert_eq!(tf!("共 {} 篇笔记", 5), "5 notes");
        assert_eq!(tf!("已下载 {ready}/{total}", ready => 2, total => 4), "Downloaded 2/4");
        assert_eq!(tf!("第 {} / {} 处", 2, 7), "Change 2 of 7");
        assert_eq!(format_positional("{1} before {0}", &[&"A", &"B"]), "B before A");
        assert_eq!(format_named("literal {{braces}} {x}", &[("x", &3)]), "literal {braces} 3");

        set_lang(prev);
    }

    #[test]
    fn t_plural_picks_singular_and_plural_in_english() {
        let prev = lang();

        set_lang(Lang::Zh);
        assert_eq!(t_plural(1, "共 {n} 篇笔记", "{n} note", "{n} notes"), "共 1 篇笔记");
        assert_eq!(t_plural(3, "共 {} 篇笔记", "{} note", "{} notes"), "共 3 篇笔记");

        set_lang(Lang::En);
        assert_eq!(t_plural(0, "共 {n} 篇笔记", "{n} note", "{n} notes"), "0 notes");
        assert_eq!(t_plural(1, "共 {n} 篇笔记", "{n} note", "{n} notes"), "1 note");
        assert_eq!(t_plural(2, "共 {n} 篇笔记", "{n} note", "{n} notes"), "2 notes");
        assert_eq!(t_plural(1, "共 {} 篇笔记", "{} note", "{} notes"), "1 note");
        assert_eq!(t_plural(4, "共 {} 篇笔记", "{} note", "{} notes"), "4 notes");

        set_lang(prev);
    }

    #[test]
    fn locale_resolution_matches_electron_rules() {
        assert_eq!(resolve_locale_tag("zh"), Lang::Zh);
        assert_eq!(resolve_locale_tag("zh-CN"), Lang::Zh);
        assert_eq!(resolve_locale_tag("zh_TW.UTF-8"), Lang::Zh);
        assert_eq!(resolve_locale_tag("ZH-Hant-HK"), Lang::Zh);
        assert_eq!(resolve_locale_tag("en-US"), Lang::En);
        assert_eq!(resolve_locale_tag("ja-JP"), Lang::En);
        assert_eq!(resolve_locale_tag(""), Lang::En);

        assert_eq!(resolve_choice("zh", "en-US"), Lang::Zh);
        assert_eq!(resolve_choice("en", "zh-CN"), Lang::En);
        assert_eq!(resolve_choice("auto", "zh-CN"), Lang::Zh);
        assert_eq!(resolve_choice("auto", "en-US"), Lang::En);
        assert_eq!(parse_lang("auto"), None);
        assert_eq!(parse_lang("zh-CN"), Some(Lang::Zh));
        assert_eq!(parse_lang("en"), Some(Lang::En));

        let zh_plist = "(\n    \"zh-Hans-CN\",\n    \"en-US\"\n)\n";
        assert_eq!(parse_apple_languages(zh_plist).as_deref(), Some("zh-Hans-CN"));
        assert_eq!(
            resolve_choice("auto", parse_apple_languages(zh_plist).as_deref().unwrap_or("")),
            Lang::Zh
        );
        let en_plist = "(\n    \"en-GB\",\n    \"zh-Hans-CN\"\n)\n";
        assert_eq!(parse_apple_languages(en_plist).as_deref(), Some("en-GB"));
        assert_eq!(
            resolve_choice("auto", parse_apple_languages(en_plist).as_deref().unwrap_or("")),
            Lang::En
        );
        assert_eq!(parse_apple_languages(""), None);
        assert_eq!(parse_apple_languages("(\n)\n"), None);
    }
}
