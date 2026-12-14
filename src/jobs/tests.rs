use super::*;
use serde_json::json;
use std::{
    env, fs,
    process::Command,
    sync::Barrier,
    thread,
    time::{Duration, Instant},
};

const VERSION: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

fn schedule(due_at: i64, effect: Effect) -> Schedule {
    Schedule {
        app_id: "ledger".into(),
        version: VERSION.into(),
        tool: "record".into(),
        input: json!({"message":"scheduled note"}),
        due_at,
        effect,
    }
}

fn temp_store() -> (tempfile::TempDir, JobStore) {
    let dir = tempfile::tempdir().unwrap();
    let store = JobStore::open(dir.path().join("host.sqlite")).unwrap();
    (dir, store)
}

#[test]
fn service_failure_survives_restart_without_a_body_or_a_second_dispatch() {
    let (dir, store) = temp_store();
    let target = store.schedule(schedule(50, Effect::External), 10).unwrap();
    let claim = store.claim_due(50).unwrap().unwrap();
    store.mark_dispatched(&claim, 51).unwrap();
    store
        .fail(&claim, Failure::InvocationFailed, Some(503), 52)
        .unwrap();
    assert!(matches!(
        store.fail(&claim, Failure::InvocationFailed, Some(429), 53),
        Err(JobError::Conflict)
    ));
    drop(store);
    let reopened = JobStore::open(dir.path().join("host.sqlite")).unwrap();
    let job = reopened.get(&target.id).unwrap();
    assert_eq!(job.summary.provider_status, Some(503));
    assert_eq!(job.summary.state, State::Failed);
    assert!(job.result.is_none());
    assert_eq!(reopened.list(None, 1).unwrap()[0], job.summary);
    assert!(reopened.claim_due(1000).unwrap().is_none());
}

#[test]
fn retiring_an_app_stops_its_jobs_and_fences_stale_writers_after_reopen() {
    let (dir, store) = temp_store();
    let pending = store.schedule(schedule(1_000, Effect::Local), 10).unwrap();
    let waiting = store
        .schedule_waiting(schedule(900, Effect::External), 10)
        .unwrap();
    let mut other_request = schedule(800, Effect::Local);
    other_request.app_id = "other-app".into();
    let other = store.schedule(other_request, 10).unwrap();
    store.stop_retired_app("ledger", 100).unwrap();
    assert!(store.schedule(schedule(1_100, Effect::Local), 101).is_err());
    drop(store);
    let reopened = JobStore::open(dir.path().join("host.sqlite")).unwrap();
    assert!(
        reopened
            .schedule(schedule(1_200, Effect::Local), 102)
            .is_err()
    );
    for id in [pending.id, waiting.id] {
        assert_eq!(reopened.get(&id).unwrap().summary.state, State::Cancelled);
    }
    let claim = reopened.claim_due(2_000).unwrap().unwrap();
    assert_eq!(claim.job().summary.id, other.id);
}

#[test]
fn reviewed_approval_pins_exact_inputs_and_account_bindings() {
    let (dir, store) = temp_store();
    let request = schedule(200, Effect::External);
    let input = request.input.clone();
    let job = store.schedule_waiting(request, 10).unwrap();
    let bindings = ApprovalBindings::from([("workspace".into(), "fixture binding".into())]);
    assert!(matches!(
        store.approve_reviewed("ledger", &job.id, &json!({}), &bindings),
        Err(JobError::Conflict)
    ));
    assert!(store.claim_due(201).unwrap().is_none());
    store
        .approve_reviewed("ledger", &job.id, &input, &bindings)
        .unwrap();
    drop(store);

    let reopened = JobStore::open(dir.path().join("host.sqlite")).unwrap();
    let claim = reopened.claim_due(201).unwrap().unwrap();
    assert_eq!(claim.job().input, input);
    assert!(claim.job().approved());
    assert_eq!(claim.job().approval_bindings, Some(bindings));
}

#[tokio::test]
async fn committed_schedule_changes_wake_clones_without_polling() {
    let (_dir, store) = temp_store();
    let browser = store.clone();
    let job = browser
        .schedule_waiting(schedule(200, Effect::Local), 10)
        .unwrap();
    tokio::time::timeout(Duration::from_millis(100), store.changed.notified())
        .await
        .unwrap();
    assert_eq!(store.next_due().unwrap(), None);
    browser.approve("ledger", &job.id).unwrap();
    tokio::time::timeout(Duration::from_millis(100), store.changed.notified())
        .await
        .unwrap();
    assert_eq!(store.next_due().unwrap(), Some(200));
    browser.cancel(&job.id, 100).unwrap();
    tokio::time::timeout(Duration::from_millis(100), store.changed.notified())
        .await
        .unwrap();
    assert_eq!(store.next_due().unwrap(), None);
}

#[test]
fn due_work_survives_reopen_and_cancelled_work_never_claims() {
    let (dir, store) = temp_store();
    let first = store.schedule(schedule(1_000, Effect::Local), 10).unwrap();
    let cancelled = store.schedule(schedule(800, Effect::Local), 11).unwrap();
    store.cancel(&cancelled.id, 100).unwrap();
    drop(store);

    let reopened = JobStore::open(dir.path().join("host.sqlite")).unwrap();
    assert_eq!(reopened.next_due().unwrap(), Some(1_000));
    assert!(reopened.claim_due(999).unwrap().is_none());
    let claim = reopened.claim_due(1_000).unwrap().unwrap();
    assert_eq!(claim.job().summary.id, first.id);
    assert_eq!(claim.job().summary.app_id, "ledger");
    assert_eq!(claim.job().summary.version, VERSION);
    assert_eq!(claim.job().summary.claimed_at, Some(1_000));
    reopened.mark_dispatched(&claim, 1_003).unwrap();
    reopened
        .complete(&claim, &json!({"saved":true}), 1_008)
        .unwrap();
    let complete = reopened.get(&first.id).unwrap();
    assert_eq!(complete.summary.state, State::Completed);
    assert_eq!(complete.summary.finished_at, Some(1_008));
    assert_eq!(complete.result, Some(json!({"saved":true})));
    assert_eq!(
        reopened.get(&cancelled.id).unwrap().summary.state,
        State::Cancelled
    );
    assert!(reopened.claim_due(99_000).unwrap().is_none());
}

#[test]
fn one_worker_claims_each_due_job_and_stale_claims_are_fenced() {
    let (_dir, store) = temp_store();
    let scheduled = store.schedule(schedule(1, Effect::External), 0).unwrap();
    let participants = 8;
    let barrier = Barrier::new(participants);
    let mut claims = thread::scope(|scope| {
        let workers: Vec<_> = (0..participants)
            .map(|_| {
                scope.spawn(|| {
                    barrier.wait();
                    store.claim_due(2).unwrap()
                })
            })
            .collect();
        workers
            .into_iter()
            .filter_map(|worker| worker.join().unwrap())
            .collect::<Vec<_>>()
    });
    assert_eq!(claims.len(), 1);
    let expired = claims.pop().unwrap();
    assert_eq!(expired.job().summary.id, scheduled.id);
    assert_eq!(
        store.recover(3).unwrap(),
        Recovered {
            queued: 1,
            uncertain: 0
        }
    );
    let current = store.claim_due(4).unwrap().unwrap();
    assert!(matches!(
        store.mark_dispatched(&expired, 5),
        Err(JobError::Conflict)
    ));
    store.mark_dispatched(&current, 6).unwrap();
    assert!(matches!(
        store.cancel(&scheduled.id, 7),
        Err(JobError::Conflict)
    ));
    assert!(matches!(
        store.complete(&expired, &json!(true), 7),
        Err(JobError::Conflict)
    ));
    store.mark_uncertain(&current, 8).unwrap();
    assert!(store.claim_due(9).unwrap().is_none());
    assert_eq!(
        store.get(&scheduled.id).unwrap().summary.state,
        State::Uncertain
    );
}

#[test]
fn cancelling_a_claim_before_dispatch_fences_its_worker() {
    let (_dir, store) = temp_store();
    let scheduled = store.schedule(schedule(10, Effect::External), 0).unwrap();
    let claim = store.claim_due(10).unwrap().unwrap();
    store.cancel(&scheduled.id, 11).unwrap();
    assert!(matches!(
        store.mark_dispatched(&claim, 12),
        Err(JobError::Conflict)
    ));
    assert!(store.claim_due(100).unwrap().is_none());
    assert_eq!(
        store.get(&scheduled.id).unwrap().summary.state,
        State::Cancelled
    );
}

#[test]
fn dispatched_local_job_remains_noncancellable_during_reconciliation() {
    let (_dir, store) = temp_store();
    let job = store.schedule(schedule(1, Effect::Local), 0).unwrap();
    let claim = store.claim_due(2).unwrap().unwrap();
    store.mark_dispatched(&claim, 3).unwrap();
    store.recover(4).unwrap();
    assert!(matches!(store.cancel(&job.id, 4), Err(JobError::Conflict)));
    let claim = store.claim_due(5).unwrap().unwrap();
    assert!(matches!(store.cancel(&job.id, 5), Err(JobError::Conflict)));
    store.mark_dispatched(&claim, 6).unwrap();
    store.defer_local(&claim, 7).unwrap();
    assert!(matches!(store.cancel(&job.id, 7), Err(JobError::Conflict)));
    assert_eq!(store.get(&job.id).unwrap().summary.dispatched_at, Some(3));
}

#[test]
fn one_app_runs_due_jobs_in_order_without_blocking_other_apps() {
    let (_dir, store) = temp_store();
    let first = store.schedule(schedule(1, Effect::Local), 0).unwrap();
    let next = store.schedule(schedule(2, Effect::Local), 0).unwrap();
    let mut independent = schedule(3, Effect::External);
    independent.app_id = "another".into();
    let other = store.schedule(independent, 0).unwrap();
    let claim = store.claim_due(4).unwrap().unwrap();
    assert_eq!(claim.job().summary.id, first.id);
    assert_eq!(store.next_due().unwrap(), Some(3));
    let independent_claim = store.claim_due(4).unwrap().unwrap();
    assert_eq!(independent_claim.job().summary.id, other.id);
    assert!(store.claim_due(4).unwrap().is_none());
    store.mark_dispatched(&claim, 5).unwrap();
    store.complete(&claim, &json!(true), 6).unwrap();
    assert_eq!(
        store.claim_due(7).unwrap().unwrap().job().summary.id,
        next.id
    );
}

#[test]
fn committed_job_can_retry_a_temporary_failure_reading_its_receipt() {
    let (_dir, store) = temp_store();
    let job = store.schedule(schedule(1, Effect::Local), 0).unwrap();
    let claimed = store.claim_due(2).unwrap().unwrap();
    store.mark_dispatched(&claimed, 3).unwrap();
    store.recover(4).unwrap();
    let recovered = store.claim_due(4).unwrap().unwrap();
    for now in 4..10 {
        let due = now * 1_000;
        if now == 4 {
            store.retry_preparation(&recovered, due).unwrap();
        } else {
            let retry = store.claim_due(due).unwrap().unwrap();
            store.retry_preparation(&retry, due).unwrap();
        }
    }
    let next = store.schedule(schedule(3, Effect::Local), 10_000).unwrap();
    let recovered = store.claim_due(10_000).unwrap().unwrap();
    assert_eq!(recovered.job().summary.id, job.id);
    assert_eq!(recovered.job().summary.dispatched_at, Some(3));
    assert!(matches!(
        store.cancel(&job.id, 10_000),
        Err(JobError::Conflict)
    ));
    store.mark_dispatched(&recovered, 10_001).unwrap();
    store
        .complete(&recovered, &json!("receipt"), 10_002)
        .unwrap();
    assert_eq!(store.get(&job.id).unwrap().result, Some(json!("receipt")));
    assert_eq!(
        store.claim_due(10_003).unwrap().unwrap().job().summary.id,
        next.id
    );
}

fn workflow_request(effect: Effect, requires_approval: bool) -> WorkflowRequest {
    WorkflowRequest::new(
        "ledger".into(),
        ["first", "second"]
            .into_iter()
            .map(|tool| WorkflowStep {
                selected_accounts: None,
                target: Schedule {
                    tool: tool.into(),
                    input: json!({"note":tool}),
                    ..schedule(20, effect)
                },
                approval_required: requires_approval && tool == "first",
                from_previous: Default::default(),
            })
            .collect(),
        None,
    )
}

#[test]
fn cancelling_a_later_step_stops_pending_work_in_the_same_occurrence_only() {
    let (dir, store) = temp_store();
    let mut request = workflow_request(Effect::External, false);
    request.steps[1].approval_required = true;
    let run = store.create_workflow(request, 10).unwrap();
    let first = store.claim_due(20).unwrap().unwrap();
    let another = store
        .create_workflow(workflow_request(Effect::Local, false), 20)
        .unwrap();
    store.cancel(&run.steps[1].id, 21).unwrap();
    assert!(matches!(
        store.mark_dispatched(&first, 22),
        Err(JobError::Conflict)
    ));
    drop(store);
    let reopened = JobStore::open(dir.path().join("host.sqlite")).unwrap();
    let stopped = reopened.workflow("ledger", &run.id).unwrap();
    assert_eq!(stopped.state, WorkflowState::Cancelled);
    assert!(
        stopped
            .steps
            .iter()
            .all(|step| step.state == State::Cancelled && step.dispatched_at.is_none())
    );
    assert_eq!(
        reopened.claim_due(23).unwrap().unwrap().job().summary.id,
        another.steps[0].id
    );
}

#[test]
fn workflow_and_approval_preserve_identity_across_restart() {
    let (dir, store) = temp_store();
    let workflow = store
        .create_workflow(workflow_request(Effect::Local, true), 10)
        .unwrap();
    assert_eq!(workflow.state, WorkflowState::Waiting);
    assert_eq!(workflow.steps[0].state, State::AwaitingApproval);
    assert_eq!(store.next_due().unwrap(), None);
    drop(store);

    let store = JobStore::open(dir.path().join("host.sqlite")).unwrap();
    assert_eq!(store.recover(30).unwrap(), Recovered::default());
    assert!(matches!(
        store.workflow("other", &workflow.id),
        Err(JobError::NotFound)
    ));
    let reopened = store.list_workflows("ledger", 10).unwrap().pop().unwrap();
    assert_eq!(reopened.steps, workflow.steps);
    assert!(store.claim_due(30).unwrap().is_none());
    assert!(matches!(
        store.approve("other", &workflow.steps[0].id),
        Err(JobError::Conflict)
    ));
    store.approve("ledger", &workflow.steps[0].id).unwrap();
    let first = store.claim_due(31).unwrap().unwrap();
    assert_eq!(first.job().summary.id, workflow.steps[0].id);
    assert_eq!(
        store.workflow("ledger", &workflow.id).unwrap().state,
        WorkflowState::Running
    );
    assert!(store.claim_due(31).unwrap().is_none());
    store.mark_dispatched(&first, 32).unwrap();
    store.complete(&first, &json!("first receipt"), 33).unwrap();
    drop(store);

    let store = JobStore::open(dir.path().join("host.sqlite")).unwrap();
    let second = store.claim_due(40).unwrap().unwrap();
    assert_eq!(second.job().summary.id, workflow.steps[1].id);
    store.mark_dispatched(&second, 41).unwrap();
    store
        .complete(&second, &json!("second receipt"), 42)
        .unwrap();
    assert_eq!(
        store.workflow("ledger", &workflow.id).unwrap().state,
        WorkflowState::Completed
    );
    assert_eq!(
        store.get(&first.job().summary.id).unwrap().result,
        Some(json!("first receipt"))
    );
    assert!(store.claim_due(80).unwrap().is_none());
}

