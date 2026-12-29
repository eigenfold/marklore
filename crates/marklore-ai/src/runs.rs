//! The lifecycle of an owner-initiated run on open marks.

use std::{
    collections::HashSet,
    ffi::OsStr,
    fs::{self, File},
    io::{self, Read, Seek, SeekFrom},
    path::{Path, PathBuf},
    process::Stdio,
    sync::{Arc, LazyLock, Mutex, mpsc},
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

use marklore_core::i18n::{t, tf};
use regex::Regex;
use serde_json::{Map, Value, json};

use crate::{
    claude_cli::Claude,
    connect::Setup,
    library::Access,
    run_process::RunProcess,
    store::{Result, Store, is_lapsed, locked, now, string, timestamp},
    tools::truthy,
};

pub const RUN_TIMEOUT: Duration = Duration::from_secs(15 * 60);
const PROMPT: &str = "The owner of a Marklore notebook handed you the marks they made on their notes, to work on while they are away; they cannot answer questions now. Call get_marks. For each note, read_note, then make the changes its marks ask for in one propose_edit, copying old_text exactly and passing the ids of the marks it answers. read_note gives the text only: when a mark stands on a picture, or what it asks depends on what one shows, look at it with read_images; never claim to have seen a picture it did not show, and say so when one you needed could not be shown. A mark you cannot or should not act on, or one that needs the owner's decision, gets a short reply_mark saying why or what you need. Change nothing a mark does not ask for. Write replies and summaries in the language the owner wrote the marks in. End with one or two sentences on what you proposed.";

const ALREADY_RUNNING: &str = "后台 AI 正在处理标记"; // i18n-key
const NO_CLAUDE: &str = "没有找到 Claude Code：先安装它，并登录一次"; // i18n-key
const CLOSED_NOTES: &str = "这些标记所在的笔记没有开放给 AI（设置 → AI 助手）"; // i18n-key
const NO_MARKS: &str = "没有要交给 AI 的标记"; // i18n-key
const TIMED_OUT: &str = "超过 15 分钟，已停止"; // i18n-key
const INTERRUPTED: &str = "Marklore 关闭时中断"; // i18n-key
const SIGN_IN: &str = "Claude Code 没有登录或登录已过期：在终端里运行一次 claude 并登录，再试"; // i18n-key

type Notify = dyn Fn() + Send + Sync;

pub struct Runs {
    store: Store,
    setup: Setup,
    data_folder: PathBuf,
    find_claude: Box<dyn Fn() -> Option<Claude> + Send + Sync>,
    notify: Arc<Notify>,
    timeout: Duration,
    state: Mutex<State>,
}

#[derive(Default)]
struct State {
    worker: Option<Worker>,
    closed: bool,
}

struct Worker {
    id: String,
    stop: mpsc::Sender<()>,
    thread: JoinHandle<()>,
}

impl Runs {
    pub fn new(
        store: Store,
        setup: Setup,
        data_folder: PathBuf,
        find_claude: impl Fn() -> Option<Claude> + Send + Sync + 'static,
        notify: impl Fn() + Send + Sync + 'static,
        timeout: Duration,
    ) -> Self {
        Self {
            store,
            setup,
            data_folder,
            find_claude: Box::new(find_claude),
            notify: Arc::new(notify),
            timeout,
            state: Mutex::default(),
        }
    }

    /// Claim eligible marks, spawn Claude, and return the persisted run id.
    pub fn start(&self) -> Result<String> {
        let mut state = self.state.lock().unwrap();
        let mut changed = false;
        let result = locked(&self.store, &self.store.runs_folder().join("control"), || {
            if state.closed {
                return Err(t(INTERRUPTED).into());
            }
            if self.list()?.iter().any(|r| r["status"] == "running") {
                return Err(t(ALREADY_RUNNING).into());
            }
            let claude = (self.find_claude)().ok_or_else(|| t(NO_CLAUDE))?;
            let marks = open_marks(&self.store)?;
            let run = self
                .store
                .create_run(json!({"client": "claude-code", "marks": marks}), now())?;
            let id = string(&run["id"]);
            changed = true;
            match self.launch(id, &run["marks"], &claude) {
                Ok(worker) => {
                    state.worker = Some(worker);
                    Ok(id.to_owned())
                }
                Err(error) => {
                    let _ = finish(&self.store, id, End::Failed(error.to_string()));
                    Err(tf!("后台 AI 没能启动：{error}", error => error).into())
                }
            }
        });
        drop(state);
        if changed {
            (self.notify)();
        }
        result
    }

    fn mcp_env(&self, id: &str) -> Result<Map<String, Value>> {
        let abs_data = std::path::absolute(&self.data_folder)?;
        let mut env: Map<String, Value> = self
            .setup
            .env
            .iter()
            .map(|(key, value)| (key.clone(), json!(value)))
            .collect();
        env.insert("MARKLORE_RUN".into(), json!(id));
        env.insert("MARKLORE_DATA_DIR".into(), json!(&abs_data));
        env.insert("FOLIO_DATA_DIR".into(), json!(&abs_data));
        Ok(env)
    }

    fn launch(&self, id: &str, marks: &Value, claude: &Claude) -> Result<Worker> {
        let files = mark_files(marks);
        for file in files {
            let ids: HashSet<_> = entries(marks)
                .iter()
                .filter(|mark| mark["file"] == file)
                .map(|mark| string(&mark["id"]))
                .collect();
            self.store.change_marks(Path::new(file), |marks| {
                for mark in marks
                    .iter_mut()
                    .filter(|mark| ids.contains(string(&mark["id"])))
                {
                    mark["run"] = json!(id);
                }
                Ok(())
            })?;
        }
        let folder = self.store.runs_folder().join(id);
        self.store.ensure_dir(&folder)?;
        let folder = std::path::absolute(folder)?;
        let config = folder.join("mcp.json");
        let env = self.mcp_env(id)?;
        fs::write(
            &config,
            serde_json::to_vec(&json!({
                "mcpServers": {
                    "marklore": {
                        "type": "stdio", "command": self.setup.command, "args": self.setup.args, "env": env
                    }
                }
            }))?,
        )?;

        // File-backed streams let us read the output without waiting for a
        // descendant that inherited a handle after Claude has been stopped.
        let out = tempfile::tempfile_in(&folder)?;
        let err = tempfile::tempfile_in(&folder)?;
        let mut command = claude.command([
            OsStr::new("-p"),
            OsStr::new(PROMPT),
            OsStr::new("--output-format"),
            OsStr::new("json"),
            OsStr::new("--no-session-persistence"),
            OsStr::new("--restricted"),
            OsStr::new("--tools"),
            OsStr::new(""),
            OsStr::new("--strict-mcp-config"),
            OsStr::new("--mcp-config"),
            config.as_os_str(),
            OsStr::new("--allowedTools"),
            OsStr::new("mcp__marklore"),
            OsStr::new("--permission-mode"),
            OsStr::new("dontAsk"),
        ])?;
        command
            .current_dir(folder)
            .env_remove("ELECTRON_RUN_AS_NODE")
            .stdin(Stdio::null())
            .stdout(out.try_clone()?)
            .stderr(err.try_clone()?);

        let (send_child, receive_child) = mpsc::channel();
        let (stop, cancelled) = mpsc::channel();
        let (store, run_id, notify, timeout) = (
            self.store.clone(),
            id.to_owned(),
            self.notify.clone(),
            self.timeout,
        );
        // Reserve the worker first so a thread creation failure cannot orphan a child.
        let thread = thread::Builder::new()
            .name("marklore-ai-run".into())
            .spawn(move || {
                let Ok(child) = receive_child.recv() else {
                    return;
                };
                let end = wait(child, cancelled, timeout, out, err);
                let _ = locked(&store, &store.runs_folder().join("control"), || {
                    finish(&store, &run_id, end)
                });
                notify();
            })?;
        let child = RunProcess::spawn(&mut command)?;
        let _ = self.store.change_run(id, |r| {
            r["pid"] = json!(child.id());
            Ok(())
        });
        // The receiver is already waiting and has no work that can fail before receiving.
        let _ = send_child.send(child);
        Ok(Worker {
            id: id.into(),
            stop,
            thread,
        })
    }

    pub fn list(&self) -> Result<Vec<Value>> {
        self.store.list_runs(now())
    }

    /// Request a stop. The worker publishes the terminal state after reaping the child.
    pub fn stop(&self, id: &str) -> Result<()> {
        let state = self.state.lock().unwrap();
        if let Some(worker) = state
            .worker
            .as_ref()
            .filter(|worker| worker.id == id && !worker.thread.is_finished())
        {
            let _ = worker.stop.send(());
            return Ok(());
        }
        locked(&self.store, &self.store.runs_folder().join("control"), || {
            finish(&self.store, id, End::Stopped)
        })?;
        drop(state);
        (self.notify)();
        Ok(())
    }

    pub fn dismiss(&self, id: &str) {
        let _ = self.store.change_run(id, |r| {
            if r["status"] != "running" {
                r["dismissed"] = json!(true);
            }
            Ok(())
        });
        (self.notify)();
    }

    pub fn recover(&self) -> Result<()> {
        let state = self.state.lock().unwrap();
        let active = state
            .worker
            .as_ref()
            .filter(|worker| !worker.thread.is_finished())
            .map(|worker| worker.id.as_str());
        let stale: Vec<_> = self
            .list()?
            .into_iter()
            .filter(|run| run["status"] == "running" && run["id"].as_str() != active)
            .collect();
        let mut result = Ok(());
        for run in &stale {
            if let Err(error) = locked(&self.store, &self.store.runs_folder().join("control"), || {
                finish(
                    &self.store,
                    string(&run["id"]),
                    End::Failed(t(INTERRUPTED).into()),
                )
            }) {
                result = Err(error);
            }
        }
        drop(state);
        for _ in stale {
            (self.notify)();
        }
        result
    }

    pub fn close(&self) {
        let worker = {
            let mut state = self.state.lock().unwrap();
            state.closed = true;
            state.worker.take()
        };
        if let Some(worker) = worker {
            let _ = worker.stop.send(());
            if worker.thread.thread().id() != thread::current().id() {
                let _ = worker.thread.join();
            }
        }
    }
}

fn entries(value: &Value) -> &[Value] {
    value.as_array().map(Vec::as_slice).unwrap_or_default()
}

fn mark_files(marks: &Value) -> HashSet<&str> {
    entries(marks)
        .iter()
        .filter_map(|mark| mark["file"].as_str())
        .collect()
}

fn open_marks(store: &Store) -> Result<Vec<Value>> {
    let at = now();
    let pending = store.list_proposals(at)?;
    let pending: HashSet<_> = pending
        .iter()
        .filter(|p| p["status"] == "pending" && !is_lapsed(p, at))
        .filter_map(|p| p["id"].as_str())
        .collect();
    let access = Access::load(store)?;
    let mut marks = Vec::new();
    let mut closed = false;
    for doc in store.all_marks()? {
        let Some(file) = doc["file"].as_str() else {
            continue;
        };
        let mut candidates = entries(&doc["marks"])
            .iter()
            .filter(|m| {
                !truthy(&m["answer"])
                    && !pending.contains(string(&m["proposal"]))
                    && m["id"].is_string()
            })
            .peekable();
        if candidates.peek().is_none() {
            continue;
        }
        if access.locate(file, true).is_ok() {
            marks.extend(candidates.map(|m| json!({"id": m["id"], "file": file})));
        } else {
            closed = true;
        }
    }
    if marks.is_empty() {
        return Err(t(if closed { CLOSED_NOTES } else { NO_MARKS }).into());
    }
    Ok(marks)
}

#[derive(Debug, PartialEq)]
enum End {
    Done(String),
    Failed(String),
    Stopped,
}

fn finish(store: &Store, id: &str, end: End) -> Result<()> {
    // get_run validates the id before it is used as a folder name.
    let run = store
        .get_run(id)?
        .ok_or_else(|| format!("There is no run {id}."))?;
    if run["status"] != "running" {
        return Ok(());
    }
    let _ = fs::remove_dir_all(store.runs_folder().join(id));
    for file in mark_files(&run["marks"]) {
        let _ = store.change_marks(Path::new(file), |marks| {
            for mark in marks.iter_mut().filter(|m| m["run"] == id) {
                if let Some(mark) = mark.as_object_mut() {
                    mark.remove("run");
                }
            }
            Ok(())
        });
    }
    store.change_run(id, |r| {
        match end {
            End::Done(summary) => {
                r["status"] = json!("done");
                r["result"] = json!(summary);
            }
            End::Failed(error) => {
                r["status"] = json!("failed");
                r["error"] = json!(error);
            }
            End::Stopped => r["status"] = json!("stopped"),
        }
        r["finished"] = json!(timestamp(now()));
        Ok(())
    })
}

fn wait(
    mut child: RunProcess,
    stop: mpsc::Receiver<()>,
    timeout: Duration,
    out: File,
    err: File,
) -> End {
    let start = Instant::now();
    let end = loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                let stdout = read_tail(out, 200_000).unwrap_or_default();
                let stderr = read_tail(err, 20_000).unwrap_or_default();
                return outcome(status.code(), &stdout, &stderr);
            }
            Ok(None) => {}
            Err(error) => break End::Failed(plain(&error.to_string())),
        }
        let remaining = timeout.saturating_sub(start.elapsed());
        match stop.recv_timeout(remaining.min(Duration::from_millis(25))) {
            Ok(()) | Err(mpsc::RecvTimeoutError::Disconnected) => break End::Stopped,
            Err(mpsc::RecvTimeoutError::Timeout) if remaining.is_zero() => {
                break End::Failed(t(TIMED_OUT).into());
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {}
        }
    };
    child.end();
    end
}

