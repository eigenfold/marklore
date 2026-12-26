//! The filesystem boundaries for reading and applying a proposal.

use std::{
    collections::HashSet,
    fs::{self, File},
    io::{self, Read},
    path::{Component, Path, PathBuf},
};

use marklore_core::excluded::{excluded_keys, is_excluded_by_keys};
use marklore_core::i18n::t;
use marklore_core::paths::{opened_image_path, resolve_spelling, strip_verbatim_path};
use sha2::{Digest, Sha256};

use crate::{
    edits::unix,
    store::{Result, Store, absolute, timestamp},
};

const MAX_READ: usize = 4 * 1024 * 1024;
pub(crate) const NO_LIBRARY: &str = "The owner has not opened any library to AI. In Marklore: Settings → AI assistant, tick the libraries an AI may read.";

#[derive(Clone)]
pub(crate) struct Library {
    pub name: String,
    pub path: PathBuf,
}

pub(crate) struct Access {
    pub libraries: Vec<Library>,
    pub excluded: Vec<String>,
}

pub(crate) struct Note {
    pub file: PathBuf,
    pub name: String,
}

pub(crate) fn real(path: &Path) -> io::Result<PathBuf> {
    path.canonicalize().map(plain)
}

fn plain(resolved: PathBuf) -> PathBuf {
    if cfg!(windows) {
        strip_verbatim_path(&resolved).into_owned()
    } else {
        resolved
    }
}

/// Opens `path` and says where the open file really is, for the check that
/// comes before reading. For one that does not open, where it would be: its
/// longest existing part resolved.
pub(crate) fn open_file(path: &Path) -> (io::Result<File>, Option<PathBuf>) {
    let opened = File::open(path).and_then(|file| Ok((opened_image_path(&file, path)?, file)));
    match opened {
        Ok((at, file)) => (Ok(file), Some(plain(at))),
        Err(error) => {
            let at = path.ancestors().find_map(|known| {
                let mut at = real(known).ok()?;
                at.extend(path.strip_prefix(known).ok()?);
                Some(at)
            });
            (Err(error), at)
        }
    }
}

pub(crate) fn skipped(name: &str) -> bool {
    name.starts_with('.') || matches!(name, "node_modules" | "__pycache__" | "site-packages")
}

pub(crate) fn markdown(file: &Path) -> bool {
    file.extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| {
            matches!(
                ext.to_ascii_lowercase().as_str(),
                "md" | "markdown" | "mdown" | "mkd"
            )
        })
}

/// `file` relative to the library `root`. On Windows letter case is ignored.
/// A file spelled differently from the root, which was opened canonical, is
/// compared again as the file system spells both: on Windows an 8.3 short
/// name such as `PROGRA~1` for `Program Files`, elsewhere a symbolic link such
/// as macOS's `/var` for `/private/var`.
fn relative(root: &Path, file: &Path) -> Option<PathBuf> {
    if let Ok(rest) = file.strip_prefix(root) {
        return Some(rest.to_owned());
    }
    if !cfg!(windows) {
        let (root, file) = (resolve_spelling(root)?, resolve_spelling(file)?);
        return file.strip_prefix(&root).ok().map(Path::to_owned);
    }
    relative_ignoring_case(root, file).or_else(|| {
        let (root, file) = (resolve_spelling(root)?, resolve_spelling(file)?);
        relative_ignoring_case(&root, &file)
    })
}

fn relative_ignoring_case(root: &Path, file: &Path) -> Option<PathBuf> {
    let mut base = root.components();
    let mut tail = file.components();
    base.all(|part| {
        tail.next().is_some_and(|other| {
            part.as_os_str().to_string_lossy().to_lowercase()
                == other.as_os_str().to_string_lossy().to_lowercase()
        })
    })
    .then(|| tail.as_path().to_owned())
}

pub(crate) fn parts(path: &str) -> impl Iterator<Item = &str> {
    path.split(['/', '\\']).filter(|part| !part.is_empty())
}

