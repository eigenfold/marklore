#[cfg(test)]
pub(crate) mod suite {
    use super::super::*;

    impl InlineImageLayout {
        pub(crate) fn test_image(width: Pixels, height: Pixels) -> Self {
            Self {
                pending: None,
                loaded_key: None,
                block_ix: 0,
                visual: ImageVisual::Loading(ShapedLine::default()),
                box_w: width,
                box_h: height,
                margin_top: px(0.0),
                margin_bottom: px(0.0),
                caption: None,
            }
        }
    }

    fn test_store(target: WakeTarget, max_parsed_svgs: Option<usize>) -> ImageStore {
        ImageStore {
            owner: ImageOwner::Editor(WeakEntity::new_invalid()),
            rev: 0,
            raster_queue: RasterQueue::default(),
            outdated_rasters: HashSet::new(),
            upgrading: HashMap::new(),
            rereading: HashMap::new(),
            cache: RefCell::new(ImageCache::new(target, max_parsed_svgs, VARIANT_BUDGET_BYTES)),
            defer_svg_raster: std::cell::Cell::new(false),
            svg_raster_deferred: std::cell::Cell::new(false),
            #[cfg(feature = "shot")]
            svg_rasters: (0, 0),
        }
    }

    #[test]
    fn svg_viewbox_sets_layout_dimensions_at_one_x() {
        let renderer = SvgRenderer::new(Arc::new(()));
        let bytes = br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 200 100"><rect width="200" height="100" fill="white"/></svg>"#;
        let (content, meta) = svg_content(&renderer, bytes, true).expect("valid SVG");
        assert_eq!(meta.display_size(None, 680.0, 800.0), (200.0, 100.0));
        assert_eq!(meta.display_size(None, 100.0, 800.0), (100.0, 50.0));
        assert_eq!(meta.display_size(Some(ImageWidth::Percent(100.0)), 680.0, 800.0), (680.0, 340.0));
        assert_eq!(meta.display_size(Some(ImageWidth::Percent(100.0)), 680.0, 300.0), (420.0, 210.0));

        let DecodedImage::Svg { tree: svg, .. } = content else { panic!("expected parsed SVG") };
        let legacy = renderer.render_parsed(&svg, SvgSize::ScaleFactor(1.0)).expect("legacy raster");
        assert_eq!(legacy.size(0), size(DevicePixels(400), DevicePixels(200)));
        for width in [200, 300] {
            let pixels = size(DevicePixels(width), DevicePixels(width / 2));
            let raster = renderer.render_parsed(&svg, SvgSize::ExactSize(pixels)).expect("sized raster");
            assert_eq!(raster.size(0), pixels);
        }
    }

    #[test]
    fn drawing_bounds_snap_position_and_size_at_device_scale() {
        let bounds = Bounds { origin: point(px(10.42), px(20.3)), size: size(px(200.42), px(100.3)) };
        let scale = 1.5;
        let snapped = snap_image_bounds(bounds, scale);
        assert_eq!(snapped.origin, point(px(16.0 / scale), px(30.0 / scale)));
        assert_eq!(device_size(snapped.size, scale), size(DevicePixels(301), DevicePixels(150)));
    }

    #[test]
    fn downsampling_filters_colors_at_edges_without_a_transparent_halo() {
        let natural = size(DevicePixels(12), DevicePixels(12));
        assert!(needs_downsampling(natural, size(DevicePixels(5), DevicePixels(5))));
        assert!(!needs_downsampling(natural, size(DevicePixels(6), DevicePixels(6))));

        let frame = image::RgbaImage::from_fn(12, 12, |x, y| {
            if (x + y) % 2 == 0 {
                image::Rgba([0, 0, 255, 255])
            } else {
                image::Rgba([255, 0, 0, 0])
            }
        });
        let tiny = downsample(&RenderImage::new(vec![image::Frame::new(frame)]), 2, 2).unwrap();
        assert_eq!(tiny.size(0), size(DevicePixels(2), DevicePixels(2)));
        for pixel in tiny.as_bytes(0).unwrap().chunks_exact(4) {
            assert_eq!(&pixel[..3], &[0, 0, 255]);
            assert!((120..=135).contains(&pixel[3]));
        }
    }

