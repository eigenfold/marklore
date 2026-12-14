// Modified by Longbridge for gpui-fast.
//! Resolves explicit `FontFallbacks` against the app's in-memory custom font
//! collection before falling back to system fonts.

use anyhow::Result;
use gpui::FontFallbacks;
use gpui_util::ResultExt;
use windows::{
    Win32::Graphics::DirectWrite::{
        DWRITE_FONT_STRETCH_NORMAL, DWRITE_FONT_STYLE_NORMAL, DWRITE_FONT_WEIGHT_NORMAL,
        DWRITE_UNICODE_RANGE, IDWriteFactory5, IDWriteFontCollection, IDWriteFontCollection1,
        IDWriteFontFallback, IDWriteFontFallbackBuilder, IDWriteFontSet,
    },
    core::{HSTRING, Interface},
};

fn add_family_mapping(
    builder: &IDWriteFontFallbackBuilder,
    family_name: &HSTRING,
    font_set: &IDWriteFontSet,
    custom_collection: Option<&IDWriteFontCollection>,
    unicode_ranges: &mut Vec<DWRITE_UNICODE_RANGE>,
) -> Result<bool> {
    let Some(fonts) = (unsafe {
        font_set
            .GetMatchingFonts(
                family_name,
                DWRITE_FONT_WEIGHT_NORMAL,
                DWRITE_FONT_STRETCH_NORMAL,
                DWRITE_FONT_STYLE_NORMAL,
            )
            .log_err()
    }) else {
        return Ok(false);
    };
    let Ok(font_face) = (unsafe { fonts.GetFontFaceReference(0) }) else {
        return Ok(false);
    };
    let font = unsafe { font_face.CreateFontFace()? };
    let mut count = 0;
    unsafe { font.GetUnicodeRanges(None, &mut count).ok() };
    if count == 0 {
        return Ok(false);
    }
    unicode_ranges.clear();
    unicode_ranges.resize_with(count as usize, DWRITE_UNICODE_RANGE::default);
    let Some(_) = (unsafe {
        font.GetUnicodeRanges(Some(unicode_ranges), &mut count)
            .log_err()
    }) else {
        return Ok(false);
    };
    unsafe {
        builder.AddMapping(
            unicode_ranges,
            &[family_name.as_ptr()],
            custom_collection,
            None,
            None,
            1.0,
        )?;
    }
    Ok(true)
}

pub(crate) fn generate_font_fallbacks(
    fallbacks: &FontFallbacks,
    factory: &IDWriteFactory5,
    system_font_collection: &IDWriteFontCollection1,
    custom_font_collection: &IDWriteFontCollection1,
) -> Result<Option<IDWriteFontFallback>> {
    let fallback_list = fallbacks.fallback_list();
    if fallback_list.is_empty() {
        return Ok(None);
    }
    unsafe {
        let builder = factory.CreateFontFallbackBuilder()?;
        let custom_set = custom_font_collection.GetFontSet()?;
        let custom_base: IDWriteFontCollection = custom_font_collection.cast()?;
        let system_set = system_font_collection.GetFontSet()?;
        let mut unicode_ranges = Vec::new();
        for family_name in fallback_list {
            let family_name = HSTRING::from(family_name);
            if add_family_mapping(
                &builder,
                &family_name,
                &custom_set,
                Some(&custom_base),
                &mut unicode_ranges,
            )? {
                continue;
            }
            let _ = add_family_mapping(
                &builder,
                &family_name,
                &system_set,
                None,
                &mut unicode_ranges,
            )?;
        }
        let system_fallbacks = factory.GetSystemFontFallback()?;
        builder.AddMappings(&system_fallbacks)?;
        Ok(Some(builder.CreateFontFallback()?))
    }
}
