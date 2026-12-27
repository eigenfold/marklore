//! Owner-side decisions. MCP exposes proposal creation and withdrawal.

use std::{
    io::Write,
    path::{Path, PathBuf},
};

use serde_json::{Value, json};

use crate::{
    anchors::locate_anchor,
    edits::{self, Edit, EditError, Reason},
    library::{Access, Content, Note},
    store::{Result, Store, now, persist, string},
};

pub struct Author<'a> {
    pub client: &'a str,
    pub session: Option<&'a str>,
}

pub fn propose_edit(
    store: &Store,
    author: Author<'_>,
    note: &str,
    summary: &str,
    edits: &[Edit],
    marks: &[&str],
    run: Option<&str>,
) -> Result<Value> {
    if edits.is_empty() || edits.len() > edits::MAX_EDITS {
        return Err(format!("edits must hold 1 to {} edits.", edits::MAX_EDITS).into());
    }
    // Only this reads the note, so only this is made again: what follows
    // writes, and tells nothing of it.
    let (found, version, touched) = Access::by_choice_in_force(store, |access| {
        let found = access.locate(note, true)?;
        let content = access.content(&found)?;
        let changes = edits::locate(&content.text, edits)?;
        let mut touched = vec![Vec::new(); edits.len()];
        if !marks.is_empty() {
            let here = store.marks_of(&found.file)?;
            let stray: Vec<_> = marks
                .iter()
                .copied()
                .filter(|id| {
                    !here["marks"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .any(|m| m["id"] == *id)
                })
                .collect();
            if !stray.is_empty() {
                let what = if stray.len() == 1 {
                    "is not a mark"
                } else {
                    "are not marks"
                };
                return Err(format!(
                    "{} {what} on {}. Nothing was proposed.",
                    stray.join(", "),
                    found.name
                )
                .into());
            }
            for mark in here["marks"].as_array().into_iter().flatten() {
                if !marks.contains(&string(&mark["id"])) {
                    continue;
                }
                let [quote, prefix, suffix] = ["quote", "prefix", "suffix"].map(|key| string(&mark[key]));
                let Some(span) = locate_anchor(&content.text, quote, prefix, suffix) else {
                    continue;
                };
                for change in &changes {
                    if span.start < change.range.end && change.range.start < span.end {
                        touched[change.edit].push(mark["id"].clone());
                    }
                }
            }
        }
        Ok((found, content.version(), touched))
    })?;
    let mut p = json!({"kind": "edit", "client": author.client, "session": author.session});
    if let Some(run) = run {
        p["run"] = json!(run);
    }
    if !marks.is_empty() {
        let mut unique = Vec::new();
        for &id in marks {
            if !unique.contains(&id) {
                unique.push(id);
            }
        }
        p["marks"] = json!(unique);
        // For each edit the marks whose passage it changes, while both can be
        // found in the same text: a review with mixed results needs it.
        p["touched"] = json!(touched);
    }
    p["summary"] = json!(summary.trim());
    p["note"] = json!(found.name);
    p["file"] = json!(found.file);
    p["version"] = json!(version);
    p["edits"] = json!(
        edits
            .iter()
            .map(|e| json!({
                "old_text": edits::unix(&e.old_text),
                "new_text": edits::unix(&e.new_text),
            }))
            .collect::<Vec<_>>()
    );
    let p = store.create_proposal(p, now())?;
    if !marks.is_empty() {
        store.change_marks(&found.file, |here| {
            for m in here {
                if marks.contains(&string(&m["id"])) {
                    m["proposal"] = p["id"].clone();
                }
            }
            Ok(())
        })?;
    }
    Ok(p)
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;

    const PLAN: &str = "# Plan\n\nWrite the draft.\n\nSend it on Friday.\n";

    fn fixture() -> Result<(tempfile::TempDir, Store, std::path::PathBuf)> {
        let dir = tempfile::tempdir()?;
        // Canonical, as Marklore opens a library root.
        let notes = crate::library::real(dir.path())?.join("Notes");
        fs::create_dir(&notes)?;
        let file = notes.join("Plan.md");
        fs::write(&file, PLAN)?;
        let store = Store::new(dir.path().join("data"));
        store.write_access(&json!({"libraries":[{"path": notes}]}))?;
        Ok((dir, store, file))
    }

    fn author() -> Author<'static> {
        Author {
            client: "claude-code",
            session: None,
        }
    }

    fn propose(store: &Store) -> Result<Value> {
        propose_edit(
            store,
            author(),
            "Notes/Plan.md",
            "Two changes",
            &[
                Edit {
                    old_text: "Write the draft.".into(),
                    new_text: "Write the first draft.".into(),
                },
                Edit {
                    old_text: "on Friday".into(),
                    new_text: "on Thursday".into(),
                },
            ],
            &[],
            None,
        )
    }

    #[test]
    fn one_edit_at_a_time_records_prior_decisions() -> Result<()> {
        let (_dir, store, file) = fixture()?;
        let proposal = propose(&store)?;
        let id = string(&proposal["id"]);
        let result = decide(
            &store,
            id,
            Decision::One(1, Verdict::Reject),
            Feedback::default(),
            None,
        )?;
        assert_eq!(result["results"], json!(["pending", "rejected"]));
        assert_eq!(result["status"], "pending");
        assert!(
            decide(
                &store,
                id,
                Decision::One(1, Verdict::Accept),
                Feedback::default(),
                None
            )
            .is_err()
        );
        let result = decide(
            &store,
            id,
            Decision::One(0, Verdict::Accept),
            Feedback::default(),
            None,
        )?;
        assert_eq!(result["status"], "accepted");
        assert_eq!(result["saved"], true);
        assert_eq!(result["results"], json!(["accepted", "rejected"]));
        assert_eq!(
            fs::read_to_string(file)?,
            PLAN.replace("the draft", "the first draft")
        );
        Ok(())
    }

    #[test]
    fn only_marks_an_accepted_change_answers_go_after_mixed_results() -> Result<()> {
        let (_dir, store, file) = fixture()?;
        let marks = ["draft", "day", "title", "both"];
        store.change_marks(&file, |here| {
            for (id, quote) in marks.into_iter().zip(["the draft", "on Friday", "# Plan", "draft.\n\nSend it on"]) {
                here.push(json!({"id": id, "quote": quote, "text": format!("About {id}")}));
            }
            Ok(())
        })?;
        let edits = [
            Edit { old_text: "Write the draft.".into(), new_text: "Write the first draft.".into() },
            Edit { old_text: "on Friday".into(), new_text: "on Thursday".into() },
        ];
        let suggest = |marks: &[&str]| propose_edit(&store, author(), "Notes/Plan.md", "Two changes", &edits, marks, None);
        let first = suggest(&marks)?;
        let id = string(&first["id"]);
        assert_eq!(store.marks_of(&file)?["marks"][3]["proposal"], first["id"]);
        decide(&store, id, Decision::One(1, Verdict::Reject), Feedback::default(), None)?;
        decide(&store, id, Decision::One(0, Verdict::Accept), Feedback::default(), None)?;
        assert_eq!(
            store.marks_of(&file)?["marks"],
            json!([
                {"id": "day", "quote": "on Friday", "text": "About day"},
                {"id": "title", "quote": "# Plan", "text": "About title"},
                {"id": "both", "quote": "draft.\n\nSend it on", "text": "About both"},
            ])
        );
        fs::write(&file, PLAN)?;
        let second = suggest(&marks[1..])?;
        decide(
            &store,
            string(&second["id"]),
            Decision::Finished(&[Verdict::Accept, Verdict::Accept]),
            Feedback::default(),
            None,
        )?;
        assert_eq!(store.marks_of(&file)?["marks"], json!([]));
        Ok(())
    }

    #[test]
    fn rejecting_the_rest_keeps_an_unsaved_acceptance() -> Result<()> {
        let (_dir, store, file) = fixture()?;
        let proposal = propose(&store)?;
        let id = string(&proposal["id"]);
        let mut draft = format!("{PLAN}\nOwner's own paragraph.\n");
        decide(
            &store,
            id,
            Decision::One(0, Verdict::Accept),
            Feedback::default(),
            Some(&mut draft),
        )?;
        let result = decide(
            &store,
            id,
            Decision::Whole(Verdict::Reject),
            Feedback::default(),
            None,
        )?;
        assert_eq!(result["status"], "accepted");
        assert_eq!(result["saved"], false);
        assert_eq!(result["results"], json!(["accepted", "rejected"]));
        assert!(draft.contains("the first draft") && draft.contains("Owner's own paragraph."));
        assert_eq!(fs::read_to_string(file)?, PLAN);
        let other = propose(&store)?;
        let rejected = decide(
            &store,
            string(&other["id"]),
            Decision::Whole(Verdict::Reject),
            Feedback::default(),
            None,
        )?;
        assert_eq!(rejected["status"], "rejected");
        assert!(rejected.get("results").is_none());
        Ok(())
    }

    #[test]
    fn finished_review_decides_all_edits_and_preserves_prior_results() -> Result<()> {
        let (_dir, store, file) = fixture()?;
        let first = propose(&store)?;
        let id = string(&first["id"]);
        assert!(
            decide(
                &store,
                id,
                Decision::Finished(&[Verdict::Accept]),
                Feedback::default(),
                None
            )
            .is_err()
        );
        let reasons = [Some("Keep that sentence."), None];
        let result = decide(
            &store,
            id,
            Decision::Finished(&[Verdict::Reject, Verdict::Accept]),
            Feedback {
                reasons: Some(&reasons),
                owner_note: Some("Thanks."),
                ..Feedback::default()
            },
            None,
        )?;
        assert_eq!(result["results"], json!(["rejected", "accepted"]));
        assert_eq!(result["saved"], true);
        assert_eq!(result["reasons"][0], "Keep that sentence.");
        assert_eq!(result["ownerNote"], "Thanks.");
        assert_eq!(
            fs::read_to_string(&file)?,
            PLAN.replace("Friday", "Thursday")
        );
        fs::write(&file, PLAN)?;
        let second = propose(&store)?;
        let id = string(&second["id"]);
        let mut draft = PLAN.to_owned();
        decide(
            &store,
            id,
            Decision::One(1, Verdict::Accept),
            Feedback::default(),
            Some(&mut draft),
        )?;
        let result = decide(
            &store,
            id,
            Decision::Finished(&[Verdict::Reject, Verdict::Reject]),
            Feedback::default(),
            None,
        )?;
        assert_eq!(result["status"], "accepted");
        assert_eq!(result["results"], json!(["rejected", "accepted"]));
        assert_eq!(result["saved"], false);
        Ok(())
    }

    #[test]
    fn accepts_new_notes_without_clobbering_and_revalidates_edits() -> Result<()> {
        let (_dir, store, file) = fixture()?;
        let new = propose_note(&store, author(), "Notes/New.md", "New", "# New\r\n")?;
        let target = file.with_file_name("New.md");
        assert!(!target.exists());
        let result = decide(
            &store,
            string(&new["id"]),
            Decision::Whole(Verdict::Accept),
            Feedback::default(),
            None,
        )?;
        assert_eq!(result["status"], "accepted");
        assert_eq!(fs::read_to_string(target)?, "# New\n");
        let copied = propose_note(&store, author(), "Notes/Copy.md", "Copy", "# Copy\n")?;
        let target = file.with_file_name("Copy.md");
        fs::write(&target, "Owner's new note.")?;
        let result = decide(
            &store,
            string(&copied["id"]),
            Decision::Whole(Verdict::Accept),
            Feedback::default(),
            None,
        )?;
        assert_eq!(result["status"], "failed");
        assert_eq!(fs::read_to_string(target)?, "Owner's new note.");
        let edit = propose(&store)?;
        let changed = PLAN.replace("the draft", "the outline");
        fs::write(&file, &changed)?;
        let result = decide(
            &store,
            string(&edit["id"]),
            Decision::Whole(Verdict::Accept),
            Feedback::default(),
            None,
        )?;
        assert_eq!(result["status"], "failed");
        assert_eq!(
            result["error"],
            "Not applied: the old text is no longer in the note (edit 1). Read the note again and propose anew."
        );
        assert_eq!(fs::read_to_string(file)?, changed);
        Ok(())
    }

    #[test]
    fn owner_app_saves_and_creates_notes_itself() -> Result<()> {
        let (_dir, store, file) = fixture()?;
        let edit = propose(&store)?;
        let mut draft = PLAN.to_owned();
        let result = decide(
            &store,
            string(&edit["id"]),
            Decision::Finished(&[Verdict::Accept, Verdict::Reject]),
            Feedback {
                saved: true,
                ..Feedback::default()
            },
            Some(&mut draft),
        )?;
        assert_eq!(result["saved"], true);
        assert_eq!(fs::read_to_string(&file)?, PLAN);
        assert_eq!(draft, PLAN.replace("the draft", "the first draft"));
        let new = propose_note(&store, author(), "Notes/New.md", "New", "# New\n")?;
        let result = decide(
            &store,
            string(&new["id"]),
            Decision::Created,
            Feedback::default(),
            None,
        )?;
        assert_eq!((&result["status"], &result["saved"]), (&json!("accepted"), &json!(true)));
        assert!(!file.with_file_name("New.md").exists());
        Ok(())
    }

    #[test]
    fn accepted_edit_preserves_bom_and_line_endings() -> Result<()> {
        let (_dir, store, file) = fixture()?;
        let encode = |text: &str| {
            [0xff, 0xfe]
                .into_iter()
                .chain(
                    text.replace('\n', "\r\n")
                        .encode_utf16()
                        .flat_map(u16::to_le_bytes),
                )
                .collect::<Vec<_>>()
        };
        fs::write(&file, encode(PLAN))?;
        let edit = propose(&store)?;
        decide(
            &store,
            string(&edit["id"]),
            Decision::Whole(Verdict::Accept),
            Feedback::default(),
            None,
        )?;
        assert_eq!(
            fs::read(file)?,
            encode(
                &PLAN
                    .replace("the draft", "the first draft")
                    .replace("Friday", "Thursday")
            )
        );
        Ok(())
    }

    #[test]
    fn check_proposal_access_rejects_out_of_ai_libraries_and_excluded() -> Result<()> {
        let (_dir, store, file) = fixture()?;
        let prop = propose(&store)?;
        let pid = string(&prop["id"]).to_owned();
        assert_eq!(check_proposal_access(&store, &pid)?, file);

        let notes = file.parent().unwrap().to_path_buf();
        store.write_access(&json!({"libraries": [{"path": notes}], "excluded": [file]}))?;
        let err_excl = check_proposal_access(&store, &pid).unwrap_err().to_string();
        assert!(err_excl.contains("not open to AI"), "unexpected err: {err_excl}");

        store.write_access(&json!({"libraries": []}))?;
        let err_no_lib = check_proposal_access(&store, &pid).unwrap_err().to_string();
        assert!(err_no_lib.contains("has not opened any library"), "unexpected err: {err_no_lib}");
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn an_edit_is_not_written_where_a_swapped_folder_leads() -> Result<()> {
        let (_dir, store, file) = fixture()?;
        let notes = file.parent().unwrap();
        let (folder, outside) = (notes.join("Sub"), notes.with_file_name("Outside"));
        for folder in [&folder, &outside] {
            fs::create_dir(folder)?;
            fs::write(folder.join("Plan.md"), PLAN)?;
        }
        let access = Access::load(&store)?;
        let found = access.locate("Notes/Sub/Plan.md", true)?;
        let content = access.content(&found)?;
        // The note there now reads the same, but it is not the one checked.
        fs::rename(&folder, notes.join("Moved"))?;
        std::os::unix::fs::symlink(&outside, &folder)?;
        assert!(write_note(&found, b"changed\n", Some((&access, &content))).is_err());
        for note in [outside.join("Plan.md"), notes.join("Moved/Plan.md")] {
            assert_eq!(fs::read_to_string(note)?, PLAN);
        }
        Ok(())
    }

    #[test]
    fn an_edit_is_not_written_over_a_note_that_changed() -> Result<()> {
        let (_dir, store, file) = fixture()?;
        let access = Access::load(&store)?;
        let found = access.locate("Notes/Plan.md", true)?;
        let content = access.content(&found)?;
        fs::write(&file, "changed meanwhile\n")?;
        assert!(write_note(&found, b"changed\n", Some((&access, &content))).is_err());
        assert_eq!(fs::read_to_string(&file)?, "changed meanwhile\n");
        let content = access.content(&found)?;
        write_note(&found, b"changed\n", Some((&access, &content)))?;
        assert_eq!(fs::read_to_string(&file)?, "changed\n");
        Ok(())
    }
}

pub fn propose_note(
    store: &Store,
    author: Author<'_>,
    note: &str,
    summary: &str,
    text: &str,
) -> Result<Value> {
    let found = Access::by_choice_in_force(store, |access| access.locate(note, false))?;
    store.create_proposal(
        json!({
            "kind": "note", "client": author.client, "session": author.session,
            "summary": summary.trim(), "note": found.name, "file": found.file,
            "text": edits::unix(text),
        }),
        now(),
    )
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Verdict {
    Accept,
    Reject,
}

impl Verdict {
    fn status(self) -> &'static str {
        match self {
            Self::Accept => "accepted",
            Self::Reject => "rejected",
        }
    }
}

pub enum Decision<'a> {
    Whole(Verdict),
    One(usize, Verdict),
    Finished(&'a [Verdict]),
    Failed(&'a str),
    /// A new note the owner's app created itself (through its own save):
    /// accepted, nothing written here.
    Created,
}

#[derive(Default)]
pub struct Feedback<'a> {
    pub reasons: Option<&'a [Option<&'a str>]>,
    pub owner_note: Option<&'a str>,
    /// With a draft: the owner's app saved the accepted edits itself.
    pub saved: bool,
}

