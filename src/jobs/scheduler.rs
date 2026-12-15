use std::{collections::HashSet, ops::ControlFlow, time::Duration};

use tokio::{
    sync::watch,
    task::{JoinSet, spawn_blocking},
    time::{Instant, sleep_until},
};

use crate::{
    access::AccountError,
    apps::{
        StoreError,
        runtime::{AppRuntime, InvocationError},
    },
    runner::RunnerError,
};

use super::{
    Claim, ClaimedJob, Effect, Failure, JobError, JobStore, Result, now_millis, recurring,
};

const MAX_RUNNING: usize = 4;
const MAX_CLOCK_WAIT: Duration = Duration::from_secs(30);
const STORE_RETRY: Duration = Duration::from_secs(1);

pub struct Scheduler {
    stop: watch::Sender<bool>,
    progress: watch::Receiver<Option<Instant>>,
}

impl Scheduler {
    /// Start while holding exclusive ownership of the daemon profile.
    pub fn spawn(store: JobStore, runtime: AppRuntime) -> Result<Self> {
        store.recover(now_millis())?;
        let stop = runtime.stopping.clone();
        let signal = stop.subscribe();
        let (pulse, progress) = watch::channel(None);
        tokio::spawn(run(store, runtime, signal, pulse));
        Ok(Self { stop, progress })
    }

    pub(crate) fn ready(&self) -> bool {
        self.progress.has_changed().is_ok()
            && !*self.stop.borrow()
            && self
                .progress
                .borrow()
                .is_some_and(|last| last.elapsed() <= MAX_CLOCK_WAIT * 2)
    }

    pub(crate) fn request_stop(&self) {
        self.stop.send_replace(true);
    }

    pub async fn stop(&self) {
        self.request_stop();
        self.stop.closed().await;
    }
}

impl Drop for Scheduler {
    fn drop(&mut self) {
        self.request_stop();
    }
}

async fn run(
    store: JobStore,
    runtime: AppRuntime,
    mut stop: watch::Receiver<bool>,
    pulse: watch::Sender<Option<Instant>>,
) {
    let mut tasks = JoinSet::new();
    loop {
        let mut check_at = None;
        while tasks.len() < MAX_RUNNING && !*stop.borrow() {
            let due = due_claim(&store, &runtime).await;
            pulse.send_replace(due.is_ok().then(Instant::now));
            let claim = match due {
                Ok(ControlFlow::Continue(ready)) => ready,
                Ok(ControlFlow::Break(next)) => {
                    check_at = next;
                    break;
                }
                Err(_) => {
                    eprintln!("runtap: could not claim due job");
                    check_at = Some(Instant::now() + STORE_RETRY);
                    break;
                }
            };
            if *stop.borrow() {
                break;
            }
            let (store, runtime, signal) = (store.clone(), runtime.clone(), stop.clone());
            tasks.spawn(async move {
                match claim {
                    ClaimedJob::Tool(claim) => execute(store, runtime, claim, signal).await,
                    ClaimedJob::Authored(claim, spec) => {
                        super::authored_execution::execute(store, runtime, claim, spec, signal)
                            .await
                    }
                }
            });
        }
        tokio::select! {
            biased;
            _ = stop.changed() => break,
            Some(result) = tasks.join_next(), if !tasks.is_empty() => {
                if !matches!(result, Ok(Ok(()))) {
                    eprintln!("runtap: could not finalize scheduled job");
                }
            }
            _ = store.changed.notified() => {}
            _ = sleep_until(check_at.unwrap_or_else(|| Instant::now() + MAX_CLOCK_WAIT)) => {}
        }
    }
    while let Some(result) = tasks.join_next().await {
        if !matches!(result, Ok(Ok(()))) {
            eprintln!("runtap: could not finalize scheduled job");
        }
    }
}

type DueWork = ControlFlow<Option<Instant>, ClaimedJob>;

async fn blocking<T: Send + 'static>(
    operation: impl FnOnce() -> Result<T> + Send + 'static,
) -> Result<T> {
    spawn_blocking(operation)
        .await
        .map_err(|_| JobError::ExecutorStopped)?
}

