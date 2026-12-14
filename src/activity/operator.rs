use axum::{
    Json, Router,
    extract::{Path, Query, State, rejection::QueryRejection},
    http::StatusCode,
    routing::get,
};
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};

use super::{CapabilitySpan, MAX_AGE_MS, Run, read_run};
use crate::{
    access::{Principal, users::UserError},
    apps::valid_app_id,
    jobs::now_millis,
    service::HostState,
    service::api::{ApiError, blocking},
};

const HOUR_MS: i64 = 60 * 60 * 1000;
const MAX_HOURS: u16 = (MAX_AGE_MS / HOUR_MS) as u16;
pub(crate) const RESULT_LIMIT: u32 = 100;

#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Search {
    reference: Option<String>,
    request_span: Option<String>,
    app: Option<String>,
    caller: Option<String>,
    outcome: Option<Outcome>,
    hours: Option<u16>,
}

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Outcome {
    Completed,
    Failed,
    Cancelled,
}

impl Outcome {
    fn as_str(self) -> &'static str {
        match self {
            Self::Completed => "completed",
            Self::Failed => "failed",
            Self::Cancelled => "cancelled",
        }
    }
}

impl Search {
    pub(crate) fn for_profile(app: Option<String>, reference: Option<String>, hours: u16) -> Self {
        Self {
            app,
            reference,
            hours: Some(hours),
            ..Self::default()
        }
    }

    pub(crate) fn valid(&self) -> bool {
        !(self
            .reference
            .as_deref()
            .is_some_and(|id| !matches!(id.len(), 32 | 64) || !hex_id(id))
            || self
                .request_span
                .as_deref()
                .is_some_and(|id| id.len() != 16 || !hex_id(id))
            || self.app.as_deref().is_some_and(|app| !valid_app_id(app))
            || self.caller.as_deref().is_some_and(|caller| {
                !matches!(caller, "me" | "shared") && (caller.len() != 32 || !hex_id(caller))
            })
            || self
                .hours
                .is_some_and(|hours| !(1..=MAX_HOURS).contains(&hours)))
    }
}

#[derive(Serialize)]
#[serde(rename_all = "snake_case")]
enum Caller {
    CurrentUser,
    OtherUser,
    User,
    SharedApp,
    Unknown,
}

#[derive(Serialize)]
pub(crate) struct InstanceRun {
    #[serde(flatten)]
    run: Run,
    caller: Caller,
}

#[derive(Serialize)]
pub(crate) struct InstanceTrace {
    run: InstanceRun,
    trace: Option<TraceDetails>,
}

#[derive(Deserialize, Serialize)]
struct TraceDetails {
    version: String,
    capabilities: Vec<CapabilitySpan>,
    omitted: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    trace_id: Option<String>,
}

pub(crate) fn search_instance(
    db: &Connection,
    viewer: Option<&str>,
    search: Search,
    limit: u32,
) -> rusqlite::Result<Vec<InstanceRun>> {
    let mut query = db.prepare(
        "SELECT r.id,r.app,r.tool,r.source,r.started_at,r.duration_ms,r.outcome,t.caller,t.run IS NOT NULL
         FROM tool_runs r LEFT JOIN run_traces t ON t.run=r.id
         WHERE (r.started_at >= ?1 OR (length(?3) = 64 AND r.id = ?3 AND r.started_at+r.duration_ms >= ?1))
         AND r.started_at <= ?2
         AND ((?7 IS NOT NULL AND ?3 IS NOT NULL
                 AND (t.detail -> '$.trace_id') = json_quote(?3)
                 AND (t.detail -> '$.request_span_id') = json_quote(?7))
            OR (?7 IS NULL AND (?3 IS NULL OR (length(?3) = 64 AND r.id = ?3)
                OR (length(?3) = 32 AND
                    (substr(r.id, 1, 32) = ?3 OR (t.detail -> '$.trace_id') = json_quote(?3))))))
         AND (?4 IS NULL OR r.app = ?4)
         AND (?5 IS NULL OR (?5 = 'shared' AND t.run IS NOT NULL AND t.caller IS NULL) OR t.caller = ?5)
         AND (?6 IS NULL OR r.outcome = ?6)
         ORDER BY r.started_at DESC,r.id DESC LIMIT ?8",
    )?;
    let caller = match search.caller.as_deref() {
        Some("me") => viewer,
        other => other,
    };
    let now = now_millis();
    let lower = now.saturating_sub(i64::from(search.hours.unwrap_or(1)) * HOUR_MS);
    query
        .query_map(
            params![
                lower,
                now,
                search.reference,
                search.app,
                caller,
                search.outcome.map(Outcome::as_str),
                search.request_span,
                limit
            ],
            |row| {
                let caller: Option<String> = row.get(7)?;
                Ok(InstanceRun {
                    run: read_run(row)?,
                    caller: caller_kind(caller.as_deref(), row.get(8)?, viewer),
                })
            },
        )?
        .collect()
}

