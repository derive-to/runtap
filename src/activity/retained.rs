use std::sync::atomic::{AtomicUsize, Ordering};

use axum::{
    Json, Router,
    extract::{Path, Query, State, rejection::QueryRejection},
    http::StatusCode,
    routing::get,
};
use rusqlite::{Connection, params};
use serde::{Deserialize, Serialize};
use tokio::sync::Semaphore;

use super::{Activity, MAX_AGE_MS, operator::require_operator};
use crate::{
    access::Principal,
    jobs::now_millis,
    service::HostState,
    service::api::{ApiError, blocking},
};

const MAX_REQUESTS: u32 = 2_000;
const MAX_REJECTIONS: u32 = 128;
const TRIM_INTERVAL: usize = 32;
const HOUR_MS: i64 = 3_600_000;
static WRITERS: Semaphore = Semaphore::const_new(8);
static WRITES: AtomicUsize = AtomicUsize::new(0);

#[derive(Serialize)]
pub(crate) struct RequestSpan {
    pub(super) trace_id: String,
    pub(super) span_id: String,
    pub(super) parent_span_id: Option<String>,
    pub(super) method: String,
    pub(super) route: String,
    pub(super) status: Option<u16>,
    pub(super) started_at: i64,
    pub(super) duration_ms: i64,
}

#[derive(Serialize)]
pub(crate) struct Log {
    trace_id: String,
    recorded_at: i64,
    level: String,
    event: String,
    target: String,
    result: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    run_id: Option<String>,
}

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Signal {
    Requests,
    Logs,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Search {
    reference: Option<String>,
    hours: Option<u16>,
    limit: Option<u32>,
}

impl Search {
    pub(crate) fn new(reference: Option<String>, hours: u16, limit: u32) -> Self {
        Self {
            reference,
            hours: Some(hours),
            limit: Some(limit),
        }
    }

    pub(crate) fn valid(&self) -> bool {
        self.reference.as_ref().is_none_or(|id| {
            id.len() == 32
                && id
                    .bytes()
                    .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
        }) && self.hours.is_none_or(|hours| (1..=168).contains(&hours))
            && self.limit.is_none_or(|limit| (1..=100).contains(&limit))
    }
}

#[derive(Serialize)]
#[serde(untagged)]
pub(crate) enum Report {
    Requests(Vec<RequestSpan>),
    Logs(Vec<Log>),
}

pub(super) fn initialize(db: &Connection) -> rusqlite::Result<()> {
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS request_spans (
            span_id TEXT NOT NULL PRIMARY KEY,
            trace_id TEXT NOT NULL,
            parent_span_id TEXT,
            method TEXT NOT NULL,
            route TEXT NOT NULL,
            status INTEGER,
            started_at INTEGER NOT NULL,
            duration_ms INTEGER NOT NULL
        ) STRICT;
        CREATE INDEX IF NOT EXISTS request_spans_timeline
            ON request_spans(started_at DESC,span_id DESC);",
    )?;
    trim(db)
}

pub(super) fn retains(route: &str) -> bool {
    route == "/mcp"
        || (route.starts_with("/api/")
            && !route.starts_with("/api/instance/diagnostics/")
            && !route.starts_with("/api/instance/activity")
            && !route.starts_with("/api/activity")
            && route != "/api/instance")
}

pub(super) fn record(activity: &Activity, span: RequestSpan) {
    let Ok(permit) = WRITERS.try_acquire() else {
        return;
    };
    let Ok(runtime) = tokio::runtime::Handle::try_current() else {
        return;
    };
    let activity = activity.clone();
    runtime.spawn_blocking(move || {
        let _permit = permit;
        let _ = write(&activity, span);
    });
}

fn write(activity: &Activity, span: RequestSpan) -> rusqlite::Result<()> {
    let mut db = activity
        .db
        .lock()
        .map_err(|_| rusqlite::Error::InvalidQuery)?;
    let tx = db.transaction()?;
    tx.execute(
        "INSERT INTO request_spans VALUES (?1,?2,?3,?4,?5,?6,?7,?8)",
        params![
            span.span_id,
            span.trace_id,
            span.parent_span_id,
            span.method,
            span.route,
            span.status,
            span.started_at,
            span.duration_ms
        ],
    )?;
    if WRITES
        .fetch_add(1, Ordering::Relaxed)
        .is_multiple_of(TRIM_INTERVAL)
    {
        trim(&tx)?;
    }
    tx.commit()
}

fn trim(db: &Connection) -> rusqlite::Result<()> {
    db.execute(
        "DELETE FROM request_spans WHERE started_at+duration_ms < ?1 OR span_id IN (
            SELECT span_id FROM request_spans WHERE status IS NULL OR status NOT BETWEEN 400 AND 499
            ORDER BY started_at DESC,span_id DESC LIMIT -1 OFFSET ?2
        ) OR span_id IN (
            SELECT span_id FROM request_spans WHERE status BETWEEN 400 AND 499
            ORDER BY started_at DESC,span_id DESC LIMIT -1 OFFSET ?3
        )",
        params![
            now_millis().saturating_sub(MAX_AGE_MS),
            MAX_REQUESTS,
            MAX_REJECTIONS
        ],
    )?;
    Ok(())
}

