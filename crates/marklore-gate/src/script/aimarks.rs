use gpui::{App, Bounds, EntityInputHandler, Pixels};
use marklore_ai::edits::Edit;
use marklore_ai::marks::RunStatus;
use marklore_ai::mcp::Server;
use marklore_ai::review::{self, Author, Decision, Feedback, Verdict};
use marklore_ai::store::now;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};

use super::proposals::{self, ChangeState, ProposalKind, RenderKind, ScopeKind};
use super::review::RejectScope;
use super::{CardKind, Shell, Store, rect_at};
use crate::script::ActiveWindow;

pub(crate) fn script_step(handle: &ActiveWindow, cmd: &str, arg: &str, cx: &mut App) -> Result<String, String> {
    match cmd {
        "ai-marks-state" => {
            let shell = handle.0.read(cx).map_err(|e| e.to_string())?;
            Ok(state(shell, cx).to_string())
        }
        "ai-mark-type" => handle.0.update(cx, |shell, window, cx| {
            let input = shell.ai_marks.card.as_ref().and_then(|c| c.input.clone())
                .ok_or("no mark input")?;
            input.update(cx, |input, cx| input.replace_text_in_range(None, arg, window, cx));
            Ok(String::new())
        }).map_err(|e| e.to_string())?,
        "ai-mark-assistant" => {
            let shell = handle.0.read(cx).map_err(|e| e.to_string())?;
            let mut args = arg.splitn(4, '|');
            let action = args.next().ok_or("expected reply or propose")?;
            let quote = args.next().ok_or("expected a quote")?;
            let text = args.next().ok_or("expected text")?;
            let mark = shell.ai_marks.records.iter().find(|m| m.anchor.quote == quote)
                .ok_or("no mark with that quote")?;
            let (tool, args) = match action {
                "reply" => ("reply_mark", json!({"mark_id": mark.id, "text": text})),
                "propose" => {
                    let new = args.next().ok_or("expected the proposed replacement")?;
                    ("propose_edit", json!({
                        "note": mark.file, "summary": "Update the marked passage",
                        "edits": [{"old_text": text, "new_text": new}], "marks": [mark.id],
                    }))
                }
                _ => return Err(format!("unknown assistant action {action}")),
            };
            assistant(shell.ai_marks.store.clone(), tool, args)
        }
        "proposals-store" => handle.0.update(cx, |shell, window, cx| {
            let dir = PathBuf::from(arg.trim());
            let store = Store::new(dir);
            store.ensure_folder().map_err(|e| e.to_string())?;
            write_access_libs(shell, &store, None)?;
            shell.ai_marks.store = store.clone();
            shell.ai_marks.proposals.update(cx, |p, cx| p.set_store(store, cx));
            shell.refresh_ai_marks(window, cx);
            Ok(String::new())
        }).map_err(|e| e.to_string())?,
        "proposals-seed" => handle.0.update(cx, |shell, _window, cx| {
            let req: Value = serde_json::from_str(arg).map_err(|e| e.to_string())?;
            let store = shell.ai_marks.proposals.read(cx).store();
            store.ensure_folder().map_err(|e| e.to_string())?;
            let kind = req["kind"].as_str().unwrap_or("edit");
            let client = req["client"].as_str().unwrap_or("claude");
            let summary = req["summary"].as_str().unwrap_or("Update note");
            let note_str = seeded_note_path(&req, shell.active_path().as_deref())?;
            let note_path = PathBuf::from(&note_str);
            write_access_libs(shell, &store, Some(&note_path))?;
            let created = match kind {
                "edit" => {
                    let raw_edits = req["edits"].as_array().ok_or("missing edits array")?;
                    let edits: Vec<Edit> = raw_edits
                        .iter()
                        .map(|e| Edit {
                            old_text: e["old_text"].as_str().unwrap_or_default().to_owned(),
                            new_text: e["new_text"].as_str().unwrap_or_default().to_owned(),
                        })
                        .collect();
                    review::propose_edit(
                        &store,
                        Author { client, session: Some("s1") },
                        &note_str,
                        summary,
                        &edits,
                        &[],
                        None,
                    )
                    .map_err(|e| e.to_string())?
                }
                "note" => {
                    let text = req["text"].as_str().unwrap_or_default();
                    review::propose_note(
                        &store,
                        Author { client, session: Some("s1") },
                        &note_str,
                        summary,
                        text,
                    )
                    .map_err(|e| e.to_string())?
                }
                other => return Err(format!("unknown proposal kind {other}")),
            };
            let records = store.list_proposals(now()).map_err(|e| e.to_string())?;
            let waiting = proposals::waiting(&records, now());
            shell.ai_marks.proposals.update(cx, |p, cx| p.take(waiting, cx));
            Ok(created["id"].as_str().unwrap_or_default().to_owned())
        }).map_err(|e| e.to_string())?,
        "proposals-wait" => handle.0.update(cx, |shell, _window, cx| {
            let expected: Option<usize> = (!arg.trim().is_empty())
                .then(|| arg.trim().parse::<usize>())
                .transpose()
                .map_err(|e| e.to_string())?;
            let busy = shell.ai_marks.proposals.read(cx).busy();
            if busy {
                return Err("proposals worker still busy".into());
            }
            let store = shell.ai_marks.proposals.read(cx).store();
            let records = store.list_proposals(now()).map_err(|e| e.to_string())?;
            let waiting = proposals::waiting(&records, now());
            shell.ai_marks.proposals.update(cx, |p, cx| p.take(waiting, cx));
            let count = shell.ai_marks.proposals.read(cx).list().len();
            if let Some(exp) = expected
                && count != exp
            {
                return Err(format!("expected {exp} proposals, found {count}"));
            }
            Ok(json!({ "count": count }).to_string())
        }).map_err(|e| e.to_string())?,
        "proposals-state" => {
            let shell = handle.0.read(cx).map_err(|e| e.to_string())?;
            Ok(proposals_state(shell, cx).to_string())
        }
        "proposals-menu" => handle.0.update(cx, |shell, window, cx| {
            match arg.trim() {
                "open" => {
                    if !shell.ai_marks.proposals.read(cx).is_menu_open() {
                        shell.toggle_proposals_menu(window, cx);
                    }
                }
                "close" => {
                    shell.close_proposals_menu(true, window, cx);
                }
                "toggle" | "" => {
                    shell.toggle_proposals_menu(window, cx);
                }
                other => return Err(format!("unknown proposals-menu arg {other}")),
            }
            Ok(String::new())
        }).map_err(|e| e.to_string())?,
        "proposals-review" => handle.0.update(cx, |shell, window, cx| {
            let sub = arg.trim();
            if sub == "enter" {
                let Some(tab) = shell.marked_tab() else {
                    return Err("no active note tab".into());
                };
                let tab_id = tab.editor_id().ok_or("active tab has no editor")?;
                let path = (!tab.untitled).then_some(tab.path.as_path());
                let pid = shell
                    .ai_marks
                    .proposals
                    .read(cx)
                    .chosen_for_tab(tab_id, path)
                    .map(|p| p.id.clone())
                    .ok_or("no proposal for active tab")?;
                shell.enter_proposal_review(&pid, window, cx);
            } else if sub == "exit" {
                shell.leave_proposal_review(window, cx);
            } else if let Some(rest) = sub.strip_prefix("switch:") {
                let delta: isize = rest.parse().map_err(|e: std::num::ParseIntError| e.to_string())?;
                shell.switch_proposal(delta, cx);
            } else {
                let id = sub.strip_prefix("open:").unwrap_or(sub);
                if id.is_empty() {
                    return Err("expected enter|exit|open:<id>".into());
                }
                shell.open_proposal_by_id(id, crate::editor::OpenDisposition::Default, window, cx);
            }
            Ok(String::new())
        }).map_err(|e| e.to_string())?,
        "proposals-look" => handle.0.update(cx, |shell, _window, cx| {
            let mut render = None;
            let mut scope = None;
            for tok in arg.split_whitespace() {
                match tok {
                    "rendered" => render = Some(RenderKind::Rendered),
                    "source" => render = Some(RenderKind::Source),
                    "full" => scope = Some(ScopeKind::Full),
                    "changes" => scope = Some(ScopeKind::Changes),
                    other => return Err(format!("unknown proposals-look token {other}")),
                }
            }
            shell.set_proposal_look(render, scope, cx);
            Ok(String::new())
        }).map_err(|e| e.to_string())?,
        "proposals-go" => handle.0.update(cx, |shell, _window, cx| {
            match arg.trim() {
                "next" => shell.go_proposal_change(1, cx),
                "prev" => shell.go_proposal_change(-1, cx),
                num => {
                    let ix: usize = num.parse().map_err(|e: std::num::ParseIntError| e.to_string())?;
                    shell.go_to_proposal_change(ix, cx);
                }
            }
            Ok(String::new())
        }).map_err(|e| e.to_string())?,
        "proposals-decide" => handle.0.update(cx, |shell, window, cx| {
            let sub = arg.trim();
            if sub == "accept-one" {
                shell.decide_proposal_one(Verdict::Accept, None, false, window, cx);
            } else if sub == "reject-one" {
                shell.decide_proposal_one(Verdict::Reject, None, false, window, cx);
            } else if sub == "accept-all" {
                shell.decide_proposal_all(Verdict::Accept, None, window, cx);
            } else if sub == "reject-all" {
                shell.decide_proposal_all(Verdict::Reject, None, window, cx);
            } else if let Some(text) = sub.strip_prefix("reject-one-reason:") {
                shell.decide_proposal_one(Verdict::Reject, Some(text.to_owned()), true, window, cx);
            } else if let Some(text) = sub.strip_prefix("reject-all-reason:") {
                shell.decide_proposal_all(Verdict::Reject, Some(text.to_owned()), window, cx);
            } else if sub == "reject-menu-one" {
                shell.toggle_proposal_reject_menu(RejectScope::One, window, cx);
            } else if sub == "reject-menu-all" {
                shell.toggle_proposal_reject_menu(RejectScope::All, window, cx);
            } else if sub == "dismiss-stale" {
                let tab = shell.marked_tab().ok_or("no active tab")?;
                let ed = tab.editor().ok_or("active tab has no editor")?;
                let tab_id = ed.entity_id();
                let path = (!tab.untitled).then_some(tab.path.as_path());
                let text = ed.read(cx).file_text();
                let prop = shell
                    .ai_marks
                    .proposals
                    .read(cx)
                    .chosen_for_tab(tab_id, path)
                    .cloned()
                    .ok_or("no proposal on active tab")?;
                let (err, ix) = proposals::locate_proposal(&text, &prop)
                    .err()
                    .ok_or("proposal is not stale")?;
                shell.dismiss_stale_proposal(&prop.id, err, ix, cx);
            } else if let Some(id) = sub.strip_prefix("withdraw:") {
                let store = shell.ai_marks.proposals.read(cx).store();
                review::decide(&store, id, Decision::Whole(Verdict::Reject), Feedback::default(), None)
                    .map_err(|e| e.to_string())?;
                let records = store.list_proposals(now()).map_err(|e| e.to_string())?;
                let waiting = proposals::waiting(&records, now());
                shell.ai_marks.proposals.update(cx, |p, cx| p.take(waiting, cx));
            } else {
                return Err(format!("unknown proposals-decide action {sub}"));
            }
            Ok(String::new())
        }).map_err(|e| e.to_string())?,
        "ai-marks-panel" => handle.0.update(cx, |shell, window, cx| {
            match arg.trim() {
                "open" => {
                    if !shell.ai_marks.panel {
                        shell.open_ai_marks_panel(window, cx);
                    }
                }
                "close" => shell.close_ai_marks(true, window, cx),
                "toggle" | "" => {
                    if shell.ai_marks.panel {
                        shell.close_ai_marks(true, window, cx);
                    } else {
                        shell.open_ai_marks_panel(window, cx);
                    }
                }
                other => return Err(format!("unknown ai-marks-panel arg {other}")),
            }
            Ok(String::new())
        }).map_err(|e| e.to_string())?,
        "ai-run-start" => handle.0.update(cx, |shell, window, cx| {
            shell.start_ai_run(window, cx);
            Ok(String::new())
        }).map_err(|e| e.to_string())?,
        "ai-run-stop" => handle.0.update(cx, |shell, window, cx| {
            let id = if arg.trim().is_empty() {
                shell
                    .ai_marks
                    .run
                    .as_ref()
                    .map(|r| r.id.clone())
                    .ok_or("no active run")?
            } else {
                arg.trim().to_owned()
            };
            shell.stop_ai_run(id, window, cx);
            Ok(String::new())
        }).map_err(|e| e.to_string())?,
        "ai-run-dismiss" => handle.0.update(cx, |shell, window, cx| {
            let id = if arg.trim().is_empty() {
                shell
                    .ai_marks
                    .run
                    .as_ref()
                    .map(|r| r.id.clone())
                    .ok_or("no run to dismiss")?
            } else {
                arg.trim().to_owned()
            };
            shell.dismiss_ai_run(id, window, cx);
            Ok(String::new())
        }).map_err(|e| e.to_string())?,
        "proposals-review-dump" => handle
            .0
            .read(cx)
            .map_err(|e| e.to_string())
            .map(|shell| shell.ai_marks.proposals.read(cx).review_dump().to_string()),
        _ => unreachable!(),
    }
}

