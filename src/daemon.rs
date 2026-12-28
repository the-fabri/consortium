mod identity;
use crate::{Service, codex, home, platform, store};
use anyhow::{Context, Result, bail, ensure};
pub(crate) use identity::inspect;
use std::{
    collections::HashSet,
    env, fs,
    process::{Command, ExitCode, Stdio},
    time::Duration,
};
use tokio::{
    sync::watch,
    task::JoinSet,
    time::{interval, sleep},
};

async fn deliver(
    preparation: store::Preparation,
    mut stopping: watch::Receiver<bool>,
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

pub async fn manage(action: Service) -> Result<(bool, ExitCode)> {
    let dir = home()?;
    let running = platform::running(&dir)
        .await
        .context("cannot inspect daemon from this environment")?;
    match action {
        Service::Status => Ok((running, ExitCode::SUCCESS)),
        Service::Stop => {
            ensure!(running, "daemon is not running");
            platform::stop(&dir).await?;
            Ok((false, ExitCode::SUCCESS))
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
                        return Ok((true, ExitCode::SUCCESS));
                    }
                    ensure!(child.try_wait()?.is_none(), "daemon failed, see daemon.log");
                    sleep(Duration::from_millis(50)).await;
                }
                bail!("daemon startup timed out");
            }
            Ok((true, ExitCode::SUCCESS))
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
            let updates = platform::managed::Monitor::detect();
            identity::publish(&dir, &updates)?;
            let mut control = platform::Control::bind(&dir)?;
            let exit = serve(&mut db, &updates, control.wait_for_stop()).await?;
            control.finish(lock).await?;
            Ok((false, exit))
        }
    }
}

async fn serve(
    db: &mut rusqlite::Connection,
    updates: &platform::managed::Monitor,
    stop_requested: impl Future<Output = Result<()>>,
) -> Result<ExitCode> {
    // Keep the same listener and pending stop request even if a handoff
    // falls through and a new round of deliveries starts.
    tokio::pin!(stop_requested);
    loop {
        let mut work = Work::default();
        let (stop, stopping) = watch::channel(false);
        let mut cause = tokio::select! {
            biased;
            request = &mut stop_requested => request.map(|()| None),
            candidate = updates.replacement() => Ok(Some(candidate)),
            result = work.dispatch(db, stopping) => result.map(|()| None),
        };

        // A stop during a handoff cancels the restart, never the writes.
        stop.send_replace(true);
        let drain = work.drain();
        tokio::pin!(drain);
        tokio::select! {
            biased;
            request = &mut stop_requested, if matches!(cause, Ok(Some(_))) => {
                cause = request.map(|()| None);
                drain.await?;
            }
            result = &mut drain => result?,
        }
        let Some(candidate) = cause? else {
            return Ok(ExitCode::SUCCESS);
        };
        tokio::select! {
            biased;
            request = &mut stop_requested => {
                request?;
                return Ok(ExitCode::SUCCESS);
            }
            ready = candidate.ready() => {
                if ready {
                    return Ok(ExitCode::from(platform::managed::REPLACED));
                }
                eprintln!("cstm: replacement no longer ready, resuming work");
            }
        }
    }
}

// Only the scheduling loop is cancellable. Keep ownership of all jobs until
// every outstanding database write and blocking HTTP request has finished.
#[derive(Default)]
struct Work {
    jobs: JoinSet<Result<()>>,
    transfers: JoinSet<String>,
}

impl Work {
    async fn dispatch(
        &mut self,
        db: &mut rusqlite::Connection,
        stopping: watch::Receiver<bool>,
    ) -> Result<()> {
        let mut timer = interval(Duration::from_millis(500));
        let mut sync_timer = interval(Duration::from_secs(2));
        sync_timer.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let mut syncing = HashSet::new();
        loop {
            tokio::select! {
                _ = sync_timer.tick() => {
                    for name in crate::remote::links(db)? {
                        if syncing.insert(name.clone()) {
                            let stopping = stopping.clone();
                            self.transfers.spawn_blocking(move || {
                                // Keep transient outages local to this connection.
                                // The operator can inspect errors with cstm sync.
                                let _ = crate::remote::sync_until(&name, || *stopping.borrow());
                                name
                            });
                        }
                    }
                }
                Some(done) = self.transfers.join_next() => {
                    syncing.remove(&done?);
                }
                _ = timer.tick(), if self.jobs.len() < 8 => {
                    if let Some(preparation) = store::prepare(db, "codex", None)? {
                        self.jobs.spawn(deliver(preparation, stopping.clone()));
                    }
                }
                Some(done) = self.jobs.join_next() => {
                    done??;
                }
            }
        }
    }

    async fn drain(mut self) -> Result<()> {
        let mut drained = Ok(());
        while let Some(done) = self.jobs.join_next().await {
            drained = drained.and(done.map_err(anyhow::Error::from).and_then(|job| job));
        }
        while let Some(done) = self.transfers.join_next().await {
            drained = drained.and(done.map(|_| ()).map_err(anyhow::Error::from));
        }
        drained
    }
}
