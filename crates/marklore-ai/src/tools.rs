//! MCP tool implementations. The published descriptions and input schemas
//! come from Electron's createTools, in mcp-catalog.json.

use std::{
    collections::{HashMap, HashSet, VecDeque},
    ffi::OsStr,
    path::{Path, PathBuf},
};

use marklore_core::{
    collate::locale_compare,
    paths::{LocalChild, LocalDir, LocalKind},
    treeops::is_note_file,
};
use marklore_index::{js::trim, query::parse_query, search};
use serde_json::{Value, json};

use crate::{
    anchors::{line_at, locate_anchor},
    edits::{Edit, MAX_EDITS, unix},
    library::{Access, Content, Found, Library, Note, in_folder, parts},
    pictures,
    review::{self, Author},
    store::{Result, Store, is_lapsed, now, string, timestamp},
};

const MAX_WALK: usize = 5000;
pub(crate) const MAX_SEARCH: usize = 3000;
const MAX_WRITE: usize = 1024 * 1024;

fn text<'a>(
    value: &'a Value,
    name: &str,
    max: usize,
    nonempty: bool,
    blank: bool,
) -> Result<&'a str> {
    let value = value
        .as_str()
        .filter(|s| {
            !nonempty
                || if blank {
                    !s.is_empty()
                } else {
                    !trim(s).is_empty()
                }
        })
        .ok_or_else(|| format!("{name} must be a non-empty string."))?;
    if value.encode_utf16().count() > max {
        return Err(format!("{name} is longer than {max} characters.").into());
    }
    Ok(value)
}

pub(crate) fn truthy(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(value) => *value,
        Value::Number(n) => n.as_f64().is_some_and(|n| n != 0.0),
        Value::String(s) => !s.is_empty(),
        _ => true,
    }
}

fn array(value: &Value) -> &[Value] {
    value.as_array().map(Vec::as_slice).unwrap_or_default()
}

fn shown(p: &Value, client: &str) -> Value {
    let mut result = json!({});
    for (output, input) in [
        ("proposal_id", "id"),
        ("kind", "kind"),
        ("note", "note"),
        ("summary", "summary"),
        ("client", "client"),
        ("created", "created"),
        ("status", "status"),
    ] {
        if let Some(value) = p.get(input) {
            result[output] = value.clone();
        }
    }
    if is_lapsed(p, now()) {
        result["status"] = json!("lapsed");
    }
    if truthy(&p["decided"]) {
        result["decided_at"] = p["decided"].clone();
    }
    if p["status"] == "accepted" {
        result["saved"] = json!(p["saved"] == true);
    }
    if truthy(&p["error"]) {
        result["error"] = p["error"].clone();
    }
    if p["kind"] == "edit" {
        result["edits"] = json!(array(&p["edits"]).len());
    }
    if truthy(&p["results"]) {
        result["edit_results"] = p["results"].clone();
    }
    if array(&p["reasons"]).iter().any(truthy) {
        result["edit_reasons"] = p["reasons"].clone();
    }
    if truthy(&p["ownerNote"]) {
        result["owner_note"] = p["ownerNote"].clone();
    }
    result["yours"] = json!(p["client"] == client);
    result
}

