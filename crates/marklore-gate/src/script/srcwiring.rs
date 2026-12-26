use std::path::Path;

use gpui::{App, AsyncApp};

use super::ActiveWindow;

fn tail_name(path: &Path) -> String {
    path.file_name()
        .unwrap_or(path.as_os_str())
        .to_string_lossy()
        .into_owned()
}

pub(super) fn try_step(
    handle: &ActiveWindow,
    cmd: &str,
    arg: &str,
    cx: &mut App,
) -> Option<Result<String, String>> {
    try_step!(cmd;
        "srcwiring-open-link" => {
            let href = arg.trim().to_string();
            if href.is_empty() {
                return Err("expected link href".into());
            }
            handle.update(cx, |e, w, cx| {
                e.open_link(&href, crate::editor::OpenDisposition::Default, w, cx);
                href
            })
        },
    )
}

/// `srcwiring-state [href]`: tabs and the active editor, read on the UI thread
/// from memory; the link's resolution and status read the disk, so they run on
/// the background executor, as the editor's own link check does.
pub(super) async fn try_async_step(
    handle: &ActiveWindow,
    cmd: &str,
    arg: &str,
    cx: &mut AsyncApp,
) -> Option<Result<String, String>> {
    if cmd != "srcwiring-state" {
        return None;
    }
    let href = arg.trim().to_string();
    let read = cx.update(|cx| {
        let s = handle.0.read(cx).map_err(|e| e.to_string())?;
        let mut tabs = Vec::new();
        for (i, t) in s.tabs.iter().enumerate() {
            let role = if s.active == Some(i) { "active" } else { "bg" };
            let name = tail_name(&t.path);
            let (root, split) = match t.editor() {
                Some(ed) => {
                    let e = ed.read(cx);
                    let r = e.library_root.as_deref().map(tail_name).unwrap_or_else(|| "none".into());
                    (r, e.is_split_shown())
                }
                None => ("lazy".into(), false),
            };
            tabs.push(format!("{name}({role},root={root},split={split})"));
        }
        let active = s.editor().map(|ed| {
            let e = ed.read(cx);
            let lib = e.library_index.as_ref().map(|lib| lib.read(cx));
            let targets = lib.map_or(0, |lib| lib.link_targets(&e.file).len());
            let link = (!href.is_empty()).then(|| (e.file.clone(), lib.map(|lib| lib.link_status_job(&e.file, &href))));
            (format!("undo={} targets={targets}", e.undo.past.len()), link)
        });
        Ok::<_, String>((tabs, active))
    });
    let (tabs, active) = match read {
        Ok(read) => read,
        Err(e) => return Some(Err(e)),
    };
    let active_info = match active {
        Some((mut extra, Some((file, status)))) => {
            let link = cx
                .background_executor()
                .spawn(async move {
                    let resolved = match crate::links::resolve_link(&file, &href) {
                        crate::links::ResolvedLink::Note { display, .. } => format!("note:{display}"),
                        crate::links::ResolvedLink::MissingNote { display, .. } => format!("missing:{display}"),
                        other => format!("{other:?}"),
                    };
                    let status = status.map_or_else(|| "no-index".to_string(), |job| format!("{:?}", job()));
                    format!(" link={resolved} status={status}")
                })
                .await;
            extra.push_str(&link);
            extra
        }
        Some((extra, None)) => extra,
        None => "no-editor".into(),
    };
    Some(Ok(format!("tabs=[{}] {active_info}", tabs.join(", "))))
}