fn write_access_libs(shell: &Shell, store: &Store, note_path: Option<&PathBuf>) -> Result<(), String> {
    let mut libs: Vec<PathBuf> = shell
        .tree
        .as_ref()
        .map(|t| t.roots.paths().map(PathBuf::from).collect())
        .unwrap_or_default();
    if let Some(np) = note_path
        && let Some(parent) = np.parent()
        && !parent.as_os_str().is_empty()
        && !libs.iter().any(|r| np.starts_with(r))
    {
        libs.push(parent.to_path_buf());
    }
    if libs.is_empty()
        && let Some(active) = shell.active_path().and_then(|p| p.parent())
    {
        libs.push(active.to_path_buf());
    }
    let libraries: Vec<Value> = libs
        .into_iter()
        .map(|p| {
            let name = p
                .file_name()
                .unwrap_or(p.as_os_str())
                .to_string_lossy()
                .into_owned();
            json!({ "name": name, "path": p })
        })
        .collect();
    store
        .write_access(&json!({ "libraries": libraries }))
        .map_err(|e| e.to_string())
}

fn state_name(s: ChangeState) -> &'static str {
    match s {
        ChangeState::Pending => "pending",
        ChangeState::Accepted => "accepted",
        ChangeState::Rejected => "rejected",
    }
}

