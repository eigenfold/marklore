//! The on-disk contract shared with Electron's ai-store.mjs. JSON records
//! retain fields added by other writers, including fields used by the review UI.

use std::{
    collections::{BTreeMap, BTreeSet, HashSet},
    fs,
    io::{self, Write},
    path::{Path, PathBuf},
    thread,
    time::{Duration, SystemTime},
};

use chrono::{DateTime, SecondsFormat, Utc};
use marklore_core::{
    data_dir::{self, DataPaths},
    excluded::is_absolute_path,
    paths::{LocalDir, LocalPlace, strip_verbatim_prefix},
    treeops::{CaseTwins, FileIdentity, path_identity},
};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};

pub type Result<T> = std::result::Result<T, Box<dyn std::error::Error + Send + Sync>>;
pub const SESSION_STALE: i64 = 150_000;
const DAY: i64 = 86_400_000;
const LAPSE: i64 = 14 * DAY;
const KEEP: i64 = 30 * DAY;
/// In access.json, for each path of `excluded` whose place is known: the real
/// path found last. Not there while none is known; other writers of the file
/// need not know it.
const PLACES: &str = "excludedPlaces";

pub fn now() -> i64 {
    DateTime::<Utc>::from(SystemTime::now()).timestamp_millis()
}

pub fn timestamp(ms: i64) -> String {
    DateTime::<Utc>::from_timestamp_millis(ms)
        .expect("timestamp in range")
        .to_rfc3339_opts(SecondsFormat::Millis, true)
}

fn date(value: &Value) -> Option<i64> {
    Some(
        DateTime::parse_from_rfc3339(value.as_str()?)
            .ok()?
            .timestamp_millis(),
    )
}

pub fn is_lapsed(proposal: &Value, now: i64) -> bool {
    proposal["status"] == "pending"
        && date(&proposal["created"]).is_some_and(|created| now - created >= LAPSE)
}

pub fn new_id(now: i64) -> Result<String> {
    let mut random = [0; 3];
    getrandom::fill(&mut random).map_err(|e| e.to_string())?;
    let mut n = now.unsigned_abs();
    let mut digits = Vec::new();
    loop {
        digits.push(char::from_digit((n % 36) as u32, 36).unwrap());
        n /= 36;
        if n == 0 {
            break;
        }
    }
    let prefix: String = digits.into_iter().rev().collect();
    Ok(format!(
        "{prefix}-{:02x}{:02x}{:02x}",
        random[0], random[1], random[2]
    ))
}

fn hex(s: &str) -> bool {
    s.bytes()
        .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn valid_id(id: &str) -> bool {
    id.split_once('-').is_some_and(|(prefix, suffix)| {
        (6..=20).contains(&prefix.len())
            && prefix
                .bytes()
                .all(|b| b.is_ascii_digit() || b.is_ascii_lowercase())
            && suffix.len() == 6
            && hex(suffix)
    })
}

fn named(folder: &Path, kind: &str, id: &str) -> Result<PathBuf> {
    if !valid_id(id) {
        return Err(format!("There is no {kind} {id}.").into());
    }
    Ok(folder.join(format!("{id}.json")))
}

fn read_json(path: &Path) -> Result<Option<Value>> {
    match fs::read(path) {
        Ok(bytes) => Ok(serde_json::from_slice(&bytes)
            .ok()
            .filter(|v: &Value| !v.is_null())),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.into()),
    }
}

fn atomic_write(store: &Store, path: &Path, bytes: &[u8]) -> io::Result<()> {
    let folder = path.parent().unwrap_or_else(|| Path::new("."));
    store.ensure_dir(folder)?;
    let mut temp = tempfile::Builder::new()
        .suffix(".tmp")
        .tempfile_in(folder)?;
    temp.write_all(bytes)?;
    persist(temp, path)
}

pub(crate) fn persist(mut temp: tempfile::NamedTempFile, path: &Path) -> io::Result<()> {
    let mut attempt = 0;
    loop {
        match temp.persist(path) {
            Ok(_) => return Ok(()),
            Err(e)
                if attempt < 4
                    && (e.error.kind() == io::ErrorKind::PermissionDenied
                        || (cfg!(windows) && matches!(e.error.raw_os_error(), Some(32 | 33)))) =>
            {
                temp = e.file;
                thread::sleep(Duration::from_millis(50 << attempt));
                attempt += 1;
            }
            Err(e) => return Err(e.error),
        }
    }
}

fn write_json(store: &Store, path: &Path, value: &Value) -> Result<()> {
    Ok(atomic_write(store, path, &serde_json::to_vec_pretty(value)?)?)
}

fn remove(path: &Path) -> io::Result<()> {
    match fs::remove_file(path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        result => result,
    }
}

struct LockGuard(PathBuf);

impl Drop for LockGuard {
    fn drop(&mut self) {
        let _ = fs::remove_dir(&self.0);
    }
}

fn acquire_lock(store: &Store, file: &Path) -> Result<LockGuard> {
    let mut name = file.as_os_str().to_owned();
    name.push(".lock");
    let lock = PathBuf::from(name);
    store.ensure_dir(file.parent().expect("store file has a parent"))?;
    for attempt in 0.. {
        match fs::create_dir(&lock) {
            Ok(()) => return Ok(LockGuard(lock)),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists && attempt <= 200 => {
                let stale = fs::metadata(&lock)
                    .and_then(|stat| stat.modified())
                    .ok()
                    .and_then(|modified| modified.elapsed().ok())
                    .is_some_and(|age| age > Duration::from_secs(10));
                if stale {
                    let _ = fs::remove_dir(&lock);
                } else {
                    thread::sleep(Duration::from_millis(25));
                }
            }
            Err(e) => return Err(e.into()),
        }
    }
    unreachable!()
}

pub(crate) fn locked<T>(store: &Store, file: &Path, change: impl FnOnce() -> Result<T>) -> Result<T> {
    let _lock = acquire_lock(store, file)?;
    change()
}

fn records(folder: &Path, valid: impl Fn(&str) -> bool) -> Result<Vec<(PathBuf, Value)>> {
    let entries = match fs::read_dir(folder) {
        Ok(entries) => entries,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e.into()),
    };
    let mut paths = Vec::new();
    for entry in entries {
        let entry = entry?;
        if entry
            .file_name()
            .to_str()
            .and_then(|name| name.strip_suffix(".json"))
            .is_some_and(&valid)
        {
            paths.push(entry.path());
        }
    }
    paths.sort();
    let mut out = Vec::new();
    for path in paths {
        if let Some(value) = read_json(&path)? {
            out.push((path, value));
        }
    }
    Ok(out)
}

pub(crate) fn absolute(path: &Path) -> io::Result<PathBuf> {
    let absolute = std::path::absolute(path)?;
    let mut clean = PathBuf::new();
    for component in absolute.components() {
        match component {
            std::path::Component::ParentDir if clean.file_name().is_some() => {
                clean.pop();
            }
            std::path::Component::ParentDir | std::path::Component::CurDir => {}
            other => clean.push(other),
        }
    }
    Ok(clean)
}

pub(crate) fn string(value: &Value) -> &str {
    value.as_str().unwrap_or_default()
}

/// The paths of the libraries that `access` opens to AI.
pub fn libraries(access: &Value) -> impl Iterator<Item = &str> {
    access["libraries"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|library| library["path"].as_str())
}

