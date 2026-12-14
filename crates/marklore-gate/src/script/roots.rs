use std::path::Path;

use gpui::App;

use super::ActiveWindow;

pub(super) fn try_step(handle: &ActiveWindow, cmd: &str, arg: &str, cx: &mut App) -> Option<Result<String, String>> {
    try_step!(cmd;
        "roots-pick" => handle.0.update(cx, |s, w, cx| {
            s.open_folder_dialog(w, cx);
            String::new()
        }).map_err(|e| e.to_string()),
        "roots-state" | "expect-roots" => handle.0.read(cx).map_err(|e| e.to_string()).and_then(|s| {
            let tree = s.tree.as_ref().ok_or("no library tree")?;
            let name = |path: &Path| path.file_name().unwrap_or(path.as_os_str()).to_string_lossy().into_owned();
            let mut rows = Vec::new();
            if let Some(outside) = &tree.outside {
                rows.push(format!("outside:{}", name(outside)));
            }
            rows.extend(tree.roots.paths().map(|p| {
                format!("{}{}", name(p), if tree.roots.folded(p) { ":folded" } else { "" })
            }));
            let state = rows.join("|");
            if cmd == "expect-roots" && state != arg {
                return Err(format!("expected {arg:?}, got {state:?}"));
            }
            Ok(state)
        }),
        "root-row-point" => handle.0.read(cx).map_err(|e| e.to_string()).and_then(|s| {
            let tree = s.tree.as_ref().ok_or("no library tree")?;
            let path = tree.outside.iter().map(|p| p.as_path()).chain(tree.roots.paths())
                .find(|p| p.file_name().is_some_and(|name| name == arg))
                .ok_or("no matching root row")?;
            let point = tree.row_bounds.borrow().get(path).ok_or("root row not visible")?.center();
            Ok(format!("{} {}", f32::from(point.x), f32::from(point.y)))
        }),
    )
}
