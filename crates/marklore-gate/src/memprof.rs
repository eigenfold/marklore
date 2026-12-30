//! Shot-only tagged counting allocator, OS memory query, and subsystem
//! memory breakdown for diagnosing footprint (`mem-stats` / `mem-assert-*`).

#[allow(dead_code)]
pub const TAG_OTHER: u8 = 0;
#[allow(dead_code)]
pub const TAG_FONTS: u8 = 1;
#[allow(dead_code)]
pub const TAG_IMAGES: u8 = 2;
#[allow(dead_code)]
pub const TAG_DIAGRAMS: u8 = 3;
#[allow(dead_code)]
pub const TAG_MATH: u8 = 4;
#[allow(dead_code)]
pub const TAG_LAYOUT: u8 = 5;
#[allow(dead_code)]
pub const TAG_DOCS_UNDO: u8 = 6;
#[allow(dead_code)]
pub const TAG_INDEX: u8 = 7;
#[allow(dead_code)]
pub const TAG_PREVIEW: u8 = 8;
#[allow(dead_code)]
pub const TAG_GPUI: u8 = 9;

#[cfg(feature = "shot")]
mod inner {
    use std::alloc::{GlobalAlloc, Layout, System};
    use std::cell::Cell;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use gpui::{App, Window};

    use crate::shell::Shell;

    pub const NUM_TAGS: usize = 10;
    pub const TAG_NAMES: [&str; NUM_TAGS] = [
        "other",
        "fonts",
        "images",
        "diagrams",
        "math",
        "layout",
        "docs_undo",
        "index",
        "preview",
        "gpui",
    ];

    static LIVE_TAG: [AtomicUsize; NUM_TAGS] = [const { AtomicUsize::new(0) }; NUM_TAGS];
    static PEAK_TAG: [AtomicUsize; NUM_TAGS] = [const { AtomicUsize::new(0) }; NUM_TAGS];
    static LIVE_TOTAL: AtomicUsize = AtomicUsize::new(0);
    static PEAK_TOTAL: AtomicUsize = AtomicUsize::new(0);

    thread_local! {
        static CURRENT_TAG: Cell<u8> = const { Cell::new(0) };
    }

    pub struct TagGuard(u8);

    impl Drop for TagGuard {
        fn drop(&mut self) {
            let prev = self.0;
            let _ = CURRENT_TAG.try_with(|c| c.set(prev));
        }
    }

    #[inline]
    pub fn scope(tag: u8) -> TagGuard {
        let clamped = if (tag as usize) < NUM_TAGS { tag } else { 0 };
        let prev = CURRENT_TAG
            .try_with(|c| {
                let old = c.get();
                c.set(clamped);
                old
            })
            .unwrap_or(0);
        TagGuard(prev)
    }

    #[inline]
    fn current_tag() -> usize {
        CURRENT_TAG.try_with(|c| c.get() as usize).unwrap_or(0).min(NUM_TAGS - 1)
    }

    #[inline]
    fn record_add(tag: usize, bytes: usize) {
        let next_tag = LIVE_TAG[tag].fetch_add(bytes, Ordering::Relaxed) + bytes;
        let _ = PEAK_TAG[tag].fetch_max(next_tag, Ordering::Relaxed);
        let next_tot = LIVE_TOTAL.fetch_add(bytes, Ordering::Relaxed) + bytes;
        let _ = PEAK_TOTAL.fetch_max(next_tot, Ordering::Relaxed);
    }

    #[inline]
    fn record_sub(tag: usize, bytes: usize) {
        let _ = LIVE_TAG[tag].try_update(Ordering::Relaxed, Ordering::Relaxed, |v| {
            Some(v.saturating_sub(bytes))
        });
        let _ = LIVE_TOTAL.try_update(Ordering::Relaxed, Ordering::Relaxed, |v| {
            Some(v.saturating_sub(bytes))
        });
    }

    pub struct CountingAlloc;

    const META_BYTES: usize = std::mem::size_of::<usize>() * 2;

