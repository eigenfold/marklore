//! Settings → AI 助手 apart from the page itself (Electron
//! `desktop/ai-bridge.mjs`): `access.json` follows the library folder ticked
//! for AI and the excluded folders, so the MCP server (`--mcp`) reads only
//! those; and each assistant's connection (`marklore_ai::connect`) with how
//! many of its sessions use this copy now. The page is `settings_ui/ai.rs`.

use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, Instant};

use gpui::{App, Context};
use marklore_ai::connect::{Connections, Kind, Setup, State, Status};
use marklore_ai::store::{Store, now};
use marklore_core::excluded::excluded_key;
use marklore_core::i18n::{t, tf};
use marklore_core::paths::strip_verbatim_prefix;
use marklore_core::selfupdate::MCP_EXE_NAME;
use serde_json::{Value, json};

use crate::ai_runs::Signal;
use crate::settings::Settings;
use crate::shell::Shell;

fn store() -> Store {
    Store::beside_session(&crate::session::session_path())
}

/// A path as the owner reads it (verbatim prefix stripped).
pub(crate) fn plain(path: &Path) -> String {
    strip_verbatim_prefix(&path.to_string_lossy())
}

/// The library folders, in the order the page lists them.
pub(crate) fn roots(shell: &Shell) -> Vec<PathBuf> {
    shell.roots().iter().map(|path| PathBuf::from(plain(path))).collect()
}

/// What the owner chose to open to AI, and what access.json opens so far.
struct AccessState {
    chosen: Option<Value>,
    /// How many choices there were: a write is for one of them.
    serial: u64,
    /// None: the file was not read yet this run.
    written: Option<Value>,
    /// The owner was told that a withdrawal is not in effect yet.
    told: bool,
    /// Closed once the newest choice is written.
    waiting: Vec<Signal>,
}

impl AccessState {
    /// Whether AI may still read what the newest choice takes away. A file
    /// that was not read yet may open anything.
    fn withdrawal_waits(&self) -> bool {
        self.chosen != self.written
            && self.chosen.as_ref().is_some_and(|chosen| {
                self.written.as_ref().is_none_or(|written| withdraws(written, chosen))
            })
    }
}

/// The writes of access.json, off the UI thread: its lock can take seconds.
/// Guarded as those of the session (`session.rs`): one at a time, and only
/// for the newest choice.
struct AccessWrites {
    state: Mutex<AccessState>,
    writing: Mutex<()>,
}

static ACCESS: AccessWrites = AccessWrites::new();

/// An ordinary write is done by then: nothing is said before, so nothing
/// flashes, and one that failed is tried again after it.
const ORDINARY_WRITE: Duration = crate::shell_style::motion::SLOW;

impl AccessWrites {
    const fn new() -> Self {
        Self {
            state: Mutex::new(AccessState {
                chosen: None,
                serial: 0,
                written: None,
                told: false,
                waiting: Vec::new(),
            }),
            writing: Mutex::new(()),
        }
    }

    fn state(&self) -> MutexGuard<'_, AccessState> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Writes `value` in the background, unless it is the newest choice already.
    fn sync(&'static self, store: Store, value: Value) {
        let Some(serial) = self.choose(value) else { return };
        std::thread::spawn(move || {
            // Where the excluded folders lead is asked of the disk, which can
            // be slow: after the write, so no newer choice waits for it.
            if self.write(&store, serial, std::thread::sleep)
                && let Err(e) = store.access()
            {
                crate::log(&format!("ai access: {e}"));
            }
        });
    }

    fn choose(&self, value: Value) -> Option<u64> {
        let mut state = self.state();
        if state.chosen.as_ref() == Some(&value) {
            return None;
        }
        state.chosen = Some(value);
        state.serial += 1;
        Some(state.serial)
    }

    /// Writes choice `serial`, again after a growing pause while that fails
    /// and no newer one took its place. Whether the file was written.
    fn write(&self, store: &Store, serial: u64, mut pause: impl FnMut(Duration)) -> bool {
        let mut wait = ORDINARY_WRITE;
        loop {
            match self.try_write(store, serial) {
                Ok(written) => return written,
                Err(e) => crate::log(&format!("ai access: {e}")),
            }
            pause(wait);
            wait *= 2;
        }
    }

