mod http;
pub(crate) mod operator;
mod otlp;
pub(crate) mod retained;

use std::{
    collections::{BTreeMap, BTreeSet},
    fs::File,
    path::Path,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use axum::{
    Json, Router,
    extract::{Path as RoutePath, State},
    routing::get,
};
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};

use crate::{
    access::{Principal, random_secret},
    jobs::now_millis,
    service::HostState,
    service::api::{ApiError, blocking},
};

const MAX_RUNS: u32 = 1_000;
const MAX_AGE_MS: i64 = 7 * 24 * 60 * 60 * 1000;
const MAX_SPANS: usize = 64;

pub(crate) use http::HttpTraceContext;
pub(crate) use operator::routes as operator_routes;
pub(crate) struct ExportWorkers([otlp::ExportWorker; 3]);

impl ExportWorkers {
    pub(crate) async fn stop(self) {
        futures::future::join_all(self.0.into_iter().map(otlp::ExportWorker::stop)).await;
    }
}

#[derive(Clone)]
pub(crate) struct Activity {
    db: Arc<Mutex<Connection>>,
    exporter: Option<otlp::Exporter>,
    pub(crate) profile_lease: Option<Arc<File>>,
}

#[derive(Serialize)]
struct Run {
    id: String,
    app: String,
    tool: String,
    source: String,
    started_at: i64,
    duration_ms: i64,
    outcome: String,
}

#[derive(Clone, Deserialize, Serialize)]
struct Trace {
    version: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    trace_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    request_span_id: Option<String>,
    caller: Option<String>,
    job: Option<String>,
    accounts: BTreeSet<String>,
    capabilities: Vec<CapabilitySpan>,
    omitted: u32,
}

#[derive(Clone, Deserialize, Serialize)]
struct CapabilitySpan {
    operation: String,
    offset_ms: u64,
    duration_ms: u64,
    completed: bool,
}

#[derive(Clone)]
pub(crate) struct TraceRecorder {
    detail: Arc<Mutex<Trace>>,
    parent: Option<HttpTraceContext>,
    start: Instant,
}

impl TraceRecorder {
    pub(crate) fn account(&self, id: &str) {
        if let Ok(mut trace) = self.detail.lock()
            && trace.accounts.len() < MAX_SPANS
        {
            trace.accounts.insert(id.to_owned());
        }
    }

    pub(crate) fn capability(&self, operation: &str, start: Instant, completed: bool) {
        if let Ok(mut trace) = self.detail.lock() {
            if trace.capabilities.len() == MAX_SPANS {
                trace.omitted = trace.omitted.saturating_add(1);
                return;
            }
            trace.capabilities.push(CapabilitySpan {
                operation: operation.to_owned(),
                offset_ms: start.duration_since(self.start).as_millis() as u64,
                duration_ms: start.elapsed().as_millis() as u64,
                completed,
            });
        }
    }
}

pub(crate) struct Span {
    activity: Activity,
    run: Option<Run>,
    recorder: TraceRecorder,
}

impl Activity {
    pub(crate) fn open(profile: &Path) -> rusqlite::Result<Self> {
        let db = Connection::open(profile.join("activity.sqlite"))?;
        db.busy_timeout(Duration::from_secs(2))?;
        db.execute_batch(
            "PRAGMA journal_mode=WAL;
            PRAGMA foreign_keys=ON;
            CREATE TABLE IF NOT EXISTS tool_runs (
                id TEXT NOT NULL PRIMARY KEY,
                app TEXT NOT NULL,
                tool TEXT NOT NULL,
                source TEXT NOT NULL CHECK(source IN ('user','mcp','job')),
                started_at INTEGER NOT NULL,
                duration_ms INTEGER NOT NULL,
                outcome TEXT NOT NULL CHECK(outcome IN ('completed','failed','cancelled'))
            ) STRICT;
            CREATE INDEX IF NOT EXISTS tool_runs_timeline ON tool_runs(started_at DESC,id DESC);
            CREATE TABLE IF NOT EXISTS run_traces (
                run TEXT PRIMARY KEY NOT NULL REFERENCES tool_runs(id) ON DELETE CASCADE,
                caller TEXT,
                detail TEXT NOT NULL CHECK(json_valid(detail))
            ) STRICT;",
        )?;
        retained::initialize(&db)?;
        Ok(Self {
            db: Arc::new(Mutex::new(db)),
            exporter: None,
            profile_lease: None,
        })
    }