async fn due_claim(store: &JobStore, runtime: &AppRuntime) -> Result<DueWork> {
    let (store, runtime) = (store.clone(), runtime.clone());
    blocking(move || {
        let now = now_millis();
        let mut db = store.connect(false)?;
        let mut unavailable = HashSet::new();
        let (target, any_due) = recurring::due_target(&db, now, |app, version| {
            if unavailable.contains(app) {
                return None;
            }
            match runtime.try_pin_recurring(app, version) {
                Ok(pin) => return Some(pin),
                Err(StoreError::StaleVersion | StoreError::NotFound(_)) => return None,
                Err(error) if error.busy() => {}
                Err(_) => eprintln!("runtap: could not read scheduled app {app}"),
            }
            unavailable.insert(app.to_owned());
            None
        })?;
        let job_due = JobStore::next_job_due(&db)?;
        if target.is_none() && job_due.is_none_or(|due| due > now) {
            let next = job_due
                .into_iter()
                .chain(recurring::next_due(&db, Some(now))?)
                .min();
            let delay = next
                .map(|due| {
                    Duration::from_millis(due.saturating_sub(now) as u64).min(MAX_CLOCK_WAIT)
                })
                .into_iter()
                .chain(any_due.then_some(MAX_CLOCK_WAIT))
                .chain((!unavailable.is_empty()).then_some(STORE_RETRY))
                .min();
            return Ok(ControlFlow::Break(
                delay.map(|delay| Instant::now() + delay),
            ));
        }
        let claim = match target {
            Some(target) => claim_recurring(&mut db, now, target)?,
            None => JobStore::claim_due_on(&mut db, now, |_| Ok(()))?,
        };
        Ok(match claim {
            Some(claim) => ControlFlow::Continue(claim),
            None => ControlFlow::Break(Some(Instant::now())),
        })
    })
    .await
}

fn claim_recurring(
    db: &mut rusqlite::Connection,
    now: i64,
    target: recurring::DueTarget<impl Sized>,
) -> Result<Option<ClaimedJob>> {
    let result = JobStore::claim_due_on(db, now, |db| target.materialize(db, now));
    drop(target.pin);
    result
}

async fn execute(
    store: JobStore,
    runtime: AppRuntime,
    claim: Claim,
    stop: watch::Receiver<bool>,
) -> Result<()> {
    let job = claim.job();
    let effect = job.summary.effect;
    if effect == Effect::Local && job.summary.dispatched_at.is_some() {
        let receipt = runtime.job_receipt(job, job.summary.id.clone()).await;
        persist_transition(&stop, (store, claim), move |(store, claim)| {
            let now = now_millis();
            match &receipt {
                Ok(saved) => store.reconcile_interrupted(claim, saved.as_ref(), &runtime, now),
                Err(_) => store.retry_preparation(claim, now),
            }
        })
        .await?;
        return Ok(());
    }
    let prepare = runtime.clone();
    let (invocation, claim) =
        blocking(move || Ok((prepare.prepare_job(claim.job()), claim))).await?;
    let invocation = match invocation {
        Ok(prepared) => runtime.admit_job(prepared, claim.job().approved()).await,
        Err(error) => Err(error),
    };
    let invocation = match invocation {
        Ok(invocation) => invocation,
        Err(error) => {
            persist_transition(&stop, (store, claim), move |(store, claim)| {
                let now = now_millis();
                match &error {
                    InvocationError::ApprovalRequired => store.require_approval(claim),
                    InvocationError::Store(StoreError::Sql(_) | StoreError::Io(_))
                    | InvocationError::Runner(RunnerError::Busy) => {
                        store.retry_preparation(claim, now)
                    }
                    error => store.fail_known(
                        claim,
                        known_failure(effect, error).unwrap_or(Failure::InvocationFailed),
                        now,
                    ),
                }
            })
            .await?;
            return Ok(());
        }
    };
    let dispatched = persist_transition(
        &stop,
        (store, claim, Some(invocation)),
        |(store, claim, invocation)| {
            if invocation.is_none() {
                return store.retry_preparation(claim, now_millis());
            }
            store.mark_dispatched(claim, now_millis()).inspect_err(|_| {
                invocation.take();
            })
        },
    )
    .await?;
    let Some((store, claim, Some(invocation))) = dispatched else {
        return Ok(());
    };
    let result = runtime.invoke_with_sources(invocation).await;
    persist_transition(&stop, (store, claim), move |(store, claim)| {
        let now = now_millis();
        match &result {
            Ok(output) => {
                store.complete_with_sources(
                    claim,
                    &output.value,
                    &output.sources,
                    now,
                    Some(&runtime),
                )?;
                if effect == Effect::Local {
                    let job = &claim.job().summary;
                    runtime.release_receipt(job, &job.id);
                }
                Ok(())
            }
            Err(error) => match known_failure(effect, error) {
                Some(reason) => {
                    let cause = match error {
                        InvocationError::Refused(cause) => cause.as_ref(),
                        e => e,
                    };
                    let status = match cause {
                        InvocationError::ProviderStatus { status, .. } => Some(*status),
                        _ => None,
                    };
                    store.fail(claim, reason, status, now)
                }
                None if effect == Effect::Local => store.defer_local(claim, now),
                None => store.mark_uncertain(claim, now),
            },
        }
    })
    .await?;
    Ok(())
}

