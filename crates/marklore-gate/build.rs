use std::env;
use std::path::PathBuf;

/// Single image entry parsed from a Windows `.ico` container.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IconEntry {
    pub width: u8,
    pub height: u8,
    pub color_count: u8,
    pub reserved: u8,
    pub planes: u16,
    pub bit_count: u16,
    pub data: Vec<u8>,
}

/// Version metadata embedded into `RT_VERSION` (`VS_VERSIONINFO`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VersionInfo<'a> {
    pub major: u16,
    pub minor: u16,
    pub patch: u16,
    pub build: u16,
    pub version_str: &'a str,
    pub product_name: &'a str,
    pub file_description: &'a str,
    pub internal_name: &'a str,
    pub original_filename: &'a str,
}

/// Parses up to four numeric version components from a Cargo semver string.
pub fn parse_semver(s: &str) -> (u16, u16, u16, u16) {
    let core = s.split(['-', '+']).next().unwrap_or("");
    let mut parts = core.split('.').map(|p| p.parse::<u16>().unwrap_or(0));
    (
        parts.next().unwrap_or(0),
        parts.next().unwrap_or(0),
        parts.next().unwrap_or(0),
        parts.next().unwrap_or(0),
    )
}

/// Parses an `.ico` byte slice into its directory entries and raw image payloads.
pub fn parse_ico(ico: &[u8]) -> Result<Vec<IconEntry>, String> {
    if ico.len() < 6 {
        return Err("ico shorter than 6-byte header".into());
    }
    let reserved = read_u16(ico, 0);
    let image_type = read_u16(ico, 2);
    let count = read_u16(ico, 4) as usize;
    if reserved != 0 || image_type != 1 {
        return Err(format!("invalid ico header: reserved={reserved} type={image_type}"));
    }
    if count == 0 {
        return Err("ico contains zero images".into());
    }
    let dir_end = 6usize
        .checked_add(count * 16)
        .ok_or_else(|| "ico directory size overflow".to_string())?;
    if ico.len() < dir_end {
        return Err("ico truncated inside directory".into());
    }

    let mut entries = Vec::with_capacity(count);
    for idx in 0..count {
        let base = 6 + idx * 16;
        let bytes_in_res = read_u32(ico, base + 8) as usize;
        let offset = read_u32(ico, base + 12) as usize;
        if bytes_in_res == 0 {
            return Err(format!("ico entry {idx} has zero size"));
        }
        let end = offset
            .checked_add(bytes_in_res)
            .ok_or_else(|| format!("ico entry {idx} offset overflow"))?;
        if offset < dir_end || end > ico.len() {
            return Err(format!("ico entry {idx} range {offset}..{end} out of bounds"));
        }
        entries.push(IconEntry {
            width: ico[base],
            height: ico[base + 1],
            color_count: ico[base + 2],
            reserved: ico[base + 3],
            planes: read_u16(ico, base + 4),
            bit_count: read_u16(ico, base + 6),
            data: ico[offset..end].to_vec(),
        });
    }
    Ok(entries)
}