pub(crate) fn in_folder(root: &Path, parts: &[&str]) -> Option<PathBuf> {
    let mut path = root.to_owned();
    for part in parts {
        let mut components = Path::new(part).components();
        if !matches!(components.next(), Some(Component::Normal(_)))
            || components.next().is_some()
            || (cfg!(windows) && part.contains(':'))
        {
            return None;
        }
        path.push(part);
    }
    Some(path)
}

impl Library {
    pub fn note_name(&self, file: &Path) -> Option<String> {
        let inside = relative(&self.path, file)?;
        let path = inside
            .iter()
            .map(|s| s.to_string_lossy())
            .collect::<Vec<_>>()
            .join("/");
        Some(format!("{}/{path}", self.name))
    }
}

pub(crate) fn libraries_from_paths<'a>(
    paths: impl Iterator<Item = &'a Path>,
    allow_missing: bool,
) -> Vec<Library> {
    let mut libraries = Vec::new();
    let mut used = HashSet::new();
    for raw in paths {
        let path = match real(raw) {
            Ok(p) => p,
            Err(_) if allow_missing => {
                let abs = absolute(raw).unwrap_or_else(|_| raw.to_path_buf());
                strip_verbatim_path(&abs).into_owned()
            }
            Err(_) => continue,
        };
        let name = path
            .file_name()
            .unwrap_or(path.as_os_str())
            .to_string_lossy();
        let mut unique = name.to_string();
        for n in 2.. {
            if used.insert(unique.to_lowercase()) {
                break;
            }
            unique = format!("{name} ({n})");
        }
        libraries.push(Library { name: unique, path });
    }
    libraries
}

impl Access {
    pub fn load(store: &Store) -> Result<Self> {
        let access = store.access()?;
        let libraries = libraries_from_paths(
            access["libraries"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|entry| entry["path"].as_str().map(Path::new)),
            false,
        );
        let excluded = access["excluded"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|entry| entry.as_str())
            .map(|entry| {
                real(Path::new(entry))
                    .map_or_else(|_| entry.into(), |p| p.to_string_lossy().into_owned())
            })
            .collect::<Vec<_>>();
        Ok(Self {
            libraries,
            excluded: excluded_keys(&excluded),
        })
    }

    pub fn open(&self) -> Result<()> {
        if self.libraries.is_empty() {
            Err(NO_LIBRARY.into())
        } else {
            Ok(())
        }
    }

    pub fn named(&self, name: &str) -> Option<&Library> {
        let name = name.to_lowercase();
        self.libraries
            .iter()
            .find(|library| library.name.to_lowercase() == name)
    }

    pub fn not_open(&self, value: &str) -> String {
        let names = self
            .libraries
            .iter()
            .map(|lib| lib.name.as_str())
            .collect::<Vec<_>>()
            .join(", ");
        format!("{value} is not in a library opened to AI. Open libraries: {names}.")
    }

    /// The rule for a file or folder of `library`, a note or a picture: its
    /// real path lies in there, and nothing on the way is hidden, skipped or
    /// excluded.
    pub fn holds(&self, library: &Library, real: &Path) -> bool {
        real.starts_with(&library.path) && self.permits(library, real)
    }

    /// Whether an open library [holds](Self::holds) `real`.
    pub fn permits_anywhere(&self, real: &Path) -> bool {
        self.libraries.iter().any(|library| self.holds(library, real))
    }

    pub fn permits(&self, library: &Library, path: &Path) -> bool {
        relative(&library.path, path)
            .is_some_and(|inside| !inside.iter().any(|part| skipped(&part.to_string_lossy())))
            && !is_excluded_by_keys(&self.excluded, path)
    }

