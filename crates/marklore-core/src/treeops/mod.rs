//! Sidebar file operations, name validation, folder index editing, link
//! rewriting, Recycle Bin deletion, and move undo matching Electron's
//! `desktop/files.mjs`, `desktop/note-names.mjs`, `desktop/folder-index.mjs`,
//! `desktop/link-rewrite.mjs`, and `desktop/note-moves.mjs`.

mod dir_io;
mod fs_io;
mod index_text;
mod link_rewrite;
mod move_undo;
mod naming;
mod rename;
mod undo_io;
mod unify_repair;
#[cfg(test)]
mod tests;

pub use dir_io::{
    RemoveDirCheckedError, RenameCheckedError, mark_hidden, remove_dir_all_matching_identity,
    rename_no_replace_matching_identity,
};
pub use fs_io::{
    AffectedNote, AppliedDraftPatch, CreatedFolderWithIndex, DraftPatch, DraftUndoRecord, ParentIndexChange,
    FileIdentity, FileRewriteRecord, FolderCreateError, FolderOption, LinkScope, OpOutcome,
    TextPatchEdit, UndoBatch, UndoKind, apply_draft_patch_preserving_edits, compute_inverse_edits,
    create_entry_with_template, create_file_atomic_no_replace,
    create_file_atomic_no_replace_with_id, create_folder, create_index, diff_text_edits,
    edit_tree_index, file_identity, free_name, list_library_folders, path_identity,
    create_folder_with_index, rename_no_replace, rewrite_note, rewrite_note_links,
    unchecked_names, validated_child_path,
};
pub(crate) use fs_io::{
    FileCheck, IdentityPolicy, check_file_unchanged_with,
    create_file_atomic_no_replace_with_id_locked, file_identity_from_file, lock_tree_writes,
};
pub(crate) use index_text::{INDEX_NAMES, child_of, splice_byte_edits};
pub use index_text::{
    DropPlace, IndexEdit, NewIndexChild, SubtreeItem, child_name, find_index_file, find_index_in,
    find_index_name, href_for, insert_entry_in, is_index_name, new_index_text,
    remove_entries_to, remove_entry_in, rename_in_index,
    starter_index_name_for, subtree_in, title_for,
};
pub use link_rewrite::{AnchorMove, RewriteResult, CaseTwins, Listings, is_under, path_key, rewrite_links, edit_lines, unix};
#[cfg(any(test, feature = "test-support"))]
pub use link_rewrite::{take_folder_paths, take_folder_reads};
pub(crate) use link_rewrite::{
    DestKind, DestMatch, InlineSpan, append_fragment, find_destinations, note_eol,
    try_rewrite_links,
};
pub use move_undo::{
    BatchError, MovePlan, RecycleCheckedError, copy_note_link, execute_library_move_with_undo,
    plan_library_move, recycle_file_matching_identity,
    recycle_folder_with_index_matching_identity, reveal_in_explorer, trash_entry,
    undo_last_move_recoverable,
};
pub use naming::{
    FrontTitle, LeadingHeading, MIN_NAME, NOTE_EXTENSIONS, base_name, check_name,
    file_matches, front_title, heading_anchor, heading_text, is_markdown_path, is_note_file,
    leading_heading, new_note_name,
    note_extension, numbered_name, openable_extension, plain_title, safe_base, safe_file_name,
    set_note_name, validate_single_child_name,
};
pub(crate) use naming::{is_md_punct, leading_heading_anchor_moves, replace_leading_heading_raw};
pub(crate) use rename::try_lock_exclusive;
pub use rename::{
    CaseRecoveryReport, CommitRenameOutcome, IndexOrigin, OpenCopy, PartOutcome, PlannedLinkCheck,
    PreparedDiskWrite, RenameEffect, RenameParts, RenamePlan,
    execute_library_rename, execute_library_rename_continuing, execute_saved_heading_rename,
    folder_has_case_rename_temps, is_case_rename_temp_name, plan_index_rename,
    plan_library_rename, plan_saved_rename_checked, recover_case_rename_temps,
    saved_heading_change, validate_rename_plan,
};
pub use unify_repair::{
    CheckableEntry, IndexRepairAction, IndexRepairCandidate, IndexRepairReason, MissingIndexEntry,
    SkippedNote, TextChange, UnifyChange, UnifyPlan, apply_index_repair, checkable_entries,
    index_repair_candidates, missing_index_entries, plan_unify, execute_unify_with_undo,
    unify_key, unlisted_notes,
};
pub(crate) use unify_repair::{checked_targets_in, index_target_path};

use fs_io::{
    ReplaceCheckedError, collect_all_notes, disk_writes_have_drift,
    ensure_inside_root, file_label, kept_named, prepare_backups, push_unchecked,
    HELD_FILES_MAX, HeldFile, RestoreWrittenError, SelectedIndex, held_for_batch, held_for_write,
    restore_written,
    may_hold_through_batch, read_file_held, rewrite_selected_index,
    read_file_with_identity, replace_file_atomic_checked, replace_file_atomic_checked_detailed,
    rewrite_file_with, tree_path,
    write_bytes_atomic,
};
#[cfg(windows)]
use fs_io::{WinHandle, actual_entry_name_matches, move_handle_no_replace};
use index_text::{
    edit_index_text, find_index_for_rewrite,
    rename_in_index_for_entry, rename_in_index_for_kind,
};
use link_rewrite::{BatchLabels, change_lines, dir_of, folder_read_error, is_index_path, same_entry};
use move_undo::{
    apply_prepared_disk_writes, build_draft_undos, draft_undos_in, drift_error,
    validate_rewrites, finalize_draft_patches, keep_last_move, roll_back_moves, roll_back_writes,
    prepare_backups_for_writes, prepare_move_link_rewrites, refresh_draft_undo_ids,
    relocate_batch_or_rollback, restore_previous_last_move, upsert_disk_write, upsert_prepared_disk_write,
    write_prepared_disk_chunks,
};
use rename::{compute_affected_notes, relocate_path_checked};
use undo_io::undo_escape;