/// The excluded paths of `access` as the owner chose them, each with its place
/// found last.
pub fn exclusions(access: &Value) -> impl Iterator<Item = (&str, Option<&str>)> {
    access["excluded"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(move |chosen| (chosen, access[PLACES].get(chosen).and_then(Value::as_str)))
}

/// Where the excluded path `chosen` leads, followed step by step without
/// touching a share. What cannot be found now stays where it was `known` to
/// be, and what is off this computer and always was stands for itself: no
/// library opens there. None when nothing tells where it leads.
pub(crate) fn exclusion_place(chosen: &str, known: Option<&str>) -> Option<String> {
    match LocalDir::place(Path::new(chosen)) {
        Some(LocalPlace::Found(place)) => Some(place.to_string_lossy().into_owned()),
        Some(LocalPlace::Elsewhere) => Some(known.unwrap_or(chosen).to_owned()),
        None => known.map(str::to_owned),
    }
}

/// `access` with the place `place` gives for each of its exclusions, told the
/// path as chosen and the place `access` has for it.
fn with_places(access: &Value, place: impl Fn(&str, Option<&str>) -> Option<String>) -> Value {
    let places: Map<String, Value> = exclusions(access)
        .filter_map(|(chosen, known)| Some((chosen.to_owned(), place(chosen, known)?.into())))
        .collect();
    let mut access = access.clone();
    if let Some(entries) = access.as_object_mut() {
        entries.remove(PLACES);
        if !places.is_empty() {
            entries.insert(PLACES.into(), places.into());
        }
    }
    access
}

/// What `access` opens to AI and leaves out, with the places it has.
fn choice(access: &Value) -> Value {
    let mut choice = json!({
        "libraries": access["libraries"].as_array().map(Vec::as_slice).unwrap_or_default(),
        "excluded": access["excluded"].as_array().map(Vec::as_slice).unwrap_or_default(),
    });
    if let Some(places) = access.get(PLACES).filter(|places| places.is_object()) {
        choice[PLACES] = places.clone();
    }
    choice
}

fn plain_str(path: &Path) -> String {
    strip_verbatim_prefix(&path.to_string_lossy())
}

fn normalize_moves(moves: &[(PathBuf, PathBuf)]) -> Vec<(String, String)> {
    moves
        .iter()
        .map(|(from, to)| (plain_str(from), plain_str(to)))
        .collect()
}

fn moved_to(file: &str, moves: &[(String, String)], twins: &CaseTwins) -> Option<String> {
    let plain = strip_verbatim_prefix(file);
    let next = twins.moved_path(&plain, moves);
    (next != plain).then_some(next)
}

fn split_norm(path: &str) -> (String, Vec<String>) {
    let plain = strip_verbatim_prefix(path);
    let s = plain.replace('\\', "/");
    let mut root = String::new();
    let mut tail = s.as_str();
    let b = s.as_bytes();
    if b.len() >= 2
        && b[0].is_ascii_alphabetic()
        && b[1] == b':'
        && (b.len() == 2 || b[2] == b'/')
    {
        root = s[..2].to_ascii_lowercase();
        tail = &s[2..];
    } else if let Some(after) = s.strip_prefix("//") {
        let mut it = after.split('/');
        if let (Some(h), Some(sh)) = (it.next(), it.next())
            && !h.is_empty()
            && !sh.is_empty()
        {
            let prefix_len = 2 + h.len() + 1 + sh.len();
            root = s[..prefix_len].to_ascii_lowercase();
            tail = &s[prefix_len..];
        }
    } else if s.starts_with('/') {
        root = "/".to_owned();
    }
    let mut parts = Vec::new();
    for seg in tail.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            other => parts.push(other.to_owned()),
        }
    }
    (root, parts)
}

pub(crate) fn renamed_note(note: &str, file: &str, next: &str) -> String {
    let Some((library, rest_str)) = note.split_once('/') else {
        return note.to_owned();
    };
    let rest: Vec<&str> = rest_str.split('/').filter(|s| !s.is_empty()).collect();
    if rest.is_empty() {
        return note.to_owned();
    }
    let (file_root, file_parts) = split_norm(file);
    if file_parts.len() < rest.len() {
        return note.to_owned();
    }
    let root_len = file_parts.len() - rest.len();
    if !file_parts[root_len..]
        .iter()
        .zip(&rest)
        .all(|(a, b)| a.to_lowercase() == b.to_lowercase())
    {
        return note.to_owned();
    }
    let (next_root, next_parts) = split_norm(next);
    if next_root != file_root
        || next_parts.len() <= root_len
        || !next_parts[..root_len]
            .iter()
            .zip(&file_parts[..root_len])
            .all(|(a, b)| a.to_lowercase() == b.to_lowercase())
    {
        return note.to_owned();
    }
    format!("{library}/{}", next_parts[root_len..].join("/"))
}

fn cross_library_note_name(
    access_libs: &[crate::library::Library],
    root_libs: &[crate::library::Library],
    next: &str,
) -> Option<String> {
    if access_libs.is_empty() && root_libs.is_empty() {
        return None;
    }
    let plain = PathBuf::from(strip_verbatim_prefix(next));
    let real_next = crate::library::real(&plain).ok();
    access_libs
        .iter()
        .map(|lib| (0u8, lib))
        .chain(root_libs.iter().map(|lib| (1u8, lib)))
        .filter_map(|(tier, lib)| {
            let note = lib
                .note_name(&plain)
                .or_else(|| real_next.as_deref().and_then(|r| lib.note_name(r)))?;
            Some((
                lib.path.components().count(),
                lib.path.as_os_str().len(),
                std::cmp::Reverse(tier),
                note,
            ))
        })
        .max_by(|a, b| (a.0, a.1, a.2).cmp(&(b.0, b.1, b.2)))
        .map(|(_, _, _, note)| note)
}

fn record_err(
    slot: &mut Option<Box<dyn std::error::Error + Send + Sync>>,
    err: Box<dyn std::error::Error + Send + Sync>,
) {
    if slot.is_none() {
        *slot = Some(err);
    }
}

fn merge_marks_into(there: &mut Value, old: &Value, next: &str) {
    let existing_ids: HashSet<String> = there["marks"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|m| m["id"].as_str().map(str::to_owned))
        .collect();
    if !there["marks"].is_array() {
        there["marks"] = json!([]);
    }
    if let (Some(dest_marks), Some(old_marks)) =
        (there["marks"].as_array_mut(), old["marks"].as_array())
    {
        for m in old_marks {
            let dup = m["id"].as_str().is_some_and(|id| existing_ids.contains(id));
            if !dup {
                dest_marks.push(m.clone());
            }
        }
    }
    there["file"] = json!(next);
}

#[derive(Clone, Debug)]
enum RootGuard {
    Unbound,
    Bound {
        id: Option<FileIdentity>,
        paths: Option<DataPaths>,
    },
}

#[derive(Clone, Debug)]
pub struct Store {
    folder: PathBuf,
    guard: RootGuard,
}

/// The folder that `root` leads to: the data folder itself may be a link to
/// another drive. A link pointed elsewhere later gives another identity.
fn root_identity(root: &Path) -> Option<FileIdentity> {
    path_identity(&fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf()))
}

impl Store {
    pub fn new(folder: impl Into<PathBuf>) -> Self {
        Self {
            folder: folder.into(),
            guard: RootGuard::Unbound,
        }
    }

    pub fn beside_session(session: &Path) -> Self {
        Self::new(session.with_file_name("marklore-gate.ai"))
    }

