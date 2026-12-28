//! Marklore's JSON-RPC server and its newline-delimited stdio transport.

use std::{
    io::{self, BufRead, BufReader, Write},
    sync::{LazyLock, mpsc},
    thread,
};

use marklore_core::{data_dir, i18n::t};
use serde_json::{Value, json};

use crate::{
    channel::{self, Session},
    review::Author,
    store::Store,
    tools,
};

const VERSIONS: [&str; 4] = ["2025-11-25", "2025-06-18", "2025-03-26", "2024-11-05"];
static CATALOG: LazyLock<Value> = LazyLock::new(|| {
    serde_json::from_str(include_str!("mcp-catalog.json")).expect("valid MCP tool catalog")
});

const RESTART: &str = "数据目录已更改，请重新启动 AI 连接。"; // i18n-key

pub struct Server {
    store: Result<Store, &'static str>,
    version: String,
    client: String,
    session: Option<Session>,
    run: Option<String>,
}

impl Server {
    pub fn new(store: Store, version: impl Into<String>, run: Option<String>) -> Self {
        Self::from_store(Some(store), version, run)
    }

    fn from_store(store: Option<Store>, version: impl Into<String>, run: Option<String>) -> Self {
        Self {
            store: store
                .map(Store::bind_root)
                .ok_or(data_dir::START_MARKLORE),
            version: version.into(),
            client: "unknown".into(),
            session: None,
            run: run.filter(|run| !run.is_empty()),
        }
    }

    pub fn receive(&mut self, line: &str) -> Vec<Value> {
        if line.trim().is_empty() {
            return Vec::new();
        }
        let parsed = match serde_json::from_str::<Value>(line) {
            Ok(message) => message,
            Err(_) => return vec![error(Some(&Value::Null), -32700, "Parse error".into())],
        };
        let messages = match &parsed {
            Value::Array(messages) => messages.as_slice(),
            message => std::slice::from_ref(message),
        };
        let mut out = Vec::new();
        for message in messages {
            out.extend(self.handle(message));
            out.extend(self.poll());
        }
        out
    }

    fn check_root(&mut self) {
        if self.store.as_ref().is_ok_and(|store| !store.root_available()) {
            self.store = Err(RESTART);
            self.session = None;
        }
    }

    fn poll(&mut self) -> Vec<Value> {
        if self.session.is_some() {
            self.check_root();
        }
        self.session.as_mut().map_or_else(Vec::new, Session::poll)
    }

    fn call(&mut self, name: &str, args: &Value) -> crate::store::Result<Vec<Value>> {
        self.check_root();
        let store = self.store.as_ref().map_err(|&key| t(key))?;
        let author = Author {
            client: &self.client,
            session: self.session.as_ref().map(|session| session.id.as_str()),
        };
        let result = tools::call(name, store, args, author, self.run.as_deref());
        self.check_root();
        self.store.as_ref().map_err(|&key| t(key))?;
        result
    }