fn proposals_state(shell: &Shell, cx: &App) -> Value {
    let props = shell.ai_marks.proposals.read(cx);
    let tab = shell.marked_tab();
    let tab_id = tab.and_then(crate::tabs::Tab::editor_id);
    let path = tab.filter(|t| !t.untitled).map(|t| t.path.as_path());
    let (chosen, active, states, rows, reject_menu, reject_index, reason_open, reason_scope, reason_note, menu_index, menu_scroll_y) =
        props.script_info(tab_id, path);
    let list: Vec<Value> = props
        .list()
        .iter()
        .map(|p| {
            json!({
                "id": p.id,
                "kind": match p.kind { ProposalKind::Edit => "edit", ProposalKind::Note => "note" },
                "author": p.author(),
                "name": p.name,
                "summary": p.summary,
            })
        })
        .collect();
    let active_json = active.map(|a| {
        let top = a.list.logical_scroll_top();
        json!({
            "id": a.proposal_id,
            "kind": match a.kind { ProposalKind::Edit => "edit", ProposalKind::Note => "note" },
            "render": match a.render { RenderKind::Rendered => "rendered", RenderKind::Source => "source" },
            "scope": match a.scope { ScopeKind::Full => "full", ScopeKind::Changes => "changes" },
            "at": a.at,
            "bar_focus": a.bar_focus.map(super::keys::ReviewFocus::label),
            "review_scroll_top": [top.item_ix, f32::from(top.offset_in_item)],
            "states": states.unwrap_or_default().into_iter().map(state_name).collect::<Vec<_>>(),
            "row_count": rows,
            "reason_note": reason_note,
        })
    });
    let ed = shell.editor().map(|e| e.read(cx));
    json!({
        "count": list.len(),
        "proposals": list,
        "chosen": chosen,
        "active": active_json,
        "menu_open": props.is_menu_open(),
        "menu_index": menu_index,
        "menu_scroll_y": menu_scroll_y,
        "reject_menu": reject_menu,
        "reject_menu_index": reject_index,
        "reason_popup": reason_open,
        "reason_scope": reason_scope,
        "busy": props.busy(),
        "note_dirty": ed.as_ref().is_some_and(|e| e.has_changes()),
        "note_text": ed.as_ref().map(|e| e.file_text()),
        "active_path": shell.active_path().map(|p| p.to_string_lossy().into_owned()),
        "tab_count": shell.tabs.len(),
    })
}