/// Gives `visit` the notes of `roots` (of `start` in them when given), breadth
/// first, each with its folder and its name in it, until it has said of `limit`
/// notes that they count. Each folder is opened from its library's root handle,
/// so a folder renamed or swapped for a link while the walk waits leads nowhere
/// else. Folders wait by path, not by handle, so a wide library does not hold a
/// handle for each. What is in a folder is told by its listing: no note is
/// opened, nor anything else unless the file system does not say what it is.
fn walk(
    access: &Access,
    roots: &[Library],
    start: Option<&Path>,
    limit: usize,
    mut visit: impl FnMut(Note, &LocalDir, &OsStr) -> bool,
) {
    let mut count = 0;
    for library in roots {
        let mut queue = VecDeque::from([start.unwrap_or(&library.path).to_owned()]);
        for _ in 0..MAX_WALK {
            let Some(folder) = queue.pop_front() else {
                break;
            };
            let Some((_, Found::Folder(dir))) = access.find(&folder, Some(library)) else {
                continue;
            };
            if access.marked(library, &dir) {
                continue;
            }
            let Ok(mut names) = dir.names() else {
                continue;
            };
            names.sort_by(|a, b| a.0.cmp(&b.0));
            for (name, kind) in names {
                let path = dir.path().join(&name);
                if access.left_out(&path) {
                    continue;
                }
                let kind = match kind {
                    LocalKind::Unknown => match dir.child(&name) {
                        Ok(LocalChild::Folder(_)) => LocalKind::Folder,
                        Ok(LocalChild::Other(_, meta, _)) if meta.is_file() => LocalKind::File,
                        _ => LocalKind::Closed,
                    },
                    told => told,
                };
                match kind {
                    LocalKind::Folder => queue.push_back(path),
                    LocalKind::File if is_note_file(&path) => {
                        let note = library.note_name(&path).expect("walk stays inside library");
                        if visit(Note { file: path, name: note }, &dir, &name) {
                            count += 1;
                            if count == limit {
                                return;
                            }
                        }
                    }
                    _ => {}
                }
            }
        }
    }
}

fn limit(value: &Value) -> usize {
    let n = match value {
        Value::Number(n) => n.as_f64(),
        Value::Bool(true) => Some(1.0),
        Value::String(s) => trim(s).parse().ok(),
        _ => None,
    };
    n.filter(|n| !n.is_nan() && *n != 0.0)
        .unwrap_or(200.0)
        .clamp(1.0, 1000.0) as usize
}

fn list_notes(access: &Access, args: &Value) -> Result<Value> {
    access.open()?;
    let (roots, inside) = if let Some(folder) = args.get("folder") {
        let folder = text(folder, "folder", 1024, true, false)?;
        let parts: Vec<_> = parts(folder).collect();
        let library = access
            .named(parts.first().copied().unwrap_or_default())
            .ok_or_else(|| access.not_open(folder))?;
        let inside = in_folder(&library.path, &parts[1..])
            .ok_or_else(|| format!("{folder}: use a path without \".\" or \"..\"."))?;
        (std::slice::from_ref(library), Some(inside))
    } else {
        (access.libraries.as_slice(), None)
    };
    let mut notes = Vec::new();
    walk(access, roots, inside.as_deref(), MAX_WALK + 1, |note, _, _| {
        notes.push(note);
        true
    });
    let incomplete = notes.len() > MAX_WALK;
    notes.truncate(MAX_WALK);
    notes.sort_by(|a, b| locale_compare(&a.name, &b.name));
    let limit = limit(&args["limit"]);
    let more = notes.len().saturating_sub(limit);
    let mut result =
        json!({"notes": notes.into_iter().take(limit).map(|note| note.name).collect::<Vec<_>>()});
    if more > 0 {
        result["more"] = json!(more);
    }
    if incomplete {
        result["incomplete"] = json!(format!(
            "Only the first {MAX_WALK} notes were looked at; name a folder to see the others."
        ));
    }
    Ok(result)
}

