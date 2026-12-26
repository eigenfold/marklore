//! The filesystem boundaries for reading and applying a proposal.

use std::{
    collections::HashSet,
    fs::{self, File},
    io::{self, Read},
    path::{Component, Path, PathBuf},
};

use marklore_core::excluded::{excluded_keys, is_excluded_by_keys};
use marklore_core::i18n::t;
use marklore_core::library::link;
use marklore_core::paths::{LocalEntry, local_entry, opened_path, resolve_spelling, strip_verbatim_path};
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

/// Why a note or a picture does not open. Only a path inside an open library
/// says more than `Closed`, so no answer tells what lies outside.
#[derive(Debug)]
pub(crate) enum Refused {
    Closed,
    Missing,
    Folder,
    Unreadable(io::Error),
}

/// `O_NONBLOCK` of `<fcntl.h>`: a named pipe swapped in after the check opens
/// without waiting for a writer.
#[cfg(unix)]
const O_NONBLOCK: i32 = if cfg!(any(
    target_vendor = "apple",
    target_os = "freebsd",
    target_os = "openbsd",
    target_os = "netbsd",
    target_os = "dragonfly"
)) {
    0x4
} else if cfg!(any(target_arch = "mips", target_arch = "mips64")) {
    0x80
} else if cfg!(target_arch = "sparc64") {
    0x4000
} else {
    0o4000
};

/// Opens `path` for reading without waiting and, on Windows, without following
/// a reparse point it has become (the check of the handle then refuses it).
fn open_local(path: &Path) -> io::Result<File> {
    let mut options = fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::custom_flags(&mut options, O_NONBLOCK);
    // FILE_FLAG_OPEN_REPARSE_POINT
    #[cfg(windows)]
    std::os::windows::fs::OpenOptionsExt::custom_flags(&mut options, 0x0020_0000);
    options.open(path)
}

