use gpui::{App, AppContext};

use super::ActiveWindow;
use crate::log;

pub(super) fn try_step(
    handle: &ActiveWindow,
    cmd: &str,
    arg: &str,
    cx: &mut App,
) -> Option<Result<String, String>> {
    let any: gpui::AnyWindowHandle = (*handle).into();
    try_step!(cmd;
        "mem-stats" => {
            let label = if arg.trim().is_empty() { "now" } else { arg.trim() };
            cx.update_window(any, |root_view, window, cx| {
                let shell_entity = root_view
                    .downcast::<crate::shell::Shell>()
                    .map_err(|_| "root view is not Shell".to_string())?;
                let shell = shell_entity.read(cx);
                let (summary, lines) = crate::memprof::snapshot_report(label, shell, window, cx);
                for line in lines {
                    log(&line);
                }
                Ok::<String, String>(summary)
            }).map_err(|e| e.to_string())?
        },
        "mem-assert-private" => {
            let limit_mb: f64 = arg.trim().parse().map_err(|_| format!("expected <max_mb>, got {arg:?}"))?;
            let os = crate::memprof::os_mem_info();
            let priv_mb = os.private_bytes as f64 / (1024.0 * 1024.0);
            if priv_mb > limit_mb {
                Err(format!("private memory {priv_mb:.2}MB exceeds limit {limit_mb:.2}MB"))
            } else {
                Ok(format!("ok priv={priv_mb:.2}MB <= {limit_mb:.2}MB"))
            }
        },
        "mem-assert-subsystem" => {
            let mut parts = arg.split_whitespace();
            let name = parts.next().unwrap_or("");
            let limit_mb: f64 = parts
                .next()
                .and_then(|s| s.parse().ok())
                .ok_or_else(|| format!("expected <name> <max_mb>, got {arg:?}"))?;
            let shell = handle.0.read(cx).map_err(|e| e.to_string())?;
            let bytes = crate::memprof::subsystem_bytes(name, shell, cx)
                .ok_or_else(|| format!("unknown subsystem {name:?}"))?;
            let used_mb = bytes as f64 / (1024.0 * 1024.0);
            if used_mb > limit_mb {
                Err(format!("subsystem {name} {used_mb:.2}MB exceeds limit {limit_mb:.2}MB"))
            } else {
                Ok(format!("ok {name}={used_mb:.2}MB <= {limit_mb:.2}MB"))
            }
        },
    )
}