fn search_notes(access: &Access, args: &Value) -> Result<Value> {
    let terms = parse_query(text(&args["query"], "query", 500, true, false)?);
    access.open()?;
    struct Ranked {
        score: u32,
        note: Note,
        name: String,
        text: String,
        lower: String,
    }
    let mut ranked: Vec<Ranked> = Vec::new();
    let mut total = 0;
    walk(access, &access.libraries, None, MAX_SEARCH, |note, dir, name| {
        // Read through the handle that was checked: the name is not opened twice.
        let Ok(LocalChild::Other(file, meta, at)) = dir.child(name) else {
            return false;
        };
        if !meta.is_file() || access.left_out(&at) {
            return false;
        }
        // The note is open: it counts, whatever is in it.
        let Ok(content) = Content::from_file(file, &meta) else {
            return true;
        };
        let name = name.to_string_lossy().into_owned();
        let lower = content.prepared.text().to_lowercase();
        if let Some(score) = search::rank(&search::bare_name(&name), &lower, &terms) {
            total += 1;
            ranked.push(Ranked {
                score,
                note,
                name,
                text: content.prepared.into_text(),
                lower,
            });
            ranked.sort_by(|a, b| {
                b.score
                    .cmp(&a.score)
                    .then_with(|| locale_compare(&a.name, &b.name))
                    .then_with(|| locale_compare(&a.note.name, &b.note.name))
            });
            ranked.truncate(20);
        }
        true
    });
    let results: Vec<_> = ranked
        .into_iter()
        .filter_map(|r| {
            let found = search::search_note(&r.name, &r.text, &r.lower, &terms, 3)?;
            let lines: Vec<_> = found
                .hits
                .into_iter()
                .map(|h| {
                    let units: Vec<_> = h.snippet.into_iter().flat_map(|(text, _)| text).collect();
                    let text: String = char::decode_utf16(units).filter_map(std::result::Result::ok).collect();
                    json!({"line": h.line, "text": text})
                })
                .collect();
            Some(json!({"note": r.note.name, "lines": lines}))
        })
        .collect();
    Ok(json!({"total": total, "results": results}))
}

pub(crate) fn cap(s: &str, max: usize) -> String {
    let prefix = crate::anchors::utf16_prefix(s, max);
    if prefix.len() < s.len() {
        format!("{prefix}…")
    } else {
        prefix.to_owned()
    }
}

fn workable(store: &Store, run: Option<&str>) -> Result<Vec<(PathBuf, Value)>> {
    let runs = store.list_runs(now())?;
    let running: HashSet<_> = runs
        .iter()
        .filter(|r| r["status"] == "running")
        .filter_map(|r| r["id"].as_str())
        .collect();
    let mut out = Vec::new();
    for doc in store.all_marks()? {
        let Some(file) = doc["file"].as_str() else {
            continue;
        };
        for mark in array(&doc["marks"]) {
            let assigned = mark["run"].as_str().unwrap_or_default();
            if run.map_or_else(|| !running.contains(assigned), |run| run == assigned) {
                out.push((PathBuf::from(file), mark.clone()));
            }
        }
    }
    Ok(out)
}

fn mark_view(
    access: &Access,
    mark: &Value,
    found: Option<&Note>,
    cache: &mut HashMap<PathBuf, Option<String>>,
    pending: &HashSet<String>,
) -> Value {
    let mut value = json!({"mark_id": mark["id"]});
    if let Some(found) = found {
        let text = cache
            .entry(found.file.clone())
            .or_insert_with(|| access.content(found).ok().map(|c| c.prepared.into_text()));
        value["note"] = json!(found.name);
        value["quote"] = json!(cap(&unix(string(&mark["quote"])), 500));
        if let Some((text, at)) = text
            .as_ref()
            .and_then(|t| {
                locate_anchor(t, string(&mark["quote"]), string(&mark["prefix"]), string(&mark["suffix"]))
                    .map(|span| (t, span.start))
            })
        {
            value["line"] = json!(line_at(text, at));
        } else {
            value["anchor"] = json!("lost");
        }
    } else {
        value["unavailable"] = json!("This note is not in a library open to AI.");
    }
    if let Some(text) = mark.get("text") {
        value["text"] = text.clone();
    }
    let earlier = array(&mark["earlier"]);
    if !earlier.is_empty() {
        value["earlier"] = json!(
            earlier
                .iter()
                .map(|e| json!({
                    "from": if e["by"] == "owner" { "owner" } else { "you" },
                    "text": e["text"],
                }))
                .collect::<Vec<_>>()
        );
    }
    let proposed = pending.contains(string(&mark["proposal"]));
    let replied = truthy(&mark["answer"]);
    value["status"] = json!(if proposed {
        "proposed"
    } else if replied {
        "replied"
    } else {
        "open"
    });
    if proposed {
        value["proposal_id"] = mark["proposal"].clone();
    }
    if let Some(reply) = mark["answer"].get("text") {
        value["reply"] = reply.clone();
    }
    value
}

