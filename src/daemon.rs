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
            let (stop, stopping) = tokio::sync::watch::channel(false);
            let shutdown = platform::shutdown(&dir);
            tokio::pin!(shutdown);
            let control = loop {
                tokio::select! {
                    // Set up worker control before claiming any queued deliveries.
                    biased;
                    result = &mut shutdown => break result?,
                    _ = sync_timer.tick() => {
                        for name in crate::remote::links(&db)? {
                            if syncing.insert(name.clone()) {
                                let stopping = stopping.clone();
                                transfers.spawn_blocking(move || {
                                    // Keep transient outages local to this connection.
                                    // The operator can inspect errors with cstm sync.
                                    let _ = crate::remote::sync_until(&name,||*stopping.borrow());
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
                            let stopping = stopping.clone();
                            jobs.spawn(async move { (job.row_id, codex::deliver(&job,stopping).await) });
                        }
                    }
                    Some(done) = jobs.join_next() => {
                        let (id, status) = done?;
                        store::finish(&db, id, status)?;
                    }
                }
            };
            stop.send_replace(true);
            // Both readiness and the daemon lock outlive all writes. Blocking
            // HTTP calls cannot be cancelled by dropping their JoinSet.
            while let Some(done) = jobs.join_next().await {
                let (id, status) = done?;
                store::finish(&db, id, status)?;
            }
            while let Some(done) = transfers.join_next().await {
                done?;
            }
            control.finish(lock)?;
            Ok(json!({"running":false}))
        }
    }
}