/// Builds a 32-bit Win32 `.res` file containing icon group ID 1 and `VERSIONINFO`.
pub fn build_res(ico: &[u8], version: &VersionInfo<'_>) -> Result<Vec<u8>, String> {
    let entries = parse_ico(ico)?;
    let count_u16 = u16::try_from(entries.len()).map_err(|_| "too many icon entries".to_string())?;

    let mut res = Vec::with_capacity(ico.len() + 2048);
    // Win32 .res files start with an empty 32-byte null resource header.
    append_resource(&mut res, 0xFFFF, 0, 0xFFFF, 0, 0, 0, &[]);

    let mut group_payload = Vec::with_capacity(6 + entries.len() * 14);
    push_u16(&mut group_payload, 0);
    push_u16(&mut group_payload, 1);
    push_u16(&mut group_payload, count_u16);

    const RT_ICON: u16 = 3;
    const RT_GROUP_ICON: u16 = 14;
    const RT_VERSION: u16 = 16;
    const ICON_FLAGS: u16 = 0x1030; // MOVEABLE | PURE | DISCARDABLE
    const VERSION_FLAGS: u16 = 0x0030; // MOVEABLE | PURE
    const LANG_EN_US: u16 = 0x0409;

    for (idx, entry) in entries.iter().enumerate() {
        let icon_id = u16::try_from(idx + 1).map_err(|_| "icon resource id overflow".to_string())?;
        append_resource(
            &mut res,
            0xFFFF,
            RT_ICON,
            0xFFFF,
            icon_id,
            ICON_FLAGS,
            LANG_EN_US,
            &entry.data,
        );
        let bytes_in_res =
            u32::try_from(entry.data.len()).map_err(|_| "icon image exceeds u32".to_string())?;
        group_payload.push(entry.width);
        group_payload.push(entry.height);
        group_payload.push(entry.color_count);
        group_payload.push(entry.reserved);
        push_u16(&mut group_payload, entry.planes);
        push_u16(&mut group_payload, entry.bit_count);
        push_u32(&mut group_payload, bytes_in_res);
        push_u16(&mut group_payload, icon_id);
    }

    append_resource(
        &mut res,
        0xFFFF,
        RT_GROUP_ICON,
        0xFFFF,
        1,
        ICON_FLAGS,
        LANG_EN_US,
        &group_payload,
    );

    let version_payload = build_version_info(version);
    append_resource(
        &mut res,
        0xFFFF,
        RT_VERSION,
        0xFFFF,
        1,
        VERSION_FLAGS,
        LANG_EN_US,
        &version_payload,
    );

    Ok(res)
}

fn build_version_info(v: &VersionInfo<'_>) -> Vec<u8> {
    let mut fixed = Vec::with_capacity(52);
    let ms = ((v.major as u32) << 16) | (v.minor as u32);
    let ls = ((v.patch as u32) << 16) | (v.build as u32);
    push_u32(&mut fixed, 0xFEEF_04BD); // dwSignature
    push_u32(&mut fixed, 0x0001_0000); // dwStrucVersion (1.0)
    push_u32(&mut fixed, ms);
    push_u32(&mut fixed, ls);
    push_u32(&mut fixed, ms);
    push_u32(&mut fixed, ls);
    push_u32(&mut fixed, 0x0000_003F); // dwFileFlagsMask
    push_u32(&mut fixed, 0); // dwFileFlags
    push_u32(&mut fixed, 0x0004_0004); // dwFileOS (VOS_NT_WINDOWS32)
    push_u32(&mut fixed, 1); // dwFileType (VFT_APP)
    push_u32(&mut fixed, 0); // dwFileSubtype
    push_u32(&mut fixed, 0); // dwFileDateMS
    push_u32(&mut fixed, 0); // dwFileDateLS

    let file_ver = format!("{}.{}.{}.{}", v.major, v.minor, v.patch, v.build);
    let string_entries = [
        ("FileDescription", v.file_description),
        ("FileVersion", file_ver.as_str()),
        ("InternalName", v.internal_name),
        ("OriginalFilename", v.original_filename),
        ("ProductName", v.product_name),
        ("ProductVersion", v.version_str),
    ];

    let mut out = Vec::with_capacity(1024);
    write_version_node(&mut out, "VS_VERSION_INFO", 0, 52, |buf| {
        buf.extend_from_slice(&fixed);
        write_version_node(buf, "StringFileInfo", 1, 0, |buf| {
            write_version_node(buf, "040904B0", 1, 0, |buf| {
                for (key, val) in string_entries {
                    let utf16: Vec<u16> = val.encode_utf16().chain([0]).collect();
                    let val_len = utf16.len() as u16;
                    write_version_node(buf, key, 1, val_len, |buf| {
                        for unit in utf16 {
                            push_u16(buf, unit);
                        }
                    });
                }
            });
        });
        write_version_node(buf, "VarFileInfo", 1, 0, |buf| {
            write_version_node(buf, "Translation", 0, 4, |buf| {
                // 0x0409 (en-US), 0x04B0 (1200, Unicode UTF-16LE)
                buf.extend_from_slice(&[0x09, 0x04, 0xB0, 0x04]);
            });
        });
    });
    out
}

