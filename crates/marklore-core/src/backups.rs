//! Copies of a note's bytes taken before Marklore itself writes over them (a
//! save, a folder index entry, links that follow a rename or move or are
//! repaired, an undo), as
//! Electron's `FileStore.backup` (desktop/files.mjs) keeps them: one file per
//! distinct version, named `sha256(path)-sha256(bytes).bak`, in one folder
//! beside the app's other data, never overwritten with other bytes and never
//! pruned (Electron's user guide: backups do not expire).
use std::fmt::Write as _;
use std::fs::{self, File};
use std::io::{self, Write};
use std::path::{Path, PathBuf};

/// SHA-256 of `data` as lowercase hex (Electron's `hash`).
pub fn sha256_hex(data: &[u8]) -> String {
    hex_lower(&sha256(data))
}

/// `bytes` as lowercase hex.
pub fn hex_lower(bytes: &[u8]) -> String {
    bytes.iter().fold(String::with_capacity(bytes.len() * 2), |mut s, b| {
        let _ = write!(s, "{b:02x}");
        s
    })
}

/// Streaming SHA-256 (FIPS 180-4) hasher.
pub struct Sha256Hasher {
    state: [u32; 8],
    buf: [u8; 64],
    buf_len: usize,
    total_bits: u64,
}

impl Default for Sha256Hasher {
    fn default() -> Self {
        Self::new()
    }
}

impl Sha256Hasher {
    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5,
        0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174,
        0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da,
        0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967,
        0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85,
        0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
        0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
        0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
    ];

    pub fn new() -> Self {
        Self {
            state: [
                0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a,
                0x510e527f, 0x9b05688c, 0x1f83d9ab, 0x5be0cd19,
            ],
            buf: [0u8; 64],
            buf_len: 0,
            total_bits: 0,
        }
    }

    fn compress(state: &mut [u32; 8], block: &[u8]) {
        let mut w = [0u32; 64];
        for (i, word) in block.chunks_exact(4).enumerate() {
            w[i] = u32::from_be_bytes([word[0], word[1], word[2], word[3]]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16].wrapping_add(s0).wrapping_add(w[i - 7]).wrapping_add(s1);
        }
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut h] = *state;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ (!e & g);
            let t1 = h.wrapping_add(s1).wrapping_add(ch).wrapping_add(Self::K[i]).wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let t2 = s0.wrapping_add(maj);
            h = g;
            g = f;
            f = e;
            e = d.wrapping_add(t1);
            d = c;
            c = b;
            b = a;
            a = t1.wrapping_add(t2);
        }
        for (x, y) in state.iter_mut().zip([a, b, c, d, e, f, g, h]) {
            *x = x.wrapping_add(y);
        }
    }

    pub fn update(&mut self, mut data: &[u8]) {
        self.total_bits = self.total_bits.wrapping_add((data.len() as u64).wrapping_mul(8));
        if self.buf_len > 0 {
            let need = 64 - self.buf_len;
            let take = data.len().min(need);
            self.buf[self.buf_len..self.buf_len + take].copy_from_slice(&data[..take]);
            self.buf_len += take;
            data = &data[take..];
            if self.buf_len == 64 {
                let block = self.buf;
                Self::compress(&mut self.state, &block);
                self.buf_len = 0;
            }
        }
        for chunk in data.chunks_exact(64) {
            Self::compress(&mut self.state, chunk);
        }
        let rem = data.len() % 64;
        if rem > 0 {
            self.buf[..rem].copy_from_slice(&data[data.len() - rem..]);
            self.buf_len = rem;
        }
    }

    pub fn finish(mut self) -> [u8; 32] {
        self.buf[self.buf_len] = 0x80;
        self.buf_len += 1;
        if self.buf_len > 56 {
            self.buf[self.buf_len..64].fill(0);
            let block = self.buf;
            Self::compress(&mut self.state, &block);
            self.buf_len = 0;
        }
        self.buf[self.buf_len..56].fill(0);
        self.buf[56..64].copy_from_slice(&self.total_bits.to_be_bytes());
        let block = self.buf;
        Self::compress(&mut self.state, &block);
        let mut out = [0u8; 32];
        for (dst, word) in out.chunks_exact_mut(4).zip(self.state) {
            dst.copy_from_slice(&word.to_be_bytes());
        }
        out
    }

    pub fn finish_hex(self) -> String {
        hex_lower(&self.finish())
    }
}

/// SHA-256 (FIPS 180-4) of `data`.
pub fn sha256(data: &[u8]) -> [u8; 32] {
    let mut hasher = Sha256Hasher::new();
    hasher.update(data);
    hasher.finish()
}