#[test]
fn cancelled_workflow_leaves_current_dispatch_to_finish_and_skips_successors() {
    let (_dir, store) = temp_store();
    let workflow = store
        .create_workflow(workflow_request(Effect::Local, false), 10)
        .unwrap();
    let current = store.claim_due(30).unwrap().unwrap();
    store.mark_dispatched(&current, 30).unwrap();
    let cancelled = store.cancel_workflow("ledger", &workflow.id, 31).unwrap();
    assert_eq!(cancelled.state, WorkflowState::Cancelling);
    assert_eq!(cancelled.steps[0].state, State::Dispatched);
    assert_eq!(cancelled.steps[1].state, State::Cancelled);
    assert!(store.claim_due(32).unwrap().is_none());
    store.complete(&current, &json!(true), 33).unwrap();
    assert_eq!(
        store.workflow("ledger", &workflow.id).unwrap().state,
        WorkflowState::Cancelled
    );
    assert!(store.claim_due(40).unwrap().is_none());
}

#[test]
fn a_workflow_reports_completion_if_its_last_dispatched_step_finishes_after_cancel() {
    let (_dir, store) = temp_store();
    let mut request = workflow_request(Effect::External, false);
    request.steps.truncate(1);
    let workflow = store.create_workflow(request, 10).unwrap();
    let current = store.claim_due(30).unwrap().unwrap();
    store.begin_external(&current, 31).unwrap();
    assert_eq!(
        store
            .cancel_workflow("ledger", &workflow.id, 32)
            .unwrap()
            .state,
        WorkflowState::Cancelling,
    );
    store.complete(&current, &json!(true), 33).unwrap();
    assert_eq!(
        store.workflow("ledger", &workflow.id).unwrap().state,
        WorkflowState::Completed
    );
}

#[test]
fn uncertain_external_workflow_does_not_run_later_steps() {
    let (_dir, store) = temp_store();
    let workflow = store
        .create_workflow(workflow_request(Effect::External, false), 10)
        .unwrap();
    let current = store.claim_due(30).unwrap().unwrap();
    store.begin_external(&current, 31).unwrap();
    assert_eq!(store.recover(32).unwrap().uncertain, 1);
    let stopped = store.workflow("ledger", &workflow.id).unwrap();
    assert_eq!(stopped.state, WorkflowState::Uncertain);
    assert_eq!(stopped.steps[0].state, State::Uncertain);
    assert_eq!(stopped.steps[1].state, State::Cancelled);
    assert!(store.claim_due(40).unwrap().is_none());
    let independent = store.schedule(schedule(1, Effect::External), 42).unwrap();
    assert_eq!(
        store.claim_due(43).unwrap().unwrap().job().summary.id,
        independent.id
    );
}

#[test]
fn invalid_workflow_is_atomic() {
    let (_dir, store) = temp_store();
    let mut request = workflow_request(Effect::Local, false);
    request.steps[1].target.tool = "/invalid".into();
    assert!(matches!(
        store.create_workflow(request, 5),
        Err(JobError::Invalid("tool name"))
    ));
    assert!(store.list_workflows("ledger", 10).unwrap().is_empty());
    assert!(store.list(Some("ledger"), 10).unwrap().is_empty());
}

#[test]
fn one_webhook_delivery_wakes_one_job_across_concurrency_and_restart() {
    let (dir, store) = temp_store();
    let source = store
        .create_webhook(
            WebhookRequest {
                app_id: "ledger".into(),
                version: VERSION.into(),
                tool: "record".into(),
                effect: Effect::Local,
            },
            1,
        )
        .unwrap();
    let id = source.webhook.id.as_str();
    let key = source.key.as_str();
    let input = json!({"message":"delivery"});
    let target = || WebhookTarget {
        active_version: Some(VERSION),
        approval_required: false,
    };
    let stale = || WebhookTarget {
        active_version: None,
        approval_required: false,
    };
    let wrong = "1".repeat(64);
    assert_ne!(key, wrong);
    assert!(matches!(
        store.deliver_webhook(id, &wrong, "event-1", input.clone(), 2, target()),
        Err(JobError::Unauthorized)
    ));
    let uploads = thread::scope(|scope| {
        let workers: Vec<_> = (0..4)
            .map(|_| {
                scope.spawn(|| {
                    store
                        .deliver_webhook(id, key, "event-1", input.clone(), 3, target())
                        .unwrap()
                })
            })
            .collect();
        workers
            .into_iter()
            .map(|worker| worker.join().unwrap())
            .collect::<Vec<_>>()
    });
    assert_eq!(uploads.iter().filter(|upload| !upload.replayed).count(), 1);
    let job = &uploads[0].job;
    assert_eq!(job.app_id, "ledger");
    assert_eq!(job.version, VERSION);
    assert!(uploads.iter().all(|delivery| delivery.job.id == job.id));
    assert_eq!(store.list(Some("ledger"), 5).unwrap().len(), 1);
    assert!(matches!(
        store.deliver_webhook(id, key, "event-1", json!("changed"), 4, target()),
        Err(JobError::Conflict)
    ));
    drop(store);

    let store = JobStore::open(dir.path().join("host.sqlite")).unwrap();
    assert_eq!(store.list_webhooks("ledger", 3).unwrap().len(), 1);
    let retry = store
        .deliver_webhook(id, key, "event-1", input.clone(), 5, stale())
        .unwrap();
    assert!(retry.replayed);
    assert_eq!(retry.job.id, job.id);
    assert!(matches!(
        store.deliver_webhook(id, key, "event-2", input.clone(), 5, stale()),
        Err(JobError::Conflict)
    ));
    let claim = store.claim_due(6).unwrap().unwrap();
    assert_eq!(claim.job().input, input);
    assert_eq!(claim.job().summary.id, job.id);
    assert!(matches!(
        store.revoke_webhook("other", id, 7),
        Err(JobError::Conflict)
    ));
    store.revoke_webhook("ledger", id, 8).unwrap();
    assert!(matches!(
        store.deliver_webhook(id, key, "event-2", input, 9, target()),
        Err(JobError::Unauthorized)
    ));
    assert!(store.list_webhooks("ledger", 1).unwrap().is_empty());
}

fn local_fixture_write(path: &Path, job: &Job) -> Result<Value> {
    let mut db = Connection::open(path)?;
    db.execute_batch(
        "PRAGMA journal_mode=WAL;
         PRAGMA synchronous=FULL;
         CREATE TABLE IF NOT EXISTS notes (message TEXT NOT NULL);
         CREATE TABLE IF NOT EXISTS receipts (job_id TEXT PRIMARY KEY NOT NULL, result TEXT NOT NULL);",
    )?;
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let previous: Option<String> = tx
        .query_row(
            "SELECT result FROM receipts WHERE job_id=?1",
            [&job.summary.id],
            |row| row.get(0),
        )
        .optional()?;
    if let Some(previous) = previous {
        return Ok(serde_json::from_str(&previous)?);
    }
    tx.execute(
        "INSERT INTO notes VALUES (?1)",
        [job.input["message"].as_str().unwrap()],
    )?;
    let result = json!({"saved":true});
    tx.execute(
        "INSERT INTO receipts (job_id,result) VALUES (?1,?2)",
        params![job.summary.id, serde_json::to_string(&result)?],
    )?;
    tx.commit()?;
    Ok(result)
}

#[test]
fn child_dispatch() {
    let Some(path) = env::var_os("RUNTAP_JOB_CHILD_PROFILE") else {
        return;
    };
    let path = PathBuf::from(path);
    let mode = env::var("RUNTAP_JOB_CHILD_STAGE").unwrap();
    let store = JobStore::open(path.join("host.sqlite")).unwrap();
    let claim = store.claim_due(100).unwrap().unwrap();
    if mode != "claimed" {
        store.mark_dispatched(&claim, 101).unwrap();
    }
    if mode == "local-committed" {
        local_fixture_write(&path.join("app.sqlite"), claim.job()).unwrap();
    }
    let marker = path.join("child-marker");
    let staged = path.join("child-marker-staged");
    fs::write(&staged, &claim.job().summary.id).unwrap();
    fs::rename(staged, marker).unwrap();
    loop {
        thread::park();
    }
}

#[test]
fn kill_and_reopen_recovers_known_local_work_and_marks_external_uncertain() {
    for (mode, effect) in [
        ("claimed", Effect::External),
        ("local-committed", Effect::Local),
        ("external-dispatched", Effect::External),
    ] {
        let (dir, store) = temp_store();
        let scheduled = store.schedule(schedule(1, effect), 0).unwrap();
        let mut child = Command::new(env::current_exe().unwrap())
            .args(["--exact", "jobs::tests::child_dispatch"])
            .env("RUNTAP_JOB_CHILD_PROFILE", dir.path())
            .env("RUNTAP_JOB_CHILD_STAGE", mode)
            .spawn()
            .unwrap();
        let marker = dir.path().join("child-marker");
        let until = Instant::now() + Duration::from_secs(5);
        while !marker.exists() && Instant::now() < until {
            if child.try_wait().unwrap().is_some() {
                panic!("worker exited before reaching {mode}");
            }
            thread::sleep(Duration::from_millis(5));
        }
        child.kill().unwrap();
        assert!(!child.wait().unwrap().success());
        assert_eq!(fs::read_to_string(marker).unwrap(), scheduled.id);
        drop(store);

        let reopened = JobStore::open(dir.path().join("host.sqlite")).unwrap();
        let recovered = reopened.recover(200).unwrap();
        if mode == "external-dispatched" {
            assert_eq!(
                recovered,
                Recovered {
                    queued: 0,
                    uncertain: 1
                }
            );
            assert_eq!(
                reopened.get(&scheduled.id).unwrap().summary.state,
                State::Uncertain
            );
            assert!(reopened.claim_due(300).unwrap().is_none());
        } else {
            assert_eq!(
                recovered,
                Recovered {
                    queued: 1,
                    uncertain: 0
                }
            );
            let fresh = reopened.claim_due(300).unwrap().unwrap();
            assert_eq!(fresh.job().summary.id, scheduled.id);
            if mode == "local-committed" {
                let app_db = dir.path().join("app.sqlite");
                let result = reopened
                    .commit_local(&fresh, |job| local_fixture_write(&app_db, job), || 301)
                    .unwrap();
                assert_eq!(result, json!({"saved":true}));
                let db = Connection::open(app_db).unwrap();
                let notes: i64 = db
                    .query_row("SELECT count(*) FROM notes", [], |row| row.get(0))
                    .unwrap();
                assert_eq!(notes, 1);
                assert_eq!(
                    reopened.get(&scheduled.id).unwrap().summary.state,
                    State::Completed
                );
            }
        }
        assert_eq!(reopened.recover(400).unwrap().uncertain, 0);
    }
}

#[test]
fn list_reveals_metadata_only_and_rejects_noncanonical_schedules() {
    let (_dir, store) = temp_store();
    let mut request = schedule(10, Effect::Local);
    request.input = json!({"inline":"fixture marker"});
    let job = store.schedule(request.clone(), 0).unwrap();
    let summary = store.list(Some("ledger"), 50).unwrap();
    let rendered = serde_json::to_string(&summary).unwrap();
    assert!(rendered.contains(&job.id));
    assert!(!rendered.contains("fixture marker"));
    assert!(store.list(Some("other"), 50).unwrap().is_empty());

    request.app_id = "../ledger".into();
    assert!(matches!(
        store.schedule(request, 0),
        Err(JobError::Invalid("app ID"))
    ));
    let claim = store.claim_due(10).unwrap().unwrap();
    store.fail_known(&claim, Failure::AccessDenied, 11).unwrap();
    assert_eq!(
        store.get(&job.id).unwrap().failure,
        Some(Failure::AccessDenied)
    );
}

#[test]
fn retryable_local_failure_defers_without_restart_and_fences_old_holder() {
    let (_dir, store) = temp_store();
    let job = store.schedule(schedule(1, Effect::Local), 0).unwrap();
    let stale = store.claim_due(1).unwrap().unwrap();
    assert!(matches!(
        store.commit_local(&stale, |_| Err(JobError::Conflict), || 2),
        Err(JobError::Conflict)
    ));
    assert_eq!(store.get(&job.id).unwrap().summary.state, State::Pending);
    assert_eq!(store.next_due().unwrap(), Some(1_002));
    assert!(store.claim_due(1_001).unwrap().is_none());
    let current = store.claim_due(1_002).unwrap().unwrap();
    assert!(matches!(
        store.mark_dispatched(&stale, 1_003),
        Err(JobError::Conflict)
    ));
    assert_eq!(
        store
            .commit_local(&current, |_| Ok(json!({"done":true})), || 1_004)
            .unwrap(),
        json!({"done":true})
    );
    assert_eq!(store.get(&job.id).unwrap().summary.state, State::Completed);
}

#[test]
fn output_that_exceeds_storage_bounds_is_terminal_and_deep_input_is_rejected() {
    let (_dir, store) = temp_store();
    let mut invalid = schedule(1, Effect::Local);
    for _ in 0..MAX_PAYLOAD_DEPTH + 3 {
        invalid.input = Value::Array(vec![invalid.input]);
    }
    assert!(matches!(
        store.schedule(invalid, 0),
        Err(JobError::Invalid("payload depth"))
    ));
    let job = store.schedule(schedule(1, Effect::Local), 0).unwrap();
    let claim = store.claim_due(1).unwrap().unwrap();
    store
        .commit_local(&claim, |_| Ok(json!("x".repeat(MAX_PAYLOAD_BYTES))), || 2)
        .unwrap();
    let complete = store.get(&job.id).unwrap();
    assert_eq!(complete.summary.state, State::Completed);
    assert!(complete.result_omitted);
    assert!(complete.result.is_none());
    assert_eq!(store.recover(3).unwrap(), Recovered::default());
}

