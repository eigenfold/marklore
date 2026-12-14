#[cfg(test)]
mod suite {
    use super::super::*;

    #[test]
    fn family_selection_follows_typeface_without_bundled_cjk() {
        use Family::*;
        let selected = |typeface, built_in_cjk| {
            let opts = ExportOptions { typeface, built_in_cjk, ..Default::default() };
            [SerifLatin, Mono].into_iter()
                .filter(|family| family.selected(&opts)).collect::<Vec<_>>()
        };
        assert_eq!(selected(ExportTypeface::Balanced, true), [Mono]);
        assert_eq!(selected(ExportTypeface::Balanced, false), [Mono]);
        assert_eq!(selected(ExportTypeface::Serif, true), [SerifLatin, Mono]);
        assert_eq!(selected(ExportTypeface::Serif, false), [SerifLatin, Mono]);
        assert_eq!(selected(ExportTypeface::SerifLiterata, true), [SerifLatin, Mono]);
        for system in [ExportTypeface::Yahei, ExportTypeface::Kai, ExportTypeface::Classic, ExportTypeface::Book, ExportTypeface::System] {
            assert_eq!(selected(system, false), [Mono]);
        }
    }

    #[test]
    fn css_embeds_only_intersecting_bundled_woff2_slices() {
        let opts = ExportOptions {
            typeface: ExportTypeface::Serif, built_in_cjk: true, wght: 450, bold_weight: 600, heading_weight: 575,
            ..Default::default()
        };
        let latin = font_css(&opts, &BTreeSet::from(['A']), &BTreeSet::new());
        assert_eq!(latin.matches("data:font/woff2;base64,d09GMg").count(), 4);
        assert!(latin.contains("font-style:italic"));
        assert!(latin.contains("size-adjust:104%"));
        assert!(!latin.contains("Marklore Serif SC"));

        assert!(font_css(&opts, &BTreeSet::new(), &BTreeSet::new()).is_empty());
        assert!(range_matches("U+1F300-1F30C,U+4E2D", &BTreeSet::from([0x1f30c])));
        assert!(!range_matches("U+1F300-1F30C,U+4E2D", &BTreeSet::from([0x1f30d])));
    }
}
