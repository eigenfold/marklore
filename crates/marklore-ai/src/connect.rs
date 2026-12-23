//! Adding Marklore's MCP server to an assistant's own settings, so the owner
//! connects it with one button instead of pasting lines (Electron
//! `desktop/ai-connect.mjs`): Claude Code keeps its user-wide servers in
//! `.claude.json` (in CLAUDE_CONFIG_DIR, else the home folder), Codex in
//! `config.toml` (in CODEX_HOME, else ~/.codex). Each assistant is either not
//! connected, connected to this copy of Marklore, or connected to another one
//! (an older copy, or one moved or deleted since), which one button points at
//! this copy again.

use std::{
    fs, io,
    path::{Path, PathBuf},
    thread,
    time::Duration,
};

use marklore_core::{
    data_dir::{self, DATA_DIR_ENV, LEGACY_DATA_DIR_ENV},
    i18n::tf,
    paths::strip_verbatim_prefix,
};
use regex::Regex;
use serde_json::{Map, Value, json};

const NAME: &str = "marklore";

/// How an assistant starts the server: this exe with `--mcp`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Setup {
    pub command: String,
    pub args: Vec<String>,
    pub env: Vec<(String, String)>,
}

impl Setup {
    /// The server as an MCP client's JSON settings take it ("其他 AI 助手").
    pub fn json(&self) -> String {
        let env: Map<String, Value> = self
            .env
            .iter()
            .map(|(k, v)| (k.clone(), Value::String(v.clone())))
            .collect();
        serde_json::to_string_pretty(&json!({
            "mcpServers": { NAME: { "command": self.command, "args": self.args, "env": env } }
        }))
        .unwrap_or_default()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Claude,
    Codex,
}

impl Kind {
    pub const ALL: [Kind; 2] = [Kind::Claude, Kind::Codex];

    pub fn name(self) -> &'static str {
        match self {
            Kind::Claude => "Claude Code",
            Kind::Codex => "Codex",
        }
    }

