//! Owner-side decisions. MCP exposes proposal creation and withdrawal.

use std::path::{Path, PathBuf};

use serde_json::{Value, json};

use crate::{
    anchors::{locate_anchor, utf16_prefix},
    edits::{self, Edit, EditError, PreparedNote, Reason},
    library::Access,
    store::{Result, Store, now, string},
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
        let mut draft = PLAN.to_owned();
        let result = decide(&store, id, Decision::RejectOne(1), Feedback::default())?;
        assert_eq!(result["results"], json!(["pending", "rejected"]));
        assert_eq!(result["status"], "pending");
        assert!(decide(&store, id, Decision::AcceptOne(1, &mut draft), Feedback::default()).is_err());
        let result = decide(
            &store,
            id,
            Decision::AcceptOne(0, &mut draft),
            Feedback { saved: true, ..Feedback::default() },
        )?;
        assert_eq!(result["status"], "accepted");
        assert_eq!(result["saved"], true);
        assert_eq!(result["results"], json!(["accepted", "rejected"]));
        assert_eq!(draft, PLAN.replace("the draft", "the first draft"));
        assert_eq!(fs::read_to_string(file)?, PLAN);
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
        let mut draft = PLAN.to_owned();
        decide(&store, id, Decision::RejectOne(1), Feedback::default())?;
        decide(&store, id, Decision::AcceptOne(0, &mut draft), Feedback::default())?;
        assert_eq!(
            store.marks_of(&file)?["marks"],
            json!([
                {"id": "day", "quote": "on Friday", "text": "About day"},
                {"id": "title", "quote": "# Plan", "text": "About title"},
                {"id": "both", "quote": "draft.\n\nSend it on", "text": "About both"},
            ])
        );
        let second = suggest(&marks[1..])?;
        let mut draft2 = PLAN.to_owned();
        decide(
            &store,
            string(&second["id"]),
            Decision::Finished(&[Verdict::Accept, Verdict::Accept], Some(&mut draft2)),
            Feedback::default(),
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
        decide(&store, id, Decision::AcceptOne(0, &mut draft), Feedback::default())?;
        let result = decide(&store, id, Decision::Reject, Feedback::default())?;
        assert_eq!(result["status"], "accepted");
        assert_eq!(result["saved"], false);
        assert_eq!(result["results"], json!(["accepted", "rejected"]));
        assert!(draft.contains("the first draft") && draft.contains("Owner's own paragraph."));
        assert_eq!(fs::read_to_string(file)?, PLAN);
        let other = propose(&store)?;
        let rejected = decide(&store, string(&other["id"]), Decision::Reject, Feedback::default())?;
        assert_eq!(rejected["status"], "rejected");
        assert!(rejected.get("results").is_none());
        Ok(())
    }

    #[test]
    fn finished_review_decides_all_edits_and_preserves_prior_results() -> Result<()> {
        let (_dir, store, file) = fixture()?;
        let first = propose(&store)?;
        let id = string(&first["id"]);
        let mut draft = PLAN.to_owned();
        assert!(
            decide(&store, id, Decision::Finished(&[Verdict::Accept], Some(&mut draft)), Feedback::default())
                .is_err()
        );
        let reasons = [Some("Keep that sentence."), None];
        let result = decide(
            &store,
            id,
            Decision::Finished(&[Verdict::Reject, Verdict::Accept], Some(&mut draft)),
            Feedback {
                reasons: Some(&reasons),
                owner_note: Some("Thanks."),
                saved: true,
            },
        )?;
        assert_eq!(result["results"], json!(["rejected", "accepted"]));
        assert_eq!(result["saved"], true);
        assert_eq!(result["reasons"][0], "Keep that sentence.");
        assert_eq!(result["ownerNote"], "Thanks.");
        assert_eq!(draft, PLAN.replace("Friday", "Thursday"));
        assert_eq!(fs::read_to_string(&file)?, PLAN);
        let second = propose(&store)?;
        let id = string(&second["id"]);
        let mut draft2 = PLAN.to_owned();
        decide(&store, id, Decision::AcceptOne(1, &mut draft2), Feedback::default())?;
        let result = decide(
            &store,
            id,
            Decision::Finished(&[Verdict::Reject, Verdict::Reject], None),
            Feedback::default(),
        )?;
        assert_eq!(result["status"], "accepted");
        assert_eq!(result["results"], json!(["rejected", "accepted"]));
        assert_eq!(result["saved"], false);
        Ok(())
    }

    #[test]
    fn refuses_direct_writes_and_revalidates_edits() -> Result<()> {
        let (_dir, store, file) = fixture()?;
        let new = propose_note(&store, author(), "Notes/New.md", "New", "# New\r\n")?;
        let target = file.with_file_name("New.md");
        let mut unused = String::new();
        assert!(decide(&store, string(&new["id"]), Decision::AcceptAll(&mut unused), Feedback::default()).is_err());
        assert!(!target.exists());
        let edit = propose(&store)?;
        assert!(
            decide(
                &store,
                string(&edit["id"]),
                Decision::Finished(&[Verdict::Accept, Verdict::Accept], None),
                Feedback::default(),
            )
            .is_err()
        );
        let mut changed = PLAN.replace("the draft", "the outline");
        let result = decide(&store, string(&edit["id"]), Decision::AcceptAll(&mut changed), Feedback::default())?;
        assert_eq!(result["status"], "failed");
        assert_eq!(
            result["error"],
            "Not applied: the old text is no longer in the note (edit 1). Read the note again and propose anew."
        );
        assert_eq!(changed, PLAN.replace("the draft", "the outline"));
        assert_eq!(fs::read_to_string(file)?, PLAN);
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
            Decision::Finished(&[Verdict::Accept, Verdict::Reject], Some(&mut draft)),
            Feedback { saved: true, ..Feedback::default() },
        )?;
        assert_eq!(result["saved"], true);
        assert_eq!(fs::read_to_string(&file)?, PLAN);
        assert_eq!(draft, PLAN.replace("the draft", "the first draft"));
        let new = propose_note(&store, author(), "Notes/New.md", "New", "# New\n")?;
        let result = decide(&store, string(&new["id"]), Decision::Created, Feedback::default())?;
        assert_eq!((&result["status"], &result["saved"]), (&json!("accepted"), &json!(true)));
        assert!(!file.with_file_name("New.md").exists());
        Ok(())
    }

    #[test]
    fn accepted_edit_preserves_bom_and_line_endings() -> Result<()> {
        let (_dir, store, file) = fixture()?;
        let mut raw = format!("\u{feff}{}", PLAN.replace('\n', "\r\n"));
        fs::write(&file, raw.as_bytes())?;
        let edit = propose_edit(
            &store,
            author(),
            "Notes/Plan.md",
            "First line and body",
            &[
                Edit { old_text: "# Plan".into(), new_text: "# Updated Plan".into() },
                Edit { old_text: "Write the draft.".into(), new_text: "Write the first draft.".into() },
            ],
            &[],
            None,
        )?;
        decide(&store, string(&edit["id"]), Decision::AcceptAll(&mut raw), Feedback { saved: true, ..Feedback::default() })?;
        assert_eq!(
            raw,
            format!(
                "\u{feff}{}",
                PLAN.replace("# Plan", "# Updated Plan")
                    .replace("the draft", "the first draft")
                    .replace('\n', "\r\n")
            )
        );
        // UTF-16LE is refused everywhere.
        let utf16: Vec<u8> = [0xff, 0xfe]
            .into_iter()
            .chain(PLAN.encode_utf16().flat_map(u16::to_le_bytes))
            .collect();
        fs::write(&file, utf16)?;
        let err = propose(&store).unwrap_err().to_string();
        assert_eq!(err, "The encoded data was not valid for encoding utf-8");
        Ok(())
    }

    #[test]
    fn encoding_samples_match_the_note_rule() -> Result<()> {
        let (_dir, store, file) = fixture()?;
        let access = Access::load(&store)?;
        let found = access.locate("Notes/Plan.md", true)?;
        let samples: &[(&str, &[u8], Option<&str>)] = &[
            ("plain", b"# Plan\nbody", Some("# Plan\nbody")),
            ("bom", b"\xef\xbb\xbf# Plan\n", Some("# Plan\n")),
            ("crlf", b"# Plan\r\nbody\r\n", Some("# Plan\nbody\n")),
            ("mixed", b"a\r\nb\nc\rd", Some("a\nb\nc\nd")),
            ("nul-mid", b"hello\0world", None),
            ("nul-end", b"hello\0", None),
            ("utf16le-bom", b"\xff\xfea\0b\0", None),
            ("utf16be-bom", b"\xfe\xff\0a\0b", None),
            ("utf16le-nobom", b"a\0b\0", None),
            ("broken", b"ok\xffbad", None),
            ("empty", b"", Some("")),
            ("bom-only", b"\xef\xbb\xbf", Some("")),
        ];
        for (name, bytes, expected) in samples {
            fs::write(&file, bytes)?;
            match expected {
                Some(want) => assert_eq!(access.content(&found)?.text, *want, "{name}"),
                None => assert_eq!(
                    access.content(&found).err().unwrap().to_string(),
                    "The encoded data was not valid for encoding utf-8",
                    "{name}"
                ),
            }
        }
        Ok(())
    }

    #[test]
    fn feedback_limits_match_field_and_store_without_splitting_emoji() -> Result<()> {
        let (_dir, store, _file) = fixture()?;
        for max in [MAX_REASON_UTF16, MAX_OWNER_NOTE_UTF16] {
            let odd = format!("{}😀tail", "a".repeat(max - 1));
            let even = format!("{}😀tail", "a".repeat(max - 2));
            assert_eq!(clean_feedback_input(&odd, max), "a".repeat(max - 1));
            assert_eq!(clean_feedback_input(&even, max), format!("{}😀", "a".repeat(max - 2)));
            let typed = "line1\r\nline2\nline3\rend ";
            assert_eq!(clean_feedback_input(typed, max), "line1 line2 line3 end ");
            assert_eq!(store_feedback(typed, max).as_deref(), Some("line1 line2 line3 end"));
            assert!(!clean_feedback_input(&odd, max).contains('\u{fffd}'));
        }
        let prop = propose(&store)?;
        let odd_reason = format!("{}😀", "a".repeat(MAX_REASON_UTF16 - 1));
        let odd_note = format!("{}😀", "b".repeat(MAX_OWNER_NOTE_UTF16 - 1));
        let reasons = [Some(odd_reason.as_str()), None];
        let res = decide(
            &store,
            string(&prop["id"]),
            Decision::Finished(&[Verdict::Reject, Verdict::Reject], None),
            Feedback { reasons: Some(&reasons), owner_note: Some(&odd_note), ..Feedback::default() },
        )?;
        assert_eq!(res["reasons"][0], "a".repeat(MAX_REASON_UTF16 - 1));
        assert_eq!(res["ownerNote"], "b".repeat(MAX_OWNER_NOTE_UTF16 - 1));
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
    Reject,
    AcceptAll(&'a mut String),
    RejectOne(usize),
    AcceptOne(usize, &'a mut String),
    Finished(&'a [Verdict], Option<&'a mut String>),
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

pub const MAX_REASON_UTF16: usize = 1000;
pub const MAX_OWNER_NOTE_UTF16: usize = 2000;

fn flatten_lines(text: &str) -> String {
    text.replace("\r\n", " ").replace(['\r', '\n'], " ")
}

/// Cleans an owner feedback field while typing: line breaks become spaces and
/// text is cut at `max` UTF-16 units without splitting a character or trimming
/// a trailing space.
pub fn clean_feedback_input(text: &str, max: usize) -> String {
    let flat = flatten_lines(text);
    utf16_prefix(&flat, max).to_owned()
}

/// Normalizes owner feedback for storage: line breaks become spaces, outer
/// whitespace is trimmed, and text is cut at `max` UTF-16 units.
pub fn store_feedback(text: &str, max: usize) -> Option<String> {
    let flat = flatten_lines(text);
    let trimmed = flat.trim();
    (!trimmed.is_empty()).then(|| utf16_prefix(trimmed, max).to_owned())
}

fn failure(p: &mut Value, error: &str) {
    p["status"] = json!("failed");
    p["error"] = json!(utf16_prefix(error, 500));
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

/// Decide against the caller-supplied draft text. Accepted edits are placed in
/// the draft and returned to the caller; the owner's app performs all note writes.
pub fn decide(
    store: &Store,
    id: &str,
    decision: Decision<'_>,
    feedback: Feedback<'_>,
) -> Result<Value> {
    const INVALID: &str = "Invalid operation";
    enum Action<'a> {
        Reject,
        AcceptAll,
        RejectOne(usize),
        AcceptOne(usize),
        Finished(&'a [Verdict]),
        Failed(&'a str),
        Created,
    }
    let (action, draft) = match decision {
        Decision::Reject => (Action::Reject, None),
        Decision::AcceptAll(draft) => (Action::AcceptAll, Some(draft)),
        Decision::RejectOne(index) => (Action::RejectOne(index), None),
        Decision::AcceptOne(index, draft) => (Action::AcceptOne(index), Some(draft)),
        Decision::Finished(verdicts, draft) => (Action::Finished(verdicts), draft),
        Decision::Failed(error) => (Action::Failed(error), None),
        Decision::Created => (Action::Created, None),
    };
    let mut revised = None;
    let p = store.change_proposal(id, now(), |p| {
        if let Action::Failed(error) = action {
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
            let verdict = match action {
                Action::Reject => Verdict::Reject,
                Action::AcceptAll if is_edit => Verdict::Accept,
                Action::Created if !is_edit => Verdict::Accept,
                Action::RejectOne(index) if is_edit && index == i => Verdict::Reject,
                Action::AcceptOne(index) if is_edit && index == i => Verdict::Accept,
                Action::RejectOne(_) | Action::AcceptOne(_) if is_edit => continue,
                Action::Finished(v) if is_edit && v.len() == count => v[i],
                _ => return Err(INVALID.into()),
            };
            results[i] = verdict.status();
            if verdict == Verdict::Accept {
                apply.push(i);
            }
        }
        match action {
            Action::RejectOne(index) | Action::AcceptOne(index) => {
                if !is_edit || !waiting.contains(&index) {
                    return Err(INVALID.into());
                }
                keep_results = true;
            }
            Action::Finished(_) => keep_results = true,
            _ => {}
        }
        let reasons = if let Some(reasons) = feedback.reasons {
            if !is_edit || reasons.len() != count {
                return Err(INVALID.into());
            }
            reasons
                .iter()
                .map(|r| r.and_then(|r| store_feedback(r, MAX_REASON_UTF16)))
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
        if !apply.is_empty() && matches!(action, Action::Created) {
            p["saved"] = json!(true);
        } else if !apply.is_empty() {
            if !is_edit {
                return Err(INVALID.into());
            }
            let Some(current) = draft.as_deref() else {
                return Err(INVALID.into());
            };
            let access = Access::load(store)?;
            if let Err(error) = access.locate(string(&p["file"]), true) {
                failure(p, &error.to_string());
                return Ok(());
            }
            let prepared = PreparedNote::new(current);
            let (changes, indexes) = match prepared.locate_waiting(&edits, &waiting) {
                Ok(found) => found,
                Err((error, i)) => {
                    failure(p, &stale(error, i));
                    return Ok(());
                }
            };
            let accepted: Vec<_> = changes
                .into_iter()
                .zip(indexes)
                .filter(|(_, i)| apply.contains(i))
                .map(|(change, _)| change)
                .collect();
            revised = Some(prepared.apply_raw(&accepted));
            p["saved"] = json!(feedback.saved && p["saved"] != false);
        }
        p["status"] = json!(status);
        if let Some(results) = results {
            p["results"] = results;
        }
        if reasons.iter().any(Option::is_some) {
            p["reasons"] = json!(reasons);
        }
        if let Some(note) = feedback
            .owner_note
            .and_then(|s| store_feedback(s, MAX_OWNER_NOTE_UTF16))
        {
            p["ownerNote"] = json!(note);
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
