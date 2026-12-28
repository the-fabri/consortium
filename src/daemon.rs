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

pub(crate) fn matches_codex(dir: &std::path::Path) -> Option<bool> {
    let key: [u8; 32] = fs::read(dir.join("daemon.target")).ok()?.try_into().ok()?;
    Some(key == codex::connection_key()?)
}

async fn deliver(
    preparation: store::Preparation,
    mut stopping: tokio::sync::watch::Receiver<bool>,
) -> Result<()> {
    let ready = tokio::select! {
        biased;
        _ = stopping.changed() => None,
        result = codex::Ready::connect(preparation.native()) => result.ok(),
    };
    let db = store::open()?;
    let Some(ready) = ready.filter(|_| !*stopping.borrow()) else {
        return preparation.defer(&db);
    };
    if let Some(job) = preparation.start(&db)? {
        // After starting the write, drain the response even during shutdown.
        let outcome = ready.deliver(&job).await;
        store::finish(&db, job.row_id, outcome)?;
    }
    Ok(())
}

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
            fs::write(
                dir.join("daemon.target"),
                codex::connection_key().as_slice().as_flattened(),
            )?;
            let mut timer = interval(Duration::from_millis(500));
            let mut jobs = tokio::task::JoinSet::new();
            let mut sync_timer = interval(Duration::from_secs(2));
            sync_timer.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            let mut syncing = HashSet::new();
            let mut transfers = tokio::task::JoinSet::new();
            let (stop, stopping) = tokio::sync::watch::channel(false);
            let shutdown = platform::shutdown(&dir);
            tokio::pin!(shutdown);
            // A worker error also goes through shutdown. Keep the lock until
            // all outstanding HTTP and harness operations have drained.
            let control: Result<_> = async {
                loop {
                    tokio::select! {
                        // Set up worker control before claiming any queued deliveries.
                        biased;
                        result = &mut shutdown => break result,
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
                            if let Some(preparation) = store::prepare(&mut db, "codex", None)? {
                                jobs.spawn(deliver(preparation, stopping.clone()));
                            }
                        }
                        Some(done) = jobs.join_next() => {
                            done??;
                        }
                    }
                }
            }.await;
            stop.send_replace(true);
            // Both readiness and the daemon lock outlive all writes. Blocking
            // HTTP calls cannot be cancelled by dropping their JoinSet.
            let mut drained = Ok(());
            while let Some(done) = jobs.join_next().await {
                drained = drained.and(done.map_err(anyhow::Error::from).and_then(|job| job));
            }
            while let Some(done) = transfers.join_next().await {
                drained = drained.and(done.map(|_| ()).map_err(anyhow::Error::from));
            }
            let control = control?;
            drained?;
            control.finish(lock).await?;
            Ok(json!({"running":false}))
        }
    }
}
