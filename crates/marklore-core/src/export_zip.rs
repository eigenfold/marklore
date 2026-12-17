//! Minimal ZIP writer using `flate2` (Deflate + CRC-32) with Store fallback (`marklore-core`, no GUI).

use std::fs::{self, File, OpenOptions};
use std::io::{BufWriter, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use flate2::write::DeflateEncoder;
use flate2::{Compression, Crc};

use crate::export::{ExportDestination, ExportError};
use crate::i18n::{t, tf};
use crate::library::link;

use super::export_folder::MULTI_FOLDER_MAX_BYTES;

static ZIP_TMP_COUNTER: AtomicU64 = AtomicU64::new(1);

pub(crate) const LOCAL_FILE_HEADER_SIG: u32 = 0x0403_4b50;
pub(crate) const CENTRAL_DIR_HEADER_SIG: u32 = 0x0201_4b50;
pub(crate) const EOCD_SIG: u32 = 0x0605_4b50;
const VERSION_NEEDED: u16 = 20;
const UTF8_FLAG: u16 = 0x0800;
pub(crate) const METHOD_STORE: u16 = 0;
pub(crate) const METHOD_DEFLATE: u16 = 8;
const FIXED_DOS_DATE: u16 = 0x5421; // 2022-01-01
const FIXED_DOS_TIME: u16 = 0;

struct CentralEntry {
    name_bytes: Vec<u8>,
    crc32: u32,
    method: u16,
    comp_size: u32,
    uncomp_size: u32,
    local_offset: u32,
}

pub struct ZipWriter<W: Write> {
    writer: W,
    written: u64,
    entries: Vec<CentralEntry>,
}

impl<W: Write> ZipWriter<W> {
    pub fn new(writer: W) -> Self {
        Self {
            writer,
            written: 0,
            entries: Vec::new(),
        }
    }

    fn write_all_counted(&mut self, bytes: &[u8]) -> Result<(), ExportError> {
        self.writer
            .write_all(bytes)
            .map_err(|e| ExportError::new(tf!("写入 ZIP 文件失败：{}", e)))?;
        self.written = self
            .written
            .checked_add(bytes.len() as u64)
            .ok_or_else(|| ExportError::new(t("ZIP 文件体积超出上限")))?;
        if self.written > MULTI_FOLDER_MAX_BYTES {
            return Err(ExportError::new(t("ZIP 文件体积超过 1 GB 上限")));
        }
        Ok(())
    }

    pub fn add_file(&mut self, rel_path: &str, data: &[u8]) -> Result<(), ExportError> {
        let normalized = rel_path.replace('\\', "/");
        let name = normalized.trim_start_matches('/');
        if name.is_empty() {
            return Err(ExportError::new(t("ZIP 条目路径为空")));
        }
        let name_bytes = name.as_bytes().to_vec();
        if name_bytes.len() > u16::MAX as usize {
            return Err(ExportError::new(t("ZIP 条目路径过长")));
        }
        if self.entries.len() >= u16::MAX as usize {
            return Err(ExportError::new(t("ZIP 条目数量超过上限")));
        }
        let uncomp_size = u32::try_from(data.len())
            .map_err(|_| ExportError::new(t("ZIP 单文件超过 4 GB 上限")))?;
        let local_offset = u32::try_from(self.written)
            .map_err(|_| ExportError::new(t("ZIP 文件偏移超过 4 GB 上限")))?;

        let mut crc_hasher = Crc::new();
        crc_hasher.update(data);
        let crc32 = crc_hasher.sum();

        let mut encoder = DeflateEncoder::new(Vec::new(), Compression::default());
        encoder
            .write_all(data)
            .map_err(|e| ExportError::new(tf!("压缩 ZIP 条目失败：{}", e)))?;
        let deflated = encoder
            .finish()
            .map_err(|e| ExportError::new(tf!("完成 ZIP 压缩失败：{}", e)))?;

        let (method, payload): (u16, &[u8]) = if deflated.len() < data.len() {
            (METHOD_DEFLATE, &deflated)
        } else {
            (METHOD_STORE, data)
        };
        let comp_size = u32::try_from(payload.len())
            .map_err(|_| ExportError::new(t("ZIP 压缩数据超过 4 GB 上限")))?;

        let mut header = [0u8; 30];
        header[0..4].copy_from_slice(&LOCAL_FILE_HEADER_SIG.to_le_bytes());
        header[4..6].copy_from_slice(&VERSION_NEEDED.to_le_bytes());
        header[6..8].copy_from_slice(&UTF8_FLAG.to_le_bytes());
        header[8..10].copy_from_slice(&method.to_le_bytes());
        header[10..12].copy_from_slice(&FIXED_DOS_TIME.to_le_bytes());
        header[12..14].copy_from_slice(&FIXED_DOS_DATE.to_le_bytes());
        header[14..18].copy_from_slice(&crc32.to_le_bytes());
        header[18..22].copy_from_slice(&comp_size.to_le_bytes());
        header[22..26].copy_from_slice(&uncomp_size.to_le_bytes());
        header[26..28].copy_from_slice(&(name_bytes.len() as u16).to_le_bytes());
        header[28..30].copy_from_slice(&0u16.to_le_bytes());

        self.write_all_counted(&header)?;
        self.write_all_counted(&name_bytes)?;
        self.write_all_counted(payload)?;

        self.entries.push(CentralEntry {
            name_bytes,
            crc32,
            method,
            comp_size,
            uncomp_size,
            local_offset,
        });
        Ok(())
    }

    pub fn finish(self) -> Result<u64, ExportError> {
        self.finish_writer().map(|(total, _)| total)
    }

    pub(crate) fn finish_writer(mut self) -> Result<(u64, W), ExportError> {
        let cd_offset = u32::try_from(self.written)
            .map_err(|_| ExportError::new(t("ZIP 中央目录偏移超过 4 GB 上限")))?;
        let cd_start = self.written;

        let entries = std::mem::take(&mut self.entries);
        let count = u16::try_from(entries.len())
            .map_err(|_| ExportError::new(t("ZIP 条目数量超过上限")))?;

        for entry in &entries {
            let mut cd = [0u8; 46];
            cd[0..4].copy_from_slice(&CENTRAL_DIR_HEADER_SIG.to_le_bytes());
            cd[4..6].copy_from_slice(&VERSION_NEEDED.to_le_bytes());
            cd[6..8].copy_from_slice(&VERSION_NEEDED.to_le_bytes());
            cd[8..10].copy_from_slice(&UTF8_FLAG.to_le_bytes());
            cd[10..12].copy_from_slice(&entry.method.to_le_bytes());
            cd[12..14].copy_from_slice(&FIXED_DOS_TIME.to_le_bytes());
            cd[14..16].copy_from_slice(&FIXED_DOS_DATE.to_le_bytes());
            cd[16..20].copy_from_slice(&entry.crc32.to_le_bytes());
            cd[20..24].copy_from_slice(&entry.comp_size.to_le_bytes());
            cd[24..28].copy_from_slice(&entry.uncomp_size.to_le_bytes());
            cd[28..30].copy_from_slice(&(entry.name_bytes.len() as u16).to_le_bytes());
            cd[30..32].copy_from_slice(&0u16.to_le_bytes());
            cd[32..34].copy_from_slice(&0u16.to_le_bytes());
            cd[34..36].copy_from_slice(&0u16.to_le_bytes());
            cd[36..38].copy_from_slice(&0u16.to_le_bytes());
            cd[38..42].copy_from_slice(&0u32.to_le_bytes());
            cd[42..46].copy_from_slice(&entry.local_offset.to_le_bytes());

            self.write_all_counted(&cd)?;
            self.write_all_counted(&entry.name_bytes)?;
        }

        let cd_size = u32::try_from(self.written - cd_start)
            .map_err(|_| ExportError::new(t("ZIP 中央目录超过 4 GB 上限")))?;

        let mut eocd = [0u8; 22];
        eocd[0..4].copy_from_slice(&EOCD_SIG.to_le_bytes());
        eocd[4..6].copy_from_slice(&0u16.to_le_bytes());
        eocd[6..8].copy_from_slice(&0u16.to_le_bytes());
        eocd[8..10].copy_from_slice(&count.to_le_bytes());
        eocd[10..12].copy_from_slice(&count.to_le_bytes());
        eocd[12..16].copy_from_slice(&cd_size.to_le_bytes());
        eocd[16..20].copy_from_slice(&cd_offset.to_le_bytes());
        eocd[20..22].copy_from_slice(&0u16.to_le_bytes());

        self.write_all_counted(&eocd)?;
        self.writer
            .flush()
            .map_err(|e| ExportError::new(tf!("刷新 ZIP 文件失败：{}", e)))?;
        Ok((self.written, self.writer))
    }
}

fn collect_sorted_files(root: &Path, dir: &Path, out: &mut Vec<(String, PathBuf)>) -> Result<(), ExportError> {
    let mut entries: Vec<_> = fs::read_dir(dir)
        .map_err(|e| ExportError::new(tf!("无法读取导出目录：{}", e)))?
        .filter_map(Result::ok)
        .collect();
    entries.sort_by_key(|e| e.file_name());
    for entry in entries {
        let path = entry.path();
        let meta = fs::symlink_metadata(&path)
            .map_err(|e| ExportError::new(tf!("无法检查导出文件：{}", e)))?;
        if link(&meta) {
            continue;
        }
        if meta.is_dir() {
            collect_sorted_files(root, &path, out)?;
        } else if meta.is_file() {
            let rel = path
                .strip_prefix(root)
                .map_err(|e| ExportError::new(tf!("计算相对路径失败：{}", e)))?;
            let rel_posix = rel
                .components()
                .map(|c| c.as_os_str().to_string_lossy().into_owned())
                .collect::<Vec<_>>()
                .join("/");
            out.push((rel_posix, path));
        }
    }
    Ok(())
}

pub(crate) fn write_directory_to_zip_with_destination(
    src_dir: &Path,
    destination: ExportDestination<'_>,
    cancel: Option<&AtomicBool>,
) -> Result<u64, ExportError> {
    let tmp_name = format!(
        ".folio-export-zip-{}-{}.tmp",
        std::process::id(),
        ZIP_TMP_COUNTER.fetch_add(1, Ordering::Relaxed)
    );
    let tmp_path = destination.actual_path().with_file_name(tmp_name);

    let result = (|| -> Result<u64, ExportError> {
        let mut files = Vec::new();
        collect_sorted_files(src_dir, src_dir, &mut files)?;

        let file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&tmp_path)
            .map_err(|e| ExportError::new(tf!("无法创建临时 ZIP 文件：{}", e)))?;
        let mut zip = ZipWriter::new(BufWriter::new(file));

        let mut buf = Vec::new();
        for (rel_posix, path) in files {
            if cancel.is_some_and(|c| c.load(Ordering::Relaxed)) {
                return Err(ExportError::cancelled());
            }
            buf.clear();
            File::open(&path)
                .and_then(|mut f| f.read_to_end(&mut buf))
                .map_err(|e| ExportError::new(tf!("读取临时导出文件失败：{}", e)))?;
            zip.add_file(&rel_posix, &buf)?;
        }

        let (total, bw) = zip.finish_writer()?;
        let inner_file = bw
            .into_inner()
            .map_err(|e| ExportError::new(tf!("刷新 ZIP 文件失败：{}", e.error())))?;
        inner_file
            .sync_all()
            .map_err(|e| ExportError::new(tf!("保存 ZIP 文件失败：{}", e)))?;
        drop(inner_file);
        destination.commit_temp_file(&tmp_path)?;
        Ok(total)
    })();

    if result.is_err() {
        let _ = fs::remove_file(&tmp_path);
    }
    result
}

