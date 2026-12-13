use axum::{
    Json, Router,
    http::StatusCode,
    routing::{get, post},
};
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::{
    apps::runtime::effect, runner::ToolDefinition, service::HostState, service::api::ApiError,
};

use super::{
    Cadence, JobError, RecurringSchedule, Result, RunMode, Schedule, now_millis,
    web::{JobRequest, JobScope, active_target, job_error, job_scope, validate_tool},
};

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct DeclaredSchedule {
    tool: String,
    input: Value,
    run_as: RunMode,
    cadence: Cadence,
}

impl DeclaredSchedule {
    pub(crate) fn valid(&self, tools: &[ToolDefinition]) -> bool {
        let Some(tool) = tools.iter().find(|tool| tool.name == self.tool) else {
            return false;
        };
        !tool.read_only
            && match self.run_as {
                RunMode::App => tool.approval != Some(true),
                RunMode::Personal => true,
                RunMode::Agent => false,
            }
            && self.cadence.clone().initial_due(0, now_millis()).is_ok()
            && super::payload(&self.input).is_ok()
            && jsonschema::options()
                .offline()
                .build(&tool.input)
                .is_ok_and(|schema| schema.is_valid(&self.input))
    }
}

pub(super) fn automatic(db: &Connection, job: &str) -> Result<bool> {
    Ok(db.query_row(
        "SELECT EXISTS(SELECT 1 FROM recurring_schedules WHERE last_job=?1 AND cancelled_at IS NULL AND automatic=1)",
        [job],
        |row| row.get(0),
    )?)
}

pub(super) fn reserve(
    db: &Connection,
    target: &Schedule,
    name: &str,
    subject: Option<&str>,
    now: i64,
) -> Result<()> {
    let previous = db
        .query_row(
            "UPDATE recurring_schedules SET cancelled_at=?4,next_due=NULL
         WHERE app_id=?1 AND declaration=?2 AND subject IS ?3 AND cancelled_at IS NULL
         RETURNING version,last_job",
            params![target.app_id, name, subject, now],
            |row| Ok((row.get::<_, String>(0)?, row.get::<_, Option<String>>(1)?)),
        )
        .optional()?;
    let Some((version, previous)) = previous else {
        return Ok(());
    };
    if version == target.version {
        return Err(JobError::ScheduleConflict(
            "This app schedule is already configured.",
        ));
    }
    if let Some(job) = previous {
        db.execute(super::CANCEL_JOB, params![job, now])?;
    }
    Ok(())
}

#[derive(Serialize)]
struct View {
    name: String,
    version: String,
    #[serde(flatten)]
    definition: DeclaredSchedule,
    pub can_control: bool,
    pub schedule: Option<RecurringSchedule>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Enable {
    name: String,
    version: String,
    browser_approval: Option<bool>,
}

pub(super) fn routes() -> Router<HostState> {
    Router::new()
        .route("/api/apps/{id}/declared-schedules", get(list))
        .route("/api/apps/{id}/declared-schedules/enable", post(enable))
}

async fn list(request: JobRequest) -> std::result::Result<Json<Vec<View>>, ApiError> {
    job_scope(
        request,
        |JobScope {
             state,
             store,
             app,
             actor,
             shared,
         }| {
            let (version, manifest) = active_target(state, app)?;
            let mut records = store
                .active_declarations(app, actor.subject(), &version)
                .map_err(job_error)?;
            Ok(Json(
                manifest
                    .schedules
                    .into_iter()
                    .map(|(name, definition)| {
                        let schedule = records.remove(&name);
                        View {
                            version: version.clone(),
                            can_control: definition.run_as == RunMode::Personal || shared,
                            name,
                            definition,
                            schedule,
                        }
                    })
                    .collect(),
            ))
        },
    )
    .await
}

async fn enable(
    scope: JobRequest,
    Json(request): Json<Enable>,
) -> std::result::Result<(StatusCode, Json<RecurringSchedule>), ApiError> {
    job_scope(scope, move |scope| {
        let JobScope {
            state, store, app, ..
        } = scope;
        let (version, mut manifest) = active_target(state, app)?;
        if version != request.version {
            return Err(ApiError(
                StatusCode::CONFLICT,
                "The app changed. Review the current schedule and inputs before enabling it.",
            ));
        }
        let declaration = manifest
            .schedules
            .remove(&request.name)
            .ok_or_else(ApiError::not_found)?;
        let identity = scope.run_identity(declaration.run_as)?;
        super::web::check_input_numbers(&declaration.input)?;
        let tool = validate_tool(&manifest, &declaration.tool, Some(&declaration.input))?;
        let effect = effect(&manifest, tool, declaration.run_as != RunMode::App);
        let registration = super::recurring::ScheduleName::Declared {
            name: &request.name,
            automatic: declaration.run_as == RunMode::Personal
                && request.browser_approval == Some(false),
        };
        let now = now_millis();
        let due_at = match &declaration.cadence {
            Cadence::Interval { every_seconds } => now + i64::from(*every_seconds) * 1000,
            Cadence::Calendar { .. } => now,
        };
        let safe = scope.enqueue(
            [(app.to_owned(), version.clone())],
            declaration.run_as == RunMode::App,
            || {
                store.create_recurring_as(
                    Schedule {
                        app_id: app.to_owned(),
                        version,
                        tool: declaration.tool,
                        input: declaration.input,
                        due_at,
                        effect,
                    },
                    declaration.cadence,
                    false,
                    now,
                    identity,
                    Some(registration),
                )
            },
        )?;
        Ok((StatusCode::CREATED, Json(safe)))
    })
    .await
}