#[test]
fn known_local_rejection_and_exhausted_uncertainty_are_distinct_and_terminal() {
    let (_dir, store) = temp_store();
    let rejected = store.schedule(schedule(1, Effect::Local), 0).unwrap();
    let first = store.claim_due(1).unwrap().unwrap();
    assert!(matches!(
        store.commit_local(
            &first,
            |_| Err(JobError::Rejected(Failure::AccessDenied)),
            || 2
        ),
        Err(JobError::Rejected(Failure::AccessDenied))
    ));
    let failed = store.get(&rejected.id).unwrap();
    assert_eq!(failed.summary.state, State::Failed);
    assert_eq!(failed.failure, Some(Failure::AccessDenied));
    assert!(store.claim_due(100).unwrap().is_none());

    let ambiguous = store.schedule(schedule(101, Effect::Local), 100).unwrap();
    for attempt in 0..=MAX_LOCAL_DEFERRALS {
        let now = 101 + attempt * LOCAL_RETRY_DELAY_MS;
        let claim = store.claim_due(now).unwrap().unwrap();
        assert_eq!(claim.job().summary.id, ambiguous.id);
        assert!(matches!(
            store.commit_local(&claim, |_| Err(JobError::Conflict), || now),
            Err(JobError::Conflict)
        ));
    }
    let unknown = store.get(&ambiguous.id).unwrap();
    assert_eq!(unknown.summary.state, State::Uncertain);
    assert!(unknown.failure.is_none());
    assert_eq!(store.recover(100_000).unwrap(), Recovered::default());
    assert!(store.claim_due(100_001).unwrap().is_none());
}

#[test]
fn recurring_jobs_coalesce_missed_intervals_and_keep_cadence_after_reopen() {
    let (dir, store) = temp_store();
    let series = store
        .create_recurring(schedule(1_000, Effect::Local), 60, false, 1)
        .unwrap();
    assert_eq!(store.next_due().unwrap(), Some(1_000));
    assert!(store.claim_due(999).unwrap().is_none());
    drop(store);

    let store = JobStore::open(dir.path().join("host.sqlite")).unwrap();
    let now = 301_123;
    let first = store.claim_due(now).unwrap().unwrap();
    assert_eq!(store.next_due().unwrap(), None);
    assert_eq!(store.list(Some("ledger"), 100).unwrap().len(), 1);
    assert_eq!(first.job().summary.version, VERSION);
    store.mark_dispatched(&first, now).unwrap();
    store.complete(&first, &json!("first"), now).unwrap();
    assert_eq!(store.next_due().unwrap(), Some(361_000));
    assert!(store.claim_due(360_999).unwrap().is_none());
    let next = store.claim_due(361_000).unwrap().unwrap();
    assert_ne!(next.job().summary.id, first.job().summary.id);
    assert_eq!(next.job().input, first.job().input);
    let rules = store.list_recurring("ledger", 100).unwrap();
    assert_eq!(rules[0].id, series.id);
    assert_eq!(rules[0].next_due, Some(421_000));
    assert_eq!(rules[0].last_job.as_ref(), Some(&next.job().summary.id));
}

#[test]
fn downtime_runs_once_but_manual_pause_skips_missed_times() {
    for timing in [
        Cadence::Interval { every_seconds: 60 },
        Cadence::Calendar {
            cron: cadence::CronTiming {
                expression: "* * * * *".into(),
                timezone: "UTC".into(),
            },
        },
    ] {
        let (dir, store) = temp_store();
        let rule = store
            .create_recurring_as(
                schedule(60_000, Effect::Local),
                timing,
                false,
                0,
                RunIdentity::App,
                Some(recurring::ScheduleName::Label("Morning digest")),
            )
            .unwrap();
        drop(store);
        let store = JobStore::open(dir.path().join("host.sqlite")).unwrap();
        let claim = store.claim_due(321_000).unwrap().unwrap();
        store.mark_dispatched(&claim, 321_001).unwrap();
        store.complete(&claim, &json!({}), 321_002).unwrap();
        assert_eq!(
            store.list_recurring("ledger", 1).unwrap()[0]
                .name
                .as_deref(),
            Some("Morning digest")
        );
        assert!(store.claim_due(321_003).unwrap().is_none());
        assert_eq!(store.next_due().unwrap(), Some(360_000));
        let access = || recurring::ScheduleAccess {
            app: "ledger",
            id: &rule.id,
            active_version: Some(VERSION),
            subject: "editor",
            shared: true,
        };
        store.set_recurring_paused(access(), true, 330_000).unwrap();
        store
            .set_recurring_paused(access(), false, 510_000)
            .unwrap();
        assert!(store.claim_due(510_000).unwrap().is_none());
        assert_eq!(store.next_due().unwrap(), Some(540_000));
        assert_eq!(store.list(Some("ledger"), 100).unwrap().len(), 1);
    }
}

#[test]
fn recurring_approvals_do_not_accumulate_and_cancellation_fences_dispatch() {
    let (_dir, store) = temp_store();
    let series = store
        .create_recurring(schedule(100, Effect::External), 60, true, 0)
        .unwrap();
    let participants = 8;
    let barrier = Barrier::new(participants);
    thread::scope(|scope| {
        let workers: Vec<_> = (0..participants)
            .map(|_| {
                scope.spawn(|| {
                    barrier.wait();
                    assert!(store.claim_due(500_000).unwrap().is_none());
                })
            })
            .collect();
        for worker in workers {
            worker.join().unwrap();
        }
    });
    assert!(store.claim_due(1_000_000).unwrap().is_none());
    let jobs = store.list(Some("ledger"), 100).unwrap();
    assert_eq!(jobs.len(), 1);
    assert_eq!(jobs[0].state, State::AwaitingApproval);
    assert!(matches!(
        store.cancel_recurring("another-app", &series.id, 1_000_000),
        Err(JobError::NotFound)
    ));
    store.approve("ledger", &jobs[0].id).unwrap();
    let claim = store.claim_due(1_000_000).unwrap().unwrap();
    store
        .cancel_recurring("ledger", &series.id, 1_000_000)
        .unwrap();
    assert!(matches!(
        store.begin_external(&claim, 1_000_001),
        Err(JobError::Conflict)
    ));
    assert_eq!(
        store.get(&jobs[0].id).unwrap().summary.state,
        State::Cancelled
    );
    assert_eq!(store.next_due().unwrap(), None);
    assert!(store.claim_due(2_000_000).unwrap().is_none());
}

#[test]
fn rollback_impact_includes_version_unavailable_schedules_but_excludes_suspended_ones() {
    let (_dir, store) = temp_store();
    for failure in [Failure::VersionUnavailable, Failure::AccessDenied] {
        let series = store
            .create_recurring(schedule(100, Effect::Local), 60, false, 0)
            .unwrap();
        let claim = store.claim_due(100).unwrap().unwrap();
        store.fail_known(&claim, failure, 101).unwrap();
        let impact = store.deployment_impact("ledger", VERSION).unwrap();
        assert_eq!(impact.schedules.count, 1);
        assert_eq!(
            impact.schedules.sample[0].id == series.id,
            failure == Failure::VersionUnavailable
        );
    }
    let next = store.claim_due(60_100).unwrap().unwrap();
    assert_eq!(next.job().summary.version, VERSION);
    assert!(store.claim_due(60_100).unwrap().is_none());
}

#[test]
fn an_uncertain_occurrence_pauses_the_series_across_restart() {
    let (dir, store) = temp_store();
    store
        .create_recurring(schedule(100, Effect::External), 60, false, 0)
        .unwrap();
    let claim = store.claim_due(100).unwrap().unwrap();
    store.begin_external(&claim, 101).unwrap();
    drop(store);
    let store = JobStore::open(dir.path().join("host.sqlite")).unwrap();
    assert_eq!(store.recover(200).unwrap().uncertain, 1);
    assert_eq!(store.next_due().unwrap(), None);
    assert!(store.claim_due(1_000_000).unwrap().is_none());
    let rules = store.list_recurring("ledger", 100).unwrap();
    assert!(rules[0].paused);
    assert_eq!(rules[0].last_state, Some(State::Uncertain));
    assert_eq!(rules[0].last_job.as_ref(), Some(&claim.job().summary.id));
}

#[test]
fn newer_history_keeps_pending_work_visible_and_cancellable() {
    let (dir, store) = temp_store();
    let accounts = crate::access::Accounts::open(dir.path()).unwrap();
    let owner = crate::access::users::fixture_principal(dir.path(), "owner");
    let other = crate::access::users::fixture_principal(dir.path(), "other");
    accounts.register_app("ledger", &owner).unwrap();
    let pending = store
        .schedule_as(
            schedule(1_000, Effect::Local),
            0,
            false,
            RunIdentity::personal(&owner),
        )
        .unwrap();
    for created in 1..=100 {
        let job = store
            .schedule(schedule(500, Effect::Local), created)
            .unwrap();
        store.cancel(&job.id, created + 1).unwrap();
    }
    store
        .schedule_as(
            schedule(500, Effect::Local),
            101,
            false,
            RunIdentity::personal(&other),
        )
        .unwrap();

    let list = store
        .visible_jobs("ledger", &owner, &accounts, true, Default::default())
        .unwrap();
    assert_eq!(list.len(), 100);
    assert_eq!(list[0].id, pending.id);
    assert_eq!(list[1].created_at, 100);
    store.cancel(&list[0].id, 200).unwrap();
    assert_eq!(
        store.get(&pending.id).unwrap().summary.state,
        State::Cancelled
    );
}

#[test]
fn schedule_pages_keep_tied_rows_in_order_before_cancelled_work() {
    let (_dir, store) = temp_store();
    let create = |now| {
        store
            .create_recurring(schedule(500, Effect::Local), 60, false, now)
            .unwrap()
            .id
    };
    let mut active = [create(10), create(10)];
    active.sort();
    let cancelled = create(20);
    store.cancel_recurring("ledger", &cancelled, 21).unwrap();
    let mut after = None;
    for id in active.into_iter().chain([cancelled]) {
        let page = store
            .recurring_matching("ledger", None, 1, after.as_deref(), |_| Ok(true))
            .unwrap();
        assert_eq!(page.len(), 1);
        assert_eq!(page[0].id, id);
        after = Some(page[0].cursor());
    }
    assert!(
        store
            .recurring_matching("ledger", None, 1, after.as_deref(), |_| Ok(true))
            .unwrap()
            .is_empty()
    );
}

#[test]
fn pending_pages_keep_tied_jobs_reachable_after_an_insertion() {
    let (dir, store) = temp_store();
    let accounts = crate::access::Accounts::open(dir.path()).unwrap();
    let owner = crate::access::users::fixture_principal(dir.path(), "owner");
    accounts.register_app("ledger", &owner).unwrap();
    let mut ids =
        [500, 600].map(|due| store.schedule(schedule(due, Effect::Local), 10).unwrap().id);
    let list = |page| {
        store
            .visible_jobs("ledger", &owner, &accounts, true, page)
            .unwrap()
    };
    let first = list(identity::JobList {
        limit: Some(1),
        ..Default::default()
    });
    assert_eq!(first.len(), 1);
    store.schedule(schedule(700, Effect::Local), 11).unwrap();
    let rest = list(identity::JobList {
        limit: Some(10),
        unfinished: Some(true),
        created_at: Some(first[0].created_at),
        id: Some(first[0].id.clone()),
    });
    assert_eq!(rest.len(), 1);
    let mut seen = [first[0].id.clone(), rest[0].id.clone()];
    seen.sort();
    ids.sort();
    assert_eq!(seen, ids);
}

#[test]
fn a_scheduled_agent_can_only_read_its_exact_live_grant_jobs() {
    use crate::access::{Accounts, AgentPermissions, GrantScope, ToolAccess, Transport};

    let (dir, store) = temp_store();
    let accounts = Accounts::open(dir.path()).unwrap();
    let owner = crate::access::users::fixture_principal(dir.path(), "owner");
    accounts.register_app("ledger", &owner).unwrap();
    let tools = [ToolAccess {
        app: "ledger".into(),
        tool: "record".into(),
    }];
    let audience = "https://runtap.example/mcp";
    let grant = || {
        let issued = accounts
            .issue_agent_grant(
                &owner,
                audience,
                Transport::Http,
                GrantScope {
                    tools: &tools,
                    permissions: AgentPermissions {
                        schedule: true,
                        read: true,
                        ..AgentPermissions::default()
                    },
                    ..GrantScope::default()
                },
                Duration::from_secs(60),
            )
            .unwrap();
        accounts
            .authenticate_agent(issued.token(), audience, Transport::Http)
            .unwrap()
    };
    let first = grant();
    let second = grant();
    let created = store
        .schedule_as(
            schedule(10, Effect::Local),
            0,
            true,
            RunIdentity::agent(&first),
        )
        .unwrap();
    let shared = store.schedule(schedule(10, Effect::Local), 0).unwrap();
    let other = crate::access::users::fixture_principal(dir.path(), "other");
    assert_eq!(
        store
            .visible_jobs("ledger", &other, &accounts, true, Default::default())
            .unwrap(),
        [shared]
    );
    assert_eq!(
        store
            .visible_jobs("ledger", &owner, &accounts, false, Default::default())
            .unwrap(),
        std::slice::from_ref(&created)
    );
    let get = |actor| {
        store.get_for_agent(&created.id, actor, &accounts, |target| {
            accounts.require_agent_tool(actor, &target.app_id, &target.tool)
        })
    };
    assert!(matches!(get(&second), Err(JobError::NotFound)));
    assert!(store.claim_due(9).unwrap().is_none());
    let job = get(&first).unwrap();
    assert_eq!(job.summary.state, State::AwaitingApproval);
    assert_eq!(job.identity, RunIdentity::agent(&first));
    accounts.revoke_agent(&owner, first.grant_id()).unwrap();
    assert!(matches!(get(&first), Err(JobError::NotFound)));
}

#[test]
fn revoked_app_owner_cannot_run_previously_scheduled_personal_work() {
    use crate::access::{Accounts, users::Users};

    let dir = tempfile::tempdir().unwrap();
    let users = Users::open(dir.path()).unwrap();
    let invite = users.provision_operator("Operator", 0).unwrap();
    let operator = users
        .enroll(&invite.subject, &invite.token, 1)
        .unwrap()
        .user
        .principal();
    let invite = users.invite_member(&operator, "Member", 2).unwrap();
    let member = users
        .enroll(&invite.subject, &invite.token, 3)
        .unwrap()
        .user
        .principal();
    let accounts = Accounts::open(dir.path()).unwrap();
    accounts.register_app("ledger", &member).unwrap();
    assert!(accounts.can_run_personal_job("ledger", &member).unwrap());
    users.revoke_member(&operator, member.subject(), 4).unwrap();
    assert!(!accounts.can_run_personal_job("ledger", &member).unwrap());
}