pub fn write_directory_to_zip(
    src_dir: &Path,
    dest_zip: &Path,
    open_note_paths: &[PathBuf],
    cancel: Option<&AtomicBool>,
) -> Result<u64, ExportError> {
    if !dest_zip
        .extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("zip"))
    {
        return Err(ExportError::new(t("导出目标必须使用 .zip 扩展名")));
    }
    if let Some(parent) = dest_zip
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
    {
        fs::create_dir_all(parent)
            .map_err(|e| ExportError::new(tf!("无法访问 ZIP 导出目录：{}", e)))?;
    }
    let destination =
        ExportDestination::capture_with_max_bytes(dest_zip, open_note_paths, MULTI_FOLDER_MAX_BYTES)?;
    write_directory_to_zip_with_destination(src_dir, destination, cancel)
}

#[cfg(test)]
mod tests {
    use super::*;
    use flate2::read::DeflateDecoder;
    use std::io::Cursor;

    fn read_le_u16(b: &[u8]) -> u16 {
        u16::from_le_bytes([b[0], b[1]])
    }

    fn read_le_u32(b: &[u8]) -> u32 {
        u32::from_le_bytes([b[0], b[1], b[2], b[3]])
    }

    fn unzip_verify(bytes: &[u8]) -> Vec<(String, Vec<u8>)> {
        let eocd_pos = bytes
            .windows(4)
            .rposition(|w| w == EOCD_SIG.to_le_bytes())
            .expect("missing EOCD");
        assert_eq!(eocd_pos + 22, bytes.len());
        let count = read_le_u16(&bytes[eocd_pos + 10..eocd_pos + 12]) as usize;
        let cd_size = read_le_u32(&bytes[eocd_pos + 12..eocd_pos + 16]) as usize;
        let cd_off = read_le_u32(&bytes[eocd_pos + 16..eocd_pos + 20]) as usize;
        assert_eq!(cd_off + cd_size, eocd_pos);

        let mut out = Vec::with_capacity(count);
        let mut p = cd_off;
        for _ in 0..count {
            assert_eq!(read_le_u32(&bytes[p..p + 4]), CENTRAL_DIR_HEADER_SIG);
            let method = read_le_u16(&bytes[p + 10..p + 12]);
            let crc = read_le_u32(&bytes[p + 16..p + 20]);
            let comp_size = read_le_u32(&bytes[p + 20..p + 24]) as usize;
            let uncomp_size = read_le_u32(&bytes[p + 24..p + 28]) as usize;
            let name_len = read_le_u16(&bytes[p + 28..p + 30]) as usize;
            let local_off = read_le_u32(&bytes[p + 42..p + 46]) as usize;
            let name = std::str::from_utf8(&bytes[p + 46..p + 46 + name_len])
                .unwrap()
                .to_string();
            p += 46 + name_len;

            assert_eq!(read_le_u32(&bytes[local_off..local_off + 4]), LOCAL_FILE_HEADER_SIG);
            let l_name_len = read_le_u16(&bytes[local_off + 26..local_off + 28]) as usize;
            let data_start = local_off + 30 + l_name_len;
            let comp = &bytes[data_start..data_start + comp_size];
            let data = match method {
                METHOD_STORE => comp.to_vec(),
                METHOD_DEFLATE => {
                    let mut dec = DeflateDecoder::new(Cursor::new(comp));
                    let mut raw = Vec::new();
                    dec.read_to_end(&mut raw).unwrap();
                    raw
                }
                other => panic!("unexpected method {other}"),
            };
            assert_eq!(data.len(), uncomp_size);
            let mut hasher = Crc::new();
            hasher.update(&data);
            assert_eq!(hasher.sum(), crc);
            out.push((name, data));
        }
        assert_eq!(p, eocd_pos);
        out
    }