fn assistant(store: Store, name: &str, args: Value) -> Result<String, String> {
    let mut server = Server::new(store, "shot", None);
    server.receive(&json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{
        "protocolVersion":"2025-06-18","clientInfo":{"name":"codex"}
    }}).to_string());
    let reply = server.receive(&json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{
        "name":name,"arguments":args
    }}).to_string());
    let response = reply.iter().find(|m| m["id"] == 2).ok_or("MCP did not respond")?;
    let result = &response["result"];
    let text = result["content"][0]["text"].as_str().ok_or_else(|| response.to_string())?;
    if result["isError"] == true { Err(text.into()) } else { Ok(text.into()) }
}

fn coords(bounds: Option<Bounds<Pixels>>) -> Option<[f32; 4]> {
    bounds.map(|b| [b.left().into(), b.top().into(), b.size.width.into(), b.size.height.into()])
}

fn state(shell: &Shell, cx: &App) -> Value {
    let ui = &shell.ai_marks;
    let editor = shell.editor().map(|e| e.read(cx));
    let spans: Vec<Value> = editor.into_iter().flat_map(|e| {
        let rich = e.ai_marks.spans.iter().flat_map(move |(path, spans)| {
            spans.iter().map(move |s| {
                json!({"id":s.id, "block":path.block, "cell":path.cell, "from":s.range.start, "to":s.range.end,
                    "dotted":s.taken, "bounds":coords(rect_at(e, path, s.range.clone()))})
            })
        });
        let raw = e.ai_marks.raw.iter().flat_map(move |(path, slots)| {
            slots.iter().flat_map(move |(slot, spans)| {
                spans.iter().map(move |s| {
                    json!({"id":s.id, "block":path.block, "raw":true, "slot":slot, "from":s.range.start, "to":s.range.end,
                        "dotted":s.taken, "bounds":coords(e.ai_marks.raw_rects.borrow().get(&s.id).copied())})
                })
            })
        });
        rich.chain(raw)
    }).collect();
    let card = ui.card.as_ref().map(|c| {
        let input = c.input.as_ref().map(|i| i.read(cx).buf.text.as_str());
        match &c.kind {
            CardKind::New(anchor, _) => json!({"quote":anchor.quote, "input":input}),
            CardKind::Existing { id, .. } => json!({
                "id":id, "input":input, "answer":ui.record(id).and_then(|m| m.answer.as_ref()),
            }),
        }
    });
    let records = records_json(ui);
    json!({"records":records,"spans":spans,"card":card,"panel":ui.panel,
        "panel_focus":ui.panel_focus.as_ref().map(super::keys::PanelFocus::label),
        "panel_scroll_y":f32::from(ui.panel_scroll.offset().y),
        "button":coords(ui.button_bounds.get()),
        "surface":coords(ui.bounds.get()),"active":shell.active_path().and_then(|p| p.file_name())
            .map(|f| f.to_string_lossy()),
        "run":ui.run.as_ref().map(run_json),"run_busy":ui.run_busy,"toast":shell.toast.as_ref().map(|t| t.message.as_str())})
}

