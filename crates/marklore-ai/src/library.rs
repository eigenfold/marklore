//! The filesystem boundaries for reading and applying a proposal.

use std::{
    collections::HashSet,
    ffi::OsString,
    fs::{self, File},
    io::{self, Read},
    path::{Component, Path, PathBuf},
    sync::Arc,
};

use marklore_core::excluded::{excluded_keys, is_excluded_by_keys};
use marklore_core::i18n::t;
use marklore_core::paths::{LocalChild, LocalDir, LocalRefusal, resolve_spelling, strip_verbatim_path};
use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::{
    edits::unix,
    store::{Result, Store, absolute, exclusions, libraries, timestamp},
};

const MAX_READ: usize = 4 * 1024 * 1024;
pub(crate) const NO_LIBRARY: &str = "The owner has not opened any library to AI. In Marklore: Settings → AI assistant, tick the libraries an AI may read.";
const LOST_EXCLUSION: &str = "Marklore cannot find a folder the owner left out, nor tell what it led to, so nothing is open to AI. In Marklore: Settings → Navigation & files → Folders left out of search, take off the folder that is gone, or bring it back.";

#[derive(Clone)]
pub(crate) struct Library {
    pub name: String,
    pub path: PathBuf,
    /// The root folder, opened when access was loaded: every read and every
    /// walk starts at this handle. None for a library only named for the
    /// names of its notes (`libraries_from_paths` with missing roots allowed).
    dir: Option<Arc<LocalDir>>,
}