/// Where the copy of `bytes` from `file` is kept in `dir`. The path is hashed
/// as Electron writes it, without Windows' verbatim prefix.
pub fn backup_path(dir: &Path, file: &Path, bytes: &[u8]) -> PathBuf {
    let file_hash = sha256_hex(crate::paths::strip_verbatim_prefix(&file.to_string_lossy()).as_bytes());
    dir.join(format!("{file_hash}-{}.bak", sha256_hex(bytes)))
}

/// Keeps a copy of `bytes`, the contents of `file` about to be written over,
/// in `dir`, and returns its path. A copy of the same version already there
/// is kept as it is; one that does not hold these bytes (cut short) is
/// replaced. The copy is complete and on disk before this returns, so a
/// caller that gets an error must not write the file.
pub fn backup(dir: &Path, file: &Path, bytes: &[u8]) -> io::Result<PathBuf> {
    fs::create_dir_all(dir)?;
    let copy = backup_path(dir, file, bytes);
    if fs::read(&copy).is_ok_and(|kept| kept == bytes) {
        return Ok(copy);
    }
    let name = copy.file_name().unwrap_or_default().to_string_lossy().into_owned();
    let mut n = 0u32;
    let (temp, mut out) = loop {
        let temp = dir.join(format!(".{name}.{}-{n}.tmp", std::process::id()));
        match File::create_new(&temp) {
            Ok(f) => break (temp, f),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists && n < 1000 => n += 1,
            Err(e) => return Err(e),
        }
    };
    let written = (|| {
        out.write_all(bytes)?;
        out.sync_all()?;
        drop(out);
        fs::rename(&temp, &copy)
    })();
    if written.is_err() {
        let _ = fs::remove_file(&temp);
    }
    written.map(|()| copy)
}

pub const LEGACY_DIAGRAM_CACHE_DIR: &str = "marklore-gate-diagrams";

fn parse_legacy_tmp_pid(name: &str) -> Option<u32> {
    let rest = name.strip_prefix(".tmp-")?.strip_suffix(".part")?;
    let rest = rest.strip_prefix("idx-").unwrap_or(rest);
    let (pid_str, order_str) = rest.split_once('-')?;
    if order_str.is_empty() || !order_str.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    pid_str.parse::<u32>().ok().filter(|&pid| pid > 0)
}

fn is_recognized_legacy_cache_file(name: &str) -> bool {
    if matches!(name, "index.mldi" | "index.lck") {
        return true;
    }
    if let Some(hex) = name.strip_prefix("lock-").and_then(|s| s.strip_suffix(".lck")) {
        return hex.len() == 2 && hex.bytes().all(|b| b.is_ascii_hexdigit());
    }
    if let Some(stem) = name.strip_suffix(".mldc") {
        return (stem.len() == 32 || stem.len() == 64) && stem.bytes().all(|b| b.is_ascii_hexdigit());
    }
    false
}

#[cfg(windows)]
fn pid_is_running(pid: u32) -> bool {
    type Handle = *mut std::ffi::c_void;
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn OpenProcess(access: u32, inherit: i32, pid: u32) -> Handle;
        fn WaitForSingleObject(handle: Handle, ms: u32) -> u32;
        fn CloseHandle(handle: Handle) -> i32;
        fn GetLastError() -> u32;
    }
    const SYNCHRONIZE: u32 = 0x0010_0000;
    const WAIT_TIMEOUT: u32 = 258;
    const ERROR_ACCESS_DENIED: u32 = 5;
    if pid == 0 {
        return false;
    }
    // SAFETY: plain Win32 calls; the handle is closed before returning.
    unsafe {
        let handle = OpenProcess(SYNCHRONIZE, 0, pid);
        if handle.is_null() {
            return GetLastError() == ERROR_ACCESS_DENIED;
        }
        let state = WaitForSingleObject(handle, 0);
        CloseHandle(handle);
        state == WAIT_TIMEOUT
    }
}

#[cfg(not(windows))]
fn pid_is_running(pid: u32) -> bool {
    if pid == 0 {
        return false;
    }
    let proc_dir = PathBuf::from(format!("/proc/{pid}"));
    if !proc_dir.exists() {
        return false;
    }
    if let Ok(stat) = fs::read_to_string(proc_dir.join("stat"))
        && let Some(rparen) = stat.rfind(')')
        && let Some(state) = stat[rparen + 1..].trim_start().chars().next()
    {
        return state != 'Z';
    }
    true
}

/// Best-effort one-shot cleanup of recognized leftover diagram cache files
/// under `data_dir/marklore-gate-diagrams`, skipping files held by a live writer.
pub fn retire_legacy_diagram_cache(data_dir: &Path) -> usize {
    retire_legacy_diagram_cache_with(data_dir, pid_is_running)
}