#[test]
fn a_bound_workflow_approves_only_the_resolved_input_and_survives_reopen() {
    let (dir, store) = temp_store();
    let mut request = workflow_request(Effect::Local, false);
    request.steps[1].approval_required = true;
    request.steps[1]
        .from_previous
        .insert("message".into(), "/messages/0/a~1b".into());
    let workflow = store.create_workflow(request, 10).unwrap();
    let accounts = crate::access::Accounts::open(dir.path()).unwrap();
    let owner = crate::access::users::fixture_principal(dir.path(), "owner");
    accounts.register_app("ledger", &owner).unwrap();
    assert!(store.pending_reviews(&owner, &accounts).unwrap().is_empty());
    let second = &workflow.steps[1].id;
    let assert_waiting = |item: &JobSummary| {
        assert_eq!(json!(item)["waiting_for_input"], true);
    };
    assert!(json!(workflow.steps[0]).get("waiting_for_input").is_none());
    assert_waiting(&workflow.steps[1]);
    assert_waiting(&store.get(second).unwrap().summary);
    let list = store
        .visible_jobs("ledger", &owner, &accounts, true, Default::default())
        .unwrap();
    assert_waiting(list.iter().find(|job| &job.id == second).unwrap());
    assert!(matches!(
        store.approve("ledger", second),
        Err(JobError::Conflict)
    ));
    assert!(matches!(
        store.approval_input("ledger", second),
        Err(JobError::Conflict)
    ));
    let claim = store.claim_due(20).unwrap().unwrap();
    assert_eq!(claim.job().summary.id, workflow.steps[0].id);
    store.mark_dispatched(&claim, 20).unwrap();
    store
        .complete(&claim, &json!({"messages":[{"a/b":"passed through"}]}), 20)
        .unwrap();
    drop(store);

    let store = JobStore::open(dir.path().join("host.sqlite")).unwrap();
    let resolved = json!({"note":"second", "message":"passed through"});
    assert!(
        json!(store.get(second).unwrap().summary)
            .get("waiting_for_input")
            .is_none()
    );
    assert!(
        json!(store.workflow("ledger", &workflow.id).unwrap().steps[1])
            .get("waiting_for_input")
            .is_none()
    );
    assert_eq!(store.approval_input("ledger", second).unwrap(), resolved);
    assert_eq!(
        store.pending_reviews(&owner, &accounts).unwrap()[0]["id"],
        second.as_str()
    );
    store.approve("ledger", second).unwrap();
    let next = store.claim_due(21).unwrap().unwrap();
    assert_eq!(&next.job().summary.id, second);
    assert_eq!(next.job().input, resolved);
}

#[test]
fn an_unavailable_workflow_binding_stops_its_successors() {
    let (_dir, store) = temp_store();
    let mut request = workflow_request(Effect::Local, false);
    request.steps[1]
        .from_previous
        .insert("message".into(), "/missing".into());
    request.steps.push(WorkflowStep {
        selected_accounts: None,
        target: Schedule {
            tool: "last".into(),
            input: json!({}),
            ..schedule(20, Effect::Local)
        },
        approval_required: false,
        from_previous: Default::default(),
    });
    let workflow = store.create_workflow(request, 10).unwrap();
    let claim = store.claim_due(20).unwrap().unwrap();
    store.mark_dispatched(&claim, 21).unwrap();
    store
        .complete(&claim, &json!({"present":true}), 22)
        .unwrap();
    assert!(store.claim_due(23).unwrap().is_none());
    let failed = store.workflow("ledger", &workflow.id).unwrap();
    assert_eq!(failed.state, WorkflowState::Failed);
    assert_eq!(failed.steps[0].state, State::Completed);
    assert_eq!(failed.steps[1].state, State::Failed);
    assert_eq!(failed.steps[2].state, State::Cancelled);
    assert_eq!(
        store.get(&failed.steps[1].id).unwrap().failure,
        Some(Failure::InvalidInput)
    );
}

#[test]
fn authored_child_preserves_the_source_selection_and_key_scope_after_restart() {
    let (dir, store) = temp_store();
    let start = |account: &str| {
        let mut plan = workflow_request(Effect::Local, false);
        plan.owner = Some(WorkflowOwner {
            subject: "editor".into(),
            personal: true,
        });
        plan.steps[0].selected_accounts =
            Some(ApprovalBindings::from([("inbox".into(), account.into())]));
        plan.steps[1].target.app_id = "handoff".into();
        plan.steps[1].selected_accounts = Some(ApprovalBindings::new());
        let target = plan.steps[1].target.clone();
        let flow = store.create_workflow(plan, 10).unwrap();
        let step = store.get(&flow.steps[1].id).unwrap();
        let child = store
            .start_authored(
                AuthoredStart {
                    sources: Default::default(),
                    target,
                    identity: step.identity.clone(),
                    key: Some("ticket".into()),
                    origin_tool: None,
                    bindings: ApprovalBindings::new(),
                    selected_accounts: step.selected_accounts,
                },
                true,
                None,
            )
            .unwrap();
        (step.identity, child.id)
    };
    let (work, child) = start("work");
    assert_eq!(start("work").1, child);
    let (personal, other) = start("personal");
    assert_ne!(child, other);
    drop(store);
    let store = JobStore::open(dir.path().join("host.sqlite")).unwrap();
    assert_eq!(store.get(&child).unwrap().identity, work);
    assert_eq!(store.get(&other).unwrap().identity, personal);
}

#[test]
fn revoking_upstream_access_hides_cross_app_workflow_steps_from_its_owner() {
    use crate::access::{Accounts, AppRole, users::Users};

    let (dir, store) = temp_store();
    let users = Users::open(dir.path()).unwrap();
    let invite = users.provision_operator("Operator", 0).unwrap();
    let operator = users
        .enroll(&invite.subject, &invite.token, 1)
        .unwrap()
        .user
        .principal();
    let invite = users.invite_member(&operator, "Maintainer", 2).unwrap();
    let editor = users
        .enroll(&invite.subject, &invite.token, 3)
        .unwrap()
        .user
        .principal();
    let accounts = Accounts::open(dir.path()).unwrap();
    accounts.register_app("ledger", &operator).unwrap();
    accounts.register_app("handoff", &editor).unwrap();
    accounts
        .set_role("ledger", &operator, &editor, Some(AppRole::Editor))
        .unwrap();
    let mut request = workflow_request(Effect::Local, false);
    request.steps[1].target.app_id = "handoff".into();
    request.steps[1].target.version = "b".repeat(64);
    request.steps[1]
        .from_previous
        .insert("message".into(), "/note".into());
    request.steps[1].approval_required = true;
    request.owner = Some(WorkflowOwner {
        subject: editor.subject().into(),
        personal: false,
    });
    let flow = store.create_workflow(request, 10).unwrap();
    let destination = &flow.steps[1];
    let source = store.claim_due(20).unwrap().unwrap();
    store.mark_dispatched(&source, 21).unwrap();
    store
        .complete(&source, &json!({"note":"shared payload"}), 22)
        .unwrap();
    let staged = store.get(&destination.id).unwrap();
    assert!(
        staged
            .identity
            .visible_to(&accounts, &editor, true)
            .unwrap()
    );
    assert!(
        !staged
            .identity
            .visible_to(&accounts, &operator, true)
            .unwrap()
    );
    assert_eq!(
        store
            .visible_jobs("handoff", &editor, &accounts, true, Default::default())
            .unwrap()
            .len(),
        1
    );
    assert!(
        store
            .workflows_matching("ledger", Some((&accounts, &operator, true)), 100)
            .unwrap()
            .is_empty()
    );
    accounts
        .set_role("ledger", &operator, &editor, None)
        .unwrap();
    assert!(accounts.can_edit("handoff", &editor).unwrap());
    assert!(
        !staged
            .identity
            .visible_to(&accounts, &editor, true)
            .unwrap()
    );
    assert!(
        store
            .visible_jobs("handoff", &editor, &accounts, true, Default::default())
            .unwrap()
            .is_empty()
    );
}

#[test]
fn a_private_recurring_rule_preserves_its_subject_and_hides_each_occurrence() {
    use crate::access::Accounts;

    let (dir, store) = temp_store();
    let accounts = Accounts::open(dir.path()).unwrap();
    let owner = crate::access::users::fixture_principal(dir.path(), "personal-owner");
    let editor = crate::access::users::fixture_principal(dir.path(), "other-editor");
    let private = RunIdentity::personal(&owner);
    let rule = store
        .create_recurring_as(
            schedule(10, Effect::Local),
            Cadence::Interval { every_seconds: 60 },
            false,
            1,
            private.clone(),
            None,
        )
        .unwrap();
    assert_eq!(rule.run_as, RunMode::Personal);
    assert!(
        store
            .recurring_visible_to("ledger", Some((editor.subject(), true)), 100)
            .unwrap()
            .is_empty()
    );
    assert!(matches!(
        store.cancel_recurring_for("ledger", &rule.id, 5, Some((editor.subject(), true))),
        Err(JobError::NotFound)
    ));
    let first = store.claim_due(10).unwrap().unwrap();
    assert_eq!(first.job().identity, private);
    assert!(
        store
            .visible_jobs("ledger", &editor, &accounts, true, Default::default())
            .unwrap()
            .is_empty()
    );
    store.mark_dispatched(&first, 11).unwrap();
    store.complete(&first, &json!("first"), 12).unwrap();
    drop(store);

    let store = JobStore::open(dir.path().join("host.sqlite")).unwrap();
    let second = store.claim_due(60_010).unwrap().unwrap();
    assert_eq!(second.job().identity, private);
    assert_ne!(second.job().summary.id, first.job().summary.id);
    store
        .fail_known(&second, Failure::AccessDenied, 60_011)
        .unwrap();
    assert_eq!(store.next_due().unwrap(), None);
    let list = store
        .recurring_visible_to("ledger", Some((owner.subject(), false)), 100)
        .unwrap();
    assert_eq!(list[0].last_failure, Some(Failure::AccessDenied));
    assert!(list[0].paused);
    store
        .cancel_recurring_for("ledger", &rule.id, 60_012, Some((owner.subject(), false)))
        .unwrap();
}

#[test]
fn cron_controls_persist_pause_skip_muted_ticks_and_keep_the_original_cadence() {
    use recurring::ScheduleAccess;

    let (dir, store) = temp_store();
    let rule = store
        .create_recurring_as(
            schedule(0, Effect::Local),
            Cadence::Calendar {
                cron: cadence::CronTiming {
                    expression: "* * * * *".into(),
                    timezone: "UTC".into(),
                },
            },
            true,
            1,
            RunIdentity::App,
            None,
        )
        .unwrap();
    let access = || ScheduleAccess {
        app: "ledger",
        id: &rule.id,
        active_version: Some(VERSION),
        subject: "editor",
        shared: true,
    };
    assert_eq!(rule.next_due, Some(60_000));
    let now = 15_000;
    let first = store.run_recurring_now(access(), now, None).unwrap();
    assert_eq!(first.due_at, now);
    assert_eq!(first.state, State::AwaitingApproval);
    assert_eq!(
        store.list_recurring("ledger", 1).unwrap()[0].next_due,
        Some(60_000)
    );

    let paused = store.set_recurring_paused(access(), true, 20_000).unwrap();
    assert!(paused.manually_paused && paused.paused);
    assert_eq!(paused.next_due, None);
    assert_eq!(paused.last_job.as_deref(), Some(first.id.as_str()));
    assert_eq!(paused.last_state, Some(State::AwaitingApproval));
    drop(store);
    let store = JobStore::open(dir.path().join("host.sqlite")).unwrap();

    assert!(store.list_recurring("ledger", 1).unwrap()[0].manually_paused);
    assert!(matches!(
        store.run_recurring_now(access(), 70_000, None),
        Err(JobError::ScheduleConflict(_))
    ));
    assert_eq!(store.next_due().unwrap(), None);
    store.approve("ledger", &first.id).unwrap();
    let claim = store.claim_due(130_000).unwrap().unwrap();
    assert_eq!(first.id, claim.job().summary.id);
    store.mark_dispatched(&claim, 130_000).unwrap();
    store
        .complete(&claim, &json!("manual run"), 130_000)
        .unwrap();
    assert!(store.claim_due(140_000).unwrap().is_none());

    let resumed = store
        .set_recurring_paused(access(), false, 150_000)
        .unwrap();
    assert!(!resumed.paused);
    assert_eq!(resumed.next_due, Some(180_000));
    assert!(store.claim_due(179_999).unwrap().is_none());
    assert!(store.claim_due(301_000).unwrap().is_none());
    let last = &store.list_recurring("ledger", 1).unwrap()[0];
    assert_eq!(last.next_due, Some(360_000));
    assert_eq!(last.last_state, Some(State::AwaitingApproval));
    assert_eq!(store.list(Some("ledger"), 100).unwrap().len(), 2);
}

#[test]
fn run_now_cannot_race_a_due_tick_and_private_controls_recheck_identity_and_pin() {
    use crate::access::Principal;
    use recurring::ScheduleAccess;

    let (_dir, store) = temp_store();
    let owner = Principal::new("operator".into());
    let identity = RunIdentity::personal(&owner);
    let rule = store
        .create_recurring_as(
            schedule(60_000, Effect::Local),
            Cadence::Interval { every_seconds: 60 },
            true,
            0,
            identity.clone(),
            None,
        )
        .unwrap();
    let access = |subject, active_version| ScheduleAccess {
        app: "ledger",
        id: &rule.id,
        active_version,
        subject,
        shared: true,
    };
    assert!(matches!(
        store.run_recurring_now(access("somebody-else", Some(VERSION)), 5, None),
        Err(JobError::NotFound)
    ));
    assert!(matches!(
        store.set_recurring_paused(access("somebody-else", Some(VERSION)), true, 5),
        Err(JobError::NotFound)
    ));
    assert!(matches!(
        store.run_recurring_now(access(owner.subject(), None), 5, None),
        Err(JobError::ScheduleConflict(_))
    ));
    let barrier = Barrier::new(9);
    thread::scope(|scope| {
        let tick = scope.spawn(|| {
            barrier.wait();
            assert!(store.claim_due(60_000).unwrap().is_none());
        });
        let manual: Vec<_> = (0..8)
            .map(|_| {
                scope.spawn(|| {
                    barrier.wait();
                    let result = store.run_recurring_now(
                        access(owner.subject(), Some(VERSION)),
                        60_000,
                        None,
                    );
                    assert!(result.is_ok() || matches!(result, Err(JobError::ScheduleConflict(_))));
                })
            })
            .collect();
        tick.join().unwrap();
        for run in manual {
            run.join().unwrap();
        }
    });
    let jobs = store.list(Some("ledger"), 100).unwrap();
    assert_eq!(jobs.len(), 1);
    let only = store.get(&jobs[0].id).unwrap();
    assert_eq!(only.identity, identity);
    assert_eq!(only.summary.version, VERSION);
    assert_eq!(only.summary.state, State::AwaitingApproval);
    assert_eq!(
        store.list_recurring("ledger", 1).unwrap()[0].next_due,
        Some(120_000)
    );
}