    #[inline]
    fn header_bytes(layout: Layout) -> usize {
        layout.align().max(META_BYTES)
    }

    #[inline]
    unsafe fn write_meta(user_ptr: *mut u8, hdr: usize, tag: usize) {
        // SAFETY: Caller guarantees `user_ptr` lies `hdr >= META_BYTES` bytes past the start of an
        // allocation aligned to at least `align_of::<usize>()` (`META_BYTES = 2 * size_of::<usize>()`).
        unsafe {
            let meta = user_ptr.sub(META_BYTES);
            meta.cast::<usize>().write(hdr);
            meta.add(std::mem::size_of::<usize>()).cast::<usize>().write(tag);
        }
    }

    /// The header and the system allocation start before the pointer the caller got from
    /// `__rust_alloc`, which the compiler takes to be the start of the allocation. Once fat
    /// LTO inlines `dealloc` next to that call, stepping back looks like leaving the
    /// allocation: the macOS build then dropped every normal return from zed-font-kit's
    /// `find_best_match`, which ran past its vector and panicked at start. `black_box`
    /// keeps the compiler from tracing the pointer back to that call.
    #[inline]
    fn untraced(user_ptr: *mut u8) -> *mut u8 {
        std::hint::black_box(user_ptr)
    }

    #[inline]
    unsafe fn read_meta(user_ptr: *const u8) -> (usize, usize) {
        // SAFETY: Caller guarantees `user_ptr` was returned by `CountingAlloc` with a non-zero layout,
        // so `META_BYTES` bytes immediately before it hold the initialized `(hdr, tag)` header.
        unsafe {
            let meta = user_ptr.sub(META_BYTES);
            let hdr = meta.cast::<usize>().read();
            let tag = meta.add(std::mem::size_of::<usize>()).cast::<usize>().read();
            (hdr, tag.min(NUM_TAGS - 1))
        }
    }

    // SAFETY: Non-zero allocations prepend a `hdr`-byte header (`hdr = layout.align().max(META_BYTES)`)
    // storing `(hdr, tag)` right before the returned pointer, which preserves `layout.align()` because
    // `hdr` is a power of two >= `layout.align()`. Zero-size allocations pass straight through to `System`.
    unsafe impl GlobalAlloc for CountingAlloc {
        unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
            if layout.size() == 0 {
                // SAFETY: Caller upholds `GlobalAlloc::alloc`'s layout preconditions for `System`.
                return unsafe { System.alloc(layout) };
            }
            let hdr = header_bytes(layout);
            let Some(total) = layout.size().checked_add(hdr) else {
                return std::ptr::null_mut();
            };
            let Ok(padded) = Layout::from_size_align(total, hdr) else {
                return std::ptr::null_mut();
            };
            // SAFETY: `padded` is validated with non-zero size `total = layout.size() + hdr`.
            let base = unsafe { System.alloc(padded) };
            if base.is_null() {
                return base;
            }
            let tag = current_tag();
            // SAFETY: `base` has at least `hdr + layout.size()` bytes with alignment `hdr >= META_BYTES`.
            let user = unsafe {
                let user = base.add(hdr);
                write_meta(user, hdr, tag);
                user
            };
            record_add(tag, layout.size());
            user
        }

        unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
            if layout.size() == 0 {
                // SAFETY: Caller upholds `GlobalAlloc::alloc_zeroed`'s layout preconditions for `System`.
                return unsafe { System.alloc_zeroed(layout) };
            }
            let hdr = header_bytes(layout);
            let Some(total) = layout.size().checked_add(hdr) else {
                return std::ptr::null_mut();
            };
            let Ok(padded) = Layout::from_size_align(total, hdr) else {
                return std::ptr::null_mut();
            };
            // SAFETY: `padded` is validated with non-zero size `total = layout.size() + hdr`.
            let base = unsafe { System.alloc_zeroed(padded) };
            if base.is_null() {
                return base;
            }
            let tag = current_tag();
            // SAFETY: `base` has at least `hdr + layout.size()` bytes with alignment `hdr >= META_BYTES`.
            let user = unsafe {
                let user = base.add(hdr);
                write_meta(user, hdr, tag);
                user
            };
            record_add(tag, layout.size());
            user
        }

        unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
            if layout.size() == 0 {
                // SAFETY: Zero-size allocations were forwarded to `System::alloc` without a header.
                unsafe { System.dealloc(ptr, layout) };
                return;
            }
            let ptr = untraced(ptr);
            // SAFETY: `ptr` came from `CountingAlloc` with matching non-zero `layout`, so `read_meta`
            // recovers the exact `hdr` and `padded` layout passed to `System::alloc`.
            let (base, padded, tag) = unsafe {
                let (hdr, tag) = read_meta(ptr);
                let base = ptr.sub(hdr);
                let padded = Layout::from_size_align_unchecked(layout.size() + hdr, hdr);
                (base, padded, tag)
            };
            record_sub(tag, layout.size());
            // SAFETY: `base` and `padded` match the original `System::alloc` / `realloc` call.
            unsafe { System.dealloc(base, padded) };
        }

        unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
            if layout.size() == 0 {
                // SAFETY: Zero-size allocations were forwarded to `System` without a header.
                return unsafe { System.realloc(ptr, layout, new_size) };
            }
            if new_size == 0 {
                return std::ptr::null_mut();
            }
            let ptr = untraced(ptr);
            // SAFETY: `ptr` came from `CountingAlloc` with matching non-zero `layout`, so `read_meta`
            // recovers the exact `hdr` and `old_padded` layout passed to `System::alloc`.
            let (hdr, tag, old_base, old_padded) = unsafe {
                let (hdr, tag) = read_meta(ptr);
                let old_base = ptr.sub(hdr);
                let old_padded = Layout::from_size_align_unchecked(layout.size() + hdr, hdr);
                (hdr, tag, old_base, old_padded)
            };
            let Some(new_total) = new_size.checked_add(hdr) else {
                return std::ptr::null_mut();
            };
            if Layout::from_size_align(new_total, hdr).is_err() {
                return std::ptr::null_mut();
            }
            // SAFETY: `old_base`/`old_padded` match the original system allocation, and `new_total`
            // is non-zero and valid for alignment `hdr` (`Layout::from_size_align` succeeded).
            let new_base = unsafe { System.realloc(old_base, old_padded, new_total) };
            if new_base.is_null() {
                return new_base;
            }
            if new_size >= layout.size() {
                record_add(tag, new_size - layout.size());
            } else {
                record_sub(tag, layout.size() - new_size);
            }
            // SAFETY: `new_base` holds at least `hdr + new_size` bytes with alignment `hdr >= META_BYTES`.
            unsafe {
                let new_user = new_base.add(hdr);
                write_meta(new_user, hdr, tag);
                new_user
            }
        }
    }

    #[global_allocator]
    static ALLOC: CountingAlloc = CountingAlloc;

    pub fn heap_live_bytes() -> usize {
        LIVE_TOTAL.load(Ordering::Relaxed)
    }

    pub fn heap_peak_bytes() -> usize {
        PEAK_TOTAL.load(Ordering::Relaxed)
    }

    pub fn tag_live_bytes(tag: u8) -> usize {
        LIVE_TAG.get(tag as usize).map_or(0, |a| a.load(Ordering::Relaxed))
    }

    pub fn tag_peak_bytes(tag: u8) -> usize {
        PEAK_TAG.get(tag as usize).map_or(0, |a| a.load(Ordering::Relaxed))
    }

    #[derive(Default, Clone, Copy, Debug)]
    pub struct OsMemInfo {
        pub private_bytes: usize,
        pub working_set_bytes: usize,
        pub peak_working_set_bytes: usize,
    }

    #[cfg(windows)]
    pub fn os_mem_info() -> OsMemInfo {
        #[repr(C)]
        #[derive(Default)]
        struct ProcessMemoryCountersEx {
            cb: u32,
            page_fault_count: u32,
            peak_working_set_size: usize,
            working_set_size: usize,
            quota_peak_paged_pool_usage: usize,
            quota_paged_pool_usage: usize,
            quota_peak_non_paged_pool_usage: usize,
            quota_non_paged_pool_usage: usize,
            pagefile_usage: usize,
            peak_pagefile_usage: usize,
            private_usage: usize,
        }
        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn GetCurrentProcess() -> *mut std::ffi::c_void;
            fn K32GetProcessMemoryInfo(
                process: *mut std::ffi::c_void,
                ppsmem_counters: *mut ProcessMemoryCountersEx,
                cb: u32,
            ) -> i32;
        }
        let mut pmc = ProcessMemoryCountersEx {
            cb: std::mem::size_of::<ProcessMemoryCountersEx>() as u32,
            ..Default::default()
        };
        // SAFETY: `GetCurrentProcess` returns the pseudo-handle for this process; `pmc` matches
        // `PROCESS_MEMORY_COUNTERS_EX` with `cb` set to its exact byte size.
        let ok = unsafe { K32GetProcessMemoryInfo(GetCurrentProcess(), &mut pmc, pmc.cb) };
        if ok != 0 {
            OsMemInfo {
                private_bytes: pmc.private_usage,
                working_set_bytes: pmc.working_set_size,
                peak_working_set_bytes: pmc.peak_working_set_size,
            }
        } else {
            OsMemInfo::default()
        }
    }

    #[cfg(not(windows))]
    pub fn os_mem_info() -> OsMemInfo {
        let mut out = OsMemInfo::default();
        if let Ok(status) = std::fs::read_to_string("/proc/self/status") {
            for line in status.lines() {
                if let Some(rest) = line.strip_prefix("VmRSS:") {
                    if let Some(kb) = rest.split_whitespace().next().and_then(|s| s.parse::<usize>().ok()) {
                        out.working_set_bytes = kb * 1024;
                    }
                } else if let Some(rest) = line.strip_prefix("RssAnon:") {
                    if let Some(kb) = rest.split_whitespace().next().and_then(|s| s.parse::<usize>().ok()) {
                        out.private_bytes = kb * 1024;
                    }
                }
            }
        }
        out
    }

    fn mb(bytes: usize) -> f64 {
        bytes as f64 / (1024.0 * 1024.0)
    }

    pub(crate) fn subsystem_bytes(name: &str, shell: &Shell, cx: &App) -> Option<usize> {
        match name {
            "index" => {
                let s = shell.library_index_mem(cx).unwrap_or_default();
                Some(s.text_bytes + s.lower_bytes + s.path_bytes + s.links_bytes + s.anchors_bytes + s.bloom_bytes)
            }
            "images" => {
                let mut total = shell.note_peek().read(cx).mem_stats(cx).3.map_or(0, |(_, dec, var)| dec + var);
                for (_, ed) in shell.mem_tabs() {
                    let d = ed.read(cx).images.read(cx).mem_detail();
                    total += d.decoded_bytes + d.working_bytes + d.variant_bytes;
                }
                Some(total)
            }
            "fonts_mem" => Some(tag_live_bytes(super::TAG_FONTS)),
            "heap" => Some(heap_live_bytes()),
            _ => None,
        }
    }

    pub(crate) fn snapshot_report(label: &str, shell: &Shell, window: &Window, cx: &App) -> (String, Vec<String>) {
        let os = os_mem_info();
        let heap_live = heap_live_bytes();
        let heap_peak = heap_peak_bytes();
        let native_delta = os.private_bytes.saturating_sub(heap_live);

        let wmem = window.mem_stats();
        let idx = shell.library_index_mem(cx).unwrap_or_default();
        let idx_total = idx.text_bytes + idx.lower_bytes + idx.path_bytes + idx.links_bytes + idx.anchors_bytes + idx.bloom_bytes;

        let tabs = shell.mem_tabs();
        let mut total_blocks = 0usize;
        let mut total_saved_bytes = 0usize;
        let mut total_undo_snaps = 0usize;
        let mut total_places = 0usize;
        let mut total_painted = 0usize;
        let mut total_formulas = 0usize;

        let mut img_loaded = 0usize;
        let mut img_evicted = 0usize;
        let mut img_decoded = 0usize;
        let mut img_variant = 0usize;
        let mut img_natural = 0usize;
        let mut img_svgs = 0usize;

        let mut pv_caches = 0usize;
        let mut pv_loaded_cnt = 0usize;
        let mut pv_formulas = 0usize;
        let mut pv_img_loaded = 0usize;
        let mut pv_img_decoded = 0usize;
        let mut pv_img_variant = 0usize;

        for (_, ed_ent) in &tabs {
            let ed = ed_ent.read(cx);
            total_blocks += ed.doc.blocks.len();
            total_saved_bytes += ed.saved_text().capacity();
            total_undo_snaps += ed.undo.past.len() + ed.undo.future.len();
            total_places += ed.places.len();
            total_painted += ed.painted.len();
            total_formulas += ed.formulas.borrow().len();

            let im = ed.images.read(cx).mem_detail();
            img_loaded += im.loaded;
            img_evicted += im.evicted;
            img_decoded += im.decoded_bytes;
            img_variant += im.variant_bytes;
            img_natural += im.natural_bytes;
            img_svgs += im.parsed_svgs;

        }
        let (c_len, is_loaded, f_len, pv_im) = shell.note_peek().read(cx).mem_stats(cx);
        pv_caches += c_len;
        pv_loaded_cnt += usize::from(is_loaded);
        pv_formulas += f_len;
        if let Some((l, d, v)) = pv_im {
            pv_img_loaded += l;
            pv_img_decoded += d;
            pv_img_variant += v;
        }

        let diag = crate::diagram_view::stats();
        let mut tag_parts = Vec::with_capacity(NUM_TAGS);
        for (i, name) in TAG_NAMES.iter().enumerate() {
            tag_parts.push(format!("{name}={:.2}M(pk={:.2}M)", mb(tag_live_bytes(i as u8)), mb(tag_peak_bytes(i as u8))));
        }

        let fonts_ready = marklore_core::font_catalog::FONT_FILES
            .iter()
            .filter(|f| crate::fonts::is_ready(f.id))
            .count();
        let fonts_reg = crate::fonts::registered_count();

        let atlas_bytes = wmem.atlas.mono_bytes + wmem.atlas.poly_bytes + wmem.atlas.subpixel_bytes;
        let summary = format!(
            "label={label} priv={:.2}MB ws={:.2}MB peak_ws={:.2}MB heap={:.2}MB(pk={:.2}MB) native={:.2}MB tabs={} img={:.2}MB idx={:.2}MB atlas={:.2}MB tiles={:.2}MB",
            mb(os.private_bytes),
            mb(os.working_set_bytes),
            mb(os.peak_working_set_bytes),
            mb(heap_live),
            mb(heap_peak),
            mb(native_delta),
            tabs.len(),
            mb(img_decoded + img_variant + pv_img_decoded + pv_img_variant),
            mb(idx_total),
            mb(atlas_bytes),
            mb(wmem.gpu.tile_cache_bytes),
        );

        let lines = vec![
            format!("MEM_BREAKDOWN {label} os: priv={:.2}MB ws={:.2}MB peak_ws={:.2}MB heap_live={:.2}MB heap_peak={:.2}MB native_delta={:.2}MB",
                mb(os.private_bytes), mb(os.working_set_bytes), mb(os.peak_working_set_bytes), mb(heap_live), mb(heap_peak), mb(native_delta)),
            format!("MEM_BREAKDOWN {label} tags: {}", tag_parts.join(" ")),
            format!("MEM_BREAKDOWN {label} fonts: ready={fonts_ready} reg={fonts_reg} dw_faces={} dw_formats={} dw_map={}",
                wmem.text.loaded_faces, wmem.text.text_formats, wmem.text.font_to_id),
            format!("MEM_BREAKDOWN {label} images: loaded={img_loaded} evicted={img_evicted} svgs={img_svgs} decoded={:.2}MB variant={:.2}MB natural={:.2}MB",
                mb(img_decoded), mb(img_variant), mb(img_natural)),
            format!("MEM_BREAKDOWN {label} index: notes={} total={:.2}MB text={:.2}MB lower={:.2}MB paths={:.2}MB links={}({:.2}MB) anchors={}({:.2}MB) bloom={:.2}MB",
                idx.notes, mb(idx_total), mb(idx.text_bytes), mb(idx.lower_bytes), mb(idx.path_bytes), idx.links_count, mb(idx.links_bytes), idx.anchors_count, mb(idx.anchors_bytes), mb(idx.bloom_bytes)),
            format!("MEM_BREAKDOWN {label} docs_undo: tabs={} blocks={total_blocks} saved={:.2}MB undo_snaps={total_undo_snaps} places={total_places} painted={total_painted} formulas={total_formulas}",
                tabs.len(), mb(total_saved_bytes)),
            format!("MEM_BREAKDOWN {label} previews: bundles={pv_caches} open={pv_loaded_cnt} formulas={pv_formulas} img_loaded={pv_img_loaded} decoded={:.2}MB variant={:.2}MB",
                mb(pv_img_decoded), mb(pv_img_variant)),
            format!("MEM_BREAKDOWN {label} diagrams: compiles={} rasters={}/{} hits={}",
                diag.compiles, diag.rasters_done, diag.rasters_started, diag.raster_hits),
            format!("MEM_BREAKDOWN {label} gpui_gpu: retained={} elem_states={} recent_shapes={}({:.2}MB) frame_layouts={} atlas_tiles={} mono={}({:.2}MB) poly={}({:.2}MB) sub={}({:.2}MB) tile_cache={}({:.2}MB pool={}) dyn_tex={}({:.2}MB)",
                wmem.retained_records, wmem.element_states, wmem.recent_shapes_entries, mb(wmem.recent_shapes_bytes), wmem.frame_line_layouts,
                wmem.atlas.tiles, wmem.atlas.mono_textures, mb(wmem.atlas.mono_bytes), wmem.atlas.poly_textures, mb(wmem.atlas.poly_bytes),
                wmem.atlas.subpixel_textures, mb(wmem.atlas.subpixel_bytes), wmem.gpu.tile_cache_textures, mb(wmem.gpu.tile_cache_bytes), wmem.gpu.tile_cache_pool,
                wmem.gpu.dynamic_textures, mb(wmem.gpu.dynamic_bytes)),
        ];
        (summary, lines)
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use std::alloc::Layout;

        #[test]
        fn counting_alloc_preserves_alignment_and_tracks_tags() {
            let before = tag_live_bytes(super::super::TAG_IMAGES);
            for align in [1usize, 4, 8, 16, 32, 64, 256] {
                let _g = scope(super::super::TAG_IMAGES);
                let layout = Layout::from_size_align(128, align).unwrap();
                let ptr = unsafe { ALLOC.alloc_zeroed(layout) };
                assert!(!ptr.is_null());
                assert_eq!(ptr as usize % align, 0, "misaligned for align={align}");
                for i in 0..128 {
                    assert_eq!(unsafe { *ptr.add(i) }, 0);
                }
                assert!(tag_live_bytes(super::super::TAG_IMAGES) >= before + 128);
                let grown = unsafe { ALLOC.realloc(ptr, layout, 512) };
                assert!(!grown.is_null());
                assert_eq!(grown as usize % align, 0);
                let new_layout = Layout::from_size_align(512, align).unwrap();
                let shrunk = unsafe { ALLOC.realloc(grown, new_layout, 64) };
                assert!(!shrunk.is_null());
                assert_eq!(shrunk as usize % align, 0);
                let final_layout = Layout::from_size_align(64, align).unwrap();
                unsafe { ALLOC.dealloc(shrunk, final_layout) };
            }
            assert_eq!(tag_live_bytes(super::super::TAG_IMAGES), before);
        }
    }
}

#[cfg(not(feature = "shot"))]
mod inner {
    pub struct TagGuard;
    #[inline]
    pub fn scope(_tag: u8) -> TagGuard {
        TagGuard
    }
}

pub use inner::*;