    fn handle(&mut self, message: &Value) -> Option<Value> {
        let method = message.get("method");
        let id = message.get("id");
        let request = id.is_some_and(|id| !id.is_null());
        let params = &message["params"];
        let result = match method.and_then(Value::as_str) {
            Some("initialize") => {
                let name = &params["clientInfo"]["name"];
                self.client = if name.is_null() || name == "" || name == false || name == 0 {
                    "unknown".into()
                } else {
                    String::from_utf16_lossy(
                        &js_string(Some(name))
                            .encode_utf16()
                            .take(100)
                            .collect::<Vec<_>>(),
                    )
                };
                self.check_root();
                if self.run.is_none() && self.session.is_none()
                    && let Ok(store) = &self.store
                {
                    self.session = Session::new(store.clone(), self.client.clone()).ok();
                }
                let protocol = params["protocolVersion"]
                    .as_str()
                    .filter(|v| VERSIONS.contains(v))
                    .unwrap_or(VERSIONS[0]);
                let mut result = json!({
                    "protocolVersion": protocol,
                    "capabilities": { "tools": { "listChanged": false } },
                    "serverInfo": { "name": "marklore", "title": "Marklore", "version": self.version },
                    "instructions": CATALOG["instructions"],
                });
                if self.session.is_some() && channel::pushes(&self.client) {
                    result["capabilities"]["experimental"] = json!({"claude/channel": {}});
                    result["instructions"] = json!(format!(
                        "{} {}",
                        CATALOG["instructions"].as_str().unwrap(),
                        channel::INSTRUCTIONS,
                    ));
                }
                result
            }
            Some("notifications/initialized") => {
                self.check_root();
                if let Some(session) = &mut self.session {
                    session.start();
                }
                return None;
            }
            Some("ping") if request => json!({}),
            Some("tools/list") => json!({ "tools": CATALOG["tools"] }),
            Some("tools/call") => {
                let name = params.get("name");
                let Some(name) = name.and_then(Value::as_str).filter(|name| {
                    CATALOG["tools"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .any(|tool| tool["name"] == *name)
                }) else {
                    return Some(error(
                        id,
                        -32602,
                        format!("Unknown tool: {}", js_string(name)),
                    ));
                };
                match self.call(name, &params["arguments"]) {
                    Ok(content) => {
                        if let Some(session) = &mut self.session {
                            session.touch();
                        }
                        json!({"content": content})
                    }
                    Err(e) => {
                        json!({"content": [{"type": "text", "text": e.to_string()}], "isError": true})
                    }
                }
            }
            _ if request => {
                return Some(error(
                    id,
                    -32601,
                    format!("Unknown method: {}", js_string(method)),
                ));
            }
            _ => return None,
        };
        Some(envelope(id, "result", result))
    }
}

fn js_string(value: Option<&Value>) -> String {
    match value {
        None => "undefined".into(),
        Some(Value::String(s)) => s.clone(),
        Some(Value::Array(items)) => items
            .iter()
            .map(|v| {
                if v.is_null() {
                    String::new()
                } else {
                    js_string(Some(v))
                }
            })
            .collect::<Vec<_>>()
            .join(","),
        Some(Value::Object(_)) => "[object Object]".into(),
        Some(value) => value.to_string(),
    }
}

fn envelope(id: Option<&Value>, field: &str, payload: Value) -> Value {
    let mut message = json!({"jsonrpc": "2.0"});
    if let Some(id) = id {
        message["id"] = id.clone();
    }
    message[field] = payload;
    message
}

fn error(id: Option<&Value>, code: i32, message: String) -> Value {
    envelope(id, "error", json!({"code": code, "message": message}))
}

fn send(output: &mut impl Write, messages: Vec<Value>) -> io::Result<()> {
    for message in messages {
        serde_json::to_writer(&mut *output, &message)?;
        output.write_all(b"\n")?;
        output.flush()?;
    }
    Ok(())
}

pub fn serve(
    server: &mut Server,
    input: impl BufRead + Send + 'static,
    mut output: impl Write,
) -> io::Result<()> {
    // Only the reader can block on stdin. The server owns stdout and all
    // state changes, so replies and asynchronous notifications stay whole.
    let (lines, next_line) = mpsc::sync_channel(1);
    let reader = thread::Builder::new()
        .name("mcp-stdin".into())
        .spawn(move || {
            for line in input.lines() {
                let end = line.is_err();
                if lines.send(line).is_err() || end {
                    break;
                }
            }
        })?;
    let result = (|| {
        loop {
            send(&mut output, server.poll())?;
            let line = if let Some(wait) = server.session.as_ref().and_then(Session::wait) {
                match next_line.recv_timeout(wait) {
                    Ok(line) => line,
                    Err(mpsc::RecvTimeoutError::Timeout) => continue,
                    Err(mpsc::RecvTimeoutError::Disconnected) => break,
                }
            } else if let Ok(line) = next_line.recv() {
                line
            } else {
                break;
            };
            send(&mut output, server.receive(&line?))?;
        }
        Ok(())
    })();
    server.session = None;
    if result.is_ok() {
        let _ = reader.join();
    }
    result
}

pub fn run_headless(version: &str) {
    #[cfg(not(test))]
    marklore_core::i18n::set_lang(marklore_core::i18n::resolve_startup_lang("auto"));
    let store = data_dir::init_headless()
        .ok()
        .and_then(|()| data_dir::paths())
        .map(|paths| {
            let session = paths.root().join(data_dir::SESSION_FILE);
            Store::beside_session(&session).bind_paths(paths)
        });
    let run = std::env::var("MARKLORE_RUN").ok().filter(|id| !id.is_empty());
    let mut server = Server::from_store(store, version, run);
    if let Err(error) = serve(
        &mut server,
        BufReader::new(io::stdin()),
        io::stdout().lock(),
    ) {
        let _ = writeln!(io::stderr().lock(), "{error}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::{Result, now};
    use std::{fs, path::{Path, PathBuf}};

    const PLAN_CRLF: &str = "# Plan\r\n\r\nWrite the draft.\r\n\r\nSend it on Friday.\r\n";

    struct Fixture {
        _dir: tempfile::TempDir,
        notes: PathBuf,
        other: PathBuf,
        store: Store,
    }

    fn setup() -> Result<Fixture> {
        let dir = tempfile::tempdir()?;
        // Spelled as the app spells an opened note (long names, no `\\?\`), so
        // marks written here key the same file the tools find.
        let base = crate::library::real(dir.path())?;
        let notes = base.join("Notes");
        let other = base.join("Private");
        for folder in [
            notes.join("Projects"),
            notes.join(".hidden"),
            notes.join("Data"),
            other.clone(),
        ] {
            fs::create_dir_all(folder)?;
        }
        fs::write(notes.join("Plan.md"), PLAN_CRLF)?;
        fs::write(notes.join("Projects/Alpha.md"), "Alpha notes\n")?;
        fs::write(notes.join(".hidden/Secret.md"), "hidden\n")?;
        fs::write(notes.join("Data/Out.md"), "excluded\n")?;
        fs::write(notes.join("image.png"), "not a note")?;
        fs::write(other.join("Diary.md"), "private\n")?;
        let store = Store::new(base.join("data"));
        store.write_access(
            &json!({"libraries": [{"path": notes}], "excluded": [notes.join("Data")]}),
        )?;
        Ok(Fixture {
            _dir: dir,
            notes,
            other,
            store,
        })
    }

    fn request(server: &mut Server, method: &str, params: Value) -> Value {
        let message = json!({"jsonrpc":"2.0","id":1,"method":method,"params":params});
        server.receive(&message.to_string()).pop().unwrap()
    }

    fn call(server: &mut Server, name: &str, args: Value) -> Value {
        let response = request(
            server,
            "tools/call",
            json!({"name": name, "arguments": args}),
        );
        let result = &response["result"];
        let text = result["content"][0]["text"]
            .as_str()
            .unwrap_or_else(|| panic!("{response}"));
        if result["isError"] == true {
            json!({"error": text})
        } else {
            serde_json::from_str(text).unwrap()
        }
    }

    /// The names of `marklore-core`'s table of notes, as the AI's library lists and opens them.
    #[test]
    fn note_names() -> Result<()> {
        let table = include_str!("../../marklore-core/tests/fixtures/rules/note-names.tsv");
        let fixture = setup()?;
        fs::create_dir(fixture.notes.join("Names"))?;
        let mut ai = Server::new(fixture.store, "1", None);
        let mut walked = Vec::new();
        for row in table.lines().skip(1) {
            let row: Vec<&str> = row.split('\t').collect();
            fs::write(fixture.notes.join("Names").join(row[0]), "x\n")?;
            let note = format!("Notes/Names/{}", row[0]);
            let read = call(&mut ai, "read_note", json!({"note": note}));
            assert_eq!(read["text"] == "x\n", row[2] == "yes", "{note}: {read}");
            if row[2] == "yes" {
                walked.push(note);
            }
        }
        let listed = call(&mut ai, "list_notes", json!({"folder": "Notes/Names"}));
        let mut listed: Vec<_> = listed["notes"].as_array().unwrap().iter().map(|n| n.as_str().unwrap()).collect();
        listed.sort_unstable();
        walked.sort_unstable();
        assert_eq!(listed, walked);
        Ok(())
    }

    #[test]
    fn missing_data_keeps_the_protocol_available_without_starting_a_session() {
        let mut ai = Server::from_store(None, "1", None);
        let init = request(&mut ai, "initialize", json!({"clientInfo":{"name":"claude-code"}}));
        assert_eq!(init["result"]["serverInfo"]["name"], "marklore");
        ai.receive(r#"{"method":"notifications/initialized"}"#);
        assert!(ai.session.is_none());
        assert_eq!(request(&mut ai, "ping", json!({}))["result"], json!({}));
        assert_eq!(request(&mut ai, "tools/list", json!({}))["result"]["tools"], CATALOG["tools"]);
        assert_eq!(call(&mut ai, "list_libraries", json!({}))["error"], t(data_dir::START_MARKLORE));
    }

    #[test]
    fn retired_data_stops_the_session_even_if_the_name_is_reused() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let root = dir.path().join("data");
        fs::create_dir(&root)?;
        let store = Store::beside_session(&root.join(data_dir::SESSION_FILE));
        let mut ai = Server::new(store.clone(), "1", None);
        request(&mut ai, "initialize", json!({}));
        ai.receive(r#"{"method":"notifications/initialized"}"#);
        let session = ai.session.as_mut().unwrap();
        assert_eq!(store.live_sessions(now(), |_| true)?.len(), 1);
        fs::rename(&root, dir.path().join("data-disabled"))?;
        session.touch();
        assert!(store.write_session(&session.id, &json!({})).is_err());
        assert!(store.create_proposal(json!({}), now()).is_err());
        assert!(store.change_marks(&dir.path().join("A.md"), |_| Ok(())).is_err());
        assert!(!root.exists());
        assert_eq!(call(&mut ai, "list_libraries", json!({}))["error"], t(RESTART));
        assert!(ai.session.is_none());
        assert!(!root.exists());
        fs::create_dir(&root)?;
        request(&mut ai, "initialize", json!({}));
        ai.receive(r#"{"method":"notifications/initialized"}"#);
        assert_eq!(call(&mut ai, "list_libraries", json!({}))["error"], t(RESTART));
        assert!(root.read_dir()?.next().is_none());
        #[cfg(unix)]
        {
            let target = dir.path().join("target");
            let linked = dir.path().join("linked");
            fs::create_dir(&target)?;
            std::os::unix::fs::symlink(&target, &linked)?;
            let link_store = Store::beside_session(&linked.join(data_dir::SESSION_FILE)).bind_root();
            let mut linked_ai = Server::new(link_store.clone(), "1", None);
            request(&mut linked_ai, "initialize", json!({}));
            linked_ai.receive(r#"{"method":"notifications/initialized"}"#);
            // The data folder may be a link to a folder on another drive.
            assert!(linked_ai.session.is_some());
            link_store.write_access(&json!({"libraries": []}))?;
            assert!(target.read_dir()?.next().is_some());
            // Pointed at another folder, it is another data folder.
            let other = dir.path().join("other");
            fs::create_dir(&other)?;
            fs::remove_file(&linked)?;
            std::os::unix::fs::symlink(&other, &linked)?;
            assert_eq!(call(&mut linked_ai, "list_libraries", json!({}))["error"], t(RESTART));
            assert!(linked_ai.session.is_none());
            assert!(link_store.access().is_err());
            assert!(link_store.write_access(&json!({"libraries": []})).is_err());
            assert!(other.read_dir()?.next().is_none());
        }
        Ok(())
    }

    #[test]
    fn portable_mode_switched_on_stops_an_active_session() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let base = crate::library::real(dir.path())?;
        let exe_dir = base.join("exe");
        let appdata = base.join("appdata");
        let notes = base.join("Notes");
        fs::create_dir_all(&exe_dir)?;
        fs::create_dir_all(&notes)?;
        let exe = exe_dir.join("marklore.exe");
        let app_data = data_dir::AppDataRoot::Fixed(Some(appdata.clone()));
        let desktop = data_dir::DataPaths::resolve_checked_with(
            &exe,
            true,
            false,
            None,
            app_data.clone(),
            &[],
            |_| data_dir::RetryChoice::Exit,
            |_| false,
        )
        .unwrap();
        let readonly = data_dir::DataPaths::resolve_readonly_with(
            &exe,
            true,
            None,
            app_data,
            &[],
            |_| false,
        )
        .unwrap();
        assert_eq!(readonly.root(), desktop.root());
        let store = Store::beside_session(&readonly.root().join(data_dir::SESSION_FILE)).bind_paths(readonly);
        store.write_access(&json!({"libraries": [{"path": notes}], "excluded": []}))?;
        let mut ai = Server::new(store.clone(), "1", None);
        request(&mut ai, "initialize", json!({}));
        ai.receive(r#"{"method":"notifications/initialized"}"#);
        assert!(ai.session.is_some());
        assert_eq!(call(&mut ai, "list_libraries", json!({}))[0]["library"], "Notes");

        desktop.switch(true)?;
        assert!(exe_dir.join(data_dir::PORTABLE_FOLDER).is_dir());
        assert!(desktop.root().is_dir());
        assert!(store.access().is_err());
        assert!(store.write_context(&json!({})).is_err());
        assert_eq!(call(&mut ai, "list_libraries", json!({}))["error"], t(RESTART));
        assert!(ai.session.is_none());
        assert!(!desktop.root().join("marklore-gate.ai/context.json").exists());
        Ok(())
    }

    /// A dropped watcher closes its folder on its own thread, a moment after the
    /// session is gone; until then Windows refuses to rename the folder.
    fn rename_once_released(from: &Path, to: &Path) -> std::io::Result<()> {
        for _ in 0..100 {
            if fs::rename(from, to).is_ok() {
                return Ok(());
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        fs::rename(from, to)
    }

    #[test]
    fn portable_mode_switched_off_without_rename_stops_session_and_releases_watch() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let exe_dir = dir.path().join("exe");
        let appdata = dir.path().join("appdata");
        let portable = exe_dir.join(data_dir::PORTABLE_FOLDER);
        fs::create_dir_all(&portable)?;
        let exe = exe_dir.join("marklore.exe");
        let app_data = data_dir::AppDataRoot::Fixed(Some(appdata));
        let desktop = data_dir::DataPaths::resolve_checked_with(
            &exe,
            true,
            false,
            None,
            app_data.clone(),
            &[],
            |_| data_dir::RetryChoice::Exit,
            |_| false,
        )
        .unwrap();
        assert_eq!(desktop.source(), data_dir::DataSource::Portable);

        // (a) Polling detects DISABLED, drops the session and releases the watcher handle.
        let readonly_a = data_dir::DataPaths::resolve_readonly_with(
            &exe,
            true,
            None,
            app_data.clone(),
            &[],
            |_| false,
        )
        .unwrap();
        let store_a = Store::beside_session(&readonly_a.root().join(data_dir::SESSION_FILE)).bind_paths(readonly_a);
        let mut ai_a = Server::new(store_a.clone(), "1", None);
        request(&mut ai_a, "initialize", json!({"clientInfo":{"name":"claude-code"}}));
        ai_a.receive(r#"{"method":"notifications/initialized"}"#);
        assert!(ai_a.session.as_ref().is_some_and(Session::watching));

        desktop.switch(false)?;
        assert!(portable.join(data_dir::DISABLED_MARK).is_file());
        assert!(portable.is_dir());
        assert!(store_a.access().is_err());
        assert!(store_a.write_context(&json!({})).is_err());
        assert!(ai_a.poll().is_empty());
        assert!(ai_a.session.is_none());
        let disabled_dir = exe_dir.join("data-disabled");
        rename_once_released(&portable, &disabled_dir)?;
        assert!(disabled_dir.is_dir());
        assert_eq!(call(&mut ai_a, "list_libraries", json!({}))["error"], t(RESTART));
        assert!(!disabled_dir.join("marklore-gate.ai/context.json").exists());

        // (b) A direct tool call before poll() fails immediately, drops the session and releases the watcher.
        fs::rename(&disabled_dir, &portable)?;
        fs::remove_file(portable.join(data_dir::DISABLED_MARK))?;
        let readonly_b = data_dir::DataPaths::resolve_readonly_with(
            &exe,
            true,
            None,
            app_data,
            &[],
            |_| false,
        )
        .unwrap();
        let store_b = Store::beside_session(&readonly_b.root().join(data_dir::SESSION_FILE)).bind_paths(readonly_b);
        let mut ai_b = Server::new(store_b.clone(), "1", None);
        request(&mut ai_b, "initialize", json!({"clientInfo":{"name":"claude-code"}}));
        ai_b.receive(r#"{"method":"notifications/initialized"}"#);
        assert!(ai_b.session.as_ref().is_some_and(Session::watching));

        fs::write(portable.join(data_dir::DISABLED_MARK), "off\n")?;
        assert_eq!(call(&mut ai_b, "list_libraries", json!({}))["error"], t(RESTART));
        assert!(ai_b.session.is_none());
        rename_once_released(&portable, &disabled_dir)?;
        assert!(disabled_dir.is_dir());
        assert!(!disabled_dir.join("marklore-gate.ai/context.json").exists());
        Ok(())
    }

    #[test]
    fn explicit_data_dir_stays_valid_across_portable_switch() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let base = crate::library::real(dir.path())?;
        let exe_dir = base.join("exe");
        let appdata = base.join("appdata");
        let explicit = base.join("explicit");
        let notes = base.join("Notes");
        fs::create_dir_all(&exe_dir)?;
        fs::create_dir_all(&explicit)?;
        fs::create_dir_all(&notes)?;
        let exe = exe_dir.join("marklore.exe");
        let app_data = data_dir::AppDataRoot::Fixed(Some(appdata));
        let desktop = data_dir::DataPaths::resolve_checked_with(
            &exe,
            true,
            false,
            None,
            app_data.clone(),
            &[],
            |_| data_dir::RetryChoice::Exit,
            |_| false,
        )
        .unwrap();
        let readonly = data_dir::DataPaths::resolve_readonly_with(
            &exe,
            true,
            Some(explicit.clone()),
            app_data,
            &[],
            |_| false,
        )
        .unwrap();
        assert_eq!(readonly.source(), data_dir::DataSource::Env);
        let store = Store::beside_session(&readonly.root().join(data_dir::SESSION_FILE)).bind_paths(readonly);
        store.write_access(&json!({"libraries": [{"path": notes}], "excluded": []}))?;
        let mut ai = Server::new(store, "1", None);
        request(&mut ai, "initialize", json!({}));
        ai.receive(r#"{"method":"notifications/initialized"}"#);
        assert_eq!(call(&mut ai, "list_libraries", json!({}))[0]["library"], "Notes");

        desktop.switch(true)?;
        assert!(exe_dir.join(data_dir::PORTABLE_FOLDER).is_dir());
        assert_eq!(call(&mut ai, "list_libraries", json!({}))[0]["library"], "Notes");
        assert!(ai.session.is_some());

        let moved = base.join("explicit-moved");
        fs::rename(&explicit, &moved)?;
        assert_eq!(call(&mut ai, "list_libraries", json!({}))["error"], t(RESTART));
        assert!(ai.session.is_none());
        assert!(!explicit.exists());
        Ok(())
    }

    #[test]
    fn reads_notes_and_proposes_over_the_protocol() -> Result<()> {
        let fixture = setup()?;
        let mut ai = Server::new(fixture.store.clone(), "1", None);
        let init = request(
            &mut ai,
            "initialize",
            json!({"protocolVersion":"2025-06-18","clientInfo":{"name":"claude-code"}}),
        );
        assert_eq!(init["result"]["protocolVersion"], "2025-06-18");
        assert_eq!(init["result"]["serverInfo"]["name"], "marklore");
        assert_eq!(
            init["result"]["capabilities"]["experimental"],
            json!({"claude/channel": {}})
        );
        assert!(
            init["result"]["instructions"]
                .as_str()
                .unwrap()
                .contains("accept")
        );
        assert!(
            ai.receive(r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#)
                .is_empty()
        );
        assert_eq!(fixture.store.live_sessions(now(), |_| true)?.len(), 1);
        let tools = request(&mut ai, "tools/list", json!(null));
        let names: Vec<_> = tools["result"]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .map(|t| t["name"].as_str().unwrap())
            .collect();
        assert_eq!(
            names,
            [
                "list_libraries",
                "list_notes",
                "search_notes",
                "read_note",
                "read_images",
                "propose_edit",
                "propose_note",
                "list_proposals",
                "get_proposal",
                "withdraw_proposal",
                "get_marks",
                "get_context",
                "reply_mark",
            ]
        );
        assert_eq!(
            call(&mut ai, "list_libraries", json!({}))[0]["library"],
            "Notes"
        );
        assert_eq!(
            call(&mut ai, "list_notes", json!({}))["notes"],
            json!(["Notes/Plan.md", "Notes/Projects/Alpha.md"])
        );
        assert_eq!(
            call(&mut ai, "list_notes", json!({"folder":"Notes/Projects"}))["notes"],
            json!(["Notes/Projects/Alpha.md"])
        );
        let search = call(&mut ai, "search_notes", json!({"query":"friday"}));
        assert_eq!(
            search["results"][0],
            json!({"note":"Notes/Plan.md","lines":[{"line":5,"text":"Send it on Friday."}]})
        );
        let note = call(&mut ai, "read_note", json!({"note":"Notes/Plan.md"}));
        assert_eq!(note["text"], PLAN_CRLF.replace("\r\n", "\n"));
        let edits = json!([{"old_text":"on Friday","new_text":"on Thursday"}]);
        let proposal = call(
            &mut ai,
            "propose_edit",
            json!({"note":"notes\\Plan.md", "summary":"Earlier deadline", "edits":edits}),
        );
        assert_eq!(proposal["status"], "pending");
        assert_eq!(proposal["client"], "claude-code");
        assert_eq!(proposal["note"], "Notes/Plan.md");
        assert_eq!(
            fs::read_to_string(fixture.notes.join("Plan.md"))?,
            PLAN_CRLF
        );
        let id = &proposal["proposal_id"];
        let kept = fixture.store.get_proposal(id.as_str().unwrap())?.unwrap();
        assert_eq!(kept["version"], note["version"]);
        assert_eq!(kept["edits"], edits);
        assert_eq!(
            call(&mut ai, "list_proposals", json!({}))[0]["proposal_id"],
            *id
        );
        assert_eq!(call(&mut ai, "list_proposals", json!({}))[0]["yours"], true);
        assert_eq!(
            call(&mut ai, "withdraw_proposal", json!({"id":id}))["status"],
            "withdrawn"
        );
        assert_eq!(call(&mut ai, "list_proposals", json!({})), json!([]));
        assert_eq!(
            call(&mut ai, "list_proposals", json!({"include_decided":true}))[0]["status"],
            "withdrawn"
        );
        assert_eq!(
            request(&mut ai, "nothing/here", json!(null))["error"]["code"],
            -32601
        );
        drop(ai);
        assert!(fixture.store.live_sessions(now(), |_| true)?.is_empty());
        Ok(())
    }

    /// A PNG up to its size, and whatever `tail` tells it from another.
    fn png(width: u32, height: u32, tail: &[u8]) -> Vec<u8> {
        let mut bytes = b"\x89PNG\r\n\x1a\n\0\0\0\x0dIHDR".to_vec();
        bytes.extend(width.to_be_bytes());
        bytes.extend(height.to_be_bytes());
        bytes.extend(tail);
        bytes
    }

    fn content(server: &mut Server, args: Value) -> Vec<Value> {
        let response = request(server, "tools/call", json!({"name": "read_images", "arguments": args}));
        assert!(response["result"]["isError"].is_null(), "{response}");
        response["result"]["content"].as_array().unwrap().clone()
    }

    fn image(mime: &str, bytes: &[u8]) -> Value {
        json!({"type": "image", "data": marklore_core::export::base64_encode(bytes), "mimeType": mime})
    }

    #[test]
    fn a_note_tells_its_pictures_and_read_images_sends_them() -> Result<()> {
        let fixture = setup()?;
        let chart = png(320, 200, b"chart");
        let photo = b"GIF89a\x0a\0\x14\0".to_vec();
        // Longer than a path may be.
        let inline = png(40, 30, &[7; 9000]);
        let uri = format!("data:image/png;base64,{}", marklore_core::export::base64_encode(&inline));
        assert!(uri.len() > 8192);
        fs::create_dir(fixture.notes.join("img"))?;
        fs::write(fixture.notes.join("img/chart.png"), &chart)?;
        fs::write(fixture.notes.join("img/photo.txt"), &photo)?;
        let text = format!(
            "# Pics\r\n\r\n![Chart](img/chart.png) and ![](img/photo.txt)\r\n\r\n\
             | a | b |\r\n|---|---|\r\n\
             | <img src=\"img/chart.png\" alt=\"Again\"> | `![code](img/chart.png)` |\r\n\r\n\
             ![inline]({uri})\r\n"
        );
        fs::write(fixture.notes.join("Pics.md"), &text)?;
        let mut ai = Server::new(fixture.store, "1", None);

        // A note without pictures gets the answer it got before pictures, byte for byte.
        let plan = fs::read(fixture.notes.join("Plan.md"))?;
        let modified = chrono::DateTime::<chrono::Utc>::from(fs::metadata(fixture.notes.join("Plan.md"))?.modified()?);
        let old = json!({
            "note": "Notes/Plan.md",
            "version": &format!("{:x}", <sha2::Sha256 as sha2::Digest>::digest(&plan))[..16],
            "modified": crate::store::timestamp(modified.timestamp_millis()),
            "text": PLAN_CRLF.replace("\r\n", "\n"),
        });
        let tool = |ai: &mut Server, name: &str, args: Value| {
            request(ai, "tools/call", json!({"name": name, "arguments": args}))["result"]["content"].clone()
        };
        assert_eq!(
            tool(&mut ai, "read_note", json!({"note":"Notes/Plan.md"})),
            json!([{"type": "text", "text": serde_json::to_string_pretty(&old)?}])
        );
        let notes = json!({"notes": ["Notes/Pics.md", "Notes/Plan.md", "Notes/Projects/Alpha.md"]});
        assert_eq!(
            tool(&mut ai, "list_notes", json!({})),
            json!([{"type": "text", "text": serde_json::to_string_pretty(&notes)?}])
        );

        let note = call(&mut ai, "read_note", json!({"note":"Notes/Pics.md"}));
        assert_eq!(note["text"], text.replace("\r\n", "\n"));
        assert!(note["next"].as_str().unwrap().contains("read_images"));
        let data_src = format!("data:image/png ({} characters)", uri.len());
        assert_eq!(
            note["images"],
            json!([
                {"index":1,"line":3,"src":"img/chart.png","alt":"Chart",
                    "mime":"image/png","width":320,"height":200,"bytes":chart.len()},
                {"index":2,"line":3,"src":"img/photo.txt","alt":"",
                    "mime":"image/gif","width":10,"height":20,"bytes":photo.len()},
                {"index":3,"line":7,"src":"img/chart.png","alt":"Again",
                    "mime":"image/png","width":320,"height":200,"bytes":chart.len()},
                {"index":4,"line":9,"src":data_src,"alt":"inline",
                    "mime":"image/png","width":40,"height":30,"bytes":inline.len()},
            ])
        );

        let all = content(&mut ai, json!({"note":"Notes/Pics.md"}));
        assert_eq!(
            serde_json::from_str::<Value>(all[0]["text"].as_str().unwrap())?,
            json!({"note":"Notes/Pics.md","version":note["version"],"shown":[1,2,3,4],"skipped":[],"remaining":[]})
        );
        assert_eq!(all[1]["text"], "Picture 1, line 3, img/chart.png, description: Chart");
        assert_eq!(all[2], image("image/png", &chart));
        assert_eq!(all[3]["text"], "Picture 2, line 3, img/photo.txt, no description");
        assert_eq!(all[4], image("image/gif", &photo));
        assert_eq!(
            all[5]["text"],
            "Picture 3, line 7, img/chart.png, description: Again\nThe same picture as 1, sent above."
        );
        assert_eq!(all[6]["text"], format!("Picture 4, line 9, {data_src}, description: inline"));
        assert_eq!(all[7], image("image/png", &inline));
        assert_eq!(all.len(), 8);

        let some = content(&mut ai, json!({"note":"Notes/Pics.md","images":[3,2]}));
        assert_eq!(some.len(), 5);
        assert_eq!(some[2], image("image/png", &chart));
        assert_eq!(some[4], image("image/gif", &photo));

        for images in [json!([5]), json!([1, 0]), json!(["1"])] {
            let error = call(&mut ai, "read_images", json!({"note":"Notes/Pics.md","images":images}));
            assert!(error["error"].as_str().unwrap().ends_with("its pictures are 1 to 4."), "{error}");
        }
        for images in [json!([]), json!(1)] {
            let error = call(&mut ai, "read_images", json!({"note":"Notes/Pics.md","images":images}));
            assert!(error["error"].as_str().unwrap().contains("must be a list"), "{error}");
        }
        assert_eq!(
            call(&mut ai, "read_images", json!({"note":"Notes/Plan.md","images":[1]}))["error"],
            "Notes/Plan.md has no pictures."
        );
        assert_eq!(call(&mut ai, "read_images", json!({"note":"Notes/Plan.md"}))["shown"], json!([]));
        assert!(call(&mut ai, "read_images", json!({"note":"Private/Diary.md"}))["error"].is_string());
        Ok(())
    }

    #[test]
    fn the_uses_of_one_definition_are_one_picture() -> Result<()> {
        let fixture = setup()?;
        let picture = png(40, 30, b"");
        let uri = format!("data:image/png;base64,{}", marklore_core::export::base64_encode(&picture));
        let text = format!("![a][p] ![b][p] ![c][gone]\n\n![d][gone]\n\n[p]: {uri}\n[gone]: gone.png\n");
        fs::write(fixture.notes.join("Uses.md"), text)?;
        let mut ai = Server::new(fixture.store, "1", None);
        let images = call(&mut ai, "read_note", json!({"note":"Notes/Uses.md"}))["images"].clone();
        assert_eq!(images[0]["bytes"], json!(picture.len()));
        assert_eq!(images[1]["bytes"], json!(picture.len()));
        assert_eq!(images[2]["unavailable"], "There is no such file.");
        assert_eq!(images[3]["unavailable"], "There is no such file.");
        let answer = content(&mut ai, json!({"note":"Notes/Uses.md"}));
        assert_eq!(answer.len(), 4);
        assert_eq!(answer[2], image("image/png", &picture));
        assert!(answer[3]["text"].as_str().unwrap().ends_with("description: b\nThe same picture as 1, sent above."));
        let answer: Value = serde_json::from_str(answer[0]["text"].as_str().unwrap())?;
        assert_eq!(answer["shown"], json!([1, 2]));
        assert_eq!(
            answer["skipped"],
            json!([{"index": 3, "reason": "There is no such file."}, {"index": 4, "reason": "There is no such file."}])
        );
        Ok(())
    }

    #[test]
    fn pictures_beyond_one_answer_come_with_the_next_call() -> Result<()> {
        let fixture = setup()?;
        let mut text = String::new();
        for n in 1..=7u8 {
            fs::write(fixture.notes.join(format!("{n}.png")), png(8000, 8000, &[n]))?;
            text.push_str(&format!("![]({n}.png)\n"));
        }
        fs::write(fixture.notes.join("Many.md"), text)?;
        let mut ai = Server::new(fixture.store, "1", None);
        let first = content(&mut ai, json!({"note":"Notes/Many.md"}));
        let answer: Value = serde_json::from_str(first[0]["text"].as_str().unwrap())?;
        assert_eq!(answer["shown"], json!([1, 2, 3, 4, 5, 6]));
        assert_eq!(answer["remaining"], json!([7]));
        assert_eq!(answer["next"], "Call read_images with images [7] to see the rest.");
        assert_eq!(first.len(), 13);
        let rest = content(&mut ai, json!({"note":"Notes/Many.md","images":answer["remaining"]}));
        assert_eq!(rest.len(), 3);
        assert_eq!(rest[2], image("image/png", &png(8000, 8000, &[7])));
        Ok(())
    }

    #[test]
    fn a_picture_that_cannot_be_shown_says_why() -> Result<()> {
        const CLOSED: &str = "outside the libraries opened to AI, or in a hidden or excluded folder";
        let fixture = setup()?;
        let picture = png(1, 1, b"");
        // Listing skips these folders; reading skips them alike.
        for folder in ["venv", "conda/conda-meta", "node_modules", "__pycache__", "site-packages"] {
            fs::create_dir_all(fixture.notes.join(folder))?;
        }
        fs::write(fixture.notes.join("venv/pyvenv.cfg"), "")?;
        for file in [
            fixture.other.join("secret.png"),
            fixture.notes.join(".hidden/a.png"),
            fixture.notes.join("Data/a.png"),
            fixture.notes.join("venv/a.png"),
            fixture.notes.join("conda/a.png"),
            fixture.notes.join("node_modules/a.png"),
            fixture.notes.join("__pycache__/a.png"),
            fixture.notes.join("site-packages/a.png"),
        ] {
            fs::write(file, &picture)?;
        }
        // The window shows pictures of this folder; that opens nothing to AI.
        fs::write(
            fixture.notes.with_file_name("marklore-gate.image-dirs"),
            fixture.other.to_str().unwrap(),
        )?;
        let of_size = |size: usize| {
            let mut bytes = png(8000, 1, b"");
            bytes.resize(size, 0);
            bytes
        };
        fs::write(fixture.notes.join("heavy.png"), of_size(3_750_001))?;
        // Its length alone refuses it, whatever it holds.
        fs::write(fixture.notes.join("unknown.png"), vec![0u8; 3_750_001])?;
        fs::write(fixture.notes.join("largest.png"), of_size(3_750_000))?;
        fs::write(fixture.notes.join("wide.png"), png(8001, 1, b""))?;
        fs::write(fixture.notes.join("short.png"), &picture[..20])?;
        fs::write(fixture.notes.join("drawing.png"), "<svg xmlns=\"http://www.w3.org/2000/svg\"/>")?;
        let absolute = fixture.other.join("secret.png").to_str().unwrap().replace('\\', "/");
        let network = t("暂不支持网络共享路径，请使用本机磁盘文件");
        let refused = vec![
            ("../Private/secret.png".to_owned(), CLOSED),
            ("../Private/missing.png".into(), CLOSED),
            ("../Private".into(), CLOSED),
            (absolute.clone(), CLOSED),
            (format!("file:///{}", absolute.trim_start_matches('/')), CLOSED),
            (".hidden/a.png".into(), CLOSED),
            ("Data/a.png".into(), CLOSED),
            ("venv/a.png".into(), CLOSED),
            ("conda/a.png".into(), CLOSED),
            ("node_modules/a.png".into(), CLOSED),
            ("__pycache__/a.png".into(), CLOSED),
            ("site-packages/a.png".into(), CLOSED),
            (r"\\server\share\a.png".into(), network),
            ("file://server/share/a.png".into(), network),
            ("https://example.com/a.png".into(), "web address"),
            ("missing.png".into(), "no such file"),
            ("Projects".into(), "a folder"),
            ("image.png".into(), "not a PNG, JPEG, GIF or WebP picture"),
            ("drawing.png".into(), "SVG is not supported"),
            ("data:image/svg+xml,%3Csvg/%3E".into(), "image/svg+xml"),
            ("short.png".into(), "cut short"),
            ("heavy.png".into(), "too large: 3750001 bytes"),
            ("unknown.png".into(), "too large: 3750001 bytes"),
            ("wide.png".into(), "8001 x 1 pixels, 24 bytes"),
        ];
        #[cfg(unix)]
        let refused = {
            std::os::unix::fs::symlink(fixture.other.join("secret.png"), fixture.notes.join("link.png"))?;
            std::os::unix::fs::symlink(&fixture.other, fixture.notes.join("Link"))?;
            // A named pipe would hold a reader that waits for a writer.
            assert!(std::process::Command::new("mkfifo").arg(fixture.notes.join("pipe.png")).status()?.success());
            let mut links = refused;
            links.extend([
                ("link.png".into(), CLOSED),
                ("Link/secret.png".into(), CLOSED),
                ("Link/missing.png".into(), CLOSED),
                ("pipe.png".into(), CLOSED),
            ]);
            links
        };
        let mut text = String::new();
        for (src, _) in &refused {
            text.push_str(&format!("<img src=\"{src}\">\n\n"));
        }
        fs::write(fixture.notes.join("Refused.md"), &text)?;
        fs::write(fixture.notes.join("Shown.md"), "![](largest.png)\n")?;
        let mut ai = Server::new(fixture.store, "1", None);

        let note = call(&mut ai, "read_note", json!({"note":"Notes/Refused.md"}));
        assert!(note["next"].is_null());
        let images = note["images"].as_array().unwrap();
        assert_eq!(images.len(), refused.len(), "{note}");
        let answer = content(&mut ai, json!({"note":"Notes/Refused.md"}));
        assert_eq!(answer.len(), 1);
        let answer: Value = serde_json::from_str(answer[0]["text"].as_str().unwrap())?;
        assert_eq!(answer["shown"], json!([]));
        for (n, (src, why)) in refused.iter().enumerate() {
            let reason = images[n]["unavailable"].as_str().unwrap_or_else(|| panic!("{src} is shown"));
            assert!(reason.contains(why), "{src}: {reason}");
            assert!(!reason.contains("Private"), "{src}: {reason}");
            assert_eq!(answer["skipped"][n], json!({"index": n + 1, "reason": reason}));
        }
        let largest = content(&mut ai, json!({"note":"Notes/Shown.md"}));
        assert_eq!(largest[2], image("image/png", &of_size(3_750_000)));
        Ok(())
    }

    #[test]
    fn a_refusal_tells_nothing_of_what_is_there() -> Result<()> {
        let fixture = setup()?;
        fs::write(fixture.notes.join(".hidden/a.png"), png(1, 1, b""))?;
        fs::create_dir(fixture.notes.join("venv"))?;
        fs::write(fixture.notes.join("venv/pyvenv.cfg"), "")?;
        fs::write(fixture.notes.join("venv/Inside.md"), "inside\n")?;
        #[cfg(unix)]
        let outside = {
            let outside = fixture.other.join("secret.png");
            fs::write(&outside, png(1, 1, b""))?;
            std::os::unix::fs::symlink(&outside, fixture.notes.join("out.png"))?;
            std::os::unix::fs::symlink(&fixture.other, fixture.notes.join("Link"))?;
            fs::write(fixture.notes.join("Out.md"), "![](out.png)\n\n![](Link/secret.png)\n")?;
            outside
        };
        let mut ai = Server::new(fixture.store, "1", None);
        // The same answer whether the hidden note or picture is there or not.
        for (there, missing) in [
            ("Notes/.hidden/Secret.md", "Notes/.hidden/None.md"),
            ("Notes/.hidden/a.png", "Notes/.hidden/none.png"),
            ("Notes/venv/Inside.md", "Notes/venv/None.md"),
        ] {
            for tool in ["read_note", "read_images"] {
                let found = call(&mut ai, tool, json!({"note": there}))["error"].clone();
                let absent = call(&mut ai, tool, json!({"note": missing}))["error"].clone();
                assert!(found.is_string(), "{tool} {there}: {found}");
                assert_eq!(found.as_str().unwrap().replace(there, "X"), absent.as_str().unwrap().replace(missing, "X"));
            }
        }
        // And whether what a link leads to outside is there or not.
        #[cfg(unix)]
        {
            let images = |ai: &mut Server| call(ai, "read_note", json!({"note": "Notes/Out.md"}))["images"].clone();
            let note = |ai: &mut Server| call(ai, "read_note", json!({"note": "Notes/Link/Diary.md"}))["error"].clone();
            let (pictures, diary) = (images(&mut ai), note(&mut ai));
            assert!(pictures[0]["unavailable"].is_string() && pictures[1]["unavailable"].is_string(), "{pictures}");
            assert!(diary.is_string());
            fs::remove_file(&outside)?;
            fs::remove_file(fixture.other.join("Diary.md"))?;
            assert_eq!(images(&mut ai), pictures);
            assert_eq!(note(&mut ai), diary);
        }
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn a_library_root_replaced_by_a_link_is_closed() -> Result<()> {
        let fixture = setup()?;
        let second = fixture.notes.with_file_name("Second");
        fs::create_dir(&second)?;
        fs::write(second.join("Open.md"), "open\n")?;
        fs::write(fixture.other.join("secret.png"), png(1, 1, b""))?;
        fs::write(fixture.notes.join("Look.md"), "![](../Second/secret.png)\n")?;
        fixture.store.write_access(&json!({
            "libraries": [{"path": fixture.notes}, {"path": second}],
            "excluded": [fixture.notes.join("Data")],
        }))?;
        fs::rename(&second, second.with_file_name("Gone"))?;
        std::os::unix::fs::symlink(&fixture.other, &second)?;
        // The app writes what is open at every start; that opens no link either.
        fixture.store.write_access(&json!({
            "libraries": [{"path": fixture.notes}, {"path": second}],
            "excluded": [fixture.notes.join("Data")],
        }))?;
        let mut ai = Server::new(fixture.store, "1", None);
        let note = call(&mut ai, "read_note", json!({"note": "Notes/Look.md"}));
        assert!(note["images"][0]["unavailable"].is_string(), "{note}");
        assert_eq!(content(&mut ai, json!({"note": "Notes/Look.md"})).len(), 1);
        assert!(call(&mut ai, "read_note", json!({"note": "Second/Diary.md"}))["error"].is_string());
        assert_eq!(
            call(&mut ai, "list_notes", json!({}))["notes"],
            json!(["Notes/Look.md", "Notes/Plan.md", "Notes/Projects/Alpha.md"])
        );
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn a_note_swapped_for_a_link_after_it_was_found_is_not_read() -> Result<()> {
        let fixture = setup()?;
        let access = crate::library::Access::load(&fixture.store)?;
        let note = access.locate("Notes/Plan.md", true)?;
        assert!(access.content(&note).is_ok());
        fs::remove_file(&note.file)?;
        std::os::unix::fs::symlink(fixture.other.join("Diary.md"), &note.file)?;
        assert!(access.content(&note).is_err());
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn excluding_a_link_in_a_library_leaves_out_what_it_leads_to() -> Result<()> {
        let fixture = setup()?;
        let alias = fixture.notes.join("Alias");
        std::os::unix::fs::symlink(fixture.notes.join("Projects"), &alias)?;
        fixture.store.write_access(&json!({"libraries": [{"path": fixture.notes}], "excluded": [alias]}))?;
        let mut ai = Server::new(fixture.store, "1", None);
        assert!(call(&mut ai, "read_note", json!({"note": "Notes/Projects/Alpha.md"}))["error"].is_string());
        let notes = call(&mut ai, "list_notes", json!({}))["notes"].to_string();
        assert!(notes.contains("Plan.md") && !notes.contains("Alpha.md"), "{notes}");
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn an_excluded_link_that_is_gone_leaves_out_what_it_led_to_last() -> Result<()> {
        let fixture = setup()?;
        let alias = fixture.notes.with_file_name("Alias");
        std::os::unix::fs::symlink(fixture.notes.join("Projects"), &alias)?;
        // The chosen path alone, as the released version wrote it: a tool that
        // loads the access finds where it leads, without the app.
        fixture.store.write_access(&json!({"libraries": [{"path": fixture.notes}], "excluded": [alias]}))?;
        let mut ai = Server::new(fixture.store.clone(), "1", None);
        call(&mut ai, "list_notes", json!({}));
        fs::remove_file(&alias)?;
        let mut ai = Server::new(fixture.store, "1", None);
        assert_eq!(call(&mut ai, "list_notes", json!({}))["notes"], json!(["Notes/Data/Out.md", "Notes/Plan.md"]));
        assert!(call(&mut ai, "read_note", json!({"note": "Notes/Projects/Alpha.md"}))["error"].is_string());
        Ok(())
    }

    #[test]
    fn an_excluded_folder_that_was_never_found_closes_every_note() -> Result<()> {
        let fixture = setup()?;
        let gone = fixture.notes.with_file_name("Gone");
        fixture.store.write_access(&json!({
            "libraries": [{"path": fixture.notes}],
            "excluded": [fixture.notes.join("Data"), gone],
        }))?;
        // It may have been a link to any folder of the library.
        let mut ai = Server::new(fixture.store.clone(), "1", None);
        for (tool, args) in [
            ("list_notes", json!({})),
            ("search_notes", json!({"query": "draft"})),
            ("read_note", json!({"note": "Notes/Plan.md"})),
            ("read_images", json!({"note": "Notes/Plan.md"})),
        ] {
            let error = call(&mut ai, tool, args)["error"].to_string();
            assert!(error.contains("cannot find a folder the owner left out"), "{tool}: {error}");
        }
        let access = crate::library::Access::load(&fixture.store)?;
        assert!(access.find(&fixture.notes.join("Plan.md"), None).is_none());
        // Found once, it is known from then on.
        fs::create_dir(&gone)?;
        call(&mut ai, "list_notes", json!({}));
        fs::remove_dir(&gone)?;
        let mut ai = Server::new(fixture.store, "1", None);
        assert!(call(&mut ai, "read_note", json!({"note": "Notes/Plan.md"}))["text"].is_string());
        assert!(call(&mut ai, "read_note", json!({"note": "Notes/Data/Out.md"}))["error"].is_string());
        Ok(())
    }

    #[test]
    fn an_answer_made_while_its_note_is_withdrawn_does_not_hold_it() -> Result<()> {
        let fixture = setup()?;
        let alpha = json!({"note": "Notes/Projects/Alpha.md"});
        let mut texts = Vec::new();
        let answer = crate::library::Access::by_choice_in_force(&fixture.store, |access| {
            let read = tools::open_note(access, &alpha).map(|(_, content)| content.text);
            texts.push(read.as_ref().ok().cloned());
            if texts.len() == 1 {
                // The owner leaves the folder out after the note was read.
                fixture.store.write_access(&json!({
                    "libraries": [{"path": fixture.notes}],
                    "excluded": [fixture.notes.join("Data"), fixture.notes.join("Projects")],
                }))?;
            }
            read
        });
        assert_eq!(texts, [Some("Alpha notes\n".to_owned()), None]);
        assert!(answer.unwrap_err().to_string().contains("is not open to AI"));
        // One that failed by the choice before is made again as well.
        let mut rounds = 0;
        let answer = crate::library::Access::by_choice_in_force(&fixture.store, |access| {
            rounds += 1;
            let read = tools::open_note(access, &alpha).map(|(_, content)| content.text);
            if rounds == 1 {
                fixture.store.write_access(&json!({"libraries": [{"path": fixture.notes}]}))?;
            }
            read
        })?;
        assert_eq!((rounds, answer.as_str()), (2, "Alpha notes\n"));
        Ok(())
    }

    #[test]
    fn a_library_moved_away_tells_a_missing_name_from_no_other() -> Result<()> {
        let fixture = setup()?;
        let access = crate::library::Access::load(&fixture.store)?;
        let missing = access.open_checked(&fixture.notes.join("Missing.png"));
        assert!(matches!(missing, Err(crate::library::Refused::Missing)));
        fs::rename(&fixture.notes, fixture.notes.with_file_name("Moved"))?;
        for name in ["image.png", "Missing.png"] {
            let refused = access.open_checked(&fixture.notes.join(name));
            assert!(matches!(refused, Err(crate::library::Refused::Closed)), "{name}");
        }
        let error = access.locate("Notes/Missing.md", false).err().unwrap().to_string();
        assert_eq!(error, access.closed("Notes/Missing.md"));
        Ok(())
    }

    #[test]
    fn a_library_that_is_a_whole_drive_has_a_name_without_a_separator() -> Result<()> {
        // Not a folder of `tempfile`, whose name is a hidden one.
        let dir = crate::library::real(&marklore_core::paths::canonical_temp_dir())?
            .join(format!("marklore-mcp-drive-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("Sub"))?;
        fs::write(dir.join("Sub").join("A.md"), "a\n")?;
        let drive = dir.ancestors().last().unwrap().to_owned();
        let store = Store::new(dir.join("data"));
        store.write_access(&json!({"libraries": [{"path": drive}]}))?;
        let name = match drive.to_string_lossy().trim_end_matches(['/', '\\']) {
            "" => "Root".to_owned(),
            letter => letter.to_owned(),
        };
        let inside = dir.strip_prefix(&drive)?.iter().map(|part| part.to_string_lossy()).collect::<Vec<_>>().join("/");
        let folder = format!("{name}/{inside}");
        let note = format!("{folder}/Sub/A.md");
        let mut ai = Server::new(store, "1", None);
        let listed = call(&mut ai, "list_notes", json!({"folder": folder}));
        let read = call(&mut ai, "read_note", json!({"note": note}));
        drop(ai);
        let _ = fs::remove_dir_all(&dir);
        assert_eq!(listed["notes"], json!([note]), "{listed}");
        assert_eq!(read["text"], "a\n", "{read}");
        Ok(())
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_note_below_a_folder_that_cannot_be_listed_opens() -> Result<()> {
        use std::os::unix::fs::PermissionsExt;
        let fixture = setup()?;
        let folder = fixture.notes.join("Projects");
        fs::set_permissions(&folder, fs::Permissions::from_mode(0o311))?;
        let mut ai = Server::new(fixture.store, "1", None);
        let note = call(&mut ai, "read_note", json!({"note": "Notes/Projects/Alpha.md"}));
        fs::set_permissions(&folder, fs::Permissions::from_mode(0o755))?;
        assert_eq!(note["text"], "Alpha notes\n", "{note}");
        Ok(())
    }

    /// A note that cannot be opened is listed all the same: what is in a
    /// folder is told by its listing.
    #[cfg(unix)]
    #[test]
    fn listing_notes_opens_none_of_them() -> Result<()> {
        use std::os::unix::fs::PermissionsExt;
        let fixture = setup()?;
        fs::set_permissions(fixture.notes.join("Plan.md"), fs::Permissions::from_mode(0o000))?;
        let mut ai = Server::new(fixture.store, "1", None);
        assert_eq!(
            call(&mut ai, "list_notes", json!({}))["notes"],
            json!(["Notes/Plan.md", "Notes/Projects/Alpha.md"])
        );
        assert_eq!(call(&mut ai, "search_notes", json!({"query": "alpha"}))["total"], 1);
        Ok(())
    }

    /// A search looks at a number of notes: names that open to none do not use
    /// it up before the notes behind them.
    #[cfg(unix)]
    #[test]
    fn a_name_that_does_not_open_takes_no_place_of_a_note_in_a_search() -> Result<()> {
        use std::os::unix::fs::OpenOptionsExt;
        let fixture = setup()?;
        for i in 0..crate::tools::MAX_SEARCH {
            let closed = fixture.notes.join(format!("Closed {i}.md"));
            fs::OpenOptions::new().write(true).create_new(true).mode(0o000).open(closed)?;
        }
        // The folder of the note comes after everything in the library's root.
        let mut ai = Server::new(fixture.store, "1", None);
        assert_eq!(call(&mut ai, "search_notes", json!({"query": "alpha"}))["total"], 1);
        Ok(())
    }

    #[cfg(windows)]
    #[test]
    fn letter_case_of_a_saved_library_or_a_named_note_does_not_close_it() -> Result<()> {
        let fixture = setup()?;
        let upper = |path: &std::path::Path| path.to_string_lossy().to_ascii_uppercase();
        fixture.store.write_access(&json!({
            "libraries": [{"path": upper(&fixture.notes)}],
            "excluded": [upper(&fixture.notes.join("Data"))],
        }))?;
        let mut ai = Server::new(fixture.store, "1", None);
        for note in ["Notes/Plan.md".to_owned(), upper(&fixture.notes.join("Projects/Alpha.md"))] {
            assert!(call(&mut ai, "read_note", json!({"note": note}))["text"].is_string(), "{note}");
        }
        assert!(call(&mut ai, "read_note", json!({"note": "Notes/Data/Out.md"}))["error"].is_string());
        Ok(())
    }

    #[test]
    fn a_library_root_renamed_after_access_was_loaded_reads_nothing_put_in_its_place() -> Result<()> {
        let fixture = setup()?;
        let access = crate::library::Access::load(&fixture.store)?;
        let note = access.locate("Notes/Plan.md", true)?;
        assert!(access.content(&note).is_ok());
        // The root granted is the folder opened at load; a folder put at its
        // path afterwards is another one, whatever it holds.
        fs::rename(&fixture.notes, fixture.notes.with_file_name("Moved"))?;
        fs::create_dir(&fixture.notes)?;
        fs::write(fixture.notes.join("Plan.md"), "impostor\n")?;
        assert!(access.content(&note).is_err());
        assert!(access.locate("Notes/Plan.md", true).is_err());
        let fresh = crate::library::Access::load(&fixture.store)?;
        assert_eq!(fresh.content(&fresh.locate("Notes/Plan.md", true)?)?.text, "impostor\n");
        Ok(())
    }

    #[test]
    fn respects_library_scope_and_proposal_validation() -> Result<()> {
        let fixture = setup()?;
        let mut ai = Server::new(fixture.store, "1", None);
        for note in [
            json!(fixture.other.join("Diary.md")),
            json!("Private/Diary.md"),
            json!("Notes/../Private/Diary.md"),
            json!("Notes/.hidden/Secret.md"),
            json!("Notes/Data/Out.md"),
            json!("Notes/image.png"),
        ] {
            assert!(
                call(&mut ai, "read_note", json!({"note":note}))["error"].is_string(),
                "{note}"
            );
        }
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(&fixture.other, fixture.notes.join("Link"))?;
            assert!(
                call(&mut ai, "read_note", json!({"note":"Notes/Link/Diary.md"}))["error"]
                    .as_str()
                    .unwrap()
                    .contains("not open")
            );
            assert_eq!(
                call(&mut ai, "list_notes", json!({"folder":"Notes/Link"}))["notes"],
                json!([])
            );
        }
        assert_eq!(
            call(&mut ai, "list_notes", json!({"folder":"Notes/.hidden"}))["notes"],
            json!([])
        );
        assert_eq!(
            call(
                &mut ai,
                "propose_note",
                json!({"note":"Notes/Plan.md","summary":"x","text":"y"})
            )["error"],
            "Notes/Plan.md exists already; use propose_edit to change it.",
        );
        let missing = call(
            &mut ai,
            "propose_edit",
            json!({"note":"Notes/Plan.md","summary":"x","edits":[{"old_text":"nowhere","new_text":"y"}]}),
        );
        assert!(
            missing["error"]
                .as_str()
                .unwrap()
                .starts_with("Edit 1: its old_text is not in the note")
        );
        let twice = call(
            &mut ai,
            "propose_edit",
            json!({"note":"Notes/Plan.md","summary":"x","edits":[{"old_text":"\n\n","new_text":"\n\n\n"}]}),
        );
        assert!(twice["error"].as_str().unwrap().contains("occurs 2 times"));
        let beta = call(
            &mut ai,
            "propose_note",
            json!({"note":"Notes/Projects/Beta.md","summary":"Start Beta","text":"# Beta\r\n"}),
        );
        assert_eq!(beta["kind"], "note");
        assert_eq!(beta["status"], "pending");
        assert!(!fixture.notes.join("Projects/Beta.md").exists());
        Ok(())
    }

    #[test]
    fn reports_empty_access_parse_errors_and_negotiates_in_process_stdio() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let store = Store::beside_session(&dir.path().join("marklore-gate.session"));
        let mut ai = Server::new(store, "1.0.0", None);
        let input = concat!(
            "  \n",
            "{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"initialize\",\"params\":{\"protocolVersion\":\"1999-01-01\"}}\n",
            "{\"jsonrpc\":\"2.0\",\"method\":\"notifications/initialized\"}\n",
            "[{\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"tools/call\",\"params\":{\"name\":\"list_libraries\"}},",
            "{\"jsonrpc\":\"2.0\",\"id\":3,\"method\":\"ping\"}]\n",
            "{not json"
        );
        let mut out = Vec::new();
        serve(&mut ai, input.as_bytes(), &mut out)?;
        let out = std::str::from_utf8(&out)?;
        let messages = out
            .lines()
            .map(serde_json::from_str::<Value>)
            .collect::<serde_json::Result<Vec<_>>>()?;
        assert_eq!(messages.len(), 4);
        assert_eq!(messages[0]["result"]["protocolVersion"], "2025-11-25");
        assert_eq!(messages[1]["result"]["isError"], true);
        assert!(
            messages[1]["result"]["content"][0]["text"]
                .as_str()
                .unwrap()
                .contains("Settings → AI assistant")
        );
        assert_eq!(messages[2]["result"], json!({}));
        assert_eq!(messages[3]["error"]["code"], -32700);
        assert!(dir.path().join("marklore-gate.ai/sessions").is_dir());
        assert!(
            dir.path()
                .join("marklore-gate.ai/sessions")
                .read_dir()?
                .next()
                .is_none()
        );
        Ok(())
    }

    #[test]
    fn reports_lapsed_proposals_and_refuses_withdrawal_by_another_client() -> Result<()> {
        let fixture = setup()?;
        let store = fixture.store;
        let value =
            json!({"kind":"edit","client":"a","summary":"s","note":"Notes/Plan.md","edits":[]});
        let old = store.create_proposal(value.clone(), now() - 15 * 86_400_000)?;
        let mine = store.create_proposal(value, now())?;
        let mut ai = Server::new(store, "1", None);
        request(&mut ai, "initialize", json!({"clientInfo":{"name":"b"}}));
        let withdrawn = call(&mut ai, "withdraw_proposal", json!({"id":mine["id"]}));
        assert!(withdrawn["error"].as_str().unwrap().contains("made by a"));
        let listed = call(&mut ai, "list_proposals", json!({}));
        assert_eq!(listed.as_array().unwrap().len(), 1);
        assert_eq!(listed[0]["proposal_id"], mine["id"]);
        assert_eq!(
            call(&mut ai, "get_proposal", json!({"id":old["id"]}))["status"],
            "lapsed"
        );
        assert_eq!(
            call(&mut ai, "get_proposal", json!({"id":"../x"}))["error"],
            "There is no proposal ../x."
        );
        Ok(())
    }

    #[test]
    fn marks_and_the_selection_of_a_note_with_crlf_line_ends_are_found() -> Result<()> {
        let fixture = setup()?;
        let store = fixture.store;
        let note = fixture.notes.join("Windows.md");
        let text = "One.\r\n\r\nfirst\r\nsecond\r\n\r\nTwo.\r\n\r\nfirst\r\nsecond\r\n";
        fs::write(&note, text)?;
        let quote = "first\r\nsecond";
        let at = text.rfind(quote).unwrap();
        let anchor = crate::anchors::anchor_of(text, at..at + quote.len());
        store.change_marks(&note, |marks| {
            marks.push(json!({
                "id": "a", "quote": anchor.quote, "prefix": anchor.prefix, "suffix": anchor.suffix, "text": "Join these.",
            }));
            Ok(())
        })?;
        store.write_context(&json!({"file": note, "selection": {"text": quote}}))?;
        let mut ai = Server::new(store, "1", None);
        request(&mut ai, "initialize", json!({}));
        let context = call(&mut ai, "get_context", json!({}));
        assert_eq!(context["selection"], json!({"text": "first\nsecond", "line": 3}));
        assert_eq!(context["marks"][0]["quote"], "first\nsecond");
        assert_eq!(context["marks"][0]["line"], 8);
        assert!(context["marks"][0].get("anchor").is_none());
        Ok(())
    }

    #[test]
    fn a_run_that_has_ended_proposes_nothing_more() -> Result<()> {
        let fixture = setup()?;
        let store = fixture.store;
        let run = store.create_run(json!({}), now())?;
        let id = run["id"].as_str().unwrap();
        let edit = json!({"note":"Notes/Plan.md","summary":"x","edits":[{"old_text":"on Friday","new_text":"on Thursday"}]});
        let note = json!({"note":"Notes/New.md","summary":"x","text":"# New\n"});
        let mut background = Server::new(store.clone(), "1", Some(id.into()));
        request(&mut background, "initialize", json!({}));
        assert_eq!(call(&mut background, "propose_edit", edit.clone())["status"], "pending");
        store.change_run(id, |run| {
            run["status"] = json!("stopped");
            Ok(())
        })?;
        for (tool, args) in [("propose_edit", edit.clone()), ("propose_note", note)] {
            assert_eq!(
                call(&mut background, tool, args)["error"],
                "The owner's Marklore has ended this background run. Nothing was proposed."
            );
        }
        assert_eq!(store.list_proposals(now())?.len(), 1);
        // An assistant the owner started, and one whose run is not known, may propose.
        for run in [None, Some("abcdefgh-ababab".to_owned())] {
            let mut other = Server::new(store.clone(), "1", run);
            request(&mut other, "initialize", json!({}));
            assert_eq!(call(&mut other, "propose_edit", edit.clone())["status"], "pending");
        }
        Ok(())
    }

    #[test]
    fn serves_context_and_mark_replies_and_isolates_background_runs() -> Result<()> {
        let fixture = setup()?;
        let store = fixture.store;
        let plan = fixture.notes.join("Plan.md");
        let run = store.create_run(json!({}), now())?;
        store.change_marks(&plan, |marks| {
            marks.extend([
                json!({"id":"a","quote":"on Friday","text":"Change this."}),
                json!({"id":"b","quote":"the draft","text":"Expand this.","run":run["id"]}),
            ]);
            Ok(())
        })?;
        let mut active = Server::new(store.clone(), "1", None);
        let mut background =
            Server::new(store.clone(), "1", Some(run["id"].as_str().unwrap().into()));
        request(
            &mut active,
            "initialize",
            json!({"clientInfo":{"name":"codex"}}),
        );
        request(
            &mut background,
            "initialize",
            json!({"clientInfo":{"name":"claude-code"}}),
        );
        store.write_context(&json!({"file":plan,"selection":{"text":"on Friday"}}))?;
        let context = call(&mut active, "get_context", json!({}));
        assert_eq!(
            context,
            json!({"open_note":"Notes/Plan.md","selection":{"text":"on Friday","line":5},"marks":[
                {"mark_id":"a","note":"Notes/Plan.md","quote":"on Friday","line":5,"text":"Change this.","status":"open"}
            ]})
        );
        assert_eq!(
            call(&mut background, "get_marks", json!({}))["marks"][0]["mark_id"],
            "b"
        );
        assert_eq!(
            call(
                &mut background,
                "reply_mark",
                json!({"mark_id":"a","text":"Hi"})
            )["error"],
            "There is no mark a for you."
        );
        assert_eq!(
            call(
                &mut active,
                "reply_mark",
                json!({"mark_id":"a","text":" Hi "})
            )["status"],
            "replied"
        );
        assert_eq!(
            call(&mut active, "get_marks", json!({"note":"Notes/Plan.md"}))["marks"][0]["reply"],
            "Hi"
        );
        let proposal = call(
            &mut active,
            "propose_edit",
            json!({"note":"Notes/Plan.md","summary":"Earlier",
            "marks":["a","a"],"edits":[{"old_text":"on Friday","new_text":"on Thursday"}]}),
        );
        let p = store
            .get_proposal(proposal["proposal_id"].as_str().unwrap())?
            .unwrap();
        assert_eq!(p["marks"], json!(["a"]));
        let marks = call(&mut active, "get_marks", json!({}));
        assert_eq!(marks["marks"][0]["status"], "proposed");
        assert_eq!(marks["marks"][0]["proposal_id"], proposal["proposal_id"]);
        Ok(())
    }
}
