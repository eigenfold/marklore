//! Locate Claude Code without reading any Claude settings.

use std::{
    env,
    ffi::{OsStr, OsString},
    fs, io,
    path::{Path, PathBuf},
    process::Command,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Platform {
    Windows,
    MacOs,
    Other,
}

impl Platform {
    const fn current() -> Self {
        if cfg!(windows) {
            Self::Windows
        } else if cfg!(target_os = "macos") {
            Self::MacOs
        } else {
            Self::Other
        }
    }

    const fn claude_names(self) -> &'static [&'static str] {
        match self {
            Self::Windows => &["claude.exe", "claude.cmd"],
            Self::MacOs | Self::Other => &["claude"],
        }
    }

    const fn node_name(self) -> &'static str {
        match self {
            Self::Windows => "node.exe",
            Self::MacOs | Self::Other => "node",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Claude {
    pub command: PathBuf,
    pub args: Vec<PathBuf>,
}

pub fn is_batch_script(path: &Path) -> bool {
    path.extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("cmd") || ext.eq_ignore_ascii_case("bat"))
}

fn push_cmd_token(raw: &str, allow_quotes: bool, out: &mut String) -> io::Result<()> {
    if raw.chars().any(|c| matches!(c, '\0' | '\r' | '\n')) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "control character in cmd.exe argument",
        ));
    }
    if !allow_quotes && raw.contains('"') {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "double quote in cmd.exe program path",
        ));
    }
    out.push('"');
    let mut backslashes = 0usize;
    for ch in raw.chars() {
        match ch {
            '\\' => {
                backslashes += 1;
                out.push('\\');
            }
            '"' => {
                for _ in 0..backslashes {
                    out.push('\\');
                }
                backslashes = 0;
                out.push_str("\"\"");
            }
            '%' => {
                for _ in 0..backslashes {
                    out.push('\\');
                }
                backslashes = 0;
                out.push_str("\"^%\"");
            }
            _ => {
                backslashes = 0;
                out.push(ch);
            }
        }
    }
    for _ in 0..backslashes {
        out.push('\\');
    }
    out.push('"');
    Ok(())
}

/// Formats a command line for `cmd.exe /d /s /c "<tokens>"` without shell
/// injection or `%VAR%` expansion while preserving exact `CommandLineToArgvW`
/// arguments across batch script `%*` forwarding.
pub fn format_cmd_command_line(program: &Path, args: &[&OsStr]) -> io::Result<OsString> {
    let program_str = program.to_str().ok_or_else(|| {
        io::Error::new(io::ErrorKind::InvalidInput, "non-UTF-8 batch script path")
    })?;
    let mut out = String::from("\"");
    push_cmd_token(program_str, false, &mut out)?;
    for arg in args {
        let arg_str = arg.to_str().ok_or_else(|| {
            io::Error::new(io::ErrorKind::InvalidInput, "non-UTF-8 cmd.exe argument")
        })?;
        out.push(' ');
        push_cmd_token(arg_str, true, &mut out)?;
    }
    out.push('"');
    Ok(OsString::from(out))
}

impl Claude {
    /// Builds a `Command` that runs `.cmd`/`.bat` scripts safely via
    /// `cmd.exe /d /s /c` on Windows and executes other binaries directly.
    pub fn command<I, S>(&self, extra_args: I) -> io::Result<Command>
    where
        I: IntoIterator<Item = S>,
        S: AsRef<OsStr>,
    {
        let extra: Vec<OsString> = extra_args
            .into_iter()
            .map(|s| s.as_ref().to_owned())
            .collect();
        #[cfg(windows)]
        if is_batch_script(&self.command) {
            use std::os::windows::process::CommandExt;
            let comspec = env::var_os("ComSpec")
                .filter(|v| !v.is_empty())
                .unwrap_or_else(|| OsString::from("cmd.exe"));
            let all_args: Vec<&OsStr> = self
                .args
                .iter()
                .map(|p| p.as_os_str())
                .chain(extra.iter().map(OsString::as_os_str))
                .collect();
            let raw = format_cmd_command_line(&self.command, &all_args)?;
            let mut cmd = Command::new(comspec);
            cmd.args(["/d", "/s", "/c"]).raw_arg(raw);
            return Ok(cmd);
        }
        let mut cmd = Command::new(&self.command);
        cmd.args(&self.args).args(&extra);
        Ok(cmd)
    }
}

fn executable(path: PathBuf) -> Option<PathBuf> {
    path.is_file()
        .then(|| std::path::absolute(path).ok())
        .flatten()
}

fn split_paths_for(platform: Platform, path: &OsStr) -> Vec<PathBuf> {
    if platform == Platform::Windows && !cfg!(windows) {
        path.to_string_lossy()
            .split(';')
            .map(|s| s.trim_matches('"'))
            .filter(|s| !s.is_empty())
            .map(PathBuf::from)
            .collect()
    } else {
        env::split_paths(path)
            .filter(|dir| !dir.as_os_str().is_empty())
            .collect()
    }
}

fn first_in_dir(dir: &Path, names: &[&str]) -> Option<PathBuf> {
    names.iter().find_map(|name| executable(dir.join(name)))
}