    #[test]
    fn target_relative_image_resolution_and_grants() {
        let base = std::env::temp_dir().join(format!("marklore-preview-img-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let lib = base.join("lib");
        let sub = lib.join("sub");
        let assets = sub.join("assets");
        let outside = base.join("outside");
        std::fs::create_dir_all(&assets).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        let target_note = sub.join("target.md");
        let svg_path = sub.join("diagram.svg");
        let png_path = assets.join("photo.png");
        let ext_path = outside.join("ext.png");
        std::fs::write(&target_note, "# Target").unwrap();
        std::fs::write(&svg_path, "<svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"0 0 10 10\"/>").unwrap();
        std::fs::write(&png_path, [0u8; 8]).unwrap();
        std::fs::write(&ext_path, [0u8; 8]).unwrap();

        let grants = ImageGrants::default();

        let svg_local = resolve_local_for_note(&target_note, Some(&lib), "diagram.svg")
            .unwrap_or_else(|_| panic!("expected local svg"));
        assert_eq!(svg_local.note_dir.as_deref(), Some(sub.as_path()));
        let svg_info = svg_local.info(&grants).expect("svg info");
        assert!(svg_info.authorized, "relative svg in target folder must be authorized");

        let sub_local = resolve_local_for_note(&target_note, Some(&lib), "assets/photo.png")
            .unwrap_or_else(|_| panic!("expected local sub png"));
        let sub_info = sub_local.info(&grants).expect("sub png info");
        assert!(sub_info.authorized, "subfolder png under target folder must be authorized");

        let ext_local = resolve_local_for_note(&target_note, Some(&lib), "../../outside/ext.png")
            .unwrap_or_else(|_| panic!("expected local outside png"));
        let ext_info = ext_local.info(&grants).expect("outside png info");
        assert!(!ext_info.authorized, "outside-library png must require grant before authorization");

        let mut granted = ImageGrants::default();
        granted.files.insert(ext_info.path.clone());
        assert!(ext_local.info(&granted).expect("granted info").authorized);

        // A copy names the file only where the note shows it without asking.
        let url = |src: &str, grants: &ImageGrants| imggrants::shown_file_url(&target_note, Some(&lib), src, grants);
        assert_eq!(url("assets/photo.png", &grants), marklore_core::paths::file_url(&sub_info.path));
        assert!(url("assets/photo.png", &grants).is_some_and(|url| url.starts_with("file:///") && url.ends_with("/assets/photo.png")));
        assert_eq!(url("../../outside/ext.png", &grants), None);
        assert_eq!(url("../../outside/ext.png", &granted), marklore_core::paths::file_url(&ext_info.path));
        std::fs::write(sub.join("photo.avif"), [0u8; 8]).unwrap();
        for src in ["photo.avif", "missing.png", "target.md", "https://example.com/a.png", "data:image/png;base64,AAAA"] {
            assert_eq!(url(src, &grants), None, "{src}");
        }

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn an_avif_picture_is_an_unsupported_kind_and_a_broken_png_is_not() {
        let base = std::env::temp_dir().join(format!("marklore-avif-img-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&base).unwrap();
        let load = |name: &str| {
            std::fs::write(base.join(name), b"\0\0\0\x1cftypavif\0\0\0\0avifmif1miaf").unwrap();
            let local = resolve_local_for_note(&base.join("note.md"), None, name)
                .unwrap_or_else(|_| panic!("expected a local picture"));
            let (renderer, target) = (SvgRenderer::new(Arc::new(())), DecodeTarget::DeviceDim(100));
            futures_lite::future::block_on(load_local(&local, &ImageGrants::default(), renderer, target, AnimBudget::new(usize::MAX))).err().expect("no picture")
        };
        let avif = load("a.avif");
        assert!(avif.unsupported && !avif.needs_grant);
        assert_eq!(avif.reason, "不支持的图片类型");
        let png = load("a.png");
        assert!(!png.unsupported);
        assert_eq!(png.reason, "图片解码失败，请检查文件内容或同步状态。");
        let _ = std::fs::remove_dir_all(&base);
    }

    /// The rows are not drawn here, so the test asks for the images as a row does.
    #[cfg(feature = "shot")]
    #[test]
    fn images_changed_on_disk_are_loaded_again_and_the_others_are_kept() {
        use crate::watch::{Action, Batch, Change};
        let base = marklore_core::paths::canonical_temp_dir()
            .join(format!("marklore-changed-img-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let lib = base.join("lib");
        std::fs::create_dir_all(&lib).unwrap();
        let write = |name: &str, width: u32| {
            let svg = format!(
                r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 {width} 20"><rect width="{width}" height="20" fill="red"/></svg>"#
            );
            std::fs::write(lib.join(name), svg).unwrap();
        };
        write("new.svg", 40);
        write("same.svg", 40);
        write("gone.svg", 40);
        let note = lib.join("note.md");
        std::fs::write(&note, "![](new.svg)\n\n![](same.svg)\n\n![](gone.svg)\n").unwrap();
        std::fs::write(lib.join("other.md"), "other\n").unwrap();

        let mut cx = gpui::TestAppContext::single();
        let shell = crate::showcase::tests::headless_shell(
            &mut cx,
            base.join("settings.json"),
            Some(vec![lib.clone()]),
            false,
        );
        shell.update(&mut cx, |s, w, cx| s.open_paths(vec![note.clone()], w, cx)).unwrap();
        cx.run_until_parked();
        let store = shell.update(&mut cx, |s, _, cx| s.editor().unwrap().read(cx).images.clone()).unwrap();
        let sources: Vec<Arc<LocalImage>> = ["new.svg", "same.svg", "gone.svg"]
            .into_iter()
            .map(|name| {
                let local = resolve_local_for_note(&note, Some(&lib), name);
                Arc::new(local.unwrap_or_else(|_| panic!("a local image")))
            })
            .collect();
        let ask = |cx: &mut gpui::TestAppContext| {
            store.update(cx, |s, cx| {
                for (row, source) in sources.iter().enumerate() {
                    s.request_load(
                        ImageKey::Local(source.clone()),
                        LoadSource::Local(source.clone()),
                        row,
                        DecodeTarget::DeviceDim(MAX_GPU_TEXTURE_DIM),
                        cx,
                    );
                }
            });
        };
        // What is known of each image, with the width it is laid out with.
        let look = |cx: &mut gpui::TestAppContext| -> Vec<(&'static str, f32)> {
            store.update(cx, |s, _| {
                let c = s.cache.borrow();
                sources
                    .iter()
                    .map(|source| match c.entries.get(&ImageKey::Local(source.clone())) {
                        Some(Entry::Loaded { image: ImageContent::Svg { natural, .. }, .. }) => {
                            ("loaded", f32::from(natural.width))
                        }
                        Some(Entry::Evicted { meta: ImageMeta::Svg(natural, _) }) => {
                            ("unloaded", f32::from(natural.width))
                        }
                        Some(Entry::Failed { .. }) => ("failed", 0.0),
                        _ => ("other", 0.0),
                    })
                    .collect()
            })
        };
        let report = |cx: &mut gpui::TestAppContext, changes: &[(&str, Action)], rescan: bool| {
            let changes =
                changes.iter().map(|&(name, action)| Change { path: lib.join(name), action }).collect();
            let batch = Batch { changes, rescan, ..Batch::default() };
            shell.update(cx, |s, w, cx| s.on_disk_batch(batch, w, cx)).unwrap();
        };

        ask(&mut cx);
        cx.run_until_parked();
        assert_eq!(look(&mut cx), [("loaded", 40.0); 3]);

        // One file is replaced while its picture is being drawn, one is deleted.
        let changed = ImageKey::Local(sources[0].clone());
        store.update(&mut cx, |s, cx| {
            let source = LoadSource::Local(sources[0].clone());
            assert!(s.svg_bitmap(&changed, (80, 40), 0, &source, cx).is_none());
        });
        write("new.svg", 60);
        std::fs::remove_file(lib.join("gone.svg")).unwrap();
        ask(&mut cx);
        report(&mut cx, &[("new.svg", Action::Modified), ("gone.svg", Action::Removed)], false);
        assert_eq!(look(&mut cx), [("loaded", 40.0); 3], "the pictures stay until the files are read");
        cx.run_until_parked();
        assert_eq!(look(&mut cx), [("loaded", 60.0), ("loaded", 40.0), ("loaded", 40.0)]);
        store.update(&mut cx, |s, _| {
            let (mut c, pic) = (s.cache.borrow_mut(), VariantPicture::Svg(changed.clone()));
            assert!(c.bitmaps.exact(&pic, &(80, 27)).is_some(), "the new picture can be shown at once");
            assert!(c.bitmaps.exact(&pic, &(80, 40)).is_none(), "no bitmap of the old file is left");
        });
        cx.executor().advance_clock(REREAD_PAUSE);
        cx.run_until_parked();
        assert_eq!(look(&mut cx), [("loaded", 60.0), ("loaded", 40.0), ("failed", 0.0)]);

        // A file written in two steps, and one that was only touched.
        let kept = ImageKey::Local(sources[1].clone());
        let bitmap = |cx: &mut gpui::TestAppContext| {
            store.update(cx, |s, cx| s.svg_bitmap(&kept, (80, 40), 1, &LoadSource::Local(sources[1].clone()), cx))
        };
        assert!(bitmap(&mut cx).is_none());
        cx.run_until_parked();
        let drawn = bitmap(&mut cx).expect("a drawn picture").id;
        ask(&mut cx);
        std::fs::write(lib.join("new.svg"), "").unwrap();
        report(&mut cx, &[("new.svg", Action::Modified), ("same.svg", Action::Modified)], false);
        cx.run_until_parked();
        assert_eq!(look(&mut cx)[..2], [("loaded", 60.0), ("loaded", 40.0)]);
        assert!(bitmap(&mut cx).is_some_and(|image| image.id == drawn));
        write("new.svg", 60);
        cx.executor().advance_clock(REREAD_PAUSE);
        cx.run_until_parked();
        assert_eq!(look(&mut cx)[0], ("loaded", 60.0));

        // Another picture of the same size is drawn before it is shown.
        let svg = std::fs::read_to_string(lib.join("same.svg")).unwrap();
        std::fs::write(lib.join("same.svg"), svg.replace("red", "blue")).unwrap();
        ask(&mut cx);
        report(&mut cx, &[("same.svg", Action::Modified)], false);
        assert!(bitmap(&mut cx).is_some_and(|image| image.id == drawn));
        cx.run_until_parked();
        assert!(bitmap(&mut cx).is_some_and(|image| image.id != drawn));

        // The note is in the background when the deleted file comes back.
        shell.update(&mut cx, |s, w, cx| s.open_paths(vec![lib.join("other.md")], w, cx)).unwrap();
        cx.run_until_parked();
        write("gone.svg", 50);
        report(&mut cx, &[("gone.svg", Action::Added)], false);
        cx.run_until_parked();
        ask(&mut cx);
        cx.run_until_parked();
        assert_eq!(look(&mut cx), [("loaded", 60.0), ("loaded", 40.0), ("loaded", 50.0)]);

        // Changes were lost: every local image is looked at again.
        write("new.svg", 70);
        report(&mut cx, &[], true);
        cx.run_until_parked();
        ask(&mut cx);
        cx.run_until_parked();
        assert_eq!(look(&mut cx), [("loaded", 70.0), ("loaded", 40.0), ("loaded", 50.0)]);

        let _ = std::fs::remove_dir_all(&base);
    }

    /// The rows are not drawn here, so the test asks for the image as a row does.
    #[cfg(feature = "shot")]
    #[test]
    fn an_image_of_a_replaced_note_does_not_reach_the_note_in_its_tab() {
        let base = marklore_core::paths::canonical_temp_dir()
            .join(format!("marklore-replaced-img-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let lib = base.join("lib");
        std::fs::create_dir_all(&lib).unwrap();
        let svg = r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 40 20"><rect width="40" height="20" fill="red"/></svg>"#;
        std::fs::write(lib.join("a.svg"), svg).unwrap();
        let (note, other) = (lib.join("note.md"), lib.join("other.md"));
        std::fs::write(&note, "![](a.svg)\n").unwrap();
        std::fs::write(&other, "other\n").unwrap();

        let mut cx = gpui::TestAppContext::single();
        let shell = crate::showcase::tests::headless_shell(
            &mut cx,
            base.join("settings.json"),
            Some(vec![lib.clone()]),
            false,
        );
        let mut settings = crate::settings::current();
        settings.open_in_current_tab = true;
        crate::settings::set(settings);
        shell.update(&mut cx, |s, w, cx| s.open_paths(vec![note.clone()], w, cx)).unwrap();
        cx.run_until_parked();
        let old = shell.update(&mut cx, |s, _, cx| s.editor().unwrap().read(cx).images.clone()).unwrap();
        let local = resolve_local_for_note(&note, Some(&lib), "a.svg");
        let source = Arc::new(local.unwrap_or_else(|_| panic!("a local image")));
        old.update(&mut cx, |s, cx| {
            let target = DecodeTarget::DeviceDim(MAX_GPU_TEXTURE_DIM);
            s.request_load(ImageKey::Local(source.clone()), LoadSource::Local(source.clone()), 0, target, cx);
            assert!(s.has_pending_loads());
        });
        shell.update(&mut cx, |s, w, cx| s.open_paths(vec![other.clone()], w, cx)).unwrap();
        cx.run_until_parked();
        old.update(&mut cx, |s, _| assert!(!s.has_pending_loads()));
        shell
            .update(&mut cx, |s, _, cx| {
                assert_eq!(s.tabs.len(), 1);
                let ed = s.editor().unwrap().read(cx);
                assert_eq!(ed.note_text(), "other\n");
                assert_ne!(ed.images.entity_id(), old.entity_id());
                assert_eq!(ed.images.read(cx).stats(), (0, 0, 0, 0, 0));
            })
            .unwrap();

        let mut settings = crate::settings::current();
        settings.open_in_current_tab = false;
        crate::settings::set(settings);
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn an_image_read_again_is_replaced_only_by_another_picture() {
        let renderer = SvgRenderer::new(Arc::new(()));
        let picture = |width: u32, height: u32, shade: u8, delay: u32| {
            let pixels = image::RgbaImage::from_pixel(width, height, image::Rgba([shade, shade, shade, 255]));
            let delay = image::Delay::from_numer_denom_ms(delay, 1);
            Arc::new(RenderImage::new(vec![image::Frame::from_parts(pixels, 0, 0, delay)]))
        };
        let meta = |nat_w, nat_h| ImageMeta::Raster { nat_w, nat_h, density: 1.0 };
        let old = picture(8, 4, 10, 100);
        let again = |new: Arc<RenderImage>, nat: ImageMeta, sizes| {
            let new = (DecodedImage::Raster(new), nat, MAX_GPU_TEXTURE_DIM);
            let read = reread(Some(old.as_ref()), None, meta(8, 4), new, sizes, &renderer)?;
            Some(read.bitmaps.into_iter().map(|(size, _)| size).collect::<Vec<_>>())
        };
        assert_eq!(again(picture(8, 4, 10, 100), meta(8, 4), vec![(3, 2)]), None);
        assert_eq!(again(picture(8, 4, 20, 100), meta(8, 4), vec![(3, 2)]), Some(vec![(3, 2)]));
        assert_eq!(again(picture(8, 4, 10, 200), meta(8, 4), vec![]), Some(vec![]));
        // Of another size: a bitmap to show until the right one is drawn.
        assert_eq!(again(picture(40, 40, 10, 100), meta(40, 40), vec![]), Some(vec![(8, 8)]));
        assert_eq!(again(picture(6, 6, 10, 100), meta(6, 6), vec![]), Some(vec![]));
    }

    #[test]
    fn preview_store_bounds_parsed_svgs_lru_and_drops_expired_notes() {
        let renderer = SvgRenderer::new(Arc::new(()));
        let svg_bytes = br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 10 10"><rect width="10" height="10" fill="red"/></svg>"#;
        let mut store = test_store(WakeTarget::Preview, Some(2));

        let insert_svg = |store: &mut ImageStore, id: u64, owner_key: &str| {
            let (image, meta) = svg_content(&renderer, svg_bytes, false).expect("valid SVG");
            let DecodedImage::Svg { tree, natural } = image else { unreachable!() };
            let key = ImageKey::DataHash(id);
            {
                let mut c = store.cache.borrow_mut();
                c.clock += 1;
                let last_used = c.clock;
                c.entries.insert(
                    key.clone(),
                    Entry::Loaded {
                        image: ImageContent::Svg { tree, natural },
                        meta,
                        bytes: 0,
                        last_used,
                        painted_frame: 0,
                        retained_frame: 0,
                        decoded_max_dim: 0,
                    },
                );
                c.active_preview_key = Some(owner_key.to_string());
                c.record_preview_owner(&key);
                c.evict_over_budget_with(Some(&key), &store.raster_queue, |_| {});
            }
            key
        };

        let rev_a = "live|/tmp/note_a.md|1|0|160|0";
        let rev_b = "live|/tmp/note_b.md|1|0|160|0";
        let rev_c = "live|/tmp/note_c.md|1|0|160|0";

        let k1 = insert_svg(&mut store, 1, rev_a);
        let k2 = insert_svg(&mut store, 2, rev_b);
        store.cache.borrow_mut().active_preview_key = Some(rev_a.to_string());
        store.touch_in_block(&k1, 0);
        let k3 = insert_svg(&mut store, 3, rev_c);

        assert_eq!(store.parsed_svg_count(), 2);
        assert!(matches!(store.peek(&k1), ImageLookup::Loaded(_, _)));
        assert!(matches!(store.peek(&k2), ImageLookup::Unloaded(Some(_))));
        assert!(matches!(store.peek(&k3), ImageLookup::Loaded(_, _)));

        // Re-load k2 shared with rev_b and rev_c, then expire rev_a.
        let (img2, meta2) = svg_content(&renderer, svg_bytes, false).expect("valid SVG");
        let DecodedImage::Svg { tree: tree2, natural: natural2 } = img2 else { unreachable!() };
        {
            let mut c = store.cache.borrow_mut();
            c.clock += 1;
            let lu2 = c.clock;
            c.entries.insert(
                k2.clone(),
                Entry::Loaded {
                    image: ImageContent::Svg { tree: tree2, natural: natural2 },
                    meta: meta2,
                    bytes: 0,
                    last_used: lu2,
                    painted_frame: 0,
                    retained_frame: 0,
                    decoded_max_dim: 0,
                },
            );
            c.active_preview_key = Some(rev_c.to_string());
            c.record_preview_owner(&k2);
        }

        let mut active = HashSet::new();
        active.insert(rev_b.to_string());
        active.insert(rev_c.to_string());
        store.sync_preview_owners_with(Some(rev_c), &active, |_| {});

        assert!(matches!(store.peek(&k1), ImageLookup::Unloaded(None)));
        assert!(matches!(store.peek(&k2), ImageLookup::Loaded(_, _)));
        assert!(matches!(store.peek(&k3), ImageLookup::Loaded(_, _)));
    }

    #[test]
    fn preview_store_releases_stale_revision_images_for_same_note_path() {
        let renderer = SvgRenderer::new(Arc::new(()));
        let svg_bytes = br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 10 10"><rect width="10" height="10" fill="red"/></svg>"#;
        let mut store = test_store(WakeTarget::Preview, Some(4));

        // Two revisions of the SAME note path carry distinct PreviewBundle keys.
        let rev1 = "live|/tmp/same.md|1|0|160|0";
        let rev2 = "live|/tmp/same.md|2|0|160|0";

        let frame = image::RgbaImage::from_fn(16, 16, |_, _| image::Rgba([220, 40, 40, 255]));
        let raster_old = Arc::new(RenderImage::new(vec![image::Frame::new(frame.clone())]));
        let raster_shared = Arc::new(RenderImage::new(vec![image::Frame::new(frame)]));
        let k_old = ImageKey::DataHash(1001);
        let k_shared = ImageKey::DataHash(1002);
        let k_svg_old = ImageKey::DataHash(1003);
        let (svg_img, svg_meta) = svg_content(&renderer, svg_bytes, false).expect("svg");
        let DecodedImage::Svg { tree: svg_tree, natural: svg_nat } = svg_img else { unreachable!() };

        {
            let mut c = store.cache.borrow_mut();
            let b_old = estimate_render_bytes(&raster_old);
            let b_shared = estimate_render_bytes(&raster_shared);
            c.entries.insert(
                k_old.clone(),
                Entry::Loaded {
                    image: ImageContent::Raster(raster_old),
                    meta: ImageMeta::Raster { nat_w: 16, nat_h: 16, density: 1.0 },
                    bytes: b_old,
                    last_used: 1,
                    painted_frame: 1,
                    retained_frame: 1,
                    decoded_max_dim: 16,
                },
            );
            c.entries.insert(
                k_shared.clone(),
                Entry::Loaded {
                    image: ImageContent::Raster(raster_shared),
                    meta: ImageMeta::Raster { nat_w: 16, nat_h: 16, density: 1.0 },
                    bytes: b_shared,
                    last_used: 2,
                    painted_frame: 1,
                    retained_frame: 1,
                    decoded_max_dim: 16,
                },
            );
            c.entries.insert(
                k_svg_old.clone(),
                Entry::Loaded {
                    image: ImageContent::Svg { tree: svg_tree, natural: svg_nat },
                    meta: svg_meta,
                    bytes: 0,
                    last_used: 3,
                    painted_frame: 1,
                    retained_frame: 1,
                    decoded_max_dim: 0,
                },
            );
            c.set_static_bytes(b_old + b_shared);
            c.active_preview_key = Some(rev1.to_string());
            c.record_preview_owner(&k_old);
            c.record_preview_owner(&k_shared);
            c.record_preview_owner(&k_svg_old);
            c.active_preview_key = Some(rev2.to_string());
            c.record_preview_owner(&k_shared);
        }

        // Dropping rev1 while rev2 of the same note path stays active releases rev1-only images
        // (and their decoded bytes) while keeping images owned by rev2.
        let mut dropped = 0usize;
        let active = HashSet::from([rev2.to_string()]);
        store.sync_preview_owners_with(Some(rev2), &active, |_| dropped += 1);

        assert_eq!(dropped, 1);
        assert!(matches!(store.peek(&k_old), ImageLookup::Unloaded(None)));
        assert!(matches!(store.peek(&k_svg_old), ImageLookup::Unloaded(None)));
        assert!(matches!(store.peek(&k_shared), ImageLookup::Loaded(_, _)));
        assert_eq!(store.cache.borrow().decoded_bytes(), 16 * 16 * 4);

        // Replacing rev2 with rev3 (before rev3 renders) releases rev2's image too so rev3 reloads fresh.
        let rev3 = "live|/tmp/same.md|3|0|160|0";
        store.sync_preview_owners_with(Some(rev3), &HashSet::from([rev3.to_string()]), |_| dropped += 1);
        assert_eq!(dropped, 2);
        assert!(matches!(store.peek(&k_shared), ImageLookup::Unloaded(None)));
        assert_eq!(store.cache.borrow().decoded_bytes(), 0);
    }

    #[test]
    fn evicted_svg_keeps_bitmap_until_its_file_changes_and_reparses_only_when_size_missing() {
        let renderer = SvgRenderer::new(Arc::new(()));
        let svg_bytes = br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 10 10"><rect width="10" height="10" fill="red"/></svg>"#;
        let mut store = test_store(WakeTarget::Preview, Some(2));

        let rev = "live|/tmp/icons.md|1|0|160|0";
        let insert_svg = |store: &mut ImageStore, id: u64, with_bitmap: bool| {
            let (image, meta) = svg_content(&renderer, svg_bytes, false).expect("valid SVG");
            let key = ImageKey::DataHash(id);
            let mut c = store.cache.borrow_mut();
            let DecodedImage::Svg { tree, natural } = image else { unreachable!() };
            if with_bitmap {
                let bmp = renderer
                    .render_parsed(&tree, SvgSize::ExactSize(size(DevicePixels(32), DevicePixels(32))))
                    .expect("bitmap");
                c.bitmaps.insert(VariantPicture::Svg(key.clone()), (32, 32), bmp, 32 * 32 * 4);
            }
            c.clock += 1;
            let last_used = c.clock;
            c.entries.insert(
                key.clone(),
                Entry::Loaded {
                    image: ImageContent::Svg { tree, natural },
                    meta,
                    bytes: 0,
                    last_used,
                    painted_frame: 0,
                    retained_frame: 0,
                    decoded_max_dim: 0,
                },
            );
            c.active_preview_key = Some(rev.to_string());
            c.record_preview_owner(&key);
            c.evict_over_budget_with(Some(&key), &store.raster_queue, |_| {});
            key
        };

        // k1 has no bitmap yet, k2 has a (32, 32) bitmap; inserting k3 must prefer evicting k2.
        let k1 = insert_svg(&mut store, 1, false);
        let k2 = insert_svg(&mut store, 2, true);
        let k3 = insert_svg(&mut store, 3, false);

        assert_eq!(store.parsed_svg_count(), 2);
        {
            let c = store.cache.borrow();
            assert!(matches!(c.entries.get(&k1), Some(Entry::Loaded { .. })));
            assert!(matches!(c.entries.get(&k2), Some(Entry::Evicted { .. })));
            assert!(matches!(c.entries.get(&k3), Some(Entry::Loaded { .. })));
            assert!(c.bitmaps.has_picture(&VariantPicture::Svg(k2.clone())));
        }
        assert!(matches!(store.peek(&k2), ImageLookup::Loaded(PaintSource::Svg(_), _)));

        assert!(matches!(store.resolve_svg_bitmap(&k2, (32, 32), 0), SvgBitmapAction::Hit(_)));
        assert!(matches!(
            store.resolve_svg_bitmap(&k2, (64, 64), 0),
            SvgBitmapAction::Reparse { stand_in: Some(_) }
        ));

        // The reparse reads the same bytes: the bitmap stays. Changed bytes drop it and its failed sizes.
        let pic2 = VariantPicture::Svg(k2.clone());
        let prior = {
            let mut c = store.cache.borrow_mut();
            let Some(&Entry::Evicted { meta: prior }) = c.entries.get(&k2) else { panic!("evicted") };
            c.failed_variants.insert((pic2.clone(), (64, 64)));
            prior
        };
        let (_, same) = svg_content(&renderer, svg_bytes, false).expect("valid SVG");
        {
            let mut c = store.cache.borrow_mut();
            ImageStore::forget_changed_svg_in(&mut c, &k2, Some(prior), Some(same), |_| {});
            assert!(c.bitmaps.has_picture(&pic2) && c.failed_variants.contains(&(pic2.clone(), (64, 64))));
        }
        let blue = String::from_utf8_lossy(svg_bytes).replace("red", "blue");
        let (_, changed) = svg_content(&renderer, blue.as_bytes(), false).expect("valid SVG");
        {
            let mut c = store.cache.borrow_mut();
            ImageStore::forget_changed_svg_in(&mut c, &k2, Some(prior), Some(changed), |_| {});
            assert!(!c.bitmaps.has_picture(&pic2) && c.failed_variants.is_empty());
        }

        store.sync_preview_owners_with(None, &HashSet::new(), |_| {});
        assert!(matches!(store.peek(&k2), ImageLookup::Unloaded(None)));
        assert!(!store.cache.borrow().bitmaps.has_picture(&VariantPicture::Svg(k2)));
    }

    #[test]
    fn failed_svg_reparse_drops_cached_bitmaps_and_failed_sizes() {
        let renderer = SvgRenderer::new(Arc::new(()));
        let red = br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 10 10"><rect width="10" height="10" fill="red"/></svg>"#;
        let blue = br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 10 10"><rect width="10" height="10" fill="blue"/></svg>"#;
        let mut store = test_store(WakeTarget::Preview, Some(2));

        let key = ImageKey::DataHash(7);
        let pic = VariantPicture::Svg(key.clone());
        let (red_img, red_meta) = svg_content(&renderer, red, false).expect("valid SVG");
        let bmp = renderer
            .render_parsed(
                match &red_img {
                    DecodedImage::Svg { tree, .. } => tree,
                    _ => unreachable!(),
                },
                SvgSize::ExactSize(size(DevicePixels(32), DevicePixels(32))),
            )
            .expect("bitmap");
        {
            let mut c = store.cache.borrow_mut();
            c.bitmaps.insert(pic.clone(), (32, 32), bmp, 32 * 32 * 4);
            c.failed_variants.insert((pic.clone(), (64, 64)));
            c.entries.insert(key.clone(), Entry::Evicted { meta: red_meta });

            c.entries.insert(
                key.clone(),
                Entry::Loading {
                    waiters: HashSet::from([0]),
                    meta: Some(red_meta),
                    _task: Task::ready(()),
                },
            );
        }
        store.apply_load(key.clone(), Err(LoadFailure::from("unreadable".to_string())), |_| {});
        assert!(matches!(store.peek(&key), ImageLookup::Failed(_)));
        {
            let mut c = store.cache.borrow_mut();
            assert!(!c.bitmaps.has_picture(&pic));
            assert!(c.failed_variants.is_empty());

            c.entries.remove(&key);
            c.entries.insert(
                key.clone(),
                Entry::Loading {
                    waiters: HashSet::from([0]),
                    meta: None,
                    _task: Task::ready(()),
                },
            );
        }
        let (blue_img, blue_meta) = svg_content(&renderer, blue, false).expect("valid SVG");
        store.apply_load(key.clone(), Ok((blue_img, blue_meta, 0)), |_| {});
        assert!(matches!(
            store.resolve_svg_bitmap(&key, (32, 32), 0),
            SvgBitmapAction::Rasterize { stand_in: None, .. }
        ));
    }

    #[test]
    fn bounded_decode_preserves_natural_meta_and_release_bitmaps_frees_memory() {
        let renderer = SvgRenderer::new(Arc::new(()));
        let large = image::RgbaImage::from_fn(2400, 1200, |x, y| {
            image::Rgba([(x % 255) as u8, (y % 255) as u8, 64, 255])
        });
        let mut png_bytes = Vec::new();
        image::DynamicImage::ImageRgba8(large)
            .write_to(&mut std::io::Cursor::new(&mut png_bytes), image::ImageFormat::Png)
            .unwrap();

        let (content, meta, decoded_max_dim) = futures_lite::future::block_on(decode_local_raster(
            renderer,
            png_bytes,
            DecodeTarget::DeviceDim(640),
            DECODED_BUDGET_BYTES,
        ))
        .expect("decode");
        assert_eq!(decoded_max_dim, 640);
        match (&content, meta) {
            (DecodedImage::Raster(img), ImageMeta::Raster { nat_w, nat_h, density }) => {
                assert_eq!((nat_w, nat_h), (2400, 1200));
                assert_eq!(density, 1.0);
                assert_eq!(img.size(0), size(DevicePixels(640), DevicePixels(320)));
            }
            _ => panic!("expected raster"),
        }
        assert_eq!(meta.display_size(None, 1200.0, 900.0), (1200.0, 600.0));

        let mut store = test_store(WakeTarget::Main, MAIN_PARSED_SVG_CAP);
        let key = ImageKey::DataHash(99);
        store.cache.borrow_mut().entries.insert(
            key.clone(),
            Entry::Loading {
                waiters: HashSet::new(),
                meta: None,
                _task: Task::ready(()),
            },
        );
        store.apply_load(key.clone(), Ok((content, meta, decoded_max_dim)), |_| {});
        assert_eq!(store.cache.borrow().decoded_bytes(), 640 * 320 * 4);
        assert!(matches!(
            store.peek(&key),
            ImageLookup::Loaded(PaintSource::Raster, _)
        ));

        // Simulate releasing bitmaps when switching tab away (without App via direct field release).
        {
            let mut c = store.cache.borrow_mut();
            if let Some(Entry::Loaded { image: ImageContent::Raster(..), meta, .. }) = c.entries.get_mut(&key) {
                let m = *meta;
                *c.entries.get_mut(&key).unwrap() = Entry::Evicted { meta: m };
                c.set_static_bytes(0);
            }
        }
        assert!(matches!(store.peek(&key), ImageLookup::Unloaded(Some(m)) if m.display_size(None, 1200.0, 900.0) == (1200.0, 600.0)));
    }

    #[test]
    fn onscreen_svgs_and_variants_exceed_cap_without_thrash_and_evict_when_offscreen() {
        let renderer = SvgRenderer::new(Arc::new(()));
        let svg_bytes = br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 10 10"><rect width="10" height="10" fill="red"/></svg>"#;
        let mut store = test_store(WakeTarget::Main, Some(2));

        store.begin_paint_frame(1);
        for id in 1..=4u64 {
            let key = ImageKey::DataHash(id);
            let (image, meta) = svg_content(&renderer, svg_bytes, false).expect("valid SVG");
            store.cache.borrow_mut().entries.insert(
                key.clone(),
                Entry::Loading {
                    waiters: HashSet::from([id as usize]),
                    meta: None,
                    _task: Task::ready(()),
                },
            );
            store.apply_load(key.clone(), Ok((image, meta, 0)), |_| {});
            store.touch_in_block(&key, id as usize);
        }
        let dropped = store.finish_paint_frame(1, Some(1..5));
        assert!(dropped.is_empty());
        assert_eq!(store.parsed_svg_count(), 4);
        assert_eq!(store.thrash_count(), 0);

        // Next frame still keeps all 4 (within 2 frames). Scroll away to block 10..12.
        store.begin_paint_frame(2);
        let _ = store.finish_paint_frame(1, Some(10..12));
        assert_eq!(store.parsed_svg_count(), 4);

        // Frame after that: blocks 1..4 have been off-screen for 2 frames -> trimmed to cap 2.
        store.begin_paint_frame(2);
        let _ = store.finish_paint_frame(1, Some(10..12));
        assert_eq!(store.parsed_svg_count(), 2);
        assert_eq!(store.thrash_count(), 0);
    }

    #[test]
    fn target_decode_max_dim_follows_displayed_device_size_for_portrait_and_unsized() {
        // Portrait 1000x3000 displayed unsized in col=800, vh=1000 -> disp=(200, 600).
        // At scale=2.0, displayed device size is (400, 1200); max_dim must follow height (1200), not width (400).
        let portrait = DecodeTarget::Display {
            explicit_width: None,
            col_w: 800.0,
            viewport_h: 1000.0,
            scale: 2.0,
        };
        assert_eq!(target_decode_max_dim(1000, 3000, 1.0, portrait), 1200);

        // Large display > GPU limit clamps cleanly at MAX_GPU_TEXTURE_DIM (4096).
        let huge = DecodeTarget::Display {
            explicit_width: Some(ImageWidth::Percent(100.0)),
            col_w: 1600.0,
            viewport_h: 1000.0,
            scale: 3.5,
        };
        assert_eq!(target_decode_max_dim(6000, 4000, 1.0, huge), MAX_GPU_TEXTURE_DIM);
    }

    #[test]
    fn raster_upgrade_monotonic_when_display_grows() {
        let renderer = SvgRenderer::new(Arc::new(()));
        let large = image::RgbaImage::from_fn(2400, 1200, |x, y| {
            image::Rgba([(x % 255) as u8, (y % 255) as u8, 96, 255])
        });
        let mut png_bytes = Vec::new();
        image::DynamicImage::ImageRgba8(large)
            .write_to(&mut std::io::Cursor::new(&mut png_bytes), image::ImageFormat::Png)
            .unwrap();

        let (c1, m1, d1) = futures_lite::future::block_on(decode_local_raster(
            renderer.clone(),
            png_bytes.clone(),
            DecodeTarget::DeviceDim(640),
            DECODED_BUDGET_BYTES,
        ))
        .expect("decode 640");
        assert_eq!(d1, 640);
        let mut store = test_store(WakeTarget::Main, MAIN_PARSED_SVG_CAP);
        let key = ImageKey::DataHash(777);
        store.cache.borrow_mut().entries.insert(
            key.clone(),
            Entry::Loading {
                waiters: HashSet::from([1]),
                meta: None,
                _task: Task::ready(()),
            },
        );
        store.apply_load(key.clone(), Ok((c1, m1, d1)), |_| {});

        // Grow displayed size to 1600x800: wants 1600 > 640.
        let (want_w, want_h, want_max) = raster_want_dims(size(DevicePixels(1600), DevicePixels(800)), 2400, 1200);
        assert_eq!((want_w, want_h, want_max), (1600, 800, 1600));
        let up = futures_lite::future::block_on(decode_local_raster(
            renderer.clone(),
            png_bytes.clone(),
            DecodeTarget::DeviceDim(want_max),
            DECODED_BUDGET_BYTES,
        ))
        .map_err(Into::into);
        assert!(store.apply_upgrade(&key, true, up, |_| {}));
        match store.cache.borrow().entries.get(&key) {
            Some(Entry::Loaded { image: ImageContent::Raster(img), decoded_max_dim, .. }) => {
                assert_eq!(*decoded_max_dim, 1600);
                assert_eq!(img.size(0), size(DevicePixels(1600), DevicePixels(800)));
            }
            _ => panic!("expected upgraded raster"),
        }

        // Monotonic: smaller target never downgrades.
        let down = futures_lite::future::block_on(decode_local_raster(
            renderer,
            png_bytes,
            DecodeTarget::DeviceDim(400),
            DECODED_BUDGET_BYTES,
        ))
        .map_err(Into::into);
        assert!(!store.apply_upgrade(&key, true, down, |_| {}));
        match store.cache.borrow().entries.get(&key) {
            Some(Entry::Loaded { decoded_max_dim, .. }) => assert_eq!(*decoded_max_dim, 1600),
            _ => panic!("expected raster"),
        }
    }

    #[test]
    fn evicted_entry_rerequested_after_screen_change_is_not_thrash() {
        let store = test_store(WakeTarget::Main, Some(1));
        store.begin_paint_frame(10);
        {
            let mut c = store.cache.borrow_mut();
            let frames = c.bitmaps.frames();
            c.evictions.record(&ImageKey::DataHash(1), frames);
            // Same frame / same screen: re-requesting an evicted entry is thrash.
            c.note_entry_miss(&ImageKey::DataHash(1), "test");
            assert_eq!(c.evictions.repeated(), 1);

            c.evictions.record(&ImageKey::DataHash(2), frames);
        }
        // Advancing frame + screen_sig (prepaint on next scroll frame) clears same-screen epoch -> not thrash.
        store.begin_paint_frame(20);
        {
            let mut c = store.cache.borrow_mut();
            c.note_entry_miss(&ImageKey::DataHash(2), "test");
            assert_eq!(c.evictions.repeated(), 1);
        }
    }

    pub(crate) fn make_test_gif(width: u16, height: u16, frames: &[(u16, u8)], netscape_loop: Option<u16>) -> Vec<u8> {
        let mut out = Vec::new();
        out.extend_from_slice(b"GIF89a");
        out.extend_from_slice(&width.to_le_bytes());
        out.extend_from_slice(&height.to_le_bytes());
        out.push(0x80); // 2-entry GCT
        out.push(0);
        out.push(0);
        out.extend_from_slice(&[0, 0, 0, 255, 255, 255]);
        if let Some(loop_count) = netscape_loop {
            out.extend_from_slice(&[0x21, 0xFF, 11]);
            out.extend_from_slice(b"NETSCAPE2.0");
            out.extend_from_slice(&[3, 1]);
            out.extend_from_slice(&loop_count.to_le_bytes());
            out.push(0);
        }
        // LZW minimal uncompressed stream for `width * height` pixels of color `color_ix`:
        // For LZW min_code_size=2, clear=4, end=5. Emit [4, color_ix..., 5] in chunks of <= 126 symbols.
        for &(delay_cs, color_ix) in frames {
            out.extend_from_slice(&[0x21, 0xF9, 4, 0]);
            out.extend_from_slice(&delay_cs.to_le_bytes());
            out.extend_from_slice(&[0, 0]);
            out.push(0x2C);
            out.extend_from_slice(&0u16.to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes());
            out.extend_from_slice(&width.to_le_bytes());
            out.extend_from_slice(&height.to_le_bytes());
            out.push(0);
            out.push(2); // LZW min code size = 2 (3-bit codes)
            let mut bits = 0u32;
            let mut nbits = 0u8;
            let mut bytes = Vec::new();
            let mut push_code = |code: u8, bytes: &mut Vec<u8>| {
                bits |= (code as u32) << nbits;
                nbits += 3;
                while nbits >= 8 {
                    bytes.push((bits & 0xFF) as u8);
                    bits >>= 8;
                    nbits -= 8;
                }
            };
            let total_px = (width as usize) * (height as usize);
            push_code(4, &mut bytes);
            let mut run = 0usize;
            for _ in 0..total_px {
                if run >= 2 {
                    push_code(4, &mut bytes);
                    run = 0;
                }
                push_code(color_ix & 1, &mut bytes);
                run += 1;
            }
            push_code(5, &mut bytes);
            if nbits > 0 {
                bytes.push(bits as u8);
            }
            for chunk in bytes.chunks(255) {
                out.push(chunk.len() as u8);
                out.extend_from_slice(chunk);
            }
            out.push(0);
        }
        out.push(0x3B);
        out
    }

    #[test]
    fn parse_gif_repeat_handles_infinite_finite_and_absent() {
        let inf = make_test_gif(2, 2, &[(10, 0)], Some(0));
        assert_eq!(crate::imgdecode::parse_gif_repeat(&inf), gpui::ImageRepeat::Infinite);

        let finite = make_test_gif(2, 2, &[(10, 0)], Some(3));
        assert_eq!(crate::imgdecode::parse_gif_repeat(&finite), gpui::ImageRepeat::Finite(4));

        let once = make_test_gif(2, 2, &[(10, 0)], None);
        assert_eq!(crate::imgdecode::parse_gif_repeat(&once), gpui::ImageRepeat::Finite(1));
    }

    #[test]
    fn gif_delay_normalization_and_frame_schedule() {
        use std::time::Duration;
        assert_eq!(gpui::normalize_gif_delay(Duration::from_millis(0)), Duration::from_millis(100));
        assert_eq!(gpui::normalize_gif_delay(Duration::from_millis(10)), Duration::from_millis(100));
        assert_eq!(gpui::normalize_gif_delay(Duration::from_millis(11)), Duration::from_millis(11));
        assert_eq!(gpui::normalize_gif_delay(Duration::from_millis(20)), Duration::from_millis(20));

        let delays = [Duration::from_millis(100), Duration::from_millis(200), Duration::from_millis(50)];
        assert_eq!(
            gpui::image_frame_at(&delays, gpui::ImageRepeat::Infinite, Duration::from_millis(0)),
            (0, Some(Duration::from_millis(100)))
        );
        assert_eq!(
            gpui::image_frame_at(&delays, gpui::ImageRepeat::Infinite, Duration::from_millis(100)),
            (1, Some(Duration::from_millis(200)))
        );
        assert_eq!(
            gpui::image_frame_at(&delays, gpui::ImageRepeat::Infinite, Duration::from_millis(350)),
            (0, Some(Duration::from_millis(100)))
        );
        assert_eq!(
            gpui::image_frame_at(&delays, gpui::ImageRepeat::Finite(1), Duration::from_millis(300)),
            (2, None)
        );
        assert_eq!(
            gpui::image_frame_at(&delays, gpui::ImageRepeat::Finite(2), Duration::from_millis(350)),
            (0, Some(Duration::from_millis(100)))
        );
        assert_eq!(
            gpui::image_frame_at(&delays, gpui::ImageRepeat::Finite(2), Duration::from_millis(650)),
            (2, None)
        );
        assert_eq!(
            gpui::image_frame_at(&delays[..1], gpui::ImageRepeat::Infinite, Duration::from_millis(50)),
            (0, None)
        );
    }

    #[test]
    fn gif_decode_normalizes_delays_and_streams_over_budget() {
        let renderer = SvgRenderer::new(Arc::new(()));
        let gif3 = make_test_gif(4, 4, &[(0, 0), (1, 1), (5, 0)], Some(0));
        let (content, meta, _) = futures_lite::future::block_on(decode_local_raster(
            renderer.clone(),
            gif3,
            DecodeTarget::DeviceDim(MAX_GPU_TEXTURE_DIM),
            DECODED_BUDGET_BYTES,
        ))
        .expect("decode 3-frame gif");
        assert_eq!(meta.display_size(None, 680.0, 800.0), (4.0, 4.0));
        match content {
            DecodedImage::Animated(gif) => {
                assert_eq!(gif.timeline.len(), 3);
                assert_eq!(gif.repeat, gpui::ImageRepeat::Infinite);
                assert_eq!(
                    [
                        gif.timeline.frame_delay(0),
                        gif.timeline.frame_delay(1),
                        gif.timeline.frame_delay(2),
                    ],
                    [
                        std::time::Duration::from_millis(100),
                        std::time::Duration::from_millis(100),
                        std::time::Duration::from_millis(50),
                    ]
                );
            }
            _ => panic!("expected animated gif"),
        }

        // 60 frames of 640x360 = 55,296,000 B > DECODED_BUDGET_BYTES (16 MiB):
        // streams frame-by-frame instead of truncating to frame 0.
        let frames60: Vec<(u16, u8)> = (0..60).map(|i| (10, (i & 1) as u8)).collect();
        let gif60 = make_compact_solid_gif(640, 360, &frames60, Some(0), 0, b's');
        let raw_len = gif60.len();
        let (content, _, _) = futures_lite::future::block_on(decode_local_raster(
            renderer,
            gif60,
            DecodeTarget::DeviceDim(MAX_GPU_TEXTURE_DIM),
            DECODED_BUDGET_BYTES,
        ))
        .expect("decode 60-frame gif");
        match content {
            DecodedImage::Animated(gif) => {
                assert_eq!(gif.timeline.len(), 60);
                let budget = AnimBudget::new(DECODED_BUDGET_BYTES);
                let stream = gif.into_stream(budget);
                assert_eq!(
                    stream.reported_bytes(),
                    raw_len + 60 * std::mem::size_of::<std::time::Duration>() + 640 * 360 * 4
                );
                assert_eq!(stream.working_bytes(), 0, "no placement, no canvas");
                assert!(stream.reported_bytes() <= DECODED_BUDGET_BYTES);
            }
            _ => panic!("expected streaming animated gif"),
        }
    }

    #[test]
    fn apply_load_keeps_both_animated_gifs_playing_within_budget() {
        let renderer = SvgRenderer::new(Arc::new(()));
        // 12 frames of 640x360 = 11,059,200 B (< 16 MiB each, > 16 MiB combined).
        let frames12: Vec<(u16, u8)> = (0..12).map(|i| (10, (i & 1) as u8)).collect();
        let gif12 = make_test_gif(640, 360, &frames12, Some(0));
        let res1 = futures_lite::future::block_on(decode_local_raster(
            renderer.clone(),
            gif12.clone(),
            DecodeTarget::DeviceDim(MAX_GPU_TEXTURE_DIM),
            DECODED_BUDGET_BYTES,
        ))
        .expect("gif1");
        let res2 = futures_lite::future::block_on(decode_local_raster(
            renderer,
            gif12,
            DecodeTarget::DeviceDim(MAX_GPU_TEXTURE_DIM),
            DECODED_BUDGET_BYTES,
        ))
        .expect("gif2");

        let mut store = test_store(WakeTarget::Main, MAIN_PARSED_SVG_CAP);
        store.begin_paint_frame(1);
        let k1 = ImageKey::DataHash(101);
        let k2 = ImageKey::DataHash(102);
        for (k, r) in [(&k1, res1), (&k2, res2)] {
            store.cache.borrow_mut().entries.insert(
                k.clone(),
                Entry::Loading {
                    waiters: HashSet::from([0]),
                    meta: None,
                    _task: Task::ready(()),
                },
            );
            store.apply_load(k.clone(), Ok(r), |_| {});
        }
        assert!(store.cache.borrow().decoded_bytes() <= DECODED_BUDGET_BYTES);
        for k in [&k1, &k2] {
            let cache = store.cache.borrow();
            let Some(Entry::Loaded { image: ImageContent::Animated(stream), .. }) =
                cache.entries.get(k) else { panic!("expected animated image") };
            check_later_frame(stream, 1, 640, 360);
        }
    }

    #[test]
    fn a_data_uri_is_decoded_by_its_load_not_at_layout() {
        let renderer = SvgRenderer::new(Arc::new(()));
        let load = |src: &str| {
            futures_lite::future::block_on(load_data(src, &renderer, DecodeTarget::DeviceDim(MAX_GPU_TEXTURE_DIM), AnimBudget::new(DECODED_BUDGET_BYTES)))
        };
        for (src, reason) in [
            ("data:image/png;base64,QUJD*A==", "图片解码失败，请检查文件内容或同步状态。"), // i18n-key
            ("data:image/svg+xml;base64,*A==", "无效的 SVG data URI"), // i18n-key
            ("data:text/plain,a", "不支持的图片类型"), // i18n-key
        ] {
            let src: Arc<str> = src.into();
            let Some((key, source)) = data_source(&src) else { panic!("{src}") };
            assert!(matches!(&source, LoadSource::Data(held) if Arc::ptr_eq(held, &src)));
            let again: Arc<str> = Arc::from(&*src);
            assert_eq!(data_source(&again).map(|(key, _)| key), Some(key), "{src}");
            assert_eq!(load(&src).err().as_deref(), Some(marklore_core::i18n::t(reason)), "{src}");
        }
        assert!(data_source(&Arc::from("pics/a.png")).is_none());
        let svg = "data:image/svg+xml,%3Csvg xmlns='http://www.w3.org/2000/svg' width='4' height='2'/%3E";
        assert!(matches!(load(svg), Ok((DecodedImage::Svg { .. }, _, 0))));
    }

    /// A PNG with the header of a picture but not its pixels.
    fn png_header(width: u32, height: u32, depth: u8, color: u8) -> Vec<u8> {
        let mut header = [width.to_be_bytes(), height.to_be_bytes()].concat();
        header.extend_from_slice(&[depth, color, 0, 0, 0]);
        let mut out = b"\x89PNG\r\n\x1a\n".to_vec();
        for (kind, data) in [(b"IHDR", header.as_slice()), (b"IDAT", &[0][..]), (b"IEND", &[][..])] {
            let mut crc = flate2::Crc::new();
            crc.update(kind);
            crc.update(data);
            out.extend_from_slice(&(data.len() as u32).to_be_bytes());
            out.extend_from_slice(kind);
            out.extend_from_slice(data);
            out.extend_from_slice(&crc.sum().to_be_bytes());
        }
        out
    }

    #[test]
    fn a_picture_over_the_pixel_budget_is_refused_by_its_header() {
        let problem = |bytes| {
            let renderer = SvgRenderer::new(Arc::new(()));
            futures_lite::future::block_on(decode_local_raster(renderer, bytes, DecodeTarget::DeviceDim(MAX_GPU_TEXTURE_DIM), DECODED_BUDGET_BYTES)).err()
        };
        let too_many = marklore_core::i18n::t("图片像素太多，无法显示");
        assert_eq!(problem(png_header(16_384, 8_193, 1, 0)).as_deref(), Some(too_many));
        // Fewer pixels, of eight bytes each.
        assert_eq!(problem(png_header(10_000, 10_000, 16, 6)).as_deref(), Some(too_many));
        // Within the budget its pixels are read, and missed.
        let damaged = marklore_core::i18n::t("图片解码失败，请检查文件内容或同步状态。");
        assert_eq!(problem(png_header(16_384, 8_192, 1, 0)).as_deref(), Some(damaged));
    }

    #[test]
    fn only_the_shown_frame_of_an_animated_webp_is_decoded() {
        // 1x1 pixel, a red frame and a blue one.
        let webp: &[u8] = &[
            82, 73, 70, 70, 192, 0, 0, 0, 87, 69, 66, 80, 86, 80, 56, 88, 10, 0, 0, 0, 2, 0, 0, 0, 0,
            0, 0, 0, 0, 0, 65, 78, 73, 77, 6, 0, 0, 0, 255, 255, 255, 255, 0, 0, 65, 78, 77, 70, 72, 0,
            0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 100, 0, 0, 2, 86, 80, 56, 32, 48, 0, 0, 0, 208,
            1, 0, 157, 1, 42, 1, 0, 1, 0, 2, 0, 52, 37, 160, 2, 116, 186, 1, 248, 0, 3, 176, 0, 254,
            240, 196, 11, 255, 32, 185, 97, 117, 200, 215, 255, 32, 63, 228, 7, 252, 128, 255, 248,
            242, 0, 0, 0, 65, 78, 77, 70, 68, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 100, 0, 0,
            0, 86, 80, 56, 32, 44, 0, 0, 0, 148, 1, 0, 157, 1, 42, 1, 0, 1, 0, 0, 0, 52, 37, 160, 2,
            116, 186, 0, 3, 152, 0, 254, 249, 147, 111, 255, 144, 31, 255, 144, 31, 255, 144, 31, 255,
            32, 63, 226, 23, 123, 32, 48, 0,
        ];
        let (content, meta, _) = futures_lite::future::block_on(decode_local_raster(
            SvgRenderer::new(Arc::new(())),
            webp.to_vec(),
            DecodeTarget::DeviceDim(MAX_GPU_TEXTURE_DIM),
            DECODED_BUDGET_BYTES,
        ))
        .expect("animated webp");
        assert_eq!(meta.display_size(None, 680.0, 800.0), (1.0, 1.0));
        let DecodedImage::Raster(img) = content else { panic!("expected a still picture") };
        assert_eq!(img.frame_count(), 1);
        let bgra = img.as_bytes(0).expect("pixels");
        assert!(bgra[2] > bgra[0], "{bgra:?}");
    }

    fn make_raw_gif(width: u16, height: u16, body: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        out.extend_from_slice(b"GIF89a");
        out.extend_from_slice(&width.to_le_bytes());
        out.extend_from_slice(&height.to_le_bytes());
        out.push(0x80); // 2-entry GCT
        out.push(0);
        out.push(0);
        out.extend_from_slice(&[0, 0, 0, 255, 255, 255]);
        out.extend_from_slice(body);
        out
    }

    #[test]
    fn gif_hostile_65535_and_20000x50_rejected_without_oom_or_hang() {
        let renderer = SvgRenderer::new(Arc::new(()));

        // 65535x65535 header would attempt ~16 GiB without decoder limits.
        let t0 = std::time::Instant::now();
        let hostile_huge = make_raw_gif(u16::MAX, u16::MAX, &[0x2C, 0, 0, 0, 0, 1, 0, 1, 0, 0, 2, 2, 0x4C, 0x01, 0, 0x3B]);
        let res = futures_lite::future::block_on(decode_local_raster(
            renderer.clone(),
            hostile_huge,
            DecodeTarget::DeviceDim(MAX_GPU_TEXTURE_DIM),
            DECODED_BUDGET_BYTES,
        ));
        assert!(res.is_err(), "65535x65535 GIF must be rejected");
        assert!(t0.elapsed() < std::time::Duration::from_secs(2));

        // 20000x50 two-frame GIF exceeds MAX_GPU_TEXTURE_DIM (4096) even though 2 frames are 8 MB.
        let t1 = std::time::Instant::now();
        let two_frames = make_test_gif(1, 1, &[(10, 0), (10, 1)], Some(0));
        let mut hostile_wide = make_raw_gif(20000, 50, &two_frames[19..]);
        hostile_wide[10] = 0x80;
        let res_wide = futures_lite::future::block_on(decode_local_raster(
            renderer,
            hostile_wide,
            DecodeTarget::DeviceDim(MAX_GPU_TEXTURE_DIM),
            DECODED_BUDGET_BYTES,
        ));
        assert!(res_wide.is_err(), "20000x50 GIF over texture limit must be rejected");
        assert!(t1.elapsed() < std::time::Duration::from_secs(2));
    }

    #[test]
    fn gif_frame_zero_over_budget_is_rejected() {
        let renderer = SvgRenderer::new(Arc::new(()));
        // 64x64 frame 0 = 16,384 B > tiny 4,096 B budget.
        let gif = make_test_gif(64, 64, &[(10, 1)], None);
        let res = futures_lite::future::block_on(decode_local_raster(
            renderer,
            gif,
            DecodeTarget::DeviceDim(MAX_GPU_TEXTURE_DIM),
            4096,
        ));
        assert!(res.is_err(), "frame 0 exceeding decoded budget must be rejected");
    }

    #[test]
    fn gif_many_frames_are_not_capped_at_512() {
        let renderer = SvgRenderer::new(Arc::new(()));
        let frames: Vec<(u16, u8)> = (0..700).map(|i| (5, (i & 1) as u8)).collect();
        let gif = make_test_gif(1, 1, &frames, Some(0));
        let (content, _, _) = futures_lite::future::block_on(decode_local_raster(
            renderer,
            gif,
            DecodeTarget::DeviceDim(MAX_GPU_TEXTURE_DIM),
            DECODED_BUDGET_BYTES,
        ))
        .expect("1x1 700-frame gif should decode without hitting old 512-frame cap");
        match content {
            DecodedImage::Animated(gif) => {
                assert_eq!(gif.timeline.len(), 700);
                assert_eq!(gif.repeat, gpui::ImageRepeat::Infinite);
                check_later_frame(&gif.into_stream(AnimBudget::new(DECODED_BUDGET_BYTES)), 699, 1, 1);
            }
            _ => panic!("expected streaming animated gif"),
        }
    }

    #[test]
    fn gif_truncated_frame_zero_fails_cleanly() {
        let renderer = SvgRenderer::new(Arc::new(()));
        // Truncated frame 0 must fail cleanly instead of panicking.
        let trunc0 = make_raw_gif(4, 4, &[0x2C, 0, 0, 0, 0, 4, 0, 4, 0, 0, 2, 2, 0xFF]);
        assert!(
            futures_lite::future::block_on(decode_local_raster(
                renderer,
                trunc0,
                DecodeTarget::DeviceDim(MAX_GPU_TEXTURE_DIM),
                DECODED_BUDGET_BYTES,
            ))
            .is_err()
        );
    }

    #[cfg(feature = "shot")]
    #[test]
    fn gif_broken_middle_frame_holds_last_good_frame() {
        use std::time::Duration;

        // Build a 3-frame 2x2 GIF and truncate/corrupt frame 3's LZW stream.
        let full3 = make_test_gif(2, 2, &[(10, 0), (10, 1), (10, 0)], Some(0));
        let mut trunc3 = full3[..full3.len() - 4].to_vec();
        if let Some(last) = trunc3.last_mut() {
            *last ^= 0xFF;
        }
        let mut cx = gpui::TestAppContext::single();
        let store = cx.update(|cx| ImageStore::new(WeakEntity::new_invalid(), cx));
        let stream = load_gif_into_store(&mut cx, &store, 2050, trunc3);
        TEST_GIF_PAINTS.with(|cell| *cell.borrow_mut() = vec![make_gif_paint(&store, 2050)]);
        let window = cx.add_window(|_, _| GifPaintTestView { visible: true });
        gpui::AnyWindowHandle::from(window).update(&mut cx, |_, w, cx| w.draw(cx).clear(cx)).unwrap();
        drain_anim_tasks(&mut cx);

        // t=100ms: advances to frame 1, prefetches broken frame 2 and stops.
        cx.executor().advance_clock(Duration::from_millis(100));
        drain_anim_tasks(&mut cx);
        assert_eq!(stream.current_frame_index(), 1);
        assert_eq!(stream.repeat(), gpui::ImageRepeat::Finite(1));
        let (_, frames_shown, next_delay, timer_armed) = window
            .update(&mut cx, |_, w, cx| w.image_animation_debug_state(cx))
            .unwrap();
        assert_eq!((frames_shown.as_slice(), next_delay, timer_armed), (&[1][..], None, false));

        // Advancing further holds frame 1 forever.
        cx.executor().advance_clock(Duration::from_millis(500));
        drain_anim_tasks(&mut cx);
        assert_eq!(stream.current_frame_index(), 1);
        let (_, frames_shown, next_delay, timer_armed) = window
            .update(&mut cx, |_, w, cx| w.image_animation_debug_state(cx))
            .unwrap();
        assert_eq!((frames_shown.as_slice(), next_delay, timer_armed), (&[1][..], None, false));
        TEST_GIF_PAINTS.with(|cell| cell.borrow_mut().clear());
    }

    #[test]
    fn gif_multiframe_downsamples_like_stills() {
        let renderer = SvgRenderer::new(Arc::new(()));
        let gif = make_test_gif(400, 100, &[(10, 0), (10, 1)], Some(0));
        let (content, meta, decoded_max_dim) = futures_lite::future::block_on(decode_local_raster(
            renderer,
            gif,
            DecodeTarget::DeviceDim(100),
            DECODED_BUDGET_BYTES,
        ))
        .expect("multiframe downsample");
        assert_eq!(meta.display_size(None, 680.0, 800.0), (400.0, 100.0));
        assert_eq!(decoded_max_dim, 100);
        match content {
            DecodedImage::Animated(gif) => {
                assert_eq!((gif.out_w, gif.out_h), (100, 25));
                assert_eq!(gif.frame0.size(0), size(DevicePixels(100), DevicePixels(25)));
                assert_eq!(gif.timeline.len(), 2);
                check_later_frame(&gif.into_stream(AnimBudget::new(DECODED_BUDGET_BYTES)), 1, 100, 25);
            }
            _ => panic!("expected downsampled animated gif"),
        }
    }

    #[test]
    fn dynamic_texture_version_wraps_without_setting_anim_flag() {
        for (input, expected) in [
            (0x7FFF_FFFE, 0x7FFF_FFFF),
            (0x7FFF_FFFF, 1),
            (0x8000_0000, 1),
            (u32::MAX, 1),
        ] {
            let next = gpui::next_dynamic_texture_version(input);
            assert_eq!(next, expected);
            assert!(!gpui::has_image_anim_pad_flag(next));
        }
    }

    #[test]
    fn defer_svg_raster_tracks_and_clears_deferred_flag() {
        let store = test_store(WakeTarget::Main, MAIN_PARSED_SVG_CAP);
        assert!(!store.set_defer_svg_raster(true));
        store.svg_raster_deferred.set(true);
        assert!(store.set_defer_svg_raster(false));
        assert!(!store.set_defer_svg_raster(false));
    }

    const DECODE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);

    #[cfg(feature = "shot")]
    pub(crate) fn drain_anim_tasks(cx: &mut gpui::TestAppContext) {
        let executor = cx.executor();
        loop {
            executor.run_until_parked();
            let waited = STREAMS.with(|streams| {
                let mut waited = false;
                streams.borrow_mut().retain(|weak| {
                    let Some(stream) = weak.upgrade() else { return false };
                    waited |= stream.wait_for_decode(DECODE_TIMEOUT);
                    true
                });
                waited
            });
            // A completion may already have scheduled a foreground callback
            // while the first drain observed an empty executor.
            if !waited && !executor.tick() {
                break;
            }
        }
    }

    fn check_later_frame(stream: &Arc<GifAnimStream>, index: usize, w: i32, h: i32) {
        let image = stream.frame_for_test(index, size(DevicePixels(w), DevicePixels(h)), DECODE_TIMEOUT);
        assert_eq!(image.size(0), size(DevicePixels(w), DevicePixels(h)));
        assert!(
            image
                .as_bytes(0)
                .unwrap()
                .chunks_exact(4)
                .all(|pixel| pixel == [255, 255, 255, 255])
        );
    }

    #[cfg(feature = "shot")]
    struct GifPaintTestView {
        visible: bool,
    }

    #[cfg(feature = "shot")]
    impl gpui::Render for GifPaintTestView {
        fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
            let visible = self.visible;
            let slot = TEST_GIF_PAINTS.with(|cell| cell.borrow().clone());
            gpui::canvas(
                |_, _, _| (),
                move |bounds, _, window, cx| {
                    if !visible {
                        return;
                    }
                    for (ix, paint) in slot.iter().enumerate() {
                        let rect = Bounds {
                            origin: point(bounds.origin.x, bounds.origin.y + px(ix as f32 * 8.0)),
                            size: size(px(640.0), px(360.0)),
                        };
                        paint.paint(rect, window, cx);
                    }
                },
            )
            .w(px(640.0))
            .h(px(400.0))
        }
    }

    #[cfg(feature = "shot")]
    thread_local! {
        static STREAMS: std::cell::RefCell<Vec<std::sync::Weak<GifAnimStream>>> =
            const { std::cell::RefCell::new(Vec::new()) };
        static TEST_GIF_PAINTS: std::cell::RefCell<Vec<std::rc::Rc<ImagePaint>>> =
            const { std::cell::RefCell::new(Vec::new()) };
    }

    #[cfg(feature = "shot")]
    pub(crate) fn load_gif_into_store(
        cx: &mut gpui::TestAppContext,
        store: &Entity<ImageStore>,
        key_id: u64,
        gif_bytes: Vec<u8>,
    ) -> Arc<crate::imganim::GifAnimStream> {
        load_gif_into_store_sized(
            cx,
            store,
            key_id,
            gif_bytes,
            MAX_GPU_TEXTURE_DIM,
            crate::imganim::DecoderPool::isolated(),
        )
    }

    #[cfg(feature = "shot")]
    fn load_gif_into_store_with_pool(
        cx: &mut gpui::TestAppContext,
        store: &Entity<ImageStore>,
        key_id: u64,
        gif_bytes: Vec<u8>,
        pool: crate::imganim::DecoderPool,
    ) -> Arc<crate::imganim::GifAnimStream> {
        load_gif_into_store_sized(cx, store, key_id, gif_bytes, MAX_GPU_TEXTURE_DIM, pool)
    }

    #[cfg(feature = "shot")]
    fn load_gif_into_store_sized(
        cx: &mut gpui::TestAppContext,
        store: &Entity<ImageStore>,
        key_id: u64,
        gif_bytes: Vec<u8>,
        max_dim: u32,
        pool: crate::imganim::DecoderPool,
    ) -> Arc<crate::imganim::GifAnimStream> {
        let budget = store.update(cx, |s, _| Arc::clone(&s.cache.borrow().anim_budget));
        let decoded = futures_lite::future::block_on(crate::imgdecode::decode_gif_initial(
            gif_bytes, DecodeTarget::DeviceDim(max_dim), budget, pool,
        )).expect("decode gif");
        let key = ImageKey::DataHash(key_id);
        store.update(cx, |s, cx| {
            s.cache.borrow_mut().entries.insert(
                key.clone(),
                Entry::Loading {
                    waiters: HashSet::from([key_id as usize]),
                    meta: None,
                    _task: Task::ready(()),
                },
            );
            s.finish_load(key.clone(), Ok(decoded), cx);
        });
        cx.run_until_parked();
        let stream = store.update(cx, |s, _| match s.cache.borrow().entries.get(&key) {
            Some(Entry::Loaded { image: ImageContent::Animated(stream), .. }) => Arc::clone(stream),
            _ => panic!("expected loaded animated stream for {key_id}"),
        });
        STREAMS.with(|streams| streams.borrow_mut().push(Arc::downgrade(&stream)));
        stream
    }

    #[cfg(feature = "shot")]
    pub(crate) fn make_gif_paint(store: &Entity<ImageStore>, key_id: u64) -> std::rc::Rc<ImagePaint> {
        std::rc::Rc::new(ImagePaint {
            image: PaintImage::Raster {
                source: LoadSource::Data(Arc::from("")),
                target: DecodeTarget::DeviceDim(MAX_GPU_TEXTURE_DIM),
            },
            store: store.downgrade(),
            key: ImageKey::DataHash(key_id),
            block: key_id as usize,
        })
    }

    #[cfg(feature = "shot")]
    #[test]
    fn over_budget_gif_plays_to_last_frame_wraps_keeps_constant_memory_and_evicts_atlas() {
        use std::time::Duration;
        // 24 frames of 640x360 = 22,118,400 B > DECODED_BUDGET_BYTES (16 MiB).
        let frames: Vec<(u16, u8)> = (0..24).map(|i| (10, (i & 1) as u8)).collect();
        let gif = make_test_gif(640, 360, &frames, Some(0));
        let mut cx = gpui::TestAppContext::single();
        let store = cx.update(|cx| ImageStore::new(WeakEntity::new_invalid(), cx));
        let stream = load_gif_into_store(&mut cx, &store, 2001, gif);
        let image_id = stream.image_id();
        TEST_GIF_PAINTS.with(|cell| *cell.borrow_mut() = vec![make_gif_paint(&store, 2001)]);
        let window = cx.add_window(|_, _| GifPaintTestView { visible: true });
        gpui::AnyWindowHandle::from(window).update(&mut cx, |_, w, cx| w.draw(cx).clear(cx)).unwrap();
        drain_anim_tasks(&mut cx);

        let mut bytes_at_2 = 0usize;
        let mut bytes_at_last = 0usize;
        for step_idx in 1..=25usize {
            cx.executor().advance_clock(Duration::from_millis(100));
            drain_anim_tasks(&mut cx);
            let (_, frames_shown, _, _) = window
                .update(&mut cx, |_, w, cx| w.image_animation_debug_state(cx))
                .unwrap();
            let expected = step_idx % 24;
            assert_eq!(frames_shown, vec![expected]);
            assert!(!stream.has_cpu_pixels(), "CPU pixels must be released after upload");
            let used = store.update(&mut cx, |s, _| s.cache.borrow().decoded_bytes());
            assert!(used <= DECODED_BUDGET_BYTES);
            if step_idx == 2 {
                bytes_at_2 = used;
                assert!(!window.update(&mut cx, |_, w, _| w.has_image_frame_atlas_entry(image_id, 0)).unwrap());
                assert!(window.update(&mut cx, |_, w, _| w.has_image_frame_atlas_entry(image_id, 2)).unwrap());
            } else if step_idx == 23 {
                bytes_at_last = used;
                assert!(!window.update(&mut cx, |_, w, _| w.has_image_frame_atlas_entry(image_id, 22)).unwrap());
                assert!(window.update(&mut cx, |_, w, _| w.has_image_frame_atlas_entry(image_id, 23)).unwrap());
            }
        }
        assert_eq!(bytes_at_2, bytes_at_last, "counted memory must stay identical between frame 2 and last frame");
        TEST_GIF_PAINTS.with(|cell| cell.borrow_mut().clear());
    }

    #[cfg(feature = "shot")]
    #[test]
    fn in_budget_gif_reuses_kept_frames_with_zero_decodes_and_zero_uploads_on_second_round() {
        use std::time::Duration;
        let frames: Vec<(u16, u8)> = (0..4).map(|i| (10, (i & 1) as u8)).collect();
        let gif = make_test_gif(64, 64, &frames, Some(0));
        let mut cx = gpui::TestAppContext::single();
        let store = cx.update(|cx| ImageStore::new(WeakEntity::new_invalid(), cx));
        let stream = load_gif_into_store(&mut cx, &store, 2002, gif);
        let image_id = stream.image_id();
        TEST_GIF_PAINTS.with(|cell| *cell.borrow_mut() = vec![make_gif_paint(&store, 2002)]);
        let window = cx.add_window(|_, _| GifPaintTestView { visible: true });
        gpui::AnyWindowHandle::from(window).update(&mut cx, |_, w, cx| w.draw(cx).clear(cx)).unwrap();
        drain_anim_tasks(&mut cx);

        // Complete round 1 and wrap to frame 0 so frame 3 is also kept.
        for _ in 0..4 {
            cx.executor().advance_clock(Duration::from_millis(100));
            drain_anim_tasks(&mut cx);
        }
        assert_eq!(stream.kept_frame_count(), 4);
        assert_eq!(stream.working_bytes(), 0);
        assert!(!stream.has_cpu_pixels());
        let decoded_after_r1 = stream.decoded_frame_count();
        let uploads_after_r1 = window.update(&mut cx, |_, w, _| w.anim_atlas_upload_count()).unwrap();
        assert_eq!((decoded_after_r1, uploads_after_r1), (5, 4));

        // Play full second round: zero extra decodes, zero extra atlas uploads.
        for expected in [1usize, 2, 3, 0] {
            cx.executor().advance_clock(Duration::from_millis(100));
            drain_anim_tasks(&mut cx);
            let (_, frames_shown, _, _) = window
                .update(&mut cx, |_, w, cx| w.image_animation_debug_state(cx))
                .unwrap();
            assert_eq!(frames_shown, vec![expected]);
            assert!(window.update(&mut cx, |_, w, _| w.has_image_frame_atlas_entry(image_id, expected)).unwrap());
        }
        assert_eq!(stream.decoded_frame_count(), decoded_after_r1);
        assert_eq!(
            window.update(&mut cx, |_, w, _| w.anim_atlas_upload_count()).unwrap(),
            uploads_after_r1
        );
        TEST_GIF_PAINTS.with(|cell| cell.borrow_mut().clear());
    }

    #[cfg(feature = "shot")]
    #[test]
    fn evicting_kept_frames_mid_round_continues_without_jumping_to_zero() {
        use std::time::Duration;
        let frames: Vec<(u16, u8)> = (0..6).map(|i| (10, (i & 1) as u8)).collect();
        let gif = make_test_gif(64, 64, &frames, Some(0));
        let mut cx = gpui::TestAppContext::single();
        let store = cx.update(|cx| ImageStore::new(WeakEntity::new_invalid(), cx));
        let stream = load_gif_into_store(&mut cx, &store, 2003, gif);
        TEST_GIF_PAINTS.with(|cell| *cell.borrow_mut() = vec![make_gif_paint(&store, 2003)]);
        let window = cx.add_window(|_, _| GifPaintTestView { visible: true });
        gpui::AnyWindowHandle::from(window).update(&mut cx, |_, w, cx| w.draw(cx).clear(cx)).unwrap();
        drain_anim_tasks(&mut cx);

        // Complete round 1 and advance to frame 2 of round 2.
        for _ in 0..8 {
            cx.executor().advance_clock(Duration::from_millis(100));
            drain_anim_tasks(&mut cx);
        }
        assert_eq!(stream.current_frame_index(), 2);
        assert_eq!(stream.kept_frame_count(), 6);

        // Pressure the store with a 16 MiB static picture so kept frames must be evicted.
        let big = image::RgbaImage::from_pixel(2048, 2048, image::Rgba([1, 2, 3, 255]));
        let big_img = Arc::new(RenderImage::new(vec![image::Frame::new(big)]));
        let big_key = ImageKey::DataHash(9001);
        store.update(&mut cx, |s, cx| {
            s.cache.borrow_mut().entries.insert(
                big_key.clone(),
                Entry::Loading {
                    waiters: HashSet::from([99]),
                    meta: None,
                    _task: Task::ready(()),
                },
            );
            s.finish_load(
                big_key,
                Ok((
                    DecodedImage::Raster(big_img),
                    ImageMeta::Raster { nat_w: 2048, nat_h: 2048, density: 1.0 },
                    2048,
                )),
                cx,
            );
        });
        drain_anim_tasks(&mut cx);
        assert!(!stream.has_kept_frames());
        assert_eq!(store.update(&mut cx, |s, _| s.cache.borrow().decoded_bytes()),
            DECODED_BUDGET_BYTES + stream.reported_bytes());
        let image_id = stream.image_id();
        assert!(!window.update(&mut cx, |_, w, _| w.has_image_frame_atlas_entry(image_id, 0)).unwrap());
        assert_eq!(stream.current_frame_index(), 2);

        // Continues cleanly to 3 -> 4 -> 5 -> 0 without jumping back to 0.
        for expected in [3usize, 4, 5, 0] {
            cx.executor().advance_clock(Duration::from_millis(100));
            drain_anim_tasks(&mut cx);
            assert_eq!(stream.current_frame_index(), expected);
        }
        TEST_GIF_PAINTS.with(|cell| cell.borrow_mut().clear());
    }

    #[cfg(feature = "shot")]
    #[test]
    fn multiple_over_budget_gifs_play_together_with_one_prefetch_each() {
        use std::time::Duration;
        let mut cx = gpui::TestAppContext::single();
        let store = cx.update(|cx| ImageStore::new(WeakEntity::new_invalid(), cx));
        let mut paints = Vec::new();
        let mut streams = Vec::new();
        let mut expected_bytes = 0;
        let frame = 640 * 360 * 4;
        for i in 0..3u64 {
            let frames: Vec<(u16, u8)> = (0..20).map(|f| (10, ((f + i as usize) & 1) as u8)).collect();
            let gif = make_compact_solid_gif(640, 360, &frames, Some(0), 0, b'm' + i as u8);
            // 1x atlas frame + 1x prefetched next frame (CPU pixels freed after upload; decoder canvas in working_bytes).
            expected_bytes += gif.len() + 20 * std::mem::size_of::<Duration>() + 2 * frame;
            let key_id = 2010 + i;
            streams.push(load_gif_into_store(&mut cx, &store, key_id, gif));
            paints.push(make_gif_paint(&store, key_id));
        }
        TEST_GIF_PAINTS.with(|cell| *cell.borrow_mut() = paints);
        let window = cx.add_window(|_, _| GifPaintTestView { visible: true });
        gpui::AnyWindowHandle::from(window).update(&mut cx, |_, w, cx| w.draw(cx).clear(cx)).unwrap();
        drain_anim_tasks(&mut cx);

        for expected in [1usize, 2, 3] {
            cx.executor().advance_clock(Duration::from_millis(100));
            drain_anim_tasks(&mut cx);
            let used = store.update(&mut cx, |s, _| s.cache.borrow().decoded_bytes());
            assert_eq!(used, expected_bytes);
            assert!(used <= DECODED_BUDGET_BYTES);
            for stream in &streams {
                assert!(!stream.has_kept_frames());
                assert!(!stream.has_cpu_pixels());
                assert_eq!(stream.working_bytes(), frame);
                assert_eq!(stream.current_frame_index(), expected);
            }
        }
        TEST_GIF_PAINTS.with(|cell| cell.borrow_mut().clear());
    }

    #[cfg(feature = "shot")]
    #[test]
    fn offscreen_gif_decodes_nothing_and_catches_up_when_shown() {
        use std::time::Duration;
        let frames: Vec<(u16, u8)> = (0..6).map(|i| (10, (i & 1) as u8)).collect();
        let gif = make_test_gif(64, 64, &frames, Some(0));
        let mut cx = gpui::TestAppContext::single();
        let store = cx.update(|cx| ImageStore::new(WeakEntity::new_invalid(), cx));
        let stream = load_gif_into_store(&mut cx, &store, 2020, gif);
        TEST_GIF_PAINTS.with(|cell| *cell.borrow_mut() = vec![make_gif_paint(&store, 2020)]);
        let window = cx.add_window(|_, _| GifPaintTestView { visible: false });
        gpui::AnyWindowHandle::from(window).update(&mut cx, |_, w, cx| w.draw(cx).clear(cx)).unwrap();
        drain_anim_tasks(&mut cx);

        let (count, _, _, timer_armed) = window
            .update(&mut cx, |_, w, cx| w.image_animation_debug_state(cx))
            .unwrap();
        assert_eq!((count, timer_armed), (0, false));
        assert_eq!(stream.decoded_frame_count(), 1);
        assert_eq!(stream.working_bytes(), 0);
        assert!(stream.only_current());
        cx.executor().advance_clock(Duration::from_millis(500));
        drain_anim_tasks(&mut cx);
        assert_eq!(stream.decoded_frame_count(), 1);

        // Bring into view: starts playing and advances.
        window.update(&mut cx, |v, _, cx| { v.visible = true; cx.notify(); }).unwrap();
        drain_anim_tasks(&mut cx);
        cx.executor().advance_clock(Duration::from_millis(100));
        drain_anim_tasks(&mut cx);
        assert_eq!(stream.current_frame_index(), 1);
        TEST_GIF_PAINTS.with(|cell| cell.borrow_mut().clear());
    }

    #[cfg(feature = "shot")]
    #[test]
    fn reduced_motion_shows_frame_zero_and_decodes_no_other_frame() {
        use std::time::Duration;
        let frames: Vec<(u16, u8)> = (0..5).map(|i| (10, (i & 1) as u8)).collect();
        let gif = make_test_gif(64, 64, &frames, Some(0));
        let mut cx = gpui::TestAppContext::single();
        cx.update(|cx| cx.set_reduce_motion(true));
        let store = cx.update(|cx| ImageStore::new(WeakEntity::new_invalid(), cx));
        let stream = load_gif_into_store(&mut cx, &store, 2030, gif);
        TEST_GIF_PAINTS.with(|cell| *cell.borrow_mut() = vec![make_gif_paint(&store, 2030)]);
        let window = cx.add_window(|_, _| GifPaintTestView { visible: true });
        gpui::AnyWindowHandle::from(window).update(&mut cx, |_, w, cx| w.draw(cx).clear(cx)).unwrap();
        drain_anim_tasks(&mut cx);

        let (_, frames_shown, _, timer_armed) = window
            .update(&mut cx, |_, w, cx| w.image_animation_debug_state(cx))
            .unwrap();
        assert_eq!((frames_shown.as_slice(), timer_armed), (&[0][..], false));
        assert_eq!(stream.decoded_frame_count(), 1);
        assert!(stream.only_current());
        assert_eq!(stream.working_bytes(), 0);

        cx.executor().advance_clock(Duration::from_millis(500));
        drain_anim_tasks(&mut cx);
        assert_eq!(stream.current_frame_index(), 0);
        assert_eq!(stream.decoded_frame_count(), 1);

        // Enabling playback advances; turning reduced motion back on resets to frame 0.
        cx.update(|cx| cx.set_reduce_motion(false));
        gpui::AnyWindowHandle::from(window).update(&mut cx, |_, w, cx| w.draw(cx).clear(cx)).unwrap();
        drain_anim_tasks(&mut cx);
        cx.executor().advance_clock(Duration::from_millis(100));
        drain_anim_tasks(&mut cx);
        assert_eq!(stream.current_frame_index(), 1);
        cx.update(|cx| cx.set_reduce_motion(true));
        assert_eq!(stream.current_frame_index(), 0);
        assert!(stream.only_current());
        assert_eq!(stream.working_bytes(), 0);
        let (_, frames_shown, _, timer_armed) = window
            .update(&mut cx, |_, w, cx| w.image_animation_debug_state(cx))
            .unwrap();
        assert_eq!((frames_shown.as_slice(), timer_armed), (&[0][..], false));
        TEST_GIF_PAINTS.with(|cell| cell.borrow_mut().clear());
    }

    #[cfg(feature = "shot")]
    #[test]
    fn finite_repeat_gif_stops_on_last_frame_after_exact_rounds() {
        use std::time::Duration;
        // netscape_loop = 1 => play 2 times total.
        let frames: Vec<(u16, u8)> = (0..3).map(|i| (10, (i & 1) as u8)).collect();
        let gif = make_test_gif(32, 32, &frames, Some(1));
        let mut cx = gpui::TestAppContext::single();
        let store = cx.update(|cx| ImageStore::new(WeakEntity::new_invalid(), cx));
        let stream = load_gif_into_store(&mut cx, &store, 2040, gif);
        TEST_GIF_PAINTS.with(|cell| *cell.borrow_mut() = vec![make_gif_paint(&store, 2040)]);
        let window = cx.add_window(|_, _| GifPaintTestView { visible: true });
        gpui::AnyWindowHandle::from(window).update(&mut cx, |_, w, cx| w.draw(cx).clear(cx)).unwrap();
        drain_anim_tasks(&mut cx);

        for expected in [1usize, 2, 0, 1, 2] {
            cx.executor().advance_clock(Duration::from_millis(100));
            drain_anim_tasks(&mut cx);
            assert_eq!(stream.current_frame_index(), expected);
        }
        let (_, frames_shown, next_delay, timer_armed) = window
            .update(&mut cx, |_, w, cx| w.image_animation_debug_state(cx))
            .unwrap();
        assert_eq!((frames_shown.as_slice(), next_delay, timer_armed), (&[2][..], None, false));
        assert!(stream.only_current());
        assert_eq!(stream.working_bytes(), 0);
        assert_eq!(stream.decoded_frame_count(), 4);
        assert_eq!(window.update(&mut cx, |_, w, _| w.anim_atlas_upload_count()).unwrap(), 3);
        for index in [0, 1] {
            assert!(!window.update(&mut cx, |_, w, _| w.has_image_frame_atlas_entry(stream.image_id(), index)).unwrap());
        }
        TEST_GIF_PAINTS.with(|cell| cell.borrow_mut().clear());
    }

    #[cfg(feature = "shot")]
    #[test]
    fn replayed_row_resolves_a_recycled_tile_even_at_the_recorded_frame() {
        use std::time::Duration;
        struct Row(Option<gpui::RecordedImageRow>, std::rc::Rc<ImagePaint>);
        impl gpui::Render for Row {
            fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
                let row = self.0.clone();
                let paint = self.1.clone();
                gpui::canvas(|_, _, _| (), move |bounds, _, window, cx| {
                    if let Some(row) = row {
                        window.replay_image_row(&row);
                    } else {
                        paint.paint(bounds, window, cx);
                    }
                }).size(px(64.0))
            }
        }
        let mut cx = gpui::TestAppContext::single();
        let store = cx.update(|cx| ImageStore::new(WeakEntity::new_invalid(), cx));
        let gif = make_test_gif(64, 64, &[(10, 0), (10, 1)], Some(0));
        let stream = load_gif_into_store(&mut cx, &store, 2100, gif);
        let id = stream.image_id();
        let window = cx.add_window(|_, _| Row(None, make_gif_paint(&store, 2100)));
        let mut row = gpui::AnyWindowHandle::from(window).update(&mut cx, |_, w, cx| {
            w.draw(cx).clear(cx);
            w.record_image_row()
        }).unwrap();
        drain_anim_tasks(&mut cx);
        cx.executor().advance_clock(Duration::from_millis(100));
        drain_anim_tasks(&mut cx);
        stream.evict_kept_frames();
        window.update(&mut cx, |_, w, _| {
            w.prune_animated_image_frames(stream.as_ref());
            assert!(!w.has_image_frame_atlas_entry(id, 0));
            let other = image::RgbaImage::from_pixel(64, 64, image::Rgba([0, 255, 0, 255]));
            let other = Arc::new(RenderImage::new(vec![image::Frame::new(other)]));
            w.recycle_recorded_tile(&mut row, &other);
        }).unwrap();
        cx.executor().advance_clock(Duration::from_millis(100));
        drain_anim_tasks(&mut cx);
        window.update(&mut cx, |view, _, cx| {
            view.0 = Some(row);
            cx.notify();
        }).unwrap();
        gpui::AnyWindowHandle::from(window).update(&mut cx, |_, w, cx| {
            w.draw(cx).clear(cx);
            assert_eq!(w.image_animation_debug_state(cx).1, vec![0]);
            assert!(w.image_sprite_matches_atlas(id, 0));
        }).unwrap();
    }

    #[cfg(feature = "shot")]
    fn hold_decode(stream: &GifAnimStream) -> (
        std::sync::mpsc::Receiver<()>, std::sync::mpsc::Sender<()>,
    ) {
        let (arrived, started) = std::sync::mpsc::channel();
        let (release, gate) = std::sync::mpsc::channel();
        let mut arrived = Some(arrived);
        let mut gate = Some(gate);
        stream.on_decode(move || {
            if let Some(arrived) = arrived.take() {
                arrived.send(()).unwrap();
            }
            if let Some(gate) = gate.take() {
                gate.recv_timeout(DECODE_TIMEOUT).expect("release decoder");
            }
        });
        (started, release)
    }

    #[cfg(feature = "shot")]
    #[test]
    fn interrupted_decode_resumes_in_a_window_and_a_scrolled_row() {
        use gpui::WindowVisibility;
        use std::time::Duration;
        for hide in [true, false] {
            for finish_hidden in [true, false] {
                let mut cx = gpui::TestAppContext::single();
                let store = cx.update(|cx| ImageStore::new(WeakEntity::new_invalid(), cx));
                let gif = make_test_gif(32, 32, &[(10, 0), (10, 1), (10, 0), (10, 1)], Some(0));
                let stream = load_gif_into_store(&mut cx, &store, 2110, gif);
                let (started, release) = hold_decode(&stream);
                TEST_GIF_PAINTS.with(|slot| *slot.borrow_mut() = vec![make_gif_paint(&store, 2110)]);
                let window = cx.add_window(|_, _| GifPaintTestView { visible: true });
                gpui::AnyWindowHandle::from(window).update(&mut cx, |_, w, cx| w.draw(cx).clear(cx)).unwrap();
                started.recv_timeout(DECODE_TIMEOUT).unwrap();
                let set_visible = |cx: &mut gpui::TestAppContext, visible: bool| {
                    if hide {
                        cx.simulate_window_visibility_change(window.into(),
                            if visible { WindowVisibility::Visible } else { WindowVisibility::Hidden });
                    } else {
                        window.update(cx, |view, _, cx| {
                            view.visible = visible;
                            cx.notify();
                        }).unwrap();
                        gpui::AnyWindowHandle::from(window).update(cx, |_, w, cx| w.draw(cx).clear(cx)).unwrap();
                    }
                    cx.executor().run_until_parked();
                };
                set_visible(&mut cx, false);
                assert!(!window.update(&mut cx, |_, w, cx| w.image_animation_debug_state(cx).3).unwrap());
                cx.executor().advance_clock(Duration::from_millis(210));
                if finish_hidden {
                    release.send(()).unwrap();
                    drain_anim_tasks(&mut cx);
                    assert_eq!(stream.decoded_frame_count(), 2);
                    assert_eq!(stream.current_frame_index(), 0);
                    set_visible(&mut cx, true);
                } else {
                    set_visible(&mut cx, true);
                    assert_eq!(stream.current_frame_index(), 0);
                    release.send(()).unwrap();
                }
                drain_anim_tasks(&mut cx);
                // Resume with the first missing frame even after two deadlines.
                assert_eq!(stream.current_frame_index(), 1);
                assert_eq!(window.update(&mut cx, |_, w, cx| w.image_animation_debug_state(cx).1).unwrap(), vec![1]);
                cx.executor().advance_clock(Duration::from_millis(100));
                drain_anim_tasks(&mut cx);
                assert_eq!(stream.current_frame_index(), 2);
                assert_eq!(window.update(&mut cx, |_, w, cx| w.image_animation_debug_state(cx).1).unwrap(), vec![2]);
                cx.executor().advance_clock(Duration::from_millis(100));
                drain_anim_tasks(&mut cx);
                assert_eq!(stream.current_frame_index(), 3);
                TEST_GIF_PAINTS.with(|slot| slot.borrow_mut().clear());
            }
        }
    }

    #[cfg(feature = "shot")]
    #[test]
    fn reduced_motion_does_not_wait_for_the_busy_decoder() {
        use std::time::Duration;
        let mut cx = gpui::TestAppContext::single();
        let store = cx.update(|cx| ImageStore::new(WeakEntity::new_invalid(), cx));
        let gif = make_test_gif(64, 64, &[(10, 0), (10, 1), (10, 0)], Some(0));
        let stream = load_gif_into_store(&mut cx, &store, 2111, gif);
        TEST_GIF_PAINTS.with(|slot| *slot.borrow_mut() = vec![make_gif_paint(&store, 2111)]);
        let window = cx.add_window(|_, _| GifPaintTestView { visible: true });
        gpui::AnyWindowHandle::from(window).update(&mut cx, |_, w, cx| w.draw(cx).clear(cx)).unwrap();
        drain_anim_tasks(&mut cx);
        let (started, release) = hold_decode(&stream);
        cx.executor().advance_clock(Duration::from_millis(100));
        cx.executor().run_until_parked();
        started.recv_timeout(DECODE_TIMEOUT).unwrap();
        stream.evict_kept_frames();
        cx.update(|cx| cx.set_reduce_motion(true));
        gpui::AnyWindowHandle::from(window).update(&mut cx, |_, w, cx| {
            w.draw(cx).clear(cx);
            let (_, frames, _, timer) = w.image_animation_debug_state(cx);
            assert_eq!((frames, timer), (vec![1], false));
        }).unwrap();
        release.send(()).unwrap();
        drain_anim_tasks(&mut cx);
        assert_eq!(stream.current_frame_index(), 0);
        assert!(stream.only_current());
        assert!(window.update(&mut cx, |_, w, _| w.image_sprite_matches_atlas(stream.image_id(), 0)).unwrap());
        TEST_GIF_PAINTS.with(|slot| slot.borrow_mut().clear());
    }

    #[cfg(feature = "shot")]
    #[test]
    fn largest_placement_wins_and_resize_preserves_the_due_frame() {
        use std::time::Duration;
        struct Pair(std::rc::Rc<ImagePaint>, bool);
        impl gpui::Render for Pair {
            fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
                let paint = self.0.clone();
                let large = self.1;
                gpui::canvas(|_, _, _| (), move |mut bounds, _, w, cx| {
                    if large {
                        paint.paint(bounds, w, cx);
                    }
                    bounds.size = size(px(80.0), px(20.0));
                    paint.paint(bounds, w, cx);
                }).w(px(400.0)).h(px(100.0))
            }
        }
        let mut cx = gpui::TestAppContext::single();
        let store = cx.update(|cx| ImageStore::new(WeakEntity::new_invalid(), cx));
        let gif = make_test_gif(400, 100, &[(10, 0), (10, 1), (10, 0), (10, 1)], Some(0));
        let stream = load_gif_into_store(&mut cx, &store, 2112, gif);
        let window = cx.add_window(|_, _| Pair(make_gif_paint(&store, 2112), true));
        gpui::AnyWindowHandle::from(window).update(&mut cx, |_, w, cx| w.draw(cx).clear(cx)).unwrap();
        drain_anim_tasks(&mut cx);
        cx.executor().advance_clock(Duration::from_millis(100));
        drain_anim_tasks(&mut cx);
        gpui::AnyWindowHandle::from(window).update(&mut cx, |_, w, cx| {
            w.draw(cx).clear(cx);
            assert_eq!(w.image_animation_debug_state(cx).1, vec![1, 1]);
        }).unwrap();
        drain_anim_tasks(&mut cx);
        assert_eq!(stream.decoded_frame_count(), 4);
        assert_eq!(stream.current_size(), (400, 100));
        // Test windows have two device pixels to a pixel.
        for (large, width, held, shown) in [(false, 160, 2, 3), (true, 400, 0, 1)] {
            let old_version = stream.current_version();
            let old_size = stream.current_size();
            let (started, release) = hold_decode(&stream);
            window.update(&mut cx, |view, _, cx| {
                view.1 = large;
                cx.notify();
            }).unwrap();
            gpui::AnyWindowHandle::from(window).update(&mut cx, |_, w, cx| w.draw(cx).clear(cx)).unwrap();
            // The prepared frame still belongs to the old size.
            cx.executor().advance_clock(Duration::from_millis(100));
            cx.executor().run_until_parked();
            assert_eq!(stream.current_frame_index(), held);
            started.recv_timeout(DECODE_TIMEOUT).unwrap();
            assert_eq!(stream.current_version(), old_version);
            assert_eq!(stream.current_size(), old_size);
            release.send(()).unwrap();
            drain_anim_tasks(&mut cx);
            assert_eq!(stream.current_frame_index(), held);
            cx.executor().advance_clock(Duration::from_millis(100));
            drain_anim_tasks(&mut cx);
            assert_eq!(stream.current_frame_index(), shown);
            assert_eq!(stream.current_size(), (width, width / 4));
            assert_ne!(stream.current_version(), old_version);
            assert_eq!(stream.shown_sample(), Some(((width, width / 4), [255; 4])));
            assert!(!stream.has_cpu_pixels());
            assert!(window.update(&mut cx, |_, w, _| w.image_sprite_matches_atlas(stream.image_id(), shown)).unwrap());
        }
    }

    #[cfg(feature = "shot")]
    #[test]
    fn visible_pixels_alone_exceed_the_main_and_preview_budgets() {
        use std::time::Duration;
        for (target, budget) in [(WakeTarget::Main, DECODED_BUDGET_BYTES),
                                 (WakeTarget::Preview, PREVIEW_DECODED_BUDGET_BYTES)] {
            let mut cx = gpui::TestAppContext::single();
            let store = cx.update(|cx| ImageStore::new_with_target(
                ImageOwner::Editor(WeakEntity::new_invalid()), target, cx));
            let frame = 640 * 360 * 4;
            let count = budget / frame + 1;
            let mut streams = Vec::new();
            let mut paints = Vec::new();
            // Small local rectangles on a full logical canvas.
            let mut gif = make_test_gif(1, 1, &[(10, 0), (10, 1), (10, 0)], Some(0));
            gif[6..8].copy_from_slice(&640u16.to_le_bytes());
            gif[8..10].copy_from_slice(&360u16.to_le_bytes());
            for n in 0..count {
                let key = 2200 + n as u64;
                streams.push(load_gif_into_store(&mut cx, &store, key, gif.clone()));
                paints.push(make_gif_paint(&store, key));
            }
            TEST_GIF_PAINTS.with(|slot| *slot.borrow_mut() = paints);
            let window = cx.add_window(|_, _| GifPaintTestView { visible: true });
            gpui::AnyWindowHandle::from(window).update(&mut cx, |_, w, cx| w.draw(cx).clear(cx)).unwrap();
            drain_anim_tasks(&mut cx);
            for expected in [1, 2, 0] {
                cx.executor().advance_clock(Duration::from_millis(100));
                drain_anim_tasks(&mut cx);
                assert_eq!(window.update(&mut cx, |_, w, cx| w.image_animation_debug_state(cx).1).unwrap(),
                    vec![expected; count]);
                let used = store.update(&mut cx, |s, _| s.cache.borrow().decoded_bytes());
                // Current pixels alone exhaust the budget. No optional lookahead.
                assert_eq!(used, count * (gif.len() + 3 * std::mem::size_of::<Duration>() + frame));
                for stream in &streams {
                    assert!(!stream.has_kept_frames());
                    assert!(!stream.has_cpu_pixels());
                    assert_eq!(stream.working_bytes(), frame);
                    assert_eq!(stream.current_frame_index(), expected);
                    assert!(!window.update(&mut cx, |_, w, _|
                        w.has_image_frame_atlas_entry(stream.image_id(), (expected + 2) % 3)).unwrap());
                }
            }
            TEST_GIF_PAINTS.with(|slot| slot.borrow_mut().clear());
        }
    }

    #[cfg(feature = "shot")]
    #[test]
    fn truncated_descriptor_or_local_palette_stops_at_the_good_prefix() {
        use std::time::Duration;
        for tail in [
            &[0x2c, 0, 0][..],
            &[0x2c, 0, 0, 0, 0, 2, 0, 2, 0, 0x80, 255, 0][..],
        ] {
            let mut gif = make_test_gif(2, 2, &[(10, 0), (10, 1)], Some(0));
            gif.pop();
            gif.extend_from_slice(tail);
            let mut cx = gpui::TestAppContext::single();
            let store = cx.update(|cx| ImageStore::new(WeakEntity::new_invalid(), cx));
            let stream = load_gif_into_store(&mut cx, &store, 2113, gif);
            TEST_GIF_PAINTS.with(|slot| *slot.borrow_mut() = vec![make_gif_paint(&store, 2113)]);
            let window = cx.add_window(|_, _| GifPaintTestView { visible: true });
            gpui::AnyWindowHandle::from(window).update(&mut cx, |_, w, cx| w.draw(cx).clear(cx)).unwrap();
            drain_anim_tasks(&mut cx);
            cx.executor().advance_clock(Duration::from_millis(400));
            drain_anim_tasks(&mut cx);
            assert_eq!(stream.current_frame_index(), 1);
            assert!(stream.only_current());
            assert!(!window.update(&mut cx, |_, w, cx| w.image_animation_debug_state(cx).3).unwrap());
            TEST_GIF_PAINTS.with(|slot| slot.borrow_mut().clear());
        }
    }

    #[cfg(feature = "shot")]
    #[test]
    fn second_window_can_take_over_a_pending_final_frame_without_a_timer() {
        use std::time::Duration;
        let mut cx = gpui::TestAppContext::single();
        let store = cx.update(|cx| ImageStore::new(WeakEntity::new_invalid(), cx));
        let gif = make_test_gif(32, 32, &[(10, 0), (10, 1)], None);
        let stream = load_gif_into_store(&mut cx, &store, 2300, gif);
        let (started, release) = hold_decode(&stream);
        TEST_GIF_PAINTS.with(|slot| *slot.borrow_mut() = vec![make_gif_paint(&store, 2300)]);
        let first = cx.add_window(|_, _| GifPaintTestView { visible: true });
        gpui::AnyWindowHandle::from(first).update(&mut cx, |_, w, cx| w.draw(cx).clear(cx)).unwrap();
        started.recv_timeout(DECODE_TIMEOUT).unwrap();
        cx.executor().advance_clock(Duration::from_millis(110));
        let second = cx.add_window(|_, _| GifPaintTestView { visible: true });
        gpui::AnyWindowHandle::from(second).update(&mut cx, |_, w, cx| w.draw(cx).clear(cx)).unwrap();
        cx.simulate_window_visibility_change(first.into(), gpui::WindowVisibility::Hidden);
        cx.executor().run_until_parked();
        assert!(!second.update(&mut cx, |_, w, cx| w.image_animation_debug_state(cx).3).unwrap());
        release.send(()).unwrap();
        drain_anim_tasks(&mut cx);
        assert_eq!(stream.decoded_frame_count(), 3);
        assert!(stream.only_current());
        assert_eq!(second.update(&mut cx, |_, w, cx| w.image_animation_debug_state(cx).1).unwrap(), vec![1]);
        TEST_GIF_PAINTS.with(|slot| slot.borrow_mut().clear());
    }

    #[cfg(feature = "shot")]
    #[test]
    fn a_panicking_decoder_does_not_stop_the_next_picture() {
        use std::time::Duration;
        let mut cx = gpui::TestAppContext::single();
        let store = cx.update(|cx| ImageStore::new(WeakEntity::new_invalid(), cx));
        let gif = make_test_gif(32, 32, &[(10, 0), (10, 1)], Some(0));
        let shared = crate::imganim::DecoderPool::isolated();
        let a = load_gif_into_store_with_pool(&mut cx, &store, 2301, gif.clone(), shared.clone());
        let b = load_gif_into_store_with_pool(&mut cx, &store, 2302, gif, shared);
        a.on_decode(|| panic!("test decoder failure"));
        TEST_GIF_PAINTS.with(|slot| *slot.borrow_mut() = vec![
            make_gif_paint(&store, 2301), make_gif_paint(&store, 2302),
        ]);
        let window = cx.add_window(|_, _| GifPaintTestView { visible: true });
        gpui::AnyWindowHandle::from(window).update(&mut cx, |_, w, cx| w.draw(cx).clear(cx)).unwrap();
        drain_anim_tasks(&mut cx);
        cx.executor().advance_clock(Duration::from_millis(100));
        drain_anim_tasks(&mut cx);
        assert!(a.only_current());
        assert_eq!(a.current_frame_index(), 0);
        assert_eq!(b.current_frame_index(), 1);
        TEST_GIF_PAINTS.with(|slot| slot.borrow_mut().clear());
    }

    pub(crate) fn make_compact_solid_gif(
        width: u16,
        height: u16,
        frames: &[(u16, u8)],
        netscape_loop: Option<u16>,
        target_len: usize,
        comment_byte: u8,
    ) -> Vec<u8> {
        let mut out = Vec::new();
        out.extend_from_slice(b"GIF89a");
        out.extend_from_slice(&width.to_le_bytes());
        out.extend_from_slice(&height.to_le_bytes());
        out.push(0x80); // 2-entry GCT
        out.push(0);
        out.push(0);
        out.extend_from_slice(&[0, 0, 0, 255, 255, 255]);
        if let Some(loops) = netscape_loop {
            out.extend_from_slice(&[0x21, 0xFF, 11]);
            out.extend_from_slice(b"NETSCAPE2.0");
            out.extend_from_slice(&[3, 1]);
            out.extend_from_slice(&loops.to_le_bytes());
            out.push(0);
        }
        let total_px = width as usize * height as usize;
        for &(delay_cs, color_ix) in frames {
            let color = u32::from(color_ix & 1);
            out.extend_from_slice(&[0x21, 0xF9, 4, 0]);
            out.extend_from_slice(&delay_cs.to_le_bytes());
            out.extend_from_slice(&[0, 0]);
            out.push(0x2C);
            out.extend_from_slice(&0u16.to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes());
            out.extend_from_slice(&width.to_le_bytes());
            out.extend_from_slice(&height.to_le_bytes());
            out.push(0);
            out.push(2); // LZW min code size

            let mut bytes = Vec::new();
            let mut bits = 0u32;
            let mut nbits = 0u32;
            let mut push_code = |code: u32, width_bits: u32, dst: &mut Vec<u8>| {
                bits |= code << nbits;
                nbits += width_bits;
                while nbits >= 8 {
                    dst.push(bits as u8);
                    bits >>= 8;
                    nbits -= 8;
                }
            };
            let mut code_bits = 3u32;
            let mut next_code = 6u32;
            let mut prev_len = 1usize;
            let mut rem = total_px;
            push_code(4, code_bits, &mut bytes); // clear
            if rem > 0 {
                push_code(color, code_bits, &mut bytes);
                rem -= 1;
            }
            while rem > 0 {
                if next_code >= 4096 {
                    push_code(4, code_bits, &mut bytes);
                    code_bits = 3;
                    next_code = 6;
                    push_code(color, code_bits, &mut bytes);
                    prev_len = 1;
                    rem -= 1;
                    continue;
                }
                let next_run = prev_len + 1;
                if rem >= next_run {
                    // KwKwK: emitting `next_code` repeats `prev` + first pixel (`next_run` px).
                    push_code(next_code, code_bits, &mut bytes);
                    rem -= next_run;
                    prev_len = next_run;
                    next_code += 1;
                    if next_code == (1 << code_bits) && code_bits < 12 {
                        code_bits += 1;
                    }
                } else {
                    // Length 1 is the color code; length L >= 2 is dictionary code `4 + L`.
                    let tail = if rem == 1 { color } else { 4 + rem as u32 };
                    push_code(tail, code_bits, &mut bytes);
                    rem = 0;
                }
            }
            push_code(5, code_bits, &mut bytes); // EOI
            if nbits > 0 {
                bytes.push(bits as u8);
            }
            for chunk in bytes.chunks(255) {
                out.push(chunk.len() as u8);
                out.extend_from_slice(chunk);
            }
            out.push(0);
        }
        if out.len() + 1 < target_len {
            let mut need = target_len - (out.len() + 1);
            assert!(need == 3 || need >= 5, "target_len too close for comment extension");
            out.extend_from_slice(&[0x21, 0xFE]);
            need -= 2;
            // Blocks of a length byte and up to 255 bytes; one byte stays for the
            // end mark, and a rest of two would hold no block.
            while need > 1 {
                let mut take = (need - 2).min(255);
                if need - (take + 1) == 2 {
                    take -= 1;
                }
                out.push(take as u8);
                out.resize(out.len() + take, comment_byte);
                need -= take + 1;
            }
            out.push(0);
        }
        out.push(0x3B);
        if target_len > 0 {
            assert_eq!(out.len(), target_len);
        }
        out
    }

    #[cfg(feature = "shot")]
    pub(crate) struct GifSizedView(pub(crate) Vec<(std::rc::Rc<ImagePaint>, Size<Pixels>)>);

    #[cfg(feature = "shot")]
    impl gpui::Render for GifSizedView {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            let items = self.0.clone();
            gpui::canvas(
                |_, _, _| (),
                move |bounds, _, w, cx| {
                    let mut x = bounds.origin.x;
                    for (paint, sz) in &items {
                        paint.paint(Bounds { origin: point(x, bounds.origin.y), size: *sz }, w, cx);
                        x += sz.width;
                    }
                },
            )
            .w(px(640.0))
            .h(px(400.0))
        }
    }

    #[cfg(feature = "shot")]
    #[test]
    fn gifcost_full_12_frames_and_three_small_gifs_decode_nothing_in_second_round() {
        use std::time::Duration;
        // (a) full.gif: 1170x549, 12 frames, 2,238,883 B, displayed at 680x319 device px (340x159.5 logical @ 2x).
        {
            let mut cx = gpui::TestAppContext::single();
            let store = cx.update(|cx| ImageStore::new(WeakEntity::new_invalid(), cx));
            let delays: Vec<(u16, u8)> = (0..12)
                .map(|i| (if i % 4 == 1 { 9 } else { 8 }, (i & 1) as u8))
                .collect();
            let gif = make_compact_solid_gif(1170, 549, &delays, Some(0), 2_238_883, b'f');
            let stream = load_gif_into_store_sized(
                &mut cx,
                &store,
                2400,
                gif,
                680,
                crate::imganim::DecoderPool::isolated(),
            );
            let paint = make_gif_paint(&store, 2400);
            let window = cx.add_window(|_, _| GifSizedView(vec![(paint, size(px(340.0), px(159.5)))]));
            gpui::AnyWindowHandle::from(window).update(&mut cx, |_, w, cx| w.draw(cx).clear(cx)).unwrap();
            drain_anim_tasks(&mut cx);
            for (i, &(d, _)) in delays.iter().enumerate() {
                cx.executor().advance_clock(Duration::from_millis(u64::from(d) * 10));
                drain_anim_tasks(&mut cx);
                let frames = window.update(&mut cx, |_, w, cx| w.image_animation_debug_state(cx).1).unwrap();
                assert_eq!(frames, vec![(i + 1) % delays.len(); 1]);
            }
            assert_eq!(stream.kept_frame_count(), 12);
            assert_eq!(stream.working_bytes(), 0);
            assert!(!stream.has_cpu_pixels());
            let used = store.update(&mut cx, |s, _| s.cache.borrow().decoded_bytes());
            assert!(used <= DECODED_BUDGET_BYTES, "full.gif used={used}");
            let decodes_r1 = stream.decoded_frame_count();
            let uploads_r1 = window.update(&mut cx, |_, w, _| w.anim_atlas_upload_count()).unwrap();
            assert_eq!((decodes_r1, uploads_r1), (13, 12));
            for (i, &(d, _)) in delays.iter().enumerate() {
                cx.executor().advance_clock(Duration::from_millis(u64::from(d) * 10));
                drain_anim_tasks(&mut cx);
                let frames = window.update(&mut cx, |_, w, cx| w.image_animation_debug_state(cx).1).unwrap();
                assert_eq!(frames, vec![(i + 1) % delays.len(); 1]);
            }
            assert_eq!(stream.decoded_frame_count(), decodes_r1);
            assert_eq!(window.update(&mut cx, |_, w, _| w.anim_atlas_upload_count()).unwrap(), uploads_r1);
        }

        // (b) three.md: 3 distinct 1170x549, 36-frame GIFs (~454,647 B each) at 218x102 device px (109x51 logical @ 2x).
        {
            let mut cx = gpui::TestAppContext::single();
            let store = cx.update(|cx| ImageStore::new(WeakEntity::new_invalid(), cx));
            let delays: Vec<(u16, u8)> = (0..36)
                .map(|i| (if i % 4 == 1 { 9 } else { 8 }, (i & 1) as u8))
                .collect();
            let mut streams = Vec::new();
            let mut items = Vec::new();
            for i in 0..3u64 {
                let gif = make_compact_solid_gif(
                    1170,
                    549,
                    &delays,
                    Some(0),
                    454_647 + i as usize,
                    b'a' + i as u8,
                );
                let key = 2410 + i;
                streams.push(load_gif_into_store_sized(
                    &mut cx,
                    &store,
                    key,
                    gif,
                    218,
                    crate::imganim::DecoderPool::isolated(),
                ));
                items.push((make_gif_paint(&store, key), size(px(109.0), px(51.0))));
            }
            let window = cx.add_window(|_, _| GifSizedView(items));
            gpui::AnyWindowHandle::from(window).update(&mut cx, |_, w, cx| w.draw(cx).clear(cx)).unwrap();
            drain_anim_tasks(&mut cx);
            for (i, &(d, _)) in delays.iter().enumerate() {
                cx.executor().advance_clock(Duration::from_millis(u64::from(d) * 10));
                drain_anim_tasks(&mut cx);
                let frames = window.update(&mut cx, |_, w, cx| w.image_animation_debug_state(cx).1).unwrap();
                assert_eq!(frames, vec![(i + 1) % delays.len(); 3]);
            }
            let used = store.update(&mut cx, |s, _| s.cache.borrow().decoded_bytes());
            assert!(used <= DECODED_BUDGET_BYTES, "three.md used={used}");
            let decodes_r1: Vec<u64> = streams
                .iter()
                .map(|s| {
                    assert_eq!(s.kept_frame_count(), 36);
                    assert_eq!(s.working_bytes(), 0);
                    assert!(!s.has_cpu_pixels());
                    s.decoded_frame_count()
                })
                .collect();
            let uploads_r1 = window.update(&mut cx, |_, w, _| w.anim_atlas_upload_count()).unwrap();
            assert_eq!(decodes_r1, vec![37; 3]);
            assert_eq!(uploads_r1, 108);
            for (i, &(d, _)) in delays.iter().enumerate() {
                cx.executor().advance_clock(Duration::from_millis(u64::from(d) * 10));
                drain_anim_tasks(&mut cx);
                let frames = window.update(&mut cx, |_, w, cx| w.image_animation_debug_state(cx).1).unwrap();
                assert_eq!(frames, vec![(i + 1) % delays.len(); 3]);
            }
            for (s, before) in streams.iter().zip(decodes_r1) {
                assert_eq!(s.decoded_frame_count(), before);
            }
            assert_eq!(window.update(&mut cx, |_, w, _| w.anim_atlas_upload_count()).unwrap(), uploads_r1);
        }
    }

    #[cfg(feature = "shot")]
    #[test]
    fn dropped_stream_frees_immediately_despite_kept_row_and_replay_is_ignored() {
        struct Row(Option<gpui::RecordedImageRow>, std::rc::Rc<ImagePaint>);
        impl gpui::Render for Row {
            fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
                let row = self.0.clone();
                let paint = self.1.clone();
                gpui::canvas(|_, _, _| (), move |bounds, _, w, cx| {
                    if let Some(row) = row {
                        w.replay_image_row(&row);
                    } else {
                        paint.paint(bounds, w, cx);
                    }
                })
                .size(px(64.0))
            }
        }
        let mut cx = gpui::TestAppContext::single();
        let store = cx.update(|cx| ImageStore::new(WeakEntity::new_invalid(), cx));
        let gif = make_test_gif(64, 64, &[(10, 0), (10, 1)], Some(0));
        let stream = load_gif_into_store(&mut cx, &store, 2500, gif);
        let id = stream.image_id();
        let weak = Arc::downgrade(&stream);
        drop(stream);
        let window = cx.add_window(|_, _| Row(None, make_gif_paint(&store, 2500)));
        let row = gpui::AnyWindowHandle::from(window)
            .update(&mut cx, |_, w, cx| {
                w.draw(cx).clear(cx);
                w.record_image_row()
            })
            .unwrap();
        drain_anim_tasks(&mut cx);
        // Remove from ImageStore while RecordedImageRow is still held.
        let dropped = store.update(&mut cx, |s, _| {
            let mut dropped = Vec::new();
            s.forget_files(vec![ImageKey::DataHash(2500)], |img| dropped.push(img));
            dropped
        });
        // drain_anim_tasks has acknowledged a queue barrier after the last turn.
        assert_eq!(weak.strong_count(), 0, "kept row must not keep stream alive");
        cx.update(|cx| defer_drop_images(dropped, cx));
        cx.executor().run_until_parked();
        window
            .update(&mut cx, |view, _, cx| {
                view.0 = Some(row);
                cx.notify();
            })
            .unwrap();
        gpui::AnyWindowHandle::from(window)
            .update(&mut cx, |_, w, cx| {
                w.draw(cx).clear(cx);
                let (count, _, _, timer) = w.image_animation_debug_state(cx);
                assert_eq!((count, timer), (0, false));
                assert!(!w.has_image_frame_atlas_entry(id, 0));
            })
            .unwrap();
    }

    #[cfg(feature = "shot")]
    #[test]
    fn going_out_of_sight_releases_prefetched_frame_and_decoder() {
        use std::time::Duration;
        let mut cx = gpui::TestAppContext::single();
        let store = cx.update(|cx| ImageStore::new(WeakEntity::new_invalid(), cx));
        // 24 frames of 640x360 (> 16 MiB) so round is not kept.
        let frames: Vec<(u16, u8)> = (0..24).map(|i| (10, (i & 1) as u8)).collect();
        let gif = make_test_gif(640, 360, &frames, Some(0));
        let stream = load_gif_into_store(&mut cx, &store, 2510, gif);
        TEST_GIF_PAINTS.with(|slot| *slot.borrow_mut() = vec![make_gif_paint(&store, 2510)]);
        let window = cx.add_window(|_, _| GifPaintTestView { visible: true });
        gpui::AnyWindowHandle::from(window).update(&mut cx, |_, w, cx| w.draw(cx).clear(cx)).unwrap();
        drain_anim_tasks(&mut cx);
        assert!(stream.has_next_frame());
        assert!(stream.working_bytes() > 0);

        // Scroll out of view: prefetched frame and decoder must release immediately.
        window.update(&mut cx, |v, _, cx| { v.visible = false; cx.notify(); }).unwrap();
        gpui::AnyWindowHandle::from(window).update(&mut cx, |_, w, cx| w.draw(cx).clear(cx)).unwrap();
        cx.executor().run_until_parked();
        assert!(!stream.has_next_frame());
        assert_eq!(stream.working_bytes(), 0);

        // Bring back and hide the window: also releases prefetched frame and decoder.
        window.update(&mut cx, |v, _, cx| { v.visible = true; cx.notify(); }).unwrap();
        gpui::AnyWindowHandle::from(window).update(&mut cx, |_, w, cx| w.draw(cx).clear(cx)).unwrap();
        drain_anim_tasks(&mut cx);
        assert!(stream.has_next_frame());
        cx.simulate_window_visibility_change(window.into(), gpui::WindowVisibility::Hidden);
        cx.executor().run_until_parked();
        assert!(!stream.has_next_frame());
        assert_eq!(stream.working_bytes(), 0);
        cx.executor().advance_clock(Duration::from_millis(200));
        TEST_GIF_PAINTS.with(|slot| slot.borrow_mut().clear());
    }

    #[cfg(feature = "shot")]
    #[test]
    fn cancelled_request_does_not_queue_duplicate_work_or_corrupt_new_request() {
        use std::time::Duration;
        let mut cx = gpui::TestAppContext::single();
        let store = cx.update(|cx| ImageStore::new(WeakEntity::new_invalid(), cx));
        // Frame 2 lasts 5000 ms so showing it after gen 2 finishes does not immediately prefetch frame 0.
        let gif = make_test_gif(32, 32, &[(10, 0), (10, 1), (500, 0)], Some(0));
        let stream = load_gif_into_store(&mut cx, &store, 2520, gif);
        let (started, release) = hold_decode(&stream);
        TEST_GIF_PAINTS.with(|slot| *slot.borrow_mut() = vec![make_gif_paint(&store, 2520)]);
        let window = cx.add_window(|_, _| GifPaintTestView { visible: true });
        gpui::AnyWindowHandle::from(window).update(&mut cx, |_, w, cx| w.draw(cx).clear(cx)).unwrap();
        started.recv_timeout(DECODE_TIMEOUT).unwrap();
        // Cancel the first request and resume while the worker is still busy.
        cx.update(|cx| cx.set_reduce_motion(true));
        cx.executor().advance_clock(Duration::from_millis(200));
        cx.update(|cx| cx.set_reduce_motion(false));
        gpui::AnyWindowHandle::from(window).update(&mut cx, |_, w, cx| w.draw(cx).clear(cx)).unwrap();
        assert!(stream.worker_busy());
        assert!(!stream.has_next_frame());
        let before_release = stream.decoded_frame_count();
        release.send(()).unwrap();
        drain_anim_tasks(&mut cx);
        assert_eq!(stream.current_frame_index(), 0);
        for expected in [1, 2] {
            cx.executor().advance_clock(Duration::from_millis(100));
            drain_anim_tasks(&mut cx);
            assert_eq!(stream.current_frame_index(), expected);
        }
        // One cancelled raw decode, then a single pass through 0, 1 and 2.
        assert_eq!(stream.decoded_frame_count(), before_release + 1 + 3);
        assert_eq!(stream.current_frame_index(), 2);
        assert_eq!(stream.shown_sample(), Some(((32, 32), [0, 0, 0, 255])));
        TEST_GIF_PAINTS.with(|slot| slot.borrow_mut().clear());
    }

    #[cfg(feature = "shot")]
    #[test]
    fn two_large_rounds_do_not_collect_and_thrash_each_other() {
        check_round_pair(640, 360, 11);
        check_round_pair(896, 512, 8);
    }

    #[cfg(feature = "shot")]
    fn check_round_pair(width: u16, height: u16, count: usize) {
        use std::time::Duration;
        let mut cx = gpui::TestAppContext::single();
        let store = cx.update(|cx| ImageStore::new(WeakEntity::new_invalid(), cx));
        // The 896x512 pair has space for one round and one current frame only.
        let frames: Vec<(u16, u8)> = (0..count).map(|i| (10, (i & 1) as u8)).collect();
        let gif = make_compact_solid_gif(width, height, &frames, Some(0), 0, b'k');
        let a = load_gif_into_store(&mut cx, &store, 2530, gif.clone());
        let b = load_gif_into_store(&mut cx, &store, 2531, gif);
        TEST_GIF_PAINTS.with(|slot| *slot.borrow_mut() = vec![
            make_gif_paint(&store, 2530), make_gif_paint(&store, 2531),
        ]);
        let window = cx.add_window(|_, _| GifPaintTestView { visible: true });
        gpui::AnyWindowHandle::from(window).update(&mut cx, |_, w, cx| w.draw(cx).clear(cx)).unwrap();
        drain_anim_tasks(&mut cx);
        let kept_flags = (a.kept_frame_count() > 0, b.kept_frame_count() > 0);
        assert_eq!(usize::from(kept_flags.0) + usize::from(kept_flags.1), 1);
        let (keeper, streamer) = if kept_flags.0 { (a, b) } else { (b, a) };
        for step in 1..=2 * count {
            cx.executor().advance_clock(Duration::from_millis(100));
            drain_anim_tasks(&mut cx);
            assert_eq!(streamer.kept_frame_count(), 0, "second round must not collect and discard");
            assert_eq!(keeper.kept_frame_count(), (step + 1).min(count));
            assert_eq!(keeper.current_frame_index(), step % count);
            assert_eq!(streamer.current_frame_index(), step % count);
        }
        assert_eq!(keeper.kept_frame_count(), count);
        assert_eq!(keeper.working_bytes(), 0);
        assert!(store.update(&mut cx, |s, _| s.cache.borrow().decoded_bytes()) <= DECODED_BUDGET_BYTES);
        TEST_GIF_PAINTS.with(|slot| slot.borrow_mut().clear());
    }

    #[test]
    fn reserved_overscan_rows_are_evicted_when_over_budget() {
        let mut store = test_store(WakeTarget::Main, MAIN_PARSED_SVG_CAP);
        let make = |id: u64, row: usize| {
            let img = Arc::new(RenderImage::new(vec![image::Frame::new(
                image::RgbaImage::from_pixel(1536, 1536, image::Rgba([10, 20, 30, 255])),
            )]));
            let key = ImageKey::DataHash(id);
            (key, row, img)
        };
        let (k_vis, r_vis, i_vis) = make(2540, 1);
        let (k_over, r_over, i_over) = make(2541, 2);
        // Each 1536x1536 RGBA image is 9 MiB: both together exceed 16 MiB.
        let _ = store.finish_paint_frame(1, None);
        store.begin_paint_frame(1);
        for (k, r, img) in [(&k_vis, r_vis, i_vis), (&k_over, r_over, i_over)] {
            store.cache.borrow_mut().entries.insert(
                k.clone(),
                Entry::Loading { waiters: HashSet::from([r]), meta: None, _task: Task::ready(()) },
            );
            store.apply_load(
                k.clone(),
                Ok((DecodedImage::Raster(img), ImageMeta::Raster { nat_w: 1536, nat_h: 1536, density: 1.0 }, 1536)),
                |_| {},
            );
            store.cache.borrow_mut().record_row_entry(r, k);
        }
        // Row 1 is visible, row 2 only prepared (overscan). A picture that has
        // just arrived stays for the frame it arrived in and the next one.
        let _ = store.finish_paint_frame_with_retained(1, Some(1..2), Some(2..3));
        assert!(matches!(store.peek(&k_over), ImageLookup::Loaded(_, _)));
        for _ in 0..2 {
            store.begin_paint_frame(1);
            let _ = store.finish_paint_frame_with_retained(1, Some(1..2), Some(2..3));
        }
        assert!(matches!(store.peek(&k_vis), ImageLookup::Loaded(_, _)));
        assert!(matches!(store.peek(&k_over), ImageLookup::Unloaded(Some(_))));
    }

    #[cfg(feature = "shot")]
    #[test]
    fn slow_decoder_advances_every_frame_over_three_rounds_without_redecoding() {
        use std::sync::Mutex as StdMutex;
        use std::sync::atomic::{AtomicBool, Ordering};
        use std::time::Duration;
        let mut cx = gpui::TestAppContext::single();
        // Preview budget (4 MiB): 3 frames of 800x600 (1.92 MB each, 5.76 MB round) never keep the round.
        let store = cx.update(|cx| {
            ImageStore::new_with_target(
                ImageOwner::Editor(WeakEntity::new_invalid()),
                WakeTarget::Preview,
                cx,
            )
        });
        // 3 frames, 20 ms each.
        let gif = make_compact_solid_gif(800, 600, &[(2, 0), (2, 1), (2, 0)], Some(0), 0, b's');
        let stream = load_gif_into_store(&mut cx, &store, 2550, gif);
        let (arrived_tx, arrived_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        let arrived_tx = StdMutex::new(arrived_tx);
        let release_rx = StdMutex::new(release_rx);
        let done = Arc::new(AtomicBool::new(false));
        let done_hook = Arc::clone(&done);
        stream.on_decode_each(move || {
            if done_hook.load(Ordering::Relaxed) {
                return;
            }
            arrived_tx.lock().unwrap().send(()).unwrap();
            release_rx.lock().unwrap().recv_timeout(DECODE_TIMEOUT).expect("release frame");
        });
        TEST_GIF_PAINTS.with(|slot| *slot.borrow_mut() = vec![make_gif_paint(&store, 2550)]);
        let window = cx.add_window(|_, _| GifPaintTestView { visible: true });
        gpui::AnyWindowHandle::from(window).update(&mut cx, |_, w, cx| w.draw(cx).clear(cx)).unwrap();
        let expected_seq = [1usize, 2, 0, 1, 2, 0, 1, 2, 0];
        let mut shown = Vec::new();
        for expected in expected_seq {
            arrived_rx.recv_timeout(DECODE_TIMEOUT).unwrap();
            // Simulate decoder taking 40 ms (> 20 ms frame delay).
            cx.executor().advance_clock(Duration::from_millis(40));
            release_tx.send(()).unwrap();
            stream.wait_for_decode(DECODE_TIMEOUT);
            cx.executor().run_until_parked();
            assert_eq!(stream.current_frame_index(), expected);
            shown.push(stream.current_frame_index());
        }
        // The first picture and one per step; the frame after them still waits at the gate.
        let decoded = stream.decoded_frame_count();
        done.store(true, Ordering::Relaxed);
        stream.clear_decode_hook();
        let _ = release_tx.send(());
        drain_anim_tasks(&mut cx);
        assert_eq!(shown, expected_seq);
        assert_eq!(decoded, 11); // poster, replayed frame zero, nine advances
        TEST_GIF_PAINTS.with(|slot| slot.borrow_mut().clear());
    }

    #[cfg(feature = "shot")]
    #[test]
    fn long_frame_delay_prefetches_near_due_not_immediately() {
        use std::time::Duration;
        let mut cx = gpui::TestAppContext::single();
        let store = cx.update(|cx| ImageStore::new(WeakEntity::new_invalid(), cx));
        // Frame 0 lasts 5000 ms (500 cs).
        let gif = make_test_gif(32, 32, &[(500, 0), (10, 1)], Some(0));
        let stream = load_gif_into_store(&mut cx, &store, 2560, gif);
        TEST_GIF_PAINTS.with(|slot| *slot.borrow_mut() = vec![make_gif_paint(&store, 2560)]);
        let window = cx.add_window(|_, _| GifPaintTestView { visible: true });
        gpui::AnyWindowHandle::from(window).update(&mut cx, |_, w, cx| w.draw(cx).clear(cx)).unwrap();
        drain_anim_tasks(&mut cx);
        assert_eq!(stream.decoded_frame_count(), 1, "must not prefetch 5 s ahead");
        assert!(!stream.has_next_frame());

        cx.executor().advance_clock(Duration::from_millis(4910));
        drain_anim_tasks(&mut cx);
        assert!(stream.has_next_frame(), "must prefetch near due time");

        cx.executor().advance_clock(Duration::from_millis(90));
        drain_anim_tasks(&mut cx);
        assert_eq!(stream.current_frame_index(), 1);
        TEST_GIF_PAINTS.with(|slot| slot.borrow_mut().clear());
    }

    #[cfg(feature = "shot")]
    #[test]
    fn corrupt_lzw_in_complete_subblocks_stops_on_last_good_frame() {
        use std::time::Duration;
        let mut gif = make_test_gif(2, 2, &[(10, 0), (10, 1), (10, 0)], Some(0));
        // Walk to the last 0x2C image descriptor and corrupt its LZW payload while keeping sub-blocks and 0x3B intact.
        let mut pos = 13usize;
        if gif[10] & 0x80 != 0 {
            pos += 3usize << ((gif[10] & 0x07) + 1);
        }
        let mut last_lzw_byte = None;
        while pos < gif.len() {
            match gif[pos] {
                0x3B => break,
                0x21 => {
                    pos += 2;
                    while pos < gif.len() && gif[pos] != 0 {
                        pos += 1 + gif[pos] as usize;
                    }
                    pos += 1;
                }
                0x2C => {
                    let local_packed = gif[pos + 9];
                    pos += 10;
                    if local_packed & 0x80 != 0 {
                        pos += 3usize << ((local_packed & 0x07) + 1);
                    }
                    pos += 1; // min code size
                    if gif[pos] > 0 {
                        last_lzw_byte = Some(pos + 1);
                    }
                    while pos < gif.len() && gif[pos] != 0 {
                        pos += 1 + gif[pos] as usize;
                    }
                    pos += 1;
                }
                _ => break,
            }
        }
        let idx = last_lzw_byte.expect("last frame LZW byte");
        gif[idx] = 0xFF;
        // Header parser still sees all 3 frames and Infinite repeat.
        let header = crate::imganim::parse_gif_header(&gif).expect("header");
        assert_eq!(header.timeline.len(), 3);
        assert_eq!(header.repeat, gpui::ImageRepeat::Infinite);

        let mut cx = gpui::TestAppContext::single();
        let store = cx.update(|cx| ImageStore::new(WeakEntity::new_invalid(), cx));
        let stream = load_gif_into_store(&mut cx, &store, 2570, gif);
        TEST_GIF_PAINTS.with(|slot| *slot.borrow_mut() = vec![make_gif_paint(&store, 2570)]);
        let window = cx.add_window(|_, _| GifPaintTestView { visible: true });
        gpui::AnyWindowHandle::from(window).update(&mut cx, |_, w, cx| w.draw(cx).clear(cx)).unwrap();
        drain_anim_tasks(&mut cx);
        cx.executor().advance_clock(Duration::from_millis(100));
        drain_anim_tasks(&mut cx);
        assert_eq!(stream.current_frame_index(), 1);
        assert_eq!(stream.repeat(), gpui::ImageRepeat::Finite(1));
        assert!(stream.only_current());
        TEST_GIF_PAINTS.with(|slot| slot.borrow_mut().clear());
    }

    #[cfg(feature = "shot")]
    #[test]
    fn failed_resize_stops_retrying_and_keeps_last_good_frame() {
        let mut cx = gpui::TestAppContext::single();
        let store = cx.update(|cx| ImageStore::new(WeakEntity::new_invalid(), cx));
        let gif = make_test_gif(400, 100, &[(10, 0), (10, 1), (10, 0)], Some(0));
        let stream = load_gif_into_store(&mut cx, &store, 2581, gif);
        stream.set_force_resize_fail(true);
        let paint = make_gif_paint(&store, 2581);
        let window = cx.add_window(|_, _| GifSizedView(vec![(paint, size(px(80.0), px(20.0)))]));
        gpui::AnyWindowHandle::from(window).update(&mut cx, |_, w, cx| w.draw(cx).clear(cx)).unwrap();
        drain_anim_tasks(&mut cx);
        assert_eq!(stream.current_size(), (400, 100));
        let decodes_after_fail = stream.decoded_frame_count();
        assert_eq!(decodes_after_fail, 3);
        gpui::AnyWindowHandle::from(window).update(&mut cx, |_, w, cx| w.draw(cx).clear(cx)).unwrap();
        drain_anim_tasks(&mut cx);
        assert_eq!(stream.decoded_frame_count(), decodes_after_fail, "must not retry failed resize forever");
    }

    #[cfg(feature = "shot")]
    #[test]
    fn two_windows_at_different_sizes_share_largest_decode() {
        use std::time::Duration;
        let mut cx = gpui::TestAppContext::single();
        let store = cx.update(|cx| ImageStore::new(WeakEntity::new_invalid(), cx));
        let gif = make_test_gif(400, 100, &[(10, 0), (10, 1), (10, 0)], Some(0));
        let stream = load_gif_into_store(&mut cx, &store, 2590, gif);
        let (started, release) = hold_decode(&stream);
        let w_large = cx.add_window(|_, _| GifSizedView(vec![(make_gif_paint(&store, 2590), size(px(200.0), px(50.0)))]));
        gpui::AnyWindowHandle::from(w_large).update(&mut cx, |_, w, cx| w.draw(cx).clear(cx)).unwrap();
        started.recv_timeout(DECODE_TIMEOUT).unwrap();
        let w_small = cx.add_window(|_, _| GifSizedView(vec![(make_gif_paint(&store, 2590), size(px(80.0), px(20.0)))]));
        gpui::AnyWindowHandle::from(w_large).update(&mut cx, |_, w, cx| w.draw(cx).clear(cx)).unwrap();
        gpui::AnyWindowHandle::from(w_small).update(&mut cx, |_, w, cx| w.draw(cx).clear(cx)).unwrap();
        release.send(()).unwrap();
        drain_anim_tasks(&mut cx);
        assert_eq!(stream.current_size(), (400, 100));
        assert!(!stream.has_cpu_pixels());
        cx.executor().advance_clock(Duration::from_millis(100));
        drain_anim_tasks(&mut cx);
        assert_eq!(stream.current_size(), (400, 100));
        assert_eq!(w_large.update(&mut cx, |_, w, cx| w.image_animation_debug_state(cx).1).unwrap(), vec![1]);
        assert_eq!(w_small.update(&mut cx, |_, w, cx| w.image_animation_debug_state(cx).1).unwrap(), vec![1]);
        cx.simulate_window_visibility_change(w_large.into(), gpui::WindowVisibility::Hidden);
        for expected in [2, 0] {
            cx.executor().advance_clock(Duration::from_millis(100));
            drain_anim_tasks(&mut cx);
            assert_eq!(w_small.update(&mut cx, |_, w, cx| w.image_animation_debug_state(cx).1).unwrap(), vec![expected]);
        }
        assert_eq!(stream.current_size(), (160, 40));
    }

    #[cfg(feature = "shot")]
    #[test]
    fn device_recovery_redecodes_and_reuploads_after_cpu_pixels_freed() {
        for reduced in [false, true] {
            let mut cx = gpui::TestAppContext::single();
            if reduced {
                cx.update(|cx| cx.set_reduce_motion(true));
            }
            let store = cx.update(|cx| ImageStore::new(WeakEntity::new_invalid(), cx));
            let gif = make_test_gif(64, 64, &[(10, 0), (10, 1)], Some(0));
            let stream = load_gif_into_store(&mut cx, &store, 2600, gif);
            let id = stream.image_id();
            TEST_GIF_PAINTS.with(|slot| *slot.borrow_mut() = vec![make_gif_paint(&store, 2600)]);
            let window = cx.add_window(|_, _| GifPaintTestView { visible: true });
            gpui::AnyWindowHandle::from(window).update(&mut cx, |_, w, cx| w.draw(cx).clear(cx)).unwrap();
            drain_anim_tasks(&mut cx);
            assert!(window.update(&mut cx, |_, w, _| w.has_image_frame_atlas_entry(id, 0)).unwrap());
            assert!(!stream.has_cpu_pixels());
            let before_decodes = stream.decoded_frame_count();
            // Simulate GPU device loss clearing the atlas entry behind AnimAtlasState's back.
            window.update(&mut cx, |_, w, _| w.clear_anim_atlas_for_test(id)).unwrap();
            assert!(!window.update(&mut cx, |_, w, _| w.has_image_frame_atlas_entry(id, 0)).unwrap());
            if reduced {
                window.update(&mut cx, |_, w, _| w.fail_next_anim_upload()).unwrap();
            }
            gpui::AnyWindowHandle::from(window).update(&mut cx, |_, w, cx| w.draw(cx).clear(cx)).unwrap();
            drain_anim_tasks(&mut cx);
            if reduced {
                assert!(!window.update(&mut cx, |_, w, _| w.has_image_frame_atlas_entry(id, 0)).unwrap());
                cx.executor().advance_clock(std::time::Duration::from_millis(250));
                drain_anim_tasks(&mut cx);
            }
            assert!(stream.decoded_frame_count() > before_decodes, "must re-decode after atlas loss");
            assert!(window.update(&mut cx, |_, w, _| w.has_image_frame_atlas_entry(id, 0)).unwrap());
            assert!(!stream.has_cpu_pixels());
            TEST_GIF_PAINTS.with(|slot| slot.borrow_mut().clear());
        }
    }

    #[cfg(feature = "shot")]
    #[test]
    fn an_evicted_overscan_row_reenters_image_lookup_when_scrolled_back() {
        struct Rows(Rc<ImagePaint>, gpui::UniformListScrollHandle);
        impl gpui::Render for Rows {
            fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
                let picture = self.0.clone();
                div().size_full().bg(gpui::white()).child(
                    gpui::uniform_list("pictures", 32, move |range, _, _| {
                        range.map(|i| {
                            let picture = picture.clone();
                            gpui::canvas(|_, _, _| (), move |bounds, _, w, cx| {
                                if i == 0 {
                                    picture.paint(bounds, w, cx);
                                }
                            }).size(px(32.0))
                        }).collect()
                    }).track_scroll(&self.1).w(px(32.0)).h(px(64.0))
                )
            }
        }
        for animated in [true, false] {
            let mut cx = gpui::TestAppContext::single();
            let store = cx.update(|cx| ImageStore::new(WeakEntity::new_invalid(), cx));
            let key = ImageKey::DataHash(2620);
            let load = |cx: &mut gpui::TestAppContext| {
                if animated {
                    let gif = make_test_gif(64, 64, &[(10, 0), (10, 1)], Some(0));
                    return load_gif_into_store(cx, &store, 2620, gif).image_id();
                }
                store.update(cx, |s, cx| {
                    let img = Arc::new(RenderImage::new(vec![image::Frame::new(image::RgbaImage::new(64, 64))]));
                    let id = img.id;
                    s.cache.borrow_mut().entries.insert(key.clone(), Entry::Loading {
                        meta: None, waiters: HashSet::from([0]), _task: Task::ready(()),
                    });
                    s.finish_load(key.clone(), Ok((DecodedImage::Raster(img),
                        ImageMeta::Raster { nat_w: 64, nat_h: 64, density: 1.0 }, 64)), cx);
                    id
                })
            };
            let id = load(&mut cx);
            let window = cx.add_window(|w, _| {
                w.activate_window();
                w.set_view_retention(true);
                w.set_scroll_layers(true);
                w.record_picture_rows_for_test(false);
                Rows(make_gif_paint(&store, 2620), gpui::UniformListScrollHandle::new())
            });
            let draw = |cx: &mut gpui::TestAppContext| {
                gpui::AnyWindowHandle::from(window).update(cx, |_, w, cx| w.draw(cx).clear(cx)).unwrap();
                drain_anim_tasks(cx);
            };
            window.update(&mut cx, |_, _, cx| cx.notify()).unwrap();
            draw(&mut cx);
            assert!(window.update(&mut cx, |_, w, _| w.has_picture_row(id)).unwrap(), "initial {animated}");
            window.update(&mut cx, |rows, w, cx| {
                w.record_picture_rows_for_test(true);
                rows.1.scroll_to_item(1, gpui::ScrollStrategy::Top);
                cx.notify();
            }).unwrap();
            draw(&mut cx);
            assert!(window.update(&mut cx, |_, w, _| w.has_picture_row(id)).unwrap(), "recorded {animated}");
            store.update(&mut cx, |s, cx| {
                let mut dropped = Vec::new();
                let mut cache = s.cache.borrow_mut();
                let held = match cache.entries.get(&key) {
                    Some(Entry::Loaded { image: ImageContent::Animated(stream), .. }) => Some(stream.clone()),
                    _ => None,
                };
                cache.begin_paint_frame(1);
                cache.begin_paint_frame(1);
                cache.add_static_bytes(DECODED_BUDGET_BYTES);
                cache.evict_over_budget_with(None, &s.raster_queue, |img| dropped.push(img));
                cache.sub_static_bytes(DECODED_BUDGET_BYTES);
                assert!(matches!(cache.entries.get(&key), Some(Entry::Evicted { .. })));
                if let Some(old) = held {
                    assert!(!gpui::AnimatedImageSource::is_valid(old.as_ref()));
                }
                drop(cache);
                defer_drop_images(dropped, cx);
            });
            cx.run_until_parked();
            assert!(!window.update(&mut cx, |_, w, _| w.has_picture_row(id)).unwrap());
            window.update(&mut cx, |rows, w, cx| {
                w.record_picture_rows_for_test(true);
                rows.1.scroll_to_item(0, gpui::ScrollStrategy::Top);
                cx.notify();
            }).unwrap();
            draw(&mut cx);
            assert!(store.update(&mut cx, |s, _| !matches!(s.peek(&key), ImageLookup::Unloaded(_))));
            let replacement = load(&mut cx);
            window.update(&mut cx, |_, w, cx| {
                w.record_picture_rows_for_test(false);
                cx.notify();
            }).unwrap();
            draw(&mut cx);
            assert!(window.update(&mut cx, |_, w, _| w.has_picture_row(replacement)).unwrap());
        }
    }
}
