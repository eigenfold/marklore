//! Fake Claude for the run integration tests and the gate's scripted smoke test.

use std::{
    collections::BTreeMap,
    env, fs,
    io::{BufRead, BufReader, Write},
    path::Path,
    process::{Command, Stdio},
    thread,
    time::Duration,
};

use marklore_ai::store::{Result, Store, now};
use serde_json::{Value, json};

const NOTE: &str = "# Plan\n\nSend the draft.\n";
const PROMPT: &str = "The owner of a Marklore notebook handed you the marks they made on their notes, to work on while they are away; they cannot answer questions now. Call get_marks. For each note, read_note, then make the changes its marks ask for in one propose_edit, copying old_text exactly and passing the ids of the marks it answers. read_note gives the text only: when a mark stands on a picture, or what it asks depends on what one shows, look at it with read_images; never claim to have seen a picture it did not show, and say so when one you needed could not be shown. A mark you cannot or should not act on, or one that needs the owner's decision, gets a short reply_mark saying why or what you need. Change nothing a mark does not ask for. Write replies and summaries in the language the owner wrote the marks in. End with one or two sentences on what you proposed.";

fn seed(data: &Path, notes: &Path) -> Result<()> {
    let note = notes.join("Plan.md");
    fs::create_dir_all(data)?;
    fs::create_dir_all(notes)?;
    fs::write(&note, NOTE)?;
    let store = Store::beside_session(&data.join("marklore-gate.session"));
    store.write_access(&json!({"libraries":[{"path":notes}]}))?;
    store.change_marks(&note, |marks| {
        *marks = vec![
            json!({"id":"edit","quote":"Send the draft.","text":"Add an exclamation mark."}),
            json!({"id":"reply","quote":"Passage since deleted.","text":"Can you update this?"}),
        ];
        Ok(())
    })
}

fn verify(data: &Path, notes: &Path) -> Result<()> {
    let store = Store::beside_session(&data.join("marklore-gate.session"));
    let runs = store.list_runs(now())?;
    let run = runs.first().expect("run");
    assert_eq!(run["status"], "done", "{run}");
    assert_eq!(run["marks"].as_array().unwrap().len(), 2);
    assert_eq!(run["result"], "Proposed changes to 1 notes.");
    let proposals = store.list_proposals(now())?;
    assert_eq!(proposals.len(), 1);
    let proposal = &proposals[0];
    assert_eq!(proposal["run"], run["id"]);
    assert_eq!(proposal["marks"], json!(["edit"]));
    assert_eq!(proposal["edits"][0]["new_text"], "Send the draft.!");
    let note = notes.join("Plan.md");
    let doc = store.marks_of(&note)?;
    assert_eq!(doc["marks"][0]["proposal"], proposal["id"]);
    assert_eq!(doc["marks"][1]["answer"]["text"], "I can't read it.");
    assert!(
        doc["marks"]
            .as_array()
            .unwrap()
            .iter()
            .all(|mark| mark.get("run").is_none())
    );
    assert_eq!(fs::read_to_string(note)?, NOTE);
    assert!(
        !data
            .join("marklore-gate.ai/runs")
            .join(run["id"].as_str().unwrap())
            .exists()
    );
    println!("done, two marks, one pending proposal, one reply, original note unchanged");
    Ok(())
}

