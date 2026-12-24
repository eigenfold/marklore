//! App-wide local image grants. File grants live only in memory.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use gpui::{App, Global};
use marklore_core::images::ImageGrants;

struct GrantState(Arc<ImageGrants>);

impl Global for GrantState {}

fn grants_path() -> PathBuf {
    crate::desktop::data_path("marklore-gate.image-dirs")
}

pub(crate) fn snapshot(cx: &mut App) -> Arc<ImageGrants> {
    if cx.try_global::<GrantState>().is_none() {
        let directories = std::fs::read_to_string(grants_path())
            .unwrap_or_default()
            .lines()
            .map(PathBuf::from)
            .filter(|path| path.is_absolute())
            .collect();
        cx.set_global(GrantState(Arc::new(ImageGrants {
            directories,
            ..ImageGrants::default()
        })));
    }
    cx.global::<GrantState>().0.clone()
}

/// The `file:` address of the picture that `src` names in the note at
/// `note_path`, when the note shows that file without asking. It shows no AVIF.
pub(crate) fn shown_file_url(
    note_path: &Path,
    library_root: Option<&Path>,
    src: &str,
    grants: &ImageGrants,
) -> Option<String> {
    let info = super::resolve_local_for_note(note_path, library_root, src).ok()?.info(grants).ok()?;
    let avif = info.path.extension().is_some_and(|ext| ext.eq_ignore_ascii_case("avif"));
    (info.authorized && !avif).then(|| marklore_core::paths::file_url(&info.path))?
}

pub(crate) fn allow_file(path: PathBuf, cx: &mut App) {
    Arc::make_mut(&mut cx.global_mut::<GrantState>().0).files.insert(path);
}

pub(crate) fn remember_directory(directory: &Path, cx: &mut App) -> std::io::Result<()> {
    let mut grants = snapshot(cx);
    if !Arc::make_mut(&mut grants).directories.insert(directory.to_owned()) {
        return Ok(());
    }
    let mut lines = Vec::new();
    for path in &grants.directories {
        let line = path.to_str().filter(|line| !line.contains(['\r', '\n']))
            .ok_or(std::io::ErrorKind::InvalidData)?;
        lines.push(line);
    }
    lines.sort_unstable();
    let path = grants_path();
    crate::settings::write_atomic(&path, lines.join("\n").as_bytes())?;
    cx.global_mut::<GrantState>().0 = grants;
    Ok(())
}