#[test]
fn opening_existing_interval_rules_keeps_pin_identity_and_approval() {
    let (dir, store) = temp_store();
    let path = dir.path().join("host.sqlite");
    let owner = crate::access::Principal::new("saved-owner".into());
    let saved = store
        .create_recurring_as(
            schedule(1000, Effect::Local),
            Cadence::Interval { every_seconds: 60 },
            true,
            10,
            RunIdentity::personal(&owner),
            None,
        )
        .unwrap();
    assert!(store.claim_due(1000).unwrap().is_none());
    let run = store
        .recurring_visible_to("ledger", Some((owner.subject(), false)), 1000)
        .unwrap()[0]
        .last_job
        .clone()
        .unwrap();
    drop(store);

    for _ in 0..2 {
        let reopened = JobStore::open(&path).unwrap();
        let rules = reopened
            .recurring_visible_to("ledger", Some((owner.subject(), false)), 100)
            .unwrap();
        assert_eq!(rules.len(), 1);
        let rule = &rules[0];
        assert_eq!(rule.id, saved.id);
        assert_eq!(rule.version, VERSION);
        assert!(matches!(
            rule.cadence,
            Cadence::Interval { every_seconds: 60 }
        ));
        assert_eq!(rule.last_job.as_deref(), Some(run.as_str()));
        assert_eq!(rule.next_due, Some(61_000));
        assert_eq!(rule.last_state, Some(State::AwaitingApproval));
        assert_eq!(rule.run_as, RunMode::Personal);
        assert!(rule.approval_required);
        assert!(!rule.paused);
    }
}

#[test]
fn an_unusable_stored_cron_rule_cannot_block_unrelated_jobs() {
    let (_dir, store) = temp_store();
    let rule = store
        .create_recurring_as(
            schedule(0, Effect::Local),
            Cadence::Calendar {
                cron: cadence::CronTiming {
                    expression: "* * * * *".into(),
                    timezone: "UTC".into(),
                },
            },
            false,
            1,
            RunIdentity::App,
            None,
        )
        .unwrap();
    let db = store.connect(false).unwrap();
    let update = "UPDATE recurring_schedules SET cadence=?2 WHERE id=?1";
    for invalid in [
        json!({"every_seconds":0}),
        json!({"cron":{}}),
        json!({"cron":{"expression":"* * * * *","timezone":"UTC","extra":true}}),
    ] {
        assert!(
            db.execute(update, params![rule.id, invalid.to_string()])
                .is_err()
        );
    }
    let replaced = json!({"cron":{"expression":"* * * * *","timezone":"Missing/Zone"}});
    store
        .connect(false)
        .unwrap()
        .execute(
            "UPDATE recurring_schedules SET cadence=?2 WHERE id=?1",
            params![rule.id, replaced.to_string()],
        )
        .unwrap();
    let independent = store.schedule(schedule(60_000, Effect::Local), 10).unwrap();
    let claim = store.claim_due(60_000).unwrap().unwrap();
    assert_eq!(claim.job().summary.id, independent.id);
    let rules = store.list_recurring("ledger", 1).unwrap();
    assert!(rules[0].suspended);
    assert!(rules[0].last_job.is_none());
}

#[test]
fn unreadable_workflow_state_rolls_back_the_claim() {
    let (_dir, store) = temp_store();
    let pending = store.schedule(schedule(1_000, Effect::Local), 10).unwrap();
    let db = store.connect(false).unwrap();
    db.execute_batch("ALTER TABLE authored_workflow_runs RENAME TO unavailable")
        .unwrap();
    assert!(store.claim_due(1_000).is_err());
    db.execute_batch("ALTER TABLE unavailable RENAME TO authored_workflow_runs")
        .unwrap();
    let claim = store.claim_due(1_000).unwrap().unwrap();
    assert_eq!(claim.job.summary.id, pending.id);
    assert_eq!(claim.generation, 1);
}

fn weekly_digest(store: &JobStore) -> RecurringSchedule {
    let steps = [
        ("github", "issues", json!({"query":"private-project"}), None),
        ("digest", "summarize", json!({}), Some(("issues", "/items"))),
        (
            "slack",
            "post",
            json!({"channel":"team"}),
            Some(("text", "/summary")),
        ),
    ]
    .into_iter()
    .map(|(app, tool, input, binding)| WorkflowStep {
        selected_accounts: None,
        target: Schedule {
            app_id: app.into(),
            tool: tool.into(),
            input,
            ..schedule(
                10,
                if app == "digest" {
                    Effect::Local
                } else {
                    Effect::External
                },
            )
        },
        approval_required: app == "slack",
        from_previous: binding
            .into_iter()
            .map(|(k, v)| (k.into(), v.into()))
            .collect(),
    })
    .collect();
    store
        .schedule_workflow(
            WorkflowRequest::new(
                "digest".into(),
                steps,
                Some(WorkflowOwner {
                    subject: "operator".into(),
                    personal: true,
                }),
            ),
            VERSION,
            Cadence::Interval {
                every_seconds: 604800,
            },
            Some("Weekly digest"),
            None,
            1,
        )
        .unwrap()
}

#[test]
fn reviewed_repair_keeps_failed_results_and_fences_old_occurrences() {
    let (dir, store) = temp_store();
    let original = weekly_digest(&store);
    let db = store.connect(false).unwrap();
    let access = recurring::ScheduleAccess {
        app: "digest",
        id: &original.id,
        active_version: Some(VERSION),
        subject: "operator",
        shared: false,
    };
    let replacement = |rule: &RecurringSchedule, mut plan: WorkflowRequest, work: &str| {
        plan.approved_id = Some(work.into());
        plan.steps[0].target.input = json!({"query":"corrected"});
        for step in &mut plan.steps {
            step.target.due_at = 100_000;
        }
        store.edit_workflow(rule, plan, rule.cadence.clone(), Some("Fixed digest"), 100)
    };
    let (stale, _) = recurring::due_target(&db, 10, |_, _| Some(())).unwrap();
    let pending = access.plan(&db, &original).unwrap();
    let first = store.claim_due(10).unwrap().unwrap();
    assert!(matches!(
        replacement(&original, pending, "too-late"),
        Err(JobError::ScheduleConflict(_))
    ));
    store.begin_external(&first, 11).unwrap();
    store.complete(&first, &json!({"items":[24]}), 12).unwrap();
    let failed = store.claim_due(13).unwrap().unwrap();
    store
        .fail_known(&failed, Failure::InvalidInput, 14)
        .unwrap();
    let broken = access.read(&db).unwrap();
    assert!(broken.suspended);
    let repaired = replacement(&broken, access.plan(&db, &broken).unwrap(), "repair").unwrap();
    assert!(!repaired.suspended);
    assert_eq!(repaired.next_due, Some(100_000));
    assert_eq!(repaired.id, original.id);
    assert_eq!(repaired.last_job, broken.last_job);
    assert_eq!(repaired.last_workflow, broken.last_workflow);
    assert_eq!(repaired.last_state, Some(State::Failed));
    assert_eq!(repaired.last_failure, Some(Failure::InvalidInput));
    let reopened = JobStore::open(dir.path().join("host.sqlite")).unwrap();
    let restored = reopened.list_recurring("digest", 1).unwrap().pop().unwrap();
    assert_eq!(restored.last_workflow, broken.last_workflow);
    assert!(restored.edited_since_last_run);
    assert!(!restored.suspended);
    assert_eq!(
        reopened.saved_plan("digest", "repair").unwrap().unwrap(),
        json!({"id":original.id,"name":"Fixed digest","next_due":100_000})
    );
    assert!(reopened.saved_plan("digest", "too-late").unwrap().is_none());
    assert_eq!(
        reopened.get(&first.job().summary.id).unwrap().result,
        Some(json!({"items":[24]}))
    );
    assert_eq!(
        reopened.get(&failed.job().summary.id).unwrap().failure,
        Some(Failure::InvalidInput)
    );
    stale.unwrap().materialize(&db, 100_000).unwrap();
    assert_eq!(reopened.list_workflows("digest", 10).unwrap().len(), 1);
    assert!(reopened.claim_due(99_999).unwrap().is_none());
    let next = reopened.claim_due(100_000).unwrap().unwrap();
    assert_eq!(next.job().input, json!({"query":"corrected"}));
    assert_eq!(next.job().identity, first.job().identity);
    reopened.begin_external(&next, 100_001).unwrap();
    reopened.mark_uncertain(&next, 100_002).unwrap();
    let uncertain = access.read(&db).unwrap();
    assert_eq!(uncertain.last_state, Some(State::Uncertain));
    assert!(uncertain.suspended);
    assert!(!uncertain.edited_since_last_run);
    assert_ne!(uncertain.last_workflow, restored.last_workflow);
    assert!(matches!(
        replacement(&uncertain, access.plan(&db, &uncertain).unwrap(), "unsafe"),
        Err(JobError::ScheduleConflict(_))
    ));
    assert!(reopened.claim_due(2_000_000_000).unwrap().is_none());
    assert_eq!(reopened.list_workflows("digest", 10).unwrap().len(), 2);
}

#[test]
fn recurring_workflow_rebinds_approvals_and_coalesces_missed_weeks() {
    let (dir, store) = temp_store();
    let series = weekly_digest(&store);
    assert_eq!(series.run_as, RunMode::Personal);
    assert!(
        !serde_json::to_string(&series)
            .unwrap()
            .contains("private-project")
    );
    assert!(
        store
            .recurring_visible_to("digest", Some(("other", true)), 100)
            .unwrap()
            .is_empty()
    );
    let week = 604800000;
    let first = store.claim_due(10).unwrap().unwrap();
    let flow = store.list_workflows("digest", 1).unwrap().pop().unwrap();
    assert_eq!(
        first.job().identity,
        RunIdentity::Workflow {
            subject: "operator".into(),
            personal: true,
            apps: vec!["digest".into(), "github".into(), "slack".into()],
            selected_by_app: Default::default(),
        }
    );
    let last = &flow.steps[2].id;
    assert!(matches!(
        store.approval_input("slack", last),
        Err(JobError::Conflict)
    ));
    store.begin_external(&first, 11).unwrap();
    store.complete(&first, &json!({"items":[24]}), 12).unwrap();
    let middle = store.claim_due(13).unwrap().unwrap();
    assert_eq!(middle.job().input, json!({"issues":[24]}));
    store.mark_dispatched(&middle, 14).unwrap();
    store
        .complete(&middle, &json!({"summary":"#24 closed"}), 15)
        .unwrap();
    drop(store);
    let store = JobStore::open(dir.path().join("host.sqlite")).unwrap();
    assert!(store.claim_due(week * 3).unwrap().is_none());
    assert_eq!(store.list_workflows("digest", 10).unwrap().len(), 1);
    let current = store.list_recurring("digest", 1).unwrap().pop().unwrap();
    assert_eq!(current.last_job.as_ref(), Some(last));
    assert_eq!(current.last_workflow.as_ref(), Some(&flow.id));
    assert_eq!(
        store.approval_input("slack", last).unwrap(),
        json!({"channel":"team","text":"#24 closed"})
    );
    store.approve("slack", last).unwrap();
    let posting = store.claim_due(week * 3).unwrap().unwrap();
    store.begin_external(&posting, week * 3).unwrap();
    store.complete(&posting, &json!({}), week * 3).unwrap();
    let later = store.claim_due(week * 3 + 100).unwrap().unwrap();
    assert_eq!(later.job().summary.app_id, "github");
    let next = store.list_workflows("digest", 1).unwrap().pop().unwrap();
    assert_ne!(next.id, flow.id);
    assert_eq!(next.steps[2].state, State::AwaitingApproval);
    assert_eq!(
        store.list_recurring("digest", 1).unwrap()[0].next_due,
        Some(week * 4 + 10)
    );
    store
        .cancel_recurring("digest", &series.id, week * 3 + 101)
        .unwrap();
    assert!(matches!(
        store.begin_external(&later, week * 3 + 102),
        Err(JobError::Conflict)
    ));
    assert_eq!(
        store.workflow("digest", &next.id).unwrap().state,
        WorkflowState::Cancelled
    );
    assert_eq!(store.next_due().unwrap(), None);
}

#[test]
fn recurring_workflow_never_replays_an_uncertain_dispatch_or_revoked_run() {
    for uncertain in [true, false] {
        let (dir, store) = temp_store();
        weekly_digest(&store);
        let first = store.claim_due(10).unwrap().unwrap();
        if uncertain {
            store.begin_external(&first, 11).unwrap();
        } else {
            store.fail_known(&first, Failure::AccessDenied, 11).unwrap();
        }
        drop(store);
        let store = JobStore::open(dir.path().join("host.sqlite")).unwrap();
        store.recover(12).unwrap();
        assert!(store.claim_due(604800500).unwrap().is_none());
        let current = store.list_recurring("digest", 1).unwrap().pop().unwrap();
        assert!(current.suspended);
        assert_eq!(
            current.last_state,
            Some(if uncertain {
                State::Uncertain
            } else {
                State::Failed
            })
        );
        assert_eq!(store.list_workflows("digest", 10).unwrap().len(), 1);
    }
}

#[test]
fn recurring_workflow_requires_all_versions_and_stops_on_downstream_retirement() {
    let (_dir, store) = temp_store();
    let series = weekly_digest(&store);
    let db = store.connect(false).unwrap();
    for app in ["github", "digest", "slack"] {
        assert_eq!(
            store
                .deployment_impact(app, VERSION)
                .unwrap()
                .schedules
                .sample[0]
                .id,
            series.id
        );
        let (target, due) =
            recurring::due_target(&db, 10, |id, _| (id != app).then_some(())).unwrap();
        assert!(due && target.is_none());
    }
    let (target, _) = recurring::due_target(&db, 10, |id, _| Some(id.to_owned())).unwrap();
    assert_eq!(target.unwrap().pin, ["digest", "github", "slack"]);
    let first = store.claim_due(10).unwrap().unwrap();
    store.stop_retired_app("slack", 11).unwrap();
    assert_eq!(
        store.get(&first.job().summary.id).unwrap().summary.state,
        State::Cancelled
    );
    assert_eq!(store.next_due().unwrap(), None);
    assert_eq!(
        store.list_recurring("digest", 1).unwrap()[0].cancelled_at,
        Some(11)
    );
}

#[test]
fn malformed_recurring_plan_cannot_block_other_due_work() {
    let (_dir, store) = temp_store();
    let series = weekly_digest(&store);
    let invalid_bindings = weekly_digest(&store);
    let db = store.connect(false).unwrap();
    db.execute(
        "UPDATE recurring_workflows SET steps=json_set(steps,'$[0].from_previous',json(?2)) WHERE id=?1",
        params![invalid_bindings.id,json!({"message":"/missing"}).to_string()],
    ).unwrap();

    db.execute(
        "UPDATE recurring_workflows SET steps='[{}]' WHERE id=?1",
        [&series.id],
    )
    .unwrap();
    let other = store
        .create_recurring(schedule(20, Effect::Local), 60, false, 1)
        .unwrap();
    let independent = store.schedule(schedule(15, Effect::Local), 2).unwrap();
    let (due, _) = recurring::due_target(&db, 20, |_, _| Some(())).unwrap();
    assert!(store.list_recurring("digest", 1).unwrap()[0].suspended);
    let mut active = Vec::new();
    store
        .visit_active_schedules("member", "", None, None, |rule| {
            active.push(rule);
            Ok(std::ops::ControlFlow::Continue(()))
        })
        .unwrap();
    assert!(active.iter().any(|rule| rule.id == other.id));
    assert!(!active.iter().any(|rule| rule.id == series.id));
    assert_eq!(due.unwrap().id, other.id);
    assert_eq!(
        store.claim_due(20).unwrap().unwrap().job().summary.id,
        independent.id
    );
    assert!(
        db.query_row(
            "SELECT next_due IS NULL FROM recurring_schedules WHERE id=?1",
            [series.id],
            |r| r.get::<_, bool>(0)
        )
        .unwrap()
    );
}

