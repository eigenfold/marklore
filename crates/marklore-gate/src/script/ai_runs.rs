use gpui::BackgroundExecutor;
use marklore_ai::store::Result;
use serde_json::Value;

use crate::ai_runs;

pub(super) async fn try_step(
    command: &str,
    arg: &str,
    executor: &BackgroundExecutor,
) -> Option<Result<String>> {
    fn select<'a>(runs: &'a [Value], id: &str) -> Result<&'a Value> {
        runs.iter()
            .find(|run| id.is_empty() || run["id"] == id)
            .ok_or_else(|| format!("No run found for {id:?}.").into())
    }

    let result = async {
        match command {
            "run-start" => ai_runs::start(executor).await,
            "run-stop" => {
                let runs = ai_runs::state(executor).await?;
                let id = select(&runs, arg.trim())?["id"]
                    .as_str().ok_or("Run is missing its id.")?.to_owned();
                ai_runs::stop(executor, id).await?;
                Ok(String::new())
            }
            "run-state" => {
                let runs = ai_runs::state(executor).await?;
                Ok(select(&runs, arg.trim())?.to_string())
            }
            _ => unreachable!(),
        }
    };
    match command {
        "run-start" | "run-stop" | "run-state" => Some(result.await),
        _ => None,
    }
}