pub(crate) struct Access {
    pub libraries: Vec<Library>,
    /// The keys of the excluded paths, as chosen and as found.
    excluded: Vec<String>,
    /// An excluded path cannot be found and where it led is not known: it may
    /// have been a link to any folder, so none opens.
    lost: bool,
    /// What `Store::access` gave, which all this was made of.
    choice: Value,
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

/// Why a note or a picture does not open. Only a path confirmed inside an open
/// library says more than `Closed`, so no answer tells what lies outside.
#[derive(Debug)]
pub(crate) enum Refused {
    Closed,
    Missing,
    Folder,
}

/// What a path inside an open library is, opened by [`Access::find`] one part
/// at a time from the library's root handle.
pub(crate) enum Found {
    Folder(Arc<LocalDir>),
    /// Not a folder: a file, or what is neither file nor folder, with its
    /// metadata and its path, asked of the open handle.
    File(File, fs::Metadata, PathBuf),
    /// Surely not there, in a folder that is: its path.
    Missing(PathBuf),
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
/// as macOS's `/var` for `/private/var`. For naming only: what is read is
/// found by [`Access::find`].
fn relative(root: &Path, file: &Path) -> Option<PathBuf> {
    if let Some(rest) = spelled_inside(root, file) {
        return Some(rest);
    }
    let (root, file) = (resolve_spelling(root)?, resolve_spelling(file)?);
    spelled_inside(&root, &file)
}

/// `file` relative to `root` as both are written; on Windows letter case is
/// ignored.
fn spelled_inside(root: &Path, file: &Path) -> Option<PathBuf> {
    if let Ok(rest) = file.strip_prefix(root) {
        return Some(rest.to_owned());
    }
    if !cfg!(windows) {
        return None;
    }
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

/// The parts of a path relative to a library root, all of them names.
fn names(rest: &Path) -> Option<Vec<OsString>> {
    rest.components()
        .map(|part| match part {
            Component::Normal(name) => Some(name.to_owned()),
            _ => None,
        })
        .collect()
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

/// What the notes of the library at `root` are named after: its folder, or
/// for a whole drive its letter (`D:`). No separator is in it, as it is the
/// first part of a note's name; the root of a Unix disk has only that.
fn library_name(root: &Path) -> String {
    let name = root.file_name().unwrap_or(root.as_os_str()).to_string_lossy();
    match name.trim_end_matches(['/', '\\']) {
        "" => "Root".into(),
        name => name.into(),
    }
}

pub(crate) fn libraries_from_paths<'a>(
    paths: impl Iterator<Item = &'a Path>,
    allow_missing: bool,
) -> Vec<Library> {
    let mut libraries = Vec::new();
    let mut used = HashSet::new();
    for raw in paths {
        // A root is granted as its canonical path. Opened without following
        // anything, that path leads to the folder that was granted or, once a
        // link stands on the way or it is not on a local disk, nowhere.
        let (path, dir) = match LocalDir::open(raw) {
            Some(dir) => (dir.path().to_owned(), Some(Arc::new(dir))),
            None if allow_missing => {
                let abs = absolute(raw).unwrap_or_else(|_| raw.to_path_buf());
                (strip_verbatim_path(&abs).into_owned(), None)
            }
            None => continue,
        };
        let name = library_name(&path);
        let mut unique = name.clone();
        for n in 2.. {
            if used.insert(unique.to_lowercase()) {
                break;
            }
            unique = format!("{name} ({n})");
        }
        libraries.push(Library { name: unique, path, dir });
    }
    libraries
}

impl Access {
    pub fn load(store: &Store) -> Result<Self> {
        let access = store.access()?;
        let libraries = libraries_from_paths(libraries(&access).map(Path::new), false);
        let mut excluded = Vec::new();
        let mut lost = false;
        for (chosen, place) in exclusions(&access) {
            excluded.push(chosen.to_owned());
            match place {
                Some(place) => excluded.push(place.to_owned()),
                None => lost = true,
            }
        }
        Ok(Self {
            libraries,
            excluded: excluded_keys(&excluded),
            lost,
            choice: access,
        })
    }

    /// What `make` reads by the choice in force when it is done. When what is
    /// open to AI changed meanwhile, all of it is thrown away, an error too,
    /// and made again by the new choice: `make` must do nothing that differs
    /// when it is done twice.
    pub fn by_choice_in_force<T>(store: &Store, mut make: impl FnMut(&Self) -> Result<T>) -> Result<T> {
        loop {
            let access = Self::load(store)?;
            let made = make(&access);
            if store.in_force(&access.choice)? {
                return made;
            }
        }
    }

    pub fn open(&self) -> Result<()> {
        if self.libraries.is_empty() {
            Err(NO_LIBRARY.into())
        } else if self.lost {
            Err(LOST_EXCLUSION.into())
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

    /// Whether the real `path` in a library is left out: a hidden or skipped
    /// name, or an excluded path.
    pub fn left_out(&self, path: &Path) -> bool {
        path.file_name().is_some_and(|name| skipped(&name.to_string_lossy()))
            || is_excluded_by_keys(&self.excluded, path)
    }

    /// Whether `folder` of `library` holds a Python environment, which is left
    /// out with all it holds. The library root itself never is. Only a marker
    /// surely missing counts as none.
    pub fn marked(&self, library: &Library, folder: &LocalDir) -> bool {
        folder.path() != library.path && MARKERS.iter().any(|name| folder.has(name))
    }

    /// Opens `path` in `library`, or in the innermost open library it lies in
    /// when None, one part at a time from the library's root handle: nothing
    /// on the way a link, hidden, skipped or excluded, and no folder on the
    /// way a Python environment. A path spelled otherwise than the root (an
    /// 8.3 short name) is matched by opening it from the root of its drive the
    /// same way. None for every path that is not open.
    pub fn find(&self, path: &Path, library: Option<&Library>) -> Option<(&Library, Found)> {
        if self.lost {
            return None;
        }
        let path = absolute(&strip_verbatim_path(path)).ok()?;
        let open = || {
            self.libraries
                .iter()
                .filter(move |lib| library.is_none_or(|only| only.path == lib.path))
                .filter(|lib| lib.dir.is_some())
        };
        let mut held: Vec<(&Library, PathBuf)> =
            open().filter_map(|lib| Some((lib, spelled_inside(&lib.path, &path)?))).collect();
        if held.is_empty() {
            for (folder, rest) in LocalDir::spellings(&path) {
                held.extend(open().filter(|lib| lib.path == folder).map(|lib| (lib, rest.clone())));
            }
        }
        held.sort_by_key(|(lib, _)| std::cmp::Reverse(lib.path.as_os_str().len()));
        held.into_iter()
            .find_map(|(lib, rest)| Some((lib, self.open_in(lib, &names(&rest)?)?)))
    }

    /// Opens the names `parts` of `library` from its root handle; see
    /// [`Self::find`]. The folders on the way are only gone through.
    fn open_in(&self, library: &Library, parts: &[OsString]) -> Option<Found> {
        let mut dir = library.dir.clone()?;
        if is_excluded_by_keys(&self.excluded, dir.path()) {
            return None;
        }
        for (n, name) in parts.iter().enumerate() {
            if skipped(&name.to_string_lossy()) {
                return None;
            }
            if n + 1 < parts.len() {
                let next = dir.pass(name)?;
                if self.left_out(next.path()) || self.marked(library, &next) {
                    return None;
                }
                dir = Arc::new(next);
                continue;
            }
            let found = match dir.child(name) {
                Ok(LocalChild::Folder(folder)) => Found::Folder(Arc::new(folder)),
                Ok(LocalChild::Other(file, meta, path)) => Found::File(file, meta, path),
                Err(LocalRefusal::Missing) => Found::Missing(dir.path().join(name)),
                Err(LocalRefusal::Refused) => return None,
            };
            let path: &Path = match &found {
                Found::Folder(folder) => folder.path(),
                Found::File(_, _, path) | Found::Missing(path) => path,
            };
            return (!self.left_out(path)).then_some(found);
        }
        Some(Found::Folder(dir))
    }

    /// Opens the regular file `path` leads to by [`Self::find`]. A path not
    /// confirmed inside an open library is `Closed`, whatever failed.
    pub fn open_checked(
        &self,
        path: &Path,
    ) -> std::result::Result<(File, fs::Metadata, PathBuf), Refused> {
        match self.find(path, None).ok_or(Refused::Closed)?.1 {
            Found::Missing(_) => Err(Refused::Missing),
            Found::Folder(_) => Err(Refused::Folder),
            Found::File(file, meta, at) if meta.is_file() => Ok((file, meta, at)),
            Found::File(..) => Err(Refused::Closed),
        }
    }

    /// The text of `note`, read from the handle [`Self::open_checked`] opened.
    pub fn content(&self, note: &Note) -> Result<Content> {
        match self.open_checked(&note.file) {
            Ok((file, meta, at)) if at == note.file => Content::from_file(file, &meta),
            Ok(_) | Err(Refused::Closed) => Err(self.closed(&note.name).into()),
            Err(Refused::Missing) => Err(format!("There is no note {}.", note.name).into()),
            Err(Refused::Folder) => Err("Expected a Markdown file.".into()),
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
            (Some((library, Found::File(_, meta, file))), true) if meta.is_file() => {
                note(library, file)
            }
            (Some(_), true) => Err(format!("There is no note {value}.").into()),
            (Some((library, Found::Missing(file))), false) => note(library, file),
            (Some(_), false) => {
                Err(format!("{value} exists already; use propose_edit to change it.").into())
            }
            (None, false)
                if matches!(
                    file.parent().and_then(|folder| self.find(folder, library)),
                    Some((_, Found::Missing(_)))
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
    pub permissions: fs::Permissions,
    crlf: bool,
    bom: &'static [u8],
}

impl Content {
    /// The note in the open `file`, whose metadata is `stat`.
    pub(crate) fn from_file(file: File, stat: &fs::Metadata) -> Result<Self> {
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
            permissions: stat.permissions(),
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
