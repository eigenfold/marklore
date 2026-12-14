use marklore_core::i18n::t;

use super::{APPLICATION_NAME, DesktopOs, LEGACY_NAME};

const RUN_KEY: &str = r"HKCU\Software\Microsoft\Windows\CurrentVersion\Run";
pub(crate) const BACKGROUND_ARG: &str = "--background";

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) enum LoginStatus {
    #[default]
    Unavailable,
    Off,
    OtherCopy,
    Disabled,
    Enabled,
}

impl LoginStatus {
    pub(crate) fn for_this_copy(self) -> bool {
        matches!(self, Self::Enabled | Self::Disabled)
    }
}

pub(super) fn status(os: &dyn DesktopOs, executable: &str) -> LoginStatus {
    if !os.is_supported() {
        return LoginStatus::Unavailable;
    }
    let entry = os.reg_query_sz(RUN_KEY, Some(APPLICATION_NAME));
    if let Some(entry) = entry.filter(|s| !s.is_empty()) {
        let entry = entry.trim();
        let parsed = if let Some(quoted) = entry.strip_prefix('"') {
            quoted.split_once('"')
        } else {
            entry.split_once(char::is_whitespace)
        };
        if parsed.is_some_and(|(path, arg)| {
            path.eq_ignore_ascii_case(executable) && arg.trim() == BACKGROUND_ARG
        }) {
            // Startup Apps stores the disabled bit separately from the Run command.
            return if os.startup_approval().is_some_and(|byte| byte & 1 != 0) {
                LoginStatus::Disabled
            } else {
                LoginStatus::Enabled
            };
        }
        return LoginStatus::OtherCopy;
    }
    if os.reg_query_sz(RUN_KEY, Some(LEGACY_NAME)).is_some_and(|s| !s.is_empty()) {
        LoginStatus::OtherCopy
    } else {
        LoginStatus::Off
    }
}

pub(super) fn set_startup(os: &mut dyn DesktopOs, executable: &str, enabled: bool) -> Result<(), String> {
    use super::{RegValueKind, validate_executable};

    if !os.is_supported() {
        return Err(t("仅 Windows 支持开机启动").into());
    }
    if enabled {
        validate_executable(executable)?;
        let command = format!(r#""{executable}" {BACKGROUND_ARG}"#);
        os.reg_set(RUN_KEY, Some(APPLICATION_NAME), RegValueKind::RegSz, &command)?;
    } else {
        os.reg_delete_value(RUN_KEY, APPLICATION_NAME);
    }
    os.reg_delete_value(RUN_KEY, LEGACY_NAME);
    let state = status(os, executable);
    if (enabled && !state.for_this_copy()) || (!enabled && state != LoginStatus::Off) {
        return Err(t("未能更新开机启动项").into());
    }
    Ok(())
}

pub(super) fn open_settings(os: &mut dyn DesktopOs) -> Result<(), String> {
    if !os.is_supported() {
        return Err(t("仅 Windows 支持启动应用设置").into());
    }
    os.open_external_uri("ms-settings:startupapps")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::desktop::{OsOp, RecordingOs, RegValueKind};

    const EXE: &str = r"D:\笔记 库\marklore.exe";

    #[test]
    fn startup_is_opt_in_and_updates_the_other_copy() {
        let mut os = RecordingOs::default();
        assert_eq!(status(&os, EXE), LoginStatus::Off);
        assert!(os.ops.is_empty());
        os.reg_set(RUN_KEY, Some(LEGACY_NAME), RegValueKind::RegSz, r"D:\old\folio.exe").unwrap();
        assert_eq!(status(&os, EXE), LoginStatus::OtherCopy);
        os.reg_set(RUN_KEY, Some(APPLICATION_NAME), RegValueKind::RegSz, r#""D:\old\marklore.exe" --background"#).unwrap();
        assert_eq!(status(&os, EXE), LoginStatus::OtherCopy);

        set_startup(&mut os, EXE, true).unwrap();
        assert_eq!(status(&os, EXE), LoginStatus::Enabled);
        assert_eq!(os.reg_query_sz(RUN_KEY, Some(APPLICATION_NAME)).unwrap(),
            r#""D:\笔记 库\marklore.exe" --background"#);
        assert!(os.reg_query_sz(RUN_KEY, Some(LEGACY_NAME)).is_none());

        os.startup_approval = Some(3);
        assert_eq!(status(&os, EXE), LoginStatus::Disabled);
        set_startup(&mut os, EXE, false).unwrap();
        assert_eq!(status(&os, EXE), LoginStatus::Off);
        assert_eq!(os.startup_approval, Some(3));
    }

    #[test]
    fn startup_management_uses_the_desktop_backend() {
        let mut os = RecordingOs::default();
        open_settings(&mut os).unwrap();
        assert!(matches!(os.ops.as_slice(), [OsOp::OpenExternalUri(uri)] if uri == "ms-settings:startupapps"));
    }
}
