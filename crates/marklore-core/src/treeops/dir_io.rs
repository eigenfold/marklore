use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::library;
use super::fs_io::{self, FileIdentity};

/// Whether a failed no-replace rename failed because `to` is already occupied
/// by a distinct entry. Only for errors of the rename itself: an error while
/// opening the source says nothing about the target.
fn rename_error_is_target_exists(
    err_kind: io::ErrorKind,
    raw_os_error: Option<i32>,
    target_is_distinct_entry: bool,
    access_denied_checks_target: bool,
) -> bool {
    if err_kind == io::ErrorKind::AlreadyExists {
        return true;
    }
    if access_denied_checks_target && matches!(raw_os_error, Some(80 | 183)) {
        return true;
    }
    access_denied_checks_target
        && (err_kind == io::ErrorKind::PermissionDenied || raw_os_error == Some(5))
        && target_is_distinct_entry
}

#[cfg(windows)]
pub(super) fn win_rename_error_is_target_exists(
    err: &io::Error,
    to: &Path,
    source_id: &FileIdentity,
) -> bool {
    let distinct_target = if err.kind() == io::ErrorKind::PermissionDenied || err.raw_os_error() == Some(5) {
        fs::symlink_metadata(to).is_ok() && fs_io::path_identity(to).as_ref() != Some(source_id)
    } else {
        false
    };
    rename_error_is_target_exists(
        err.kind(),
        err.raw_os_error(),
        distinct_target,
        true,
    )
}

#[derive(Debug)]
pub enum RenameCheckedError {
    TargetExists,
    SourceChanged,
    Io(io::Error),
}

/// Atomically renames `from` to `to` without replacing `to`, only when `from`
/// still matches `expected_id`.
pub fn rename_no_replace_matching_identity(
    from: &Path,
    to: &Path,
    expected_id: &FileIdentity,
) -> Result<(), RenameCheckedError> {
    #[cfg(windows)]
    {
        match fs_io::move_handle_no_replace(from, to, Some(expected_id)) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => Err(RenameCheckedError::TargetExists),
            Err(e)
                if e.kind() == io::ErrorKind::InvalidData
                    && e.to_string() == fs_io::IDENTITY_MISMATCH_ERR =>
            {
                Err(RenameCheckedError::SourceChanged)
            }
            Err(e)
                if e.kind() == io::ErrorKind::InvalidInput
                    && fs::symlink_metadata(from).is_ok_and(|m| library::link(&m)) =>
            {
                Err(RenameCheckedError::SourceChanged)
            }
            Err(e) => Err(RenameCheckedError::Io(e)),
        }
    }
    #[cfg(not(windows))]
    {
        match FileIdentity::try_from_path(from).map(|id| id.map(FileIdentity::for_tree_ops)) {
            Ok(Some(actual)) if actual == *expected_id => {}
            Ok(Some(_)) | Ok(None) => return Err(RenameCheckedError::SourceChanged),
            Err(e) => return Err(RenameCheckedError::Io(e)),
        }
        match fs_io::rename_no_replace(from, to) {
            Ok(()) => {
                if fs_io::path_identity(to).as_ref() != Some(expected_id) {
                    let _ = fs_io::rename_no_replace(to, from);
                    return Err(RenameCheckedError::SourceChanged);
                }
                Ok(())
            }
            Err(e)
                if rename_error_is_target_exists(
                    e.kind(),
                    e.raw_os_error(),
                    false,
                    false,
                ) =>
            {
                Err(RenameCheckedError::TargetExists)
            }
            Err(e) => Err(RenameCheckedError::Io(e)),
        }
    }
}

#[derive(Debug)]
pub enum RemoveDirCheckedError {
    /// What sits at the path is not the expected directory (or is a link or
    /// unreadable identity), so it was left untouched.
    Unrecognised(PathBuf),
    Failed { path: PathBuf, error: io::Error },
}