fn marks_view(
    store: &Store,
    access: &Access,
    run: Option<&str>,
    only: Option<&Note>,
    cache: &mut HashMap<PathBuf, Option<String>>,
) -> Result<Vec<Value>> {
    let at = now();
    let pending = store
        .list_proposals(at)?
        .into_iter()
        .filter(|p| p["status"] == "pending" && !is_lapsed(p, at))
        .map(|p| string(&p["id"]).to_owned())
        .collect();
    let mut located = HashMap::new();
    let mut shown = Vec::new();
    for (file, mark) in workable(store, run)? {
        let found = located
            .entry(file.clone())
            .or_insert_with(|| access.locate(&file.to_string_lossy(), true).ok());
        if only.is_none_or(|only| found.as_ref().is_some_and(|found| found.file == only.file)) {
            shown.push(mark_view(access, &mark, found.as_ref(), cache, &pending));
        }
    }
    Ok(shown)
}

fn context(access: &Access, store: &Store, run: Option<&str>) -> Result<Value> {
    let context = store.read_context()?.unwrap_or_default();
    if !truthy(&context["file"]) && !truthy(&context["closed"]) {
        return Ok(json!({"open_note": null, "note": "No note is open in Marklore."}));
    }
    let Some(found) = context["file"]
        .as_str()
        .and_then(|file| access.locate(file, true).ok())
    else {
        return Ok(
            json!({"open_note": null, "note": "The note open in Marklore is not in a library open to AI."}),
        );
    };
    let content = access.content(&found).ok().map(|c| c.prepared.into_text());
    let mut selection = Value::Null;
    let chosen = unix(string(&context["selection"]["text"]));
    let chosen = &*chosen;
    if let Some(content) = &content
        && !trim(chosen).is_empty()
    {
        let at = context["selection"]["from"]
            .as_u64()
            .and_then(|from| {
                let mut offset = 0;
                let (at, _) = content.char_indices().find(|&(_, c)| {
                    let hit = offset == from;
                    offset += c.len_utf16() as u64;
                    hit
                })?;
                content[at..].starts_with(chosen).then_some(at)
            })
            .or_else(|| content.find(chosen));
        selection = json!({"text": cap(chosen, 4000)});
        if let Some(at) = at {
            selection["line"] = json!(line_at(content, at));
        }
    }
    let mut cache = HashMap::from([(found.file.clone(), content)]);
    let marks = marks_view(store, access, run, Some(&found), &mut cache)?;
    Ok(json!({"open_note": found.name, "selection": selection, "marks": marks}))
}

fn note_arg<'a>(store: &Store, args: &'a Value) -> Result<&'a str> {
    match text(&args["note"], "note", 1024, true, false) {
        Ok(note) => Ok(trim(note)),
        Err(error) => {
            Access::load(store)?.open()?;
            Err(error)
        }
    }
}