fn limited(text: &str, max: usize) -> String {
    String::from_utf16_lossy(&text.encode_utf16().take(max).collect::<Vec<_>>())
}

fn failure(p: &mut Value, error: &str) {
    p["status"] = json!("failed");
    p["error"] = json!(limited(error, 500));
}

/// Why a proposal's edits no longer apply, as the AI reads it.
pub fn stale(error: EditError, index: usize) -> String {
    let reason = match error.reason {
        Reason::Empty => "an edit has no old text",
        Reason::Unchanged => "an edit changes nothing",
        Reason::Missing => "the old text is no longer in the note",
        Reason::Ambiguous(_) => "the old text now occurs more than once",
        Reason::Overlap => "two edits overlap",
    };
    format!(
        "Not applied: {reason} (edit {}). Read the note again and propose anew.",
        index + 1
    )
}

/// Writes `bytes` as `note`: a new one, or one read before as `base`, which
/// is read again the same checked way just before it is replaced.
fn write_note(note: &Note, bytes: &[u8], base: Option<(&Access, &Content)>) -> Result<()> {
    let folder = note.file.parent().ok_or("The note has no parent folder.")?;
    let mut temp = tempfile::Builder::new()
        .prefix(".marklore-ai-")
        .suffix(".tmp")
        .tempfile_in(folder)?;
    temp.write_all(bytes)?;
    if let Some((access, base)) = base {
        let now = access.content(note)?;
        if now.permissions.readonly() {
            return Err("The note is read-only.".into());
        }
        if now.bytes != base.bytes {
            return Err("The note changed on disk during review.".into());
        }
        temp.as_file().set_permissions(now.permissions)?;
        persist(temp, &note.file)?;
    } else {
        temp.persist_noclobber(&note.file).map_err(|e| e.error)?;
    }
    Ok(())
}

