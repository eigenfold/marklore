//! Single-instance message framing, argument resolution and window visibility policy.

use std::path::{Path, PathBuf};

use super::BACKGROUND_ARG;

const HANDOFF_MAGIC: &[u8; 4] = b"MLH1";
pub(super) const MAX_HANDOFF_BYTES: usize = 65536;
pub(crate) const QUIT_ARG: &str = "--quit";

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Handoff {
    pub paths: Vec<PathBuf>,
    pub background: bool,
    pub quit: bool,
}

fn is_path_absolute(arg: &str) -> bool {
    let b = arg.as_bytes();
    matches!(b.first(), Some(b'\\' | b'/'))
        || (b.len() >= 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && matches!(b[2], b'\\' | b'/'))
}

fn has_uri_scheme(arg: &str) -> bool {
    let Some((scheme, _)) = arg.split_once(':') else {
        return false;
    };
    let mut chars = scheme.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    first.is_ascii_alphabetic()
        && chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'))
}

pub fn encode_handoff(cwd: &Path, args: &[PathBuf]) -> Vec<u8> {
    let mut payload = Vec::with_capacity(256);
    payload.extend_from_slice(HANDOFF_MAGIC);
    payload.push(0);
    payload.extend_from_slice(cwd.to_string_lossy().as_bytes());
    for arg in args {
        let s = arg.to_string_lossy();
        if s.is_empty() || s.as_bytes().contains(&0) {
            continue;
        }
        if payload.len() + 1 + s.len() > MAX_HANDOFF_BYTES {
            break;
        }
        payload.push(0);
        payload.extend_from_slice(s.as_bytes());
    }
    let len = (payload.len() as u32).to_le_bytes();
    let mut framed = Vec::with_capacity(4 + payload.len());
    framed.extend_from_slice(&len);
    framed.extend_from_slice(&payload);
    framed
}

pub(super) fn decode_handoff_len(header: [u8; 4]) -> Option<usize> {
    let len = u32::from_le_bytes(header) as usize;
    (1..=MAX_HANDOFF_BYTES).contains(&len).then_some(len)
}

pub fn decode_handoff(payload: &[u8]) -> Option<(PathBuf, Vec<String>)> {
    let mut parts = payload.split(|&b| b == 0);
    if parts.next()? != HANDOFF_MAGIC {
        return None;
    }
    let cwd_bytes = parts.next()?;
    let cwd = PathBuf::from(String::from_utf8_lossy(cwd_bytes).into_owned());
    let args = parts
        .map(|p| String::from_utf8_lossy(p).into_owned())
        .filter(|s| !s.is_empty())
        .collect();
    Some((cwd, args))
}

pub fn resolve_handoff_paths(cwd: &Path, raw_args: &[String]) -> Vec<PathBuf> {
    let mut out = Vec::new();
    for arg in raw_args {
        if arg.is_empty() || arg.starts_with('-') {
            continue;
        }
        if is_path_absolute(arg) {
            out.push(PathBuf::from(arg));
        } else if !has_uri_scheme(arg) {
            out.push(cwd.join(arg));
        }
    }
    out
}

pub fn resolve_handoff(cwd: &Path, raw_args: &[String]) -> Handoff {
    Handoff {
        paths: resolve_handoff_paths(cwd, raw_args),
        background: raw_args.iter().any(|arg| arg == BACKGROUND_ARG),
        quit: raw_args.iter().any(|arg| arg == QUIT_ARG),
    }
}

pub(super) fn should_show_on_second_instance<'a>(
    background: bool,
    mut paths: impl Iterator<Item = (&'a Path, bool)>,
) -> bool {
    !background
        || paths.any(|(p, is_dir)| {
            is_dir
                || p.file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| marklore_core::treeops::openable_extension(n).is_some())
        })
}

