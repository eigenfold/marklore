//! File notices shared by the confirmation dialog and queue results.
use marklore_core::i18n::{t, t_plural, tf};

use super::{Context, Shell, Window, queue::DeferredUndo};

pub(super) fn with_ai_err(mut msg: String, ai_err: Option<&str>) -> String {
    if let Some(err) = ai_err {
        msg.push_str(t("；"));
        msg.push_str(err);
    }
    msg
}

pub(super) fn show_rename_toast(
    shell: &mut Shell,
    msg: Option<String>,
    recovery_msg: Option<String>,
    ai_err: Option<String>,
    can_undo: bool,
    cx: &mut Context<Shell>,
) {
    if let Some(mut full) = msg {
        if let Some(rec) = recovery_msg {
            full.push_str(t("；"));
            full.push_str(&rec);
        }
        shell.show_toast(with_ai_err(full, ai_err.as_deref()), can_undo, cx);
    } else if let Some(err) = recovery_msg.map(|r| with_ai_err(r, ai_err.as_deref())).or(ai_err) {
        shell.show_toast(err, false, cx);
    }
}

pub(super) fn with_conflicts(mut msg: String, skipped_conflicts: usize) -> String {
    if skipped_conflicts > 0 {
        msg.push_str(t("；"));
        msg.push_str(&t_plural(
            skipped_conflicts,
            "{n} 处与正在输入的内容冲突，已保留你的输入",
            "{n} edit conflicted with your typing and kept your input",
            "{n} edits conflicted with your typing and kept your input",
        ));
    }
    msg
}

fn with_failed(mut msg: String, failed: &[String]) -> String {
    if !failed.is_empty() {
        msg.push_str(t("；"));
        msg.push_str(&tf!(
            "{count} 个文件未能更新：{names}",
            count => failed.len(),
            names => failed.join(", ")
        ));
    }
    msg
}

pub(super) fn with_unchecked(mut msg: String, unchecked: &[String]) -> String {
    if !unchecked.is_empty() {
        if !msg.is_empty() {
            msg.push_str(t("；"));
        }
        msg.push_str(&tf!(
            "{count} 个文件无法读取，未检查也未更新：{names}",
            count => unchecked.len(),
            names => unchecked.join(", ")
        ));
    }
    msg
}

pub(super) fn unify_summary(unchecked: &[String]) -> String {
    if unchecked.is_empty() {
        t("名字都已统一，没有要改的。").to_string()
    } else {
        String::new()
    }
}

pub(crate) struct AppliedOutcome {
    pub patched_count: usize,
    pub patched_links: usize,
    pub skipped_conflicts: usize,
    pub recorded_move: bool,
    pub deferred_undo: Option<DeferredUndo>,
    /// What the open copies made of the operation's changes to them.
    pub open_copies: Vec<marklore_core::treeops::OpenCopy>,
    pub(super) failed: Vec<String>,
    pub(super) unchecked: Vec<String>,
    pub(super) notices: Vec<String>,
}

impl AppliedOutcome {
    pub(super) fn unify_report(&self, changed: usize, moved: usize, written: usize) -> String {
        let total = written + self.patched_count;
        let msg = if changed == 0 {
            unify_summary(&self.unchecked)
        } else if !self.recorded_move {
            t("未能统一名字").to_string()
        } else if !self.failed.is_empty() || self.skipped_conflicts > 0 {
            tf!("已重命名 {moved} 个文件，更新了 {total} 个文件的内容", moved => moved, total => total)
        } else {
            tf!("已统一 {changed} 篇笔记的名字，更新了 {total} 个文件", changed => changed, total => total)
        };
        self.report(msg)
    }

    pub(super) fn report(&self, message: String) -> String {
        let mut msg = with_unchecked(with_failed(message, &self.failed), &self.unchecked);
        for notice in &self.notices {
            msg.push_str(t("；"));
            msg.push_str(notice);
        }
        with_conflicts(msg, self.skipped_conflicts)
    }
}

/// Gets whether a `SaveNote` wrote the note, saw no change, or failed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SaveOutcome {
    Written,
    Unchanged,
    Failed,
}

pub(crate) fn save_report_outcome<T, E>(r: &Result<Option<T>, E>) -> SaveOutcome {
    match r {
        Ok(Some(_)) => SaveOutcome::Written,
        Ok(None) => SaveOutcome::Unchanged,
        Err(_) => SaveOutcome::Failed,
    }
}

pub(crate) type SaveReport = Box<dyn FnOnce(SaveOutcome, &mut Window, &mut Context<Shell>)>;