/// Verifies that a pending proposal's target note is still permitted by AI
/// library/exclusion settings before the UI mutates the editor or disk, and
/// returns the note's path as it was checked.
pub fn check_proposal_access(store: &Store, id: &str) -> Result<PathBuf> {
    let p = store
        .get_proposal(id)?
        .ok_or_else(|| format!("There is no proposal {id}."))?;
    let status = if crate::store::is_lapsed(&p, now()) {
        "lapsed"
    } else {
        string(&p["status"])
    };
    if status != "pending" {
        return Err(format!("Proposal {id} is already {status}.").into());
    }
    let is_edit = p["kind"] == "edit";
    Ok(Access::load(store)?.locate(string(&p["file"]), is_edit)?.file)
}

/// Decide against current text. A supplied draft receives the edit after
/// the decision is stored, and the proposal reports it as unsaved.
pub fn decide(
    store: &Store,
    id: &str,
    decision: Decision<'_>,
    feedback: Feedback<'_>,
    draft: Option<&mut String>,
) -> Result<Value> {
    const INVALID: &str = "Invalid operation";
    let mut revised = None;
    let p = store.change_proposal(id, now(), |p| {
        if let Decision::Failed(error) = decision {
            failure(p, error);
            return Ok(());
        }
        let is_edit = p["kind"] == "edit";
        if !is_edit && p["kind"] != "note" {
            return Err(INVALID.into());
        }
        let edits: Vec<_> = if is_edit {
            p["edits"]
                .as_array()
                .ok_or(INVALID)?
                .iter()
                .map(|e| Edit {
                    old_text: string(&e["old_text"]).to_owned(),
                    new_text: string(&e["new_text"]).to_owned(),
                })
                .collect()
        } else {
            Vec::new()
        };
        let count = if is_edit { edits.len() } else { 1 };
        let prior = p["results"].as_array();
        if prior.is_some_and(|r| r.len() != count) {
            return Err(INVALID.into());
        }
        let mut results: Vec<_> = (0..count)
            .map(|i| prior.map_or("pending", |r| string(&r[i])))
            .collect();
        let waiting: Vec<_> = (0..count).filter(|&i| results[i] == "pending").collect();
        let (mut apply, mut keep_results) = (Vec::new(), prior.is_some());
        for &i in &waiting {
            let verdict = match decision {
                Decision::Whole(v) => v,
                Decision::Created if !is_edit => Verdict::Accept,
                Decision::One(index, v) if index == i => v,
                Decision::One(..) => continue,
                Decision::Finished(v) if is_edit && v.len() == count => v[i],
                _ => return Err(INVALID.into()),
            };
            results[i] = verdict.status();
            if verdict == Verdict::Accept {
                apply.push(i);
            }
        }
        if let Decision::One(index, _) = decision {
            if !is_edit || !waiting.contains(&index) {
                return Err(INVALID.into());
            }
            keep_results = true;
        }
        keep_results |= matches!(decision, Decision::Finished(_));
        let reasons = if let Some(reasons) = feedback.reasons {
            if !is_edit || reasons.len() != count {
                return Err(INVALID.into());
            }
            reasons
                .iter()
                .map(|r| r.map(|r| limited(r.trim(), 1000)).filter(|r| !r.is_empty()))
                .collect::<Vec<_>>()
        } else {
            Vec::new()
        };
        let status = if results.contains(&"pending") {
            "pending"
        } else if results.contains(&"accepted") {
            "accepted"
        } else {
            "rejected"
        };
        let results = keep_results.then(|| json!(results));
        if !apply.is_empty() && matches!(decision, Decision::Created) {
            p["saved"] = json!(true);
        } else if !apply.is_empty() {
            let access = Access::load(store)?;
            let found = match access.locate(string(&p["file"]), is_edit) {
                Ok(found) => found,
                Err(error) => {
                    failure(p, &error.to_string());
                    return Ok(());
                }
            };
            if is_edit {
                let content = if draft.is_none() {
                    Some(access.content(&found)?)
                } else {
                    None
                };
                let current = draft
                    .as_deref()
                    .or_else(|| content.as_ref().map(|c| &c.text))
                    .unwrap();
                let current = edits::unix(current);
                let pending: Vec<_> = waiting.iter().map(|&i| edits[i].clone()).collect();
                let changes = match edits::locate(&current, &pending) {
                    Ok(changes) => changes,
                    Err(error) => {
                        let i = waiting[error.edit];
                        failure(p, &stale(error, i));
                        return Ok(());
                    }
                };
                let accepted: Vec<_> = changes
                    .into_iter()
                    .filter(|c| apply.contains(&waiting[c.edit]))
                    .collect();
                let after = edits::apply(&current, &accepted);
                if let Some(content) = &content {
                    write_note(&found, &content.encode(&after), Some((&access, content)))?;
                } else {
                    revised = Some(after);
                }
            } else {
                write_note(&found, string(&p["text"]).as_bytes(), None)?;
            }
            p["saved"] =
                json!((!is_edit || draft.is_none() || feedback.saved) && p["saved"] != false);
        }
        p["status"] = json!(status);
        if let Some(results) = results {
            p["results"] = results;
        }
        if reasons.iter().any(Option::is_some) {
            p["reasons"] = json!(reasons);
        }
        if let Some(note) = feedback.owner_note.map(str::trim).filter(|s| !s.is_empty()) {
            p["ownerNote"] = json!(limited(note, 2000));
        }
        Ok(())
    })?;
    if let (Some(draft), Some(revised)) = (draft, revised) {
        *draft = revised;
    }
    if p["status"] == "accepted" && p["marks"].as_array().is_some_and(|marks| !marks.is_empty()) {
        let _ = store.change_marks(Path::new(string(&p["file"])), |marks| {
            marks.retain_mut(|m| {
                if m["proposal"] != id {
                    return true;
                }
                if answered(&p, &m["id"]) {
                    return false;
                }
                if let Some(m) = m.as_object_mut() {
                    m.remove("proposal");
                }
                true
            });
            Ok(())
        });
    }
    Ok(p)
}

/// Whether an accepted proposal has done what a mark asks for. Once a change
/// was refused, that holds only for a mark all of whose changes were accepted.
fn answered(p: &Value, mark: &Value) -> bool {
    let results = p["results"].as_array().map(Vec::as_slice).unwrap_or_default();
    if results.iter().all(|r| r == "accepted") {
        return true;
    }
    let touched = p["touched"].as_array().map(Vec::as_slice).unwrap_or_default();
    let mut changes = touched
        .iter()
        .zip(results)
        .filter(|(marks, _)| marks.as_array().is_some_and(|marks| marks.contains(mark)))
        .peekable();
    changes.peek().is_some() && changes.all(|(_, result)| result == "accepted")
}