/// The folder names of a Python environment, which listing skips below a
/// library root and direct reads refuse alike.
const MARKERS: [&str; 2] = ["conda-meta", "pyvenv.cfg"];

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
        // A root stays the folder it was: one reached through a link now, or
        // not on a local disk, is closed (`marklore_core::paths::local_entry`).
        let path = match local_entry(raw) {
            Some(LocalEntry::Found(path, meta)) if meta.is_dir() => path,
            _ if allow_missing => {
                let abs = absolute(raw).unwrap_or_else(|_| raw.to_path_buf());
                strip_verbatim_path(&abs).into_owned()
            }
            _ => continue,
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
            .map(|entry| match local_entry(Path::new(entry)) {
                Some(LocalEntry::Found(path, _)) => path.to_string_lossy().into_owned(),
                _ => entry.into(),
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

    /// The one answer for a note or a picture that is not open, whatever is
    /// there and whatever it leads to.
    pub fn closed(&self, value: &str) -> String {
        format!(
            "{value} is not open to AI: it is outside the open libraries, or in a hidden, linked or left-out folder."
        )
    }

    /// The rule for a file or folder of `library`, a note or a picture: its
    /// real path lies in there, and nothing on the way is hidden, skipped,
    /// excluded or a Python environment.
    pub fn holds(&self, library: &Library, real: &Path) -> bool {
        real.starts_with(&library.path)
            && self.permits(library, real)
            && !real
                .ancestors()
                .skip(1)
                .take_while(|folder| folder.starts_with(&library.path))
                .any(|folder| self.marked(library, folder))
    }

    pub fn permits(&self, library: &Library, path: &Path) -> bool {
        relative(&library.path, path)
            .is_some_and(|inside| !inside.iter().any(|part| skipped(&part.to_string_lossy())))
            && !is_excluded_by_keys(&self.excluded, path)
    }

    /// Whether `folder` of `library` holds a Python environment, which is left
    /// out with all it holds. The library root itself never is.
    pub fn marked(&self, library: &Library, folder: &Path) -> bool {
        folder != library.path
            && MARKERS
                .iter()
                .any(|name| fs::symlink_metadata(folder.join(name)).is_ok())
    }

    /// Where `path` leads for a note or a picture: [`local_entry`], then held
    /// by `library`, or by the innermost open library that holds it when None.
    /// None for every path that is not open.
    pub fn find(&self, path: &Path, library: Option<&Library>) -> Option<(&Library, LocalEntry)> {
        let entry = local_entry(path)?;
        let library = self
            .libraries
            .iter()
            .filter(|lib| library.is_none_or(|only| only.path == lib.path))
            .filter(|lib| self.holds(lib, entry.path()))
            .max_by_key(|lib| lib.path.as_os_str().len())?;
        Some((library, entry))
    }

    /// Opens the regular file `path` leads to by [`Self::find`], checked on
    /// the handle to be the file the walk found: the file, what it is, where.
    pub fn open_checked(
        &self,
        path: &Path,
    ) -> std::result::Result<(File, fs::Metadata, PathBuf), Refused> {
        let (at, meta) = match self.find(path, None).ok_or(Refused::Closed)?.1 {
            LocalEntry::Missing(_) => return Err(Refused::Missing),
            LocalEntry::Found(at, meta) => (at, meta),
        };
        if meta.is_dir() {
            return Err(Refused::Folder);
        }
        if !meta.is_file() {
            return Err(Refused::Closed);
        }
        let file = open_local(&at).map_err(Refused::Unreadable)?;
        let meta = file.metadata().map_err(Refused::Unreadable)?;
        if !meta.is_file() || link(&meta) || opened_path(&file).map(plain).ok().as_ref() != Some(&at) {
            return Err(Refused::Closed);
        }
        Ok((file, meta, at))
    }

    /// The text of `note`, read from the handle [`Self::open_checked`] checked.
    pub fn content(&self, note: &Note) -> Result<Content> {
        match self.open_checked(&note.file) {
            Ok((file, meta, at)) if at == note.file => Content::from_file(file, &meta),
            Ok(_) | Err(Refused::Closed) => Err(self.closed(&note.name).into()),
            Err(Refused::Missing) => Err(format!("There is no note {}.", note.name).into()),
            Err(Refused::Folder) => Err("Expected a Markdown file.".into()),
            Err(Refused::Unreadable(error)) => Err(error.into()),
        }
    }

    pub fn locate(&self, value: &str, exists: bool) -> Result<Note> {
        self.open()?;
        let value = value.trim();
        let path = Path::new(value);
        let (library, file) = if path.is_absolute() {
            (None, absolute(path)?)
        } else {
            let parts: Vec<_> = parts(value).collect();
            let library = self
                .named(parts.first().copied().unwrap_or_default())
                .ok_or_else(|| self.not_open(value))?;
            let file = in_folder(&library.path, &parts[1..])
                .ok_or_else(|| format!("{value}: use a path without \".\" or \"..\"."))?;
            (Some(library), file)
        };
        // Told by the name alone, before the disk is asked.
        if !markdown(&file) {
            return Err(format!("{value} is not a Markdown note (.md, .markdown).").into());
        }
        let note = |library: &Library, file: PathBuf| -> Result<Note> {
            let name = library.note_name(&file).expect("note passed scope check");
            Ok(Note { file, name })
        };
        match (self.find(&file, library), exists) {
            (Some((library, LocalEntry::Found(file, meta))), true) if meta.is_file() => {
                note(library, file)
            }
            (Some(_), true) => Err(format!("There is no note {value}.").into()),
            (Some((library, LocalEntry::Missing(file))), false) => note(library, file),
            (Some(_), false) => {
                Err(format!("{value} exists already; use propose_edit to change it.").into())
            }
            (None, false)
                if matches!(
                    file.parent().and_then(|folder| self.find(folder, library)),
                    Some((_, LocalEntry::Missing(_)))
                ) =>
            {
                Err(format!(
                    "The folder of {value} does not exist; propose the note in an existing folder."
                )
                .into())
            }
            (None, _) => Err(self.closed(value).into()),
        }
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
    /// The note in the open `file`, whose metadata is `stat`.
    fn from_file(file: File, stat: &fs::Metadata) -> Result<Self> {
        const TOO_LARGE: &str = "The note is larger than 4 MB.";
        if stat.len() > MAX_READ as u64 {
            return Err(TOO_LARGE.into());
        }
        let mut bytes = Vec::with_capacity(stat.len() as usize);
        file.take(MAX_READ as u64 + 1)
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