fn fake(args: &[String]) -> Result<()> {
    if let Some(mode) = args.first().map(String::as_str) {
        match mode {
            "--hang" => loop {
                thread::sleep(Duration::from_secs(1));
            },
            "--family" => {
                Command::new(env::current_exe()?)
                    .arg("--child")
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .spawn()?;
                loop {
                    thread::sleep(Duration::from_secs(1));
                }
            }
            "--child" => {
                fs::write("child", "")?;
                thread::sleep(Duration::from_secs(60));
                return Ok(());
            }
            "--fail-auth" => {
                println!(
                    "{}",
                    json!({"is_error":true,"result":
                    "Failed to authenticate: OAuth session expired and could not be refreshed"})
                );
                std::process::exit(1);
            }
            "--fail-tail" => {
                eprintln!("{}the useful tail", "x".repeat(22_000));
                std::process::exit(3);
            }
            _ => {}
        }
    }
    let config_path = args.get(10).ok_or("missing --mcp-config path")?;
    assert_eq!(
        args,
        [
            "-p",
            PROMPT,
            "--output-format",
            "json",
            "--no-session-persistence",
            "--restricted",
            "--tools",
            "",
            "--strict-mcp-config",
            "--mcp-config",
            config_path.as_str(),
            "--allowedTools",
            "mcp__marklore",
            "--permission-mode",
            "dontAsk",
        ]
    );
    let config_path = Path::new(config_path);
    let cwd = env::current_dir()?;
    assert_eq!(
        config_path.parent().unwrap().canonicalize()?,
        cwd.canonicalize()?
    );
    let config: Value = serde_json::from_slice(&fs::read(config_path)?)?;
    let servers = config["mcpServers"]
        .as_object()
        .ok_or("missing mcpServers")?;
    assert_eq!(servers.len(), 1);
    let server = &servers["marklore"];
    assert_eq!(server["type"], "stdio");
    let server_args: Vec<String> = server["args"]
        .as_array()
        .ok_or("missing server args")?
        .iter()
        .map(|v| v.as_str().map(str::to_owned).ok_or("non-string server arg"))
        .collect::<std::result::Result<_, _>>()?;
    assert!(
        server_args.is_empty() || server_args == ["--mcp"],
        "unexpected server args: {server_args:?}"
    );
    let vars = server["env"].as_object().ok_or("missing MCP env")?;
    assert_eq!(
        vars["MARKLORE_RUN"].as_str(),
        cwd.file_name().and_then(|name| name.to_str())
    );
    assert!(Path::new(vars["FOLIO_DATA_DIR"].as_str().unwrap()).is_absolute());
    let mut command = Command::new(server["command"].as_str().ok_or("missing server command")?);
    command
        .args(&server_args)
        .envs(
            vars.iter()
                .map(|(key, value)| (key, value.as_str().unwrap())),
        )
        .stdin(Stdio::piped())
        .stdout(Stdio::piped());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x0800_0000);
    }
    let mut child = command.spawn()?;
    let mut input = child.stdin.take().unwrap();
    let mut output = BufReader::new(child.stdout.take().unwrap());
    let mut request = |method: &str, params: Value| -> Result<Value> {
        writeln!(
            input,
            "{}",
            json!({"jsonrpc":"2.0","id":1,"method":method,"params":params})
        )?;
        let mut line = String::new();
        output.read_line(&mut line)?;
        let response: Value = serde_json::from_str(&line)?;
        assert!(response["error"].is_null(), "{response}");
        Ok(response["result"].clone())
    };
    let init = request(
        "initialize",
        json!({"protocolVersion":"2025-06-18",
        "clientInfo":{"name":"claude-code","version":"fake"}}),
    )?;
    assert!(init["capabilities"]["experimental"].is_null());
    let mut call = |name: &str, args: Value| -> Result<Value> {
        let result = request("tools/call", json!({"name":name,"arguments":args}))?;
        let text = result["content"][0]["text"]
            .as_str()
            .ok_or("missing MCP response")?;
        if result["isError"] == true {
            return Err(text.to_owned().into());
        }
        Ok(serde_json::from_str(text)?)
    };
    let fetched = call("get_marks", json!({}))?;
    let mut by_note: BTreeMap<&str, Vec<&Value>> = BTreeMap::new();
    for mark in fetched["marks"].as_array().unwrap() {
        if mark["unavailable"].is_string() || mark["anchor"] == "lost" {
            call(
                "reply_mark",
                json!({"mark_id":mark["mark_id"],"text":"I can't read it."}),
            )?;
        } else {
            by_note
                .entry(mark["note"].as_str().unwrap())
                .or_default()
                .push(mark);
        }
    }
    for (note, marks) in &by_note {
        let content = call("read_note", json!({"note":note}))?;
        let edits: Vec<_> = marks
            .iter()
            .map(|mark| {
                let quote = mark["quote"].as_str().unwrap();
                assert!(content["text"].as_str().unwrap().contains(quote));
                json!({"old_text":quote,"new_text":format!("{quote}!")})
            })
            .collect();
        let ids: Vec<_> = marks.iter().map(|mark| &mark["mark_id"]).collect();
        call(
            "propose_edit",
            json!({"note":note,"summary":format!("As marked ({})", marks.len()),
            "edits":edits,"marks":ids}),
        )?;
    }
    drop(input);
    assert!(child.wait()?.success());
    println!("fixture progress");
    println!(
        "{}",
        json!({"type":"result","is_error":false,
        "result":format!("Proposed changes to {} notes.", by_note.len())})
    );
    Ok(())
}

fn main() -> Result<()> {
    let args: Vec<_> = env::args().skip(1).collect();
    match args.as_slice() {
        [verb, data, notes] if verb == "seed" => seed(Path::new(data), Path::new(notes)),
        [verb, data, notes] if verb == "verify" => verify(Path::new(data), Path::new(notes)),
        [verb] if verb == "--mcp" => {
            assert!(
                env::var_os("MARKLORE_RUN").is_some() && env::var_os("FOLIO_DATA_DIR").is_some()
            );
            marklore_ai::mcp::run_headless("fake");
            Ok(())
        }
        _ => fake(&args),
    }
}