    fn try_write(&self, store: &Store, serial: u64) -> marklore_ai::store::Result<bool> {
        let _one = self.writing.lock().unwrap_or_else(|e| e.into_inner());
        let (value, known) = {
            let state = self.state();
            match &state.chosen {
                Some(value) if state.serial == serial => (value.clone(), state.written.is_some()),
                _ => return Ok(false),
            }
        };
        let mut untouched = false;
        if !known && let Ok(before) = store.written_access() {
            // Nothing opened and nothing written before: leave the profile as it is.
            untouched = libraries(&before).is_empty() && libraries(&value).is_empty();
            self.state().written = Some(before);
        }
        if !untouched {
            store.write_access(&value)?;
        }
        let mut state = self.state();
        state.written = Some(value);
        if state.serial == serial {
            state.told = false;
            for signal in state.waiting.drain(..) {
                signal.close();
            }
        }
        Ok(!untouched)
    }

    /// Closes when the newest choice is written; None when it is.
    fn unwritten(&self) -> Option<Signal> {
        let mut state = self.state();
        if state.chosen == state.written {
            return None;
        }
        let signal = Signal::default();
        state.waiting.push(signal.clone());
        Some(signal)
    }

    /// Whether the owner has to be told that a withdrawal is not in effect
    /// yet; from then on the settings page says so until it is.
    fn tell(&self) -> bool {
        let mut state = self.state();
        let waits = state.withdrawal_waits();
        state.told |= waits;
        waits
    }

    fn warning(&self) -> Option<&'static str> {
        let state = self.state();
        (state.told && state.withdrawal_waits()).then(withdrawal_text)
    }
}

/// The keys of the libraries that rules in access.json open.
fn libraries(access: &Value) -> Vec<String> {
    let list = access["libraries"].as_array().map(Vec::as_slice).unwrap_or_default();
    list.iter().filter_map(|l| l["path"].as_str()).map(excluded_key).collect()
}

/// Whether AI may read less by the rules `next` than by the rules `before`.
fn withdraws(before: &Value, next: &Value) -> bool {
    let excluded = |access: &Value| -> Vec<String> {
        let list = access["excluded"].as_array().map(Vec::as_slice).unwrap_or_default();
        list.iter().filter_map(Value::as_str).map(excluded_key).collect()
    };
    let (open, left_out) = (libraries(before), excluded(before));
    let still_open = libraries(next);
    !open.is_empty()
        && (open.iter().any(|l| !still_open.contains(l))
            || excluded(next).iter().any(|e| !left_out.contains(e)))
}

fn withdrawal_text() -> &'static str {
    t("新的 AI 读取范围还没有生效，AI 仍可能读到已关闭或排除的内容；Marklore 会继续重试")
}

/// What the settings page says while AI may still read what was turned off.
pub(crate) fn withdrawal_warning() -> Option<&'static str> {
    ACCESS.warning()
}

/// Brings access.json in step with the library folder and the settings, in
/// the background. Cheap when nothing changed; called at start, when the
/// library changes and when settings are applied.
pub(crate) fn sync_access(shell: &Shell) {
    let roots = roots(shell);
    ROOTS.with(|r| *r.borrow_mut() = roots.clone());
    // A test run must not change what the app installed on the same computer opens to AI.
    if !cfg!(test) {
        ACCESS.sync(store(), access_for(&roots, &crate::settings::current()));
    }
}

/// [`sync_access`], and tells the owner when something turned off can still be
/// read because the write takes long or fails. Quitting waits for the write.
pub(crate) fn sync_access_and_tell(shell: &Shell, cx: &mut Context<Shell>) {
    sync_access(shell);
    let Some(written) = ACCESS.unwritten() else { return };
    let quit = App::on_app_quit(cx, |_| {
        let written = ACCESS.unwritten();
        async move {
            if let Some(written) = written {
                while written.next().await {}
            }
        }
    });
    cx.spawn(async move |this, cx| {
        let _quit = quit;
        cx.background_executor().timer(ORDINARY_WRITE).await;
        let told = this
            .update(cx, |shell, cx| {
                let waits = ACCESS.tell();
                if waits {
                    shell.show_toast(withdrawal_text(), false, cx);
                    redraw_settings(shell, cx);
                }
                waits
            })
            .unwrap_or(false);
        while written.next().await {}
        if told {
            let _ = this.update(cx, redraw_settings);
        }
    })
    .detach();
}

fn redraw_settings(shell: &mut Shell, cx: &mut Context<Shell>) {
    shell.settings_search.update(cx, |_, cx| cx.notify());
    cx.notify();
}

thread_local! {
    /// The library folders as last synced, for the page (drawn while the
    /// shell is borrowed).
    static ROOTS: RefCell<Vec<PathBuf>> = const { RefCell::new(Vec::new()) };
}