pub(crate) fn query(db: &Connection, signal: Signal, filters: Search) -> rusqlite::Result<Report> {
    let now = now_millis();
    let lower = now.saturating_sub(i64::from(filters.hours.unwrap_or(1)) * HOUR_MS);
    let bindings = params![lower, now, filters.reference, filters.limit.unwrap_or(20)];
    let has_requests = table_exists(db, "request_spans")?;
    match signal {
        Signal::Requests if !has_requests => Ok(Report::Requests(Vec::new())),
        Signal::Requests => {
            let mut query = db.prepare(
                "SELECT trace_id,span_id,parent_span_id,method,route,status,started_at,duration_ms
                 FROM request_spans WHERE started_at BETWEEN ?1 AND ?2
                 AND (?3 IS NULL OR trace_id=?3)
                 ORDER BY started_at DESC,span_id DESC LIMIT ?4",
            )?;
            query
                .query_map(bindings, |row| {
                    Ok(RequestSpan {
                        trace_id: row.get(0)?,
                        span_id: row.get(1)?,
                        parent_span_id: row.get(2)?,
                        method: row.get(3)?,
                        route: row.get(4)?,
                        status: row.get(5)?,
                        started_at: row.get(6)?,
                        duration_ms: row.get(7)?,
                    })
                })?
                .collect::<rusqlite::Result<_>>()
                .map(Report::Requests)
        }
        Signal::Logs => {
            let requests = if has_requests {
                "UNION ALL SELECT s.span_id,s.trace_id,s.started_at+s.duration_ms,
                        CASE WHEN s.status IS NULL OR s.status < 500 THEN 'warn' ELSE 'error' END,
                        'http.request.finished',s.method || ' ' || s.route,
                        coalesce(CAST(s.status AS TEXT),'cancelled'),NULL
                    FROM request_spans s WHERE s.status IS NULL OR s.status >= 400"
            } else {
                ""
            };
            let (trace_id, trace_join) = if table_exists(db, "run_traces")? {
                (
                    "CASE WHEN json_type(t.detail,'$.trace_id')='text'
                            AND length(CAST(t.detail -> '$.trace_id' AS BLOB))=34
                            AND substr(t.detail -> '$.trace_id',2,32) NOT GLOB '*[^0-9a-f]*'
                            THEN substr(t.detail -> '$.trace_id',2,32)
                            ELSE substr(r.id,1,32) END",
                    "LEFT JOIN run_traces t ON t.run=r.id",
                )
            } else {
                ("substr(r.id,1,32)", "")
            };
            let mut query = db.prepare(&format!(
                "WITH logs(id,trace_id,recorded_at,level,event,target,result,run_id) AS (
                    SELECT r.id,{trace_id},
                        r.started_at+r.duration_ms,
                        CASE r.outcome WHEN 'failed' THEN 'error' WHEN 'cancelled' THEN 'warn' ELSE 'info' END,
                        'runtap.tool.finished',r.app || '.' || r.tool,r.outcome,r.id
                    FROM tool_runs r {trace_join}
                    {requests}
                )
                SELECT trace_id,recorded_at,level,event,target,result,run_id
                FROM logs WHERE recorded_at BETWEEN ?1 AND ?2 AND (?3 IS NULL OR trace_id=?3)
                ORDER BY recorded_at DESC,id DESC LIMIT ?4",
            ))?;
            query
                .query_map(bindings, |row| {
                    Ok(Log {
                        trace_id: row.get(0)?,
                        recorded_at: row.get(1)?,
                        level: row.get(2)?,
                        event: row.get(3)?,
                        target: row.get(4)?,
                        result: row.get(5)?,
                        run_id: row.get(6)?,
                    })
                })?
                .collect::<rusqlite::Result<_>>()
                .map(Report::Logs)
        }
    }
}

fn table_exists(db: &Connection, name: &str) -> rusqlite::Result<bool> {
    db.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE name=?1 AND type='table')",
        [name],
        |row| row.get(0),
    )
}

pub(super) fn routes() -> Router<HostState> {
    Router::new().route("/api/instance/diagnostics/{signal}", get(inspect))
}

async fn inspect(
    State(state): State<HostState>,
    actor: Principal,
    Path(signal): Path<Signal>,
    filters: Result<Query<Search>, QueryRejection>,
) -> Result<Json<Report>, ApiError> {
    blocking(move || {
        require_operator(&state, &actor)?;
        let invalid = || {
            ApiError(
                StatusCode::BAD_REQUEST,
                "Use an exact 32-character trace ID, a range of 1 to 168 hours, and a limit of 1 to 100.",
            )
        };
        let Query(filters) = filters.map_err(|_| invalid())?;
        if !filters.valid() {
            return Err(invalid());
        }
        let db = state.activity.db.lock().map_err(|_| ApiError::internal())?;
        query(&db, signal, filters)
            .map(Json)
            .map_err(|_| ApiError::internal())
    })
    .await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn completed_records_remain_through_the_retention_window() {
        let db = Connection::open_in_memory().unwrap();
        db.execute_batch(
            "CREATE TABLE tool_runs(id TEXT,app TEXT,tool TEXT,started_at INTEGER,
                duration_ms INTEGER,outcome TEXT);",
        )
        .unwrap();
        let start = now_millis() - MAX_AGE_MS - 2_000;
        let run = "ab".repeat(32);
        db.execute(
            "INSERT INTO tool_runs VALUES (?1,'ledger','list',?2,4000,'completed')",
            params![run, start],
        )
        .unwrap();
        let filters = || Search::new(None, 168, 10);
        assert!(matches!(
            query(&db, Signal::Logs, filters()).unwrap(),
            Report::Logs(logs) if logs.len() == 1 && logs[0].run_id.as_deref() == Some(run.as_str())
        ));
        initialize(&db).unwrap();
        db.execute(
            "INSERT INTO request_spans VALUES ('request','trace',NULL,'POST','/mcp',404,?1,4000)",
            [start],
        )
        .unwrap();
        trim(&db).unwrap();
        assert!(
            matches!(query(&db, Signal::Logs, filters()).unwrap(), Report::Logs(logs)
            if logs.len() == 2 && logs.iter().any(|log| log.trace_id == "trace"))
        );
    }
}