    #[test]
    fn zip_writer_round_trips_empty_deflated_utf8_and_incompressible() {
        let empty = ZipWriter::new(Vec::new());
        let len = empty.finish().unwrap();
        assert_eq!(len, 22);

        let text = "中文笔记内容 ".repeat(80);
        let binary = vec![0x9a, 0x3b, 0x11, 0xfe, 0x01, 0x77, 0xc4, 0x20];

        let mut buf = Vec::new();
        {
            let mut zw = ZipWriter::new(&mut buf);
            zw.add_file("子目录/笔记.html", text.as_bytes()).unwrap();
            zw.add_file("_assets/media/tiny.bin", &binary).unwrap();
            let total = zw.finish().unwrap();
            assert_eq!(total as usize, buf.len());
        }

        let extracted = unzip_verify(&buf);
        assert_eq!(extracted.len(), 2);
        assert_eq!(extracted[0].0, "子目录/笔记.html");
        assert_eq!(extracted[0].1, text.as_bytes());
        assert_eq!(extracted[1].0, "_assets/media/tiny.bin");
        assert_eq!(extracted[1].1, binary);
    }

    #[test]
    fn write_directory_to_zip_packs_folder_and_respects_cancel() {
        let dir = std::env::temp_dir().join(format!("marklore-zip-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let src = dir.join("site");
        fs::create_dir_all(src.join("_assets")).unwrap();
        fs::write(src.join("index.html"), "<h1>Home</h1>").unwrap();
        fs::write(src.join("_assets/export.css"), "body{margin:0}\n".repeat(20)).unwrap();

        let out_zip = dir.join("bundle.zip");
        let bytes_written = write_directory_to_zip(&src, &out_zip, &[], None).unwrap();
        let raw_zip = fs::read(&out_zip).unwrap();
        assert_eq!(bytes_written as usize, raw_zip.len());
        let entries = unzip_verify(&raw_zip);
        assert_eq!(entries.len(), 2);

        let cancel = AtomicBool::new(true);
        let cancelled_zip = dir.join("cancelled.zip");
        let err = write_directory_to_zip(&src, &cancelled_zip, &[], Some(&cancel)).unwrap_err();
        assert!(err.is_cancelled());
        assert!(err.0.contains("取消"));
        assert!(!cancelled_zip.exists());

        let _ = fs::remove_dir_all(&dir);
    }
}
