use crate::{Service, codex, home, platform, store};
use anyhow::{Context, Result, bail, ensure};
use serde_json::{Value, json};
use std::{
    collections::HashSet,
    env, fs,
    process::{Command, Stdio},
    time::Duration,
};
use tokio::time::{interval, sleep};

pub async fn manage(action: Service) -> Result<Value> {
    let dir = home()?;
    let running = platform::running(&dir)
        .await
        .context("cannot inspect daemon from this environment")?;
    match action {
        Service::Status => Ok(json!({"running":running})),
        Service::Stop => {
            ensure!(running, "daemon is not running");
            platform::stop(&dir).await?;
            Ok(json!({"running":false}))
        }
        Service::Start => {
            if !running {
                let mut cmd = Command::new(env::current_exe()?);
                platform::detach(&mut cmd);
                let mut child = cmd
                    .args(["daemon", "run"])
                    .current_dir(&dir)
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(
                        fs::OpenOptions::new()
                            .create(true)
                            .append(true)
                            .open(dir.join("daemon.log"))?,
                    )
                    .spawn()?;
                for _ in 0..60 {
                    if platform::running(&dir).await? {
                        return Ok(json!({"running":true}));
                    }
                    ensure!(child.try_wait()?.is_none(), "daemon failed, see daemon.log");
                    sleep(Duration::from_millis(50)).await;
                }
                bail!("daemon startup timed out");
            }
            Ok(json!({"running":true}))
        }
        Service::Run => {
            let lock = fs::File::options()
                .create(true)
                .read(true)
                .write(true)
                .truncate(false)
                .open(dir.join("daemon.lock"))?;
            lock.try_lock().context("daemon already running")?;
            let mut db = store::open()?;
            let mut timer = interval(Duration::from_millis(500));
            let mut jobs = tokio::task::JoinSet::new();
            let mut sync_timer = interval(Duration::from_secs(2));
            sync_timer.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            let mut syncing = HashSet::new();
            let mut transfers = tokio::task::JoinSet::new();
            let shutdown = platform::shutdown(&dir);
            tokio::pin!(shutdown);
            loop {
                tokio::select! {
                    // Set up worker control before claiming any queued deliveries.
                    biased;
                    result = &mut shutdown => { result?; break; }
                    _ = sync_timer.tick() => {
                        for name in crate::remote::links(&db)? {
                            if syncing.insert(name.clone()) {
                                transfers.spawn_blocking(move || {
                                    // Keep transient outages local to this connection.
                                    // The operator can inspect errors with cstm sync.
                                    let _ = crate::remote::sync(&name);
                                    name
                                });
                            }
                        }
                    }
                    Some(done) = transfers.join_next() => {
                        syncing.remove(&done?);
                    }
                    _ = timer.tick(), if jobs.len() < 8 => {
                        if let Some(job) = store::claim(&mut db, "codex", None)? {
                            jobs.spawn(async move { (job.row_id, codex::deliver(&job).await) });
                        }
                    }
                    Some(done) = jobs.join_next() => {
                        let (id, status) = done?;
                        store::finish(&db, id, status)?;
                    }
                }
            }
            Ok(json!({"running":false}))
        }
    }
}