/// Removes `path` recursively only while it is still a real directory with
/// identity `expected_id`. Anything else is kept untouched and reported.
pub fn remove_dir_all_matching_identity(
    path: &Path,
    expected_id: &FileIdentity,
) -> Result<(), RemoveDirCheckedError> {
    remove_dir_all_matching_identity_with(
        path,
        expected_id,
        library::LOCK_RETRY_TRIES,
        std::thread::sleep,
        |p| fs::symlink_metadata(p),
        fs_io::path_identity,
        |p| fs::remove_dir_all(p),
    )
}

pub(super) fn remove_dir_all_matching_identity_with(
    path: &Path,
    expected_id: &FileIdentity,
    tries: usize,
    sleep: impl FnMut(Duration),
    mut meta_fn: impl FnMut(&Path) -> io::Result<fs::Metadata>,
    mut id_fn: impl FnMut(&Path) -> Option<FileIdentity>,
    mut remove_fn: impl FnMut(&Path) -> io::Result<()>,
) -> Result<(), RemoveDirCheckedError> {
    let mut unrecognised = false;
    let res = library::retry_on_lock_with(
        tries,
        Duration::from_millis(library::LOCK_RETRY_BASE_MS),
        sleep,
        || {
            match meta_fn(path) {
                Ok(m) if !library::link(&m) && m.is_dir() => {}
                Ok(_) => {
                    unrecognised = true;
                    return Err(io::Error::new(io::ErrorKind::InvalidData, "unrecognised entry"));
                }
                Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
                Err(e) => return Err(e),
            }
            if id_fn(path).as_ref() != Some(expected_id) {
                unrecognised = true;
                return Err(io::Error::new(io::ErrorKind::InvalidData, "identity mismatch"));
            }
            match remove_fn(path) {
                Ok(()) => Ok(()),
                Err(e) if e.kind() == io::ErrorKind::NotFound => match meta_fn(path) {
                    Err(me) if me.kind() == io::ErrorKind::NotFound => Ok(()),
                    _ => Err(e),
                },
                Err(e) => Err(e),
            }
        },
    );
    match res {
        Ok(()) => Ok(()),
        Err(_) if unrecognised => Err(RemoveDirCheckedError::Unrecognised(path.to_path_buf())),
        Err(error) => Err(RemoveDirCheckedError::Failed {
            path: path.to_path_buf(),
            error,
        }),
    }
}

