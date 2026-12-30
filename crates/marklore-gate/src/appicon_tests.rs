use std::path::PathBuf;

#[path = "../build.rs"]
#[expect(dead_code, reason = "the build runs its `main`; the tests call the parts it is made of")]
mod build_script;

struct ResEntry<'a> {
    type_id: u16,
    name_id: u16,
    lang_id: u16,
    data: &'a [u8],
}

fn parse_res_entries(res: &[u8]) -> Vec<ResEntry<'_>> {
    let mut entries = Vec::new();
    let mut off = 0usize;
    while off < res.len() {
        assert_eq!(off % 4, 0, "resource entry not 4-byte aligned at {off}");
        assert!(off + 32 <= res.len(), "truncated resource header at {off}");
        let data_size = u32::from_le_bytes(res[off..off + 4].try_into().unwrap()) as usize;
        let header_size = u32::from_le_bytes(res[off + 4..off + 8].try_into().unwrap()) as usize;
        assert_eq!(header_size, 32, "unexpected header size at {off}");
        let type_marker = u16::from_le_bytes(res[off + 8..off + 10].try_into().unwrap());
        let type_id = u16::from_le_bytes(res[off + 10..off + 12].try_into().unwrap());
        let name_marker = u16::from_le_bytes(res[off + 12..off + 14].try_into().unwrap());
        let name_id = u16::from_le_bytes(res[off + 14..off + 16].try_into().unwrap());
        let lang_id = u16::from_le_bytes(res[off + 22..off + 24].try_into().unwrap());
        assert_eq!(type_marker, 0xFFFF, "expected ordinal type marker");
        assert_eq!(name_marker, 0xFFFF, "expected ordinal name marker");
        let data_start = off + header_size;
        let data_end = data_start + data_size;
        assert!(data_end <= res.len(), "resource data out of bounds");
        entries.push(ResEntry {
            type_id,
            name_id,
            lang_id,
            data: &res[data_start..data_end],
        });
        off = (data_end + 3) & !3;
    }
    entries
}

fn utf16_bytes(s: &str) -> Vec<u8> {
    s.encode_utf16()
        .chain([0])
        .flat_map(u16::to_le_bytes)
        .collect()
}

#[test]
fn real_ico_generates_expected_res() {
    let ico_path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("assets/marklore.ico");
    let ico = std::fs::read(&ico_path).expect("read assets/marklore.ico");
    let parsed = build_script::parse_ico(&ico).expect("parse real ico");

    let sizes: Vec<(u16, u16)> = parsed
        .iter()
        .map(|e| {
            (
                if e.width == 0 { 256 } else { e.width as u16 },
                if e.height == 0 { 256 } else { e.height as u16 },
            )
        })
        .collect();
    assert_eq!(
        sizes,
        vec![
            (16, 16),
            (20, 20),
            (24, 24),
            (32, 32),
            (48, 48),
            (64, 64),
            (128, 128),
            (256, 256),
        ]
    );

    let version_str = env!("CARGO_PKG_VERSION");
    let (major, minor, patch, build) = build_script::parse_semver(version_str);
    let version = build_script::VersionInfo {
        major,
        minor,
        patch,
        build,
        version_str,
        product_name: "Marklore",
        file_description: "Marklore",
        internal_name: "marklore-gate",
        original_filename: "marklore-gate.exe",
    };

    let res = build_script::build_res(&ico, &version).expect("build_res");
    let entries = parse_res_entries(&res);
    // Null header + 8 RT_ICON + 1 RT_GROUP_ICON + 1 RT_VERSION
    assert_eq!(entries.len(), 11);
    assert_eq!(entries[0].type_id, 0);
    assert_eq!(entries[0].name_id, 0);
    assert!(entries[0].data.is_empty());

    let icons: Vec<&ResEntry<'_>> = entries.iter().filter(|e| e.type_id == 3).collect();
    assert_eq!(icons.len(), 8);
    for (idx, (icon_res, ico_entry)) in icons.iter().zip(parsed.iter()).enumerate() {
        assert_eq!(icon_res.name_id, (idx + 1) as u16);
        assert_eq!(icon_res.lang_id, 0x0409);
        assert_eq!(icon_res.data, ico_entry.data.as_slice());
    }

    let groups: Vec<&ResEntry<'_>> = entries.iter().filter(|e| e.type_id == 14).collect();
    assert_eq!(groups.len(), 1);
    let group = groups[0];
    assert_eq!(group.name_id, 1);
    assert_eq!(group.lang_id, 0x0409);
    assert_eq!(group.data.len(), 6 + 8 * 14);
    assert_eq!(u16::from_le_bytes(group.data[0..2].try_into().unwrap()), 0);
    assert_eq!(u16::from_le_bytes(group.data[2..4].try_into().unwrap()), 1);
    assert_eq!(u16::from_le_bytes(group.data[4..6].try_into().unwrap()), 8);
    for (idx, ico_entry) in parsed.iter().enumerate() {
        let base = 6 + idx * 14;
        assert_eq!(group.data[base], ico_entry.width);
        assert_eq!(group.data[base + 1], ico_entry.height);
        let bytes_in_res =
            u32::from_le_bytes(group.data[base + 8..base + 12].try_into().unwrap()) as usize;
        let icon_id = u16::from_le_bytes(group.data[base + 12..base + 14].try_into().unwrap());
        assert_eq!(bytes_in_res, ico_entry.data.len());
        assert_eq!(icon_id, (idx + 1) as u16);
    }

    let versions: Vec<&ResEntry<'_>> = entries.iter().filter(|e| e.type_id == 16).collect();
    assert_eq!(versions.len(), 1);
    let ver = versions[0];
    assert_eq!(ver.name_id, 1);
    assert_eq!(ver.lang_id, 0x0409);
    let root_len = u16::from_le_bytes(ver.data[0..2].try_into().unwrap()) as usize;
    assert_eq!(root_len, ver.data.len());
    assert!(ver.data.windows(4).any(|w| w == 0xFEEF_04BDu32.to_le_bytes()));
    for expected in ["Marklore", "marklore-gate.exe", version_str] {
        let needle = utf16_bytes(expected);
        assert!(
            ver.data.windows(needle.len()).any(|w| w == needle.as_slice()),
            "missing UTF-16LE string {expected:?} in RT_VERSION"
        );
    }
}