    pub fn locate(&self, value: &str, exists: bool) -> Result<Note> {
        self.open()?;
        let value = value.trim();
        let path = Path::new(value);
        let (library, file) = if path.is_absolute() {
            let file = absolute(path)?;
            let mut holding: Vec<_> = self
                .libraries
                .iter()
                .filter(|lib| relative(&lib.path, &file).is_some())
                .collect();
            holding.sort_by_key(|lib| std::cmp::Reverse(lib.path.as_os_str().len()));
            let library = holding
                .iter()
                .copied()
                .find(|lib| self.permits(lib, &file) && markdown(&file))
                .or_else(|| holding.first().copied())
                .ok_or_else(|| self.not_open(value))?;
            (library, file)
        } else {
            let parts: Vec<_> = parts(value).collect();
            let library = self
                .named(parts.first().copied().unwrap_or_default())
                .ok_or_else(|| self.not_open(value))?;
            let file = in_folder(&library.path, &parts[1..])
                .ok_or_else(|| format!("{value}: use a path without \".\" or \"..\"."))?;
            (library, file)
        };
        let file = if exists {
            real(&file).map_err(|_| format!("There is no note {value}."))?
        } else {
            let folder = file.parent().and_then(|p| real(p).ok()).ok_or_else(|| {
                format!(
                    "The folder of {value} does not exist; propose the note in an existing folder."
                )
            })?;
            let file = folder.join(file.file_name().ok_or_else(|| self.not_open(value))?);
            if self.holds(library, &file) && fs::symlink_metadata(&file).is_ok() {
                return Err(
                    format!("{value} exists already; use propose_edit to change it.").into(),
                );
            }
            file
        };
        if !markdown(&file) {
            return Err(format!("{value} is not a Markdown note (.md, .markdown).").into());
        }
        if !self.holds(library, &file) {
            return Err(format!(
                "{value} is in a folder that is not open to AI (hidden, or left out of search)."
            )
            .into());
        }
        if exists && !file.is_file() {
            return Err(format!("There is no note {value}.").into());
        }
        let name = library.note_name(&file).expect("note passed scope check");
        Ok(Note { file, name })
    }
}

pub(crate) struct Content {
    pub text: String,
    pub bytes: Vec<u8>,
    pub modified: String,
    crlf: bool,
    bom: &'static [u8],
}

impl Content {
    pub fn read(path: &Path) -> Result<Self> {
        let stat = fs::metadata(path)?;
        if !stat.is_file() {
            return Err("Expected a Markdown file.".into());
        }
        const TOO_LARGE: &str = "The note is larger than 4 MB.";
        if stat.len() > MAX_READ as u64 {
            return Err(TOO_LARGE.into());
        }
        let mut bytes = Vec::with_capacity(stat.len() as usize);
        File::open(path)?
            .take(MAX_READ as u64 + 1)
            .read_to_end(&mut bytes)?;
        if bytes.len() > MAX_READ {
            return Err(TOO_LARGE.into());
        }
        let bom: &'static [u8];
        let decoded = if let Some(body) = bytes.strip_prefix(b"\xff\xfe") {
            bom = b"\xff\xfe";
            if body.len() % 2 != 0 {
                return Err("The encoded data was not valid for encoding utf-16le".into());
            }
            let words: Vec<_> = body
                .chunks_exact(2)
                .map(|w| u16::from_le_bytes([w[0], w[1]]))
                .collect();
            String::from_utf16(&words)
                .map_err(|_| "The encoded data was not valid for encoding utf-16le")?
        } else {
            if bytes.contains(&0) {
                return Err(t("不支持二进制文件或 UTF-16BE，请转换为 UTF-8").into());
            }
            bom = if bytes.starts_with(b"\xef\xbb\xbf") {
                b"\xef\xbb\xbf"
            } else {
                b""
            };
            std::str::from_utf8(&bytes[bom.len()..])
                .map_err(|_| "The encoded data was not valid for encoding utf-8")?
                .to_owned()
        };
        Ok(Self {
            crlf: decoded.contains("\r\n"),
            text: unix(&decoded).into_owned(),
            bytes,
            modified: timestamp(
                chrono::DateTime::<chrono::Utc>::from(stat.modified()?).timestamp_millis(),
            ),
            bom,
        })
    }

    pub fn version(&self) -> String {
        format!("{:x}", Sha256::digest(&self.bytes))[..16].into()
    }

    pub fn encode(&self, text: &str) -> Vec<u8> {
        let text = unix(text);
        let text = if self.crlf {
            text.replace('\n', "\r\n").into()
        } else {
            text
        };
        let mut bytes = self.bom.to_vec();
        if self.bom == b"\xff\xfe" {
            bytes.extend(text.encode_utf16().flat_map(u16::to_le_bytes));
        } else {
            bytes.extend(text.as_bytes());
        }
        bytes
    }
}
