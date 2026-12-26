use std::io::{BufRead, BufReader, Read, Write};
use std::process::{Command, Stdio};

use serde_json::{Value, json};

const MCP_BIN: &str = env!("CARGO_BIN_EXE_marklore-mcp");

fn command(env_var: &str, folder: &std::path::Path) -> Command {
    let mut cmd = Command::new(MCP_BIN);
    cmd.env_remove("MARKLORE_DATA_DIR")
        .env_remove("FOLIO_DATA_DIR")
        .env_remove("MARKLORE_RUN")
        .env(env_var, folder)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }

    cmd
}

fn assert_initialize_and_ping(env_var: &str) {
    let dir = tempfile::tempdir().unwrap();
    let mut child = command(env_var, dir.path()).spawn().expect("spawn marklore-mcp");
    let mut stdin = child.stdin.take().unwrap();
    let mut stdout = BufReader::new(child.stdout.take().unwrap());
    let mut stderr = child.stderr.take().unwrap();

    writeln!(
        stdin,
        "{}",
        json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": {
                "protocolVersion": "2025-06-18",
                "clientInfo": { "name": "codex", "version": "1.0" }
            }
        })
    )
    .unwrap();
    stdin.flush().unwrap();

    let mut init_line = String::new();
    stdout.read_line(&mut init_line).unwrap();
    let init: Value = serde_json::from_str(&init_line).unwrap();
    assert!(init["error"].is_null(), "{init}");
    assert_eq!(init["result"]["protocolVersion"], "2025-06-18");
    assert_eq!(init["result"]["serverInfo"]["name"], "marklore");
    assert_eq!(init["result"]["serverInfo"]["title"], "Marklore");
    assert_eq!(init["result"]["serverInfo"]["version"], env!("CARGO_PKG_VERSION"));

    writeln!(
        stdin,
        "{}",
        json!({"jsonrpc": "2.0", "method": "notifications/initialized"})
    )
    .unwrap();
    writeln!(stdin, "{}", json!({"jsonrpc": "2.0", "id": 2, "method": "ping"})).unwrap();
    stdin.flush().unwrap();

    let mut ping_line = String::new();
    stdout.read_line(&mut ping_line).unwrap();
    let ping: Value = serde_json::from_str(&ping_line).unwrap();
    assert_eq!(ping["result"], json!({}));

    drop(stdin);
    let status = child.wait().unwrap();
    let mut err_text = String::new();
    stderr.read_to_string(&mut err_text).unwrap();
    assert!(status.success(), "marklore-mcp exited {status}: {err_text}");
    assert!(err_text.is_empty(), "unexpected stderr: {err_text}");
    assert!(
        dir.path().join("marklore-gate.ai/sessions").is_dir(),
        "expected session directory under {env_var}"
    );
}

#[test]
fn a_missing_override_reports_the_first_start_in_the_tool_result() {
    let dir = tempfile::tempdir().unwrap();
    let mut child = command("MARKLORE_DATA_DIR", &dir.path().join("missing/data"))
        .env("MARKLORE_LANG", "en")
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    for message in [
        json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}),
        json!({"jsonrpc":"2.0","method":"notifications/initialized"}),
        json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"list_libraries"}}),
    ] {
        writeln!(stdin, "{message}").unwrap();
    }
    drop(stdin);
    let output = child.wait_with_output().unwrap();
    assert!(output.status.success());
    let replies: Vec<Value> = String::from_utf8(output.stdout).unwrap().lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(replies.len(), 2);
    assert_eq!(replies[0]["result"]["serverInfo"]["name"], "marklore");
    assert_eq!(replies[1]["result"]["isError"], true);
    assert_eq!(
        replies[1]["result"]["content"][0]["text"],
        "Start Marklore once before reconnecting the AI assistant."
    );
    assert!(dir.path().read_dir().unwrap().next().is_none());
}

#[test]
fn marklore_mcp_binary_completes_initialize_over_stdio() {
    assert_initialize_and_ping("MARKLORE_DATA_DIR");
}

#[test]
fn marklore_mcp_binary_uses_legacy_folio_data_dir_when_primary_unset() {
    assert_initialize_and_ping("FOLIO_DATA_DIR");
}

#[test]
fn marklore_mcp_binary_shows_the_pictures_of_a_note() {
    let dir = tempfile::tempdir().unwrap();
    // Canonical, as Marklore opens a library root.
    let base = marklore_core::paths::strip_verbatim_path(&dir.path().canonicalize().unwrap()).into_owned();
    let (data, notes) = (base.join("data"), base.join("Notes"));
    std::fs::create_dir(&data).unwrap();
    std::fs::create_dir(&notes).unwrap();
    let mut png = b"\x89PNG\r\n\x1a\n\0\0\0\x0dIHDR".to_vec();
    png.extend(2u32.to_be_bytes());
    png.extend(3u32.to_be_bytes());
    std::fs::write(notes.join("dot.png"), &png).unwrap();
    std::fs::write(notes.join("Pic.md"), "Look:\n\n![Dot](dot.png)\n").unwrap();
    marklore_ai::store::Store::beside_session(&data.join(marklore_core::data_dir::SESSION_FILE))
        .write_access(&json!({"libraries": [{"path": notes}], "excluded": []}))
        .unwrap();
    let mut child = command("MARKLORE_DATA_DIR", &data).spawn().unwrap();
    let mut stdin = child.stdin.take().unwrap();
    for message in [
        json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}),
        json!({"jsonrpc":"2.0","method":"notifications/initialized"}),
        json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"read_note","arguments":{"note":"Notes/Pic.md"}}}),
        json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"read_images","arguments":{"note":"Notes/Pic.md","images":[1]}}}),
    ] {
        writeln!(stdin, "{message}").unwrap();
    }
    drop(stdin);
    let output = child.wait_with_output().unwrap();
    assert!(output.status.success());
    let replies: Vec<Value> = String::from_utf8(output.stdout).unwrap().lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(replies.len(), 3);
    let note: Value =
        serde_json::from_str(replies[1]["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(
        note["images"],
        json!([{"index":1,"line":3,"src":"dot.png","alt":"Dot","mime":"image/png","width":2,"height":3,"bytes":png.len()}])
    );
    let content = replies[2]["result"]["content"].as_array().unwrap();
    assert_eq!(content.len(), 3);
    assert_eq!(
        content[2],
        json!({"type":"image","data":marklore_core::export::base64_encode(&png),"mimeType":"image/png"})
    );
}