#[test]
fn uncertain_downstream_dispatch_does_not_repeat_completed_work_or_continue() {
    let (dir, store) = temp_store();
    let mut request = workflow_request(Effect::External, false);
    request.steps.push(WorkflowStep {
        selected_accounts: None,
        target: schedule(20, Effect::Local),
        approval_required: false,
        from_previous: Default::default(),
    });
    store
        .schedule_workflow(
            request,
            VERSION,
            Cadence::Interval { every_seconds: 60 },
            None,
            None,
            1,
        )
        .unwrap();
    let first = store.claim_due(20).unwrap().unwrap();
    store.begin_external(&first, 21).unwrap();
    store.complete(&first, &json!({"ok":true}), 22).unwrap();
    let second = store.claim_due(23).unwrap().unwrap();
    store.begin_external(&second, 24).unwrap();
    drop(store);
    let store = JobStore::open(dir.path().join("host.sqlite")).unwrap();
    assert_eq!(store.recover(100000).unwrap().uncertain, 1);
    assert!(store.claim_due(100001).unwrap().is_none());
    let flows = store.list_workflows("ledger", 100).unwrap();
    assert_eq!(flows.len(), 1);
    assert_eq!(
        flows[0].steps.iter().map(|s| s.state).collect::<Vec<_>>(),
        [State::Completed, State::Uncertain, State::Cancelled]
    );
    let rule = store.list_recurring("ledger", 1).unwrap().pop().unwrap();
    assert!(rule.suspended);
    assert_eq!(
        rule.last_job.as_deref(),
        Some(second.job().summary.id.as_str())
    );
}

fn local_authored_run(store: &JobStore) -> AuthoredRun {
    authored_run_as(store, RunIdentity::App)
}

fn authored_run_as(store: &JobStore, identity: RunIdentity) -> AuthoredRun {
    let request = AuthoredStart {
        sources: Default::default(),
        target: schedule(10, Effect::Local),
        identity,
        origin_tool: None,
        key: None,
        bindings: Default::default(),
        selected_accounts: None,
    };
    store.start_authored(request, true, None).unwrap()
}

#[test]
fn checking_workflow_visibility_does_not_hold_the_jobs_writer() {
    let (_dir, store) = temp_store();
    let run = local_authored_run(&store);
    let stopped = store
        .terminate_authored("ledger", &run.id, |_| {
            let other = local_authored_run(&store);
            assert_ne!(other.id, run.id);
            true
        })
        .unwrap();
    assert_eq!(stopped.status, "terminated");
}