pub(super) fn encode_handoff_args(background: bool, paths: &[PathBuf]) -> Vec<PathBuf> {
    if !background {
        return paths.to_vec();
    }
    let mut out = Vec::with_capacity(paths.len() + 1);
    out.push(PathBuf::from(BACKGROUND_ARG));
    out.extend(paths.iter().cloned());
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::desktop::{self, SingleInstance, send_quit_to_pipe, try_acquire_named};

    #[test]
    fn handoff_roundtrip_and_path_resolution() {
        let cwd = PathBuf::from(r"D:\notes\work");
        let args = vec![
            PathBuf::from("today.md"),
            PathBuf::from(r"C:\other\guide.markdown"),
            PathBuf::from("--background"),
            PathBuf::from("https://example.com/note"),
            PathBuf::from("sub/readme.md"),
        ];
        let framed = encode_handoff(&cwd, &args);
        let len = u32::from_le_bytes(framed[..4].try_into().unwrap()) as usize;
        assert_eq!(len + 4, framed.len());

        let (decoded_cwd, decoded_args) = decode_handoff(&framed[4..]).expect("valid frame");
        assert_eq!(decoded_cwd, cwd);
        let resolved = resolve_handoff_paths(&decoded_cwd, &decoded_args);
        assert_eq!(
            resolved,
            vec![
                cwd.join("today.md"),
                PathBuf::from(r"C:\other\guide.markdown"),
                cwd.join("sub/readme.md"),
            ]
        );

        let empty_framed = encode_handoff(&cwd, &[]);
        let (ecwd, eargs) = decode_handoff(&empty_framed[4..]).expect("valid empty frame");
        assert!(resolve_handoff_paths(&ecwd, &eargs).is_empty());
    }

    #[test]
    fn handoff_payload_limit_excludes_the_length_header() {
        let cwd = Path::new(".");
        // Magic, NUL, cwd, NUL, then the argument.
        let mut arg = "a".repeat(MAX_HANDOFF_BYTES - HANDOFF_MAGIC.len() - 3);
        let frame = encode_handoff(cwd, &[PathBuf::from(&arg)]);
        assert_eq!(frame.len(), 4 + MAX_HANDOFF_BYTES);
        assert_eq!(decode_handoff_len(frame[..4].try_into().unwrap()), Some(MAX_HANDOFF_BYTES));
        assert_eq!(decode_handoff(&frame[4..]), Some((cwd.to_owned(), vec![arg.clone()])));

        arg.push('a');
        let over = (MAX_HANDOFF_BYTES + 1) as u32;
        assert_eq!(decode_handoff_len(over.to_le_bytes()), None);
        assert_eq!(decode_handoff_len([0; 4]), None);
        assert_eq!(encode_handoff(cwd, &[PathBuf::from(arg)]), encode_handoff(cwd, &[]));
    }

    #[test]
    fn handoff_rejects_wrong_magic() {
        assert_eq!(decode_handoff(b"MLH2\0.\0note.md"), None);
    }

    #[test]
    fn background_handoff_preserves_chinese_paths() {
        let cwd = Path::new("笔记");
        let note = "中文 目录/随笔.md";
        let args = encode_handoff_args(true, &[PathBuf::from(note)]);
        let frame = encode_handoff(cwd, &args);
        let (dir, raw) = decode_handoff(&frame[4..]).unwrap();
        assert_eq!(dir, cwd);
        assert_eq!(raw, vec!["--background", note]);
        assert_eq!(
            resolve_handoff(&dir, &raw),
            Handoff { paths: vec![cwd.join(note)], background: true, quit: false }
        );
    }

    #[test]
    fn background_handoff_shows_a_directory_without_an_openable_extension() {
        let dir = Path::new("folder");
        assert!(should_show_on_second_instance(true, std::iter::once((dir, true))));
        assert!(!should_show_on_second_instance(true, std::iter::once((dir, false))));
    }

    #[test]
    fn pipe_handoff_transfers_arguments_to_primary() {
        let pipe = format!("marklore-test-{}-{}", std::process::id(), 1);
        let cwd = PathBuf::from(r"/tmp/marklore-handoff-cwd");
        let primary = try_acquire_named(&pipe, &cwd, false, &[]);
        let (guard, inbox) = match primary {
            SingleInstance::Primary(g, i) => (g, i),
            SingleInstance::Forwarded => panic!("unexpected forwarded"),
            SingleInstance::Contended => panic!("unexpected contended"),
            SingleInstance::Disabled => panic!("single instance disabled in test"),
        };

        let second = try_acquire_named(
            &pipe,
            &cwd,
            false,
            &[PathBuf::from("rel.md"), PathBuf::from("-ignored"), PathBuf::from("/abs/note.md")],
        );
        assert!(matches!(second, SingleInstance::Forwarded));

        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        let received = loop {
            let item = {
                let mut s = inbox.0.lock().unwrap();
                s.queue.pop_front()
            };
            if let Some(handoff) = item {
                break handoff;
            }
            assert!(std::time::Instant::now() < deadline, "timed out waiting for pipe message");
            std::thread::sleep(std::time::Duration::from_millis(10));
        };
        assert_eq!(
            received,
            Handoff {
                paths: vec![cwd.join("rel.md"), PathBuf::from("/abs/note.md")],
                background: false,
                quit: false,
            }
        );
        drop(guard);
    }

    #[test]
    fn background_second_instance_handoff_preserves_flag_and_show_decision() {
        assert!(!desktop::should_show_on_second_instance(true, &[]));
        assert!(!desktop::should_show_on_second_instance(true, &[PathBuf::from("image.png")]));
        assert!(desktop::should_show_on_second_instance(true, &[PathBuf::from("note.md")]));
        assert!(desktop::should_show_on_second_instance(false, &[]));

        let pipe = format!("marklore-test-bg-{}", std::process::id());
        let cwd = PathBuf::from(r"/tmp/marklore-handoff-cwd");
        let (guard, inbox) = match try_acquire_named(&pipe, &cwd, false, &[]) {
            SingleInstance::Primary(g, i) => (g, i),
            _ => panic!("expected primary"),
        };

        assert!(matches!(try_acquire_named(&pipe, &cwd, true, &[]), SingleInstance::Forwarded));
        assert!(matches!(
            try_acquire_named(&pipe, &cwd, true, &[PathBuf::from("open.md")]),
            SingleInstance::Forwarded
        ));

        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        let mut received = Vec::new();
        while received.len() < 2 {
            if let Some(h) = inbox.0.lock().unwrap().queue.pop_front() {
                received.push(h);
                continue;
            }
            assert!(std::time::Instant::now() < deadline, "timed out waiting for background handoffs");
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert_eq!(received[0], Handoff { paths: vec![], background: true, quit: false });
        assert!(!desktop::should_show_on_second_instance(received[0].background, &received[0].paths));
        assert_eq!(received[1], Handoff { paths: vec![cwd.join("open.md")], background: true, quit: false });
        assert!(desktop::should_show_on_second_instance(received[1].background, &received[1].paths));
        drop(guard);
    }

    #[test]
    fn pipe_quit_request_delivers_quit_without_opening_paths() {
        let cwd = PathBuf::from(r"/tmp/marklore-quit-cwd");
        assert_eq!(
            resolve_handoff(&cwd, &[QUIT_ARG.into()]),
            Handoff { paths: vec![], background: false, quit: true }
        );

        let pipe = format!("marklore-test-quit-{}", std::process::id());
        let (guard, inbox) = match try_acquire_named(&pipe, &cwd, false, &[]) {
            SingleInstance::Primary(g, i) => (g, i),
            _ => panic!("expected primary"),
        };

        assert!(send_quit_to_pipe(&pipe));
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        loop {
            let s = inbox.0.lock().unwrap();
            assert!(s.queue.is_empty(), "quit must not enter open-paths queue");
            if s.quit_requested {
                break;
            }
            drop(s);
            assert!(std::time::Instant::now() < deadline, "timed out waiting for pipe quit");
            std::thread::sleep(std::time::Duration::from_millis(10));
        }

        drop(guard);
        assert!(!send_quit_to_pipe(&pipe));
    }

    #[test]
    fn resolve_open_urls_decodes_file_urls_and_ignores_other_schemes() {
        let urls = vec![
            "file:///tmp/My%20Notes/%E4%B8%AD%E6%96%87%201.md".to_string(),
            "file://localhost/tmp/a%23b%3Fc.md?foo=1#bar".to_string(),
            "FILE:///tmp/upper.md".to_string(),
            "https://example.com/a.md".to_string(),
            "marklore://open".to_string(),
            "file://remote-host/share/a.md".to_string(),
        ];
        assert_eq!(
            desktop::resolve_open_urls(&urls),
            vec![
                PathBuf::from("/tmp/My Notes/中文 1.md"),
                PathBuf::from("/tmp/a#b?c.md"),
                PathBuf::from("/tmp/upper.md"),
            ]
        );
    }
}