fn on_path(platform: Platform, path: &OsStr, names: &[&str]) -> Option<PathBuf> {
    split_paths_for(platform, path)
        .into_iter()
        .find_map(|dir| first_in_dir(&dir, names))
}

fn roaming_dir(home: Option<&Path>, appdata: Option<&Path>) -> Option<PathBuf> {
    appdata
        .filter(|p| !p.as_os_str().is_empty())
        .map(Path::to_owned)
        .or_else(|| Some(home?.join("AppData").join("Roaming")))
}

fn bundled(folder: &Path, names: &[&str]) -> Option<PathBuf> {
    let mut versions: Vec<_> = fs::read_dir(folder)
        .ok()?
        .filter_map(|entry| {
            let entry = entry.ok()?;
            let name = entry.file_name();
            let mut version: Vec<u64> = name
                .to_str()?
                .split('.')
                .map(|part| {
                    part.bytes()
                        .all(|b| b.is_ascii_digit())
                        .then(|| part.parse().ok())
                        .flatten()
                })
                .collect::<Option<_>>()?;
            while version.last() == Some(&0) {
                version.pop();
            }
            Some((version, entry.path()))
        })
        .collect();
    versions.sort_by(|a, b| b.0.cmp(&a.0));
    versions.into_iter().find_map(|(_, dir)| {
        first_in_dir(&dir, names).or_else(|| {
            fs::read_dir(dir)
                .ok()?
                .flatten()
                .find_map(|entry| first_in_dir(&entry.path(), names))
        })
    })
}

fn override_command_for(platform: Platform, program: &Path, path: &OsStr) -> Option<Claude> {
    let program = executable(program.to_owned())?;
    if program
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("mjs"))
    {
        Some(Claude {
            command: on_path(platform, path, &[platform.node_name()])?,
            args: vec![program],
        })
    } else {
        Some(Claude {
            command: program,
            args: Vec::new(),
        })
    }
}

/// An explicit override is authoritative, including when it cannot be found.
/// A JavaScript fixture runs under Node, the gate's counterpart to Electron's Node mode.
pub fn override_command(program: &Path, path: &OsStr) -> Option<Claude> {
    override_command_for(Platform::current(), program, path)
}

fn find_for(
    platform: Platform,
    home: Option<&Path>,
    path: &OsStr,
    appdata: Option<&Path>,
    program: Option<&Path>,
) -> Option<Claude> {
    if let Some(program) = program.filter(|p| !p.as_os_str().is_empty()) {
        return override_command_for(platform, program, path);
    }
    let names = platform.claude_names();
    let command = on_path(platform, path, names)
        .or_else(|| first_in_dir(&home?.join(".local").join("bin"), names))
        .or_else(|| {
            if platform == Platform::Windows {
                first_in_dir(&roaming_dir(home, appdata)?.join("npm"), names)
            } else {
                None
            }
        })
        .or_else(|| {
            if platform == Platform::MacOs {
                ["/opt/homebrew/bin/claude", "/usr/local/bin/claude"]
                    .into_iter()
                    .find_map(|p| executable(p.into()))
            } else {
                None
            }
        })
        .or_else(|| {
            let app = match platform {
                Platform::Windows => roaming_dir(home, appdata)?.join("Claude"),
                Platform::MacOs => home?
                    .join("Library")
                    .join("Application Support")
                    .join("Claude"),
                Platform::Other => return None,
            };
            bundled(&app.join("claude-code"), names)
        })?;
    Some(Claude {
        command,
        args: Vec::new(),
    })
}

pub fn find(
    home: Option<&Path>,
    path: &OsStr,
    appdata: Option<&Path>,
    program: Option<&Path>,
) -> Option<Claude> {
    find_for(Platform::current(), home, path, appdata, program)
}