fn read_tail(mut file: File, limit: u64) -> io::Result<String> {
    let end = file.metadata()?.len();
    file.seek(SeekFrom::Start(end.saturating_sub(limit)))?;
    let mut bytes = Vec::new();
    file.take(limit).read_to_end(&mut bytes)?;
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

fn outcome(code: Option<i32>, stdout: &str, stderr: &str) -> End {
    let result: Value = stdout
        .trim()
        .lines()
        .last()
        .and_then(|line| serde_json::from_str(line).ok())
        .unwrap_or_default();
    let summary = string(&result["result"]);
    if code == Some(0) && truthy(&result) && !truthy(&result["is_error"]) {
        return End::Done(crate::anchors::utf16_prefix(summary, 2000).to_owned());
    }
    let error = [summary.trim(), stderr.trim()]
        .into_iter()
        .find(|text| !text.is_empty());
    let error = match error {
        Some(text) => crate::anchors::utf16_suffix(text, 500).to_owned(),
        None => tf!(
            "退出代码 {}",
            code.map_or_else(|| "null".into(), |code| code.to_string())
        ),
    };
    End::Failed(plain(&error))
}

fn plain(error: &str) -> String {
    static AUTH: LazyLock<Regex> =
        LazyLock::new(|| Regex::new("(?i)authenticat|log ?in|oauth|api key|credential").unwrap());
    if AUTH.is_match(error) {
        t(SIGN_IN).into()
    } else {
        error.into()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mcp_env_sets_absolute_marklore_and_folio_data_dirs() {
        let runs = Runs::new(
            Store::beside_session(Path::new("rel-data/marklore-gate.session")),
            Setup {
                command: "marklore-gate.exe".into(),
                args: vec!["--mcp".into()],
                env: vec![],
            },
            PathBuf::from("rel-data"),
            || None,
            || {},
            RUN_TIMEOUT,
        );
        let env = runs.mcp_env("run-1").unwrap();
        let expected = std::path::absolute("rel-data").unwrap();
        let m = Path::new(env["MARKLORE_DATA_DIR"].as_str().unwrap());
        let f = Path::new(env["FOLIO_DATA_DIR"].as_str().unwrap());
        assert!(m.is_absolute());
        assert!(f.is_absolute());
        assert_eq!(m, expected);
        assert_eq!(f, expected);
        assert_eq!(env["MARKLORE_RUN"], "run-1");
    }

    #[test]
    fn outcome_truncates_utf16_without_splitting_emoji() {
        let summary = format!("{}😀tail", "a".repeat(1999));
        let stdout = serde_json::json!({"result": summary}).to_string();
        assert_eq!(outcome(Some(0), &stdout, ""), End::Done("a".repeat(1999)));
        let stderr = format!("head😀{}", "b".repeat(499));
        assert_eq!(outcome(Some(1), "", &stderr), End::Failed("b".repeat(499)));
    }
}
