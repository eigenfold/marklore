//! Gate adapter over `marklore_core::data_dir` that wires startup dialogs,
//! single-instance portable-pipe probing, and test-mode isolation.

use std::path::PathBuf;

use marklore_core::data_dir::{self, AppDataRoot};
#[cfg(test)]
pub(crate) use marklore_core::data_dir::{FOREIGN_APPDATA_NOTICE, resolve_mcp_env_dir};
#[cfg(test)]
use marklore_core::data_dir::DataPaths;
pub(crate) use marklore_core::data_dir::{
    DATA_DIR_ENV, DataDirInfo, DataSource, LEGACY_DATA_DIR_ENV, PortableStatus, RetryChoice,
    StartupBlock, active_root, exe_dir, info, is_initialized, paths, status,
};

#[cfg_attr(not(any(test, feature = "shot")), allow(dead_code))]
pub(crate) const SHOWCASE_DIR_ENV: &str = "MARKLORE_SHOWCASE_DIR";

pub(crate) fn init(scripted: bool) -> Result<(), StartupBlock> {
    let app_data = if scripted || cfg!(test) {
        AppDataRoot::Off
    } else {
        AppDataRoot::System
    };
    let install_roots: Option<&[PathBuf]> = if cfg!(test) { Some(&[]) } else { None };
    data_dir::init_with(
        cfg!(windows) && !scripted,
        !scripted,
        false,
        app_data,
        install_roots,
        |block| crate::desktop::prompt_startup_block(scripted, block),
        crate::desktop::is_data_dir_pipe_active,
    )
}

pub(crate) fn path(name: &str) -> PathBuf {
    let app_data = if cfg!(test) {
        AppDataRoot::Off
    } else {
        AppDataRoot::System
    };
    let install_roots: Option<&[PathBuf]> = if cfg!(test) { Some(&[]) } else { None };
    data_dir::path_with_app_data(name, app_data, install_roots)
}

pub(crate) fn documents_dir() -> Option<PathBuf> {
    #[cfg(any(test, feature = "shot"))]
    if let Some(val) = std::env::var_os(SHOWCASE_DIR_ENV) {
        let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
        if let Some(dir) = data_dir::parse_env_dir_with_cwd(Some(val), &cwd) {
            return Some(dir);
        }
    }
    if crate::appshell::scripted() || cfg!(test) {
        return None;
    }
    data_dir::system_documents_dir()
}

pub(super) fn existing_data_dir_readonly() -> Option<PathBuf> {
    let app_data = if cfg!(test) {
        AppDataRoot::Off
    } else {
        AppDataRoot::System
    };
    let install_roots: Option<&[PathBuf]> = if cfg!(test) { Some(&[]) } else { None };
    data_dir::existing_data_dir_readonly(
        app_data,
        install_roots,
        crate::desktop::is_data_dir_pipe_active,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use marklore_core::data_dir::{APPDATA_SUBDIR, DISABLED_MARK, PORTABLE_FOLDER};
    use std::fs;
    use std::path::Path;
    use std::sync::atomic::{AtomicU32, Ordering};

    static NEXT: AtomicU32 = AtomicU32::new(0);

    struct Fixture(PathBuf);

    impl Fixture {
        fn new() -> Self {
            let name = format!("portable-pipe-test-{}-{}", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed));
            let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target").join(name);
            fs::create_dir_all(&path).unwrap();
            Self(path)
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn active_portable_pipe_prevents_retiring_disabled_folder() {
        let fixture = Fixture::new();
        let exe_dir = fixture.0.join("exe");
        let appdata = fixture.0.join("appdata");
        let portable_dir = exe_dir.join(PORTABLE_FOLDER);
        fs::create_dir_all(&portable_dir).unwrap();
        fs::write(portable_dir.join(DISABLED_MARK), "switched off\n").unwrap();
        let exe = exe_dir.join("marklore.exe");

        let pipe = crate::desktop::pipe_name_for_data_dir(&portable_dir);
        let guard = match crate::desktop::try_acquire_named(&pipe, &exe_dir, false, &[]) {
            crate::desktop::SingleInstance::Primary(g, _inbox) => g,
            _ => panic!("expected primary pipe for portable dir"),
        };

        // While Instance 1 holds the portable dir's pipe, Instance 2 must not retire data/ or switch to AppData.
        let second = DataPaths::resolve_checked_with(
            &exe,
            true,
            true,
            None,
            AppDataRoot::Fixed(Some(appdata.clone())),
            &[],
            |_| RetryChoice::Exit,
            crate::desktop::is_data_dir_pipe_active,
        )
        .unwrap();
        assert_eq!(second.source(), DataSource::Portable);
        assert_eq!(second.root(), portable_dir);
        assert!(portable_dir.join(DISABLED_MARK).exists());
        assert!(!exe_dir.join("data-disabled").exists());
        assert!(!appdata.join(APPDATA_SUBDIR).exists());

        // Once Instance 1 exits (guard dropped), a fresh launch retires data/ and uses AppData.
        drop(guard);
        let after = DataPaths::resolve_checked_with(
            &exe,
            true,
            true,
            None,
            AppDataRoot::Fixed(Some(appdata.clone())),
            &[],
            |_| RetryChoice::Exit,
            crate::desktop::is_data_dir_pipe_active,
        )
        .unwrap();
        assert_eq!(after.source(), DataSource::AppData);
        assert!(!portable_dir.exists());
        assert!(exe_dir.join("data-disabled").is_dir());
    }
}