fn propose_edit(
    store: &Store,
    args: &Value,
    author: Author<'_>,
    run: Option<&str>,
) -> Result<Value> {
    let summary = text(&args["summary"], "summary", 300, true, false)?;
    let mut marks = Vec::new();
    if let Some(value) = args.get("marks") {
        let invalid = || "marks must be a list of mark ids from get_marks.";
        let value = value
            .as_array()
            .filter(|marks| marks.len() <= 100)
            .ok_or_else(invalid)?;
        for mark in value {
            marks.push(
                mark.as_str()
                    .filter(|id| id.encode_utf16().count() <= 100)
                    .ok_or_else(invalid)?,
            );
        }
    }
    let values = args["edits"]
        .as_array()
        .filter(|edits| (1..=MAX_EDITS).contains(&edits.len()))
        .ok_or_else(|| format!("edits must hold 1 to {MAX_EDITS} edits."))?;
    let mut edits = Vec::new();
    for (i, edit) in values.iter().enumerate() {
        let old_text = text(
            &edit["old_text"],
            &format!("edits[{i}].old_text"),
            MAX_WRITE,
            true,
            true,
        )?;
        let new_text = if edit["new_text"].is_null() {
            ""
        } else {
            text(
                &edit["new_text"],
                &format!("edits[{i}].new_text"),
                MAX_WRITE,
                false,
                false,
            )?
        };
        edits.push(Edit {
            old_text: old_text.into(),
            new_text: new_text.into(),
        });
    }
    let client = author.client;
    let p = review::propose_edit(
        store,
        author,
        note_arg(store, args)?,
        trim(summary),
        &edits,
        &marks,
        run,
    )?;
    let mut result = shown(&p, client);
    result["next"] = json!(
        "Nothing has changed yet. The owner previews and accepts or rejects it in Marklore; check with get_proposal."
    );
    Ok(result)
}

pub(crate) fn text_block(text: String) -> Value {
    json!({"type": "text", "text": text})
}

pub(crate) fn open_note(access: &Access, args: &Value) -> Result<(Note, Content)> {
    access.open()?;
    let note = access.locate(text(&args["note"], "note", 1024, true, false)?, true)?;
    let content = access.content(&note)?;
    Ok((note, content))
}

/// The content blocks of a tool's answer.
pub(crate) fn call(
    name: &str,
    store: &Store,
    args: &Value,
    author: Author<'_>,
    run: Option<&str>,
) -> Result<Vec<Value>> {
    let blocks = |answer: Value| -> Result<Vec<Value>> {
        Ok(vec![text_block(serde_json::to_string_pretty(&answer)?)])
    };
    match name {
        "list_libraries" | "list_notes" | "search_notes" | "read_note" | "read_images" | "get_marks"
        | "get_context" => Access::by_choice_in_force(store, |access| {
            if name == "read_images" {
                pictures::read_images(access, args)
            } else {
                blocks(read(name, access, store, args, run)?)
            }
        }),
        _ => blocks(answer(name, store, args, author, run)?),
    }
}

/// The answer of a tool that only reads, by the choice of `access`.
fn read(name: &str, access: &Access, store: &Store, args: &Value, run: Option<&str>) -> Result<Value> {
    match name {
        "list_libraries" => {
            access.open()?;
            Ok(json!(
                access
                    .libraries
                    .iter()
                    .map(|lib| json!({
                        "library": lib.name, "folder": lib.path
                    }))
                    .collect::<Vec<_>>()
            ))
        }
        "list_notes" => list_notes(access, args),
        "search_notes" => search_notes(access, args),
        "read_note" => {
            let (note, content) = open_note(access, args)?;
            let mut result = json!({"note": note.name, "version": content.version(), "modified": content.modified, "text": content.prepared.text()});
            pictures::describe(&mut result, access, &note.file, content.prepared.text());
            Ok(result)
        }
        "get_marks" => {
            let only = if let Some(note) = args.get("note") {
                access.open()?;
                Some(access.locate(text(note, "note", 1024, true, false)?, true)?)
            } else {
                None
            };
            let marks = marks_view(store, access, run, only.as_ref(), &mut HashMap::new())?;
            if marks.is_empty() {
                Ok(json!({"marks": [], "note": "The owner has no marks for you now."}))
            } else {
                Ok(json!({"marks": marks}))
            }
        }
        "get_context" => context(access, store, run),
        _ => unreachable!("call names the tools that only read"),
    }
}

