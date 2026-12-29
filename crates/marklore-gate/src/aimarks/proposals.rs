//! AI proposals as the review shows them (Electron `src/proposals.js`): the
//! pending list read from the AI store and the staged decision state machine.
//! No window here; `review.rs` draws it.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use marklore_ai::edits::{Change, Edit, EditError, PreparedNote};
use marklore_ai::review::{self, MAX_OWNER_NOTE_UTF16, MAX_REASON_UTF16, Verdict};
use marklore_ai::store::is_lapsed;
use marklore_core::i18n::tf;
use serde_json::Value;

/// Assistants by the names they give in MCP's clientInfo.
const CLIENTS: &[(&str, &str)] = &[
    ("claude-code", "Claude Code"),
    ("claude-ai", "Claude"),
    ("codex", "Codex"),
    ("codex-mcp-client", "Codex"),
    ("gemini-cli-mcp-client", "Gemini CLI"),
    ("cursor-vscode", "Cursor"),
];

pub(crate) fn client_name(name: &str) -> &str {
    match CLIENTS.iter().find(|(id, _)| *id == name) {
        Some((_, shown)) => shown,
        None if name.is_empty() => "AI",
        None => name,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ProposalKind {
    Edit,
    Note,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum RenderKind {
    Rendered,
    Source,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum ScopeKind {
    Full,
    Changes,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum ChangeState {
    Pending,
    Accepted,
    Rejected,
}

impl From<Option<Verdict>> for ChangeState {
    fn from(v: Option<Verdict>) -> Self {
        match v {
            None => Self::Pending,
            Some(Verdict::Accept) => Self::Accepted,
            Some(Verdict::Reject) => Self::Rejected,
        }
    }
}

/// One pending proposal (`store.rs` record, as Electron's `shown`).
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Proposal {
    pub id: String,
    pub kind: ProposalKind,
    pub client: String,
    /// Made by a run in the background on marks.
    pub background: bool,
    pub summary: String,
    pub file: PathBuf,
    pub name: String,
    pub edits: Vec<Edit>,
    pub results: Option<Vec<String>>,
    pub text: String,
}

fn string(v: &Value) -> &str {
    v.as_str().unwrap_or_default()
}

impl Proposal {
    pub fn from_value(v: &Value) -> Option<Self> {
        let kind = match string(&v["kind"]) {
            "edit" => ProposalKind::Edit,
            "note" => ProposalKind::Note,
            _ => return None,
        };
        let edits: Vec<Edit> = v["edits"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|e| {
                Some(Edit {
                    old_text: e["old_text"].as_str()?.to_owned(),
                    new_text: e["new_text"].as_str()?.to_owned(),
                })
            })
            .collect();
        if kind == ProposalKind::Edit && edits.is_empty() {
            return None;
        }
        let results = v["results"].as_array().map(|arr| {
            arr.iter()
                .map(|r| r.as_str().unwrap_or("pending").to_owned())
                .collect()
        });
        let file_str = string(&v["file"]);
        let note_str = string(&v["note"]);
        let name = Path::new(if file_str.is_empty() { note_str } else { file_str })
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        Some(Self {
            id: string(&v["id"]).to_owned(),
            kind,
            client: string(&v["client"]).to_owned(),
            background: !v["run"].is_null(),
            summary: string(&v["summary"]).to_owned(),
            file: PathBuf::from(file_str),
            name,
            edits,
            results,
            text: string(&v["text"]).to_owned(),
        })
    }

    /// Who made it: an assistant, or one run in the background on marks.
    pub fn author(&self) -> String {
        let client = client_name(&self.client);
        if self.background {
            tf!("{client}（后台）", client => client)
        } else {
            client.to_owned()
        }
    }

    pub fn matches_file(&self, path: &Path) -> bool {
        self.kind == ProposalKind::Edit && super::same_note(&self.file, path)
    }

    /// The edits still waiting (not already decided individually), each with its
    /// index in the proposal.
    pub fn pending_edits(&self) -> Vec<(usize, &Edit)> {
        self.edits
            .iter()
            .enumerate()
            .filter(|(ix, _)| {
                self.results
                    .as_ref()
                    .and_then(|r| r.get(*ix))
                    .is_none_or(|s| s == "pending")
            })
            .collect()
    }
}

/// The proposals still waiting for the owner, oldest first.
pub(crate) fn waiting(records: &[Value], now: i64) -> Vec<Proposal> {
    records
        .iter()
        .filter(|p| p["status"] == "pending" && !is_lapsed(p, now))
        .filter_map(Proposal::from_value)
        .collect()
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct LocatedProposal {
    pub prepared: PreparedNote,
    pub changes: Vec<Change>,
    /// Each change's index in `Proposal::edits` (in note order).
    pub indexes: Vec<usize>,
    pub after_unix: String,
}

/// Locates a proposal's pending edits against `raw_text`, returning either all
/// changes in note order or `(EditError, proposal_edit_index)` if stale.
pub(crate) fn locate_proposal(raw_text: &str, p: &Proposal) -> Result<LocatedProposal, (EditError, usize)> {
    let prepared = PreparedNote::new(raw_text);
    let waiting: Vec<usize> = p.pending_edits().into_iter().map(|(ix, _)| ix).collect();
    let (changes, indexes) = prepared.locate_waiting(&p.edits, &waiting)?;
    let after_unix = prepared.apply_unix(&changes);
    Ok(LocatedProposal {
        prepared,
        changes,
        indexes,
        after_unix,
    })
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct FinishPlan {
    pub after_raw: String,
    pub accepted_count: usize,
    pub rejected_count: usize,
    pub verdicts: Vec<Verdict>,
    pub reasons: Vec<Option<String>>,
    pub owner_note: Option<String>,
}

/// Staged review decisions, rejection reasons, whole-proposal notes, and
/// remembered view preference (`src/proposals.js`).
#[derive(Clone, Debug)]
pub(crate) struct ReviewState {
    staged: HashMap<String, HashMap<usize, Verdict>>,
    reasons: HashMap<String, HashMap<usize, String>>,
    notes: HashMap<String, String>,
    pub last_look: (RenderKind, ScopeKind),
    pub revision: u64,
}

impl Default for ReviewState {
    fn default() -> Self {
        Self {
            staged: HashMap::new(),
            reasons: HashMap::new(),
            notes: HashMap::new(),
            last_look: (RenderKind::Rendered, ScopeKind::Full),
            revision: 0,
        }
    }
}

impl ReviewState {
    pub fn decision_for(&self, id: &str, ix: usize) -> Option<Verdict> {
        self.staged.get(id)?.get(&ix).copied()
    }

    pub fn decided_count(&self, id: &str, items: &[usize]) -> usize {
        let Some(map) = self.staged.get(id) else {
            return 0;
        };
        items.iter().filter(|ix| map.contains_key(ix)).count()
    }

    pub fn states_for(&self, id: &str, items: &[usize]) -> Vec<ChangeState> {
        items
            .iter()
            .map(|&ix| ChangeState::from(self.decision_for(id, ix)))
            .collect()
    }

    pub fn reason_for(&self, id: &str, ix: usize) -> Option<&str> {
        self.reasons.get(id)?.get(&ix).map(String::as_str)
    }

    pub fn note_for(&self, id: &str) -> Option<&str> {
        self.notes.get(id).map(String::as_str)
    }

    /// Stages one change (`ix` in `items`), returning `(all_decided, next_at)`.
    /// Clicking the same verdict without `reason`/`keep` toggles it off (undoing
    /// the staged decision).
    pub fn stage_one(
        &mut self,
        id: &str,
        items: &[usize],
        at: usize,
        verdict: Verdict,
        reason: Option<String>,
        keep: bool,
    ) -> (bool, usize) {
        let Some(&ix) = items.get(at) else {
            return (false, at);
        };
        let told = reason.is_some() || keep;
        let has_reason_arg = reason.is_some();
        let current = self.decision_for(id, ix);
        if current == Some(verdict) && !told {
            if let Some(map) = self.staged.get_mut(id) {
                map.remove(&ix);
            }
            if let Some(rmap) = self.reasons.get_mut(id) {
                rmap.remove(&ix);
            }
            self.revision += 1;
            return (false, at);
        }

        if verdict == Verdict::Reject {
            if let Some(text) = reason.and_then(|s| review::store_feedback(&s, MAX_REASON_UTF16)) {
                self.reasons.entry(id.to_owned()).or_default().insert(ix, text);
            } else if !keep || has_reason_arg {
                if let Some(rmap) = self.reasons.get_mut(id) {
                    rmap.remove(&ix);
                }
            }
        } else if let Some(rmap) = self.reasons.get_mut(id) {
            rmap.remove(&ix);
        }

        let again = current == Some(verdict);
        self.staged
            .entry(id.to_owned())
            .or_default()
            .insert(ix, verdict);
        self.revision += 1;

        let all_decided = {
            let map = &self.staged[id];
            !items.is_empty() && items.iter().all(|item| map.contains_key(item))
        };
        if all_decided || again {
            return (all_decided, at);
        }

        let map = &self.staged[id];
        let mut next_at = at;
        for k in 1..items.len() {
            let j = (at + k) % items.len();
            if !map.contains_key(&items[j]) {
                next_at = j;
                break;
            }
        }
        (false, next_at)
    }

    pub fn stage_all(&mut self, id: &str, items: &[usize], verdict: Verdict, note: Option<String>) {
        let map = self.staged.entry(id.to_owned()).or_default();
        for &ix in items {
            map.insert(ix, verdict);
        }
        if verdict == Verdict::Reject {
            if let Some(note) = note.and_then(|s| review::store_feedback(&s, MAX_OWNER_NOTE_UTF16)) {
                self.notes.insert(id.to_owned(), note);
            } else {
                self.notes.remove(id);
            }
        } else {
            self.notes.remove(id);
            self.reasons.remove(id);
        }
        self.revision += 1;
    }

    pub fn forget(&mut self, id: &str) {
        self.staged.remove(id);
        self.reasons.remove(id);
        self.notes.remove(id);
        self.revision += 1;
    }

    pub fn retain_ids(&mut self, active_ids: &HashSet<&str>) {
        self.staged.retain(|id, _| active_ids.contains(id.as_str()));
        self.reasons.retain(|id, _| active_ids.contains(id.as_str()));
        self.notes.retain(|id, _| active_ids.contains(id.as_str()));
    }

    /// Computes the final edit application and store decision payload. Returns
    /// `Err` if `raw_text` no longer matches every pending edit cleanly.
    pub fn plan_finish(&self, raw_text: &str, p: &Proposal) -> Result<FinishPlan, (EditError, usize)> {
        let located = locate_proposal(raw_text, p)?;
        let staged = self.staged.get(&p.id);
        let taken: Vec<Change> = located
            .changes
            .iter()
            .zip(&located.indexes)
            .filter(|&(_, ix)| {
                staged.and_then(|m| m.get(ix)).copied() == Some(Verdict::Accept)
            })
            .map(|(c, _)| c.clone())
            .collect();
        let after_raw = located.prepared.apply_raw(&taken);
        let verdicts: Vec<Verdict> = (0..p.edits.len())
            .map(|i| {
                let prior = p.results.as_ref().and_then(|r| r.get(i)).map(String::as_str);
                match prior {
                    Some("accepted") => Verdict::Accept,
                    Some("rejected") => Verdict::Reject,
                    _ => match staged.and_then(|m| m.get(&i)).copied() {
                        Some(v) => v,
                        None => Verdict::Reject,
                    },
                }
            })
            .collect();
        let reasons_map = self.reasons.get(&p.id);
        let reasons: Vec<Option<String>> = verdicts
            .iter()
            .enumerate()
            .map(|(i, v)| {
                if *v == Verdict::Reject {
                    reasons_map.and_then(|m| m.get(&i)).cloned()
                } else {
                    None
                }
            })
            .collect();
        let accepted_count = taken.len();
        let rejected_count = located.indexes.len().saturating_sub(accepted_count);
        Ok(FinishPlan {
            after_raw,
            accepted_count,
            rejected_count,
            verdicts,
            reasons,
            owner_note: self.notes.get(&p.id).cloned(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use marklore_ai::edits::Reason;
    use marklore_ai::review::{self, Decision, Feedback};
    use marklore_ai::store::Store;
    use serde_json::json;

    const NOW: i64 = 1_800_000_000_000;

    fn record(id: &str, extra: Value) -> Value {
        let mut p = json!({
            "id": id, "kind": "edit", "client": "claude-code", "status": "pending",
            "created": marklore_ai::store::timestamp(NOW - 1000), "summary": "Tighten",
            "file": "C:/Notes/Plan.md", "note": "Notes/Plan.md",
            "edits": [{"old_text": "a", "new_text": "b"}],
        });
        for (k, v) in extra.as_object().unwrap() {
            p[k] = v.clone();
        }
        p
    }

    #[test]
    fn waiting_list_keeps_pending_unlapsed_known_kinds() {
        let lapsed = marklore_ai::store::timestamp(NOW - 15 * 86_400_000);
        let list = waiting(
            &[
                record("a", json!({})),
                record("b", json!({"status": "accepted"})),
                record("c", json!({"created": lapsed})),
                record("d", json!({"kind": "other"})),
                record(
                    "e",
                    json!({"kind": "note", "edits": null, "text": "# New\n", "file": "C:/Notes/New.md", "run": "r1", "client": "x"}),
                ),
                record("f", json!({"edits": []})),
            ],
            NOW,
        );
        assert_eq!(list.iter().map(|p| p.id.as_str()).collect::<Vec<_>>(), ["a", "e"]);
        assert_eq!((list[0].author(), list[0].name.as_str()), ("Claude Code".into(), "Plan.md"));
        assert_eq!((list[1].author(), list[1].name.as_str()), ("x（后台）".into(), "New.md"));
        assert_eq!(client_name(""), "AI");
    }

    #[test]
    fn locate_and_plan_preserve_bom_crlf_and_reject_stale_proposals() {
        let p = Proposal::from_value(&record(
            "p1",
            json!({
                "edits": [
                    {"old_text": "Second", "new_text": "Last"},
                    {"old_text": "First", "new_text": "Initial"},
                ]
            }),
        ))
        .unwrap();

        let raw = "\u{feff}# Title\r\n\r\nFirst line.\r\n\r\nSecond line.\r\n";
        let located = locate_proposal(raw, &p).unwrap();
        assert_eq!(located.indexes, vec![1, 0]);

        let mut state = ReviewState::default();
        // Stage edit 1 (at index 0 in note order) as Accept, then toggle off, then Accept again.
        let (done, next) = state.stage_one(&p.id, &located.indexes, 0, Verdict::Accept, None, false);
        assert!(!done && next == 1);
        let (done, next) = state.stage_one(&p.id, &located.indexes, 0, Verdict::Accept, None, false);
        assert!(!done && next == 0);
        assert_eq!(state.decision_for(&p.id, 1), None);

        let (done, next) = state.stage_one(&p.id, &located.indexes, 0, Verdict::Accept, None, false);
        assert!(!done && next == 1);
        let (done, _) = state.stage_one(
            &p.id,
            &located.indexes,
            1,
            Verdict::Reject,
            Some("Keep Second".into()),
            false,
        );
        assert!(done);

        let plan = state.plan_finish(raw, &p).unwrap();
        assert_eq!(plan.accepted_count, 1);
        assert_eq!(plan.rejected_count, 1);
        assert_eq!(plan.verdicts, vec![Verdict::Reject, Verdict::Accept]);
        assert_eq!(plan.reasons, vec![Some("Keep Second".into()), None]);
        assert_eq!(
            plan.after_raw,
            "\u{feff}# Title\r\n\r\nInitial line.\r\n\r\nSecond line.\r\n"
        );

        // Stale when the note changed underneath: never applies partly.
        let stale_raw = "\u{feff}# Title\r\n\r\nFirst line.\r\n\r\nGone line.\r\n";
        let (err, edit_ix) = state.plan_finish(stale_raw, &p).unwrap_err();
        assert_eq!(err.reason, Reason::Missing);
        assert_eq!(edit_ix, 0);
    }

    struct TestDir(PathBuf);
    impl TestDir {
        fn new(name: &str) -> Self {
            static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
            let n = SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let path = marklore_core::paths::canonical_temp_dir().join(format!("marklore-{name}-{}-{n}", std::process::id()));
            let _ = std::fs::remove_dir_all(&path);
            std::fs::create_dir_all(&path).unwrap();
            Self(path)
        }
    }
    impl Drop for TestDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn finish_keeps_unsaved_draft_and_records_decision_once() {
        let dir = TestDir::new("proposals");
        let lib = dir.0.join("lib");
        std::fs::create_dir_all(&lib).unwrap();
        let note = lib.join("Plan.md");
        let original = "# Plan\n\nAlpha\n\nBeta\n";
        std::fs::write(&note, original).unwrap();

        let store = Store::new(dir.0.join("ai"));
        store.ensure_folder().unwrap();
        store
            .write_access(&json!({"libraries": [{"name": "lib", "path": lib}]}))
            .unwrap();
        let created = review::propose_edit(
            &store,
            review::Author { client: "codex", session: Some("s1") },
            note.to_str().unwrap(),
            "Update Alpha and Beta",
            &[
                Edit { old_text: "Alpha".into(), new_text: "Alpha 2".into() },
                Edit { old_text: "Beta".into(), new_text: "Beta 2".into() },
            ],
            &[],
            None,
        )
        .unwrap();

        let p = Proposal::from_value(&created).unwrap();
        let mut state = ReviewState::default();
        let draft = "# Plan\n\nReader draft.\n\nAlpha\n\nBeta\n";
        let located = locate_proposal(draft, &p).unwrap();
        state.stage_one(&p.id, &located.indexes, 0, Verdict::Accept, None, false);
        state.stage_one(
            &p.id,
            &located.indexes,
            1,
            Verdict::Reject,
            Some("Keep Beta".into()),
            false,
        );
        let plan = state.plan_finish(draft, &p).unwrap();
        assert_eq!(plan.after_raw, "# Plan\n\nReader draft.\n\nAlpha 2\n\nBeta\n");

        // Unsaved reader changes: app does not save (`saved: false`); disk file stays untouched.
        let reason_refs: Vec<Option<&str>> = plan.reasons.iter().map(|r| r.as_deref()).collect();
        let mut draft_copy = draft.to_owned();
        let res = review::decide(
            &store,
            &p.id,
            Decision::Finished(&plan.verdicts, Some(&mut draft_copy)),
            Feedback {
                reasons: Some(&reason_refs),
                owner_note: plan.owner_note.as_deref(),
                saved: false,
            },
        )
        .unwrap();
        assert_eq!(res["status"], "accepted");
        assert_eq!(res["saved"], false);
        assert_eq!(res["reasons"], json!([null, "Keep Beta"]));
        assert_eq!(std::fs::read_to_string(&note).unwrap(), original);
    }

    #[test]
    fn state_owner_keeps_half_done_decisions_and_clears_withdrawn() {
        let mut state = ReviewState::default();
        // Half-done decisions remain across watcher refreshes (retain_ids) and exit/re-enter.
        let (done, next) = state.stage_one("p1", &[0, 1], 0, Verdict::Reject, Some("Reason".into()), false);
        assert!(!done && next == 1);
        assert_eq!(state.decision_for("p1", 0), Some(Verdict::Reject));
        assert_eq!(state.reason_for("p1", 0), Some("Reason"));

        let mut keep = HashSet::new();
        keep.insert("p1");
        state.retain_ids(&keep);
        assert_eq!(state.decision_for("p1", 0), Some(Verdict::Reject));
        assert_eq!(state.reason_for("p1", 0), Some("Reason"));
        assert_eq!(state.decided_count("p1", &[0, 1]), 1);

        // Withdrawing p1 drops all staged verdicts and reasons.
        state.retain_ids(&HashSet::new());
        assert_eq!(state.decision_for("p1", 0), None);
        assert_eq!(state.reason_for("p1", 0), None);

        // Accept all clears prior rejection reasons and owner notes.
        state.stage_one("p2", &[0, 1], 0, Verdict::Reject, Some("No".into()), false);
        state.stage_all("p2", &[0, 1], Verdict::Accept, None);
        assert_eq!(state.decision_for("p2", 0), Some(Verdict::Accept));
        assert_eq!(state.decision_for("p2", 1), Some(Verdict::Accept));
        assert_eq!(state.reason_for("p2", 0), None);
        assert_eq!(state.note_for("p2"), None);
    }

    #[test]
    fn bom_first_line_edit_passes_plan_finish_and_decide() {
        let dir = TestDir::new("bom-first-line");
        let lib = dir.0.join("lib");
        std::fs::create_dir_all(&lib).unwrap();
        let note = lib.join("Plan.md");
        let raw = "\u{feff}# Title\r\n\r\nBody line.\r\n";
        std::fs::write(&note, raw.as_bytes()).unwrap();

        let store = Store::new(dir.0.join("ai"));
        store.ensure_folder().unwrap();
        store
            .write_access(&json!({"libraries": [{"name": "lib", "path": lib}]}))
            .unwrap();
        let created = review::propose_edit(
            &store,
            review::Author { client: "codex", session: Some("s1") },
            note.to_str().unwrap(),
            "Rename title",
            &[Edit { old_text: "# Title".into(), new_text: "# New Title".into() }],
            &[],
            None,
        )
        .unwrap();
        let p = Proposal::from_value(&created).unwrap();
        let mut state = ReviewState::default();
        let located = locate_proposal(raw, &p).unwrap();
        state.stage_one(&p.id, &located.indexes, 0, Verdict::Accept, None, false);
        let plan = state.plan_finish(raw, &p).unwrap();
        let mut decide_raw = raw.to_owned();
        let res = review::decide(
            &store,
            &p.id,
            Decision::Finished(&plan.verdicts, Some(&mut decide_raw)),
            Feedback { saved: false, ..Feedback::default() },
        )
        .unwrap();
        let want = "\u{feff}# New Title\r\n\r\nBody line.\r\n";
        assert_eq!(res["status"], "accepted");
        assert_eq!(plan.after_raw, want);
        assert_eq!(decide_raw, want);
    }
}