fn retire_legacy_diagram_cache_with(data_dir: &Path, is_pid_running: impl Fn(u32) -> bool) -> usize {
    let dir = data_dir.join(LEGACY_DIAGRAM_CACHE_DIR);
    let Ok(meta) = fs::symlink_metadata(&dir) else {
        return 0;
    };
    if crate::backlinks::is_reparse_or_symlink(&meta) || !meta.is_dir() {
        return 0;
    }
    let Ok(entries) = fs::read_dir(&dir) else {
        return 0;
    };
    let mut removed = 0usize;
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(emeta) = fs::symlink_metadata(&path) else {
            continue;
        };
        if crate::backlinks::is_reparse_or_symlink(&emeta) || !emeta.is_file() {
            continue;
        }
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if let Some(pid) = parse_legacy_tmp_pid(name) {
            if is_pid_running(pid) {
                continue;
            }
            if fs::remove_file(&path).is_ok() {
                removed += 1;
            }
        } else if is_recognized_legacy_cache_file(name) && fs::remove_file(&path).is_ok() {
            removed += 1;
        }
    }
    let _ = fs::remove_dir(&dir);
    removed
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sha256_matches_known_digests() {
        assert_eq!(sha256_hex(b""), "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855");
        assert_eq!(sha256_hex(b"abc"), "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad");
        assert_eq!(
            sha256_hex(b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq"),
            "248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1"
        );
        assert_eq!(
            sha256_hex(&[b'a'; 1000]),
            "41edece42d63e8d9bf515a9ba6932e1c20cbc9f5a5d134645adb5db1b9737ea3"
        );
    }

    #[test]
    fn backup_keeps_each_version_once() {
        let dir = std::env::temp_dir().join(format!("marklore-backup-unit-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let file = Path::new("C:\\lib\\note.md");
        let a = backup(&dir, file, b"one").unwrap();
        let again = backup(&dir, file, b"one").unwrap();
        let b = backup(&dir, file, b"two").unwrap();
        assert_eq!(a, again);
        assert_ne!(a, b);
        assert_eq!(fs::read(&a).unwrap(), b"one");
        assert_eq!(fs::read(&b).unwrap(), b"two");
        let name = a.file_name().unwrap().to_string_lossy().into_owned();
        assert_eq!(name, format!("{}-{}.bak", sha256_hex(b"C:\\lib\\note.md"), sha256_hex(b"one")));
        let verbatim = backup_path(&dir, Path::new("\\\\?\\C:\\lib\\note.md"), b"one");
        assert_eq!(verbatim, a);
        // A copy cut short is written again.
        fs::write(&a, b"on").unwrap();
        backup(&dir, file, b"one").unwrap();
        assert_eq!(fs::read(&a).unwrap(), b"one");
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 2);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn retire_legacy_diagram_cache_removes_recognized_files_and_skips_active_writer() {
        let data = std::env::temp_dir().join(format!("marklore-retire-cache-{}", std::process::id()));
        let _ = fs::remove_dir_all(&data);
        let cache = data.join(LEGACY_DIAGRAM_CACHE_DIR);
        fs::create_dir_all(&cache).unwrap();

        let v1 = cache.join(format!("{}.mldc", "a".repeat(32)));
        let v2 = cache.join(format!("{}.mldc", "b".repeat(64)));
        let idx = cache.join("index.mldi");
        let idx_lck = cache.join("index.lck");
        let stripe_lck = cache.join("lock-0a.lck");
        let dead_tmp = cache.join(".tmp-4242-1.part");
        let dead_idx_tmp = cache.join(".tmp-idx-4242-2.part");
        let live_tmp = cache.join(".tmp-5252-3.part");

        for p in [&v1, &v2, &idx, &idx_lck, &stripe_lck, &dead_tmp, &dead_idx_tmp, &live_tmp] {
            fs::write(p, b"raw-diagram-secret").unwrap();
        }

        assert_eq!(retire_legacy_diagram_cache_with(&data, |pid| pid == 5252), 7);
        assert!(live_tmp.exists());
        assert!(cache.is_dir());

        assert_eq!(retire_legacy_diagram_cache_with(&data, |_| false), 1);
        assert!(!cache.exists());

        // Missing or non-directory path returns 0 cleanly.
        assert_eq!(retire_legacy_diagram_cache_with(&data, |_| false), 0);
        fs::write(&cache, b"regular-file").unwrap();
        assert_eq!(retire_legacy_diagram_cache_with(&data, |_| false), 0);
        assert!(cache.is_file());

        // Unrecognized user files are left intact and the directory stays.
        fs::remove_file(&cache).unwrap();
        fs::create_dir_all(&cache).unwrap();
        let keep = cache.join("keep.txt");
        fs::write(&keep, b"user").unwrap();
        fs::write(&v1, b"legacy").unwrap();
        assert_eq!(retire_legacy_diagram_cache_with(&data, |_| false), 1);
        assert!(!v1.exists());
        assert!(keep.exists());
        assert!(cache.is_dir());

        let _ = fs::remove_dir_all(&data);
    }
}