pub(crate) fn instance_trace(
    db: &Connection,
    id: &str,
    viewer: Option<&str>,
) -> rusqlite::Result<Option<InstanceTrace>> {
    let now = now_millis();
    db.query_row(
        "SELECT r.id,r.app,r.tool,r.source,r.started_at,r.duration_ms,r.outcome,t.caller,
         CASE WHEN t.run IS NOT NULL THEN json_object(
            'version', json_extract(t.detail, '$.version'),
            'capabilities', json_extract(t.detail, '$.capabilities'),
            'omitted', json_extract(t.detail, '$.omitted'),
            'trace_id', CASE WHEN json_type(t.detail, '$.trace_id') = 'text'
                AND length(CAST(t.detail -> '$.trace_id' AS BLOB)) = 34
                AND substr(t.detail -> '$.trace_id', 2, 32) NOT GLOB '*[^0-9a-f]*'
                THEN substr(t.detail -> '$.trace_id', 2, 32) END
         ) END
         FROM tool_runs r LEFT JOIN run_traces t ON t.run=r.id
         WHERE r.id=?1 AND r.started_at+r.duration_ms>=?2 AND r.started_at<=?3",
        params![id, now.saturating_sub(MAX_AGE_MS), now],
        |row| {
            let trace = crate::sqlite::optional_json(row, 8)?;
            let caller: Option<String> = row.get(7)?;
            Ok(InstanceTrace {
                run: InstanceRun {
                    run: read_run(row)?,
                    caller: caller_kind(caller.as_deref(), trace.is_some(), viewer),
                },
                trace,
            })
        },
    )
    .optional()
}

fn caller_kind(caller: Option<&str>, recorded: bool, viewer: Option<&str>) -> Caller {
    match caller {
        Some(id) if Some(id) == viewer => Caller::CurrentUser,
        Some(_) if viewer.is_some() => Caller::OtherUser,
        Some(_) => Caller::User,
        None if recorded => Caller::SharedApp,
        None => Caller::Unknown,
    }
}

fn hex_id(id: &str) -> bool {
    id.bytes()
        .all(|byte| byte.is_ascii_digit() || matches!(byte, b'a'..=b'f'))
}

pub(crate) fn valid_run_reference(id: &str) -> bool {
    id.len() == 64 && hex_id(id)
}

fn invalid_filter() -> ApiError {
    ApiError(
        StatusCode::BAD_REQUEST,
        "Check the activity filters. Use an exact run or trace reference, an app ID, a user ID, and a range of up to seven days.",
    )
}

pub(super) fn require_operator(state: &HostState, actor: &Principal) -> Result<(), ApiError> {
    let users = state.users();
    users.require_operator_session(actor).map_err(|error| {
        if matches!(error, UserError::Denied) {
            ApiError(
                StatusCode::FORBIDDEN,
                "Only the operator can view workspace activity.",
            )
        } else {
            ApiError::internal()
        }
    })
}

pub(crate) fn routes() -> Router<HostState> {
    Router::new()
        .route("/api/instance/activity", get(search))
        .route("/api/instance/activity/{id}", get(detail))
        .merge(super::retained::routes())
}

async fn search(
    State(state): State<HostState>,
    actor: Principal,
    filters: Result<Query<Search>, QueryRejection>,
) -> Result<Json<Vec<InstanceRun>>, ApiError> {
    blocking(move || {
        require_operator(&state, &actor)?;
        let Query(filters) = filters.map_err(|_| invalid_filter())?;
        if !filters.valid() {
            return Err(invalid_filter());
        }
        let db = state.activity.db.lock().map_err(|_| ApiError::internal())?;
        search_instance(&db, Some(actor.subject()), filters, RESULT_LIMIT)
            .map(Json)
            .map_err(|_| ApiError::internal())
    })
    .await
}

async fn detail(
    State(state): State<HostState>,
    actor: Principal,
    Path(id): Path<String>,
) -> Result<Json<InstanceTrace>, ApiError> {
    blocking(move || {
        require_operator(&state, &actor)?;
        if !valid_run_reference(&id) {
            return Err(ApiError::not_found());
        }
        let db = state.activity.db.lock().map_err(|_| ApiError::internal())?;
        instance_trace(&db, &id, Some(actor.subject()))
            .map_err(|_| ApiError::internal())?
            .map(Json)
            .ok_or_else(ApiError::not_found)
    })
    .await
}

#[cfg(test)]
mod tests;
