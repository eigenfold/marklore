//! Owner-side operations on the same records used by the MCP assistant.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use marklore_core::i18n::t;
use serde_json::{Value, json};

use crate::anchors::{Anchor, utf16_prefix};
use crate::library::Access;
use crate::store::{Result, Store, is_lapsed, new_id, now, string, timestamp};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    Open,
    Proposed,
    Background,
    Replied,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Mark {
    pub file: PathBuf,
    pub id: String,
    pub anchor: Anchor,
    pub text: String,
    pub state: State,
    pub answer: Option<String>,
    pub earlier: Vec<(bool, String)>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RunStatus {
    Running,
    Done,
    Stopped,
    Failed,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RunSummary {
    pub id: String,
    pub status: RunStatus,
    pub count: usize,
    pub proposals: usize,
    pub error: Option<String>,
    pub result: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Snapshot {
    pub marks: Vec<Mark>,
    pub run: Option<RunSummary>,
}

pub fn list(store: &Store) -> Result<Vec<Mark>> {
    Ok(snapshot(store)?.marks)
}

pub fn snapshot(store: &Store) -> Result<Snapshot> {
    let at = now();
    let runs = store.list_runs(at)?;
    let proposals = store.list_proposals(at)?;
    let running: HashSet<&str> = runs
        .iter()
        .filter(|r| r["status"] == "running")
        .filter_map(|r| r["id"].as_str())
        .collect();
    let pending: HashSet<&str> = proposals
        .iter()
        .filter(|p| p["status"] == "pending" && !is_lapsed(p, at))
        .filter_map(|p| p["id"].as_str())
        .collect();
    let mut marks = Vec::new();
    for note in store.all_marks()? {
        let Some(file) = note["file"].as_str() else { continue };
        for record in note["marks"].as_array().into_iter().flatten() {
            let Some(id) = record["id"].as_str() else { continue };
            let answer = record["answer"]["text"].as_str().map(str::to_owned);
            let state = if running.contains(string(&record["run"])) {
                State::Background
            } else if pending.contains(string(&record["proposal"])) {
                State::Proposed
            } else if answer.is_some() {
                State::Replied
            } else {
                State::Open
            };
            marks.push(Mark {
                file: file.into(),
                id: id.into(),
                anchor: Anchor {
                    quote: string(&record["quote"]).into(),
                    prefix: string(&record["prefix"]).into(),
                    suffix: string(&record["suffix"]).into(),
                },
                text: string(&record["text"]).into(),
                state,
                answer,
                earlier: record["earlier"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|e| Some((e["by"] == "owner", e["text"].as_str()?.into())))
                    .collect(),
            });
        }
    }
    let run = runs
        .iter()
        .find(|r| !crate::tools::truthy(&r["dismissed"]) && r["id"].as_str().is_some_and(|id| !id.is_empty()))
        .map(|r| {
            let id = string(&r["id"]).to_owned();
            let status = match string(&r["status"]) {
                "running" => RunStatus::Running,
                "done" => RunStatus::Done,
                "stopped" => RunStatus::Stopped,
                _ => RunStatus::Failed,
            };
            let count = r["marks"].as_array().map_or(0, Vec::len);
            let run_proposals = proposals.iter().filter(|p| p["run"] == r["id"]).count();
            let error = r["error"].as_str().filter(|s| !s.is_empty()).map(str::to_owned);
            let result = r["result"].as_str().filter(|s| !s.is_empty()).map(str::to_owned);
            RunSummary {
                id,
                status,
                count,
                proposals: run_proposals,
                error,
                result,
            }
        });
    Ok(Snapshot { marks, run })
}

fn active_runs(store: &Store, at: i64) -> Result<HashSet<String>> {
    Ok(store.list_runs(at)?
        .into_iter()
        .filter(|r| r["status"] == "running")
        .map(|r| string(&r["id"]).to_owned())
        .collect())
}

pub enum Change {
    Add { anchor: Anchor, text: String },
    Edit { id: String, text: String },
    Remove { id: String },
}

pub fn change(store: &Store, file: &Path, action: Change) -> Result<()> {
    let at = now();
    let running = if matches!(&action, Change::Edit { .. }) {
        active_runs(store, at)?
    } else {
        HashSet::new()
    };
    store.change_marks(file, |records| {
        let position = |id: &str| records.iter().position(|m| m["id"] == id).ok_or_else(|| t("这条标记已不存在"));
        match action {
            Change::Add { anchor, text } => {
                if records.len() >= 500 || anchor.quote.encode_utf16().count() > crate::anchors::MAX_QUOTE {
                    return Err(t("无效操作").into());
                }
                records.push(json!({
                    "id": new_id(at)?,
                    "quote": anchor.quote,
                    "prefix": anchor.prefix,
                    "suffix": anchor.suffix,
                    "text": utf16_prefix(text.trim(), 5000),
                    "created": timestamp(at),
                }));
            }
            Change::Edit { id, text } => {
                let ix = position(&id)?;
                let mark = &mut records[ix];
                if running.contains(string(&mark["run"])) {
                    return Err(t("后台 AI 正在处理这条标记").into());
                }
                if let Some(answer) = mark.as_object_mut().and_then(|m| m.remove("answer")).filter(|a| !a.is_null()) {
                    let mut turns = mark["earlier"].as_array().cloned().unwrap_or_default();
                    turns.push(json!({"by": "owner", "text": mark["text"]}));
                    turns.push(json!({"by": answer["by"], "text": answer["text"]}));
                    turns.drain(..turns.len().saturating_sub(10));
                    mark["earlier"] = json!(turns);
                }
                mark["text"] = json!(utf16_prefix(text.trim(), 5000));
            }
            Change::Remove { id } => {
                records.remove(position(&id)?);
            }
        }
        Ok(())
    })
}

/// The active note is disclosed only if it is in a library open to AI.
pub fn write_context(
    store: &Store,
    file: Option<&Path>,
    selection: Option<(&str, usize)>,
) -> Result<()> {
    let mut context = match file {
        Some(file) if Access::load(store)?.locate(&file.to_string_lossy(), true).is_ok() => {
            let selection = selection.filter(|(text, _)| !text.trim().is_empty())
                .map(|(text, from)| json!({"text": utf16_prefix(text, 20_000), "from": from}));
            json!({"file": file, "selection": selection})
        }
        _ => json!({"file": null, "closed": file.is_some()}),
    };
    let mut previous = store.read_context()?.unwrap_or_default();
    if let Some(obj) = previous.as_object_mut() {
        obj.remove("at");
    }
    if previous == context {
        return Ok(());
    }
    context["at"] = Value::String(timestamp(now()));
    store.write_context(&context)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::anchors::anchor_of;

    #[test]
    fn owner_mark_round_trips_and_followup_keeps_the_exchange() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let file = dir.path().join("Sample.md");
        let store = Store::new(dir.path().join("AI"));
        let anchor = anchor_of("a selected quote here", 2..16);
        change(&store, &file, Change::Add { anchor: anchor.clone(), text: "Explain".into() })?;
        let mark = list(&store)?.pop().unwrap();
        assert_eq!(mark.anchor, anchor);
        assert_eq!(mark.text, "Explain");
        store.change_marks(&file, |marks| {
            marks[0]["answer"] = json!({"by":"codex", "text":"An explanation"});
            Ok(())
        })?;
        assert_eq!(list(&store)?[0].state, State::Replied);
        change(&store, &file, Change::Edit { id: mark.id.clone(), text: "An example?".into() })?;
        let next = list(&store)?.pop().unwrap();
        assert_eq!(next.state, State::Open);
        assert_eq!(next.earlier, [(true, "Explain".into()), (false, "An explanation".into())]);
        change(&store, &file, Change::Remove { id: mark.id })?;
        assert!(list(&store)?.is_empty());
        Ok(())
    }

    #[test]
    fn snapshot_projects_run_status_proposals_and_dismissed_visibility() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let file = dir.path().join("Sample.md");
        let store = Store::new(dir.path().join("AI"));
        let at = now();
        let anchor = anchor_of("a selected quote here", 2..16);
        change(&store, &file, Change::Add { anchor, text: "Rewrite".into() })?;
        let mark_id = list(&store)?.pop().unwrap().id;
        let run1 = store.create_run(json!({"marks": [{"id": mark_id, "file": file}]}), at)?;
        let run1_id = string(&run1["id"]).to_owned();
        store.change_marks(&file, |marks| {
            marks[0]["run"] = json!(run1_id);
            Ok(())
        })?;
        let snap = snapshot(&store)?;
        assert_eq!(snap.marks[0].state, State::Background);
        assert_eq!(snap.run, Some(RunSummary {
            id: run1_id.clone(),
            status: RunStatus::Running,
            count: 1,
            proposals: 0,
            error: None,
            result: None,
        }));

        let prop = store.create_proposal(json!({
            "kind": "edit",
            "file": file,
            "run": run1_id,
            "edits": [{"old_text": "selected", "new_text": "chosen"}],
        }), at)?;
        store.change_marks(&file, |marks| {
            marks[0].as_object_mut().unwrap().remove("run");
            marks[0]["proposal"] = prop["id"].clone();
            Ok(())
        })?;
        store.change_run(&run1_id, |r| {
            r["status"] = json!("done");
            r["result"] = json!("Proposed changes to 1 notes.");
            r["finished"] = json!(timestamp(at + 1000));
            Ok(())
        })?;
        let snap = snapshot(&store)?;
        assert_eq!(snap.marks[0].state, State::Proposed);
        assert_eq!(snap.run, Some(RunSummary {
            id: run1_id.clone(),
            status: RunStatus::Done,
            count: 1,
            proposals: 1,
            error: None,
            result: Some("Proposed changes to 1 notes.".into()),
        }));

        store.change_run(&run1_id, |r| {
            r["dismissed"] = json!(true);
            Ok(())
        })?;
        assert_eq!(snapshot(&store)?.run, None);

        let run2 = store.create_run(json!({"marks": [{"id": mark_id, "file": file}]}), at + 2000)?;
        let run2_id = string(&run2["id"]).to_owned();
        store.change_run(&run2_id, |r| {
            r["status"] = json!("stopped");
            r["finished"] = json!(timestamp(at + 2500));
            Ok(())
        })?;
        assert_eq!(snapshot(&store)?.run.as_ref().map(|r| r.status), Some(RunStatus::Stopped));

        let run3 = store.create_run(json!({"marks": [{"id": mark_id, "file": file}]}), at + 3000)?;
        let run3_id = string(&run3["id"]).to_owned();
        store.change_run(&run3_id, |r| {
            r["status"] = json!("failed");
            r["error"] = json!("Marklore 关闭时中断");
            r["finished"] = json!(timestamp(at + 3500));
            Ok(())
        })?;
        let snap = snapshot(&store)?;
        assert_eq!(snap.run, Some(RunSummary {
            id: run3_id,
            status: RunStatus::Failed,
            count: 1,
            proposals: 0,
            error: Some("Marklore 关闭时中断".into()),
            result: None,
        }));
        Ok(())
    }
}
