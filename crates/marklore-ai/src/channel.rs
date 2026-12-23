//! Claude Code's proposal-review channel and the sessions shared by all clients.

use std::{
    collections::HashSet,
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering::Relaxed},
    },
    time::{Duration, Instant},
};

use notify::{Event, EventKind, RecommendedWatcher, RecursiveMode, Watcher};
use serde_json::{Value, json};

use crate::{
    store::{Result, Store, is_lapsed, new_id, now, string, timestamp},
    tools::cap,
};

const HEARTBEAT: Duration = Duration::from_secs(60);
const WATCH_INTERVAL: Duration = Duration::from_millis(150);
pub(crate) const INSTRUCTIONS: &str = r#"When Claude Code listens to this server, Marklore also tells you, as <channel source="marklore" event="proposal"> messages, when the owner finished reviewing one of your proposals: which edits were taken, and the owner's reasons. Act on them as on a message from the owner."#;

pub(crate) fn pushes(client: &str) -> bool {
    const NAME: &str = "claude-code";
    client
        .get(..NAME.len())
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case(NAME))
        && !client
            .as_bytes()
            .get(NAME.len())
            .is_some_and(|b| b.is_ascii_alphanumeric() || *b == b'_')
}

fn event(p: &Value) -> Value {
    let quoted = |s, len| serde_json::to_string(&cap(s, len)).expect("string is serializable");
    let head = format!(
        "The owner finished reviewing your proposal {} on {} ({}):",
        string(&p["id"]),
        string(&p["note"]),
        quoted(string(&p["summary"]), 120),
    );
    let status = string(&p["status"]);
    let mut lines = Vec::new();
    if status == "failed" {
        let error = string(&p["error"]);
        let detail = if error.is_empty() {
            ".".into()
        } else {
            format!(": {error}")
        };
        lines.push(format!("{head} it could not be applied{detail}"));
    } else if p["kind"] == "note" {
        let how = if status == "accepted" {
            "created"
        } else {
            "rejected"
        };
        lines.push(format!("{head} the new note was {how}."));
    } else {
        let results = if let Some(results) = p["results"].as_array() {
            results.iter().map(string).collect::<Vec<_>>()
        } else {
            vec![status; p["edits"].as_array().map_or(0, Vec::len)]
        };
        let indexes = |status| {
            results
                .iter()
                .enumerate()
                .filter(|(_, r)| **r == status)
                .map(|(i, _)| (i + 1).to_string())
                .collect::<Vec<_>>()
                .join(", ")
        };
        let accepted = indexes("accepted");
        let rejected = indexes("rejected");
        let accepted = if accepted.is_empty() {
            "no edit accepted".into()
        } else {
            format!("accepted edit {accepted}")
        };
        let rejected = if rejected.is_empty() {
            String::new()
        } else {
            format!("; rejected edit {rejected}")
        };
        lines.push(format!("{head} {accepted}{rejected}."));
        if let Some(reasons) = p["reasons"].as_array() {
            for (i, reason) in reasons
                .iter()
                .map(string)
                .enumerate()
                .filter(|(_, reason)| !reason.is_empty())
            {
                lines.push(format!(
                    "Why edit {} was rejected: {}",
                    i + 1,
                    quoted(reason, 300)
                ));
            }
        }
        if status == "accepted" {
            lines.push(if p["saved"] == false {
                "The accepted edits are in the owner's unsaved draft, not on disk yet.".into()
            } else {
                "The accepted edits are saved.".into()
            });
        }
    }
    let owner_note = string(&p["ownerNote"]);
    if !owner_note.is_empty() {
        lines.push(format!("The owner's note: {}", quoted(owner_note, 300)));
    }
    json!({
        "jsonrpc": "2.0",
        "method": "notifications/claude/channel",
        "params": {
            "content": lines.join("\n"),
            "meta": { "event": "proposal", "proposal_id": p["id"], "status": p["status"] },
        },
    })
}

pub(crate) struct Session {
    store: Store,
    pub id: String,
    client: String,
    cwd: PathBuf,
    started: i64,
    active: i64,
    push: bool,
    heartbeat: Option<Instant>,
    changed: Arc<AtomicBool>,
    watcher: Option<RecommendedWatcher>,
    told: HashSet<String>,
}

impl Session {
    pub fn new(store: Store, client: String) -> Result<Self> {
        let started = now();
        Ok(Self {
            store,
            id: new_id(started)?,
            push: pushes(&client),
            client,
            cwd: std::env::current_dir()?,
            started,
            active: started,
            heartbeat: None,
            changed: Arc::new(AtomicBool::new(false)),
            watcher: None,
            told: HashSet::new(),
        })
    }

    fn beat(&mut self) -> bool {
        if !self.store.root_available() {
            self.watcher = None;
            self.heartbeat = None;
            return false;
        }
        let _ = self.store.write_session(
            &self.id,
            &json!({
                "id": self.id, "client": self.client, "cwd": self.cwd,
                "folder": self.cwd.file_name().unwrap_or_default().to_string_lossy(),
                "pid": std::process::id(), "push": self.push, "started": timestamp(self.started),
                "active": timestamp(self.active), "alive": timestamp(now()),
            }),
        );
        true
    }

    pub fn start(&mut self) {
        if self.heartbeat.is_some() {
            return;
        }
        if !self.beat() {
            return;
        }
        self.heartbeat = Some(Instant::now() + HEARTBEAT);
        if self.push {
            self.watcher = self.watch().ok();
            self.changed.store(true, Relaxed);
        }
    }

