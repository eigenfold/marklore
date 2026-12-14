use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use marklore_ai::marks;
use marklore_ai::store::{Store, new_id, now, timestamp};
use marklore_core::font_cache::load_ready;
use marklore_core::font_catalog::FontFileSpec;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use super::*;

fn snapshot_tree(root: &Path) -> BTreeMap<String, Vec<u8>> {
    let mut out = BTreeMap::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let rel = path
                .strip_prefix(root)
                .unwrap()
                .to_string_lossy()
                .replace('\\', "/");
            if let Ok(ft) = entry.file_type() {
                if ft.is_dir() {
                    stack.push(path);
                } else if ft.is_file() {
                    out.insert(rel, fs::read(&path).unwrap());
                } else if ft.is_symlink() {
                    let target = fs::read_link(&path).unwrap();
                    out.insert(format!("symlink:{rel}"), target.to_string_lossy().as_bytes().to_vec());
                }
            }
        }
    }
    out
}

fn sha256_hex(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

fn encode_varint32(mut v: u32, out: &mut Vec<u8>) {
    while v >= 0x80 {
        out.push((v as u8 & 0x7f) | 0x80);
        v >>= 7;
    }
    out.push(v as u8);
}

fn encode_varint64(mut v: u64, out: &mut Vec<u8>) {
    while v >= 0x80 {
        out.push((v as u8 & 0x7f) | 0x80);
        v >>= 7;
    }
    out.push(v as u8);
}

fn encode_len_slice(bytes: &[u8], out: &mut Vec<u8>) {
    encode_varint32(bytes.len() as u32, out);
    out.extend_from_slice(bytes);
}

fn encode_wal_record(payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(&0u32.to_le_bytes()); // crc ignored by reader
    out.extend_from_slice(&(payload.len() as u16).to_le_bytes());
    out.push(1); // FULL
    out.extend_from_slice(payload);
    out
}

fn build_write_batch(seq: u64, entries: &[(&[u8], Option<&[u8]>)]) -> Vec<u8> {
    let mut batch = Vec::new();
    batch.extend_from_slice(&seq.to_le_bytes());
    batch.extend_from_slice(&(entries.len() as u32).to_le_bytes());
    for (k, v) in entries {
        match v {
            Some(val) => {
                batch.push(1);
                encode_len_slice(k, &mut batch);
                encode_len_slice(val, &mut batch);
            }
            None => {
                batch.push(0);
                encode_len_slice(k, &mut batch);
            }
        }
    }
    batch
}

fn encode_snappy_literals(raw: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    encode_varint32(raw.len() as u32, &mut out);
    if !raw.is_empty() {
        let len_m1 = raw.len() - 1;
        if len_m1 < 60 {
            out.push((len_m1 as u8) << 2);
        } else {
            let bytes = len_m1.to_le_bytes();
            let extra = if len_m1 <= 0xff { 1 } else { 2 };
            out.push(((59 + extra) as u8) << 2);
            out.extend_from_slice(&bytes[..extra]);
        }
        out.extend_from_slice(raw);
    }
    out
}

fn build_sstable(entries: &[(&[u8], u64, u8, &[u8])], snappy: bool) -> Vec<u8> {
    let mut data_block = Vec::new();
    let mut restarts = Vec::new();
    for (i, (ukey, seq, kind, val)) in entries.iter().enumerate() {
        if i == 0 {
            restarts.push(data_block.len() as u32);
        }
        let mut ikey = ukey.to_vec();
        let trailer = (seq << 8) | u64::from(*kind);
        ikey.extend_from_slice(&trailer.to_le_bytes());
        encode_varint32(0, &mut data_block);
        encode_varint32(ikey.len() as u32, &mut data_block);
        encode_varint32(val.len() as u32, &mut data_block);
        data_block.extend_from_slice(&ikey);
        data_block.extend_from_slice(val);
    }
    for r in &restarts {
        data_block.extend_from_slice(&r.to_le_bytes());
    }
    data_block.extend_from_slice(&(restarts.len() as u32).to_le_bytes());

    let mut file = Vec::new();
    let data_off = 0usize;
    let payload = if snappy {
        encode_snappy_literals(&data_block)
    } else {
        data_block.clone()
    };
    let data_size = payload.len();
    file.extend_from_slice(&payload);
    file.push(if snappy { 1 } else { 0 });
    file.extend_from_slice(&0u32.to_le_bytes()); // crc

    // Index block pointing to the single data block.
    let mut handle = Vec::new();
    encode_varint64(data_off as u64, &mut handle);
    encode_varint64(data_size as u64, &mut handle);
    let mut idx_block = Vec::new();
    let last_key = b"z";
    encode_varint32(0, &mut idx_block);
    encode_varint32(last_key.len() as u32, &mut idx_block);
    encode_varint32(handle.len() as u32, &mut idx_block);
    idx_block.extend_from_slice(last_key);
    idx_block.extend_from_slice(&handle);
    idx_block.extend_from_slice(&0u32.to_le_bytes());
    idx_block.extend_from_slice(&1u32.to_le_bytes());

    let idx_off = file.len();
    let idx_size = idx_block.len();
    file.extend_from_slice(&idx_block);
    file.push(0); // uncompressed
    file.extend_from_slice(&0u32.to_le_bytes());

    let mut footer = Vec::new();
    encode_varint64(0, &mut footer);
    encode_varint64(0, &mut footer);
    encode_varint64(idx_off as u64, &mut footer);
    encode_varint64(idx_size as u64, &mut footer);
    footer.resize(40, 0);
    footer.extend_from_slice(&0xdb47_7524_8b80_fb57u64.to_le_bytes());
    file.extend_from_slice(&footer);
    file
}

fn encode_utf16_le(s: &str) -> Vec<u8> {
    let mut out = Vec::with_capacity(s.len() * 2);
    for u in s.encode_utf16() {
        out.extend_from_slice(&u.to_le_bytes());
    }
    out
}

#[test]
fn full_profile_migration_round_trips_and_is_idempotent() {
    let tmp = tempfile::tempdir().unwrap();
    let from = tmp.path().join("electron-profile");
    let to = tmp.path().join("gate-data");
    let lib1 = tmp.path().join("笔记 库");
    let lib2 = tmp.path().join("ExtraLib");
    let excl_dir = lib1.join("Archive");
    let img_dir = tmp.path().join("Images");
    let sub_dir = lib1.join("子目录");
    fs::create_dir_all(&excl_dir).unwrap();
    fs::create_dir_all(&lib2).unwrap();
    fs::create_dir_all(&img_dir).unwrap();
    fs::create_dir_all(&sub_dir).unwrap();

    let note_a = lib1.join("Alpha 笔记.md");
    let note_b = sub_dir.join("Beta.md");
    let note_c = lib2.join("Gamma.md");
    let note_a_text = "# Alpha\n\nFirst paragraph.\n\nSecond paragraph with 汉字.\n";
    let note_b_text = "# Beta\n\nLine 1\nLine 2\nLine 3\n";
    fs::write(&note_a, note_a_text).unwrap();
    fs::write(&note_b, note_b_text).unwrap();
    fs::write(&note_c, "# Gamma\n\nBody.\n").unwrap();

    let missing_lib = tmp.path().join("GoneLib");
    let missing_tab = lib1.join("Deleted.md");
    let missing_tab_with_draft = lib1.join("VanishedDraft.md");
    let missing_recent = lib1.join("GoneRecent.md");

    let utf16_second_para = note_a_text
        .split_once("Second")
        .unwrap()
        .0
        .encode_utf16()
        .count();

    let mut settings_obj = json!({
        "typographyVersion": 1,
        "zoom": 120,
        "previewZoom": 115,
        "theme": "dark",
        "typeface": "serif-literata",
        "readingCjk": "LXGW WenKai",
        "readingLatin": "Literata",
        "uiFont": "system",
        "uiFamily": "Segoe UI",
        "codeFont": "maple",
        "codeFamily": "",
        "weight": 450,
        "readingStyle": "relaxed",
        "columnWidth": "measure",
        "wide": true,
        "tableStyle": "grid",
        "tableWidth": "full",
        "sidebar": true,
        "librarySide": "right",
        "outline": false,
        "outlineSide": "left",
        "sidebarWidth": 280,
        "outlineAnchors": "all",
        "showBreadcrumb": false,
        "navigationSize": 13,
        "navigationScope": "current",
        "showHistoryButtons": true,
        "groupCounts": true,
        "tabSize": 12
    });
    let settings_extra = json!({
        "linkPreview": "ctrl",
        "indexExcerpt": "hover",
        "smoothScroll": "touchpad",
        "richEdit": false,
        "editSplit": true,
        "split": 60,
        "typeMarkdown": false,
        "exportToc": false,
        "readingFormat": true,
        "newNoteProperties": true,
        "propertyTemplate": "title: {title}\r\ntags: [demo]",
        "stampModified": true,
        "cjkEmphasis": true,
        "searchExclude": [excl_dir, tmp.path().join("MissingExclude")],
        "aiLibraries": [lib1, tmp.path().join("MissingAiLib")],
        "language": "en",
        "futureUnknownOption": 42,
        "tabGroups": [
            { "id": "g1", "name": "工作组", "color": "blue", "collapsed": true },
            { "id": "g-empty", "name": "Empty", "color": "rose", "collapsed": false }
        ]
    });
    for (k, v) in settings_extra.as_object().unwrap() {
        settings_obj[k] = v.clone();
    }

    let session_json = json!({
        "roots": [lib1, lib2, missing_lib],
        "active": note_b,
        "imageDirectories": [img_dir, tmp.path().join("MissingImg")],
        "tabs": [
            { "kind": "start", "id": "start-1" },
            {
                "id": "t1",
                "path": note_a,
                "mode": "read",
                "groupId": "g1",
                "folds": ["sec-1"],
                "details": [0, 2],
                "anchor": { "from": utf16_second_para, "top": false },
                "pane": "preview"
            },
            {
                "id": "t2",
                "path": note_c,
                "mode": "edit",
                "folds": [],
                "details": []
            },
            {
                "id": "t3",
                "path": note_b,
                "mode": "source",
                "groupId": "g1",
                "draft": "# Beta\n\nEdited draft\n",
                "base": note_b_text,
                "anchor": { "from": 9, "top": false }
            },
            {
                "id": "t4",
                "generatedPath": sub_dir,
                "folds": ["ix:nested/"]
            },
            {
                "id": "t5",
                "name": "Scratch",
                "mode": "edit",
                "draft": "Unsaved scratch text",
                "base": ""
            },
            {
                "id": "t-gone",
                "path": missing_tab,
                "mode": "read"
            },
            {
                "id": "t-gone-draft",
                "path": missing_tab_with_draft,
                "mode": "edit",
                "draft": "Recovered unsaved edit",
                "base": "old"
            }
        ],
        "settings": settings_obj
    });
    fs::create_dir_all(&from).unwrap();
    fs::write(from.join("session.json"), serde_json::to_vec_pretty(&session_json).unwrap()).unwrap();
    fs::write(
        from.join("recent.json"),
        serde_json::to_vec(&json!([note_a, missing_recent, note_b])).unwrap(),
    )
    .unwrap();
    fs::write(
        from.join("desktop-settings.json"),
        serde_json::to_vec(&json!({
            "closeToTray": true,
            "otherFormats": true,
            "checkUpdates": false,
            "legacyDesktopFlag": true
        }))
        .unwrap(),
    )
    .unwrap();
    fs::write(
        from.join("text-rendering.json"),
        serde_json::to_vec(&json!({ "mode": "grayscale", "scale": 2.0 })).unwrap(),
    )
    .unwrap();

    // LevelDB: older SSTable (seq 10) superseded by WAL .log (seq 20) with UTF-16LE CJK path.
    let ldb_dir = from.join("Local Storage/leveldb");
    fs::create_dir_all(&ldb_dir).unwrap();
    let ls_key = b"_folio://app\x00\x01marklore.startFolds";
    let old_val = {
        let mut v = vec![0x01];
        v.extend_from_slice(br#"{"folder:c:\\stale":true}"#);
        v
    };
    let sst_bytes = build_sstable(&[(ls_key, 10, 1, &old_val)], true);
    fs::write(ldb_dir.join("000003.ldb"), &sst_bytes).unwrap();
    let folds_json = serde_json::to_string(&json!({
        format!("folder:{}", sub_dir.to_string_lossy()): false,
        format!("folder:{}", tmp.path().join("MissingFoldDir").to_string_lossy()): true,
        format!("deep::{}", note_b.to_string_lossy()): true,
        "note:dir1:Alpha 笔记.md": true,
        "group:dir1:unlisted": true
    }))
    .unwrap();
    let mut new_val = vec![0x00];
    new_val.extend_from_slice(&encode_utf16_le(&folds_json));
    let wal_bytes = encode_wal_record(&build_write_batch(20, &[(ls_key, Some(&new_val))]));
    fs::write(ldb_dir.join("000004.log"), &wal_bytes).unwrap();

    // AI store: access, pending + accepted + lapsed proposals, marks with replies.
    let el_ai = from.join("ai");
    fs::create_dir_all(el_ai.join("proposals")).unwrap();
    fs::create_dir_all(el_ai.join("marks")).unwrap();
    fs::write(
        el_ai.join("access.json"),
        serde_json::to_vec_pretty(&json!({
            "libraries": [{ "path": lib1 }, { "path": tmp.path().join("GoneAiAccess") }],
            "excluded": [excl_dir]
        }))
        .unwrap(),
    )
    .unwrap();
    let now_ms = now();
    let p_pending = new_id(now_ms).unwrap();
    let p_accepted = new_id(now_ms - 1000).unwrap();
    let p_lapsed = new_id(now_ms - 20 * 86_400_000).unwrap();
    fs::write(
        el_ai.join("proposals").join(format!("{p_pending}.json")),
        serde_json::to_vec_pretty(&json!({
            "id": p_pending,
            "kind": "edit",
            "status": "pending",
            "created": timestamp(now_ms),
            "file": note_a,
            "note": "笔记 库/Alpha 笔记.md",
            "summary": "Fix phrasing",
            "edits": [{ "old_text": "First paragraph.", "new_text": "Updated paragraph." }]
        }))
        .unwrap(),
    )
    .unwrap();
    fs::write(
        el_ai.join("proposals").join(format!("{p_accepted}.json")),
        serde_json::to_vec_pretty(&json!({
            "id": p_accepted,
            "kind": "edit",
            "status": "accepted",
            "created": timestamp(now_ms - 1000),
            "decided": timestamp(now_ms),
            "file": note_a,
            "edits": []
        }))
        .unwrap(),
    )
    .unwrap();
    fs::write(
        el_ai.join("proposals").join(format!("{p_lapsed}.json")),
        serde_json::to_vec_pretty(&json!({
            "id": p_lapsed,
            "kind": "edit",
            "status": "pending",
            "created": timestamp(now_ms - 20 * 86_400_000),
            "file": note_a,
            "edits": []
        }))
        .unwrap(),
    )
    .unwrap();
    fs::write(
        el_ai.join("marks/aaaaaaaaaaaaaaaa.json"),
        serde_json::to_vec_pretty(&json!({
            "file": note_a,
            "marks": [{
                "id": "m1",
                "quote": "First paragraph.",
                "prefix": "",
                "suffix": "",
                "text": "Tighten this?",
                "answer": { "by": "Claude", "text": "Here is a tighter draft." },
                "earlier": [{ "by": "owner", "text": "Initial ask" }]
            }]
        }))
        .unwrap(),
    )
    .unwrap();
    fs::write(el_ai.join("context.json"), b"{}").unwrap();

    // Synthetic verified font + corrupt font.
    let font_bytes = b"TTF-SYNTHETIC-FONT-DATA";
    let font_sha = sha256_hex(font_bytes);
    let bad_bytes = b"BAD-FONT";
    let bad_sha = sha256_hex(b"OTHER-DATA");
    let catalog = [
        FontFileSpec {
            id: "test-font",
            family: "Test Font",
            file: "TestFont.ttf",
            size: font_bytes.len() as u64,
            sha256: Box::leak(font_sha.into_boxed_str()),
            weight: "400",
            italic: false,
            variable: false,
        },
        FontFileSpec {
            id: "bad-font",
            family: "Bad Font",
            file: "BadFont.ttf",
            size: bad_bytes.len() as u64,
            sha256: Box::leak(bad_sha.into_boxed_str()),
            weight: "400",
            italic: false,
            variable: false,
        },
    ];
    fs::create_dir_all(from.join("fonts")).unwrap();
    fs::write(from.join("fonts/TestFont.ttf"), font_bytes).unwrap();
    fs::write(from.join("fonts/BadFont.ttf"), bad_bytes).unwrap();

    // Backups folder.
    fs::create_dir_all(from.join("backups")).unwrap();
    fs::write(from.join("backups/note-bak.md"), b"old backup").unwrap();

    let source_before = snapshot_tree(&from);

    // 1. Dry-run creates nothing in `to` and reports expected counts.
    let dry = migrate_with_font_catalog(&from, &to, true, &catalog).unwrap();
    assert!(!to.exists());
    assert_eq!(dry.library_count, 2);
    assert_eq!(dry.tab_count, 6); // 5 live/draft + 1 recovered missing-file draft
    assert_eq!(dry.tab_group_count, 1);
    assert_eq!(dry.draft_count, 3);
    assert_eq!(dry.recent_count, 2);
    assert_eq!(dry.image_dir_count, 1);
    assert_eq!(dry.start_fold_count, 2);
    assert_eq!(dry.skipped_ephemeral_folds, 2);
    assert_eq!(dry.ai_library_count, 1);
    assert_eq!(dry.proposal_count, 1);
    assert_eq!(dry.skipped_proposals, 2);
    assert_eq!(dry.mark_count, 1);
    assert_eq!(dry.mark_reply_count, 1);
    assert_eq!(dry.font_count, 1);
    assert_eq!(dry.backups_file_count, 1);
    assert!(dry.unknown_settings.iter().any(|k| k.contains("futureUnknownOption")));
    assert!(dry.unknown_settings.iter().any(|k| k.contains("legacyDesktopFlag")));
    assert_eq!(snapshot_tree(&from), source_before);

    // 2. Real import.
    let res = migrate_with_font_catalog(&from, &to, false, &catalog).unwrap();
    let summary = res.format_summary();
    assert!(summary.contains("reconnect"));
    assert!(summary.contains("Not moved (backups left in place)"));
    // One item per line, so long lists stay readable in a console.
    assert!(summary.contains("\nFound:\n  - settings="));
    assert!(summary.contains("Written to gate folder:\n  - "));
    assert_eq!(snapshot_tree(&from), source_before);

    // Verify settings contents.
    let settings_txt = fs::read_to_string(to.join("marklore-gate.settings")).unwrap();
    assert!(settings_txt.contains("theme=dark\n"));
    assert!(settings_txt.contains("zoom=120\n"));
    assert!(settings_txt.contains("library_placement=right\n"));
    assert!(settings_txt.contains("outline_placement=hidden\n"));
    assert!(settings_txt.contains("library_width=280\n"));
    assert!(settings_txt.contains("navigation_scope=current\n"));
    assert!(settings_txt.contains("history_buttons=visible\n"));
    assert!(settings_txt.contains("text_rendering=grayscale\n"));
    assert!(settings_txt.contains("close_to_tray=true\n"));
    assert!(settings_txt.contains("other_formats=true\n"));
    assert!(settings_txt.contains("smooth_scroll=touchpad\n"));
    assert!(settings_txt.contains("property_template=\"title: {title}\\ntags: [demo]\"\n"));

    // Verify session: g1 tabs (Alpha + Beta) reordered contiguously before Gamma!
    let sess_txt = fs::read_to_string(to.join("marklore-gate.session")).unwrap();
    assert!(sess_txt.starts_with("marklore-gate session 1\n"));
    assert!(sess_txt.contains("active_ix\t1\n")); // Beta moved from ix 2 to ix 1 next to Alpha!
    assert!(sess_txt.contains("group\tg1\t工作组\tblue\t1\n"));
    assert!(!sess_txt.contains("g-empty"));
    assert!(sess_txt.contains("tab_details\t0,2\n"));
    assert!(sess_txt.contains("tab_details\t-\n"));
    assert!(sess_txt.contains("generated\t"));

    // Verify recent & image-dirs.
    let recent_txt = fs::read_to_string(to.join("marklore-gate.recent")).unwrap();
    assert!(recent_txt.starts_with("marklore-gate recent 1\n"));
    assert!(recent_txt.contains("Alpha 笔记.md"));
    assert!(!recent_txt.contains("GoneRecent.md"));
    let img_txt = fs::read_to_string(to.join("marklore-gate.image-dirs")).unwrap();
    assert!(img_txt.contains("Images"));

    // Verify start-folds.
    let folds_val: Value =
        serde_json::from_str(&fs::read_to_string(to.join("marklore-gate.start-folds")).unwrap()).unwrap();
    let expected_folder_key = format!(
        "folder:{}",
        sub_dir.to_string_lossy().replace('\\', "/").to_lowercase()
    );
    let expected_note_key = format!(
        "note:{}",
        note_b.to_string_lossy().replace('\\', "/").to_lowercase()
    );
    assert_eq!(folds_val[&expected_folder_key], json!(false));
    assert_eq!(folds_val[&expected_note_key], json!(true));

    // Verify AI store through `marklore_ai::store::Store` and `marklore_ai::marks::list`.
    let store = Store::beside_session(&to.join("marklore-gate.session"));
    assert_eq!(store.list_proposals(now_ms).unwrap().len(), 1);
    let loaded_marks = marks::list(&store).unwrap();
    assert_eq!(loaded_marks.len(), 1);
    assert_eq!(loaded_marks[0].answer.as_deref(), Some("Here is a tighter draft."));
    assert_eq!(loaded_marks[0].earlier, vec![(true, "Initial ask".into())]);

    // Verify fonts through `marklore_core::font_cache::load_ready`.
    let (_, ready) = load_ready(&to.join("fonts"), &catalog[..1]);
    assert!(ready.contains("test-font"));
    assert!(!to.join("fonts/BadFont.ttf").exists());

    // 3. Running twice gives the same destination tree and no `.before-import` on fresh target.
    let after_first = snapshot_tree(&to);
    let second = migrate_with_font_catalog(&from, &to, false, &catalog).unwrap();
    assert!(second.written_files.is_empty());
    assert!(second.backed_up_files.is_empty());
    assert_eq!(snapshot_tree(&to), after_first);
    assert_eq!(snapshot_tree(&from), source_before);
}

#[test]
fn pre_existing_gate_files_get_before_import_backup_once() {
    let tmp = tempfile::tempdir().unwrap();
    let from = tmp.path().join("el");
    let to = tmp.path().join("gate");
    let lib = tmp.path().join("Notes");
    fs::create_dir_all(&from).unwrap();
    fs::create_dir_all(&to).unwrap();
    fs::create_dir_all(&lib).unwrap();
    let note = lib.join("A.md");
    fs::write(&note, "# A\n").unwrap();

    fs::write(
        from.join("session.json"),
        serde_json::to_vec(&json!({
            "roots": [lib],
            "tabs": [{ "id": "1", "path": note, "mode": "read" }],
            "settings": { "theme": "dark" }
        }))
        .unwrap(),
    )
    .unwrap();
    fs::create_dir_all(from.join("ai")).unwrap();
    fs::write(
        from.join("ai/access.json"),
        serde_json::to_vec(&json!({ "libraries": [{ "path": lib }], "excluded": [] })).unwrap(),
    )
    .unwrap();

    fs::write(to.join("marklore-gate.settings"), "theme=light\n").unwrap();
    fs::write(to.join("marklore-gate.session"), "marklore-gate session 1\n").unwrap();
    fs::create_dir_all(to.join("marklore-gate.ai")).unwrap();
    fs::write(to.join("marklore-gate.ai/access.json"), "{\"libraries\":[]}").unwrap();

    let first = migrate(&from, &to, false).unwrap();
    assert!(first.backed_up_files.contains(&"marklore-gate.settings".to_string()));
    assert!(first.backed_up_files.contains(&"marklore-gate.session".to_string()));
    assert!(first.backed_up_files.contains(&"marklore-gate.ai".to_string()));
    assert_eq!(
        fs::read_to_string(to.join("marklore-gate.settings.before-import")).unwrap(),
        "theme=light\n"
    );
    assert_eq!(
        fs::read_to_string(to.join("marklore-gate.ai.before-import/access.json")).unwrap(),
        "{\"libraries\":[]}"
    );

    // Second run must keep original .before-import intact.
    let second = migrate(&from, &to, false).unwrap();
    assert!(second.written_files.is_empty());
    assert!(second.backed_up_files.is_empty());
    assert_eq!(
        fs::read_to_string(to.join("marklore-gate.settings.before-import")).unwrap(),
        "theme=light\n"
    );
}

#[test]
fn older_electron_formats_and_legacy_comments_migrate() {
    let tmp = tempfile::tempdir().unwrap();
    let from = tmp.path().join("el-legacy");
    let to = tmp.path().join("gate");
    let lib = tmp.path().join("Lib");
    fs::create_dir_all(&from).unwrap();
    fs::create_dir_all(&lib).unwrap();
    let note = lib.join("Old.md");
    fs::write(&note, "# Old\n\nSome quoted text here.\n").unwrap();

    fs::write(
        from.join("session.json"),
        serde_json::to_vec(&json!({
            "root": lib,
            "tabs": [{ "id": "1", "path": note, "mode": "read" }],
            "settings": {
                "typeface": "balanced",
                "weight": 600,
                "touchpadScroll": "smooth",
                "aiTarget": "claude"
            }
        }))
        .unwrap(),
    )
    .unwrap();

    // Legacy comments/<16hex>.json carried to marks when marks/from-comments absent.
    fs::create_dir_all(from.join("ai/comments")).unwrap();
    fs::write(
        from.join("ai/comments/1234567890abcdef.json"),
        serde_json::to_vec(&json!({
            "file": note,
            "threads": [
                {
                    "id": "c1",
                    "by": "owner",
                    "resolved": false,
                    "quote": "quoted text",
                    "prefix": "Some ",
                    "suffix": " here.",
                    "messages": [{ "by": "owner", "text": "Clarify" }]
                },
                {
                    "id": "c2",
                    "by": "owner",
                    "resolved": true,
                    "quote": "Some",
                    "messages": [{ "by": "owner", "text": "Resolved" }]
                }
            ]
        }))
        .unwrap(),
    )
    .unwrap();

    let res = migrate(&from, &to, false).unwrap();
    assert_eq!(res.library_count, 1);
    assert_eq!(res.mark_count, 1);

    let settings_txt = fs::read_to_string(to.join("marklore-gate.settings")).unwrap();
    // Balanced without typographyVersion migrates to serif; 600 -> 550; touchpadScroll -> touchpad.
    assert!(settings_txt.contains("typeface=serif\n"));
    assert!(settings_txt.contains("weight=550\n"));
    assert!(settings_txt.contains("smooth_scroll=touchpad\n"));

    let store = Store::beside_session(&to.join("marklore-gate.session"));
    let carried = marks::list(&store).unwrap();
    assert_eq!(carried.len(), 1);
    assert_eq!(carried[0].id, "c1");
    assert_eq!(carried[0].text, "Clarify");
}

#[test]
fn minimal_and_corrupt_profiles_degrade_gracefully() {
    let tmp = tempfile::tempdir().unwrap();
    let empty_from = tmp.path().join("empty");
    let empty_to = tmp.path().join("empty-to");
    fs::create_dir_all(&empty_from).unwrap();
    let empty_res = migrate(&empty_from, &empty_to, false).unwrap();
    assert_eq!(empty_res.settings_mapped, 0);
    assert_eq!(empty_res.tab_count, 0);
    assert!(empty_res.written_files.is_empty());

    let corrupt_from = tmp.path().join("corrupt");
    let corrupt_to = tmp.path().join("corrupt-to");
    fs::create_dir_all(corrupt_from.join("Local Storage/leveldb")).unwrap();
    fs::create_dir_all(corrupt_from.join("ai/proposals")).unwrap();
    fs::write(corrupt_from.join("session.json"), "{not-json").unwrap();
    fs::write(corrupt_from.join("recent.json"), "bad").unwrap();
    fs::write(corrupt_from.join("desktop-settings.json"), "bad").unwrap();
    fs::write(corrupt_from.join("text-rendering.json"), "bad").unwrap();
    fs::write(corrupt_from.join("Local Storage/leveldb/000001.ldb"), b"bad-sst").unwrap();
    fs::write(corrupt_from.join("ai/proposals/123456-abcdef.json"), "{bad").unwrap();

    let res = migrate(&corrupt_from, &corrupt_to, false).unwrap();
    assert!(res.corrupt_files.len() >= 6);
}

#[test]
fn process_guard_refuses_active_sessions_and_locks() {
    let tmp = tempfile::tempdir().unwrap();
    let from = tmp.path().join("el");
    let to = tmp.path().join("gate");
    fs::create_dir_all(from.join("ai/sessions")).unwrap();
    fs::create_dir_all(&to).unwrap();

    // Active AI session using current PID must refuse.
    let sid = new_id(now()).unwrap();
    let sfile = from.join("ai/sessions").join(format!("{sid}.json"));
    fs::write(
        &sfile,
        serde_json::to_vec(&json!({
            "id": sid,
            "pid": std::process::id(),
            "alive": timestamp(now())
        }))
        .unwrap(),
    )
    .unwrap();
    let err = migrate(&from, &to, true).unwrap_err();
    assert!(err.contains("active Marklore AI session"));

    // Stale AI session (> 150s) does not block.
    fs::write(
        &sfile,
        serde_json::to_vec(&json!({
            "id": sid,
            "pid": std::process::id(),
            "alive": timestamp(now() - 300_000)
        }))
        .unwrap(),
    )
    .unwrap();
    assert!(migrate(&from, &to, true).is_ok());

    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(format!("localhost-{}", std::process::id()), from.join("SingletonLock")).unwrap();
        let err = migrate(&from, &to, true).unwrap_err();
        assert!(err.contains("SingletonLock"));
    }

    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        let lock_path = from.join("lockfile");
        let _held = fs::OpenOptions::new()
            .create(true)
            .write(true)
            .share_mode(0)
            .open(&lock_path)
            .unwrap();
        let err = migrate(&from, &to, true).unwrap_err();
        assert!(err.contains("lockfile"));
    }
}

