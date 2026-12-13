use std::{collections::BTreeMap, ops::ControlFlow};

use axum::{
    Json, Router,
    extract::{DefaultBodyLimit, Path, Query, State},
    http::{HeaderMap, StatusCode, header},
    routing::{delete, get, post},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::{
    access::{AuthorizedAgent, JobLinks, Principal, Slot, SlotScope},
    apps::{
        manifest,
        runtime::{ApprovalAccount, effect, review_accounts},
    },
    runner::{Manifest, ToolDefinition},
    service::HostState,
    service::api::{ApiError, Reply, blocking},
};

use super::{
    ApprovalBindings, AuthoredListInput, AuthoredPage, AuthoredRun, AuthoredStartInput, Cadence,
    JobError, JobStore, JobSummary, RecurringSchedule, RunIdentity, RunMode, Schedule, Webhook,
    WebhookDelivery, WebhookRequest, WebhookTarget, Workflow, WorkflowOwner, WorkflowRequest,
    WorkflowStep,
    cadence::CronTiming,
    now_millis,
    recurring::ScheduleAccess,
    selections::{AccountChange, BlockedStep, Selections, review_contexts},
    workflows::MAX_STEPS,
};

pub(super) type JobRequest<P = String> = (State<HostState>, Principal, Path<P>);
type JobItem = JobRequest<(String, String)>;

pub(crate) fn routes() -> Router<HostState> {
    Router::new()
        .merge(super::declared::routes())
        .route("/api/automations", get(automations))
        .route("/api/automations/summary", get(automation_summary))
        .route("/api/apps/{id}/schedules", get(schedules).post(recur))
        .route(
            "/api/apps/{id}/schedules/{schedule}",
            get(schedule_plan)
                .delete(cancel_schedule)
                .patch(pause_schedule),
        )
        .route(
            "/api/apps/{id}/schedules/{schedule}/run",
            post(run_schedule),
        )
        .route("/api/apps/{id}/jobs", get(list).post(schedule))
        .route("/api/apps/{id}/jobs/{job}", get(read_job).delete(cancel))
        .route("/api/apps/{id}/jobs/{job}/approve", post(approve))
        .route("/api/apps/{id}/jobs/{job}/approval", get(review_approval))
        .route(
            "/api/apps/{id}/workflows",
            get(workflows).post(create_workflow),
        )
        .route(
            "/api/apps/{id}/workflows/{workflow}",
            get(workflow).delete(cancel_workflow),
        )
        .route(
            "/api/apps/{id}/workflow-runs",
            get(authored_runs).post(start_authored),
        )
        .route(
            "/api/apps/{id}/workflow-runs/{run}",
            get(authored_run).delete(terminate_authored),
        )
        .route(
            "/api/apps/{id}/webhooks",
            get(webhooks).post(create_webhook),
        )
        .route("/api/apps/{id}/webhooks/{webhook}", delete(revoke_webhook))
        .route(
            "/webhooks/{webhook}",
            post(deliver).layer(DefaultBodyLimit::max(256 * 1024)),
        )
}

async fn list(
    request: JobRequest,
    Query(page): Query<super::identity::JobList>,
) -> Reply<Json<Vec<JobSummary>>> {
    job_scope(request, move |scope| {
        let mut jobs = scope
            .store
            .visible_jobs(
                scope.app,
                scope.actor,
                &scope.state.accounts,
                scope.shared,
                page,
            )
            .map_err(job_error)?;
        scope.check_waiting(&mut jobs)?;
        Ok(Json(jobs))
    })
    .await
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ScheduleBody {
    name: Option<String>,
    tool: String,
    input: Value,
    due_at: Option<i64>,
    cron: Option<CronTiming>,
    #[serde(default)]
    approval_required: bool,
    every_seconds: Option<u32>,
    #[serde(default)]
    run_as: RunMode,
}

async fn schedule(
    request: JobRequest,
    headers: HeaderMap,
    Json(body): Json<ScheduleBody>,
) -> Reply<(StatusCode, Json<JobSummary>)> {
    if body.every_seconds.is_some() || body.cron.is_some() || body.name.is_some() {
        return Err(ApiError(
            StatusCode::BAD_REQUEST,
            "Use the schedules endpoint for recurring jobs.",
        ));
    }
    let due = body
        .due_at
        .ok_or(ApiError(StatusCode::BAD_REQUEST, "Choose a run time."))?;
    let (target, review, identity) = schedule_target(
        &request,
        &body.tool,
        body.input,
        body.run_as,
        due,
        body.approval_required,
        crate::service::api::expected_version(&headers)?,
    )
    .await?;
    job_scope(request, move |scope| {
        let pins = [(scope.app.to_owned(), target.version.clone())];
        let saved = scope.enqueue(pins, identity.mode() == RunMode::App, || {
            scope
                .store
                .schedule_as(target, now_millis(), review, identity)
        })?;
        Ok((StatusCode::CREATED, Json(saved)))
    })
    .await
}

#[derive(Default, Deserialize)]
struct AutomationQuery {
    #[serde(default)]
    after: String,
    id: Option<String>,
    connection: Option<String>,
}

#[derive(Serialize)]
struct Automation {
    #[serde(flatten)]
    rule: RecurringSchedule,
    #[serde(skip_serializing_if = "Option::is_none")]
    app_name: Option<String>,
    can_control: bool,
    retired: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    issue: Option<&'static str>,
}

#[derive(Default, Serialize)]
struct AutomationSummary {
    total: usize,
    attention: usize,
    next_due: Option<i64>,
}

async fn automation_summary(
    State(state): State<HostState>,
    actor: Principal,
) -> Reply<Json<AutomationSummary>> {
    blocking(move || {
        let mut summary = AutomationSummary::default();
        visit_automations(&state, &actor, AutomationQuery::default(), |row| {
            summary.total += 1;
            if row.issue.is_some() {
                summary.attention += 1;
            }
            if !row.retired
                && matches!(
                    row.rule.last_state,
                    None | Some(
                        super::State::Failed | super::State::Completed | super::State::Cancelled
                    )
                )
                && let Some(due) = row.rule.next_due
            {
                summary.next_due = Some(summary.next_due.map_or(due, |current| current.min(due)));
            }
            ControlFlow::Continue(())
        })?;
        Ok(Json(summary))
    })
    .await
}

async fn automations(
    Query(query): Query<AutomationQuery>,
    State(state): State<HostState>,
    actor: Principal,
) -> Reply<Json<Vec<Automation>>> {
    blocking(move || {
        let mut rows = Vec::new();
        visit_automations(&state, &actor, query, |row| {
            rows.push(row);
            if rows.len() == 200 {
                ControlFlow::Break(())
            } else {
                ControlFlow::Continue(())
            }
        })?;
        Ok(Json(rows))
    })
    .await
}

fn visit_automations(
    state: &HostState,
    actor: &Principal,
    query: AutomationQuery,
    mut visit: impl FnMut(Automation) -> ControlFlow<()>,
) -> Reply<()> {
    use super::{Failure, State::*};
    let apps: BTreeMap<_, _> = state
        .accounts
        .app_access(actor, None)?
        .into_iter()
        .map(|app| (app.id, (app.editable, app.name)))
        .collect();
    let mut declarations = BTreeMap::new();
    let mut versions = BTreeMap::new();
    let mut selections = Selections::new(state, actor);
    let select = |mut rule: RecurringSchedule| {
        let Some((editor, name)) = apps.get(&rule.app_id) else {
            return Ok(ControlFlow::Continue(()));
        };
        let shared = rule.run_as == RunMode::App;
        let can_control = !shared || *editor;
        if !can_control {
            let Some(declaration) = &rule.declaration else {
                return Ok(ControlFlow::Continue(()));
            };
            let active = declarations.entry(rule.app_id.clone()).or_insert_with(|| {
                state
                    .apps
                    .active_manifest::<Manifest>(&rule.app_id)
                    .ok()
                    .flatten()
            });
            if !rule.steps.is_empty()
                || !active.as_ref().is_some_and(|(version, manifest)| {
                    *version == rule.version && manifest.schedules.contains_key(declaration)
                })
            {
                return Ok(ControlFlow::Continue(()));
            }
        }
        for step in &mut rule.steps {
            let Some((can_edit, name)) = apps.get(&step.app_id) else {
                return Ok(ControlFlow::Continue(()));
            };
            if shared && !can_edit {
                return Ok(ControlFlow::Continue(()));
            }
            step.app_name = name.clone();
        }
        let retired = describe_schedule(state, &mut versions, &mut rule, Some(&mut selections))?;
        let issue = match rule.last_state {
            Some(Uncertain) => Some("Check the destination before retrying"),
            _ if rule.version_unavailable => Some("Version unavailable"),
            _ if retired => Some("Version changed"),
            _ if rule.account_changed => Some("Account changed"),
            Some(AwaitingApproval) => Some("Review required"),
            _ if rule.last_failure == Some(Failure::AccessDenied) => Some("Check access"),
            _ if rule.last_failure == Some(Failure::InvalidInput) => Some("Check inputs"),
            _ if rule.suspended => Some("Suspended"),
            Some(Failed) => Some("Last run failed"),
            _ => None,
        };
        Ok(visit(Automation {
            rule,
            app_name: name.clone(),
            can_control,
            retired,
            issue,
        }))
    };
    state
        .jobs()?
        .visit_active_schedules(
            actor.subject(),
            &query.after,
            query.id.as_deref(),
            query.connection.as_deref(),
            select,
        )
        .map_err(job_error)
}

#[derive(Serialize)]
struct SchedulePage {
    schedules: Vec<RecurringSchedule>,
    #[serde(skip_serializing_if = "Option::is_none")]
    next_after: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ScheduleQuery {
    after: Option<String>,
}

async fn schedules(
    request: JobRequest,
    Query(query): Query<ScheduleQuery>,
) -> Reply<(HeaderMap, Json<Vec<RecurringSchedule>>)> {
    let page = listed_schedules(request, None, query.after).await?;
    let mut headers = HeaderMap::new();
    if let Some(after) = page.next_after {
        headers.insert(
            "x-runtap-next-after",
            after.parse().map_err(|_| ApiError::internal())?,
        );
    }
    Ok((headers, Json(page.schedules)))
}

fn visible_schedule(
    scope: &JobScope<'_>,
    rule: &RecurringSchedule,
    allow_shared: bool,
) -> super::Result<bool> {
    if rule.run_as == RunMode::App && !allow_shared {
        return Ok(false);
    }
    if rule.steps.is_empty() {
        return Ok(true);
    }
    let apps = rule
        .steps
        .iter()
        .map(|s| s.app_id.clone())
        .chain([scope.app.into()])
        .collect::<Vec<_>>();
    Ok(scope
        .state
        .accounts
        .can_run_workflow(&apps, scope.actor, rule.run_as == RunMode::App)?)
}

fn describe_schedule(
    state: &HostState,
    versions: &mut BTreeMap<String, Result<Option<String>, super::Failure>>,
    rule: &mut RecurringSchedule,
    selections: Option<&mut Selections<'_>>,
) -> super::Result<bool> {
    let details = mark_retired(state, versions, rule).and_then(|retired| {
        if let Some(selections) = selections {
            rule.show_accounts(selections)?;
        }
        Ok(retired)
    });
    match details {
        Err(JobError::Rejected(super::Failure::VersionUnavailable)) => {
            rule.version_unavailable = true;
            rule.next_due = None;
            Ok(false)
        }
        other => other,
    }
}

fn mark_retired(
    state: &HostState,
    versions: &mut BTreeMap<String, Result<Option<String>, super::Failure>>,
    rule: &mut RecurringSchedule,
) -> super::Result<bool> {
    let mut changed = |app: &str, version: &str| {
        versions
            .entry(app.to_owned())
            .or_insert_with(|| match state.apps.active_digest(app) {
                Err(crate::apps::StoreError::NotFound(_)) => Ok(None),
                result => result.map_err(|_| super::Failure::VersionUnavailable),
            })
            .as_ref()
            .map(|active| active.as_deref() != Some(version))
            .map_err(|&failure| JobError::Rejected(failure))
    };
    let mut retired = changed(&rule.app_id, &rule.version)?;
    for step in &mut rule.steps {
        step.retired = changed(&step.app_id, &step.version)?;
        retired |= step.retired;
    }
    Ok(retired)
}

async fn listed_schedules(
    request: JobRequest,
    workspace: Option<&AuthorizedAgent>,
    after: Option<String>,
) -> Reply<SchedulePage> {
    let (State(state), _, Path(app)) = &request;
    let allow_shared = match workspace {
        Some(agent) => state.accounts.workspace_editor(agent, app)?,
        None => true,
    };
    let show_accounts = workspace.is_none();
    job_scope(request, move |scope| {
        const PAGE_SIZE: usize = 100;
        let mut schedules = scope
            .store
            .recurring_matching(
                scope.app,
                Some(scope.viewer()),
                PAGE_SIZE + 1,
                after.as_deref(),
                |rule| visible_schedule(&scope, rule, allow_shared),
            )
            .map_err(job_error)?;
        let next_after = (schedules.len() > PAGE_SIZE).then(|| schedules[PAGE_SIZE - 1].cursor());
        schedules.truncate(PAGE_SIZE);
        let mut versions = BTreeMap::new();
        let mut selections = Selections::new(scope.state, scope.actor);
        for rule in &mut schedules {
            describe_schedule(
                scope.state,
                &mut versions,
                rule,
                show_accounts.then_some(&mut selections),
            )
            .map_err(job_error)?;
        }
        Ok(SchedulePage {
            schedules,
            next_after,
        })
    })
    .await
}

pub(crate) async fn workspace_schedules(
    state: &HostState,
    actor: &AuthorizedAgent,
    app: &str,
    after: Option<String>,
) -> Reply<Value> {
    let request = (
        State(state.clone()),
        actor.principal().clone(),
        Path(app.into()),
    );
    let page = listed_schedules(request, Some(actor), after).await?;
    if !state.accounts.workspace_allowed(actor)? {
        return Err(ApiError::not_found());
    }
    serde_json::to_value(page).map_err(|_| ApiError::internal())
}

async fn schedule_plan(request: JobItem) -> Reply<Json<Value>> {
    item_scope(request, |scope, id| {
        let (access, mut rule) = scope.schedule(id)?;
        if rule.cancelled_at.is_some()
            || !visible_schedule(&scope, &rule, scope.shared).map_err(job_error)?
        {
            return Err(ApiError::not_found());
        }
        let retired = describe_schedule(
            scope.state,
            &mut BTreeMap::new(),
            &mut rule,
            Some(&mut Selections::new(scope.state, scope.actor)),
        )
        .map_err(job_error)?;
        if retired || rule.version_unavailable || rule.account_changed {
            let db = scope.store.connect(false).map_err(job_error)?;
            let plan = access.plan(&db).map_err(job_error)?.schedule_plan(&rule);
            let plan_json =
                serde_json::to_string_pretty(&plan).map_err(|_| ApiError::internal())?;
            return Ok(Json(json!({"plan":plan,"plan_json":plan_json})));
        }
        with_schedule_execution(&scope, &access, &rule, ScheduleUse::Inspect, |plan| {
            Ok(Json(plan))
        })
    })
    .await
}

pub(crate) async fn workspace_schedule(
    state: &HostState,
    actor: &AuthorizedAgent,
    app: &str,
    id: &str,
    command: &str,
) -> Reply<Value> {
    let command = command.to_owned();
    let actor = actor.clone();
    let request = (
        State(state.clone()),
        actor.principal().clone(),
        Path((app.into(), id.into())),
    );
    let allow_shared = state.accounts.workspace_editor(&actor, app)?;
    item_scope(request, move |scope, id| {
        let (access, mut rule) = scope.schedule(id)?;
        if rule.cancelled_at.is_some()
            || !visible_schedule(&scope, &rule, allow_shared).map_err(job_error)?
        {
            return Err(ApiError::not_found());
        }
        let retired = mark_retired(scope.state, &mut BTreeMap::new(), &mut rule).map_err(job_error)?;
        let mut review = json!({"action": command, "schedule":rule, "retired":retired});
        if matches!(command.as_str(), "run" | "resume") {
            if retired || rule.suspended {
                return Err(ApiError(StatusCode::CONFLICT,
                    "This schedule is retired or suspended. Review the current app and create a replacement."));
            }
            if command == "run" && rule.paused {
                return Err(ApiError(StatusCode::CONFLICT, "Resume this schedule before running it."));
            }
            if command == "run"
                && !matches!(rule.last_state, None | Some(super::State::Completed | super::State::Cancelled | super::State::Failed))
            {
                return Err(ApiError(StatusCode::CONFLICT,
                    "Finish or cancel the current run in Runs before requesting another."));
            }
            review["execution"] = with_schedule_execution(&scope, &access, &rule, ScheduleUse::Agent(&actor), Ok)?;
        }
        Ok(review)
    }).await
}

struct WorkspaceControl {
    agent: AuthorizedAgent,
    execution: Value,
}

pub(crate) async fn workspace_control(
    state: &HostState,
    actor: &Principal,
    agent: &AuthorizedAgent,
    app: &str,
    reviewed: &Value,
    approved_id: String,
) -> Reply<Value> {
    let id = reviewed["schedule"]["id"]
        .as_str()
        .ok_or_else(ApiError::internal)?;
    let action = reviewed["action"].as_str().ok_or_else(ApiError::internal)?;
    let workspace = WorkspaceControl {
        agent: agent.clone(),
        execution: reviewed["execution"].clone(),
    };
    let request = (
        State(state.clone()),
        actor.clone(),
        Path((app.into(), id.into())),
    );
    let mut receipt = json!({"id":id,"action":action});
    match action {
        "pause" | "resume" => {
            set_pause(request, action == "pause", Some(workspace)).await?;
        }
        "run" => {
            receipt["job"] = json!(run_now(request, Some((workspace, approved_id))).await?);
        }
        "cancel" => {
            stop_schedule(request, Some(workspace)).await?;
        }
        _ => {
            return Err(ApiError(
                StatusCode::BAD_REQUEST,
                "Choose pause, resume, run or cancel.",
            ));
        }
    }
    Ok(receipt)
}

fn validate_schedule_name(name: Option<&str>) -> Reply<()> {
    if let Some(name) = name
        && (name.trim().is_empty()
            || name.trim() != name
            || name.chars().count() > 96
            || name.chars().any(|c| {
                c.is_control()
                    || matches!(c, '\u{061c}' | '\u{200e}'..='\u{200f}'
            | '\u{2028}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
            }))
    {
        return Err(ApiError(
            StatusCode::BAD_REQUEST,
            "Use a single line of up to 96 characters for the automation name. Remove spaces at either end.",
        ));
    }
    Ok(())
}

fn recurrence(
    every_seconds: Option<u32>,
    cron: Option<CronTiming>,
    due_at: Option<i64>,
) -> Reply<(Cadence, i64)> {
    match (every_seconds, cron, due_at) {
        (Some(every_seconds), None, Some(due)) => Ok((Cadence::Interval { every_seconds }, due)),
        (None, Some(cron), None) => Ok((Cadence::Calendar { cron }, 0)),
        _ => Err(ApiError(
            StatusCode::BAD_REQUEST,
            "Choose a starting time and interval, or a cron expression with a time zone.",
        )),
    }
}

async fn recur(
    request: JobRequest,
    headers: HeaderMap,
    Json(body): Json<ScheduleBody>,
) -> Reply<(StatusCode, Json<RecurringSchedule>)> {
    let (cadence, due_at) = recurrence(body.every_seconds, body.cron, body.due_at)?;
    validate_schedule_name(body.name.as_deref())?;
    let (target, review, identity) = schedule_target(
        &request,
        &body.tool,
        body.input,
        body.run_as,
        due_at,
        body.approval_required,
        crate::service::api::expected_version(&headers)?,
    )
    .await?;
    job_scope(request, move |scope| {
        let pins = [(scope.app.to_owned(), target.version.clone())];
        let rule = scope.enqueue(pins, identity.mode() == RunMode::App, || {
            scope.store.create_recurring_as(
                target,
                cadence,
                review,
                now_millis(),
                identity,
                body.name
                    .as_deref()
                    .map(super::recurring::ScheduleName::Label),
            )
        })?;
        Ok((StatusCode::CREATED, Json(rule)))
    })
    .await
}

async fn cancel_schedule(request: JobItem) -> Reply<StatusCode> {
    stop_schedule(request, None).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn stop_schedule(request: JobItem, workspace: Option<WorkspaceControl>) -> Reply<()> {
    schedule_control(request, true, workspace, |store, access| {
        store.cancel_recurring_for(
            access.app,
            access.id,
            now_millis(),
            Some((access.subject, access.shared)),
        )
    })
    .await
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PauseBody {
    paused: bool,
}

async fn pause_schedule(
    request: JobItem,
    Json(body): Json<PauseBody>,
) -> Reply<Json<RecurringSchedule>> {
    if !body.paused && request.0.restoring {
        return Err(ApiError(
            StatusCode::SERVICE_UNAVAILABLE,
            "Resume restored work before enabling schedules.",
        ));
    }
    set_pause(request, body.paused, None).await.map(Json)
}

async fn set_pause(
    request: JobItem,
    paused: bool,
    workspace: Option<WorkspaceControl>,
) -> Reply<RecurringSchedule> {
    schedule_control(request, paused, workspace, move |store, access| {
        store.set_recurring_paused(access, paused, now_millis())
    })
    .await
}

async fn run_schedule(request: JobItem) -> Reply<(StatusCode, Json<JobSummary>)> {
    Ok((StatusCode::ACCEPTED, Json(run_now(request, None).await?)))
}

async fn run_now(
    request: JobItem,
    reviewed: Option<(WorkspaceControl, String)>,
) -> Reply<JobSummary> {
    let (workspace, approved_id) = reviewed.unzip();
    schedule_control(request, false, workspace, move |store, access| {
        store.run_recurring_now(access, now_millis(), approved_id)
    })
    .await
}

async fn schedule_control<T: Send + 'static>(
    request: JobItem,
    stopping: bool,
    workspace: Option<WorkspaceControl>,
    control: impl FnOnce(&JobStore, ScheduleAccess<'_>) -> super::Result<T> + Send + 'static,
) -> Reply<T> {
    item_scope(request, move |scope, id| {
        let JobScope {
            state,
            store,
            app,
            actor,
            ..
        } = scope;
        let (access, rule) = scope.schedule(id)?;
        let editing = rule.run_as == RunMode::App;
        let agent = workspace.as_ref().map(|w| &w.agent);
        if let Some(agent) = agent
            && (rule.cancelled_at.is_some()
                || (editing && !state.accounts.workspace_editor(agent, app)?))
        {
            return Err(ApiError::not_found());
        }
        if stopping {
            let apps =
                std::iter::once(app).chain(rule.steps.iter().map(|step| step.app_id.as_str()));
            return state
                .accounts
                .with_job_access(
                    apps.map(|app| (app, &[][..], None)),
                    actor,
                    editing,
                    agent,
                    |_| control(store, access),
                )?
                .map_err(job_error);
        }
        with_schedule_execution(
            &scope,
            &access,
            &rule,
            agent.map_or(ScheduleUse::Direct, ScheduleUse::Agent),
            |execution| {
                if workspace.as_ref().is_some_and(|w| w.execution != execution) {
                    return Err(ApiError(
                        StatusCode::CONFLICT,
                        "Schedule or accounts changed. Review the current schedule again.",
                    ));
                }
                control(
                    store,
                    ScheduleAccess {
                        active_version: Some(&rule.version),
                        ..access
                    },
                )
                .map_err(job_error)
            },
        )
    })
    .await
}

enum ScheduleUse<'a> {
    Direct,
    Inspect,
    Agent(&'a AuthorizedAgent),
}

fn with_schedule_execution<T>(
    scope: &JobScope<'_>,
    access: &ScheduleAccess<'_>,
    rule: &RecurringSchedule,
    purpose: ScheduleUse<'_>,
    apply: impl FnOnce(Value) -> Reply<T>,
) -> Reply<T> {
    let (agent, preview) = match purpose {
        ScheduleUse::Direct => (None, false),
        ScheduleUse::Inspect => (None, true),
        ScheduleUse::Agent(agent) => (Some(agent), true),
    };
    let editing = rule.run_as == RunMode::App;
    let pins = rule
        .steps
        .iter()
        .map(|s| (s.app_id.clone(), s.version.clone()))
        .chain([(scope.app.into(), rule.version.clone())]);
    let mut steps: Vec<_> = rule
        .steps
        .iter()
        .map(|s| (s.app_id.as_str(), s.tool.as_str()))
        .collect();
    if steps.is_empty() {
        steps.push((scope.app, rule.tool.as_str()));
    }
    let mut targets = BTreeMap::new();
    if preview || rule.restricted() {
        for (app, version) in pins.clone() {
            if targets.contains_key(&app) || !steps.iter().any(|(id, _)| *id == app) {
                continue;
            }
            if !scope.state.accounts.can_use(&app, scope.actor)? {
                return Err(ApiError::not_found());
            }
            let target = active_target(scope.state, &app)?;
            if target.0 != version {
                return Err(crate::apps::StoreError::StaleVersion.into());
            }
            targets.insert(app, target);
        }
    }
    let slots = workflow_slots(&targets, &steps, !editing);
    scope.with_pins(pins, editing, &slots, agent, Some(rule), |links| {
        if !preview {
            return apply(Value::Null);
        }
        if links.selected
            && !rule.restricted()
            && slots.values().flatten().any(|slot| slot.scope == SlotScope::Personal)
        {
            return Err(ApiError(
                StatusCode::FORBIDDEN,
                "This schedule follows all linked personal accounts. Run it in Automations or request one limited to selected accounts.",
            ));
        }
        let db = scope.store.connect(false).map_err(job_error)?;
        let request = access.plan(&db).map_err(job_error)?;
        let review = request.review(
            &request.schedule_plan(rule), agent.map(AuthorizedAgent::principal), &targets, &slots, links.accounts,
        )?;
        apply(review)
    })
}

pub(super) async fn schedule_target(
    request: &JobRequest,
    tool: &str,
    input: Value,
    run_as: RunMode,
    due_at: i64,
    require_review: bool,
    expected: Option<String>,
) -> Reply<(Schedule, bool, RunIdentity)> {
    let (state, actor, Path(app)) = request;
    let identity = job_scope(
        (state.clone(), actor.clone(), Path(app.clone())),
        move |scope| scope.run_identity(run_as),
    )
    .await?;
    check_input_numbers(&input)?;
    let runtime = state.runtime()?;
    let call = runtime
        .prepare_invocation(
            app,
            tool,
            input,
            crate::apps::runtime::InvokeAs::User(actor.clone()),
            expected,
        )
        .await?;
    let (target, review) = runtime
        .plan_run(call, due_at, run_as, require_review)
        .await?;
    Ok((target, review, identity))
}

async fn cancel(request: JobItem) -> Reply<StatusCode> {
    item_scope(request, |scope, id| {
        scope.job(id)?;
        scope
            .store
            .cancel(id, now_millis())
            .map(|()| StatusCode::NO_CONTENT)
            .map_err(job_error)
    })
    .await
}

async fn approve(request: JobItem, Json(decision): Json<ApprovalDecision>) -> Reply<StatusCode> {
    item_scope(request, move |scope, id| {
        let run = scope.job(id)?;
        with_job_review(&scope, &run, true, |review, bindings| {
            if decision.token != review.token {
                return Err(ApiError(
                    StatusCode::CONFLICT,
                    "The approval changed. Review the run again.",
                ));
            }
            scope
                .store
                .approve_reviewed(scope.app, id, &review.input, &bindings)
                .map(|()| StatusCode::NO_CONTENT)
                .map_err(job_error)
        })
    })
    .await
}

async fn review_approval(request: JobItem) -> Reply<Json<ApprovalReview>> {
    item_scope(request, |scope, id| {
        let run = scope.job(id)?;
        let mut review = with_job_review(&scope, &run, false, |review, _| Ok(review))?;
        if let RunIdentity::Workflow {
            selected_by_app, ..
        } = &run.identity
            && !selected_by_app.is_empty()
        {
            review.blocked_step = Selections::new(scope.state, scope.actor)
                .blocked_successor(scope.store, id)
                .map_err(job_error)?;
        }
        Ok(Json(review))
    })
    .await
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ApprovalDecision {
    token: String,
}

#[derive(Serialize)]
struct ApprovalReview {
    token: String,
    input: Value,
    input_json: String,
    accounts: Vec<ApprovalAccount>,
    public_origins: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    blocked_step: Option<BlockedStep>,
}

fn with_job_review<T>(
    scope: &JobScope<'_>,
    job: &super::Job,
    pin_version: bool,
    review: impl FnOnce(ApprovalReview, ApprovalBindings) -> Reply<T>,
) -> Reply<T> {
    let JobScope {
        state,
        store,
        actor,
        ..
    } = *scope;
    let app = &job.summary.app_id;
    let (input, workflow) = store
        .review_target(app, &job.summary.id)
        .map_err(job_error)?;
    let runtime = state.runtime()?;
    let (active, manifest) = runtime.active_manifest(app)?;
    if active != job.summary.version {
        return Err(ApiError(
            StatusCode::CONFLICT,
            if workflow.is_some() {
                "Restore the original app version to review this step. If a database migration prevents that, terminate the run and check completed steps before starting again."
            } else {
                "The run targets a different app version."
            },
        ));
    }
    let manifest: Manifest = serde_json::from_value(manifest).map_err(|_| ApiError::internal())?;
    let prepare_review = || {
        runtime.with_job_account_review(job, actor, &manifest, workflow.as_ref(), |slots, links, origins| {
            let (accounts, bindings) = review_accounts(&manifest, slots, links)?;
            let scoped = (
                &job.summary.id,
                &active,
                &input,
                &accounts,
                &bindings,
                origins,
            );
            let encoded = serde_json::to_vec(&scoped).map_err(|_| ApiError::internal())?;
            let token = hex::encode(Sha256::digest(encoded));
            let input_json =
                serde_json::to_string_pretty(&input).map_err(|_| ApiError::internal())?;
            review(
                ApprovalReview {
                    token,
                    input,
                    input_json,
                    accounts,
                    public_origins: origins.to_vec(),
                    blocked_step: None,
                },
                bindings,
            )
        }).map_err(|error| match error {
            crate::apps::runtime::InvocationError::Account(crate::access::AccountError::StaleApproval) if workflow.is_some() || job.selected_accounts.is_some() => {
                let change = job.selected_accounts.as_ref().and_then(|pins|
                    Selections::new(state, actor).change(app, pins).ok().flatten());
                let message = match (workflow.is_some(), change) {
                    (true, Some(AccountChange::Replace)) => "This run can no longer use the reviewed account. Check completed steps before requesting a new run.",
                    (true, _) => "The workflow account changed. Restore the original account to review this step, or stop the workflow.",
                    (false, Some(AccountChange::Relink)) => "Restore the original link before reviewing, or cancel this run.",
                    (false, _) => "The reviewed account changed. Check remaining work before you request a new run with the current account.",
                };
                ApiError(StatusCode::CONFLICT, message)
            },
            error => ApiError::from(error),
        })?
    };
    if pin_version {
        state
            .apps
            .pin_versions([(app.clone(), active.clone())], prepare_review)?
    } else {
        prepare_review()
    }
}

async fn read_job(request: JobItem) -> Reply<Json<Value>> {
    item_scope(request, |scope, id| {
        let mut job = scope.job(id)?;
        scope.check_waiting([&mut job.summary])?;
        let mut details = json!({
            "job":job.summary,"run_as":job.identity.mode(),"result":job.result,
            "result_omitted":job.result_omitted,"failure":job.failure,
        });
        if matches!(
            job.summary.state,
            super::State::Pending | super::State::Failed | super::State::Uncertain
        ) && !job.summary.waiting_for_input
        {
            details["input_json"] = json!(scope.store.scheduled_input(id).map_err(job_error)?);
        }
        Ok(Json(details))
    })
    .await
}

async fn workflows(request: JobRequest) -> Reply<Json<Vec<Workflow>>> {
    job_scope(request, |scope| {
        let mut workflows = scope
            .store
            .workflows_matching(
                scope.app,
                Some((&scope.state.accounts, scope.actor, scope.shared)),
                100,
            )
            .map_err(job_error)?;
        scope.check_waiting(workflows.iter_mut().flat_map(|flow| &mut flow.steps))?;
        Ok(Json(workflows))
    })
    .await
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct WorkflowBody {
    name: Option<String>,
    due_at: Option<i64>,
    cron: Option<CronTiming>,
    every_seconds: Option<u32>,
    steps: Vec<WorkflowStepBody>,
    #[serde(default)]
    run_as: RunMode,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct WorkflowStepBody {
    app_id: Option<String>,
    version: Option<String>,
    tool: String,
    input: Value,
    #[serde(default)]
    approval_required: bool,
    #[serde(default)]
    from_previous: BTreeMap<String, String>,
}

impl WorkflowStepBody {
    fn validate_input(&self, schema: &Value) -> Reply<()> {
        if self.from_previous.is_empty() {
            return validate_input(schema, &self.input);
        }
        let mut partial = self.input.clone();
        let fields = partial
            .as_object_mut()
            .ok_or_else(|| job_error(JobError::Invalid("workflow input bindings")))?;
        for name in self.from_previous.keys() {
            fields.insert(name.clone(), Value::Null);
        }
        let validator = jsonschema::options()
            .offline()
            .build(schema)
            .map_err(|_| ApiError::internal())?;
        let impossible = validator.iter_errors(&partial).any(|error| {
            let mut path = error.evaluation_path().segments();
            use jsonschema::paths::LocationSegment::Property;
            while let Some(Property(keyword)) = path.next() {
                match keyword.as_ref() {
                    "$ref" | "$dynamicRef" => continue,
                    "allOf" | "dependentSchemas" => {
                        path.next();
                    }
                    "properties" | "patternProperties" => {
                        path.next();
                        return path.next().is_none()
                            || self.input.pointer(error.instance_path().as_str()).is_some();
                    }
                    "additionalProperties" => {
                        return self.input.pointer(error.instance_path().as_str()).is_some();
                    }
                    "type" | "required" | "dependentRequired" | "propertyNames"
                    | "minProperties" | "maxProperties" => return true,
                    _ => return false,
                }
            }
            true
        });
        if impossible {
            return Err(ApiError(
                StatusCode::BAD_REQUEST,
                "The input and fields from the previous step do not match the tool schema.",
            ));
        }
        Ok(())
    }
}

async fn create_workflow(
    request: JobRequest,
    Json(body): Json<WorkflowBody>,
) -> Reply<(StatusCode, Json<Value>)> {
    for step in &body.steps {
        check_input_numbers(&step.input)?;
    }
    let workflow = submit_workflow(request, body, None).await?;
    Ok((StatusCode::CREATED, Json(workflow)))
}

fn workflow_slots<'a>(
    targets: &'a BTreeMap<String, (String, Manifest)>,
    steps: &[(&str, &str)],
    personal: bool,
) -> BTreeMap<&'a str, Vec<Slot<'a>>> {
    let mut slots = BTreeMap::new();
    for (id, (_, manifest)) in targets {
        let tools: Vec<_> = manifest
            .tools
            .iter()
            .filter(|tool| steps.contains(&(id.as_str(), tool.name.as_str())))
            .collect();
        let allowed = manifest
            .accounts
            .iter()
            .filter(|(name, _)| tools.iter().any(|tool| tool.permits_account(name)))
            .map(|(name, declaration)| Slot::for_account(name, declaration))
            .filter(|slot| personal || slot.scope == SlotScope::App)
            .collect();
        slots.insert(id.as_str(), allowed);
    }
    slots
}

pub(super) async fn submit_workflow(
    job: JobRequest,
    body: WorkflowBody,
    review: Option<super::workspace::WorkflowReview>,
) -> Reply<Value> {
    if !(1..=MAX_STEPS).contains(&body.steps.len()) {
        return Err(ApiError(
            StatusCode::BAD_REQUEST,
            "A workflow needs one to sixteen steps.",
        ));
    }
    let (cadence, due_at) = if body.every_seconds.is_some() || body.cron.is_some() {
        validate_schedule_name(body.name.as_deref())?;
        let (cadence, due) = recurrence(body.every_seconds, body.cron, body.due_at)?;
        (Some(cadence), due)
    } else {
        if body.name.is_some() {
            return Err(ApiError(
                StatusCode::BAD_REQUEST,
                "Only recurring workflows have a name. Omit name for a single run.",
            ));
        }
        (
            None,
            body.due_at
                .ok_or(ApiError(StatusCode::BAD_REQUEST, "Choose a run time."))?,
        )
    };
    let personal = body.run_as == RunMode::Personal;
    let (state, actor, Path(app)) = &job;
    let (mut request, targets, policies) = job_scope(
        (state.clone(), actor.clone(), Path(app.clone())),
        move |scope| {
            scope.run_identity(body.run_as)?;
            let JobScope {
                state, app, actor, ..
            } = scope;
            let mut policies = Vec::new();
            let mut scoped = personal;
            let mut steps = Vec::with_capacity(body.steps.len());
            let mut targets = BTreeMap::new();
            for step in body.steps {
                let target = step.app_id.as_deref().unwrap_or(app);
                if target != app {
                    let permitted = if personal {
                        state.accounts.can_use(target, actor)?
                    } else {
                        state.accounts.can_edit(target, actor)?
                    };
                    if !permitted {
                        return Err(ApiError::not_found());
                    }
                    scoped = true;
                }
                let (version, manifest) = match targets.entry(target.to_owned()) {
                    std::collections::btree_map::Entry::Occupied(entry) => entry.into_mut(),
                    std::collections::btree_map::Entry::Vacant(entry) => {
                        entry.insert(active_target(state, target)?)
                    }
                };
                if step.version.as_ref().is_some_and(|expected| expected != version) {
                    return Err(ApiError(
                        StatusCode::CONFLICT,
                        "A workflow step targets a different build. Check the active versions and review the plan again.",
                    ));
                }
                let tool = tool_definition(manifest, &step.tool)?;
                step.validate_input(&tool.input)?;
                if step.from_previous.is_empty() && tool.approval_policy.is_some() {
                    policies.push(steps.len());
                }
                steps.push(WorkflowStep {
                    selected_accounts: None,
                    target: Schedule {
                        app_id: target.into(),
                        version: version.clone(),
                        tool: step.tool,
                        input: step.input,
                        effect: effect(manifest, tool, body.run_as != RunMode::App),
                        due_at,
                    },
                    approval_required: step.approval_required || tool.static_approval(),
                    from_previous: step.from_previous,
                });
            }
            let owner = scoped.then(|| WorkflowOwner {
                subject: actor.subject().into(),
                personal,
            });
            let request = WorkflowRequest::new(app.into(), steps, owner);
            request.validate().map_err(job_error)?;
            Ok((request, targets, policies))
        },
    )
    .await?;
    for index in policies {
        let step = &mut request.steps[index];
        let target = &mut step.target;
        let (schedule, required, _) = schedule_target(
            &(state.clone(), actor.clone(), Path(target.app_id.clone())),
            &target.tool,
            target.input.take(),
            body.run_as,
            due_at,
            step.approval_required,
            Some(target.version.clone()),
        )
        .await?;
        step.target = schedule;
        step.approval_required = required;
    }
    job_scope(job, move |scope| {
        save_workflow(scope, request, targets, cadence, body.name, review)
    })
    .await
}

fn save_workflow(
    scope: JobScope<'_>,
    mut request: WorkflowRequest,
    mut targets: BTreeMap<String, (String, Manifest)>,
    cadence: Option<Cadence>,
    name: Option<String>,
    review: Option<super::workspace::WorkflowReview>,
) -> Reply<Value> {
    let JobScope {
        state,
        store,
        app,
        actor,
        ..
    } = scope;
    let personal = request.owner.as_ref().is_some_and(|owner| owner.personal);
    if review.is_some() && !targets.contains_key(app) {
        return Err(ApiError(
            StatusCode::BAD_REQUEST,
            "Choose an app used in the workflow as its owner.",
        ));
    }
    let root = if cadence.is_some() {
        if !targets.contains_key(app) {
            targets.insert(app.into(), active_target(state, app)?);
        }
        Some(targets[app].0.clone())
    } else {
        None
    };
    let slots = if review.is_some() {
        if let Some(mut timing) = cadence.clone() {
            timing
                .initial_due(request.steps[0].target.due_at, now_millis())
                .map_err(job_error)?;
        }
        for step in &request.steps {
            super::schedule_input(&step.target, now_millis()).map_err(job_error)?;
        }
        let steps: Vec<_> = request
            .steps
            .iter()
            .map(|s| (s.target.app_id.as_str(), s.target.tool.as_str()))
            .collect();
        workflow_slots(&targets, &steps, personal)
    } else {
        BTreeMap::new()
    };
    let pins = targets
        .iter()
        .map(|(app, (version, _))| (app.clone(), version.clone()));
    let agent = review.as_ref().map(|r| r.agent.clone());
    let workspace = agent.as_ref();
    scope.with_pins(pins, !personal, &slots, workspace, None, |links| {
        if let Some(review) = review
            && let Some(preview) = review.check(actor, &mut request, &targets, &slots, links)?
        {
            return Ok(preview);
        }
        let now = now_millis();
        let saved = if let Some((cadence, version)) = cadence.zip(root) {
            let cli = actor.cli.as_ref().map(|session| session.grant());
            let origin = workspace
                .map(|agent| agent.grant_id())
                .or(cli.as_deref())
                .map(|id| (actor.subject(), id));
            serde_json::to_value(
                store
                    .schedule_workflow(request, &version, cadence, name.as_deref(), origin, now)
                    .map_err(job_error)?,
            )
        } else {
            serde_json::to_value(store.create_workflow(request, now).map_err(job_error)?)
        };
        saved.map_err(|_| ApiError::internal())
    })
}

async fn workflow(request: JobItem) -> Reply<Json<Workflow>> {
    item_scope(request, |scope, id| {
        let mut workflow = scope.workflow(id)?;
        scope.check_waiting(&mut workflow.steps)?;
        Ok(Json(workflow))
    })
    .await
}

async fn cancel_workflow(request: JobItem) -> Reply<Json<Workflow>> {
    item_scope(request, |scope, id| {
        scope.workflow(id)?;
        job_json(scope.store.cancel_workflow(scope.app, id, now_millis()))
    })
    .await
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct StartAuthoredBody {
    workflow: String,
    input: Value,
    key: Option<String>,
    #[serde(default = "personal_mode")]
    run_as: RunMode,
}

fn personal_mode() -> RunMode {
    RunMode::Personal
}

async fn start_authored(
    request: JobRequest,
    Json(body): Json<StartAuthoredBody>,
) -> Reply<(StatusCode, Json<AuthoredRun>)> {
    job_scope(request, move |scope| {
        scope.run_identity(body.run_as)?;
        let runtime = scope.state.runtime()?;
        let input = AuthoredStartInput {
            workflow: body.workflow,
            input: body.input,
            key: body.key,
        };
        let created = runtime.begin_authored_run(
            scope.store,
            scope.actor,
            scope.app,
            body.run_as == RunMode::App,
            input,
        )?;
        Ok((StatusCode::CREATED, Json(created)))
    })
    .await
}

async fn authored_runs(
    request: JobRequest,
    Query(input): Query<AuthoredListInput>,
) -> Reply<Json<AuthoredPage>> {
    job_scope(request, move |scope| {
        let mut page = scope
            .store
            .authored_page(scope.app, input, |job| {
                scope.can_see_authored(&job.identity)
            })
            .map_err(job_error)?;
        scope.check_authored(&mut page.items)?;
        Ok(Json(page))
    })
    .await
}

async fn authored_run(request: JobItem) -> Reply<Json<AuthoredRun>> {
    item_scope(request, |scope, id| {
        let mut run = scope
            .store
            .authored_run(scope.app, id, |job| scope.can_see_authored(&job.identity))
            .map_err(job_error)?;
        scope.check_authored(std::slice::from_mut(&mut run))?;
        Ok(Json(run))
    })
    .await
}

async fn terminate_authored(request: JobItem) -> Reply<Json<AuthoredRun>> {
    item_scope(request, |scope, id| {
        job_json(
            scope
                .store
                .terminate_authored(scope.app, id, |job| scope.can_see_authored(&job.identity)),
        )
    })
    .await
}

async fn webhooks(request: JobRequest) -> Reply<Json<Vec<Webhook>>> {
    job_scope(request, |scope| {
        scope.require_editor()?;
        job_json(scope.store.list_webhooks(scope.app, 100))
    })
    .await
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct WebhookBody {
    tool: String,
}

async fn create_webhook(
    request: JobRequest,
    Json(body): Json<WebhookBody>,
) -> Reply<(StatusCode, Json<Value>)> {
    job_scope(request, move |scope| {
        scope.require_editor()?;
        let JobScope {
            state, store, app, ..
        } = scope;
        let (version, manifest) = active_target(state, app)?;
        let tool = tool_definition(&manifest, &body.tool)?;
        let pins = [(app.to_owned(), version.clone())];
        let issued = scope.enqueue(pins, true, || {
            store.create_webhook(
                WebhookRequest {
                    app_id: app.into(),
                    version,
                    tool: body.tool,
                    effect: effect(&manifest, tool, false),
                },
                now_millis(),
            )
        })?;
        let path = format!("/webhooks/{}", issued.webhook.id);
        Ok((
            StatusCode::CREATED,
            Json(json!({
                "webhook": issued.webhook,
                "path": path,
                "key": issued.key.as_str(),
            })),
        ))
    })
    .await
}

async fn revoke_webhook(request: JobItem) -> Reply<StatusCode> {
    item_scope(request, |scope, id| {
        scope.require_editor()?;
        scope
            .store
            .revoke_webhook(scope.app, id, now_millis())
            .map(|()| StatusCode::NO_CONTENT)
            .map_err(job_error)
    })
    .await
}

async fn deliver(
    State(state): State<HostState>,
    Path(webhook): Path<String>,
    headers: HeaderMap,
    Json(input): Json<Value>,
) -> Reply<(StatusCode, Json<WebhookDelivery>)> {
    blocking(move || {
        let credential = headers
            .get(header::AUTHORIZATION)
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.split_once(' '))
            .filter(|(scheme, _)| scheme.eq_ignore_ascii_case("bearer"))
            .map(|(_, key)| key)
            .ok_or_else(|| job_error(JobError::Unauthorized))?;
        let store = state.jobs()?;
        let target = store
            .authenticate_webhook(&webhook, credential)
            .map_err(job_error)?;
        let delivery = headers
            .get("idempotency-key")
            .and_then(|value| value.to_str().ok())
            .ok_or(ApiError(
                StatusCode::BAD_REQUEST,
                "An Idempotency-Key header is required.",
            ))?;
        let manifest = state.apps.manifest(&target.app_id, &target.version)?;
        let tool = manifest::tool(&manifest, &target.tool).ok_or_else(ApiError::not_found)?;
        check_input_numbers(&input)?;
        validate_input(&tool.definition["input"], &input)?;
        let approval_required = tool.definition["approval"].as_bool() == Some(true)
            && tool.definition["approvalPolicy"].is_null();
        let result = state
            .apps
            .with_active_version(&target.app_id, |active_version| {
                store.deliver_webhook(
                    &webhook,
                    credential,
                    delivery,
                    input,
                    now_millis(),
                    WebhookTarget {
                        active_version,
                        approval_required,
                    },
                )
            })?
            .map_err(job_error)?;
        Ok((StatusCode::ACCEPTED, Json(result)))
    })
    .await
}

async fn item_scope<T: Send + 'static>(
    (state, actor, Path((app, id))): JobItem,
    action: impl FnOnce(JobScope<'_>, &str) -> Reply<T> + Send + 'static,
) -> Reply<T> {
    job_scope((state, actor, Path(app)), move |scope| action(scope, &id)).await
}

pub(super) async fn job_scope<T: Send + 'static>(
    (State(state), actor, Path(app)): JobRequest,
    action: impl FnOnce(JobScope<'_>) -> Reply<T> + Send + 'static,
) -> Reply<T> {
    blocking(move || {
        let shared = state.accounts.can_edit(&app, &actor)?;
        if !shared && !state.accounts.can_use(&app, &actor)? {
            return Err(ApiError::not_found());
        }
        let store = state.jobs()?;
        action(JobScope {
            state: &state,
            store,
            app: &app,
            actor: &actor,
            shared,
        })
    })
    .await
}

pub(super) struct JobScope<'a> {
    pub(super) state: &'a HostState,
    pub(super) store: &'a JobStore,
    pub(super) app: &'a str,
    pub(super) actor: &'a Principal,
    pub(super) shared: bool,
}

impl JobScope<'_> {
    pub(super) fn enqueue<T>(
        &self,
        pins: impl IntoIterator<Item = (String, String)>,
        editing: bool,
        action: impl FnOnce() -> super::Result<T>,
    ) -> Reply<T> {
        self.with_pins(pins, editing, &BTreeMap::new(), None, None, |_| {
            action().map_err(job_error)
        })
    }

    fn with_pins<T>(
        &self,
        pins: impl IntoIterator<Item = (String, String)>,
        editing: bool,
        slots: &BTreeMap<&str, Vec<Slot<'_>>>,
        workspace: Option<&AuthorizedAgent>,
        rule: Option<&RecurringSchedule>,
        action: impl FnOnce(JobLinks<'_>) -> Reply<T>,
    ) -> Reply<T> {
        let pins: Vec<_> = pins.into_iter().collect();
        self.state.apps.pin_versions(pins.iter().cloned(), || {
            let apps = std::iter::once(self.app)
                .chain(
                    pins.iter()
                        .map(|(app, _)| app.as_str())
                        .filter(|app| *app != self.app),
                )
                .map(|app| {
                    (
                        app,
                        slots.get(app).map_or(&[][..], Vec::as_slice),
                        rule.and_then(|r| r.selection(app)),
                    )
                });
            self.state
                .accounts
                .with_job_access(apps, self.actor, editing, workspace, action)
        })??
    }

    fn schedule<'a>(&'a self, id: &'a str) -> Reply<(ScheduleAccess<'a>, RecurringSchedule)> {
        let access = ScheduleAccess {
            app: self.app,
            id,
            active_version: None,
            subject: self.actor.subject(),
            shared: self.shared,
        };
        let rule = access
            .read(&self.store.connect(false).map_err(job_error)?)
            .map_err(job_error)?;
        Ok((access, rule))
    }

    fn viewer(&self) -> (&str, bool) {
        (self.actor.subject(), self.shared)
    }

    pub(super) fn run_identity(&self, mode: RunMode) -> Reply<RunIdentity> {
        match mode {
            RunMode::App if self.shared => Ok(RunIdentity::App),
            RunMode::Personal => Ok(RunIdentity::personal(self.actor)),
            _ => Err(ApiError(
                StatusCode::FORBIDDEN,
                "Choose your personal identity or ask an app editor to schedule a shared run.",
            )),
        }
    }

    fn require_editor(&self) -> Reply<()> {
        self.shared.then_some(()).ok_or_else(ApiError::not_found)
    }

    fn visible(&self, identity: &RunIdentity) -> super::Result<bool> {
        identity.visible_to(&self.state.accounts, self.actor, self.shared)
    }

    fn can_see_authored(&self, identity: &RunIdentity) -> bool {
        self.visible(identity).unwrap_or(false)
    }

    fn check_authored(&self, runs: &mut [AuthoredRun]) -> Reply<()> {
        let ids = runs
            .iter()
            .filter_map(|run| run.review.as_ref().map(|review| review.id.as_str()));
        let mut contexts = review_contexts(self.state, self.actor, ids).map_err(job_error)?;
        for review in runs.iter_mut().filter_map(|run| run.review.as_mut()) {
            review.account_issue = contexts
                .remove(&review.id)
                .and_then(|context| context.issue);
        }
        Ok(())
    }

    fn check_waiting<'a>(&self, jobs: impl IntoIterator<Item = &'a mut JobSummary>) -> Reply<()> {
        let waiting = jobs
            .into_iter()
            .filter(|job| {
                matches!(
                    job.state,
                    super::State::AwaitingApproval | super::State::Pending
                )
            })
            .collect::<Vec<_>>();
        let mut contexts = review_contexts(
            self.state,
            self.actor,
            waiting.iter().map(|job| job.id.as_str()),
        )
        .map_err(job_error)?;
        for job in waiting {
            job.review = contexts.remove(&job.id);
        }
        Ok(())
    }

    fn job(&self, id: &str) -> Reply<super::Job> {
        let job = self.store.get(id).map_err(job_error)?;
        if job.summary.app_id != self.app || !self.visible(&job.identity).map_err(job_error)? {
            return Err(ApiError::not_found());
        }
        Ok(job)
    }

    fn workflow(&self, id: &str) -> Reply<Workflow> {
        let workflow = self.store.workflow(self.app, id).map_err(job_error)?;
        if !self.visible(&workflow.identity).map_err(job_error)? {
            return Err(ApiError::not_found());
        }
        Ok(workflow)
    }
}

fn job_json<T>(result: super::Result<T>) -> Reply<Json<T>> {
    result.map(Json).map_err(job_error)
}

pub(super) fn active_target(state: &HostState, app: &str) -> Reply<(String, Manifest)> {
    state.runtime()?;
    state.apps.active_manifest(app)?.ok_or(ApiError(
        StatusCode::CONFLICT,
        "Deploy the app before scheduling a tool.",
    ))
}

pub(super) fn tool_definition<'a>(manifest: &'a Manifest, tool: &str) -> Reply<&'a ToolDefinition> {
    manifest
        .tools
        .iter()
        .find(|item| item.name == tool)
        .ok_or_else(ApiError::not_found)
}

fn check_input_numbers(input: &Value) -> Reply<()> {
    crate::apps::runtime::check_input_numbers(input)
        .map_err(|message| ApiError(StatusCode::BAD_REQUEST, message))
}

fn validate_input(schema: &Value, input: &Value) -> Reply<()> {
    let validator = jsonschema::options()
        .offline()
        .build(schema)
        .map_err(|_| ApiError::internal())?;
    if !validator.is_valid(input) {
        return Err(ApiError(
            StatusCode::BAD_REQUEST,
            "The input does not match the tool schema.",
        ));
    }
    Ok(())
}

pub(super) fn job_error(error: JobError) -> ApiError {
    match error {
        JobError::NotFound => ApiError::not_found(),
        JobError::Unauthorized => ApiError(
            StatusCode::UNAUTHORIZED,
            "Webhook authentication is required.",
        ),
        JobError::Conflict => ApiError(
            StatusCode::CONFLICT,
            "That request conflicts with existing work.",
        ),
        JobError::Invalid("workflow input bindings") => ApiError(
            StatusCode::BAD_REQUEST,
            "Bind unique input fields to JSON Pointers from the previous step. The first step needs literal input.",
        ),
        JobError::ScheduleConflict(message) => ApiError(StatusCode::CONFLICT, message),
        JobError::Invalid("cron expression")
        | JobError::Invalid("use a five-field cron expression") => ApiError(
            StatusCode::BAD_REQUEST,
            "Enter a valid five-field cron expression, for example 30 9 * * MON-FRI.",
        ),
        JobError::Invalid("cron expression has no upcoming occurrence") => ApiError(
            StatusCode::BAD_REQUEST,
            "This cron expression has no upcoming occurrence. Check the day and month.",
        ),
        JobError::Invalid("use an IANA time zone such as UTC or America/New_York") => ApiError(
            StatusCode::BAD_REQUEST,
            "Enter an IANA time zone, for example UTC or America/New_York.",
        ),
        JobError::Invalid("schedule cursor") => ApiError(
            StatusCode::BAD_REQUEST,
            "Use the schedule cursor from the previous page.",
        ),
        JobError::Invalid("recurrence interval") => ApiError(
            StatusCode::BAD_REQUEST,
            "Set every_seconds between 60 and 31536000.",
        ),
        JobError::Invalid(_) => {
            ApiError(StatusCode::BAD_REQUEST, "Invalid schedule or tool input.")
        }
        _ => ApiError::internal(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        access::{Accounts, AppRole, users::Users},
        jobs::Effect,
        net::PublicHttp,
        service::{Profile, hosted_test_state},
    };
    use std::sync::Arc;

    #[tokio::test]
    async fn unavailable_destination_keeps_healthy_automations_and_hides_unverified_declarations() {
        use crate::apps::{Build, SourceFile};
        use crate::jobs::recurring::ScheduleName;

        let dir = tempfile::tempdir().unwrap();
        let profile = Profile::open(Some(dir.path().join("profile"))).unwrap();
        let owner = crate::access::users::fixture_principal(profile.dir(), "owner");
        let member = crate::access::users::fixture_principal(profile.dir(), "member");
        let users = Arc::new(Users::open(profile.dir()).unwrap());
        let accounts = Arc::new(Accounts::open(profile.dir()).unwrap());
        let store = JobStore::open(profile.dir().join("jobs.sqlite")).unwrap();
        let outbox = profile.dir().join("apps/outbox.sqlite3");
        let mut host = hosted_test_state(
            profile,
            accounts.clone(),
            users,
            PublicHttp::new().unwrap(),
            None,
            "https://runtap.test",
        );
        Arc::get_mut(&mut host).unwrap().jobs = Some(store.clone());
        let target = |app: &str, user: &Principal, due_at| {
            accounts.register_app(app, user).unwrap();
            host.apps.create(app).unwrap();
            let source = SourceFile {
                path: "app.ts".into(),
                bytes: app.into(),
            };
            let build = Build {
                source_revision: host.apps.save_source(app, &[source]).unwrap(),
                runtime: "fixture".into(),
                artifact: app.into(),
                manifest: json!({"migrations":[],"skills":{},"publicOrigins":[],"accounts":{},
                    "tools":[{"name":"record","input":{"type":"object"}}],
                    "schedules":{"weekly":{"tool":"record","input":{},"run_as":"app",
                        "cadence":{"every_seconds":604800}}}}),
            };
            let version = host.apps.stage_build(app, &build).unwrap().digest;
            host.apps.activate(app, &version).unwrap();
            Schedule {
                app_id: app.into(),
                version,
                tool: "record".into(),
                effect: Effect::Local,
                input: json!({}),
                due_at,
            }
        };
        let source = target("digest", &member, 5000);
        let destination = target("outbox", &owner, 3000);
        let access = |role| accounts.set_role("outbox", &owner, &member, role).unwrap();
        access(Some(AppRole::User));
        let healthy = store
            .create_recurring(source.clone(), 60, false, 1)
            .unwrap();
        let shared = store
            .create_recurring_as(
                destination.clone(),
                Cadence::Interval {
                    every_seconds: 604800,
                },
                false,
                1,
                RunIdentity::App,
                Some(ScheduleName::Declared {
                    name: "weekly",
                    automatic: false,
                }),
            )
            .unwrap();
        let workflow = WorkflowRequest::new(
            source.app_id,
            vec![WorkflowStep {
                target: destination,
                selected_accounts: Some(BTreeMap::from([("work".into(), "selected".into())])),
                approval_required: true,
                from_previous: Default::default(),
            }],
            Some(WorkflowOwner {
                subject: member.subject().into(),
                personal: true,
            }),
        );
        let plan = store
            .schedule_workflow(
                workflow,
                &source.version,
                Cadence::Interval { every_seconds: 60 },
                None,
                None,
                1,
            )
            .unwrap();
        let overview = || async {
            automations(
                Query(AutomationQuery::default()),
                State(host.clone()),
                member.clone(),
            )
            .await
            .map_err(|ApiError(status, message)| (status, message))
            .unwrap()
            .0
        };
        let summary = || async {
            automation_summary(State(host.clone()), member.clone())
                .await
                .map_err(|ApiError(status, message)| (status, message))
                .unwrap()
                .0
        };
        let rows = overview().await;
        assert!(
            rows.iter()
                .any(|row| row.rule.id == shared.id && !row.can_control)
        );
        let db = rusqlite::Connection::open(outbox).unwrap();
        for (table, column) in [
            ("__runtap_app", "active_digest"),
            ("__runtap_builds", "manifest"),
        ] {
            db.execute_batch(&format!(
                "ALTER TABLE {table} RENAME COLUMN {column} TO unavailable"
            ))
            .unwrap();
            let rows = overview().await;
            assert_eq!(rows.len(), 2);
            let good = rows.iter().find(|row| row.rule.id == healthy.id).unwrap();
            assert!(good.can_control && good.issue.is_none());
            let blocked = rows.iter().find(|row| row.rule.id == plan.id).unwrap();
            assert_eq!(blocked.issue, Some("Version unavailable"));
            assert!(blocked.can_control && !blocked.retired && !blocked.rule.steps[0].retired);
            assert!(!blocked.rule.paused && !blocked.rule.account_changed);
            assert_eq!(blocked.rule.next_due, None);
            let page = listed_schedules(
                (State(host.clone()), member.clone(), Path("digest".into())),
                None,
                None,
            )
            .await
            .map_err(|ApiError(status, message)| (status, message))
            .unwrap();
            assert_eq!(page.schedules.len(), 2);
            for row in &page.schedules {
                let item = serde_json::to_value(row).unwrap();
                if row.id == healthy.id {
                    assert!(item.get("version_unavailable").is_none());
                    assert_eq!(row.next_due, Some(5000));
                } else {
                    assert_eq!(row.id, plan.id);
                    assert_eq!(item["version_unavailable"], true);
                    assert_eq!(row.next_due, None);
                }
            }
            let saved = schedule_plan((
                State(host.clone()),
                member.clone(),
                Path(("digest".into(), plan.id.clone())),
            ))
            .await
            .map_err(|ApiError(status, message)| (status, message))
            .unwrap()
            .0;
            assert_eq!(saved["plan"]["steps"][0]["tool"], "record");
            assert!(saved.get("apps").is_none() && saved.get("token").is_none());
            let counts = summary().await;
            assert_eq!(
                (counts.total, counts.attention, counts.next_due),
                (2, 1, Some(5000))
            );
            access(None);
            let rows = overview().await;
            assert_eq!(rows.len(), 1);
            assert_eq!(rows[0].rule.id, healthy.id);
            assert_eq!(summary().await.total, 1);
            db.execute_batch(&format!(
                "ALTER TABLE {table} RENAME COLUMN unavailable TO {column}"
            ))
            .unwrap();
            access(Some(AppRole::User));
            let counts = summary().await;
            assert_eq!((counts.total, counts.next_due), (3, Some(3000)));
        }
    }

    #[tokio::test]
    async fn revoked_destination_hides_schedules_without_hiding_older_work_or_permitting_cancellation()
     {
        let dir = tempfile::tempdir().unwrap();
        let profile = Profile::open(Some(dir.path().join("profile"))).unwrap();
        let users = Arc::new(Users::open(profile.dir()).unwrap());
        let invite = users.provision_operator("Owner", 0).unwrap();
        let operator = users
            .enroll(&invite.subject, &invite.token, 1)
            .unwrap()
            .user
            .principal();
        let invite = users.invite_member(&operator, "Editor", 2).unwrap();
        let editor = users
            .enroll(&invite.subject, &invite.token, 3)
            .unwrap()
            .user
            .principal();
        let accounts = Arc::new(Accounts::open(profile.dir()).unwrap());
        accounts.register_app("digest", &editor).unwrap();
        accounts.register_app("outbox", &operator).unwrap();
        accounts
            .set_role("outbox", &operator, &editor, Some(AppRole::Editor))
            .unwrap();
        let store = JobStore::open(profile.dir().join("jobs.sqlite")).unwrap();
        let mut host = hosted_test_state(
            profile,
            accounts.clone(),
            users,
            PublicHttp::new().unwrap(),
            None,
            "https://runtap.test",
        );
        Arc::get_mut(&mut host).unwrap().jobs = Some(store.clone());
        let version = "a".repeat(64);
        let target = Schedule {
            app_id: "digest".into(),
            version: version.clone(),
            tool: "record".into(),
            effect: Effect::Local,
            input: json!({}),
            due_at: 5000,
        };
        let visible = store
            .create_recurring(target.clone(), 60, false, 1)
            .unwrap();
        let mut id = String::new();
        for now in 2..102 {
            let steps = ["digest", "outbox"].map(|app| WorkflowStep {
                selected_accounts: None,
                target: Schedule {
                    app_id: app.into(),
                    due_at: if now == 101 { 120 } else { 5000 },
                    ..target.clone()
                },
                approval_required: app == "outbox",
                from_previous: Default::default(),
            });
            id = store
                .schedule_workflow(
                    WorkflowRequest::new(
                        "digest".into(),
                        steps.into(),
                        Some(WorkflowOwner {
                            subject: editor.subject().into(),
                            personal: false,
                        }),
                    ),
                    &version,
                    Cadence::Interval { every_seconds: 60 },
                    Some("Weekly review"),
                    Some((
                        if now == 101 {
                            editor.subject()
                        } else {
                            operator.subject()
                        },
                        "connection",
                    )),
                    now,
                )
                .unwrap()
                .id;
        }
        let source = store.claim_due(120).unwrap().unwrap();
        store.mark_dispatched(&source, 121).unwrap();
        store.complete(&source, &json!({}), 122).unwrap();
        let flow = store.list_workflows("digest", 1).unwrap().pop().unwrap();
        let list = |after| {
            schedules(
                (State(host.clone()), editor.clone(), Path("digest".into())),
                Query(ScheduleQuery { after }),
            )
        };
        let cancel = || {
            cancel_schedule((
                State(host.clone()),
                editor.clone(),
                Path(("digest".into(), id.clone())),
            ))
        };
        let overview = || {
            automations(
                Query(AutomationQuery::default()),
                State(host.clone()),
                editor.clone(),
            )
        };
        let summary = |user: &Principal| automation_summary(State(host.clone()), user.clone());
        let from_connection = |connection: &str| {
            automations(
                Query(AutomationQuery {
                    connection: Some(connection.to_string()),
                    ..Default::default()
                }),
                State(host.clone()),
                editor.clone(),
            )
        };
        let created = from_connection("connection").await.ok().unwrap().0;
        assert_eq!(created.len(), 1);
        assert_eq!(created[0].rule.id, id);
        assert!(from_connection("other").await.ok().unwrap().0.is_empty());
        assert_eq!(overview().await.ok().unwrap().0.len(), 101);
        assert_eq!(summary(&editor).await.ok().unwrap().0.total, 101);
        assert_eq!(summary(&operator).await.ok().unwrap().0.total, 0);
        assert!(
            automations(
                Query(AutomationQuery::default()),
                State(host.clone()),
                operator.clone()
            )
            .await
            .ok()
            .unwrap()
            .0
            .is_empty()
        );
        assert!(matches!(
            list(Some("invalid".into())).await,
            Err(ApiError(StatusCode::BAD_REQUEST, _))
        ));
        let (headers, Json(first)) = list(None).await.ok().unwrap();
        assert_eq!(first.len(), 100);
        let cursor = headers["x-runtap-next-after"].to_str().unwrap().to_owned();
        let (headers, Json(last)) = list(Some(cursor.clone())).await.ok().unwrap();
        assert!(!headers.contains_key("x-runtap-next-after"));
        assert_eq!(last.len(), 1);
        assert_eq!(last[0].id, visible.id);
        let inspect = |user: &Principal| {
            schedule_plan((
                State(host.clone()),
                user.clone(),
                Path(("digest".into(), id.clone())),
            ))
        };
        assert!(matches!(
            inspect(&operator).await,
            Err(ApiError(StatusCode::NOT_FOUND, _))
        ));
        accounts
            .set_role("outbox", &operator, &editor, None)
            .unwrap();
        assert!(matches!(
            inspect(&editor).await,
            Err(ApiError(StatusCode::NOT_FOUND, _))
        ));
        let (headers, Json(rows)) = list(None).await.ok().unwrap();
        assert!(!headers.contains_key("x-runtap-next-after"));
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].id, visible.id);
        let (_, Json(remaining)) = list(Some(cursor)).await.ok().unwrap();
        assert_eq!(remaining.len(), 1);
        assert_eq!(remaining[0].id, visible.id);
        assert!(
            from_connection("connection")
                .await
                .ok()
                .unwrap()
                .0
                .is_empty()
        );
        let remaining = overview().await.ok().unwrap().0;
        assert_eq!(remaining.len(), 1);
        assert_eq!(remaining[0].rule.id, visible.id);
        let counts = summary(&editor).await.ok().unwrap().0;
        assert_eq!(
            (counts.total, counts.attention, counts.next_due),
            (1, 1, None)
        );
        assert!(matches!(
            cancel().await,
            Err(ApiError(StatusCode::FORBIDDEN | StatusCode::NOT_FOUND, _))
        ));
        let destination = store.get(&flow.steps[1].id).unwrap();
        assert_eq!(
            destination.summary.state,
            crate::jobs::State::AwaitingApproval
        );
        assert!(
            !destination
                .identity
                .visible_to(&accounts, &editor, true)
                .unwrap()
        );
        accounts
            .set_role("outbox", &operator, &editor, Some(AppRole::Editor))
            .unwrap();
        assert!(matches!(cancel().await, Ok(StatusCode::NO_CONTENT)));
        assert_eq!(
            store.get(&flow.steps[1].id).unwrap().summary.state,
            crate::jobs::State::Cancelled
        );
    }
}
