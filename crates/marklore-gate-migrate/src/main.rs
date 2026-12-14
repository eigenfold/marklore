use std::path::PathBuf;
use std::process::ExitCode;

fn usage() -> &'static str {
    "Usage: marklore-migrate --from <electron-profile-dir> --to <gate-data-dir> [--dry-run]"
}

fn parse_args<I>(args: I) -> Result<(PathBuf, PathBuf, bool), String>
where
    I: IntoIterator<Item = String>,
{
    let mut from: Option<PathBuf> = None;
    let mut to: Option<PathBuf> = None;
    let mut dry_run = false;
    let mut it = args.into_iter();
    while let Some(arg) = it.next() {
        match arg.as_str() {
            "--from" => {
                let val = it.next().ok_or_else(|| "Missing path after --from".to_string())?;
                from = Some(PathBuf::from(val));
            }
            "--to" => {
                let val = it.next().ok_or_else(|| "Missing path after --to".to_string())?;
                to = Some(PathBuf::from(val));
            }
            "--dry-run" => dry_run = true,
            "-h" | "--help" => return Err(usage().to_string()),
            other => return Err(format!("Unknown argument: {other}\n{}", usage())),
        }
    }
    match (from, to) {
        (Some(f), Some(t)) => Ok((f, t, dry_run)),
        _ => Err(format!("Both --from and --to are required.\n{}", usage())),
    }
}

fn main() -> ExitCode {
    let (from, to, dry_run) = match parse_args(std::env::args().skip(1)) {
        Ok(v) => v,
        Err(msg) => {
            eprintln!("{msg}");
            return ExitCode::from(2);
        }
    };
    match marklore_gate_migrate::migrate(&from, &to, dry_run) {
        Ok(report) => {
            println!("{}", report.format_summary());
            ExitCode::SUCCESS
        }
        Err(err) => {
            eprintln!("Error: {err}");
            ExitCode::FAILURE
        }
    }
}