pub(crate) fn known_roots() -> Vec<PathBuf> {
    ROOTS.with(|r| r.borrow().clone())
}

/// Takes a library that is being removed or added anew off the list of those
/// open to AI, so adding a folder again does not open it by itself. The caller
/// saves the settings.
pub(crate) fn close_library(root: &Path) {
    let key = excluded_key(&plain(root));
    let mut next = crate::settings::current();
    next.ai_libraries.retain(|p| excluded_key(p) != key);
    crate::settings::set(next);
}

/// The rules for access.json: the libraries opened to AI that are still in
/// the app, and the folders left out of search.
fn access_for(roots: &[PathBuf], s: &Settings) -> Value {
    let chosen: Vec<String> = s.ai_libraries.iter().map(|p| excluded_key(p)).collect();
    let libraries: Vec<Value> = roots
        .iter()
        .map(|r| plain(r))
        .filter(|r| chosen.contains(&excluded_key(r)))
        .map(|r| json!({ "path": r }))
        .collect();
    json!({ "libraries": libraries, "excluded": s.search_exclude })
}

/// Returns `marklore-mcp.exe` beside `exe` when that file exists.
pub(crate) fn sibling_mcp_exe(exe: &Path) -> Option<PathBuf> {
    let candidate = exe.parent().filter(|p| !p.as_os_str().is_empty())?.join(MCP_EXE_NAME);
    candidate.is_file().then_some(candidate)
}

/// How an assistant starts this copy's server.
pub(crate) fn setup_with(exe: &Path, env_data_dir: Option<&Path>) -> Setup {
    let mut env = Vec::new();
    if let Some(dir) = env_data_dir {
        let abs = std::path::absolute(dir).unwrap_or_else(|_| dir.to_path_buf());
        env.push((crate::desktop::DATA_DIR_ENV.into(), plain(&abs)));
    }
    let (command, args) = match sibling_mcp_exe(exe) {
        Some(mcp) => (plain(&mcp), Vec::new()),
        None => (plain(exe), vec!["--mcp".into()]),
    };
    Setup { command, args, env }
}

pub(crate) fn setup_for_info(
    exe: &Path,
    info: &crate::desktop::DataDirInfo,
    legacy_env: Option<&std::ffi::OsStr>,
) -> Setup {
    let legacy_set = legacy_env
        .is_some_and(|v| !v.is_empty() && v.to_str().is_none_or(|s| !s.trim().is_empty()));
    let env_dir = ((info.source == crate::desktop::DataSource::Env || legacy_set)
        && !info.path.is_empty())
    .then(|| PathBuf::from(&info.path));
    setup_with(exe, env_dir.as_deref())
}

pub(crate) fn setup() -> Option<Setup> {
    let exe = std::env::current_exe().ok()?;
    let info = crate::desktop::data_dir_info();
    Some(setup_for_info(
        &exe,
        &info,
        std::env::var_os(crate::desktop::LEGACY_DATA_DIR_ENV).as_deref(),
    ))
}

fn with_legacy_alias(conns: Connections, exe: &Path) -> Connections {
    if sibling_mcp_exe(exe).is_some() {
        conns.with_alias(plain(exe), vec!["--mcp".into()])
    } else {
        conns
    }
}

/// The assistants' settings files. A scripted run touches them only when both
/// places are given (CLAUDE_CONFIG_DIR, CODEX_HOME), never the owner's own;
/// unit tests never (settings search reads the snapshot).
fn connections() -> Option<Connections> {
    if cfg!(test)
        || (crate::appshell::scripted()
            && (std::env::var_os("CLAUDE_CONFIG_DIR").is_none() || std::env::var_os("CODEX_HOME").is_none()))
    {
        return None;
    }
    let exe = std::env::current_exe().ok()?;
    let conns = Connections::from_env(setup()?)?;
    Some(with_legacy_alias(conns, &exe))
}

#[derive(Clone, Debug)]
pub(crate) struct Connection {
    pub status: Status,
    /// Sessions of this assistant using this copy's server now.
    pub sessions: usize,
}

#[derive(Clone, Debug)]
pub(crate) struct Snapshot {
    at: Instant,
    /// Empty when the assistants' settings cannot be reached.
    pub connections: Vec<Connection>,
}

thread_local! {
    static SNAPSHOT: RefCell<Option<Snapshot>> = const { RefCell::new(None) };
}

/// Read again at most every few seconds while the page is drawn: the
/// assistants change their files and sessions come and go.
const FRESH_SECS: u64 = 3;