    fn watch(&self) -> Result<RecommendedWatcher> {
        let folder = self.store.proposals_folder();
        self.store.ensure_dir(&folder)?;
        let changed = Arc::clone(&self.changed);
        let mut watcher = notify::recommended_watcher(move |event: notify::Result<Event>| {
            if let Ok(event) = event
                && !matches!(event.kind, EventKind::Access(_))
                && (event.paths.is_empty()
                    || event
                        .paths
                        .iter()
                        .any(|path| path.extension().is_some_and(|ext| ext == "json")))
            {
                changed.store(true, Relaxed);
            }
        })?;
        watcher.watch(&folder, RecursiveMode::NonRecursive)?;
        Ok(watcher)
    }

    pub fn touch(&mut self) {
        self.active = now();
        if !self.beat() {
            return;
        }
        if self.push {
            self.changed.store(true, Relaxed);
        }
    }

    pub fn wait(&self) -> Option<Duration> {
        self.heartbeat.map(|next| {
            let until = next.saturating_duration_since(Instant::now());
            if self.watcher.is_some() {
                until.min(WATCH_INTERVAL)
            } else {
                until
            }
        })
    }

    #[cfg(test)]
    pub fn watching(&self) -> bool {
        self.watcher.is_some()
    }

    pub fn poll(&mut self) -> Vec<Value> {
        if !self.store.root_available() {
            self.watcher = None;
            self.heartbeat = None;
            return Vec::new();
        }
        let instant = Instant::now();
        if self.heartbeat.is_some_and(|next| instant >= next) {
            if !self.beat() {
                return Vec::new();
            }
            self.heartbeat = Some(instant + HEARTBEAT);
        }
        if !self.push || !self.changed.swap(false, Relaxed) {
            return Vec::new();
        }
        let at = now();
        let Ok(proposals) = self.store.list_proposals(at) else {
            return Vec::new();
        };
        proposals
            .into_iter()
            .filter(|p| {
                p["session"] == self.id
                    && !matches!(string(&p["status"]), "pending" | "withdrawn")
                    && !is_lapsed(p, at)
                    && self.told.insert(string(&p["id"]).to_owned())
            })
            .map(|p| event(&p))
            .collect()
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        self.watcher = None;
        if self.store.root_available() {
            let _ = self.store.remove_session(&self.id);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clauses_reasons_and_status_match_electron() {
        let p = json!({
            "id": "abcdefgh-ababab", "status": "accepted", "kind": "edit", "note": "Notes/Plan.md",
            "summary": "Earlier deadline", "results": ["accepted","rejected"], "saved": false,
            "reasons": [null, "Keep \"Friday\"."], "ownerNote": "Thanks.",
            "edits": [{"old_text":"private text"}],
        });
        let output = event(&p);
        assert_eq!(output["method"], "notifications/claude/channel");
        assert_eq!(
            output["params"]["meta"],
            json!({"event":"proposal","proposal_id":"abcdefgh-ababab","status":"accepted"})
        );
        assert_eq!(
            output["params"]["content"],
            concat!(
                "The owner finished reviewing your proposal abcdefgh-ababab on Notes/Plan.md (\"Earlier deadline\"): accepted edit 1; rejected edit 2.\n",
                "Why edit 2 was rejected: \"Keep \\\"Friday\\\".\"\n",
                "The accepted edits are in the owner's unsaved draft, not on disk yet.\n",
                "The owner's note: \"Thanks.\"",
            )
        );
        assert!(!output.to_string().contains("private text"));
        let p = json!({"id":"abcdefgh-ababab","status":"failed","note":"Notes/S.md","summary":"Edit","error":"The note moved."});
        assert!(
            event(&p)["params"]["content"]
                .as_str()
                .unwrap()
                .ends_with("it could not be applied: The note moved.")
        );
        let p = json!({"id":"abcdefgh-ababab","kind":"note","status":"accepted","note":"Notes/S.md","summary":"New"});
        assert!(
            event(&p)["params"]["content"]
                .as_str()
                .unwrap()
                .ends_with("the new note was created.")
        );
    }

    #[test]
    fn client_matching_follows_word_boundary() {
        assert!(pushes("Claude-Code"));
        assert!(pushes("claude-code cli"));
        assert!(pushes("claude-code/1.0"));
        assert!(!pushes("claude-coder"));
        assert!(!pushes("claude-code_client"));
        assert!(!pushes("codex"));
    }

    #[test]
    fn only_final_decisions_for_this_session_are_sent_once() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let store = Store::new(dir.path());
        let mut session = Session::new(store.clone(), "claude-code".into())?;
        session.start();
        assert!(session.poll().is_empty());
        assert_eq!(store.live_sessions(now(), |_| true)?[0]["push"], true);
        let make = |id: &str| {
            store.create_proposal(
                json!({"session":id,"kind":"note","note":"Notes/A.md","summary":"New"}),
                now(),
            )
        };
        let own = make(&session.id)?;
        let other = make("another session")?;
        let withdrawn = make(&session.id)?;
        session.touch();
        assert!(session.poll().is_empty());
        for (p, status) in [
            (&own, "accepted"),
            (&other, "rejected"),
            (&withdrawn, "withdrawn"),
        ] {
            store.change_proposal(string(&p["id"]), now(), |p| {
                p["status"] = json!(status);
                Ok(())
            })?;
        }
        session.touch();
        assert_eq!(
            session
                .poll()
                .iter()
                .map(|m| &m["params"]["meta"]["proposal_id"])
                .collect::<Vec<_>>(),
            [&own["id"]]
        );
        session.touch();
        assert!(session.poll().is_empty());
        drop(session);
        assert!(store.live_sessions(now(), |_| true)?.is_empty());
        Ok(())
    }
}