#[test]
fn leveldb_handles_manifest_deletions_fragmented_wal_and_snappy_copies() {
    let tmp = tempfile::tempdir().unwrap();
    let db = tmp.path().join("el/Local Storage/leveldb");
    let lib = tmp.path().join("NoteFolder");
    fs::create_dir_all(&db).unwrap();
    fs::create_dir_all(&lib).unwrap();

    // Verify Snappy copy back-references (1-byte copy tag).
    let raw_repeat = b"hello world hello world!";
    let mut snappy_buf = Vec::new();
    encode_varint32(raw_repeat.len() as u32, &mut snappy_buf);
    snappy_buf.push((11u8) << 2); // literal 12 bytes "hello world "
    snappy_buf.extend_from_slice(b"hello world ");
    snappy_buf.push(((11 - 4) << 2) | 0x01); // copy len=11, offset=12
    snappy_buf.push(12);
    snappy_buf.push(0 << 2); // literal 1 byte '!'
    snappy_buf.push(b'!');
    assert_eq!(leveldb::snappy_decompress(&snappy_buf).unwrap(), raw_repeat);

    // SSTable 1 (retired in MANIFEST) vs SSTable 2 (live in MANIFEST), superseded by deletion in WAL.
    let key = b"_folio://app\x00\x01marklore.startFolds";
    let mut val = vec![0x01];
    val.extend_from_slice(format!("{{\"folder:{}\":true}}", lib.to_string_lossy().replace('\\', "/")).as_bytes());
    fs::write(db.join("000001.ldb"), build_sstable(&[(key, 5, 1, &val)], false)).unwrap();
    fs::write(db.join("000002.ldb"), build_sstable(&[(key, 10, 1, &val)], false)).unwrap();

    let mut edit = Vec::new();
    edit.push(2); // kLogNumber
    encode_varint64(3, &mut edit);
    edit.push(7); // kNewFile: level 0, num 2, size 100, small, large
    encode_varint32(0, &mut edit);
    encode_varint64(2, &mut edit);
    encode_varint64(100, &mut edit);
    encode_len_slice(b"a", &mut edit);
    encode_len_slice(b"z", &mut edit);
    edit.push(6); // kDeletedFile: level 0, num 1
    encode_varint32(0, &mut edit);
    encode_varint64(1, &mut edit);
    fs::write(db.join("MANIFEST-000001"), encode_wal_record(&edit)).unwrap();
    fs::write(db.join("CURRENT"), "MANIFEST-000001\n").unwrap();

    // Fragmented WAL deletion at seq 15 overrides SSTable 2 (seq 10).
    let del_batch = build_write_batch(15, &[(key, None)]);
    let split = del_batch.len() / 2;
    let mut wal = Vec::new();
    wal.extend_from_slice(&0u32.to_le_bytes());
    wal.extend_from_slice(&(split as u16).to_le_bytes());
    wal.push(2); // FIRST
    wal.extend_from_slice(&del_batch[..split]);
    wal.extend_from_slice(&0u32.to_le_bytes());
    wal.extend_from_slice(&((del_batch.len() - split) as u16).to_le_bytes());
    wal.push(4); // LAST
    wal.extend_from_slice(&del_batch[split..]);
    fs::write(db.join("000003.log"), wal).unwrap();

    let imp = leveldb::import_start_folds(&tmp.path().join("el"));
    assert!(imp.folds.is_empty());
}