pub(crate) fn snapshot() -> Snapshot {
    SNAPSHOT.with(|cell| {
        let mut cell = cell.borrow_mut();
        if let Some(s) = cell.as_ref().filter(|s| s.at.elapsed().as_secs() < FRESH_SECS) {
            return s.clone();
        }
        let s = read_snapshot();
        *cell = Some(s.clone());
        s
    })
}

pub(crate) fn invalidate() {
    SNAPSHOT.with(|cell| *cell.borrow_mut() = None);
}

#[cfg(test)]
pub(crate) fn seed_snapshot(connections: Vec<Connection>) {
    SNAPSHOT.with(|cell| *cell.borrow_mut() = Some(Snapshot { at: Instant::now(), connections }));
}

fn read_snapshot() -> Snapshot {
    let Some(conns) = connections() else {
        return Snapshot { at: Instant::now(), connections: Vec::new() };
    };
    let live = store()
        .live_sessions(now(), |pid| pid.as_u64().is_some_and(|p| running(p as u32)))
        .unwrap_or_default();
    let connections = Kind::ALL
        .into_iter()
        .map(|kind| Connection {
            status: conns.status(kind),
            sessions: live
                .iter()
                .filter(|s| s["client"].as_str().is_some_and(|c| kind.client_matches(c)))
                .count(),
        })
        .collect();
    Snapshot { at: Instant::now(), connections }
}

/// Connects or disconnects an assistant; the message for the toast.
pub(crate) fn change(kind: Kind, connect: bool) -> Result<String, String> {
    let conns = connections().ok_or_else(|| t("找不到 AI 助手的设置位置").to_string())?;
    let before = conns.status(kind);
    if before.state == State::Unreadable {
        return Err(tf!("无法读取 {name} 的设置文件：{file}", name => kind.name(), file => plain(&before.file)));
    }
    let result = if connect { conns.connect(kind) } else { conns.disconnect(kind) };
    invalidate();
    result.map_err(|e| e.to_string())?;
    Ok(if connect {
        tf!("已连接 {}，新开的会话即可使用 Marklore", kind.name())
    } else {
        tf!("已断开 {}", kind.name())
    })
}

/// Button configuration for an assistant row (`224 px` control column).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum ConnectionButtons {
    Single {
        label: String,
        connect: Option<bool>,
    },
    Pair {
        primary_label: &'static str,
        secondary_label: &'static str,
    },
}

/// What button(s) an assistant row shows in the `224 px` control column.
pub(crate) fn button_layout(c: &Connection) -> ConnectionButtons {
    match &c.status.state {
        State::None if c.status.installed => ConnectionButtons::Single {
            label: t("连接").into(),
            connect: Some(true),
        },
        State::None => ConnectionButtons::Single {
            label: t("连接（未检测到）").into(),
            connect: Some(true),
        },
        State::Ok if c.sessions > 0 => ConnectionButtons::Single {
            label: tf!("已连接（{} 个会话）· 断开", c.sessions),
            connect: Some(false),
        },
        State::Ok => ConnectionButtons::Single {
            label: t("已连接 · 断开").into(),
            connect: Some(false),
        },
        State::Other { .. } => ConnectionButtons::Pair {
            primary_label: t("改连这一份"),
            secondary_label: t("断开"),
        },
        State::Unreadable => ConnectionButtons::Single {
            label: t("无法读取设置").into(),
            connect: None,
        },
    }
}

/// Inline warning shown under the assistant label only when action is needed.
pub(crate) fn warning_text(c: &Connection) -> Option<&'static str> {
    match &c.status.state {
        State::Other { missing: false, .. } => Some(t("已连接另一份 Marklore；改连后另一份将断开")),
        State::Other { missing: true, .. } => Some(t("原连接的 Marklore 现在不可用；改连会替换它，新会话起生效")),
        State::Unreadable => Some(t("无法读取设置文件，请先检查文件格式")),
        _ => None,
    }
}