    /// Whether a session's `client` (MCP clientInfo.name) is this assistant.
    pub fn client_matches(self, client: &str) -> bool {
        let client = client.to_ascii_lowercase();
        match self {
            Kind::Claude => {
                client.starts_with("claude-code")
                    && !client["claude-code".len()..]
                        .chars()
                        .next()
                        .is_some_and(|c| c.is_ascii_alphanumeric() || c == '_')
            }
            Kind::Codex => client.starts_with("codex"),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum State {
    None,
    Ok,
    /// Connected to another copy: its command, and whether that file is gone.
    Other { command: String, missing: bool },
    Unreadable,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Status {
    pub kind: Kind,
    pub file: PathBuf,
    pub installed: bool,
    pub state: State,
}

#[derive(Clone, Debug)]
pub struct Connections {
    setup: Setup,
    aliases: Vec<(String, Vec<String>)>,
    home: PathBuf,
    claude_dir: Option<PathBuf>,
    codex_dir: PathBuf,
    default_dir: Option<PathBuf>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum EntryDataDir {
    Unset,
    Absolute(PathBuf),
    Relative,
}

struct Entry {
    command: Option<String>,
    args: Vec<String>,
    data_dir: EntryDataDir,
}

impl Connections {
    pub fn new(
        setup: Setup,
        home: PathBuf,
        claude_config_dir: Option<PathBuf>,
        codex_home: Option<PathBuf>,
    ) -> Self {
        let codex_dir = codex_home.unwrap_or_else(|| home.join(".codex"));
        Self {
            setup,
            aliases: Vec::new(),
            home,
            claude_dir: claude_config_dir,
            codex_dir,
            default_dir: None,
        }
    }

    /// Adds an older command/args pair that still counts as connected to this
    /// copy during `status()`, without rewriting the assistant's config file.
    pub fn with_alias(mut self, command: String, args: Vec<String>) -> Self {
        self.aliases.push((command, args));
        self
    }

    /// From the environment (CLAUDE_CONFIG_DIR, CODEX_HOME, the home folder).
    pub fn from_env(setup: Setup) -> Option<Self> {
        let var = |name: &str| {
            std::env::var_os(name)
                .filter(|v| !v.is_empty())
                .map(PathBuf::from)
        };
        let home = var("USERPROFILE").or_else(|| var("HOME"))?;
        let mut connections = Self::new(setup, home, var("CLAUDE_CONFIG_DIR"), var("CODEX_HOME"));
        connections.default_dir = data_dir::default_data_dir_readonly();
        if let Some(active) = data_dir::active_root()
            && !connections
                .setup
                .env
                .iter()
                .any(|(key, value)| key == DATA_DIR_ENV && !value.trim().is_empty())
        {
            connections.setup.env.retain(|(key, _)| key != DATA_DIR_ENV);
            connections.setup.env.push((
                DATA_DIR_ENV.into(),
                strip_verbatim_prefix(&abs_env_path(&active).to_string_lossy()),
            ));
        }
        Some(connections)
    }

    fn effective_setup(&self) -> Setup {
        let mut setup = self.setup.clone();
        if let Some(dir) = self.default_dir.as_deref()
            && !setup
                .env
                .iter()
                .any(|(key, value)| key == DATA_DIR_ENV && !value.trim().is_empty())
        {
            setup.env.retain(|(key, _)| key != DATA_DIR_ENV);
            setup.env.push((
                DATA_DIR_ENV.into(),
                strip_verbatim_prefix(&abs_env_path(dir).to_string_lossy()),
            ));
        }
        setup
    }

    pub fn setup(&self) -> &Setup {
        &self.setup
    }

    pub fn file(&self, kind: Kind) -> PathBuf {
        match kind {
            Kind::Claude => self.claude_dir.as_ref().unwrap_or(&self.home).join(".claude.json"),
            Kind::Codex => self.codex_dir.join("config.toml"),
        }
    }

    fn installed(&self, kind: Kind) -> bool {
        match kind {
            Kind::Claude => match &self.claude_dir {
                Some(dir) => dir.exists() || dir.join(".claude.json").exists(),
                None => self.home.join(".claude").exists() || self.home.join(".claude.json").exists(),
            },
            Kind::Codex => self.codex_dir.exists(),
        }
    }

    /// Err: the file is there but cannot be read as settings.
    fn read(&self, kind: Kind) -> Result<(Option<String>, Option<Entry>), ()> {
        let text = match fs::read_to_string(self.file(kind)) {
            Ok(text) => Some(text),
            Err(e) if e.kind() == io::ErrorKind::NotFound => None,
            Err(_) => return Err(()),
        };
        let Some(text) = text else { return Ok((None, None)) };
        let entry = match kind {
            Kind::Claude => {
                let data: Value = serde_json::from_str(text.trim_start_matches('\u{feff}')).map_err(|_| ())?;
                if !data.is_object() {
                    return Err(());
                }
                data.get("mcpServers").and_then(|s| s.get(NAME)).filter(|e| e.is_object()).map(|e| Entry {
                    command: e["command"].as_str().map(str::to_owned),
                    data_dir: entry_dir(|key| e["env"].get(key).and_then(Value::as_str)),
                    args: e["args"]
                        .as_array()
                        .map(|a| a.iter().filter_map(|v| v.as_str().map(str::to_owned)).collect())
                        .unwrap_or_default(),
                })
            }
            Kind::Codex => {
                // Codex cannot start from a file that is not TOML; nor is it changed here.
                toml_entry(&text)?
            }
        };
        Ok((Some(text), entry))
    }

    pub fn status(&self, kind: Kind) -> Status {
        let file = self.file(kind);
        let installed = self.installed(kind);
        let state = match self.read(kind) {
            Err(()) => State::Unreadable,
            Ok((_, None)) => State::None,
            Ok((_, Some(entry))) => {
                let ours = entry_matches(&entry, &self.setup.command, &self.setup.args)
                    || self
                        .aliases
                        .iter()
                        .any(|(command, args)| entry_matches(&entry, command, args));
                let current = self
                    .setup
                    .env
                    .iter()
                    .find(|(key, value)| key == DATA_DIR_ENV && !value.trim().is_empty())
                    .map(|(_, value)| Path::new(value))
                    .or(self.default_dir.as_deref());
                let dir_matches = match &entry.data_dir {
                    EntryDataDir::Unset => same_dir(current, self.default_dir.as_deref()),
                    EntryDataDir::Absolute(dir) => same_dir(current, Some(dir.as_path())),
                    EntryDataDir::Relative => false,
                };
                if ours && dir_matches {
                    State::Ok
                } else {
                    let command = entry.command.unwrap_or_default();
                    let missing = !command.is_empty() && !Path::new(&command).exists();
                    State::Other { command, missing }
                }
            }
        };
        Status { kind, file, installed, state }
    }

    pub fn connect(&self, kind: Kind) -> io::Result<Status> {
        self.write(kind, true)?;
        Ok(self.status(kind))
    }

    pub fn disconnect(&self, kind: Kind) -> io::Result<Status> {
        self.write(kind, false)?;
        Ok(self.status(kind))
    }

    fn write(&self, kind: Kind, connect: bool) -> io::Result<()> {
        let (text, _) = self
            .read(kind)
            .map_err(|()| io::Error::other(tf!("读不了它的设置文件：{}", self.file(kind).display())))?;
        let setup = self.effective_setup();
        let next = match kind {
            Kind::Claude => {
                let mut data: Map<String, Value> = match &text {
                    Some(t) => match serde_json::from_str(t.trim_start_matches('\u{feff}')) {
                        Ok(Value::Object(map)) => map,
                        _ => return Err(io::Error::other("unreadable")),
                    },
                    None => Map::new(),
                };
                let mut servers = match data.get("mcpServers") {
                    Some(Value::Object(map)) => map.clone(),
                    _ => Map::new(),
                };
                if connect {
                    let env: Map<String, Value> = setup
                        .env
                        .iter()
                        .map(|(k, v)| (k.clone(), Value::String(v.clone())))
                        .collect();
                    servers.insert(
                        NAME.into(),
                        json!({ "type": "stdio", "command": setup.command, "args": setup.args, "env": env }),
                    );
                } else {
                    servers.remove(NAME);
                }
                data.insert("mcpServers".into(), Value::Object(servers));
                serde_json::to_string_pretty(&Value::Object(data)).map_err(io::Error::other)?
            }
            Kind::Codex => toml_with(text.as_deref().unwrap_or(""), connect.then_some(&setup)),
        };
        write_whole(&self.file(kind), &next)
    }
}

fn non_blank(val: Option<&str>) -> Option<&str> {
    val.filter(|s| !s.trim().is_empty())
}

fn abs_env_path(path: &Path) -> PathBuf {
    if path.is_absolute() || !data_dir::is_abs_env_path(path) {
        std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf())
    } else {
        path.to_path_buf()
    }
}

fn entry_dir<'a>(get: impl Fn(&str) -> Option<&'a str>) -> EntryDataDir {
    let Some(raw) = non_blank(get(DATA_DIR_ENV)).or_else(|| non_blank(get(LEGACY_DATA_DIR_ENV))) else {
        return EntryDataDir::Unset;
    };
    let path = PathBuf::from(raw);
    if data_dir::is_abs_env_path(&path) {
        EntryDataDir::Absolute(path)
    } else {
        EntryDataDir::Relative
    }
}

fn same_dir(a: Option<&Path>, b: Option<&Path>) -> bool {
    let (Some(a), Some(b)) = (a, b) else { return a == b };
    let plain = |path: &Path| {
        let path = path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
        strip_verbatim_prefix(&path.to_string_lossy())
    };
    a == b || same(&plain(a), &plain(b))
}

fn entry_matches(entry: &Entry, command: &str, args: &[String]) -> bool {
    entry.command.as_deref().is_some_and(|c| same(c, command))
        && entry.args.len() == args.len()
        && entry.args.iter().zip(args).all(|(a, b)| same(a, b))
}

fn same(a: &str, b: &str) -> bool {
    if a.is_empty() || b.is_empty() {
        return false;
    }
    if cfg!(windows) {
        let norm = |s: &str| s.replace('/', "\\").trim_end_matches('\\').to_lowercase();
        norm(a) == norm(b)
    } else {
        a.trim_end_matches('/') == b.trim_end_matches('/')
    }
}

/// Written whole under another name, then moved over the file.
fn write_whole(file: &Path, text: &str) -> io::Result<()> {
    if let Some(dir) = file.parent() {
        fs::create_dir_all(dir)?;
    }
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    let temp = PathBuf::from(format!("{}.{}.{stamp}.tmp", file.display(), std::process::id()));
    fs::write(&temp, text)?;
    let mut tries = 0;
    loop {
        match fs::rename(&temp, file) {
            Ok(()) => return Ok(()),
            Err(error) if tries >= 5 => {
                let _ = fs::remove_file(&temp);
                return Err(error);
            }
            Err(_) => {
                tries += 1;
                thread::sleep(Duration::from_millis(50 * tries));
            }
        }
    }
}

// ---- Codex: a [mcp_servers.marklore] table in TOML ----

fn head_re() -> Regex {
    Regex::new(r#"^\s*\[\s*mcp_servers\s*\.\s*(?:"marklore"|'marklore'|marklore)\s*(?:\.|\])"#).unwrap()
}

/// The lines of `[mcp_servers.marklore]` and its sub-tables, as [start, end).
fn toml_block(lines: &[&str]) -> Option<(usize, usize)> {
    let head = head_re();
    let Some(start) = lines.iter().position(|l| head.is_match(l)) else {
        // Written on one line instead: "marklore = { ... }" in [mcp_servers],
        // or "mcp_servers.marklore = { ... }" before any table.
        let name = r#"(?:"marklore"|'marklore'|marklore)"#;
        let inline = Regex::new(&format!(r"^\s*{name}\s*=\s*\{{.*\}}\s*(?:#.*)?$")).unwrap();
        let dotted = Regex::new(&format!(r"^\s*mcp_servers\s*\.\s*{name}\s*=\s*\{{.*\}}\s*(?:#.*)?$")).unwrap();
        let opened = Regex::new(r"^\s*\[\s*([^\]]*?)\s*\]").unwrap();
        let mut table = String::new();
        for (i, line) in lines.iter().enumerate() {
            if let Some(m) = opened.captures(line) {
                table = m[1].to_string();
            } else if (table.is_empty() && dotted.is_match(line)) || (table == "mcp_servers" && inline.is_match(line)) {
                return Some((i, i + 1));
            }
        }
        return None;
    };
    let table = Regex::new(r"^\s*\[").unwrap();
    let mut end = start + 1;
    while end < lines.len() && !(table.is_match(lines[end]) && !head.is_match(lines[end])) {
        end += 1;
    }
    // Blank lines and comments before the next table stay with it.
    let blank = Regex::new(r"^\s*(#.*)?$").unwrap();
    while end > start + 1 && blank.is_match(lines[end - 1]) {
        end -= 1;
    }
    Some((start, end))
}

fn toml_entry(text: &str) -> Result<Option<Entry>, ()> {
    let data = text.trim_start_matches('\u{feff}').parse::<toml::Table>().map_err(|_| ())?;
    let entry = data.get("mcp_servers").and_then(|servers| servers.get(NAME));
    Ok(entry.map(|e| Entry {
        command: e.get("command").and_then(toml::Value::as_str).map(str::to_owned),
        args: e.get("args")
            .and_then(toml::Value::as_array)
            .map(|a| a.iter().filter_map(|v| v.as_str().map(str::to_owned)).collect())
            .unwrap_or_default(),
        data_dir: entry_dir(|key| e.get("env")?.get(key)?.as_str()),
    }))
}

/// JSON strings are TOML basic strings.
fn toml(s: &str) -> String {
    serde_json::to_string(s).unwrap_or_default()
}

fn toml_with(text: &str, setup: Option<&Setup>) -> String {
    // With the file's own line ends.
    let out = toml_lines(text, setup);
    if text.contains("\r\n") { out.replace('\n', "\r\n") } else { out }
}

fn toml_lines(text: &str, setup: Option<&Setup>) -> String {
    let mut lines: Vec<String> = if text.is_empty() {
        Vec::new()
    } else {
        text.split('\n').map(|l| l.strip_suffix('\r').unwrap_or(l).to_string()).collect()
    };
    let block = {
        let refs: Vec<&str> = lines.iter().map(String::as_str).collect();
        toml_block(&refs)
    };
    if let Some((start, end)) = block {
        lines.drain(start..end);
        // One blank line where the table stood, not the two around it.
        if start > 0
            && lines[start - 1].trim().is_empty()
            && lines.get(start).is_some_and(|l| l.trim().is_empty())
        {
            lines.remove(start);
        }
    }
    while lines.last().is_some_and(|l| l.trim().is_empty()) {
        lines.pop();
    }
    // Nor a blank line left at the top where the entry was the first thing.
    if block.is_some_and(|(start, _)| start == 0) {
        while lines.first().is_some_and(|l| l.trim().is_empty()) {
            lines.remove(0);
        }
    }
    let Some(setup) = setup else {
        return if lines.is_empty() { String::new() } else { lines.join("\n") + "\n" };
    };
    let env = setup
        .env
        .iter()
        .map(|(k, v)| format!("{k} = {}", toml(v)))
        .collect::<Vec<_>>()
        .join(", ");
    let table = [
        format!("[mcp_servers.{NAME}]"),
        format!("command = {}", toml(&setup.command)),
        format!("args = [{}]", setup.args.iter().map(|a| toml(a)).collect::<Vec<_>>().join(", ")),
        format!("env = {{ {env} }}"),
    ];
    if !lines.is_empty() {
        lines.push(String::new());
    }
    lines.extend(table);
    lines.push(String::new());
    lines.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn setup() -> Setup {
        Setup {
            command: r"C:\Apps\Marklore\marklore-gate.exe".into(),
            args: vec!["--mcp".into()],
            env: vec![],
        }
    }

    fn fixture() -> (tempfile::TempDir, Connections) {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        fs::create_dir_all(&home).unwrap();
        let c = Connections::new(setup(), home, None, None);
        (tmp, c)
    }

    #[test]
    fn the_same_command_must_use_the_current_data_folder() {
        let (tmp, mut c) = fixture();
        let current = tmp.path().join("current");
        let other = tmp.path().join("other");
        fs::create_dir(&current).unwrap();
        fs::create_dir(&other).unwrap();
        c.default_dir = Some(current.clone());
        let expected_current = strip_verbatim_prefix(&abs_env_path(&current).to_string_lossy());
        let mut pinned = c.clone();
        pinned.setup.env.push((DATA_DIR_ENV.into(), other.to_string_lossy().into_owned()));
        for kind in Kind::ALL {
            assert_eq!(c.connect(kind).unwrap().state, State::Ok);
            let written = fs::read_to_string(c.file(kind)).unwrap();
            let written_dir = match kind {
                Kind::Claude => {
                    let v: Value = serde_json::from_str(&written).unwrap();
                    v["mcpServers"][NAME]["env"][DATA_DIR_ENV].as_str().unwrap().to_owned()
                }
                Kind::Codex => {
                    let t: toml::Table = written.parse().unwrap();
                    t["mcp_servers"][NAME]["env"][DATA_DIR_ENV].as_str().unwrap().to_owned()
                }
            };
            assert_eq!(written_dir, expected_current);
            assert!(matches!(pinned.status(kind).state, State::Other { .. }));
            assert_eq!(fs::read_to_string(c.file(kind)).unwrap(), written);

            let mut same = c.clone();
            same.setup.env.push((DATA_DIR_ENV.into(), current.to_string_lossy().into_owned()));
            assert_eq!(same.status(kind).state, State::Ok);
            assert_eq!(same.connect(kind).unwrap().state, State::Ok);
            assert_eq!(c.status(kind).state, State::Ok);
            assert_eq!(pinned.connect(kind).unwrap().state, State::Ok);
            assert!(matches!(c.status(kind).state, State::Other { .. }));
            assert!(matches!(same.status(kind).state, State::Other { .. }));

            // Existing entries without the env var stay connected only for the default folder.
            let without_env = match kind {
                Kind::Claude => serde_json::to_string_pretty(&json!({
                    "mcpServers": { NAME: { "type": "stdio", "command": c.setup.command, "args": c.setup.args, "env": {} } }
                })).unwrap(),
                Kind::Codex => format!(
                    "[mcp_servers.{NAME}]\ncommand = {}\nargs = [\"--mcp\"]\nenv = {{  }}\n",
                    toml(&c.setup.command)
                ),
            };
            fs::write(c.file(kind), &without_env).unwrap();
            assert_eq!(c.status(kind).state, State::Ok);
            assert_eq!(fs::read_to_string(c.file(kind)).unwrap(), without_env);
            assert!(matches!(pinned.status(kind).state, State::Other { .. }));
        }
    }

    #[test]
    fn relative_data_dir_needs_reconnect_in_json_and_toml() {
        let (_tmp, mut c) = fixture();
        let cwd = std::env::current_dir().unwrap();
        let abs_cwd = strip_verbatim_prefix(&abs_env_path(&cwd).to_string_lossy());
        c.default_dir = Some(cwd);

        let write_env = |kind: Kind, pairs: &[(&str, &str)]| {
            let text = match kind {
                Kind::Claude => {
                    let env: Map<String, Value> = pairs
                        .iter()
                        .map(|(k, v)| ((*k).into(), Value::String((*v).into())))
                        .collect();
                    serde_json::to_string_pretty(&json!({
                        "mcpServers": { NAME: { "type": "stdio", "command": c.setup.command, "args": c.setup.args, "env": env } }
                    }))
                    .unwrap()
                }
                Kind::Codex => {
                    let env = pairs
                        .iter()
                        .map(|(k, v)| format!("{k} = {}", toml(v)))
                        .collect::<Vec<_>>()
                        .join(", ");
                    format!(
                        "[mcp_servers.{NAME}]\ncommand = {}\nargs = [\"--mcp\"]\nenv = {{ {env} }}\n",
                        toml(&c.setup.command)
                    )
                }
            };
            fs::write(c.file(kind), &text).unwrap();
            text
        };

        for kind in Kind::ALL {
            if let Some(parent) = c.file(kind).parent() {
                fs::create_dir_all(parent).unwrap();
            }
            for env in [
                &[(DATA_DIR_ENV, ".")][..],
                &[(DATA_DIR_ENV, "relative/data")][..],
                &[(LEGACY_DATA_DIR_ENV, ".")][..],
                &[(DATA_DIR_ENV, "  "), (LEGACY_DATA_DIR_ENV, ".")][..],
                &[(DATA_DIR_ENV, "."), (LEGACY_DATA_DIR_ENV, abs_cwd.as_str())][..],
            ] {
                let raw = write_env(kind, env);
                assert!(
                    matches!(c.status(kind).state, State::Other { .. }),
                    "expected Other for {kind:?} env {env:?}"
                );
                assert_eq!(fs::read_to_string(c.file(kind)).unwrap(), raw);
            }

            // Absolute MARKLORE_DATA_DIR overrides a relative legacy FOLIO_DATA_DIR.
            write_env(kind, &[(DATA_DIR_ENV, abs_cwd.as_str()), (LEGACY_DATA_DIR_ENV, ".")]);
            assert_eq!(c.status(kind).state, State::Ok);

            // Reconnecting replaces a relative entry with the absolute path.
            write_env(kind, &[(DATA_DIR_ENV, ".")]);
            assert!(matches!(c.status(kind).state, State::Other { .. }));
            assert_eq!(c.connect(kind).unwrap().state, State::Ok);
            let updated = fs::read_to_string(c.file(kind)).unwrap();
            let written_dir = match kind {
                Kind::Claude => {
                    let v: Value = serde_json::from_str(&updated).unwrap();
                    v["mcpServers"][NAME]["env"][DATA_DIR_ENV].as_str().unwrap().to_owned()
                }
                Kind::Codex => {
                    let t: toml::Table = updated.parse().unwrap();
                    t["mcp_servers"][NAME]["env"][DATA_DIR_ENV].as_str().unwrap().to_owned()
                }
            };
            assert_eq!(written_dir, abs_cwd);
        }
    }

    #[test]
    fn moving_app_or_switching_portable_folder_renews_written_path() {
        let (tmp, mut c) = fixture();
        let default_dir = tmp.path().join("appdata");
        let portable_dir = tmp.path().join("portable");
        fs::create_dir(&default_dir).unwrap();
        fs::create_dir(&portable_dir).unwrap();
        c.default_dir = Some(default_dir.clone());

        let moved_cmd = tmp.path().join("moved").join("marklore-mcp.exe");
        let mut portable = c.clone();
        portable.setup.env.push((DATA_DIR_ENV.into(), portable_dir.to_string_lossy().into_owned()));
        let mut moved = c.clone();
        moved.setup.command = moved_cmd.to_string_lossy().into_owned();
        moved.setup.args = Vec::new();
        moved.setup.env.push((DATA_DIR_ENV.into(), portable_dir.to_string_lossy().into_owned()));

        let read_entry = |kind: Kind, path: &Path| {
            let text = fs::read_to_string(path).unwrap();
            match kind {
                Kind::Claude => {
                    let v: Value = serde_json::from_str(&text).unwrap();
                    let e = &v["mcpServers"][NAME];
                    (
                        e["command"].as_str().unwrap().to_owned(),
                        e["env"][DATA_DIR_ENV].as_str().unwrap().to_owned(),
                    )
                }
                Kind::Codex => {
                    let t: toml::Table = text.parse().unwrap();
                    let e = &t["mcp_servers"][NAME];
                    (
                        e["command"].as_str().unwrap().to_owned(),
                        e["env"][DATA_DIR_ENV].as_str().unwrap().to_owned(),
                    )
                }
            }
        };

        let expected_default = strip_verbatim_prefix(&abs_env_path(&default_dir).to_string_lossy());
        let expected_portable = strip_verbatim_prefix(&abs_env_path(&portable_dir).to_string_lossy());
        for kind in Kind::ALL {
            assert_eq!(c.connect(kind).unwrap().state, State::Ok);
            assert_eq!(read_entry(kind, &c.file(kind)).1, expected_default);

            assert!(matches!(portable.status(kind).state, State::Other { .. }));
            assert_eq!(portable.connect(kind).unwrap().state, State::Ok);
            assert_eq!(read_entry(kind, &c.file(kind)).1, expected_portable);

            assert!(matches!(moved.status(kind).state, State::Other { .. }));
            assert_eq!(moved.connect(kind).unwrap().state, State::Ok);
            assert_eq!(
                read_entry(kind, &c.file(kind)),
                (moved.setup.command.clone(), expected_portable.clone())
            );
        }
    }

    #[test]
    fn claude_connect_keeps_other_settings_and_servers() {
        let (_tmp, c) = fixture();
        let file = c.file(Kind::Claude);
        assert_eq!(c.status(Kind::Claude).state, State::None);
        assert!(!c.status(Kind::Claude).installed);
        fs::write(&file, r#"{"numStartups": 3, "mcpServers": {"other": {"command": "x"}}, "z": [1]}"#).unwrap();
        assert!(c.status(Kind::Claude).installed);
        assert_eq!(c.connect(Kind::Claude).unwrap().state, State::Ok);
        let data: Value = serde_json::from_str(&fs::read_to_string(&file).unwrap()).unwrap();
        assert_eq!(data["numStartups"], 3);
        assert_eq!(data["z"], json!([1]));
        assert_eq!(data["mcpServers"]["other"]["command"], "x");
        assert_eq!(data["mcpServers"]["marklore"]["type"], "stdio");
        assert_eq!(data["mcpServers"]["marklore"]["args"], json!(["--mcp"]));
        // Key order kept: the new server goes after the others.
        let keys: Vec<_> = data.as_object().unwrap().keys().cloned().collect();
        assert_eq!(keys, ["numStartups", "mcpServers", "z"]);
        assert_eq!(c.disconnect(Kind::Claude).unwrap().state, State::None);
        let data: Value = serde_json::from_str(&fs::read_to_string(&file).unwrap()).unwrap();
        assert!(data["mcpServers"].get("marklore").is_none());
        assert_eq!(data["mcpServers"]["other"]["command"], "x");
    }

    #[test]
    fn claude_other_copy_and_unreadable() {
        let (tmp, c) = fixture();
        let file = c.file(Kind::Claude);
        let gone = tmp.path().join("old").join("marklore-gate.exe");
        fs::write(
            &file,
            serde_json::to_string(&json!({"mcpServers": {"marklore": {"command": gone, "args": ["--mcp"]}}})).unwrap(),
        )
        .unwrap();
        match c.status(Kind::Claude).state {
            State::Other { command, missing } => {
                assert_eq!(command, gone.to_string_lossy());
                assert!(missing);
            }
            other => panic!("{other:?}"),
        }
        // Case and slashes do not make another copy on Windows.
        if cfg!(windows) {
            let mut s = setup();
            s.command = s.command.to_uppercase().replace('\\', "/");
            let c2 = Connections::new(s, c.home.clone(), None, None);
            c2.connect(Kind::Claude).unwrap();
            assert_eq!(c.status(Kind::Claude).state, State::Ok);
        }
        fs::write(&file, "{ not json").unwrap();
        assert_eq!(c.status(Kind::Claude).state, State::Unreadable);
        assert!(c.connect(Kind::Claude).is_err());
        assert_eq!(fs::read_to_string(&file).unwrap(), "{ not json");
    }

    #[test]
    fn claude_config_dir_wins() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("cfg");
        let c = Connections::new(setup(), tmp.path().join("home"), Some(dir.clone()), None);
        assert_eq!(c.file(Kind::Claude), dir.join(".claude.json"));
        c.connect(Kind::Claude).unwrap();
        assert!(dir.join(".claude.json").exists());
        assert!(!tmp.path().join("home").join(".claude.json").exists());
    }

    #[test]
    fn codex_table_added_replaced_and_removed() {
        let (_tmp, c) = fixture();
        let file = c.file(Kind::Codex);
        assert!(!c.status(Kind::Codex).installed);
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        let before = "model = \"o3\"\r\n\r\n[mcp_servers.other]\r\ncommand = \"x\"\r\n\r\n# tail\r\n[profiles.a]\r\nk = 1\r\n";
        fs::write(&file, before).unwrap();
        assert!(c.status(Kind::Codex).installed);
        assert_eq!(c.connect(Kind::Codex).unwrap().state, State::Ok);
        let text = fs::read_to_string(&file).unwrap();
        assert!(text.contains("\r\n"));
        assert!(!text.replace("\r\n", "").contains('\n'));
        assert!(text.ends_with(
            "k = 1\r\n\r\n[mcp_servers.marklore]\r\ncommand = \"C:\\\\Apps\\\\Marklore\\\\marklore-gate.exe\"\r\nargs = [\"--mcp\"]\r\nenv = {  }\r\n"
        ));
        // Connecting again replaces the table instead of adding another.
        c.connect(Kind::Codex).unwrap();
        assert_eq!(fs::read_to_string(&file).unwrap().matches("[mcp_servers.marklore]").count(), 1);
        assert_eq!(c.disconnect(Kind::Codex).unwrap().state, State::None);
        assert_eq!(fs::read_to_string(&file).unwrap(), before);
    }

    #[test]
    fn codex_malformed_toml_is_unreadable_and_kept() {
        let (_tmp, c) = fixture();
        let file = c.file(Kind::Codex);
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        let broken = "model = [\n";
        fs::write(&file, broken).unwrap();
        assert_eq!(c.status(Kind::Codex).state, State::Unreadable);
        assert!(c.connect(Kind::Codex).is_err());
        assert!(c.disconnect(Kind::Codex).is_err());
        assert_eq!(fs::read_to_string(&file).unwrap(), broken);
    }

    #[test]
    fn codex_entry_in_the_middle_and_inline_forms() {
        let text = "a = 1\n\n[mcp_servers.marklore]\ncommand = 'C:\\old\\m.exe'\nargs = [\"--mcp\"]\n\n[mcp_servers.marklore.env]\nX = \"1\"\n\n# keep\n[b]\nc = 2\n";
        let e = toml_entry(text).unwrap().unwrap();
        assert_eq!(e.command.as_deref(), Some("C:\\old\\m.exe"));
        assert_eq!(e.args, ["--mcp"]);
        assert_eq!(toml_lines(text, None), "a = 1\n\n# keep\n[b]\nc = 2\n");

        let inline = "[mcp_servers]\nmarklore = { command = \"m.exe\", args = [\"--mcp\"] }\nother = { command = \"o\" }\n";
        let e = toml_entry(inline).unwrap().unwrap();
        assert_eq!(e.command.as_deref(), Some("m.exe"));
        assert_eq!(toml_lines(inline, None), "[mcp_servers]\nother = { command = \"o\" }\n");

        let dotted = "mcp_servers.marklore = { command = \"m.exe\", args = [] }\n[x]\n";
        assert_eq!(toml_entry(dotted).unwrap().unwrap().command.as_deref(), Some("m.exe"));
        assert_eq!(toml_lines(dotted, None), "[x]\n");
        assert!(toml_entry("[mcp_servers.marklorex]\ncommand = \"m\"\n").unwrap().is_none());
    }

    #[test]
    fn client_names() {
        assert!(Kind::Claude.client_matches("claude-code"));
        assert!(Kind::Claude.client_matches("Claude-Code 2.1"));
        assert!(!Kind::Claude.client_matches("claude-codex"));
        assert!(Kind::Codex.client_matches("codex-mcp-client"));
        assert!(!Kind::Codex.client_matches("claude-code"));
    }

    #[test]
    fn setup_json_for_other_assistants() {
        let v: Value = serde_json::from_str(&setup().json()).unwrap();
        assert_eq!(v["mcpServers"]["marklore"]["args"], json!(["--mcp"]));
        assert_eq!(v["mcpServers"]["marklore"]["env"], json!({}));

        let no_args = Setup {
            command: r"C:\Apps\Marklore\marklore-mcp.exe".into(),
            args: Vec::new(),
            env: Vec::new(),
        };
        let v2: Value = serde_json::from_str(&no_args.json()).unwrap();
        assert_eq!(v2["mcpServers"]["marklore"]["command"], r"C:\Apps\Marklore\marklore-mcp.exe");
        assert_eq!(v2["mcpServers"]["marklore"]["args"], json!([]));
        assert_eq!(v2["mcpServers"]["marklore"]["env"], json!({}));
    }

    #[test]
    fn recognizes_old_and_new_commands_across_all_formats_without_rewriting() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        fs::create_dir_all(&home).unwrap();
        let old_cmd = r"C:\Apps\Marklore\Marklore.exe";
        let new_cmd = r"C:\Apps\Marklore\marklore-mcp.exe";
        let other_cmd = r"C:\Other\Marklore.exe";
        let c = Connections::new(
            Setup {
                command: new_cmd.into(),
                args: Vec::new(),
                env: Vec::new(),
            },
            home,
            None,
            None,
        )
        .with_alias(old_cmd.into(), vec!["--mcp".into()]);

        // Claude .claude.json: old, new (empty args), new (omitted args), and negative cases.
        let claude_file = c.file(Kind::Claude);
        for ok_json in [
            json!({"other": 1, "mcpServers": {"keep": {"command": "k"}, "marklore": {"type": "stdio", "command": old_cmd, "args": ["--mcp"], "env": {}}}}),
            json!({"other": 1, "mcpServers": {"keep": {"command": "k"}, "marklore": {"type": "stdio", "command": new_cmd, "args": [], "env": {}}}}),
            json!({"other": 1, "mcpServers": {"keep": {"command": "k"}, "marklore": {"command": new_cmd}}}),
        ] {
            let raw = serde_json::to_string_pretty(&ok_json).unwrap();
            fs::write(&claude_file, &raw).unwrap();
            assert_eq!(c.status(Kind::Claude).state, State::Ok, "{raw}");
            assert_eq!(fs::read_to_string(&claude_file).unwrap(), raw, "status must not rewrite");
        }
        for bad_json in [
            json!({"mcpServers": {"marklore": {"command": new_cmd, "args": ["--mcp"]}}}),
            json!({"mcpServers": {"marklore": {"command": old_cmd, "args": []}}}),
            json!({"mcpServers": {"marklore": {"command": old_cmd, "args": ["--mcp", "--extra"]}}}),
            json!({"mcpServers": {"marklore": {"command": other_cmd, "args": ["--mcp"]}}}),
        ] {
            let raw = serde_json::to_string(&bad_json).unwrap();
            fs::write(&claude_file, &raw).unwrap();
            assert!(
                matches!(c.status(Kind::Claude).state, State::Other { .. }),
                "expected Other for {raw}"
            );
            assert_eq!(fs::read_to_string(&claude_file).unwrap(), raw);
        }
        // Renewing via connect() upgrades old command to marklore-mcp.exe with [] args and keeps sibling keys.
        let before_claude = serde_json::to_string_pretty(&json!({
            "numStartups": 7,
            "mcpServers": {
                "other": {"command": "x"},
                "marklore": {"type": "stdio", "command": old_cmd, "args": ["--mcp"], "env": {}}
            }
        }))
        .unwrap();
        fs::write(&claude_file, &before_claude).unwrap();
        assert_eq!(c.status(Kind::Claude).state, State::Ok);
        assert_eq!(fs::read_to_string(&claude_file).unwrap(), before_claude);
        assert_eq!(c.connect(Kind::Claude).unwrap().state, State::Ok);
        let after: Value = serde_json::from_str(&fs::read_to_string(&claude_file).unwrap()).unwrap();
        assert_eq!(after["numStartups"], 7);
        assert_eq!(after["mcpServers"]["other"]["command"], "x");
        assert_eq!(after["mcpServers"]["marklore"]["command"], new_cmd);
        assert_eq!(after["mcpServers"]["marklore"]["args"], json!([]));

        // Codex config.toml: table, inline table, and dotted forms.
        let codex_file = c.file(Kind::Codex);
        fs::create_dir_all(codex_file.parent().unwrap()).unwrap();
        let codex_cases = [
            "model = \"o3\"\r\n\r\n[mcp_servers.marklore]\r\ncommand = \"C:\\\\Apps\\\\Marklore\\\\Marklore.exe\"\r\nargs = [\"--mcp\"]\r\nenv = {  }\r\n",
            "model = \"o3\"\n\n[mcp_servers.marklore]\ncommand = \"C:\\\\Apps\\\\Marklore\\\\marklore-mcp.exe\"\nargs = []\nenv = {  }\n",
            "model = \"o3\"\n\n[mcp_servers.marklore]\ncommand = \"C:\\\\Apps\\\\Marklore\\\\marklore-mcp.exe\"\n",
            "[mcp_servers]\nmarklore = { command = \"C:\\\\Apps\\\\Marklore\\\\Marklore.exe\", args = [\"--mcp\"] }\nother = { command = \"o\" }\n",
            "[mcp_servers]\nmarklore = { command = \"C:\\\\Apps\\\\Marklore\\\\marklore-mcp.exe\", args = [] }\nother = { command = \"o\" }\n",
            "mcp_servers.marklore = { command = \"C:\\\\Apps\\\\Marklore\\\\Marklore.exe\", args = [\"--mcp\"] }\n[x]\nk = 1\n",
            "mcp_servers.marklore = { command = \"C:\\\\Apps\\\\Marklore\\\\marklore-mcp.exe\" }\n[x]\nk = 1\n",
        ];
        for raw in codex_cases {
            fs::write(&codex_file, raw).unwrap();
            assert_eq!(c.status(Kind::Codex).state, State::Ok, "{raw}");
            assert_eq!(fs::read_to_string(&codex_file).unwrap(), raw, "status must not rewrite");
        }
        for bad in [
            "[mcp_servers.marklore]\ncommand = \"C:\\\\Apps\\\\Marklore\\\\marklore-mcp.exe\"\nargs = [\"--mcp\"]\n",
            "[mcp_servers.marklore]\ncommand = \"C:\\\\Apps\\\\Marklore\\\\Marklore.exe\"\nargs = []\n",
            "[mcp_servers.marklore]\ncommand = \"C:\\\\Other\\\\Marklore.exe\"\nargs = [\"--mcp\"]\n",
            "mcp_servers.marklore = { command = \"C:\\\\Apps\\\\Marklore\\\\Marklore.exe\", args = [\"--mcp\", \"--x\"] }\n",
        ] {
            fs::write(&codex_file, bad).unwrap();
            assert!(
                matches!(c.status(Kind::Codex).state, State::Other { .. }),
                "expected Other for {bad}"
            );
            assert_eq!(fs::read_to_string(&codex_file).unwrap(), bad);
        }
        // Renewing Codex table upgrades to marklore-mcp.exe + [] while preserving comments, siblings, and CRLF.
        let before_codex = "model = \"o3\"\r\n\r\n# keep comment\r\n[mcp_servers.other]\r\ncommand = \"x\"\r\n\r\n[mcp_servers.marklore]\r\ncommand = \"C:\\\\Apps\\\\Marklore\\\\Marklore.exe\"\r\nargs = [\"--mcp\"]\r\nenv = {  }\r\n";
        fs::write(&codex_file, before_codex).unwrap();
        assert_eq!(c.status(Kind::Codex).state, State::Ok);
        assert_eq!(fs::read_to_string(&codex_file).unwrap(), before_codex);
        assert_eq!(c.connect(Kind::Codex).unwrap().state, State::Ok);
        let after_codex = fs::read_to_string(&codex_file).unwrap();
        assert!(after_codex.contains("\r\n"));
        assert!(!after_codex.replace("\r\n", "").contains('\n'));
        assert!(after_codex.contains("# keep comment\r\n"));
        assert!(after_codex.contains("[mcp_servers.other]\r\ncommand = \"x\""));
        assert!(after_codex.contains(
            "[mcp_servers.marklore]\r\ncommand = \"C:\\\\Apps\\\\Marklore\\\\marklore-mcp.exe\"\r\nargs = []\r\nenv = {  }\r\n"
        ));
    }
}