    pub(crate) fn enable_export(&mut self) -> Option<ExportWorkers> {
        let collector = otlp::Collector::from_env()?;
        let (exporter, workers) = otlp::Exporter::start(&collector);
        self.exporter = Some(exporter);
        Some(workers)
    }

    pub(crate) fn start(
        &self,
        app: &str,
        tool: &str,
        source: &str,
        version: &str,
        caller: Option<&str>,
        job: Option<&str>,
    ) -> Span {
        let parent = HttpTraceContext::current();
        let run = random_secret().ok().map(|id| Run {
            id,
            app: app.to_owned(),
            tool: tool.to_owned(),
            source: source.into(),
            started_at: now_millis(),
            duration_ms: 0,
            outcome: "cancelled".into(),
        });
        Span {
            activity: self.clone(),
            run,
            recorder: TraceRecorder {
                detail: Arc::new(Mutex::new(Trace {
                    version: version.to_owned(),
                    trace_id: parent.map(|parent| hex::encode(parent.trace_id)),
                    request_span_id: parent.map(|parent| hex::encode(parent.span_id)),
                    caller: caller.map(str::to_owned),
                    job: job.map(str::to_owned),
                    accounts: BTreeSet::new(),
                    capabilities: Vec::new(),
                    omitted: 0,
                })),
                parent,
                start: Instant::now(),
            },
        }
    }

    fn write(&self, run: Run, recorder: TraceRecorder) -> rusqlite::Result<()> {
        let detail = recorder
            .detail
            .lock()
            .map_err(|_| rusqlite::Error::InvalidQuery)?
            .clone();
        let body = serde_json::to_string(&detail)
            .map_err(|error| rusqlite::Error::ToSqlConversionFailure(Box::new(error)))?;
        let mut db = self.db.lock().map_err(|_| rusqlite::Error::InvalidQuery)?;
        let tx = db.transaction()?;
        tx.execute(
            "INSERT INTO tool_runs VALUES (?1,?2,?3,?4,?5,?6,?7)",
            params![
                run.id,
                run.app,
                run.tool,
                run.source,
                run.started_at,
                run.duration_ms,
                run.outcome
            ],
        )?;
        tx.execute(
            "INSERT INTO run_traces VALUES (?1,?2,?3)",
            params![run.id, detail.caller, body],
        )?;
        tx.execute(
            "DELETE FROM tool_runs WHERE started_at+duration_ms < ?1 OR id IN (
            SELECT id FROM tool_runs ORDER BY started_at DESC,id DESC LIMIT -1 OFFSET ?2
        )",
            params![now_millis().saturating_sub(MAX_AGE_MS), MAX_RUNS],
        )?;
        tx.commit()?;
        drop(db);
        if let Some(exporter) = &self.exporter {
            exporter.record(
                run,
                detail,
                recorder.parent.filter(|parent| parent.export_http),
            );
        }
        Ok(())
    }

    fn list(&self, subject: &str, access: &BTreeMap<String, bool>) -> rusqlite::Result<Vec<Run>> {
        let db = self.db.lock().map_err(|_| rusqlite::Error::InvalidQuery)?;
        let mut query = db.prepare(
            "SELECT r.id,r.app,r.tool,r.source,r.started_at,r.duration_ms,r.outcome,t.caller
            FROM tool_runs r LEFT JOIN run_traces t ON t.run=r.id
            WHERE r.started_at >= ?1 ORDER BY r.started_at DESC,r.id DESC LIMIT ?2",
        )?;
        let rows = query.query_map(
            params![now_millis().saturating_sub(MAX_AGE_MS), MAX_RUNS],
            |row| Ok((read_run(row)?, row.get::<_, Option<String>>(7)?)),
        )?;
        let mut output = Vec::new();
        for entry in rows {
            let (run, caller) = entry?;
            let Some(&editable) = access.get(&run.app) else {
                continue;
            };
            if caller.as_deref().map_or(editable, |id| id == subject) {
                output.push(run);
                if output.len() == 100 {
                    break;
                }
            }
        }
        Ok(output)
    }

    fn trace(&self, id: &str) -> rusqlite::Result<Option<(Run, Option<Trace>)>> {
        let db = self.db.lock().map_err(|_| rusqlite::Error::InvalidQuery)?;
        db.query_row(
            "SELECT r.id,r.app,r.tool,r.source,r.started_at,r.duration_ms,r.outcome,t.detail
             FROM tool_runs r LEFT JOIN run_traces t ON t.run=r.id
             WHERE r.id=?1 AND r.started_at>=?2",
            params![id, now_millis().saturating_sub(MAX_AGE_MS)],
            |row| {
                let trace = crate::sqlite::optional_json(row, 7)?;
                Ok((read_run(row)?, trace))
            },
        )
        .optional()
    }
}