#[test]
fn stopping_requires_the_same_sources_that_passed_visibility() {
    let (_dir, store) = temp_store();
    let run = local_authored_run(&store);
    let result = store.terminate_authored("ledger", &run.id, |job| {
        assert!(job.sources.is_empty());
        store
            .connect(false)
            .unwrap()
            .execute(
                "UPDATE scheduled_jobs SET source_accounts=?2 WHERE id=?1",
                rusqlite::params![run.id, r#"{"github":[]}"#],
            )
            .unwrap();
        true
    });
    assert!(matches!(result, Err(JobError::Conflict)));
    assert_eq!(store.get(&run.id).unwrap().summary.state, State::Pending);
}

#[test]
fn an_external_dispatch_after_retry_selection_overrides_retry_and_stop() {
    for stopping in [false, true] {
        let (_dir, store) = temp_store();
        let run = local_authored_run(&store);
        let claim = store.claim_due(10).unwrap().unwrap();
        store.mark_dispatched(&claim, 11).unwrap();
        store.begin_authored_step(&claim, "send").unwrap();
        let retry = authored::Progress::Retry(12);
        store.mark_authored_in_flight(&claim, None, false).unwrap();
        if stopping {
            store
                .terminate_authored("ledger", &run.id, |_| true)
                .unwrap();
        }
        store.record_authored_progress(&claim, 0, &retry).unwrap();
        assert_eq!(store.get(&run.id).unwrap().summary.state, State::Uncertain);
        assert!(store.claim_due(12).unwrap().is_none());
    }
}

fn ready_to_send(store: &JobStore) -> (AuthoredRun, Claim) {
    let run = authored_run_as(
        store,
        RunIdentity::Personal {
            subject: "writer".into(),
        },
    );
    let claim = store.claim_due(10).unwrap().unwrap();
    store.mark_dispatched(&claim, 11).unwrap();
    store.begin_authored_step(&claim, "send").unwrap();
    (run, claim)
}

fn keyed_write(store: &JobStore) -> (AuthoredRun, Claim) {
    let (run, claim) = ready_to_send(store);
    store
        .mark_authored_in_flight(&claim, Some([1; 32]), false)
        .unwrap();
    (run, claim)
}

#[test]
fn keyed_delivery_stays_uncertain_if_stopped_during_backoff_or_retry() {
    for during_backoff in [true, false] {
        let (dir, store) = temp_store();
        let (run, claim) = keyed_write(&store);
        store
            .record_authored_progress(&claim, 0, &authored::Progress::Retry(20))
            .unwrap();
        drop(store);
        let store = JobStore::open(dir.path().join("host.sqlite")).unwrap();
        assert_eq!(store.recover(12).unwrap().uncertain, 0);
        assert!(store.claim_due(19).unwrap().is_none());
        if during_backoff {
            store
                .terminate_authored("ledger", &run.id, |_| true)
                .unwrap();
        } else {
            let retry = store.claim_due(20).unwrap().unwrap();
            let saved = JobStore::authored_state_on(&store.connect(false).unwrap(), &retry)
                .unwrap()
                .unwrap();
            assert_eq!(saved.attempts, 1);
            assert_eq!(saved.pending_write.as_deref(), Some("send"));
            store.mark_dispatched(&retry, 21).unwrap();
            assert!(matches!(
                store.mark_authored_in_flight(&retry, Some([2; 32]), true),
                Err(JobError::Conflict)
            ));
            store
                .mark_authored_in_flight(&retry, Some([1; 32]), true)
                .unwrap();
            let stop = store
                .terminate_authored("ledger", &run.id, |_| true)
                .unwrap();
            assert_eq!(stop.status, "terminating");
            store
                .record_authored_progress(&retry, 0, &authored::Progress::Retry(30))
                .unwrap();
        }
        let status = store.authored_run("ledger", &run.id, |_| true).unwrap();
        assert_eq!(status.status, "uncertain");
        assert_eq!(store.get(&run.id).unwrap().summary.state, State::Uncertain);
        assert!(store.claim_due(30).unwrap().is_none());
    }
}

#[test]
fn retiring_an_app_or_revoking_a_member_preserves_an_unanswered_send() {
    let retire = |store: &JobStore| store.stop_retired_app("ledger", 13);
    let revoke = |store: &JobStore| {
        store.stop_revoked_work(
            Some(crate::access::users::Revocations {
                subjects: r#"["writer"]"#.into(),
                accounts: "[]".into(),
            }),
            13,
        )
    };
    for cancel in [retire, revoke] {
        use authored::Progress;
        for outcome in [
            Progress::Retry(20),
            Progress::Fail("external step"),
            Progress::Checkpoint {
                due: 20,
                receipt: authored::step_receipt("send", "external", json!("fallback")),
                sources: Default::default(),
                mutation_key: None,
            },
        ] {
            let (_dir, store) = temp_store();
            let (run, claim) = ready_to_send(&store);
            cancel(&store).unwrap();
            assert!(matches!(
                store.check_authored_claim(&claim, authored::InvocationPhase::BeforeDispatch),
                Err(JobError::Conflict)
            ));
            assert!(matches!(
                store.mark_mutation_in_flight(&claim),
                Err(JobError::Conflict)
            ));
            assert!(matches!(
                store.mark_authored_in_flight(&claim, Some([1; 32]), false),
                Err(JobError::Conflict)
            ));
            store.record_authored_progress(&claim, 0, &outcome).unwrap();
            assert_eq!(store.get(&run.id).unwrap().summary.state, State::Cancelled);
            let saved = JobStore::authored_state_on(&store.connect(false).unwrap(), &claim)
                .unwrap()
                .unwrap();
            assert!(saved.history.is_empty());
            assert!(store.claim_due(20).unwrap().is_none());
        }

        for in_flight in [false, true] {
            let (_dir, store) = temp_store();
            let (run, claim) = keyed_write(&store);
            if in_flight {
                cancel(&store).unwrap();
            }
            store
                .record_authored_progress(&claim, 0, &authored::Progress::Retry(20))
                .unwrap();
            if !in_flight {
                cancel(&store).unwrap();
            }
            assert_eq!(store.get(&run.id).unwrap().summary.state, State::Uncertain);
            assert!(store.claim_due(20).unwrap().is_none());
        }
    }
}

#[test]
fn interrupted_keyed_delivery_cannot_bypass_the_retry_limit() {
    let (dir, store) = temp_store();
    let (run, _claim) = keyed_write(&store);
    drop(store);
    let store = JobStore::open(dir.path().join("host.sqlite")).unwrap();
    assert_eq!(store.recover(12).unwrap().uncertain, 1);
    assert_eq!(store.get(&run.id).unwrap().summary.state, State::Uncertain);
    assert!(store.claim_due(13).unwrap().is_none());
}

#[test]
fn workflow_deadlines_and_app_retries_keep_independent_limits_after_restart() {
    use authored::{Deferral, Progress};
    let (dir, store) = temp_store();
    let run = local_authored_run(&store);
    let advance = |store: &JobStore, progress: Progress, attempts| {
        let due = store.next_due().unwrap().unwrap();
        let claim = store.claim_due(due).unwrap().unwrap();
        let db = store.connect(false).unwrap();
        let state = JobStore::authored_state_on(&db, &claim).unwrap().unwrap();
        assert_eq!(state.attempts, attempts);
        store.mark_dispatched(&claim, due).unwrap();
        store
            .record_authored_progress(&claim, state.history.len(), &progress)
            .unwrap();
    };
    advance(&store, Progress::Retry(11), 0);
    for _ in 0..3 {
        advance(&store, Progress::Defer(Deferral::Busy), 1);
        advance(&store, Progress::Defer(Deferral::ReplayDeadline), 1);
    }
    advance(
        &store,
        Progress::Checkpoint {
            due: 12,
            receipt: json!({"step":{"name":"preview","kind":"query"},"output":"ok"}),
            sources: Default::default(),
            mutation_key: None,
        },
        1,
    );
    for _ in 0..3 {
        advance(&store, Progress::Defer(Deferral::ReplayDeadline), 0);
    }
    drop(store);
    let store = JobStore::open(dir.path().join("host.sqlite")).unwrap();
    store.recover(now_millis()).unwrap();
    advance(&store, Progress::Defer(Deferral::ReplayDeadline), 0);
    assert_eq!(store.get(&run.id).unwrap().summary.state, State::Failed);
    assert_eq!(store.next_due().unwrap(), None);
}

#[test]
fn stopped_query_does_not_require_a_mutation_receipt_after_restart() {
    let (dir, store) = temp_store();
    let run = local_authored_run(&store);
    let claim = store.claim_due(10).unwrap().unwrap();
    store.mark_dispatched(&claim, 11).unwrap();
    store.begin_authored_step(&claim, "preview").unwrap();
    store
        .terminate_authored("ledger", &run.id, |_| true)
        .unwrap();
    drop(store);
    let store = JobStore::open(dir.path().join("host.sqlite")).unwrap();
    store.recover(12).unwrap();
    let db = store.connect(false).unwrap();
    let claim = store.claim_due(13).unwrap().unwrap();
    let state = JobStore::authored_state_on(&db, &claim).unwrap().unwrap();
    assert!(state.stopped);
    assert_eq!(state.pending_mutation, None);
}

#[test]
fn mutation_dispatch_yields_to_a_busy_queue_and_rejects_an_expired_claim() {
    let (_dir, store) = temp_store();
    let run = local_authored_run(&store);
    let claim = store.claim_due(10).unwrap().unwrap();
    store.mark_dispatched(&claim, 11).unwrap();
    store.begin_authored_step(&claim, "save").unwrap();
    let writer = store.connect(false).unwrap();
    writer.execute_batch("BEGIN IMMEDIATE").unwrap();
    let start = Instant::now();
    assert!(matches!(
        store.mark_mutation_in_flight(&claim),
        Err(JobError::Sql(error)) if error.sqlite_error_code() == Some(rusqlite::ErrorCode::DatabaseBusy)
    ));
    assert!(start.elapsed() < Duration::from_secs(1));
    assert!(matches!(
        store.mark_authored_in_flight(&claim, Some([1;32]), false),
        Err(JobError::Sql(error)) if error.sqlite_error_code() == Some(rusqlite::ErrorCode::DatabaseBusy)
    ));
    assert!(start.elapsed() < Duration::from_secs(1));
    writer.execute_batch("ROLLBACK").unwrap();
    store.recover(12).unwrap();
    let current = store.claim_due(13).unwrap().unwrap();
    store.mark_dispatched(&current, 14).unwrap();
    assert!(matches!(
        store.mark_mutation_in_flight(&claim),
        Err(JobError::Conflict)
    ));
    store
        .terminate_authored("ledger", &run.id, |_| true)
        .unwrap();
    assert!(matches!(
        store.mark_mutation_in_flight(&current),
        Err(JobError::Conflict)
    ));
}

#[test]
fn stopped_receipt_recovery_survives_repeated_claims_and_restarts() {
    let (dir, store) = temp_store();
    let run = local_authored_run(&store);
    let claim = store.claim_due(10).unwrap().unwrap();
    store.mark_dispatched(&claim, 11).unwrap();
    store.begin_authored_step(&claim, "save").unwrap();
    store.mark_mutation_in_flight(&claim).unwrap();
    assert_eq!(store.recover(12).unwrap().queued, 1);
    let stopped = store
        .terminate_authored("ledger", &run.id, |_| true)
        .unwrap();
    assert_eq!(stopped.status, "terminating");
    let interrupted = store.claim_due(13).unwrap().unwrap();
    drop(store);
    let store = JobStore::open(dir.path().join("host.sqlite")).unwrap();
    assert_eq!(store.recover(14).unwrap().queued, 1);
    assert!(matches!(
        store.mark_dispatched(&interrupted, 15),
        Err(JobError::Conflict)
    ));
    let resumed = store.claim_due(16).unwrap().unwrap();
    store.mark_dispatched(&resumed, 17).unwrap();
    for phase in [
        authored::InvocationPhase::Running,
        authored::InvocationPhase::SettlingWrite,
    ] {
        assert!(matches!(
            store.check_authored_claim(&resumed, phase),
            Err(JobError::Conflict)
        ));
    }
    assert!(matches!(
        store.begin_authored_step(&resumed, "copy"),
        Err(JobError::Conflict)
    ));
    let sibling = store.schedule(schedule(18, Effect::Local), 17).unwrap();
    let deferred = authored::Progress::Defer(authored::Deferral::Receipt);
    store
        .record_authored_progress(&resumed, 0, &deferred)
        .unwrap();
    let waiting = store.get(&run.id).unwrap();
    assert_eq!(waiting.summary.dispatched_at, Some(11));
    assert!(store.claim_due(18).unwrap().is_none());
    let resumed = store.claim_due(waiting.summary.due_at).unwrap().unwrap();
    assert_eq!(resumed.job().summary.id, run.id);
    store
        .mark_dispatched(&resumed, waiting.summary.due_at)
        .unwrap();
    let progress = authored::Progress::Checkpoint {
        due: waiting.summary.due_at,
        receipt: json!({"step":{"name":"save","kind":"mutation"},"output":"saved"}),
        sources: Default::default(),
        mutation_key: Some("save".into()),
    };
    store
        .record_authored_progress(&resumed, 0, &progress)
        .unwrap();
    assert_eq!(store.get(&run.id).unwrap().summary.state, State::Cancelled);
    assert_eq!(
        store
            .authored_run("ledger", &run.id, |_| true)
            .unwrap()
            .status,
        "terminated"
    );
    let next = store.claim_due(waiting.summary.due_at).unwrap().unwrap();
    assert_eq!(next.job().summary.id, sibling.id);
    assert_eq!(store.next_due().unwrap(), None);
}

#[test]
fn stopping_an_authored_workflow_waits_for_the_provider_outcome() {
    let receipt = authored::step_receipt("send", "external", json!({"status":201}));
    let acknowledged = authored::Progress::Checkpoint {
        due: 12,
        receipt: receipt.clone(),
        sources: Default::default(),
        mutation_key: None,
    };
    for (progress, expected, history) in [
        (Some(acknowledged), "terminated", vec![receipt]),
        (Some(authored::Progress::Uncertain), "uncertain", vec![]),
        (None, "uncertain", vec![]),
    ] {
        let (_dir, store) = temp_store();
        let run = local_authored_run(&store);
        let claim = store.claim_due(10).unwrap().unwrap();
        store.mark_dispatched(&claim, 11).unwrap();
        store.begin_authored_step(&claim, "send").unwrap();
        store.mark_authored_in_flight(&claim, None, false).unwrap();
        let stopped = store
            .terminate_authored("ledger", &run.id, |_| true)
            .unwrap();
        assert_eq!(stopped.status, "terminating");
        assert!(matches!(
            store.check_authored_claim(&claim, authored::InvocationPhase::Running),
            Err(JobError::Conflict)
        ));
        store
            .check_authored_claim(&claim, authored::InvocationPhase::SettlingWrite)
            .unwrap();
        if let Some(progress) = progress {
            store
                .record_authored_progress(&claim, 0, &progress)
                .unwrap();
        } else {
            assert_eq!(store.recover(12).unwrap().uncertain, 1);
        }
        let status = store.authored_run("ledger", &run.id, |_| true).unwrap();
        assert_eq!(status.status, expected);
        assert_eq!(status.step.as_deref(), Some("send"));
        let saved = JobStore::authored_state_on(&store.connect(false).unwrap(), &claim)
            .unwrap()
            .unwrap();
        assert_eq!(saved.history, history);
        if expected == "terminated" {
            assert!(
                status
                    .error
                    .as_deref()
                    .is_some_and(|text| text.contains("Check the destination"))
            );
        }
        assert!(store.claim_due(12).unwrap().is_none());
    }
}

#[test]
fn mutation_budget_matches_exact_checkpoint_size_and_depth() {
    use authored::{CheckpointBudget, step_receipt};
    let name = "Review \"a\" — 週";
    let mut output = json!({"row": "A \n\"title\""});
    let receipt = |value| step_receipt(name, "mutation", value);
    let len = payload(&receipt(output.clone())).unwrap().len();
    let budget = |available| CheckpointBudget::for_step(available, name, "mutation");
    assert!(budget(len).unwrap().permits(&output));
    assert!(!budget(len - 1).unwrap().permits(&output));
    let smallest = payload(&receipt(json!(0))).unwrap().len();
    assert!(budget(smallest - 1).is_none());
    assert!(budget(smallest).unwrap().permits(&json!(0)));
    assert!(!budget(smallest).unwrap().permits(&json!(10)));
    let limit = budget(MAX_PAYLOAD_BYTES).unwrap();
    for _ in 0..=MAX_PAYLOAD_DEPTH {
        assert_eq!(
            limit.permits(&output),
            payload(&receipt(output.clone())).is_ok()
        );
        output = Value::Array(vec![output]);
    }
    assert!(!limit.permits(&output));
}

async fn authored_fixture(
    profile: &Path,
) -> (
    JobStore,
    crate::apps::runtime::AppRuntime,
    Arc<crate::access::Accounts>,
    crate::access::Principal,
) {
    use crate::{
        access::Accounts,
        apps::{AppStore, SourceFile, runtime::AppRuntime},
    };

    let store = JobStore::open(profile.join("jobs.sqlite")).unwrap();
    let assets = env::var_os("RUNTAP_TEST_ASSETS").unwrap();
    let apps = AppStore::open(profile).unwrap();
    let accounts = Arc::new(Accounts::open(profile).unwrap());
    let owner = crate::access::users::fixture_principal(profile, "owner");
    apps.create("ledger").unwrap();
    accounts.register_app("ledger", &owner).unwrap();
    let runtime = AppRuntime::open(Path::new(&assets), apps.clone(), accounts.clone()).unwrap();
    let source = SourceFile {
        path: "app.ts".into(),
        bytes: include_str!("../../tests/fixtures/authored-workflow.ts")
            .replace(
                r#""requires approval", "restricted", input)"#,
                r#""requires approval", "restricted", input, { timeout: "1 second" })"#,
            )
            .into_bytes(),
    };
    let revision = apps.save_source("ledger", &[source]).unwrap();
    runtime
        .deploy_new("ledger", &revision, &owner)
        .await
        .unwrap();
    (store, runtime, accounts, owner)
}

async fn execute_authored(store: &JobStore, runtime: &crate::apps::runtime::AppRuntime) {
    let due = store.next_due().unwrap().unwrap();
    let mut db = store.connect(false).unwrap();
    let Some(ClaimedJob::Authored(claim, spec)) =
        JobStore::claim_due_on(&mut db, due, |_| Ok(())).unwrap()
    else {
        panic!("expected workflow to be due");
    };
    let (_stop, signal) = tokio::sync::watch::channel(false);
    authored_execution::execute(store.clone(), runtime.clone(), claim, spec, signal)
        .await
        .unwrap();
}

#[tokio::test]
#[ignore = "Requires pinned Linux or macOS runner assets in RUNTAP_TEST_ASSETS"]
async fn approval_changes_during_runner_admission_distinguish_tokens_from_accounts() {
    use crate::{
        access::{AccountError, Caller, Slot, SlotScope},
        apps::runtime::{InvocationError, StepAccess},
    };
    for (reviewed, replace_account) in [(true, false), (true, true), (false, false), (false, true)]
    {
        let dir = tempfile::tempdir().unwrap();
        let (store, runtime, accounts, owner) = authored_fixture(dir.path()).await;
        let runtime = runtime.with_activity(crate::activity::Activity::open(dir.path()).unwrap());
        accounts
            .unlock(crate::access::VaultKey::new(zeroize::Zeroizing::new(
                [2; 32],
            )))
            .unwrap();
        let slot = Slot {
            name: "reporter",
            oauth_origin: None,
            provider: "https://reporter.example.test",
            scope: SlotScope::Personal,
            many: false,
        };
        let link = |secret| {
            let account = accounts
                .create_account(&owner, slot.provider, "Work", secret)
                .unwrap();
            accounts
                .link("ledger", &owner, &slot, Some(&account.id))
                .unwrap();
            account.id
        };
        let id = link(b"fixture");
        let input = json!({"text":"test"});
        let (workflow, step) = if reviewed {
            ("gated", "requires approval")
        } else {
            ("quick", "save")
        };
        let request = AuthoredStartInput {
            workflow: workflow.into(),
            input: input.clone(),
            key: None,
        };
        let run = runtime
            .begin_authored_run(&store, &owner, "ledger", false, request)
            .unwrap();
        let tool = if reviewed {
            execute_authored(&store, &runtime).await;
            let review = store
                .authored_run("ledger", &run.id, |_| true)
                .unwrap()
                .review
                .unwrap();
            let approval = accounts
                .workflow_approval_key("ledger", Caller::User(&owner), &slot, &id)
                .unwrap();
            let bindings = ApprovalBindings::from([("reporter".into(), approval)]);
            store
                .approve_reviewed("ledger", &review.id, &input, &bindings)
                .unwrap();
            review.tool
        } else {
            "record".into()
        };
        let claim = store.claim_due(now_millis()).unwrap().unwrap();
        let spec = JobStore::authored_state_on(&store.connect(false).unwrap(), &claim)
            .unwrap()
            .unwrap();
        store.mark_dispatched(&claim, now_millis()).unwrap();
        store.begin_authored_step(&claim, step).unwrap();
        let execution = runtime.authored_execution(store, claim, &spec).unwrap();
        let caller = execution.authorize().unwrap();
        let runner = runtime.isolated_runner();
        let occupied = [runner.admit().await.unwrap(), runner.admit().await.unwrap()];
        let mut pending = Box::pin(
            execution.tool(
                caller,
                tool,
                input,
                StepAccess::Mutation(
                    authored::CheckpointBudget::for_step(spec.remaining_bytes, step, "mutation")
                        .unwrap(),
                ),
                "test".into(),
                Duration::from_secs(1),
            ),
        );
        assert!(futures::poll!(&mut pending).is_pending());
        if replace_account {
            link(b"other");
        } else {
            accounts.reconnect(&owner, &id, b"replacement").unwrap();
        }
        drop(occupied);
        let result = pending.await;
        let activity = Connection::open(dir.path().join("activity.sqlite")).unwrap();
        let attempts: i64 = activity
            .query_row("SELECT count(*) FROM tool_runs", [], |row| row.get(0))
            .unwrap();
        let db = Connection::open(dir.path().join("apps/ledger.sqlite3")).unwrap();
        let rows: i64 = db
            .query_row("SELECT count(*) FROM records", [], |row| row.get(0))
            .unwrap();
        if !reviewed && !replace_account {
            assert_eq!(result.unwrap().value, json!({"text":"test"}));
            assert_eq!((attempts, rows), (1, 1));
        } else {
            assert_eq!((attempts, rows), (0, 0));
            if replace_account {
                assert!(matches!(
                    result,
                    Err(InvocationError::Account(AccountError::StaleApproval))
                ));
            } else {
                assert!(matches!(result, Err(InvocationError::ApprovalRequired)));
            }
        }
    }
}

#[tokio::test]
#[ignore = "Requires pinned Linux or macOS runner assets in RUNTAP_TEST_ASSETS"]
async fn busy_claim_read_defers_without_misreporting_an_unavailable_build() {
    use authored::{Deferral, Progress};
    let dir = tempfile::tempdir().unwrap();
    let (store, runtime, _, owner) = authored_fixture(dir.path()).await;
    let input = AuthoredStartInput {
        workflow: "quick".into(),
        input: json!({"text":"once"}),
        key: None,
    };
    let run = runtime
        .begin_authored_run(&store, &owner, "ledger", false, input)
        .unwrap();
    let claim = store.claim_due(now_millis()).unwrap().unwrap();
    let spec = JobStore::authored_state_on(&store.connect(false).unwrap(), &claim)
        .unwrap()
        .unwrap();
    store.mark_dispatched(&claim, now_millis()).unwrap();
    let hold = Connection::open(dir.path().join("jobs.sqlite")).unwrap();
    hold.execute_batch("PRAGMA locking_mode=EXCLUSIVE; BEGIN EXCLUSIVE")
        .unwrap();
    let progress = authored_execution::advance(&store, &runtime, &claim, &spec).await;
    drop(hold);
    if let Progress::Fail(reason) = progress {
        panic!("transient jobs lock reported as {reason}");
    }
    assert!(matches!(progress, Progress::Defer(Deferral::Busy)));
    store
        .record_authored_progress(&claim, 0, &progress)
        .unwrap();
    assert_eq!(store.get(&run.id).unwrap().summary.state, State::Pending);
    let deferred = store.authored_run("ledger", &run.id, |_| true).unwrap();
    assert_eq!(deferred.status, "queued");
    assert_eq!(deferred.step, None);
    execute_authored(&store, &runtime).await;
    execute_authored(&store, &runtime).await;
    let done = store.authored_run("ledger", &run.id, |_| true).unwrap();
    assert_eq!(done.status, "complete");
    assert_eq!(done.output, Some(json!({"text":"once"})));
    let db = Connection::open(dir.path().join("apps/ledger.sqlite3")).unwrap();
    assert_eq!(
        db.query_row("SELECT count(*) FROM records", [], |row| row
            .get::<_, i64>(0))
            .unwrap(),
        1
    );
}

#[tokio::test]
#[ignore = "Requires pinned Linux or macOS runner assets in RUNTAP_TEST_ASSETS"]
async fn busy_app_does_not_fail_a_delayed_mutation() {
    let dir = tempfile::tempdir().unwrap();
    let (store, runtime, _, owner) = authored_fixture(dir.path()).await;
    let input = AuthoredStartInput {
        workflow: "delayed".into(),
        input: json!({"text":"once"}),
        key: None,
    };
    let run = runtime
        .begin_authored_run(&store, &owner, "ledger", false, input)
        .unwrap();
    let read = || store.authored_run("ledger", &run.id, |_| true).unwrap();
    execute_authored(&store, &runtime).await;
    assert_eq!(read().status, "waiting");
    let app = dir.path().join("apps/ledger.sqlite3");
    for (lock, step) in [
        ("PRAGMA locking_mode=EXCLUSIVE; BEGIN EXCLUSIVE", "wait"),
        ("BEGIN IMMEDIATE", "save"),
    ] {
        let hold = Connection::open(&app).unwrap();
        hold.execute_batch(lock).unwrap();
        execute_authored(&store, &runtime).await;
        drop(hold);
        let deferred = read();
        assert_eq!(deferred.step.as_deref(), Some(step));
        assert_eq!(deferred.error, None);
        assert_eq!(store.get(&run.id).unwrap().summary.state, State::Pending);
    }
    execute_authored(&store, &runtime).await;
    execute_authored(&store, &runtime).await;
    let done = read();
    assert_eq!(done.status, "complete");
    assert_eq!(done.output, Some(json!({"text":"once"})));
    let data = Connection::open(app).unwrap();
    assert_eq!(
        data.query_row("SELECT count(*) FROM records", [], |row| row
            .get::<_, i64>(0))
            .unwrap(),
        1
    );
}

#[tokio::test]
#[ignore = "Requires pinned Linux or macOS runner assets in RUNTAP_TEST_ASSETS"]
async fn saturated_runner_delays_final_workflow_replay_without_repeating_the_write() {
    use crate::runner::RunnerError;
    let dir = tempfile::tempdir().unwrap();
    let (store, runtime, _, owner) = authored_fixture(dir.path()).await;
    let input = AuthoredStartInput {
        workflow: "quick".into(),
        input: json!({"text":"once"}),
        key: None,
    };
    let run = runtime
        .begin_authored_run(&store, &owner, "ledger", false, input)
        .unwrap();
    let execute = async |store: &JobStore| execute_authored(store, &runtime).await;
    execute(&store).await;
    assert_eq!(
        store
            .authored_run("ledger", &run.id, |_| true)
            .unwrap()
            .step
            .as_deref(),
        Some("save")
    );
    let runner = runtime.isolated_runner();
    let saturate = || Box::pin(futures::future::join_all((0..8).map(|_| runner.admit())));
    let mut occupied = saturate();
    assert!(futures::poll!(&mut occupied).is_pending());
    assert!(matches!(runner.admit().await, Err(RunnerError::Busy)));
    for _ in 0..4 {
        execute(&store).await;
        assert_eq!(store.get(&run.id).unwrap().summary.state, State::Pending);
        let deferred = store.authored_run("ledger", &run.id, |_| true).unwrap();
        assert_eq!(deferred.status, "queued");
        assert_eq!(deferred.step.as_deref(), Some("save"));
    }
    drop(occupied);
    drop(store);
    let store = JobStore::open(dir.path().join("jobs.sqlite")).unwrap();
    store.recover(now_millis()).unwrap();
    execute(&store).await;
    let done = store.authored_run("ledger", &run.id, |_| true).unwrap();
    assert_eq!(done.status, "complete");
    assert_eq!(done.output, Some(json!({"text":"once"})));
    let db = Connection::open(dir.path().join("apps/ledger.sqlite3")).unwrap();
    assert_eq!(
        db.query_row("SELECT count(*) FROM records", [], |row| row
            .get::<_, i64>(0))
            .unwrap(),
        1
    );

    let input = AuthoredStartInput {
        workflow: "gated".into(),
        input: json!({"text":"approved"}),
        key: None,
    };
    let gated = runtime
        .begin_authored_run(&store, &owner, "ledger", false, input)
        .unwrap();
    execute(&store).await;
    let review = store
        .authored_run("ledger", &gated.id, |_| true)
        .unwrap()
        .review
        .unwrap();
    store.approve("ledger", &review.id).unwrap();
    db.execute_batch("ALTER TABLE __runtap_job_receipts RENAME COLUMN result TO unavailable")
        .unwrap();
    execute(&store).await;
    let deferred = store.get(&gated.id).unwrap();
    let due = deferred.summary.due_at;
    let interrupted = store.claim_due(due).unwrap().unwrap();
    store.mark_dispatched(&interrupted, due).unwrap();
    store.recover(due).unwrap();
    execute(&store).await;
    let resumed = store.get(&gated.id).unwrap();
    assert_eq!(resumed.summary.dispatched_at, None);
    assert!(resumed.approved());
    db.execute_batch("ALTER TABLE __runtap_job_receipts RENAME COLUMN unavailable TO result")
        .unwrap();
    let mut occupied = saturate();
    assert!(futures::poll!(&mut occupied).is_pending());
    assert!(matches!(runner.admit().await, Err(RunnerError::Busy)));
    execute(&store).await;
    let blocked = store.get(&gated.id).unwrap();
    assert_eq!(
        (
            deferred.summary.dispatched_at,
            blocked.summary.state,
            blocked.approved()
        ),
        (None, State::Pending, true)
    );
    drop(occupied);
    let active = [runner.admit().await.unwrap(), runner.admit().await.unwrap()];
    execute(&store).await;
    let waiting = store.get(&gated.id).unwrap();
    assert_eq!(
        (waiting.summary.state, waiting.approved()),
        (State::Pending, true)
    );
    drop(active);
    execute(&store).await;
    execute(&store).await;
    assert_eq!(
        store.get(&gated.id).unwrap().result,
        Some(json!({"text":"approved"}))
    );
    assert_eq!(
        db.query_row(
            "SELECT count(*) FROM records WHERE text='approved'",
            [],
            |row| row.get::<_, i64>(0)
        )
        .unwrap(),
        1
    );
}

#[tokio::test]
#[ignore = "Requires pinned Linux or macOS runner assets in RUNTAP_TEST_ASSETS"]
async fn token_rotation_while_child_start_waits_for_storage_requires_fresh_review() {
    use crate::{
        access::{Accounts, Caller, Slot, SlotScope, VaultKey},
        apps::{AppStore, runtime::AppRuntime},
    };
    let dir = tempfile::tempdir().unwrap();
    let profile = dir.path();
    let (store, runtime, accounts, owner) = authored_fixture(profile).await;
    let runtime = runtime.with_jobs(Some(store.clone()));
    let key = || VaultKey::new(zeroize::Zeroizing::new([2; 32]));
    accounts.unlock(key()).unwrap();
    let slot = Slot {
        name: "reporter",
        oauth_origin: None,
        provider: "https://reporter.example.test",
        scope: SlotScope::Personal,
        many: false,
    };
    let work = accounts
        .create_account(&owner, slot.provider, "Work", b"fixture")
        .unwrap();
    accounts
        .link("ledger", &owner, &slot, Some(&work.id))
        .unwrap();
    let input = json!({"text":"once"});
    let request = AuthoredStartInput {
        workflow: "delegate".into(),
        input: input.clone(),
        key: None,
    };
    let run = runtime
        .begin_authored_run(&store, &owner, "ledger", false, request)
        .unwrap();
    let read = |store: &JobStore| store.authored_run("ledger", &run.id, |_| true).unwrap();
    let approve = |store: &JobStore, accounts: &Accounts, id: &str| {
        let credential = accounts
            .workflow_approval_key("ledger", Caller::User(&owner), &slot, &work.id)
            .unwrap();
        let bindings = ApprovalBindings::from([("reporter".into(), credential)]);
        store.approve_reviewed("ledger", id, &input, &bindings)
    };
    let effects = |store: &JobStore| {
        let db = Connection::open(profile.join("apps/ledger.sqlite3")).unwrap();
        let rows: i64 = db
            .query_row("SELECT count(*) FROM records", [], |row| row.get(0))
            .unwrap();
        let jobs = store.list(Some("ledger"), 10).unwrap();
        let children = jobs.iter().filter(|job| job.tool == "later").count();
        (rows, children)
    };
    execute_authored(&store, &runtime).await;
    let first = read(&store).review.unwrap();
    approve(&store, &accounts, &first.id).unwrap();
    {
        let writer = Connection::open(profile.join("apps/ledger.sqlite3")).unwrap();
        writer.execute_batch("BEGIN IMMEDIATE").unwrap();
        let attempt = execute_authored(&store, &runtime);
        tokio::pin!(attempt);
        tokio::select! {
            _ = runtime.child_start_requested.notified() => {}
            _ = &mut attempt => panic!("the child must wait for the app transaction"),
        }
        accounts
            .reconnect(&owner, &work.id, b"replacement")
            .unwrap();
        writer.execute_batch("ROLLBACK").unwrap();
        attempt.await;
    }
    assert_eq!(effects(&store), (0, 0));
    assert_eq!(store.get(&run.id).unwrap().summary.state, State::Pending);
    drop((runtime, store, accounts));

    let store = JobStore::open(profile.join("jobs.sqlite")).unwrap();
    store.recover(now_millis()).unwrap();
    let accounts = Arc::new(Accounts::open(profile).unwrap());
    accounts.unlock(key()).unwrap();
    let assets = env::var_os("RUNTAP_TEST_ASSETS").unwrap();
    let runtime = AppRuntime::open(
        Path::new(&assets),
        AppStore::open(profile).unwrap(),
        accounts.clone(),
    )
    .unwrap()
    .with_jobs(Some(store.clone()));
    execute_authored(&store, &runtime).await;
    let renewed = read(&store).review.unwrap();
    assert_ne!(renewed.id, first.id);
    assert_eq!(effects(&store), (0, 0));
    assert!(matches!(
        approve(&store, &accounts, &first.id),
        Err(JobError::Conflict)
    ));
    approve(&store, &accounts, &renewed.id).unwrap();
    for _ in 0..3 {
        if read(&store).status == "complete" {
            break;
        }
        execute_authored(&store, &runtime).await;
    }
    assert_eq!(read(&store).output, Some(input));
    assert_eq!(effects(&store), (1, 1));
}

#[tokio::test]
#[ignore = "Requires pinned Linux or macOS runner assets in RUNTAP_TEST_ASSETS"]
async fn saturated_runner_does_not_reserve_receipts_for_an_interrupted_approval() {
    use crate::runner::RunnerError;
    let dir = tempfile::tempdir().unwrap();
    let (store, runtime, _, owner) = authored_fixture(dir.path()).await;
    let request = AuthoredStartInput {
        workflow: "gated".into(),
        input: json!({"text":"once"}),
        key: None,
    };
    let run = runtime
        .begin_authored_run(&store, &owner, "ledger", false, request)
        .unwrap();
    execute_authored(&store, &runtime).await;
    let review = store
        .authored_run("ledger", &run.id, |_| true)
        .unwrap()
        .review
        .unwrap();
    store.approve("ledger", &review.id).unwrap();
    {
        let runner = runtime.isolated_runner();
        let mut occupied = Box::pin(futures::future::join_all((0..7).map(|_| runner.admit())));
        assert!(futures::poll!(&mut occupied).is_pending());
        let queued = async {
            loop {
                if let std::task::Poll::Ready(result) = futures::poll!(Box::pin(runner.admit())) {
                    assert!(matches!(result, Err(RunnerError::Busy)));
                    break;
                }
                tokio::task::yield_now().await;
            }
        };
        tokio::select! {
            _ = queued => {}
            _ = execute_authored(&store, &runtime) => panic!("the mutation must wait for admission"),
        }
    }
    drop(store);
    let store = JobStore::open(dir.path().join("jobs.sqlite")).unwrap();
    assert_eq!(store.recover(now_millis()).unwrap().queued, 1);
    let sibling = store.schedule(schedule(1, Effect::Local), 1).unwrap();
    let recovered = store.get(&run.id).unwrap();
    let eligible = store.claim_due(now_millis()).unwrap().unwrap();
    assert_eq!(
        (recovered.summary.dispatched_at, &eligible.job().summary.id),
        (None, &sibling.id)
    );
    store.cancel(&sibling.id, now_millis()).unwrap();
    let db = Connection::open(dir.path().join("apps/ledger.sqlite3")).unwrap();
    db.execute_batch("ALTER TABLE __runtap_job_receipts RENAME COLUMN result TO unavailable")
        .unwrap();
    execute_authored(&store, &runtime).await;
    let deferred = store.get(&run.id).unwrap();
    assert!(deferred.approved());
    assert_eq!(deferred.summary.state, State::Pending);
    let now = now_millis();
    let sibling = store.schedule(schedule(now, Effect::Local), now).unwrap();
    let eligible = store.claim_due(now).unwrap();
    assert_eq!(
        (
            deferred.summary.dispatched_at,
            eligible.map(|claim| claim.job().summary.id.clone())
        ),
        (None, Some(sibling.id.clone()))
    );
    store.cancel(&sibling.id, now).unwrap();
    db.execute_batch("ALTER TABLE __runtap_job_receipts RENAME COLUMN unavailable TO result")
        .unwrap();
    let jobs = store.connect(false).unwrap();
    for update in [
        "dispatch ON authored_workflow_runs WHEN NEW.dispatch='mutation'",
        "current_step ON authored_workflow_runs",
    ] {
        jobs.execute_batch(&format!(
            "CREATE TRIGGER stall_dispatch BEFORE UPDATE OF {update}
             BEGIN SELECT RAISE(ABORT,'storage unavailable'); END;"
        ))
        .unwrap();
        execute_authored(&store, &runtime).await;
        let stalled = store.get(&run.id).unwrap();
        assert_eq!(
            (
                stalled.summary.state,
                stalled.approved(),
                stalled.summary.dispatched_at
            ),
            (State::Pending, true, None)
        );
        jobs.execute_batch("DROP TRIGGER stall_dispatch").unwrap();
    }
    execute_authored(&store, &runtime).await;
    execute_authored(&store, &runtime).await;
    assert_eq!(
        store.get(&run.id).unwrap().result,
        Some(json!({"text":"once"}))
    );
    assert_eq!(
        db.query_row("SELECT count(*) FROM records", [], |row| row
            .get::<_, i64>(0))
            .unwrap(),
        1
    );
}

#[tokio::test]
#[ignore = "Requires pinned Linux or macOS runner assets in RUNTAP_TEST_ASSETS"]
async fn workflow_commit_reads_links_while_account_storage_has_a_writer() {
    let dir = tempfile::tempdir().unwrap();
    let profile = dir.path();
    let (store, runtime, _, owner) = authored_fixture(profile).await;
    let request = AuthoredStartInput {
        workflow: "quick".into(),
        input: json!({"text":"test"}),
        key: None,
    };
    let run = runtime
        .begin_authored_run(&store, &owner, "ledger", false, request)
        .unwrap();
    let data = Connection::open(profile.join("apps/ledger.sqlite3")).unwrap();
    let accounts = Connection::open(profile.join("host.sqlite")).unwrap();
    accounts.execute_batch("BEGIN IMMEDIATE").unwrap();
    execute_authored(&store, &runtime).await;
    accounts.execute_batch("ROLLBACK").unwrap();
    assert_eq!(store.get(&run.id).unwrap().summary.state, State::Pending);
    assert_eq!(
        data.query_row("SELECT count(*) FROM records", [], |row| row
            .get::<_, i64>(0))
            .unwrap(),
        0
    );
    let jobs = store.connect(false).unwrap();
    let dispatched = async {
        while !jobs
            .query_row(
                "SELECT dispatch IS 'mutation' FROM authored_workflow_runs WHERE job=?1",
                [&run.id],
                |r| r.get::<_, bool>(0),
            )
            .unwrap()
        {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    };
    data.execute_batch("BEGIN IMMEDIATE").unwrap();
    let attempt = execute_authored(&store, &runtime);
    tokio::pin!(attempt);
    tokio::select! {
        _ = dispatched => {}
        _ = &mut attempt => panic!("the mutation must wait for app storage"),
    }
    accounts.execute_batch("BEGIN IMMEDIATE").unwrap();
    data.execute_batch("ROLLBACK").unwrap();
    attempt.await;
    accounts.execute_batch("ROLLBACK").unwrap();
    let rows = data
        .query_row("SELECT count(*) FROM records", [], |row| {
            row.get::<_, i64>(0)
        })
        .unwrap();
    assert_eq!(
        (store.get(&run.id).unwrap().summary.state, rows),
        (State::Pending, 1)
    );
    execute_authored(&store, &runtime).await;
    assert_eq!(
        store.get(&run.id).unwrap().result,
        Some(json!({"text":"test"}))
    );
}