fn records_json(ui: &super::AiMarks) -> Vec<Value> {
    ui.records
        .iter()
        .map(|m| {
            json!({
                "id": m.id,
                "file": m.file.file_name().unwrap_or_default().to_string_lossy(),
                "quote": m.anchor.quote,
                "text": m.text,
                "state": format!("{:?}", m.state),
                "answer": m.answer,
            })
        })
        .collect()
}

fn run_status_name(status: RunStatus) -> &'static str {
    match status {
        RunStatus::Running => "running",
        RunStatus::Done => "done",
        RunStatus::Stopped => "stopped",
        RunStatus::Failed => "failed",
    }
}

fn run_json(run: &marklore_ai::marks::RunSummary) -> Value {
    json!({
        "id": run.id,
        "status": run_status_name(run.status),
        "count": run.count,
        "proposals": run.proposals,
        "error": run.error,
        "result": run.result,
        "line": super::run_line_text(run),
    })
}

pub(crate) fn run_wait_reached(shell: &Shell, target: &str, cx: &App) -> Result<Option<String>, String> {
    let ui = &shell.ai_marks;
    if ui.run_busy {
        return Ok(None);
    }
    let reached = match target {
        "running" => ui.run.as_ref().is_some_and(|r| r.status == RunStatus::Running),
        "done" => ui.run.as_ref().is_some_and(|r| {
            r.status == RunStatus::Done
                && !ui.proposals.read(cx).busy()
                && ui.proposals.read(cx).list().len() >= r.proposals
        }),
        "stopped" => ui.run.as_ref().is_some_and(|r| r.status == RunStatus::Stopped),
        "failed" => ui.run.as_ref().is_some_and(|r| r.status == RunStatus::Failed),
        "none" => ui.run.is_none(),
        other => return Err(format!("unknown ai-run-wait target {other:?}")),
    };
    if !reached {
        return Ok(None);
    }
    Ok(Some(json!({
        "run": ui.run.as_ref().map(run_json),
        "records": records_json(ui),
        "proposals_count": ui.proposals.read(cx).list().len(),
        "toast": shell.toast.as_ref().map(|t| t.message.as_str()),
    }).to_string()))
}

fn seeded_note_path(req: &Value, active_path: Option<&Path>) -> Result<String, &'static str> {
    match req["note"].as_str() {
        Some(s) => Ok(s.to_owned()),
        None => {
            let p = active_path.ok_or("no active note path for proposals-seed")?;
            Ok(marklore_core::paths::strip_verbatim_prefix(&p.to_string_lossy()))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn seeded_note_path_keeps_verbatim_unc_paths_absolute() {
        assert_eq!(
            seeded_note_path(&json!({}), Some(Path::new(r"\\?\UNC\srv\share\note.md"))),
            Ok(r"\\srv\share\note.md".to_string())
        );
        assert_eq!(
            seeded_note_path(&json!({}), Some(Path::new(r"\\?\D:\lib\note.md"))),
            Ok(r"D:\lib\note.md".to_string())
        );
        assert_eq!(
            seeded_note_path(&json!({"note": r"\\srv\share\explicit.md"}), None),
            Ok(r"\\srv\share\explicit.md".to_string())
        );
        assert!(seeded_note_path(&json!({}), None).is_err());
    }
}
