use crate::{
    delivery::{Job, Outcome},
    store,
};
use anyhow::{Result, ensure};
use serde_json::{Value, json};
use std::{path::Path, process::Stdio, time::Duration};
use tokio::{
    io::AsyncWriteExt,
    process::Command,
    time::{sleep, timeout},
};

async fn deliver(path: &Path, job: &Job) -> Outcome {
    let request = json!({
        "jsonrpc":"2.0","id":job.id,"method":"deliver",
        "params":{"session":job.native,"text":job.text}
    });
    let Ok(mut child) = Command::new(path)
        .kill_on_drop(true)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
    else {
        return Outcome::Retry;
    };
    let Some(mut stdin) = child.stdin.take() else {
        return Outcome::Retry;
    };
    if stdin
        .write_all(format!("{request}\n").as_bytes())
        .await
        .is_err()
    {
        return Outcome::Unknown;
    }
    drop(stdin);
    let Ok(output) = child.wait_with_output().await else {
        return Outcome::Unknown;
    };
    let Ok(response) = serde_json::from_slice::<Value>(&output.stdout) else {
        return Outcome::Unknown;
    };
    if !output.status.success()
        || response["id"] != request["id"]
        || response["jsonrpc"] != "2.0"
        || response.get("error").is_some()
    {
        return Outcome::Unknown;
    }
    match response["result"]["status"].as_str() {
        Some("submitted") => Outcome::Submitted,
        Some("deferred") => Outcome::Retry,
        _ => Outcome::Unknown,
    }
}

pub async fn run(harness: &str, executable: &Path) -> Result<()> {
    store::validate(harness)?;
    ensure!(
        !matches!(harness, "codex" | "agy" | "claude" | "manual"),
        "reserved harness"
    );
    let path = executable.canonicalize()?;
    ensure!(path.is_file(), "expected an executable file");
    let mut db = store::open()?;
    loop {
        if let Some(job) = store::claim(&mut db, harness, None)? {
            let result = timeout(Duration::from_secs(30), deliver(&path, &job))
                .await
                .unwrap_or(Outcome::Unknown);
            store::finish(&db, job.row_id, result)?;
        } else {
            sleep(Duration::from_millis(500)).await;
        }
    }
}