pub(super) async fn persist_transition<T: Send + 'static>(
    stop: &watch::Receiver<bool>,
    mut state: T,
    mut transition: impl FnMut(&mut T) -> Result<()> + Send + 'static,
) -> Result<Option<T>> {
    let stop = stop.clone();
    blocking(move || {
        let mut attempts = 0u64;
        loop {
            match transition(&mut state) {
                Ok(()) => return Ok(Some(state)),
                Err(JobError::Conflict) => return Ok(None),
                Err(error @ (JobError::Sql(_) | JobError::Io(_))) if !*stop.borrow() => {
                    attempts += 1;
                    if attempts == 3 {
                        eprintln!("runtap: job storage unavailable, retrying pending transition");
                    }
                    std::thread::sleep(match attempts {
                        1 => Duration::from_millis(50),
                        2 => Duration::from_millis(100),
                        _ => STORE_RETRY,
                    });
                    if *stop.borrow() {
                        return Err(error);
                    }
                }
                Err(error) => return Err(error),
            }
        }
    })
    .await
}

fn known_failure(effect: Effect, error: &InvocationError) -> Option<Failure> {
    match error {
        InvocationError::Forbidden
        | InvocationError::ApprovalDenied
        | InvocationError::Account(AccountError::Forbidden) => Some(Failure::AccessDenied),
        InvocationError::Input => Some(Failure::InvalidInput),
        InvocationError::Undeployed
        | InvocationError::Store(StoreError::StaleVersion | StoreError::NotFound(_)) => {
            Some(Failure::VersionUnavailable)
        }
        InvocationError::Uncertain => None,
        InvocationError::Runner(RunnerError::InvocationFailed | RunnerError::Deadline) => {
            Some(Failure::InvocationFailed)
        }
        _ if effect == Effect::External => Some(Failure::InvocationFailed),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use std::{path::Path, sync::Arc};

    use serde_json::json;

    use crate::{
        access::Accounts,
        apps::{AppStore, Build, SourceFile},
        jobs::Schedule,
    };

    use super::*;

    #[tokio::test]
    async fn persist_retries_storage_only_until_committed_superseded_or_stopped() {
        let (stop, signal) = watch::channel(false);
        let attempts = persist_transition(&signal, 0, |attempt| {
            *attempt += 1;
            if *attempt <= 3 {
                return Err(std::io::Error::other("storage temporarily unavailable").into());
            }
            Ok(())
        })
        .await
        .unwrap();
        assert_eq!(attempts, Some(4));
        assert_eq!(
            persist_transition(&signal, (), |()| Err(JobError::Conflict))
                .await
                .unwrap(),
            None
        );
        let result = persist_transition(&signal, (), move |()| {
            stop.send(true).unwrap();
            Err(std::io::Error::other("storage permanently unavailable").into())
        })
        .await;
        assert!(matches!(result, Err(JobError::Io(_))));
    }

    #[tokio::test]
    #[ignore = "Requires pinned Linux or macOS runner assets in RUNTAP_TEST_ASSETS"]
    async fn busy_app_does_not_block_independent_jobs_or_materialize_retired_schedules() {
        let dir = tempfile::tempdir().unwrap();
        let apps = AppStore::open(dir.path()).unwrap();
        let accounts = Arc::new(Accounts::open(dir.path()).unwrap());
        let assets = std::env::var_os("RUNTAP_TEST_ASSETS").unwrap();
        let runtime = AppRuntime::open(Path::new(&assets), apps.clone(), accounts).unwrap();
        let jobs = JobStore::open(dir.path().join("jobs.sqlite")).unwrap();
        apps.create("notes").unwrap();
        let stage = |app: &str, artifact: &[u8]| {
            let revision = apps
                .save_source(
                    app,
                    &[SourceFile {
                        path: "app.ts".into(),
                        bytes: artifact.to_vec(),
                    }],
                )
                .unwrap();
            apps.stage_build(
                app,
                &Build {
                    source_revision: revision,
                    runtime: "test".into(),
                    artifact: artifact.to_vec(),
                    manifest: json!({"migrations":[],"skills":{},"accounts":{},"publicOrigins":[],
                        "tools":[{"name":"write","input":{}}]}),
                },
            )
            .unwrap()
        };
        let first = stage("notes", b"first");
        let replacement = stage("notes", b"replacement");
        apps.activate("notes", &first.digest).unwrap();
        let rule = jobs
            .create_recurring(
                Schedule {
                    app_id: "notes".into(),
                    version: first.digest.clone(),
                    tool: "write".into(),
                    effect: Effect::Local,
                    input: json!({}),
                    due_at: 300,
                },
                60,
                false,
                0,
            )
            .unwrap();
        apps.create("broken").unwrap();
        let broken = stage("broken", b"third");
        apps.activate("broken", &broken.digest).unwrap();
        jobs.create_recurring(
            Schedule {
                app_id: "broken".into(),
                version: broken.digest,
                tool: "write".into(),
                effect: Effect::Local,
                input: json!({}),
                due_at: 305,
            },
            60,
            false,
            0,
        )
        .unwrap();
        std::fs::write(dir.path().join("apps/broken.sqlite3"), b"invalid database").unwrap();
        let app_db = rusqlite::Connection::open(dir.path().join("apps/notes.sqlite3")).unwrap();
        app_db.busy_timeout(Duration::ZERO).unwrap();
        app_db
            .execute_batch("PRAGMA locking_mode=EXCLUSIVE; BEGIN EXCLUSIVE")
            .unwrap();
        let probe = Instant::now();
        assert!(
            runtime
                .try_pin_recurring("notes", &first.digest)
                .is_err_and(|error| error.busy())
        );
        assert!(probe.elapsed() < STORE_RETRY);
        drop(app_db);
        let mut app_db = rusqlite::Connection::open(dir.path().join("apps/notes.sqlite3")).unwrap();
        app_db.busy_timeout(Duration::ZERO).unwrap();
        let writer = app_db
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
            .unwrap();
        apps.create("other").unwrap();
        let other_build = stage("other", b"other");
        apps.activate("other", &other_build.digest).unwrap();
        let other = Schedule {
            app_id: "other".into(),
            version: other_build.digest,
            tool: "write".into(),
            effect: Effect::Local,
            input: json!({}),
            due_at: 310,
        };
        let other_job = jobs
            .schedule(
                Schedule {
                    due_at: 290,
                    ..other.clone()
                },
                0,
            )
            .unwrap();
        let other_rule = jobs.create_recurring(other, 60, false, 0).unwrap();

        let ControlFlow::Continue(claim) = due_claim(&jobs, &runtime).await.unwrap() else {
            panic!("expected the independent job");
        };
        assert_eq!(claim.into_claim().job().summary.id, other_job.id);
        jobs.cancel(&other_job.id, now_millis()).unwrap();
        let ControlFlow::Continue(claim) = due_claim(&jobs, &runtime).await.unwrap() else {
            panic!("expected the independent recurring occurrence");
        };
        let other_claim = claim.into_claim();
        assert_eq!(other_claim.job().summary.app_id, "other");
        let other_rule_after = jobs.list_recurring("other", 1).unwrap().pop().unwrap();
        assert_eq!(other_rule_after.id, other_rule.id);
        assert_eq!(
            other_rule_after.last_job.as_deref(),
            Some(other_claim.job().summary.id.as_str())
        );
        let ControlFlow::Break(next) = due_claim(&jobs, &runtime).await.unwrap() else {
            panic!("busy and unreadable apps must not claim work");
        };
        assert!(next.unwrap() <= Instant::now() + STORE_RETRY);

        drop(writer);
        apps.activate("notes", &replacement.digest).unwrap();
        assert!(matches!(
            due_claim(&jobs, &runtime).await.unwrap(),
            ControlFlow::Break(_)
        ));
        let retired = jobs.list_recurring("notes", 1).unwrap().pop().unwrap();
        assert_eq!(retired.last_job, None);
        assert_eq!(retired.next_due, rule.next_due);

        apps.activate("notes", &first.digest).unwrap();
        let mut db = jobs.connect(false).unwrap();
        let selected = recurring::due_target(&db, 300, |app, version| {
            Some(runtime.try_pin_recurring(app, version).unwrap())
        })
        .unwrap()
        .0
        .unwrap();
        assert!(
            app_db
                .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
                .is_err()
        );
        let claim = claim_recurring(&mut db, 300, selected)
            .unwrap()
            .unwrap()
            .into_claim();
        assert_eq!(claim.job().summary.version, first.digest);
        apps.activate("notes", &replacement.digest).unwrap();
    }
}