/// Live connection details shown in the assistant row's info tooltip.
pub(crate) fn tooltip_text(c: &Connection) -> String {
    let file = plain(&c.status.file);
    let name = c.status.kind.name();
    match &c.status.state {
        State::Ok if c.sessions == 1 => tf!(
            "已连接，1 个会话正在使用 Marklore\n设置文件：{file}",
            file => file
        ),
        State::Ok if c.sessions > 0 => tf!(
            "已连接，{count} 个会话正在使用 Marklore\n设置文件：{file}",
            count => c.sessions,
            file => file
        ),
        State::Ok => tf!("已连接，新开的会话即可使用 Marklore\n设置文件：{file}", file => file),
        State::Other { command, missing: true } => tf!(
            "原连接的 Marklore 现在不可用（已移动、删除，或所在磁盘未接入）：{command}\n改连会替换这项连接，磁盘接回后也不恢复；新会话起改用当前 Marklore\n设置文件：{file}",
            command => command,
            file => file
        ),
        State::Other { command, .. } => tf!(
            "当前连接的是另一份 Marklore：{command}\n改连后将改为连接当前 Marklore，不再连接另一份\n设置文件：{file}",
            command => command,
            file => file
        ),
        State::Unreadable => tf!(
            "无法读取 {name} 的设置文件：{file}\n请修复该文件后再连接",
            name => name,
            file => file
        ),
        State::None if c.status.installed => tf!(
            "未连接\n连接后，{name} 新开的会话即可使用 Marklore\n设置文件：{file}",
            name => name,
            file => file
        ),
        State::None => tf!(
            "未连接，本机未检测到 {name}\n仍可写入配置，安装后新开的会话即可使用\n设置文件：{file}",
            name => name,
            file => file
        ),
    }
}

/// Whether a process still runs (a session's server).
#[cfg(windows)]
fn running(pid: u32) -> bool {
    // The handle type as desktop.rs and watch.rs declare it.
    type Handle = isize;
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
        if handle == 0 {
            return GetLastError() == ERROR_ACCESS_DENIED;
        }
        // Still running: waiting on it does not end at once.
        let state = WaitForSingleObject(handle, 0);
        CloseHandle(handle);
        state == WAIT_TIMEOUT
    }
}