fn write_version_node(
    buf: &mut Vec<u8>,
    key: &str,
    w_type: u16,
    w_value_length: u16,
    write_body: impl FnOnce(&mut Vec<u8>),
) {
    align4(buf);
    let start = buf.len();
    push_u16(buf, 0); // wLength placeholder
    push_u16(buf, w_value_length);
    push_u16(buf, w_type);
    for unit in key.encode_utf16().chain([0]) {
        push_u16(buf, unit);
    }
    align4(buf);
    write_body(buf);
    let total_len = u16::try_from(buf.len() - start).expect("version node exceeds u16");
    buf[start..start + 2].copy_from_slice(&total_len.to_le_bytes());
}

fn append_resource(
    buf: &mut Vec<u8>,
    type_marker: u16,
    type_id: u16,
    name_marker: u16,
    name_id: u16,
    mem_flags: u16,
    lang_id: u16,
    data: &[u8],
) {
    align4(buf);
    push_u32(buf, data.len() as u32);
    push_u32(buf, 32); // HeaderSize for two ordinal (0xFFFF + id) fields
    push_u16(buf, type_marker);
    push_u16(buf, type_id);
    push_u16(buf, name_marker);
    push_u16(buf, name_id);
    push_u32(buf, 0); // DataVersion
    push_u16(buf, mem_flags);
    push_u16(buf, lang_id);
    push_u32(buf, 0); // Version
    push_u32(buf, 0); // Characteristics
    buf.extend_from_slice(data);
    align4(buf);
}

fn align4(buf: &mut Vec<u8>) {
    while buf.len() % 4 != 0 {
        buf.push(0);
    }
}

fn push_u16(buf: &mut Vec<u8>, val: u16) {
    buf.extend_from_slice(&val.to_le_bytes());
}

fn push_u32(buf: &mut Vec<u8>, val: u32) {
    buf.extend_from_slice(&val.to_le_bytes());
}

fn read_u16(buf: &[u8], offset: usize) -> u16 {
    u16::from_le_bytes([buf[offset], buf[offset + 1]])
}

fn read_u32(buf: &[u8], offset: usize) -> u32 {
    u32::from_le_bytes([buf[offset], buf[offset + 1], buf[offset + 2], buf[offset + 3]])
}

#[allow(clippy::disallowed_methods, reason = "a build script writes what it generates")]
fn write_res_file(path: &PathBuf, bytes: &[u8]) -> std::io::Result<()> {
    std::fs::write(path, bytes)
}

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=assets/marklore.ico");

    if env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }

    let manifest_dir = PathBuf::from(env::var_os("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR"));
    let ico_path = manifest_dir.join("assets/marklore.ico");
    let ico_bytes = std::fs::read(&ico_path)
        .unwrap_or_else(|e| panic!("failed to read {}: {e}", ico_path.display()));

    let version_str = env!("CARGO_PKG_VERSION");
    let (major, minor, patch, build) = parse_semver(version_str);
    let version = VersionInfo {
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

    let res_bytes = build_res(&ico_bytes, &version).expect("failed to build Windows .res");
    let out_dir = PathBuf::from(env::var_os("OUT_DIR").expect("OUT_DIR"));
    let res_path = out_dir.join("marklore.res");
    write_res_file(&res_path, &res_bytes)
        .unwrap_or_else(|e| panic!("failed to write {}: {e}", res_path.display()));

    println!("cargo:rustc-link-arg-bin=marklore-gate={}", res_path.display());
}