/// The answer of a tool that writes, or that tells of proposals alone.
fn answer(
    name: &str,
    store: &Store,
    args: &Value,
    author: Author<'_>,
    run: Option<&str>,
) -> Result<Value> {
    let client = author.client;
    if matches!(name, "propose_edit" | "propose_note")
        && let Some(run) = run
        && let Ok(Some(run)) = store.get_run(run)
        && run["status"] != "running"
    {
        return Err("The owner's Marklore has ended this background run. Nothing was proposed.".into());
    }
    match name {
        "propose_edit" => propose_edit(store, args, author, run),
        "propose_note" => {
            let summary = text(&args["summary"], "summary", 300, true, false)?;
            let content = text(&args["text"], "text", MAX_WRITE, true, false)?;
            let p = review::propose_note(
                store,
                author,
                note_arg(store, args)?,
                trim(summary),
                content,
            )?;
            let mut result = shown(&p, client);
            result["next"] = json!(
                "Nothing is written yet. The owner previews and accepts or rejects it in Marklore; check with get_proposal."
            );
            Ok(result)
        }
        "list_proposals" => {
            let at = now();
            let (mut waiting, mut decided): (Vec<_>, Vec<_>) = store
                .list_proposals(at)?
                .into_iter()
                .partition(|p| p["status"] == "pending" && !is_lapsed(p, at));
            if truthy(&args["include_decided"]) {
                fn decision_time(p: &Value) -> &str {
                    p["decided"]
                        .as_str()
                        .filter(|s| !s.is_empty())
                        .unwrap_or_else(|| string(&p["created"]))
                }
                decided.sort_by(|a, b| decision_time(b).cmp(decision_time(a)));
                waiting.extend(decided);
            }
            Ok(json!(
                waiting.iter().map(|p| shown(p, client)).collect::<Vec<_>>()
            ))
        }
        "get_proposal" | "withdraw_proposal" => {
            let id = text(&args["id"], "id", 100, true, false)?;
            let p = store.get_proposal(id)?.ok_or_else(|| {
                if name == "get_proposal" {
                    format!("There is no proposal {id} (decided ones are kept for a month).")
                } else {
                    format!("There is no proposal {id}.")
                }
            })?;
            if name == "get_proposal" {
                return Ok(shown(&p, client));
            }
            if p["client"] != client {
                return Err(format!(
                    "Proposal {id} was made by {}; only it can withdraw it.",
                    string(&p["client"])
                )
                .into());
            }
            let p = store.change_proposal(id, now(), |p| {
                p["status"] = json!("withdrawn");
                Ok(())
            })?;
            Ok(shown(&p, client))
        }
        "reply_mark" => {
            let id = text(&args["mark_id"], "mark_id", 100, true, false)?;
            let answer = text(&args["text"], "text", 2000, true, false)?;
            let missing = || format!("There is no mark {id} for you.");
            let (file, _) = workable(store, run)?
                .into_iter()
                .find(|(_, m)| m["id"] == id)
                .ok_or_else(missing)?;
            store.change_marks(&file, |marks| {
                let m = marks
                    .iter_mut()
                    .find(|m| m["id"] == id)
                    .ok_or_else(missing)?;
                m["answer"] = json!({"by": client, "text": trim(answer), "at": timestamp(now())});
                Ok(())
            })?;
            Ok(json!({"mark_id": id, "status": "replied"}))
        }
        _ => unreachable!("server checks advertised tool name"),
    }
}

#[cfg(test)]
mod tests {
    use super::cap;

    #[test]
    fn cap_does_not_split_emoji_on_utf16_limit() {
        let text = format!("{}😀tail", "a".repeat(5));
        assert_eq!(cap(&text, 6), "aaaaa…");
        assert_eq!(cap(&text, 7), "aaaaa😀…");
        assert_eq!(cap("short", 10), "short");
    }
}