#[test]
fn malformed_ico_rejected() {
    assert!(build_script::parse_ico(&[]).is_err());
    assert!(build_script::parse_ico(&[0, 0, 2, 0, 1, 0]).is_err());
    assert!(build_script::parse_ico(&[0, 0, 1, 0, 0, 0]).is_err());
    assert!(build_script::parse_ico(&[0, 0, 1, 0, 1, 0, 16, 16]).is_err());

    let mut bad_offset = vec![0u8; 22];
    bad_offset[2] = 1;
    bad_offset[4] = 1;
    bad_offset[6 + 8..6 + 12].copy_from_slice(&4u32.to_le_bytes());
    bad_offset[6 + 12..6 + 16].copy_from_slice(&22u32.to_le_bytes());
    assert!(build_script::parse_ico(&bad_offset).is_err());
}

#[test]
fn mcp_version_resource_has_distinct_description_and_icon() {
    let ico_path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("assets/marklore.ico");
    let ico = std::fs::read(&ico_path).expect("read assets/marklore.ico");
    let version_str = env!("CARGO_PKG_VERSION");
    let (major, minor, patch, build) = build_script::parse_semver(version_str);
    let version = build_script::VersionInfo {
        major,
        minor,
        patch,
        build,
        version_str,
        product_name: "Marklore",
        file_description: "Marklore AI connection",
        internal_name: "marklore-mcp",
        original_filename: "marklore-mcp.exe",
    };

    let res = build_script::build_res(&ico, &version).expect("build_res");
    let entries = parse_res_entries(&res);
    // Null header + 8 RT_ICON + 1 RT_GROUP_ICON + 1 RT_VERSION
    assert_eq!(entries.len(), 11);
    assert_eq!(entries.iter().filter(|e| e.type_id == 3).count(), 8);
    assert_eq!(entries.iter().filter(|e| e.type_id == 14).count(), 1);
    let ver = entries.iter().find(|e| e.type_id == 16).expect("RT_VERSION");
    for expected in [
        "Marklore",
        "Marklore AI connection",
        "marklore-mcp",
        "marklore-mcp.exe",
        version_str,
    ] {
        let needle = utf16_bytes(expected);
        assert!(
            ver.data.windows(needle.len()).any(|w| w == needle.as_slice()),
            "missing UTF-16LE string {expected:?} in RT_VERSION"
        );
    }
}

#[test]
fn semver_parsing() {
    assert_eq!(build_script::parse_semver("0.0.1"), (0, 0, 1, 0));
    assert_eq!(build_script::parse_semver("0.7.0-preview.1"), (0, 7, 0, 0));
    assert_eq!(build_script::parse_semver("1.2.3-beta.1"), (1, 2, 3, 0));
    assert_eq!(build_script::parse_semver("2.4.6.8+meta"), (2, 4, 6, 8));
}
