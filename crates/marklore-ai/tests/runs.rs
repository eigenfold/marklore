use std::{
    path::{Path, PathBuf},
    process::Command,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

use marklore_ai::{
    claude_cli::Claude,
    connect::Setup,
    runs::{RUN_TIMEOUT, Runs},
    store::{Result, Store, now},
};
use serde_json::{Value, json};

const FAKE: &str = env!("CARGO_BIN_EXE_marklore-run-fixture");

struct Fixture {
    _dir: tempfile::TempDir,
    // The temp folder as the app spells an opened note: canonical, without
    // `\\?\` (long names where TEMP has 8.3 short ones).
    root: PathBuf,
    store: Store,
    notifications: Arc<AtomicUsize>,
}

impl Fixture {
    fn new() -> Result<Self> {
        let dir = tempfile::tempdir()?;
        let root = marklore_core::paths::strip_verbatim_path(&dir.path().canonicalize()?).into_owned();
        let store = Store::beside_session(&root.join("marklore-gate.session"));
        Ok(Self {
            _dir: dir,
            root,
            store,
            notifications: Arc::default(),
        })
    }

    fn run_fixture(&self, verb: &str) -> Result<()> {
        let status = Command::new(FAKE)
            .arg(verb)
            .arg(&self.root)
            .arg(self.root.join("Notebook"))
            .status()?;
        assert!(status.success(), "{verb} failed with {status}");
        Ok(())
    }

    fn note(&self) -> PathBuf {
        self.root.join("Notebook/Plan.md")
    }

    fn engine(&self, mode: Option<&str>, timeout: Duration) -> Runs {
        let claude = mode.map(|mode| Claude {
            command: FAKE.into(),
            args: if mode.is_empty() {
                Vec::new()
            } else {
                vec![mode.into()]
            },
        });
        let notifications = self.notifications.clone();
        Runs::new(
            self.store.clone(),
            Setup {
                command: FAKE.into(),
                args: vec!["--mcp".into()],
                env: Vec::new(),
            },
            self.root.clone(),
            move || claude.clone(),
            move || {
                notifications.fetch_add(1, Ordering::Relaxed);
            },
            timeout,
        )
    }

    fn finished(&self, id: &str) -> Result<Value> {
        let start = Instant::now();
        loop {
            let run = self.store.get_run(id)?.expect("known run");
            if run["status"] != "running" {
                return Ok(run);
            }
            assert!(start.elapsed() < Duration::from_secs(10), "{run}");
            thread::sleep(Duration::from_millis(10));
        }
    }

    fn unclaimed(&self, note: &Path) -> Result<bool> {
        Ok(self.store.marks_of(note)?["marks"]
            .as_array()
            .unwrap()
            .iter()
            .all(|mark| mark.get("run").is_none()))
    }
}

#[test]
fn refuses_in_electron_order_and_ignores_answered_marks() -> Result<()> {
    let fixture = Fixture::new()?;
    let missing = fixture.engine(None, RUN_TIMEOUT);
    assert_eq!(
        missing.start().unwrap_err().to_string(),
        "没有找到 Claude Code：先安装它，并登录一次"
    );
    let engine = fixture.engine(Some("--hang"), RUN_TIMEOUT);
    assert_eq!(
        engine.start().unwrap_err().to_string(),
        "没有要交给 AI 的标记"
    );
    fixture.run_fixture("seed")?;
    fixture.store.write_access(&json!({"libraries":[]}))?;
    assert_eq!(
        engine.start().unwrap_err().to_string(),
        "这些标记所在的笔记没有开放给 AI（设置 → AI 助手）"
    );
    fixture.run_fixture("seed")?;
    let id = engine.start()?;
    assert_eq!(
        missing.start().unwrap_err().to_string(),
        "后台 AI 正在处理标记"
    );
    assert!(
        fixture.store.marks_of(&fixture.note())?["marks"]
            .as_array()
            .unwrap()
            .iter()
            .all(|mark| mark["run"] == id)
    );
    engine.stop(&id)?;
    assert_eq!(fixture.finished(&id)?["status"], "stopped");
    assert!(fixture.unclaimed(&fixture.note())?);
    fixture.store.change_marks(&fixture.note(), |marks| {
        for mark in marks {
            mark["answer"] = json!({"text":"finished"});
        }
        Ok(())
    })?;
    assert_eq!(
        engine.start().unwrap_err().to_string(),
        "没有要交给 AI 的标记"
    );
    engine.close();
    Ok(())
}

#[test]
fn fake_validates_arguments_and_mcp_then_proposes_and_replies() -> Result<()> {
    let fixture = Fixture::new()?;
    fixture.run_fixture("seed")?;
    let engine = fixture.engine(Some(""), RUN_TIMEOUT);
    let id = engine.start()?;
    assert_eq!(fixture.finished(&id)?["status"], "done");
    fixture.run_fixture("verify")?;
    engine.dismiss(&id);
    assert_eq!(fixture.store.get_run(&id)?.unwrap()["dismissed"], true);
    engine.close();
    assert_eq!(fixture.notifications.load(Ordering::Relaxed), 3);
    Ok(())
}

#[test]
fn failures_keep_the_tail_translate_sign_in_and_release_claims() -> Result<()> {
    let fixture = Fixture::new()?;
    fixture.run_fixture("seed")?;
    for (mode, expected) in [
        (
            "--fail-auth",
            "Claude Code 没有登录或登录已过期：在终端里运行一次 claude 并登录，再试".into(),
        ),
        ("--fail-tail", format!("{}the useful tail", "x".repeat(485))),
    ] {
        let engine = fixture.engine(Some(mode), RUN_TIMEOUT);
        let id = engine.start()?;
        let run = fixture.finished(&id)?;
        assert_eq!(run["status"], "failed");
        assert_eq!(run["error"], expected);
        assert!(fixture.unclaimed(&fixture.note())?);
        engine.close();
    }
    Ok(())
}

#[test]
fn timeout_and_shutdown_end_children_and_release_claims() -> Result<()> {
    let fixture = Fixture::new()?;
    fixture.run_fixture("seed")?;
    let engine = fixture.engine(Some("--hang"), Duration::from_millis(80));
    let id = engine.start()?;
    let run = fixture.finished(&id)?;
    assert_eq!(run["status"], "failed");
    assert_eq!(run["error"], "超过 15 分钟，已停止");
    assert!(fixture.unclaimed(&fixture.note())?);
    engine.close();
    let engine = fixture.engine(Some("--hang"), RUN_TIMEOUT);
    let id = engine.start()?;
    engine.close();
    assert_eq!(fixture.finished(&id)?["status"], "stopped");
    assert!(fixture.unclaimed(&fixture.note())?);
    Ok(())
}

// A process that is still working in the run's folder keeps Windows from
// removing it, so the folder goes only when all of them have ended.
#[cfg(windows)]
#[test]
fn stopping_a_run_ends_the_processes_it_started() -> Result<()> {
    let fixture = Fixture::new()?;
    fixture.run_fixture("seed")?;
    for stop in [true, false] {
        let engine = fixture.engine(Some("--family"), RUN_TIMEOUT);
        let id = engine.start()?;
        let folder = fixture.root.join("marklore-gate.ai/runs").join(&id);
        let start = Instant::now();
        while !folder.join("child").exists() {
            assert!(start.elapsed() < Duration::from_secs(10), "the child did not start");
            thread::sleep(Duration::from_millis(10));
        }
        if stop {
            engine.stop(&id)?;
        } else {
            engine.close();
        }
        assert_eq!(fixture.finished(&id)?["status"], "stopped");
        assert!(!folder.exists());
        engine.close();
    }
    Ok(())
}

#[test]
fn recovery_ends_a_stale_run_with_its_claims() -> Result<()> {
    let fixture = Fixture::new()?;
    fixture.run_fixture("seed")?;
    let run = fixture.store.create_run(
        json!({"marks":[{"id":"edit","file":fixture.note()}]}),
        now(),
    )?;
    let id = run["id"].as_str().unwrap();
    let folder = fixture.root.join("marklore-gate.ai/runs").join(id);
    std::fs::create_dir_all(&folder)?;
    fixture.store.change_marks(&fixture.note(), |marks| {
        marks[0]["run"] = json!(id);
        Ok(())
    })?;
    let engine = fixture.engine(None, RUN_TIMEOUT);
    engine.recover()?;
    let ended = fixture.finished(id)?;
    assert_eq!(ended["status"], "failed");
    assert_eq!(ended["error"], "Marklore 关闭时中断");
    assert!(fixture.unclaimed(&fixture.note())?);
    assert!(!folder.exists());
    assert_eq!(fixture.notifications.load(Ordering::Relaxed), 1);
    Ok(())
}