    fn data_root(&self) -> &Path {
        self.folder.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new("."))
    }

    pub(crate) fn bind_root(mut self) -> Self {
        if matches!(self.guard, RootGuard::Unbound) {
            self.guard = RootGuard::Bound {
                id: root_identity(self.data_root()),
                paths: None,
            };
        }
        self
    }

    pub(crate) fn bind_paths(mut self, paths: DataPaths) -> Self {
        self.guard = RootGuard::Bound {
            id: root_identity(self.data_root()),
            paths: Some(paths),
        };
        self
    }

    pub(crate) fn root_available(&self) -> bool {
        let root = self.data_root();
        if !root.is_dir() {
            return false;
        }
        match &self.guard {
            RootGuard::Unbound => true,
            RootGuard::Bound { id, paths } => {
                if !matches!(
                    fs::symlink_metadata(root.join(data_dir::DISABLED_MARK)),
                    Err(e) if e.kind() == io::ErrorKind::NotFound
                ) {
                    return false;
                }
                let Some(expected_id) = id.as_ref() else {
                    return false;
                };
                root_identity(root).as_ref() == Some(expected_id)
                    && paths.as_ref().is_none_or(DataPaths::is_still_active)
            }
        }
    }

    fn require_bound_root(&self) -> io::Result<()> {
        if matches!(self.guard, RootGuard::Bound { .. }) && !self.root_available() {
            return Err(io::ErrorKind::NotFound.into());
        }
        Ok(())
    }

    /// Create only descendants. Even if the app retires the root during a
    /// write, no mkdir here can bring it back.
    pub(crate) fn ensure_dir(&self, dir: &Path) -> io::Result<()> {
        fn create(path: &Path) -> io::Result<()> {
            match fs::create_dir(path) {
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists && path.is_dir() => Ok(()),
                result => result,
            }
        }
        if !self.root_available() {
            return Err(io::ErrorKind::NotFound.into());
        }
        let mut path = self.folder.clone();
        create(&path)?;
        for part in dir.strip_prefix(&self.folder).map_err(io::Error::other)? {
            path.push(part);
            create(&path)?;
        }
        Ok(())
    }

    pub fn ensure_folder(&self) -> io::Result<PathBuf> {
        self.ensure_dir(&self.folder)?;
        Ok(self.folder.clone())
    }

    pub fn proposals_folder(&self) -> PathBuf {
        self.folder.join("proposals")
    }

    fn access_file(&self) -> PathBuf {
        self.folder.join("access.json")
    }

    /// access.json as it was written last, without a look at the folders it
    /// names.
    pub fn written_access(&self) -> Result<Value> {
        self.require_bound_root()?;
        Ok(read_json(&self.access_file())?.unwrap_or_default())
    }

    /// access.json with the places that `place` gives for its excluded paths,
    /// as `with_places` asks for them. The file holds them by then, and has
    /// not changed since it was read.
    fn placed_access(&self, place: impl Fn(&str, Option<&str>) -> Option<String>) -> Result<Value> {
        loop {
            let read = self.written_access()?;
            let found = with_places(&read, &place);
            let kept = if found == read {
                self.written_access()? == read
            } else {
                self.keep_places(&read, &found).map_err(|e| {
                    format!(
                        "Marklore cannot save where the folders the owner left out lead to, so nothing is open to AI. {} could not be written ({e}). Make sure that this file and its folder can be written, then try again.",
                        self.access_file().display()
                    )
                })?
            };
            if kept {
                return Ok(found);
            }
        }
    }

    /// What is open to AI, each excluded path with the place it leads to now
    /// ([`exclusion_place`]): every load looks for all of them, whatever is
    /// recorded, and records those that changed for a later load that cannot
    /// find them. Fails when it cannot: AI reads nothing by places that are
    /// not in the file.
    /// Asks the disk for every folder on the way, so never on the UI thread.
    pub fn access(&self) -> Result<Value> {
        Ok(choice(&self.placed_access(exclusion_place)?))
    }

    /// Whether access.json still says what `access`, given by [`Self::access`],
    /// does.
    pub(crate) fn in_force(&self, access: &Value) -> Result<bool> {
        Ok(choice(&self.written_access()?) == *access)
    }

    /// Writes what is open to AI. A library root is the canonical path the
    /// app granted and is written as it is: resolved again here, a link put
    /// in its place would open its target. The excluded paths keep the places
    /// known of them; [`Self::access`] looks for them anew.
    pub fn write_access(&self, value: &Value) -> Result<()> {
        self.write_newest_access(|| (value.clone(), ()))
    }

    /// [`Self::write_access`] of what `newest` gives once no one else can
    /// write the file, so no wait for its lock makes that an old choice.
    /// Returns what came with it.
    pub fn write_newest_access<T>(&self, newest: impl FnOnce() -> (Value, T)) -> Result<T> {
        let file = self.access_file();
        locked(self, &file, || {
            let (value, with) = newest();
            // Without the old file the places are looked for again.
            let before = read_json(&file).ok().flatten().unwrap_or_default();
            let access = with_places(&value, |chosen, _| {
                before[PLACES].get(chosen).and_then(Value::as_str).map(str::to_owned)
            });
            write_json(self, &file, &access)?;
            Ok(with)
        })
    }

    /// Writes `found`, which is access.json as it was `read` with the places
    /// found since. Not when the file is another by now, which is told: the
    /// owner chose anew.
    fn keep_places(&self, read: &Value, found: &Value) -> Result<bool> {
        let file = self.access_file();
        locked(self, &file, || {
            let kept = read_json(&file)?.unwrap_or_default() == *read;
            if kept {
                write_json(self, &file, found)?;
            }
            Ok(kept)
        })
    }

    pub fn read_context(&self) -> Result<Option<Value>> {
        self.require_bound_root()?;
        read_json(&self.folder.join("context.json"))
    }

    pub fn write_context(&self, value: &Value) -> Result<()> {
        write_json(self, &self.folder.join("context.json"), value)
    }

    fn marks_file(&self, file: &Path) -> Result<PathBuf> {
        let plain = plain_str(file);
        let path = if cfg!(not(windows)) && is_absolute_path(&plain) && !plain.starts_with('/') {
            plain.to_lowercase()
        } else {
            absolute(Path::new(&plain))?.to_string_lossy().to_lowercase()
        };
        let hash = format!("{:x}", Sha256::digest(path.as_bytes()));
        Ok(self
            .folder
            .join("marks")
            .join(format!("{}.json", &hash[..16])))
    }

    pub fn marks_of(&self, file: &Path) -> Result<Value> {
        self.require_bound_root()?;
        Ok(read_json(&self.marks_file(file)?)?
            .unwrap_or_else(|| json!({"file": file, "marks": []})))
    }

    pub fn all_marks(&self) -> Result<Vec<Value>> {
        self.require_bound_root()?;
        Ok(records(&self.folder.join("marks"), |name| {
            name.len() == 16 && hex(name)
        })?
        .into_iter()
        .map(|(_, value)| value)
        .filter(|value| {
            value["marks"]
                .as_array()
                .is_some_and(|marks| !marks.is_empty())
        })
        .collect())
    }

    pub fn carry_comments(&self) -> Result<usize> {
        let done = self.folder.join("marks/from-comments");
        locked(self, &done, || {
            if done.exists() {
                return Ok(0);
            }
            let mut count = 0;
            for (_, value) in records(&self.folder.join("comments"), |name| {
                name.len() == 16 && hex(name)
            })? {
                let (Some(file), Some(threads)) =
                    (value["file"].as_str(), value["threads"].as_array())
                else {
                    continue;
                };
                self.change_marks(Path::new(file), |marks| {
                    for t in threads {
                        let Some(messages) = t["messages"].as_array() else {
                            continue;
                        };
                        if t["by"] != "owner"
                            || t["resolved"] == true
                            || !t["quote"].is_string()
                            || marks.iter().any(|m| m["id"] == t["id"])
                        {
                            continue;
                        }
                        let body = messages
                            .iter()
                            .filter(|m| m["by"] == "owner")
                            .map(|m| string(&m["text"]))
                            .collect::<Vec<_>>()
                            .join("\n\n");
                        let text = String::from_utf16_lossy(
                            &body.encode_utf16().take(5000).collect::<Vec<_>>(),
                        );
                        let mut mark = json!({
                            "id": t["id"], "quote": t["quote"], "prefix": string(&t["prefix"]),
                            "suffix": string(&t["suffix"]), "text": text
                        });
                        if let Some(created) = t.get("created") {
                            mark["created"] = created.clone();
                        }
                        marks.push(mark);
                        count += 1;
                    }
                    Ok(())
                })?;
            }
            atomic_write(self, &done, b"")?;
            Ok(count)
        })
    }

    pub fn change_marks<T>(
        &self,
        file: &Path,
        change: impl FnOnce(&mut Vec<Value>) -> Result<T>,
    ) -> Result<T> {
        let target = self.marks_file(file)?;
        locked(self, &target, || {
            let mut value = self.marks_of(file)?;
            value["file"] = json!(file);
            let marks = value["marks"].as_array_mut().ok_or("Invalid marks file.")?;
            let result = change(marks)?;
            write_json(self, &target, &value)?;
            Ok(result)
        })
    }

    /// Moves mark files, running background runs, and pending proposals when
    /// notes or folders are renamed or moved (`ai-store.mjs::moveNotes`).
    pub fn move_notes_with_roots(
        &self,
        moves: &[(PathBuf, PathBuf)],
        twins: &CaseTwins,
        roots: &[PathBuf],
    ) -> Result<()> {
        if moves.is_empty() {
            return Ok(());
        }
        self.require_bound_root()?;
        let moves_s = normalize_moves(moves);
        let mut first_err = None;
        let mut candidates = Vec::new();
        for (from_file, value) in records(&self.folder.join("marks"), |name| {
            name.len() == 16 && hex(name)
        })? {
            let Some(next) = value["file"].as_str().and_then(|f| moved_to(f, &moves_s, twins)) else {
                continue;
            };
            let to_file = self.marks_file(Path::new(&next))?;
            candidates.push((from_file, to_file));
        }
        if !candidates.is_empty() {
            let mut involved = BTreeSet::new();
            for (from_file, to_file) in &candidates {
                involved.insert(from_file.clone());
                involved.insert(to_file.clone());
            }
            let mut guards = Vec::with_capacity(involved.len());
            for path in &involved {
                guards.push(acquire_lock(self, path)?);
            }
            let mut snapshot = BTreeMap::new();
            for path in &involved {
                if let Some(doc) = read_json(path)? {
                    snapshot.insert(path.clone(), doc);
                }
            }
            let mut active_moves = Vec::new();
            for (from_file, doc) in &snapshot {
                let Some(next) = doc["file"].as_str().and_then(|f| moved_to(f, &moves_s, twins)) else {
                    continue;
                };
                let to_file = self.marks_file(Path::new(&next))?;
                active_moves.push((from_file.clone(), next, to_file, doc.clone()));
            }
            let moving_sources: HashSet<PathBuf> =
                active_moves.iter().map(|(from, _, _, _)| from.clone()).collect();
            let mut staged: BTreeMap<PathBuf, Value> = BTreeMap::new();
            for (_, _, to_file, _) in &active_moves {
                if !moving_sources.contains(to_file)
                    && !staged.contains_key(to_file)
                    && let Some(existing) = snapshot.get(to_file)
                {
                    staged.insert(to_file.clone(), existing.clone());
                }
            }
            let mut vacate = Vec::with_capacity(active_moves.len());
            for (from_file, next, to_file, mut old) in active_moves {
                vacate.push((from_file, to_file.clone()));
                if let Some(there) = staged.get_mut(&to_file) {
                    merge_marks_into(there, &old, &next);
                } else {
                    old["file"] = json!(next);
                    staged.insert(to_file, old);
                }
            }
            let mut failed_targets = HashSet::new();
            for (to_file, doc) in &staged {
                if let Err(e) = write_json(self, to_file, doc) {
                    failed_targets.insert(to_file.clone());
                    record_err(&mut first_err, e);
                }
            }
            for (from_file, to_file) in vacate {
                if !staged.contains_key(&from_file)
                    && !failed_targets.contains(&to_file)
                    && let Err(e) = remove(&from_file)
                {
                    record_err(&mut first_err, Box::new(e));
                }
            }
            drop(guards);
        }
        let at = now();
        match self.list_runs(at) {
            Ok(runs) => {
                for run in runs {
                    if run["status"] != "running" {
                        continue;
                    }
                    let has_moved = run["marks"].as_array().is_some_and(|marks| {
                        marks
                            .iter()
                            .any(|m| m["file"].as_str().is_some_and(|f| moved_to(f, &moves_s, twins).is_some()))
                    });
                    if !has_moved {
                        continue;
                    }
                    if let Err(e) = self.change_run(string(&run["id"]), |r| {
                        if let Some(marks) = r["marks"].as_array_mut() {
                            for m in marks {
                                if let Some(next) =
                                    m["file"].as_str().and_then(|f| moved_to(f, &moves_s, twins))
                                {
                                    m["file"] = json!(next);
                                }
                            }
                        }
                        Ok(())
                    }) {
                        record_err(&mut first_err, e);
                    }
                }
            }
            Err(e) => record_err(&mut first_err, e),
        }
        match self.list_proposals(at) {
            Ok(proposals) => {
                let mut libs: Option<(Vec<crate::library::Library>, Vec<crate::library::Library>)> = None;
                for p in proposals {
                    if p["status"] != "pending" || is_lapsed(&p, at) {
                        continue;
                    }
                    let Some(next) = p["file"].as_str().and_then(|f| moved_to(f, &moves_s, twins)) else {
                        continue;
                    };
                    let (access_libs, root_libs) = libs.get_or_insert_with(|| {
                        let access = crate::library::Access::load(self)
                            .map(|a| a.libraries)
                            .unwrap_or_default();
                        let passed = if roots.is_empty() {
                            Vec::new()
                        } else {
                            crate::library::libraries_from_paths(roots.iter().map(PathBuf::as_path), true)
                        };
                        (access, passed)
                    });
                    if let Err(e) = self.change_proposal(string(&p["id"]), at, |v| {
                        let old_file = string(&v["file"]).to_owned();
                        if let Some(note) = v["note"].as_str() {
                            if let Some(cross) = cross_library_note_name(access_libs, root_libs, &next) {
                                v["note"] = json!(cross);
                            } else {
                                let updated = renamed_note(note, &old_file, &next);
                                if updated != note {
                                    v["note"] = json!(updated);
                                }
                            }
                        }
                        v["file"] = json!(next);
                        Ok(())
                    }) {
                        record_err(&mut first_err, e);
                    }
                }
            }
            Err(e) => record_err(&mut first_err, e),
        }
        match first_err {
            Some(e) => Err(e),
            None => Ok(()),
        }
    }

    /// Moves mark files to `marks/trashed/` and fails pending proposals when
    /// notes or folders are sent to the Recycle Bin (`ai-store.mjs::trashNotes`).
    /// `twins` stood beside them.
    pub fn trash_notes(&self, paths: &[PathBuf], twins: &CaseTwins) -> Result<()> {
        if paths.is_empty() {
            return Ok(());
        }
        self.require_bound_root()?;
        let paths_s: Vec<String> = paths.iter().map(|p| plain_str(p)).collect();
        let gone = |file: &str| {
            let p = strip_verbatim_prefix(file);
            paths_s.iter().any(|g| twins.under(&p, g))
        };
        let mut first_err = None;
        for (from_file, value) in records(&self.folder.join("marks"), |name| {
            name.len() == 16 && hex(name)
        })? {
            if !value["file"].as_str().is_some_and(gone) {
                continue;
            }
            let Some(name) = from_file.file_name() else {
                continue;
            };
            let dest = self.folder.join("marks").join("trashed").join(name);
            if let Err(e) = locked(self, &from_file, || {
                let bytes = match fs::read(&from_file) {
                    Ok(b) => b,
                    Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
                    Err(e) => return Err(e.into()),
                };
                atomic_write(self, &dest, &bytes)?;
                remove(&from_file)?;
                Ok(())
            }) {
                record_err(&mut first_err, e);
            }
        }
        let at = now();
        match self.list_proposals(at) {
            Ok(proposals) => {
                for p in proposals {
                    if p["status"] != "pending"
                        || is_lapsed(&p, at)
                        || !p["file"].as_str().is_some_and(gone)
                    {
                        continue;
                    }
                    if let Err(e) = self.change_proposal(string(&p["id"]), at, |v| {
                        v["status"] = json!("failed");
                        v["error"] = json!("The owner moved this note to the Recycle Bin.");
                        Ok(())
                    }) {
                        record_err(&mut first_err, e);
                    }
                }
            }
            Err(e) => record_err(&mut first_err, e),
        }
        match first_err {
            Some(e) => Err(e),
            None => Ok(()),
        }
    }

    pub fn create_proposal(&self, mut proposal: Value, now: i64) -> Result<Value> {
        let id = new_id(now)?;
        proposal["id"] = json!(id);
        proposal["created"] = json!(timestamp(now));
        proposal["status"] = json!("pending");
        write_json(
            self,
            &named(&self.proposals_folder(), "proposal", &id)?,
            &proposal,
        )?;
        Ok(proposal)
    }

    pub fn get_proposal(&self, id: &str) -> Result<Option<Value>> {
        self.require_bound_root()?;
        read_json(&named(&self.proposals_folder(), "proposal", id)?)
    }

    pub fn list_proposals(&self, now: i64) -> Result<Vec<Value>> {
        self.require_bound_root()?;
        let mut proposals = Vec::new();
        for (path, value) in records(&self.proposals_folder(), valid_id)? {
            let done = date(&value["decided"]).or_else(|| date(&value["created"]));
            if (value["status"] != "pending" || is_lapsed(&value, now))
                && done.is_some_and(|done| now - done > KEEP)
            {
                remove(&path)?;
            } else {
                proposals.push(value);
            }
        }
        proposals.sort_by(|a, b| string(&a["created"]).cmp(string(&b["created"])));
        Ok(proposals)
    }

    /// Check and change a pending record under the same lock. A final
    /// decision records the time; a partial review keeps it pending.
    pub fn change_proposal(
        &self,
        id: &str,
        now: i64,
        change: impl FnOnce(&mut Value) -> Result<()>,
    ) -> Result<Value> {
        let file = named(&self.proposals_folder(), "proposal", id)?;
        locked(self, &file, || {
            let mut value =
                read_json(&file)?.ok_or_else(|| format!("There is no proposal {id}."))?;
            let status = if is_lapsed(&value, now) {
                "lapsed"
            } else {
                string(&value["status"])
            };
            if status != "pending" {
                return Err(format!("Proposal {id} is already {status}.").into());
            }
            change(&mut value)?;
            if value["status"] != "pending" {
                value["decided"] = json!(timestamp(now));
            }
            write_json(self, &file, &value)?;
            Ok(value)
        })
    }

    pub(crate) fn runs_folder(&self) -> PathBuf {
        self.folder.join("runs")
    }

    fn run_file(&self, id: &str) -> Result<PathBuf> {
        named(&self.runs_folder(), "run", id)
    }

    pub fn create_run(&self, mut run: Value, now: i64) -> Result<Value> {
        let id = new_id(now)?;
        run["id"] = json!(id);
        run["started"] = json!(timestamp(now));
        run["status"] = json!("running");
        write_json(self, &self.run_file(&id)?, &run)?;
        Ok(run)
    }

    pub fn get_run(&self, id: &str) -> Result<Option<Value>> {
        self.require_bound_root()?;
        read_json(&self.run_file(id)?)
    }

    pub fn change_run<T>(
        &self,
        id: &str,
        change: impl FnOnce(&mut Value) -> Result<T>,
    ) -> Result<T> {
        let path = self.run_file(id)?;
        locked(self, &path, || {
            let mut value = read_json(&path)?.ok_or_else(|| format!("There is no run {id}."))?;
            let result = change(&mut value)?;
            write_json(self, &path, &value)?;
            Ok(result)
        })
    }

    pub fn list_runs(&self, now: i64) -> Result<Vec<Value>> {
        self.require_bound_root()?;
        let mut runs = Vec::new();
        for (path, value) in records(&self.runs_folder(), valid_id)? {
            if date(&value["finished"]).is_some_and(|done| now - done > KEEP) {
                remove(&path)?;
            } else {
                runs.push(value);
            }
        }
        runs.sort_by(|a, b| string(&b["started"]).cmp(string(&a["started"])));
        Ok(runs)
    }

    fn session_file(&self, id: &str) -> Result<PathBuf> {
        named(&self.folder.join("sessions"), "session", id)
    }

    pub fn write_session(&self, id: &str, session: &Value) -> Result<()> {
        write_json(self, &self.session_file(id)?, session)
    }

    pub fn remove_session(&self, id: &str) -> Result<()> {
        self.require_bound_root()?;
        Ok(remove(&self.session_file(id)?)?)
    }

    pub fn live_sessions(&self, now: i64, alive: impl Fn(&Value) -> bool) -> Result<Vec<Value>> {
        self.require_bound_root()?;
        let mut sessions = Vec::new();
        for (path, value) in records(&self.folder.join("sessions"), valid_id)? {
            let age = date(&value["alive"])
                .or_else(|| date(&value["active"]))
                .map(|at| now - at);
            if age.is_some_and(|age| age > SESSION_STALE) || !alive(&value["pid"]) {
                if age.is_none_or(|age| age > 10 * SESSION_STALE) {
                    remove(&path)?;
                }
            } else {
                sessions.push(value);
            }
        }
        sessions.sort_by(|a, b| string(&b["active"]).cmp(string(&a["active"])));
        Ok(sessions)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: i64 = 1_800_000_000_000;

    fn move_notes(store: &Store, moves: &[(PathBuf, PathBuf)]) -> Result<()> {
        move_notes_in(store, moves, &[])
    }

    fn move_notes_in(store: &Store, moves: &[(PathBuf, PathBuf)], roots: &[PathBuf]) -> Result<()> {
        store.move_notes_with_roots(moves, &CaseTwins::read(moves.iter().map(|(from, _)| from)), roots)
    }

    #[test]
    fn an_excluded_path_keeps_its_place_as_chosen_and_as_found_last() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let base = crate::library::real(tmp.path())?;
        let store = Store::new(base.join("data"));
        // Nothing is made where nothing was written.
        store.access()?;
        assert!(!base.join("data").exists());
        let chosen = base.join("Notes").join("..").join("Notes").join("Data");
        fs::create_dir_all(base.join("Notes").join("Data"))?;
        let file = store.folder.join("access.json");
        // As the released version wrote it: the chosen path alone.
        let written = json!({"libraries": [{"path": base.join("Notes")}], "excluded": [chosen]});
        store.write_access(&written)?;
        assert_eq!(read_json(&file)?, Some(written.clone()));
        let place = |access: &Value| exclusions(access).map(|(_, place)| place.map(str::to_owned)).collect::<Vec<_>>();
        let kept = vec![Some(base.join("Notes").join("Data").to_string_lossy().into_owned())];
        // One load finds the place, has it at once and keeps it.
        assert_eq!(place(&store.access()?), kept);
        assert_eq!(place(&read_json(&file)?.unwrap()), kept);
        assert_eq!(store.access()?["excluded"], written["excluded"]);
        // Not there now: the last place stays, through a write by the app too.
        fs::remove_dir(base.join("Notes").join("Data"))?;
        assert_eq!(place(&store.access()?), kept);
        assert_eq!(place(&read_json(&file)?.unwrap()), kept);
        store.write_access(&written)?;
        assert_eq!(place(&store.access()?), kept);
        // An exclusion taken back takes its place along, one never found has none.
        store.write_access(&json!({"libraries": [], "excluded": [base.join("Gone")]}))?;
        assert_eq!(place(&store.access()?), vec![None]);
        assert!(store.access()?.get(PLACES).is_none());
        Ok(())
    }

    #[test]
    fn a_place_found_late_never_overwrites_a_newer_choice() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let base = crate::library::real(tmp.path())?;
        let store = Store::new(base.join("data"));
        let file = store.folder.join("access.json");
        let (notes, data) = (base.join("Notes"), base.join("Data"));
        store.write_access(&json!({"libraries": [{"path": notes}], "excluded": [data]}))?;
        let read = read_json(&file)?.unwrap();
        let found = with_places(&read, |chosen, _| Some(chosen.to_owned()));
        assert_ne!(found, read);
        // The owner closes the library while the places are looked for.
        store.write_access(&json!({"libraries": [], "excluded": [data]}))?;
        let newer = read_json(&file)?;
        assert!(!store.keep_places(&read, &found)?);
        assert_eq!(read_json(&file)?, newer);
        // Nothing chosen since: kept.
        let read = newer.unwrap();
        let found = with_places(&read, |chosen, _| Some(chosen.to_owned()));
        assert!(store.keep_places(&read, &found)?);
        assert_eq!(read_json(&file)?, Some(found));
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn an_excluded_link_led_elsewhere_has_its_new_place_at_the_next_load() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let base = crate::library::real(tmp.path())?;
        let store = Store::new(base.join("data"));
        let (first, second, link) = (base.join("First"), base.join("Second"), base.join("Link"));
        fs::create_dir(&first)?;
        fs::create_dir(&second)?;
        std::os::unix::fs::symlink(&first, &link)?;
        store.write_access(&json!({"libraries": [], "excluded": [link]}))?;
        let place = |access: Value| exclusions(&access).next().unwrap().1.map(PathBuf::from);
        assert_eq!(place(store.access()?), Some(first));
        // A place is recorded, and the settings are as they were.
        fs::remove_file(&link)?;
        std::os::unix::fs::symlink(&second, &link)?;
        assert_eq!(place(store.access()?), Some(second.clone()));
        fs::remove_file(&link)?;
        assert_eq!(place(store.access()?), Some(second));
        Ok(())
    }

    #[test]
    fn a_choice_made_while_the_places_are_looked_for_is_in_force_at_once() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let base = crate::library::real(tmp.path())?;
        let store = Store::new(base.join("store"));
        let (notes, data) = (base.join("Notes"), base.join("Data"));
        let open = json!({"libraries": [{"path": notes}], "excluded": [data]});
        let withdrawn = json!({"libraries": [], "excluded": [data]});
        // First with places to write, then with nothing to write.
        for places_known in [false, true] {
            store.write_access(&open)?;
            assert_eq!(store.written_access()?.get(PLACES).is_some(), places_known);
            let looks = std::cell::Cell::new(0);
            let access = store.placed_access(|chosen, _| {
                looks.set(looks.get() + 1);
                if looks.get() == 1 {
                    store.write_access(&withdrawn).unwrap();
                }
                Some(chosen.to_owned())
            })?;
            assert_eq!(looks.get(), 2);
            assert_eq!(libraries(&access).count(), 0);
            assert_eq!(exclusions(&access).collect::<Vec<_>>(), [(data.to_str().unwrap(), data.to_str())]);
            assert_eq!(store.written_access()?, access);
        }
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn a_place_that_cannot_be_written_closes_everything_until_it_can() -> Result<()> {
        use std::os::unix::fs::{PermissionsExt, symlink};
        let tmp = tempfile::tempdir()?;
        let base = crate::library::real(tmp.path())?;
        let store = Store::new(base.join("data"));
        let (first, second, link) = (base.join("First"), base.join("Second"), base.join("Link"));
        fs::create_dir(&first)?;
        fs::create_dir(&second)?;
        symlink(&first, &link)?;
        store.write_access(&json!({"libraries": [], "excluded": [link]}))?;
        let writable = |mode| fs::set_permissions(&store.folder, fs::Permissions::from_mode(mode));
        let place = |access: Value| exclusions(&access).next().unwrap().1.map(PathBuf::from);
        let closed = |store: &Store| {
            let error = store.access().unwrap_err().to_string();
            assert!(error.contains("nothing is open to AI"), "{error}");
            assert!(error.contains(&store.access_file().display().to_string()), "{error}");
        };
        writable(0o555)?;
        closed(&store);
        writable(0o755)?;
        assert_eq!(place(store.access()?), Some(first.clone()));
        // A place that is written needs no write.
        writable(0o555)?;
        assert_eq!(place(store.access()?), Some(first.clone()));
        // Led elsewhere meanwhile: closed for every store of the folder, and
        // the place found is not gone by.
        fs::remove_file(&link)?;
        symlink(&second, &link)?;
        closed(&store);
        closed(&Store::new(base.join("data")));
        assert_eq!(place(store.written_access()?), Some(first));
        writable(0o755)?;
        assert_eq!(place(store.access()?), Some(second.clone()));
        assert_eq!(place(store.written_access()?), Some(second));
        Ok(())
    }

    #[test]
    fn two_stores_of_one_folder_never_bring_back_an_old_place() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let base = crate::library::real(tmp.path())?;
        let (one, other) = (Store::new(base.join("store")), Store::new(base.join("store")));
        let rules = json!({"libraries": [], "excluded": [base.join("Link")]});
        let place = |access: Value| exclusions(&access).next().unwrap().1.map(str::to_owned);
        one.write_access(&rules)?;
        assert_eq!(place(one.placed_access(|_, _| Some("First".into()))?).as_deref(), Some("First"));
        assert_eq!(place(other.placed_access(|_, _| Some("Second".into()))?).as_deref(), Some("Second"));
        // Gone: what is known is what the file says, whoever found it.
        let gone = |_: &str, known: Option<&str>| known.map(str::to_owned);
        assert_eq!(place(one.placed_access(gone)?).as_deref(), Some("Second"));
        one.write_access(&rules)?;
        assert_eq!(place(one.written_access()?).as_deref(), Some("Second"));
        assert_eq!(place(other.placed_access(gone)?).as_deref(), Some("Second"));
        Ok(())
    }

    #[test]
    fn a_place_found_is_written_with_the_choices_after_it() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let base = crate::library::real(tmp.path())?;
        // Not "data" beside "Data", which are one folder on Windows.
        let store = Store::new(base.join("store"));
        let data = base.join("Data");
        fs::create_dir(&data)?;
        store.access()?;
        assert!(!base.join("store").exists());
        let rules = json!({"libraries": [], "excluded": [data]});
        store.write_access(&rules)?;
        assert_eq!(store.written_access()?, rules);
        store.access()?;
        fs::remove_dir(&data)?;
        assert_eq!(store.write_newest_access(|| (rules.clone(), 7))?, 7);
        let written = store.written_access()?;
        assert_eq!(exclusions(&written).collect::<Vec<_>>(), [(data.to_str().unwrap(), data.to_str())]);
        assert_eq!(store.access()?, written);
        Ok(())
    }

    #[cfg(windows)]
    #[test]
    fn an_excluded_share_stands_for_itself() {
        let share = r"\\server\share\Notes";
        assert_eq!(exclusion_place(share, None).as_deref(), Some(share));
        assert_eq!(exclusion_place(share, Some(r"D:\Notes")).as_deref(), Some(r"D:\Notes"));
    }

    #[test]
    fn records_share_electron_names_and_round_trip() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let session = tmp.path().join("marklore-gate.session");
        let store = Store::beside_session(&session);
        assert_eq!(store.access()?, json!({"libraries": [], "excluded": []}));
        let note = tmp.path().join("Notes").join("Plan.md");
        let access = json!({"libraries": [{"path": note.parent(), "extra": true}], "excluded": []});
        store.write_access(&access)?;
        assert_eq!(store.access()?, access);
        assert_eq!(read_json(&store.folder.join("access.json"))?, Some(access));
        let context = json!({"file": note, "selection": {"text":"plan","from":2,"to":6}});
        store.write_context(&context)?;
        assert_eq!(store.read_context()?, Some(context));
        store.change_marks(&note, |marks| {
            marks
                .push(json!({"id": "1", "quote": "plan", "answer": {"by": "Codex", "text": "OK"}}));
            Ok(())
        })?;
        let path = store.marks_file(&note)?;
        assert_eq!(path.file_name().unwrap().len(), 21);
        assert_eq!(store.all_marks()?, [store.marks_of(&note)?]);
        assert_eq!(
            store.marks_of(&note.with_file_name("plan.md"))?["marks"][0]["answer"]["text"],
            "OK"
        );
        assert!(tmp.path().join("marklore-gate.ai/access.json").is_file());
        Ok(())
    }

    #[test]
    fn proposal_retention_and_decision_lock() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let store = Store::new(tmp.path());
        let p = store.create_proposal(json!({"kind": "edit"}), NOW)?;
        let id = string(&p["id"]);
        assert!(valid_id(id));
        assert!(store.get_proposal("../access").is_err());
        assert!(!is_lapsed(&p, NOW + LAPSE - 1));
        assert!(is_lapsed(&p, NOW + LAPSE));
        assert!(store.change_proposal(id, NOW + LAPSE, |_| Ok(())).is_err());
        assert_eq!(store.list_proposals(NOW + KEEP + 1)?.len(), 0);
        let p = store.create_proposal(json!({}), NOW)?;
        let id = string(&p["id"]);
        let done = store.change_proposal(id, NOW + 1000, |p| {
            p["status"] = json!("withdrawn");
            Ok(())
        })?;
        assert_eq!(done["decided"], timestamp(NOW + 1000));
        assert!(store.change_proposal(id, NOW + 1000, |_| Ok(())).is_err());
        assert_eq!(store.list_proposals(NOW + KEEP)?.len(), 1);
        Ok(())
    }

    #[test]
    fn sessions_and_runs_follow_their_retention_windows() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let store = Store::new(tmp.path());
        let id = new_id(NOW)?;
        store.write_session(
            &id,
            &json!({"id": id, "pid": 4, "active": timestamp(NOW), "alive": timestamp(NOW + 1000)}),
        )?;
        assert_eq!(
            store
                .live_sessions(NOW + SESSION_STALE, |pid| *pid == 4)?
                .len(),
            1
        );
        assert!(
            store
                .live_sessions(NOW + SESSION_STALE, |_| false)?
                .is_empty()
        );
        assert!(
            store
                .live_sessions(NOW + 1001 + 10 * SESSION_STALE, |_| true)?
                .is_empty()
        );
        assert!(!store.session_file(&id)?.exists());
        let run = store.create_run(json!({"marks": [{"id": "1"}]}), NOW)?;
        let id = string(&run["id"]);
        assert_eq!(store.get_run(id)?, Some(run.clone()));
        store.change_run(id, |value| {
            value["status"] = json!("done");
            value["finished"] = json!(timestamp(NOW));
            Ok(())
        })?;
        assert_eq!(store.list_runs(NOW + KEEP)?.len(), 1);
        assert!(store.list_runs(NOW + KEEP + 1)?.is_empty());
        Ok(())
    }

    #[test]
    fn move_notes_follows_note_folder_undo_case_and_merges() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let lib = tmp.path().join("Notes");
        let old_dir = lib.join("Box");
        let sub_dir = old_dir.join("Sub");
        fs::create_dir_all(&sub_dir)?;
        let note_a = sub_dir.join("Alpha.md");
        let note_b = lib.join("Beta.md");
        let store = Store::new(tmp.path().join("ai"));

        store.change_marks(&note_a, |marks| {
            marks.push(json!({"id": "m1", "quote": "q1", "text": "t1"}));
            Ok(())
        })?;
        store.change_marks(&note_b, |marks| {
            marks.push(json!({"id": "m2", "quote": "q2", "text": "t2"}));
            Ok(())
        })?;

        let t = now();
        let pending = store.create_proposal(
            json!({"kind": "edit", "file": note_a, "note": "Notes/Box/Sub/Alpha.md"}),
            t,
        )?;
        let pending_id = string(&pending["id"]).to_owned();
        let decided = store.create_proposal(
            json!({"kind": "edit", "file": note_a, "note": "Notes/Box/Sub/Alpha.md"}),
            t - 1000,
        )?;
        let decided_id = string(&decided["id"]).to_owned();
        store.change_proposal(&decided_id, t, |p| {
            p["status"] = json!("accepted");
            Ok(())
        })?;
        let lapsed = store.create_proposal(
            json!({"kind": "edit", "file": note_a, "note": "Notes/Box/Sub/Alpha.md"}),
            t - LAPSE - 1000,
        )?;
        let lapsed_id = string(&lapsed["id"]).to_owned();

        let run = store.create_run(
            json!({"marks": [{"id": "m1", "file": note_a}, {"id": "m2", "file": note_b}]}),
            t,
        )?;
        let run_id = string(&run["id"]).to_owned();

        // Rename folder Box -> BoxRenamed
        let new_dir = lib.join("BoxRenamed");
        let moved_a = new_dir.join("Sub").join("Alpha.md");
        move_notes(&store, &[(old_dir.clone(), new_dir.clone())])?;

        assert!(!store.marks_file(&note_a)?.exists());
        assert!(store.marks_file(&moved_a)?.is_file());
        assert_eq!(store.marks_of(&moved_a)?["marks"][0]["id"], "m1");
        assert_eq!(store.marks_of(&moved_a)?["file"], moved_a.to_string_lossy().as_ref());
        assert_eq!(store.marks_of(&note_b)?["marks"][0]["id"], "m2");

        let p_after = store.get_proposal(&pending_id)?.unwrap();
        assert_eq!(p_after["file"], moved_a.to_string_lossy().as_ref());
        assert_eq!(p_after["note"], "Notes/BoxRenamed/Sub/Alpha.md");
        assert_eq!(
            store.get_proposal(&decided_id)?.unwrap()["file"],
            note_a.to_string_lossy().as_ref()
        );
        assert_eq!(
            store.get_proposal(&lapsed_id)?.unwrap()["file"],
            note_a.to_string_lossy().as_ref()
        );

        let r_after = store.get_run(&run_id)?.unwrap();
        assert_eq!(r_after["marks"][0]["file"], moved_a.to_string_lossy().as_ref());
        assert_eq!(r_after["marks"][1]["file"], note_b.to_string_lossy().as_ref());

        // Undo folder rename
        move_notes(&store, &[(new_dir, old_dir)])?;
        assert!(!store.marks_file(&moved_a)?.exists());
        assert!(store.marks_file(&note_a)?.is_file());
        let p_undone = store.get_proposal(&pending_id)?.unwrap();
        assert_eq!(p_undone["file"], note_a.to_string_lossy().as_ref());
        assert_eq!(p_undone["note"], "Notes/Box/Sub/Alpha.md");

        // Case-only rename keeps the file in place and updates `file`
        let upper_b = lib.join("BETA.md");
        move_notes(&store, &[(note_b.clone(), upper_b.clone())])?;
        assert!(store.marks_file(&upper_b)?.is_file());
        assert_eq!(store.marks_of(&upper_b)?["file"], upper_b.to_string_lossy().as_ref());

        // Merging into a destination that already has marks deduplicates by id
        store.change_marks(&note_a, |marks| {
            marks.push(json!({"id": "m2", "quote": "dup", "text": "dup"}));
            Ok(())
        })?;
        move_notes(&store, &[(note_a.clone(), upper_b.clone())])?;
        assert!(!store.marks_file(&note_a)?.exists());
        let merged = store.marks_of(&upper_b)?;
        let ids: Vec<_> = merged["marks"]
            .as_array()
            .unwrap()
            .iter()
            .map(|m| string(&m["id"]).to_owned())
            .collect();
        assert_eq!(ids, vec!["m2".to_string(), "m1".to_string()]);
        assert_eq!(merged["marks"][0]["quote"], "q2");
        Ok(())
    }

    #[test]
    fn renamed_note_handles_windows_and_outside_library() {
        assert_eq!(
            renamed_note(
                "Notes/Box/Sub/Alpha.md",
                r"\\?\D:\Lib\Notes\Box\Sub\Alpha.md",
                r"\\?\D:\Lib\Notes\BoxRenamed\Sub\Alpha.md"
            ),
            "Notes/BoxRenamed/Sub/Alpha.md"
        );
        assert_eq!(
            renamed_note(
                "Notes/Alpha.md",
                r"D:\Lib\Notes\Alpha.md",
                r"D:\Other\Alpha.md"
            ),
            "Notes/Alpha.md"
        );
    }

    #[test]
    fn move_and_trash_match_verbatim_windows_paths() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let store = Store::new(tmp.path().join("ai"));
        let plain = r"D:\Vault\Sub\Note.md";
        let plain_next = r"D:\Vault\Sub\Renamed.md";
        let verbatim_from = PathBuf::from(r"\\?\D:\Vault\Sub\Note.md");
        let verbatim_to = PathBuf::from(r"\\?\D:\Vault\Sub\Renamed.md");

        // Write mark file directly with Windows path to test cross-platform matching
        let hash = format!(
            "{:x}",
            Sha256::digest(plain.to_lowercase().as_bytes())
        );
        let mark_path = tmp
            .path()
            .join("ai")
            .join("marks")
            .join(format!("{}.json", &hash[..16]));
        write_json(
            &store,
            &mark_path,
            &json!({"file": plain, "marks": [{"id": "m1", "quote": "q", "text": "t"}]}),
        )?;
        let p = store.create_proposal(
            json!({"kind": "edit", "file": plain, "note": "Vault/Sub/Note.md"}),
            now(),
        )?;
        let pid = string(&p["id"]).to_owned();

        move_notes(&store, &[(verbatim_from.clone(), verbatim_to.clone())])?;
        assert!(!mark_path.exists());
        let p_after = store.get_proposal(&pid)?.unwrap();
        assert_eq!(p_after["file"], plain_next);
        assert_eq!(p_after["note"], "Vault/Sub/Renamed.md");

        // Trash folder with verbatim prefix
        store.trash_notes(&[PathBuf::from(r"\\?\D:\Vault\Sub")], &CaseTwins::read::<&Path>([]))?;
        let next_hash = format!(
            "{:x}",
            Sha256::digest(plain_next.to_lowercase().as_bytes())
        );
        let trashed = tmp
            .path()
            .join("ai")
            .join("marks")
            .join("trashed")
            .join(format!("{}.json", &next_hash[..16]));
        assert!(trashed.is_file());
        let p_trashed = store.get_proposal(&pid)?.unwrap();
        assert_eq!(p_trashed["status"], "failed");
        assert_eq!(
            p_trashed["error"],
            "The owner moved this note to the Recycle Bin."
        );
        assert!(p_trashed["decided"].is_string());
        Ok(())
    }

    #[test]
    fn trash_notes_archives_marks_overwrites_safely_and_fails_pending_only() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let lib = tmp.path().join("Notes");
        let sub = lib.join("Sub");
        fs::create_dir_all(&sub)?;
        let note = sub.join("Doomed.md");
        let keep = lib.join("Keep.md");
        let store = Store::new(tmp.path().join("ai"));

        store.change_marks(&note, |m| {
            m.push(json!({"id": "m1", "quote": "old", "text": "t"}));
            Ok(())
        })?;
        store.change_marks(&keep, |m| {
            m.push(json!({"id": "m2", "quote": "keep", "text": "t"}));
            Ok(())
        })?;
        let t = now();
        let pending = store.create_proposal(
            json!({"kind": "edit", "file": note, "note": "Notes/Sub/Doomed.md"}),
            t,
        )?;
        let pending_id = string(&pending["id"]).to_owned();
        let decided = store.create_proposal(
            json!({"kind": "edit", "file": note, "note": "Notes/Sub/Doomed.md"}),
            t - 1000,
        )?;
        let decided_id = string(&decided["id"]).to_owned();
        store.change_proposal(&decided_id, t, |p| {
            p["status"] = json!("rejected");
            Ok(())
        })?;

        store.trash_notes(&[sub.clone()], &CaseTwins::read([&sub]))?;
        let m_from = store.marks_file(&note)?;
        assert!(!m_from.exists());
        let m_trashed = tmp
            .path()
            .join("ai")
            .join("marks")
            .join("trashed")
            .join(m_from.file_name().unwrap());
        assert!(m_trashed.is_file());
        assert!(store.marks_file(&keep)?.is_file());

        let p_after = store.get_proposal(&pending_id)?.unwrap();
        assert_eq!(p_after["status"], "failed");
        assert_eq!(
            p_after["error"],
            "The owner moved this note to the Recycle Bin."
        );
        assert!(p_after["decided"].is_string());
        assert_eq!(store.get_proposal(&decided_id)?.unwrap()["status"], "rejected");

        // Re-creating and trashing the same path again overwrites marks/trashed cleanly.
        store.change_marks(&note, |m| {
            m.push(json!({"id": "m3", "quote": "new", "text": "t2"}));
            Ok(())
        })?;
        store.trash_notes(&[note.clone()], &CaseTwins::read([&note]))?;
        assert!(!m_from.exists());
        let trashed_doc = read_json(&m_trashed)?.unwrap();
        assert_eq!(trashed_doc["marks"][0]["id"], "m3");
        Ok(())
    }

    #[test]
    fn move_notes_handles_chained_batch_renames() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let lib = tmp.path().join("Notes");
        fs::create_dir_all(&lib)?;
        let a = lib.join("Alpha.md");
        let b = lib.join("Beta.md");
        let c = lib.join("Gamma.md");
        let store = Store::new(tmp.path().join("ai"));

        store.change_marks(&a, |m| {
            m.push(json!({"id": "ma", "quote": "qa", "text": "ta"}));
            Ok(())
        })?;
        store.change_marks(&b, |m| {
            m.push(json!({"id": "mb", "quote": "qb", "text": "tb"}));
            Ok(())
        })?;
        let t = now();
        let pa = store.create_proposal(json!({"kind": "edit", "file": a, "note": "Notes/Alpha.md"}), t)?;
        let pb = store.create_proposal(json!({"kind": "edit", "file": b, "note": "Notes/Beta.md"}), t)?;
        let pa_id = string(&pa["id"]).to_owned();
        let pb_id = string(&pb["id"]).to_owned();
        let run = store.create_run(
            json!({"marks": [{"id": "ma", "file": a}, {"id": "mb", "file": b}]}),
            t,
        )?;
        let run_id = string(&run["id"]).to_owned();

        // Rotate so each of A, B, C is the middle node in at least one chain
        // (guaranteed to hit hash(source) < hash(middle) regardless of temp path).
        // Chain 1: B -> C, A -> B (B is middle)
        move_notes(&store, &[(b.clone(), c.clone()), (a.clone(), b.clone())])?;
        assert!(!store.marks_file(&a)?.exists());
        let b_marks: Vec<_> = store.marks_of(&b)?["marks"]
            .as_array()
            .unwrap()
            .iter()
            .map(|m| string(&m["id"]).to_owned())
            .collect();
        let c_marks: Vec<_> = store.marks_of(&c)?["marks"]
            .as_array()
            .unwrap()
            .iter()
            .map(|m| string(&m["id"]).to_owned())
            .collect();
        assert_eq!(b_marks, vec!["ma".to_string()]);
        assert_eq!(c_marks, vec!["mb".to_string()]);
        assert_eq!(store.get_proposal(&pa_id)?.unwrap()["file"], b.to_string_lossy().as_ref());
        assert_eq!(store.get_proposal(&pb_id)?.unwrap()["file"], c.to_string_lossy().as_ref());
        let r1 = store.get_run(&run_id)?.unwrap();
        assert_eq!(r1["marks"][0]["file"], b.to_string_lossy().as_ref());
        assert_eq!(r1["marks"][1]["file"], c.to_string_lossy().as_ref());

        // Chain 2 (at B=ma, C=mb): C -> A, B -> C (C is middle; B -> C, C -> A)
        move_notes(&store, &[(c.clone(), a.clone()), (b.clone(), c.clone())])?;
        assert!(!store.marks_file(&b)?.exists());
        let c_marks2: Vec<_> = store.marks_of(&c)?["marks"]
            .as_array()
            .unwrap()
            .iter()
            .map(|m| string(&m["id"]).to_owned())
            .collect();
        let a_marks2: Vec<_> = store.marks_of(&a)?["marks"]
            .as_array()
            .unwrap()
            .iter()
            .map(|m| string(&m["id"]).to_owned())
            .collect();
        assert_eq!(c_marks2, vec!["ma".to_string()]);
        assert_eq!(a_marks2, vec!["mb".to_string()]);
        assert_eq!(store.get_proposal(&pa_id)?.unwrap()["file"], c.to_string_lossy().as_ref());
        assert_eq!(store.get_proposal(&pb_id)?.unwrap()["file"], a.to_string_lossy().as_ref());

        // Chain 3 (at C=ma, A=mb): A -> B, C -> A (A is middle; C -> A, A -> B)
        move_notes(&store, &[(a.clone(), b.clone()), (c.clone(), a.clone())])?;
        assert!(!store.marks_file(&c)?.exists());
        let a_marks3: Vec<_> = store.marks_of(&a)?["marks"]
            .as_array()
            .unwrap()
            .iter()
            .map(|m| string(&m["id"]).to_owned())
            .collect();
        let b_marks3: Vec<_> = store.marks_of(&b)?["marks"]
            .as_array()
            .unwrap()
            .iter()
            .map(|m| string(&m["id"]).to_owned())
            .collect();
        assert_eq!(a_marks3, vec!["ma".to_string()]);
        assert_eq!(b_marks3, vec!["mb".to_string()]);
        assert_eq!(store.get_proposal(&pa_id)?.unwrap()["file"], a.to_string_lossy().as_ref());
        assert_eq!(store.get_proposal(&pb_id)?.unwrap()["file"], b.to_string_lossy().as_ref());
        let r3 = store.get_run(&run_id)?.unwrap();
        assert_eq!(r3["marks"][0]["file"], a.to_string_lossy().as_ref());
        assert_eq!(r3["marks"][1]["file"], b.to_string_lossy().as_ref());
        Ok(())
    }

    #[test]
    fn move_notes_handles_swapped_batch_renames() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let lib = tmp.path().join("Notes");
        fs::create_dir_all(&lib)?;
        let a = lib.join("Alpha.md");
        let b = lib.join("Beta.md");
        let store = Store::new(tmp.path().join("ai"));

        store.change_marks(&a, |m| {
            m.push(json!({"id": "ma", "quote": "qa", "text": "ta"}));
            Ok(())
        })?;
        store.change_marks(&b, |m| {
            m.push(json!({"id": "mb", "quote": "qb", "text": "tb"}));
            Ok(())
        })?;
        let t = now();
        let pa = store.create_proposal(json!({"kind": "edit", "file": a, "note": "Notes/Alpha.md"}), t)?;
        let pb = store.create_proposal(json!({"kind": "edit", "file": b, "note": "Notes/Beta.md"}), t)?;
        let pa_id = string(&pa["id"]).to_owned();
        let pb_id = string(&pb["id"]).to_owned();
        let run = store.create_run(
            json!({"marks": [{"id": "ma", "file": a}, {"id": "mb", "file": b}]}),
            t,
        )?;
        let run_id = string(&run["id"]).to_owned();

        move_notes(&store, &[(a.clone(), b.clone()), (b.clone(), a.clone())])?;
        let a_marks: Vec<_> = store.marks_of(&a)?["marks"]
            .as_array()
            .unwrap()
            .iter()
            .map(|m| string(&m["id"]).to_owned())
            .collect();
        let b_marks: Vec<_> = store.marks_of(&b)?["marks"]
            .as_array()
            .unwrap()
            .iter()
            .map(|m| string(&m["id"]).to_owned())
            .collect();
        assert_eq!(a_marks, vec!["mb".to_string()]);
        assert_eq!(b_marks, vec!["ma".to_string()]);
        assert_eq!(store.marks_of(&a)?["file"], a.to_string_lossy().as_ref());
        assert_eq!(store.marks_of(&b)?["file"], b.to_string_lossy().as_ref());
        assert_eq!(store.get_proposal(&pa_id)?.unwrap()["file"], b.to_string_lossy().as_ref());
        assert_eq!(store.get_proposal(&pb_id)?.unwrap()["file"], a.to_string_lossy().as_ref());
        let r_after = store.get_run(&run_id)?.unwrap();
        assert_eq!(r_after["marks"][0]["file"], b.to_string_lossy().as_ref());
        assert_eq!(r_after["marks"][1]["file"], a.to_string_lossy().as_ref());
        Ok(())
    }

    #[test]
    fn move_notes_recomputes_proposal_note_across_libraries() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let lib_a = tmp.path().join("LibA");
        let lib_b = tmp.path().join("LibB");
        let sub_b = lib_b.join("Sub");
        fs::create_dir_all(&lib_a)?;
        fs::create_dir_all(&sub_b)?;
        let from = lib_a.join("Note.md");
        let to = sub_b.join("Note.md");
        let store = Store::new(tmp.path().join("ai"));
        let p = store.create_proposal(
            json!({"kind": "edit", "file": from, "note": "LibA/Note.md"}),
            now(),
        )?;
        let pid = string(&p["id"]).to_owned();

        move_notes_in(&store, &[(from, to.clone())], &[lib_a, lib_b])?;
        let after = store.get_proposal(&pid)?.unwrap();
        assert_eq!(after["file"], to.to_string_lossy().as_ref());
        assert_eq!(after["note"], "LibB/Sub/Note.md");
        Ok(())
    }

    /// The table of which paths go along with a move, one waiting proposal
    /// for each path.
    #[test]
    fn moved_paths() -> Result<()> {
        let table = include_str!("../../marklore-core/tests/fixtures/rules/moved-paths.tsv");
        let tmp = tempfile::tempdir()?;
        let store = Store::new(tmp.path().join("ai"));
        let lib = Path::new("/lib");
        let twins = CaseTwins::read::<&Path>([]).with(lib, "a.md").with(lib, "box");
        let moves = ["A.md", "Box", "Long.md"]
            .map(|name| (PathBuf::from(format!("/lib/{name}")), PathBuf::from(format!("/lib/Done/{name}"))));
        let mut waiting = Vec::new();
        for row in table.lines().skip(1) {
            let (path, after) = row.split_once('\t').unwrap();
            let proposal = json!({"kind": "edit", "file": format!("/lib/{path}"), "note": format!("lib/{path}")});
            waiting.push((string(&store.create_proposal(proposal, now())?["id"]).to_owned(), after));
        }
        store.move_notes_with_roots(&moves, &twins, &[])?;
        for (id, after) in waiting {
            assert_eq!(store.get_proposal(&id)?.unwrap()["file"], format!("/lib/{after}"));
        }
        Ok(())
    }

    /// The same table for the Recycle Bin: with an entry goes what would go
    /// along with its move.
    #[test]
    fn trashed_paths() -> Result<()> {
        let table = include_str!("../../marklore-core/tests/fixtures/rules/moved-paths.tsv");
        let tmp = tempfile::tempdir()?;
        let store = Store::new(tmp.path().join("ai"));
        let lib = Path::new("/lib");
        let twins = CaseTwins::read::<&Path>([]).with(lib, "a.md").with(lib, "box");
        let mut waiting = Vec::new();
        for row in table.lines().skip(1) {
            let (path, after) = row.split_once('\t').unwrap();
            let proposal = json!({"kind": "edit", "file": format!("/lib/{path}"), "note": format!("lib/{path}")});
            waiting.push((string(&store.create_proposal(proposal, now())?["id"]).to_owned(), path, after));
        }
        store.trash_notes(&["A.md", "Box", "Long.md"].map(|name| lib.join(name)), &twins)?;
        for (id, path, after) in waiting {
            let status = if after == path { "pending" } else { "failed" };
            assert_eq!(store.get_proposal(&id)?.unwrap()["status"], status, "{path}");
        }
        Ok(())
    }

    #[test]
    fn move_notes_prefers_nested_library_over_outer_library() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let outer = tmp.path().join("Notes");
        let nested = outer.join("Work");
        fs::create_dir_all(&nested)?;
        let from = outer.join("a.md");
        let to = nested.join("a.md");
        let store = Store::new(tmp.path().join("ai"));
        store.change_marks(&from, |m| {
            m.push(json!({"id": "m1", "quote": "q", "text": "t"}));
            Ok(())
        })?;
        let p = store.create_proposal(
            json!({"kind": "edit", "file": from, "note": "Notes/a.md"}),
            now(),
        )?;
        let pid = string(&p["id"]).to_owned();

        move_notes_in(&store, &[(from, to.clone())], &[outer, nested])?;
        let after = store.get_proposal(&pid)?.unwrap();
        assert_eq!(after["file"], to.to_string_lossy().as_ref());
        assert_eq!(after["note"], "Work/a.md");
        assert_eq!(store.marks_of(&to)?["marks"][0]["id"], "m1");
        Ok(())
    }

    #[test]
    fn move_notes_disambiguates_library_names_in_access_order() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        // Canonical, as Marklore opens a library root.
        let base = crate::library::real(tmp.path())?;
        let unopened = base.join("A").join("Notes");
        let opened = base.join("B").join("Notes");
        let other = base.join("Other");
        fs::create_dir_all(&unopened)?;
        fs::create_dir_all(&opened)?;
        fs::create_dir_all(&other)?;
        let from = other.join("a.md");
        let to = opened.join("a.md");
        let store = Store::new(base.join("ai"));
        store.write_access(&json!({"libraries": [{"path": opened}]}))?;
        let p = store.create_proposal(
            json!({"kind": "edit", "file": from, "note": "Other/a.md"}),
            now(),
        )?;
        let pid = string(&p["id"]).to_owned();

        move_notes_in(&store, &[(from, to.clone())], &[unopened, opened])?;
        let after = store.get_proposal(&pid)?.unwrap();
        assert_eq!(after["file"], to.to_string_lossy().as_ref());
        assert_eq!(after["note"], "Notes/a.md");
        Ok(())
    }
}