fn read_run(row: &rusqlite::Row<'_>) -> rusqlite::Result<Run> {
    Ok(Run {
        id: row.get(0)?,
        app: row.get(1)?,
        tool: row.get(2)?,
        source: row.get(3)?,
        started_at: row.get(4)?,
        duration_ms: row.get(5)?,
        outcome: row.get(6)?,
    })
}

impl Span {
    pub(crate) fn recorder(&self) -> TraceRecorder {
        self.recorder.clone()
    }

    fn complete(&mut self, outcome: &str) -> Option<Run> {
        let mut run = self.run.take()?;
        run.duration_ms =
            i64::try_from(self.recorder.start.elapsed().as_millis()).unwrap_or(i64::MAX);
        run.outcome = outcome.to_owned();
        Some(run)
    }

    pub(crate) async fn finish(mut self, success: bool) {
        let outcome = if success { "completed" } else { "failed" };
        if let Some(run) = self.complete(outcome) {
            let activity = self.activity.clone();
            let recorder = self.recorder.clone();
            let _ = tokio::task::spawn_blocking(move || activity.write(run, recorder)).await;
        }
    }
}

impl Drop for Span {
    fn drop(&mut self) {
        if let Ok(handle) = tokio::runtime::Handle::try_current()
            && let Some(run) = self.complete("cancelled")
        {
            let activity = self.activity.clone();
            let recorder = self.recorder.clone();
            handle.spawn_blocking(move || activity.write(run, recorder));
        }
    }
}

pub(crate) fn routes() -> Router<HostState> {
    Router::new()
        .route("/api/activity", get(list))
        .route("/api/activity/{id}", get(detail))
}

async fn list(
    State(state): State<HostState>,
    actor: Principal,
) -> Result<Json<Vec<Run>>, ApiError> {
    blocking(move || {
        let access = state
            .accounts
            .app_access(&actor, None)?
            .into_iter()
            .map(|app| (app.id, app.editable))
            .collect();
        state
            .activity
            .list(actor.subject(), &access)
            .map(Json)
            .map_err(|_| ApiError::internal())
    })
    .await
}

async fn detail(
    State(state): State<HostState>,
    actor: Principal,
    RoutePath(id): RoutePath<String>,
) -> Result<Json<serde_json::Value>, ApiError> {
    blocking(move || {
        let (run, trace) = state
            .activity
            .trace(&id)
            .map_err(|_| ApiError::internal())?
            .ok_or_else(ApiError::not_found)?;
        let caller = trace.as_ref().and_then(|trace| trace.caller.as_deref());
        let visible = match caller {
            Some(caller) => {
                caller == actor.subject() && state.accounts.can_use(&run.app, &actor)?
            }
            None => state.accounts.can_edit(&run.app, &actor)?,
        };
        if !visible {
            return Err(ApiError::not_found());
        }
        Ok(Json(serde_json::json!({"run":run,"trace":trace})))
    })
    .await
}