pub fn from_env() -> Option<Claude> {
    let var = |name| env::var_os(name).filter(|value| !value.is_empty());
    let home = if cfg!(windows) {
        var("USERPROFILE").or_else(|| var("HOME"))
    } else {
        var("HOME")
    };
    let path = var("PATH").or_else(|| var("Path")).unwrap_or_default();
    find(
        home.as_deref().map(Path::new),
        &path,
        var("APPDATA").as_deref().map(Path::new),
        var("FOLIO_CLAUDE").as_deref().map(Path::new),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn location_order_and_overrides_use_only_injected_paths() -> std::io::Result<()> {
        let scratch = tempfile::tempdir()?;
        let home = scratch.path();
        let path = home.join("path");
        let local = home.join(".local/bin");
        let bin = Platform::current().claude_names()[0];
        for dir in [&path, &local] {
            fs::create_dir_all(dir)?;
            fs::write(dir.join(bin), "fixture")?;
        }
        let lookup = |program: Option<&Path>| find(Some(home), path.as_os_str(), Some(home), program);
        assert_eq!(lookup(None).unwrap().command, path.join(bin));
        assert!(lookup(Some(&home.join("missing"))).is_none());
        assert_eq!(
            lookup(Some(&local.join(bin))).unwrap().command,
            local.join(bin)
        );
        fs::remove_file(path.join(bin))?;
        assert_eq!(lookup(None).unwrap().command, local.join(bin));
        Ok(())
    }

    #[test]
    fn bundled_versions_are_numeric_and_can_be_nested() -> std::io::Result<()> {
        let scratch = tempfile::tempdir()?;
        let names = Platform::current().claude_names();
        let bin = names[0];
        for (dir, installed) in [
            ("9", true),
            ("10.1/copy", true),
            ("11", false),
            ("dev", true),
        ] {
            let dir = scratch.path().join(dir);
            fs::create_dir_all(&dir)?;
            if installed {
                fs::write(dir.join(bin), "fixture")?;
            }
        }
        assert_eq!(
            bundled(scratch.path(), names),
            Some(scratch.path().join("10.1/copy").join(bin))
        );
        Ok(())
    }

    #[test]
    fn windows_lookup_finds_npm_and_path_claude_cmd() -> std::io::Result<()> {
        let scratch = tempfile::tempdir()?;
        let home = scratch.path().join("home");
        let appdata = home.join("AppData/Roaming");
        let npm = appdata.join("npm");
        let path1 = scratch.path().join("p1");
        let path2 = scratch.path().join("p2");
        for dir in [&npm, &path1, &path2] {
            fs::create_dir_all(dir)?;
        }

        // 1. %APPDATA%\npm\claude.cmd found when not on PATH or .local/bin.
        fs::write(npm.join("claude.cmd"), "@echo off\r\n")?;
        assert_eq!(
            find_for(Platform::Windows, Some(&home), OsStr::new(""), Some(&appdata), None)
                .unwrap()
                .command,
            npm.join("claude.cmd")
        );
        // Fallback to home\AppData\Roaming\npm when APPDATA is unset.
        assert_eq!(
            find_for(Platform::Windows, Some(&home), OsStr::new(""), None, None)
                .unwrap()
                .command,
            npm.join("claude.cmd")
        );

        // 2. PATH claude.cmd in earlier entry beats claude.exe in later entry.
        fs::write(path1.join("claude.cmd"), "@echo off\r\n")?;
        fs::write(path2.join("claude.exe"), "exe")?;
        let joined = format!("{};{}", path1.display(), path2.display());
        assert_eq!(
            find_for(Platform::Windows, Some(&home), OsStr::new(&joined), Some(&appdata), None)
                .unwrap()
                .command,
            path1.join("claude.cmd")
        );

        // 3. Inside the same PATH directory, claude.exe beats claude.cmd.
        fs::write(path1.join("claude.exe"), "exe")?;
        assert_eq!(
            find_for(Platform::Windows, Some(&home), OsStr::new(&joined), Some(&appdata), None)
                .unwrap()
                .command,
            path1.join("claude.exe")
        );

        // 4. Explicit override accepts a .cmd file.
        assert!(is_batch_script(&npm.join("claude.cmd")));
        assert!(!is_batch_script(&path1.join("claude.exe")));
        assert_eq!(
            override_command_for(Platform::Windows, &npm.join("claude.cmd"), OsStr::new(""))
                .unwrap()
                .command,
            npm.join("claude.cmd")
        );
        Ok(())
    }

    #[test]
    fn cmd_wrapper_quotes_safely_and_blocks_shell_injection() {
        let prog = Path::new(r"C:\Users\Owner & Test\AppData\Roaming\npm\claude.cmd");
        let args = [
            OsStr::new("a&b|c<d>e(f)g^h;i,j=k"),
            OsStr::new(""),
            OsStr::new("x%TEMP%y"),
            OsStr::new(r#"p" & echo PWNED"#),
            OsStr::new(r"c:\dir\"),
            OsStr::new(r#"a\"b"#),
            OsStr::new("中文 笔记.md"),
        ];
        let cmdline = format_cmd_command_line(prog, &args).unwrap();
        let text = cmdline.to_str().unwrap();
        assert!(text.starts_with('"') && text.ends_with('"'));
        let inner = &text[1..text.len() - 1];
        assert_eq!(
            inner,
            concat!(
                r#""C:\Users\Owner & Test\AppData\Roaming\npm\claude.cmd""#,
                r#" "a&b|c<d>e(f)g^h;i,j=k""#,
                r#" """#,
                r#" "x"^%"TEMP"^%"y""#,
                r#" "p"" & echo PWNED""#,
                r#" "c:\dir\\""#,
                r#" "a\\""b""#,
                r#" "中文 笔记.md""#,
            )
        );
        assert_eq!(inner.matches('"').count() % 2, 0);

        for bad in ["bad\nline", "bad\rline", "bad\0nul"] {
            let err = format_cmd_command_line(prog, &[OsStr::new(bad)]).unwrap_err();
            assert_eq!(err.kind(), io::ErrorKind::InvalidInput);
        }
        let bad_prog = Path::new(r#"C:\bad"path\claude.cmd"#);
        assert_eq!(
            format_cmd_command_line(bad_prog, &[]).unwrap_err().kind(),
            io::ErrorKind::InvalidInput
        );
    }
}