/// Whether a process still runs: signal 0 checks that it exists without
/// touching it (EPERM: it runs under another user). macOS has no `/proc`.
#[cfg(unix)]
fn running(pid: u32) -> bool {
    unsafe extern "C" {
        fn kill(pid: i32, sig: i32) -> i32;
    }
    const EPERM: i32 = 1;
    let Ok(pid) = i32::try_from(pid) else {
        return false;
    };
    if pid <= 0 {
        return false;
    }
    // SAFETY: signal 0 sends nothing; it only reports whether the process exists.
    let sent = unsafe { kill(pid, 0) };
    sent == 0 || std::io::Error::last_os_error().raw_os_error() == Some(EPERM)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rules(libraries: &[&str], excluded: &[&str]) -> Value {
        let libraries: Vec<Value> = libraries.iter().map(|l| json!({ "path": l })).collect();
        json!({ "libraries": libraries, "excluded": excluded })
    }

    /// A data folder of its own, and the store in it with access.json's path.
    fn access_store(name: &str) -> (PathBuf, Store, PathBuf) {
        let dir = std::env::temp_dir().join(format!("marklore-ai-access-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let store = Store::new(dir.join("ai"));
        store.ensure_folder().unwrap();
        (dir.clone(), store, dir.join("ai").join("access.json"))
    }

    #[test]
    fn a_choice_does_not_wait_for_the_lock_of_the_access_rules() {
        let (dir, store, file) = access_store("lock");
        let writes: &'static AccessWrites = Box::leak(Box::new(AccessWrites::new()));
        let lock = file.with_file_name("access.json.lock");
        std::fs::create_dir(&lock).unwrap();
        writes.sync(store.clone(), rules(&["/lib/a"], &[]));
        assert!(writes.unwritten().is_some());
        assert!(!file.exists());
        std::fs::remove_dir(&lock).unwrap();
        let start = Instant::now();
        while writes.unwritten().is_some() {
            assert!(start.elapsed() < Duration::from_secs(30), "the choice was never written");
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(libraries(&store.written_access().unwrap()), libraries(&rules(&["/lib/a"], &[])));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_withdrawal_that_cannot_be_written_is_tried_again_and_told_until_it_is() {
        let (dir, store, file) = access_store("retry");
        let writes = AccessWrites::new();
        let open = writes.choose(rules(&["/lib/a", "/lib/b"], &[])).unwrap();
        assert!(writes.write(&store, open, |_| panic!("nothing stands in the way")));
        assert_eq!(writes.warning(), None);

        // No file can take the place of a folder.
        std::fs::remove_file(&file).unwrap();
        std::fs::create_dir(&file).unwrap();
        let closed = writes.choose(rules(&["/lib/a"], &[])).unwrap();
        assert!(writes.unwritten().is_some());
        // Nothing is said of a write that has only begun.
        assert_eq!(writes.warning(), None);
        let mut pauses = 0;
        assert!(writes.write(&store, closed, |_| {
            pauses += 1;
            assert!(writes.tell());
            assert_eq!(writes.warning(), Some(withdrawal_text()));
            if pauses == 2 {
                std::fs::remove_dir(&file).unwrap();
            }
        }));
        assert_eq!(pauses, 2);
        assert!(!writes.tell());
        assert_eq!(writes.warning(), None);
        assert!(writes.unwritten().is_none());
        assert_eq!(libraries(&store.written_access().unwrap()), libraries(&rules(&["/lib/a"], &[])));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_withdrawal_left_from_the_last_run_is_told_too() {
        let (dir, store, file) = access_store("left");
        store.write_access(&rules(&["/lib/a"], &[])).unwrap();
        let writes = AccessWrites::new();
        let serial = writes.choose(rules(&[], &[])).unwrap();
        // What the file opens is not known yet.
        assert!(writes.tell());
        assert!(writes.write(&store, serial, |_| panic!("nothing stands in the way")));
        assert_eq!(writes.warning(), None);
        assert!(libraries(&store.written_access().unwrap()).is_empty());
        assert!(file.is_file());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn an_older_choice_never_replaces_a_newer_one() {
        let (dir, store, _) = access_store("order");
        let writes = AccessWrites::new();
        let older = writes.choose(rules(&["/lib/a"], &[])).unwrap();
        let newer = writes.choose(rules(&["/lib/b"], &[])).unwrap();
        assert_eq!(writes.choose(rules(&["/lib/b"], &[])), None);
        assert!(writes.write(&store, newer, |_| panic!("nothing stands in the way")));
        assert!(!writes.write(&store, older, |_| panic!("nothing stands in the way")));
        assert_eq!(libraries(&store.written_access().unwrap()), libraries(&rules(&["/lib/b"], &[])));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_profile_that_never_opened_anything_is_left_as_it_is() {
        let (dir, store, file) = access_store("none");
        let writes = AccessWrites::new();
        let serial = writes.choose(rules(&[], &["/lib/a/private"])).unwrap();
        assert!(!writes.write(&store, serial, |_| panic!("nothing stands in the way")));
        assert!(!file.exists());
        assert!(writes.unwritten().is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn only_less_to_read_is_a_withdrawal() {
        let open = rules(&["/lib/a", "/lib/b"], &["/lib/a/x"]);
        assert!(withdraws(&open, &rules(&["/lib/a"], &["/lib/a/x"])));
        assert!(withdraws(&open, &rules(&["/lib/a", "/lib/b"], &["/lib/a/x", "/lib/b/y"])));
        assert!(!withdraws(&open, &rules(&["/lib/b", "/lib/a", "/lib/c"], &[])));
        assert!(!withdraws(&open, &open));
        // Nothing was open.
        assert!(!withdraws(&rules(&[], &[]), &rules(&[], &["/lib/a"])));
        assert!(!withdraws(&Value::Null, &rules(&["/lib/a"], &["/lib/a/x"])));
    }

    #[test]
    fn button_warning_and_tooltip_cover_all_states() {
        let conn = |kind, installed, state, sessions| Connection {
            status: Status {
                kind,
                file: PathBuf::from(r"\\?\C:\Users\me\.claude.json"),
                installed,
                state,
            },
            sessions,
        };

        // Not installed
        let c = conn(Kind::Claude, false, State::None, 0);
        assert_eq!(
            button_layout(&c),
            ConnectionButtons::Single { label: "连接（未检测到）".into(), connect: Some(true) }
        );
        assert_eq!(warning_text(&c), None);
        let tip = tooltip_text(&c);
        assert!(tip.contains("未连接，本机未检测到 Claude Code"));
        assert!(tip.contains(r"设置文件：C:\Users\me\.claude.json"));
        assert!(!tip.contains(r"\\?\"));

        // Installed, not connected
        let c = conn(Kind::Codex, true, State::None, 0);
        assert_eq!(
            button_layout(&c),
            ConnectionButtons::Single { label: "连接".into(), connect: Some(true) }
        );
        assert_eq!(warning_text(&c), None);
        assert!(tooltip_text(&c).contains("连接后，Codex 新开的会话即可使用 Marklore"));

        // Connected, 0 sessions
        let c = conn(Kind::Claude, true, State::Ok, 0);
        assert_eq!(
            button_layout(&c),
            ConnectionButtons::Single { label: "已连接 · 断开".into(), connect: Some(false) }
        );
        assert_eq!(warning_text(&c), None);
        assert!(tooltip_text(&c).contains("已连接，新开的会话即可使用 Marklore"));

        // Connected, 2 sessions
        let c = conn(Kind::Codex, true, State::Ok, 2);
        assert_eq!(
            button_layout(&c),
            ConnectionButtons::Single { label: "已连接（2 个会话）· 断开".into(), connect: Some(false) }
        );
        assert_eq!(warning_text(&c), None);
        assert!(tooltip_text(&c).contains("已连接，2 个会话正在使用 Marklore"));

        // Connected to another Marklore (exists)
        let c = conn(Kind::Claude, true, State::Other { command: "other.exe".into(), missing: false }, 0);
        assert_eq!(
            button_layout(&c),
            ConnectionButtons::Pair { primary_label: "改连这一份", secondary_label: "断开" }
        );
        let warn = warning_text(&c).expect("warning for other copy");
        assert!(warn.contains("另一份"));
        assert!(warn.contains("断开"));
        let tip = tooltip_text(&c);
        assert!(tip.contains("当前连接的是另一份 Marklore：other.exe"));
        assert!(tip.contains("不再连接另一份"));

        // Connected to another Marklore (missing)
        let c = conn(Kind::Codex, true, State::Other { command: "old.exe".into(), missing: true }, 0);
        assert_eq!(
            button_layout(&c),
            ConnectionButtons::Pair { primary_label: "改连这一份", secondary_label: "断开" }
        );
        let warn = warning_text(&c).expect("warning for a missing copy");
        assert!(warn.contains("不可用") && warn.contains("改连会替换它"));
        assert!(tooltip_text(&c).contains("所在磁盘未接入）：old.exe"));

        // Unreadable settings file
        let c = conn(Kind::Claude, true, State::Unreadable, 0);
        assert_eq!(
            button_layout(&c),
            ConnectionButtons::Single { label: "无法读取设置".into(), connect: None }
        );
        assert!(warning_text(&c).is_some());
        assert!(tooltip_text(&c).contains("无法读取 Claude Code 的设置文件"));
    }

    #[test]
    fn this_process_runs() {
        assert!(running(std::process::id()));
        assert!(!running(0));
    }

    #[test]
    fn setup_with_includes_absolute_marklore_data_dir_when_env_override_active() {
        let exe = Path::new(r"\\?\D:\Marklore\marklore-gate.exe");
        let none = setup_with(exe, None);
        assert_eq!(none.command, r"D:\Marklore\marklore-gate.exe");
        assert_eq!(none.args, vec!["--mcp"]);
        assert!(none.env.is_empty());

        let with_rel = setup_with(exe, Some(Path::new("rel-data")));
        let expected = plain(&std::path::absolute("rel-data").unwrap());
        assert_eq!(with_rel.env, vec![("MARKLORE_DATA_DIR".into(), expected)]);
    }

    #[test]
    fn setup_for_info_pins_marklore_data_dir_when_folio_data_dir_is_set() {
        use crate::desktop::{DataDirInfo, DataSource, resolve_mcp_env_dir};
        use std::ffi::OsStr;

        let exe = Path::new(r"\\?\D:\Marklore\marklore-gate.exe");
        let appdata_dir = r"D:\AppData\Roaming\Marklore";
        let appdata_info = DataDirInfo {
            path: appdata_dir.into(),
            source: DataSource::AppData,
            foreign_appdata_notice: None,
        };

        // Without FOLIO_DATA_DIR (or with whitespace-only), non-Env data dir omits MARKLORE_DATA_DIR.
        assert!(setup_for_info(exe, &appdata_info, None).env.is_empty());
        assert!(setup_for_info(exe, &appdata_info, Some(OsStr::new("  \t "))).env.is_empty());

        // When FOLIO_DATA_DIR is set, setup pins MARKLORE_DATA_DIR to the GUI's active folder so --mcp matches.
        let legacy = OsStr::new(r"D:\legacy-folio");
        let pinned = setup_for_info(exe, &appdata_info, Some(legacy));
        assert_eq!(
            pinned.env,
            vec![("MARKLORE_DATA_DIR".into(), plain(&std::path::absolute(appdata_dir).unwrap()))]
        );
        assert_eq!(
            resolve_mcp_env_dir(
                Some(std::ffi::OsString::from(&pinned.env[0].1)),
                Some(legacy.to_os_string()),
                Path::new(r"D:\work"),
            ),
            Some(PathBuf::from(&pinned.env[0].1))
        );

        // Portable and Env data dirs also stay aligned when FOLIO_DATA_DIR is present.
        let portable_info = DataDirInfo {
            path: r"D:\Marklore\data".into(),
            source: DataSource::Portable,
            foreign_appdata_notice: None,
        };
        assert_eq!(
            setup_for_info(exe, &portable_info, Some(legacy)).env,
            vec![("MARKLORE_DATA_DIR".into(), plain(&std::path::absolute(r"D:\Marklore\data").unwrap()))]
        );

        let env_info = DataDirInfo {
            path: r"D:\custom-data".into(),
            source: DataSource::Env,
            foreign_appdata_notice: None,
        };
        assert_eq!(
            setup_for_info(exe, &env_info, None).env,
            vec![("MARKLORE_DATA_DIR".into(), plain(&std::path::absolute(r"D:\custom-data").unwrap()))]
        );
    }

    #[test]
    fn setup_uses_sibling_marklore_mcp_exe_without_args_when_present() {
        use crate::desktop::{DataDirInfo, DataSource};
        use std::ffi::OsStr;

        let dir = std::env::temp_dir().join(format!("marklore-ai-setup-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let exe = dir.join("Marklore.exe");
        std::fs::write(&exe, b"").unwrap();

        // Without sibling marklore-mcp.exe, falls back to exe + --mcp.
        let fallback = setup_with(&exe, None);
        assert_eq!(fallback.command, plain(&exe));
        assert_eq!(fallback.args, vec!["--mcp"]);
        assert!(fallback.env.is_empty());

        // With sibling marklore-mcp.exe, uses it with no args and still pins env when needed.
        let mcp = dir.join(MCP_EXE_NAME);
        std::fs::write(&mcp, b"").unwrap();
        let sibling = setup_with(&exe, None);
        assert_eq!(sibling.command, plain(&mcp));
        assert!(sibling.args.is_empty());
        assert!(sibling.env.is_empty());

        let info_appdata = DataDirInfo {
            path: r"D:\data".into(),
            source: DataSource::AppData,
            foreign_appdata_notice: None,
        };
        let pinned = setup_for_info(&exe, &info_appdata, Some(OsStr::new(r"D:\legacy")));
        assert_eq!(pinned.command, plain(&mcp));
        assert!(pinned.args.is_empty());
        assert_eq!(
            pinned.env,
            vec![("MARKLORE_DATA_DIR".into(), plain(&std::path::absolute(r"D:\data").unwrap()))]
        );

        let info_env = DataDirInfo {
            path: r"D:\env-data".into(),
            source: DataSource::Env,
            foreign_appdata_notice: None,
        };
        let env_setup = setup_for_info(&exe, &info_env, None);
        assert_eq!(env_setup.command, plain(&mcp));
        assert!(env_setup.args.is_empty());
        assert_eq!(
            env_setup.env,
            vec![("MARKLORE_DATA_DIR".into(), plain(&std::path::absolute(r"D:\env-data").unwrap()))]
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn connections_recognizes_old_exe_command_when_sibling_mcp_exists_and_renews_only_on_connect() {
        let dir = std::env::temp_dir().join(format!("marklore-ai-conn-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let app_dir = dir.join("app");
        let home = dir.join("home");
        std::fs::create_dir_all(&app_dir).unwrap();
        std::fs::create_dir_all(&home).unwrap();
        let exe = app_dir.join("Marklore.exe");
        let mcp = app_dir.join(MCP_EXE_NAME);
        std::fs::write(&exe, b"").unwrap();
        std::fs::write(&mcp, b"").unwrap();

        let conns = with_legacy_alias(Connections::new(setup_with(&exe, None), home, None, None), &exe);
        let claude_file = conns.file(Kind::Claude);
        let old_raw = serde_json::to_string_pretty(&json!({
            "keep": true,
            "mcpServers": {
                "marklore": { "type": "stdio", "command": plain(&exe), "args": ["--mcp"], "env": {} }
            }
        }))
        .unwrap();
        std::fs::write(&claude_file, &old_raw).unwrap();

        // Status recognizes the old command without modifying the file.
        assert_eq!(conns.status(Kind::Claude).state, State::Ok);
        assert_eq!(std::fs::read_to_string(&claude_file).unwrap(), old_raw);

        // Renewing updates the entry to marklore-mcp.exe with no args.
        assert_eq!(conns.connect(Kind::Claude).unwrap().state, State::Ok);
        let updated: Value = serde_json::from_str(&std::fs::read_to_string(&claude_file).unwrap()).unwrap();
        assert_eq!(updated["keep"], true);
        assert_eq!(updated["mcpServers"]["marklore"]["command"], plain(&mcp));
        assert_eq!(updated["mcpServers"]["marklore"]["args"], json!([]));

        let _ = std::fs::remove_dir_all(&dir);
    }
}