/// Sets the hidden attribute on `path` on Windows without following reparse
/// points and with full long-path support via `open_win_path_handle`.
pub fn mark_hidden(path: &Path) -> io::Result<()> {
    #[cfg(windows)]
    {
        const FILE_READ_ATTRIBUTES: u32 = 0x0080;
        const FILE_WRITE_ATTRIBUTES: u32 = 0x0100;
        const FILE_ATTRIBUTE_HIDDEN: u32 = 0x0000_0002;
        const FILE_ATTRIBUTE_NORMAL: u32 = 0x0000_0080;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0000_0400;
        const FILE_BASIC_INFO_CLASS: u32 = 0;

        #[repr(C)]
        #[expect(non_snake_case, reason = "the field names of `FILE_BASIC_INFO` in the Windows headers")]
        struct FileBasicInfo {
            CreationTime: i64,
            LastAccessTime: i64,
            LastWriteTime: i64,
            ChangeTime: i64,
            FileAttributes: u32,
        }

        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn GetFileInformationByHandle(
                hFile: *mut std::ffi::c_void,
                lpFileInformation: *mut fs_io::WinByHandleFileInfo,
            ) -> i32;
            fn SetFileInformationByHandle(
                hFile: *mut std::ffi::c_void,
                FileInformationClass: u32,
                lpFileInformation: *const std::ffi::c_void,
                dwBufferSize: u32,
            ) -> i32;
        }

        let handle = fs_io::open_win_path_handle(path, FILE_READ_ATTRIBUTES | FILE_WRITE_ATTRIBUTES)?;
        let mut info = std::mem::MaybeUninit::<fs_io::WinByHandleFileInfo>::uninit();
        // SAFETY: `handle.0` is an open Win32 handle owned by `handle` for this call;
        // `info` is a stack `MaybeUninit<WinByHandleFileInfo>` matching `BY_HANDLE_FILE_INFORMATION`.
        if unsafe { GetFileInformationByHandle(handle.0, info.as_mut_ptr()) } == 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: `GetFileInformationByHandle` returned non-zero and initialized all fields of `info`.
        let info = unsafe { info.assume_init() };
        if (info.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT) != 0 {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "reparse point"));
        }
        let basic = FileBasicInfo {
            CreationTime: 0,
            LastAccessTime: 0,
            LastWriteTime: 0,
            ChangeTime: 0,
            FileAttributes: (info.dwFileAttributes & !FILE_ATTRIBUTE_NORMAL) | FILE_ATTRIBUTE_HIDDEN,
        };
        // SAFETY: `handle.0` is open with `FILE_WRITE_ATTRIBUTES`; `basic` is `#[repr(C)] FileBasicInfo`
        // matching `FILE_BASIC_INFO` and passed with its exact byte size `size_of::<FileBasicInfo>()`.
        if unsafe {
            SetFileInformationByHandle(
                handle.0,
                FILE_BASIC_INFO_CLASS,
                (&raw const basic).cast(),
                std::mem::size_of::<FileBasicInfo>() as u32,
            )
        } == 0
        {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }
    #[cfg(not(windows))]
    {
        let _ = path;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn temp_dir(label: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let dir = std::env::temp_dir().join(format!(
            "marklore-dir-io-{label}-{}-{nanos}",
            std::process::id()
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn only_a_distinct_entry_at_the_target_counts_as_taken() {
        for (kind_err, raw, distinct, check_access, want) in [
            (io::ErrorKind::AlreadyExists, None, false, false, true),
            (io::ErrorKind::AlreadyExists, Some(17), false, false, true),
            (io::ErrorKind::Other, Some(80), false, true, true),
            (io::ErrorKind::Other, Some(183), false, true, true),
            (io::ErrorKind::Other, Some(80), false, false, false),
            (io::ErrorKind::PermissionDenied, Some(5), true, true, true),
            (io::ErrorKind::PermissionDenied, Some(5), false, true, false),
            (io::ErrorKind::PermissionDenied, Some(5), true, false, false),
            (io::ErrorKind::NotFound, Some(2), true, true, false),
            (io::ErrorKind::Other, Some(32), true, true, false),
            (io::ErrorKind::Other, Some(112), true, true, false),
        ] {
            assert_eq!(
                rename_error_is_target_exists(kind_err, raw, distinct, check_access),
                want
            );
        }
    }

    #[test]
    fn remove_dir_all_matching_identity_keeps_foreign_folder_and_reports_errors() {
        let root = temp_dir("remove-checked");
        let dir = root.join("staging");
        fs::create_dir(&dir).unwrap();
        let orig_id = fs_io::path_identity(&dir).unwrap();
        fs::write(dir.join("mine.txt"), b"mine").unwrap();

        // Replace staging with a foreign folder: it must survive.
        let foreign = root.join("foreign");
        fs::rename(&dir, &foreign).unwrap();
        fs::create_dir(&dir).unwrap();
        fs::write(dir.join("keep.txt"), b"keep").unwrap();
        let err = remove_dir_all_matching_identity(&dir, &orig_id).unwrap_err();
        assert!(matches!(err, RemoveDirCheckedError::Unrecognised(p) if p == dir));
        assert_eq!(fs::read(dir.join("keep.txt")).unwrap(), b"keep");

        // Missing folder counts as already gone.
        let missing = root.join("missing");
        remove_dir_all_matching_identity(&missing, &orig_id).unwrap();

        // Swap in a foreign folder between a locked attempt and its retry.
        let orig_back = root.join("orig-back");
        fs::rename(&dir, &root.join("saved-foreign")).unwrap();
        fs::rename(&foreign, &orig_back).unwrap();
        let mut attempts = 0usize;
        let err = remove_dir_all_matching_identity_with(
            &orig_back,
            &orig_id,
            3,
            |_| {},
            |p| fs::symlink_metadata(p),
            fs_io::path_identity,
            |p| {
                attempts += 1;
                if attempts == 1 {
                    fs::rename(p, root.join("moved-orig")).unwrap();
                    fs::create_dir(p).unwrap();
                    fs::write(p.join("new.txt"), b"foreign").unwrap();
                    return Err(io::Error::new(io::ErrorKind::PermissionDenied, "busy"));
                }
                fs::remove_dir_all(p)
            },
        )
        .unwrap_err();
        assert!(matches!(err, RemoveDirCheckedError::Unrecognised(p) if p == orig_back));
        assert_eq!(fs::read(orig_back.join("new.txt")).unwrap(), b"foreign");

        // Failing removal reports the path and original error.
        let failing = root.join("failing");
        fs::create_dir(&failing).unwrap();
        let failing_id = fs_io::path_identity(&failing).unwrap();
        let err = remove_dir_all_matching_identity_with(
            &failing,
            &failing_id,
            1,
            |_| {},
            |p| fs::symlink_metadata(p),
            fs_io::path_identity,
            |_| Err(io::Error::new(io::ErrorKind::PermissionDenied, "locked")),
        )
        .unwrap_err();
        match err {
            RemoveDirCheckedError::Failed { path, error } => {
                assert_eq!(path, failing);
                assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);
                assert!(error.to_string().contains("locked"));
            }
            other => panic!("unexpected error: {other:?}"),
        }

        let _ = fs::remove_dir_all(&root);
    }

    #[cfg(windows)]
    #[test]
    fn long_path_rename_no_replace_and_mark_hidden_work_past_max_path() {
        use std::os::windows::ffi::OsStrExt;
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_HIDDEN: u32 = 0x0000_0002;

        let base = temp_dir("long-path");
        let base = PathBuf::from(crate::paths::strip_verbatim_prefix(&base.to_string_lossy()));
        let deep = base.join("a".repeat(100)).join("b".repeat(100)).join("c".repeat(100));
        fs::create_dir_all(&deep).unwrap();
        let staged = deep.join("staged");
        let target = deep.join("target");
        assert!(!target.to_string_lossy().starts_with(r"\\?\"));
        assert!(target.as_os_str().encode_wide().count() > 260);

        fs::create_dir(&staged).unwrap();
        let marker = staged.join(".marklore-showcase");
        fs::write(&marker, b"{}").unwrap();
        mark_hidden(&marker).unwrap();
        let attrs = fs::symlink_metadata(&marker).unwrap().file_attributes();
        assert_ne!(attrs & FILE_ATTRIBUTE_HIDDEN, 0, "expected hidden attribute on {marker:?}");

        let staged_id = fs_io::path_identity(&staged).unwrap();
        rename_no_replace_matching_identity(&staged, &target, &staged_id).unwrap();
        assert!(!staged.exists());
        assert!(target.join(".marklore-showcase").is_file());

        // Refuses to replace an existing long-path target.
        fs::create_dir(&staged).unwrap();
        let staged_id2 = fs_io::path_identity(&staged).unwrap();
        let err = rename_no_replace_matching_identity(&staged, &target, &staged_id2).unwrap_err();
        assert!(matches!(err, RenameCheckedError::TargetExists), "{err:?}");
        assert!(staged.exists());

        let _ = fs::remove_dir_all(&base);
    }

    #[cfg(windows)]
    #[test]
    fn unopenable_source_with_existing_target_reports_source_error() {
        use std::os::windows::fs::OpenOptionsExt;
        const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;

        let root = temp_dir("locked-src");
        let src = root.join("src");
        let dst = root.join("dst");
        fs::create_dir(&src).unwrap();
        fs::create_dir(&dst).unwrap();
        let src_id = fs_io::path_identity(&src).unwrap();

        let lock = fs::OpenOptions::new()
            .read(true)
            .share_mode(0)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
            .open(&src)
            .unwrap();
        let err = rename_no_replace_matching_identity(&src, &dst, &src_id).unwrap_err();
        match err {
            RenameCheckedError::Io(e) => {
                assert_eq!(e.raw_os_error(), Some(32), "unexpected error: {e}");
            }
            other => panic!("expected source sharing error, got {other:?}"),
        }

        drop(lock);
        let _ = fs::remove_dir_all(&root);
    }
}
