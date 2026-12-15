use super::*;
use crate::{
    access::ReviewLink,
    jobs::{Failure, WorkflowOwner, WorkflowRequest, WorkflowStep, workflows::MAX_STEPS},
};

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
        if validator
            .iter_errors(&partial)
            .any(|error| self.impossible(schema, &error))
        {
            return Err(ApiError(
                StatusCode::BAD_REQUEST,
                "The input and fields from the previous step do not match the tool schema.",
            ));
        }
        Ok(())
    }

    fn impossible(&self, schema: &Value, error: &jsonschema::ValidationError<'_>) -> bool {
        use jsonschema::error::ValidationErrorKind;
        if let ValidationErrorKind::AnyOf { context }
        | ValidationErrorKind::OneOfNotValid { context } = error.kind()
        {
            return context
                .iter()
                .all(|errors| errors.iter().any(|e| self.impossible(schema, e)));
        }
        let mut path = error.evaluation_path().segments();
        use jsonschema::paths::LocationSegment::Property;
        while let Some(Property(keyword)) = path.next() {
            match keyword.as_ref() {
                "$ref" | "$dynamicRef" => continue,
                "allOf" | "anyOf" | "oneOf" | "dependentSchemas" => {
                    if path.next().is_none() {
                        return self.fixed_overlap(schema, error);
                    }
                }
                "properties" | "patternProperties" => {
                    path.next();
                    return path.next().is_none()
                        || self.input.pointer(error.instance_path().as_str()).is_some();
                }
                "additionalProperties" => {
                    return self.input.pointer(error.instance_path().as_str()).is_some();
                }
                name if checks_shape(name) => return true,
                _ => return false,
            }
        }
        true
    }

    fn fixed_overlap(&self, schema: &Value, error: &jsonschema::ValidationError<'_>) -> bool {
        let jsonschema::error::ValidationErrorKind::OneOfMultipleValid { context } = error.kind()
        else {
            return false;
        };
        let Some(choices) = schema
            .pointer(error.schema_path().as_str())
            .and_then(Value::as_array)
        else {
            return false;
        };
        choices
            .iter()
            .zip(context)
            .filter(|(choice, errors)| errors.is_empty() && self.fixed_choice(choice))
            .nth(1)
            .is_some()
    }

    fn fixed_choice(&self, choice: &Value) -> bool {
        choice.is_boolean()
            || choice.as_object().is_some_and(|fields| {
                fields.iter().all(|(name, rule)| match name.as_str() {
                    "properties" => self.from_previous.keys().all(|key| rule.get(key).is_none()),
                    "title" | "description" => true,
                    _ => checks_shape(name),
                })
            })
    }
}

fn checks_shape(keyword: &str) -> bool {
    matches!(
        keyword,
        "type"
            | "required"
            | "dependentRequired"
            | "propertyNames"
            | "minProperties"
            | "maxProperties"
    )
}

pub(super) async fn create_workflow(
    request: JobRequest,
    Json(body): Json<WorkflowBody>,
) -> Reply<(StatusCode, Json<Value>)> {
    for step in &body.steps {
        check_input_numbers(&step.input)?;
    }
    let workflow = submit_workflow(request, body, None).await?;
    Ok((StatusCode::CREATED, Json(workflow)))
}

pub(crate) async fn review_workflow(
    state: &HostState,
    agent: &AuthorizedAgent,
    app: &str,
    plan: Value,
) -> Reply<Value> {
    WorkflowReview {
        agent: agent.clone(),
        plan,
        expected: None,
        edit: None,
    }
    .submit(state, agent.principal(), app)
    .await
}

pub(crate) async fn activate_workflow(
    state: &HostState,
    actor: &Principal,
    agent: &AuthorizedAgent,
    app: &str,
    review: Value,
    id: String,
) -> Reply<Value> {
    WorkflowReview {
        agent: agent.clone(),
        plan: review["plan"].clone(),
        expected: Some((id, review)),
        edit: None,
    }
    .submit(state, actor, app)
    .await
}

struct WorkflowReview {
    agent: AuthorizedAgent,
    plan: Value,
    expected: Option<(String, Value)>,
    edit: Option<ScheduleEdit>,
}

struct ScheduleEdit {
    previous: RecurringSchedule,
    steps_replaced: bool,
}

impl WorkflowReview {
    async fn resolve_edit(&mut self, job: &JobRequest) -> Reply<()> {
        let Some(fields) = self.plan.as_object_mut() else {
            return Ok(());
        };
        let Some(schedule) = fields.remove("schedule") else {
            return Ok(());
        };
        let Some(id) = schedule.as_str().map(str::to_owned) else {
            return Err(ApiError(StatusCode::BAD_REQUEST, "Provide a schedule ID."));
        };
        if ![
            "name",
            "cron",
            "every_seconds",
            "due_at",
            "steps",
            "accounts",
        ]
        .iter()
        .any(|key| fields.contains_key(*key))
        {
            return Err(ApiError(
                StatusCode::BAD_REQUEST,
                "Change the name, timing, steps or accounts of the schedule.",
            ));
        }
        let agent = self.agent.clone();
        let changes_accounts = fields.contains_key("accounts");
        let (previous, steps) = job_scope(job.clone(), move |scope| {
            let (access, mut rule) = scope.schedule(&id)?;
            let shared = scope.state.accounts.workspace_editor(&agent, scope.app)?;
            if !visible_schedule(&scope, &rule, shared).map_err(job_error)? {
                return Err(ApiError::not_found());
            }
            rule.check_editable().map_err(job_error)?;
            if changes_accounts && rule.run_as == RunMode::Personal {
                rule.show_accounts(&mut Selections::new(scope.state, scope.actor))
                    .map_err(job_error)?;
            }
            let db = scope.store.connect(false).map_err(job_error)?;
            let request = access.plan(&db, &rule).map_err(job_error)?;
            Ok((rule, request.plan_steps()))
        })
        .await?;
        let steps_replaced = self.expected.as_ref().map_or_else(
            || fields.contains_key("steps"),
            |(_, review)| review["steps_replaced"] == true,
        );
        let repairs_access =
            changes_accounts && previous.last_failure == Some(Failure::AccessDenied);
        if previous.suspended && !steps_replaced && !repairs_access {
            return Err(ApiError(
                StatusCode::CONFLICT,
                "Review the failed run and provide corrected steps to repair this schedule.",
            ));
        }
        fields.entry("name").or_insert_with(|| json!(previous.name));
        fields
            .entry("run_as")
            .or_insert_with(|| json!(previous.run_as));
        fields.entry("steps").or_insert(steps);
        if !fields.contains_key("cron") && !fields.contains_key("every_seconds") {
            match &previous.cadence {
                Cadence::Calendar { cron } => fields.insert("cron".into(), json!(cron)),
                Cadence::Interval { every_seconds } => {
                    fields.insert("every_seconds".into(), json!(every_seconds))
                }
            };
        }
        if fields.contains_key("every_seconds") {
            fields
                .entry("due_at")
                .or_insert_with(|| json!(previous.saved_due));
        }
        self.edit = Some(ScheduleEdit {
            previous,
            steps_replaced,
        });
        Ok(())
    }

    async fn submit(mut self, state: &HostState, actor: &Principal, app: &str) -> Reply<Value> {
        let job = JobRequest::new(state, actor, app.into());
        self.resolve_edit(&job).await?;
        if !matches!(self.plan["run_as"].as_str(), Some("personal" | "app")) {
            return Err(ApiError(
                StatusCode::BAD_REQUEST,
                "Set run_as to personal or app.",
            ));
        }
        let accounts = self
            .plan
            .as_object_mut()
            .and_then(|fields| fields.remove("accounts"));
        let mut body = WorkflowBody::deserialize(&self.plan).map_err(|_| {
            ApiError(
                StatusCode::BAD_REQUEST,
                "Provide a workflow with a run time and one to sixteen tool steps.",
            )
        })?;
        if let Some(accounts) = accounts {
            let choices = BTreeMap::<String, String>::deserialize(&accounts).map_err(|_| {
                ApiError(
                    StatusCode::BAD_REQUEST,
                    "Provide one personal account ID per app.",
                )
            })?;
            if body.run_as != RunMode::Personal || !(1..=MAX_STEPS).contains(&choices.len()) {
                return Err(ApiError(
                    StatusCode::BAD_REQUEST,
                    "Choose accounts only for personal runs, one per app.",
                ));
            }
            self.agent = self.agent.select_accounts(choices);
            self.plan["accounts"] = accounts;
        }
        if let Some(edit) = &self.edit {
            let rule = &edit.previous;
            if body.run_as != rule.run_as || (body.every_seconds.is_none() && body.cron.is_none()) {
                return Err(ApiError(
                    StatusCode::BAD_REQUEST,
                    "Keep the schedule recurring and use its existing run identity.",
                ));
            }
            if edit.steps_replaced {
                for (index, step) in body.steps.iter_mut().enumerate() {
                    let app = step.app_id.as_deref().unwrap_or(&rule.app_id);
                    let replaces = |prior, old_app: &str, old_tool: &str| {
                        prior == index || (old_app == app && old_tool == step.tool)
                    };
                    step.approval_required |= if rule.steps.is_empty() {
                        rule.approval_required && replaces(0, &rule.app_id, &rule.tool)
                    } else {
                        rule.steps.iter().enumerate().any(|(prior, old)| {
                            old.approval_required && replaces(prior, &old.app_id, &old.tool)
                        })
                    };
                }
            }
        }
        submit_workflow(job, body, Some(self)).await
    }
}

pub(super) fn workflow_slots<'a>(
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

async fn submit_workflow(
    job: JobRequest,
    body: WorkflowBody,
    review: Option<WorkflowReview>,
) -> Reply<Value> {
    if !(1..=MAX_STEPS).contains(&body.steps.len()) {
        return Err(ApiError(
            StatusCode::BAD_REQUEST,
            "A workflow needs one to sixteen steps.",
        ));
    }
    let editing = review.as_ref().and_then(|r| r.edit.as_ref());
    let (cadence, due_at) = if body.every_seconds.is_some() || body.cron.is_some() {
        validate_schedule_name(body.name.as_deref())?;
        let (mut cadence, mut due) = recurrence(body.every_seconds, body.cron, body.due_at)?;
        if editing.is_some() {
            if due < 0 {
                return Err(job_error(JobError::Invalid("timestamp")));
            }
            let now = now_millis();
            let first = cadence.initial_due(due, now).map_err(job_error)?;
            due = cadence
                .advance(first, now)
                .map_err(job_error)?
                .ok_or_else(|| job_error(JobError::Invalid("timestamp")))?;
        }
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
    let existing_owner = editing.map(|edit| personal || edit.previous.requires_owner_access);
    let (mut request, targets, policies) = job_scope(
        job.clone(),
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
            let owner = existing_owner.unwrap_or(scoped).then(|| WorkflowOwner {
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
            &JobRequest::new(&job.state, &job.actor, target.app_id.clone()),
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
    review: Option<WorkflowReview>,
) -> Reply<Value> {
    let JobScope {
        state,
        store,
        app,
        actor,
        ..
    } = scope;
    let personal = request.owner.as_ref().is_some_and(|owner| owner.personal);
    let edit = review.as_ref().and_then(|proposal| proposal.edit.as_ref());
    let previous = edit.map(|edit| &edit.previous);
    if review.is_some() && edit.is_none() && !targets.contains_key(app) {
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
            crate::jobs::schedule_input(&step.target, now_millis()).map_err(job_error)?;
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
        .map(|(app, (version, _))| (app.clone(), version.clone()))
        .chain(previous.into_iter().flat_map(RecurringSchedule::pins));
    let workspace = review.as_ref().map(|r| &r.agent);
    let choices = review.as_ref().and_then(|r| r.plan["accounts"].as_object());
    if let Some(choices) = choices {
        for app in choices.keys() {
            let mut personal = slots
                .get(app.as_str())
                .into_iter()
                .flatten()
                .filter(|slot| slot.scope == SlotScope::Personal);
            if personal.next().is_none_or(|slot| slot.many) || personal.any(|slot| slot.many) {
                return Err(ApiError(
                    StatusCode::BAD_REQUEST,
                    "Choose one identity only when it can cover every personal account the app needs.",
                ));
            }
        }
    }
    let access = workspace.map(|agent| WorkspaceReview { agent, choices });
    scope.with_pins(pins, !personal, &slots, access, previous, |links| {
        if let Some(proposal) = &review {
            if choices.is_some() || previous.map_or(links.selected, RecurringSchedule::restricted) {
                request.select_accounts(&targets, &slots, &links)?;
            }
            let mut resolved;
            let plan = if let Some(rule) = previous {
                resolved = request.recurring_plan(
                    cadence.as_ref().ok_or_else(ApiError::internal)?,
                    Some(request.steps[0].target.due_at),
                    name.as_deref(),
                    rule.run_as,
                );
                resolved["schedule"] = json!(rule.id);
                if let Some(choices) = choices {
                    resolved["accounts"] = Value::Object(choices.clone());
                }
                &resolved
            } else {
                &proposal.plan
            };
            let mut current =
                request.review(plan, Some(actor), &targets, &slots, links.accounts)?;
            if let Some(edit) = edit {
                current["previous"] = json!(edit.previous);
                current["previous"]["revision"] = json!(edit.previous.revision);
                current["previous"]["saved_due"] = json!(edit.previous.saved_due);
                current["steps_replaced"] = json!(edit.steps_replaced);
            }
            let Some((id, approved)) = &proposal.expected else {
                return Ok(current);
            };
            if approved != &current {
                return Err(ApiError(
                    StatusCode::CONFLICT,
                    "Workflow changed. Review the current apps and accounts again.",
                ));
            }
            request.approved_id = Some(id.clone());
        }
        let now = now_millis();
        let saved = if let Some((cadence, version)) = cadence.zip(root) {
            if let Some(rule) = previous {
                let saved = store
                    .edit_workflow(rule, request, cadence, name.as_deref(), now)
                    .map_err(job_error)?;
                return serde_json::to_value(saved).map_err(|_| ApiError::internal());
            }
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

impl WorkflowRequest {
    fn plan_steps(&self) -> Value {
        let steps = self
            .steps
            .iter()
            .map(|step| {
                json!({
                    "app_id":step.target.app_id, "tool":step.target.tool, "input":step.target.input,
                    "from_previous":step.from_previous, "approval_required":step.approval_required,
                })
            })
            .collect::<Vec<_>>();
        Value::Array(steps)
    }

    pub(super) fn schedule_plan(&self, rule: &RecurringSchedule) -> Value {
        self.recurring_plan(
            &rule.cadence,
            rule.saved_due,
            rule.name.as_deref(),
            rule.run_as,
        )
    }

    fn recurring_plan(
        &self,
        cadence: &Cadence,
        due: Option<i64>,
        name: Option<&str>,
        run_as: RunMode,
    ) -> Value {
        let mut plan = json!(cadence);
        if matches!(cadence, Cadence::Interval { .. }) {
            plan["due_at"] = json!(due);
        }
        plan["name"] = json!(name);
        plan["run_as"] = json!(run_as);
        plan["steps"] = self.plan_steps();
        plan
    }

    pub(super) fn review(
        &self,
        plan: &Value,
        actor: Option<&Principal>,
        targets: &BTreeMap<String, (String, Manifest)>,
        slots: &BTreeMap<&str, Vec<Slot<'_>>>,
        mut links: BTreeMap<&str, Vec<Vec<ReviewLink>>>,
    ) -> Reply<Value> {
        let mut apps = BTreeMap::new();
        let mut bindings = BTreeMap::new();
        for (id, (version, manifest)) in targets {
            let (accounts, keys) = review_accounts(
                manifest,
                &slots[id.as_str()],
                links.remove(id.as_str()).unwrap_or_default(),
            )?;
            apps.insert(id, json!({"version":version,"accounts":accounts}));
            bindings.insert(id, keys);
        }
        let personal = self.owner.as_ref().is_some_and(|owner| owner.personal);
        let mut steps = Vec::new();
        for step in &self.steps {
            let target = &step.target;
            let manifest = &targets[&target.app_id].1;
            let tool = tool_definition(manifest, &target.tool)?;
            let excluded = !personal
                && manifest.accounts.iter().any(|(name, account)| {
                    account.scope == crate::runner::AccountScope::Personal
                        && tool.permits_account(name)
                });
            let account_slots: Vec<_> = slots[target.app_id.as_str()]
                .iter()
                .filter(|slot| tool.permits_account(slot.name))
                .map(|slot| slot.name)
                .collect();
            steps.push(json!({
                "account_slots":account_slots,
                "public_origins":tool.origins(manifest), "personal_accounts_excluded":excluded,
                "app_id":target.app_id,"tool":target.tool,
                "approval_required":step.approval_required,"approval_policy":tool.approval_policy,
            }));
        }
        let plan_json = serde_json::to_string_pretty(plan).map_err(|_| ApiError::internal())?;
        let owner = self
            .owner
            .as_ref()
            .map(|o| o.subject.clone())
            .unwrap_or_else(|| format!("App {}", self.app_id));
        let selected = self
            .steps
            .iter()
            .any(|step| step.selected_accounts.is_some());
        let mut review = json!({
            "selected_accounts": selected,
            "app_id": self.app_id, "owner": owner,
            "plan": plan, "plan_json": plan_json, "apps": apps, "steps": steps,
        });
        if let Some(actor) = actor {
            review["submitted_by"] = json!(actor.subject());
            let bytes =
                serde_json::to_vec(&(&review, bindings)).map_err(|_| ApiError::internal())?;
            review["token"] = json!(hex::encode(Sha256::digest(bytes)));
        }
        Ok(review)
    }

    fn select_accounts(
        &mut self,
        targets: &BTreeMap<String, (String, Manifest)>,
        slots: &BTreeMap<&str, Vec<Slot<'_>>>,
        links: &JobLinks<'_>,
    ) -> Reply<()> {
        for step in &mut self.steps {
            let app = step.target.app_id.as_str();
            let tool = tool_definition(&targets[app].1, &step.target.tool)?;
            let accounts = links.accounts.get(app).into_iter().flatten();
            let pins = slots[app]
                .iter()
                .zip(accounts)
                .filter(|(slot, _)| {
                    slot.scope == SlotScope::Personal && tool.permits_account(slot.name)
                })
                .flat_map(|(slot, rows)| {
                    rows.iter()
                        .map(|link| (slot.binding_key(&link.account), link.approval_key.clone()))
                })
                .collect();
            step.selected_accounts = Some(pins);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::jobs::workspace_schedule;

    async fn workspace_schedules(
        host: &HostState,
        agent: &AuthorizedAgent,
        app: &str,
    ) -> Reply<Value> {
        let mut page = crate::jobs::workspace_schedules(host, agent, app, None).await?;
        assert!(page.get("next_after").is_none());
        Ok(page["schedules"].take())
    }

    fn work_id() -> String {
        crate::jobs::random_id::<16>().unwrap()
    }

    async fn workspace_control(
        host: &HostState,
        actor: &Principal,
        agent: &AuthorizedAgent,
        app: &str,
        id: &str,
        action: &str,
    ) -> Reply<Value> {
        let proposal = workspace_schedule(host, agent, app, id, action).await?;
        crate::jobs::workspace_control(host, actor, agent, app, &proposal, work_id()).await
    }
    use crate::{
        access::{Accounts, AppRole, SlotScope, Transport, VaultKey, users::Users},
        apps::{Build, SourceFile},
        jobs::{Cadence, Effect, JobStore, RunIdentity, Schedule},
        net::PublicHttp,
        service::{Profile, hosted_test_state},
    };
    use std::{path::Path as FsPath, sync::Arc, time::Duration};
    use zeroize::Zeroizing;

    fn deploy(host: &HostState, id: &str, content: &str) -> String {
        let source_revision = host
            .apps
            .save_source(
                id,
                &[SourceFile {
                    path: "app.ts".into(),
                    bytes: content.into(),
                }],
            )
            .unwrap();
        let version = host
            .apps
            .stage_build(
                id,
                &Build {
                    source_revision,
                    runtime: "fixture".into(),
                    artifact: content.into(),
                    manifest: json!({"migrations":[],"skills":{},"publicOrigins":[],
                "accounts":{"work":{"scope":"personal","origin":"https://work.example"}},
                "tools":[{"name":"record","input":{"type":"object"},"approval":true},
                    {"name":"lookup","input":{"type":"object"},"readOnly":true},
                    {"name":"deliver","input":{"type":"object"}}]}),
                },
            )
            .unwrap();
        host.apps.activate(id, &version.digest).unwrap();
        version.digest
    }

    fn review_host() -> (tempfile::TempDir, HostState, Principal, Principal) {
        let dir = tempfile::tempdir().unwrap();
        let profile = Profile::open(Some(dir.path().join("profile"))).unwrap();
        let accounts = Arc::new(Accounts::open(profile.dir()).unwrap());
        accounts
            .unlock(VaultKey::new(Zeroizing::new([47; 32])))
            .unwrap();
        let users = Arc::new(Users::open(profile.dir()).unwrap());
        let owner = crate::access::users::fixture_principal(profile.dir(), "owner");
        let actor = crate::access::users::fixture_principal(profile.dir(), "member");
        let store = JobStore::open(profile.dir().join("jobs.sqlite")).unwrap();
        let assets = std::env::var("RUNTAP_TEST_ASSETS").unwrap();
        let mut host = hosted_test_state(
            profile,
            accounts.clone(),
            users,
            PublicHttp::new().unwrap(),
            Some(FsPath::new(&assets)),
            "https://runtap.test",
        );
        Arc::get_mut(&mut host).unwrap().jobs = Some(store.clone());
        for (id, principal) in [("tracker", &actor), ("outbox", &owner)] {
            accounts.register_app(id, principal).unwrap();
            host.apps.create(id).unwrap();
            deploy(&host, id, "release one");
        }
        (dir, host, actor, owner)
    }

    fn issue(host: &HostState, actor: &Principal) -> AuthorizedAgent {
        let audience = "https://runtap.test/mcp";
        let grant = host
            .accounts
            .issue_workspace(actor, audience, Transport::Http, Duration::from_secs(60))
            .unwrap();
        host.accounts
            .authenticate_agent(grant.token(), audience, Transport::Http)
            .unwrap()
    }

    fn link_work(host: &HostState, actor: &Principal, app: &str, label: &str) -> (String, String) {
        let slot = Slot {
            name: "work",
            scope: SlotScope::Personal,
            oauth_origin: None,
            provider: "https://work.example",
            many: false,
        };
        let accounts = &host.accounts;
        let account = accounts
            .create_account(actor, slot.provider, label, b"fixture")
            .unwrap();
        accounts.link(app, actor, &slot, Some(&account.id)).unwrap();
        let pin = accounts
            .workflow_approval_key(app, crate::access::Caller::User(actor), &slot, &account.id)
            .unwrap();
        (account.id, pin)
    }

    #[tokio::test]
    #[ignore = "Requires approved runner assets"]
    async fn personal_workflows_validate_each_choice_and_keep_pins_on_timing_edits() {
        let (_dir, host, actor, owner) = review_host();
        let accounts = &host.accounts;
        accounts
            .set_role("outbox", &owner, &actor, Some(AppRole::User))
            .unwrap();
        let agent = issue(&host, &actor);
        let propose = |plan| review_workflow(&host, &agent, "tracker", plan);
        let apply = |review| activate_workflow(&host, &actor, &agent, "tracker", review, work_id());
        let (source, source_key) = link_work(&host, &actor, "tracker", "Source");
        let (dest, dest_key) = link_work(&host, &actor, "outbox", "Destination");
        let due = now_millis() + 60_000;
        let plan = json!({"run_as":"personal","every_seconds":600,"due_at":due,
            "accounts":{"tracker":source,"outbox":dest},
            "steps":[{"tool":"lookup","input":{}},{"app_id":"outbox","tool":"deliver","input":{}}]});
        for choices in [
            json!({}),
            json!({"unused":source}),
            json!({"tracker":dest,"outbox":dest}),
            json!({"tracker":source,"outbox":source}),
        ] {
            let mut invalid = plan.clone();
            invalid["accounts"] = choices;
            assert!(propose(invalid).await.is_err());
        }
        let mut shared = plan.clone();
        shared["run_as"] = json!("app");
        shared["steps"].as_array_mut().unwrap().truncate(1);
        shared["accounts"] = json!({"tracker":source});
        assert!(propose(shared).await.is_err());
        let once = json!({"run_as":"personal","due_at":due,"accounts":{"tracker":source},
            "steps":[{"tool":"lookup","input":{}}]});
        let saved = apply(propose(once).await.ok().unwrap()).await.ok().unwrap();
        let run = host
            .jobs
            .as_ref()
            .unwrap()
            .get(saved["steps"][0]["id"].as_str().unwrap())
            .unwrap();
        assert_eq!(run.selected_accounts.unwrap()["work"], source_key);
        let review = propose(plan).await.ok().unwrap();
        assert_eq!(review["apps"]["tracker"]["accounts"][0]["label"], "Source");
        assert_eq!(
            review["apps"]["outbox"]["accounts"][0]["label"],
            "Destination"
        );
        assert_eq!(review["selected_accounts"], true);
        let id = apply(review).await.ok().unwrap()["id"].clone();
        let edit = json!({"schedule":id,"every_seconds":900});
        let timing = propose(edit.clone()).await.ok().unwrap();
        apply(timing).await.ok().unwrap();
        let store = JobStore::open(host.profile_dir().join("jobs.sqlite")).unwrap();
        let saved = store.list_recurring("tracker", 1).unwrap().pop().unwrap();
        assert_eq!(
            saved.steps[0].selected_accounts().unwrap()["work"],
            source_key
        );
        assert_eq!(
            saved.steps[1].selected_accounts().unwrap()["work"],
            dest_key
        );
        accounts.reconnect(&actor, &source, b"changed").unwrap();
        assert!(propose(edit).await.is_err());
        let selected = agent.select_account("tracker", &source);
        assert!(
            workspace_schedule(&host, &selected, "tracker", id.as_str().unwrap(), "run")
                .await
                .is_err()
        );
        assert!(
            propose(json!({"schedule":id,"accounts":{"outbox":dest}}))
                .await
                .is_err()
        );
        let repair = json!({"schedule":id,"accounts":{"tracker":source}});
        let review = propose(repair.clone()).await.ok().unwrap();
        assert_eq!(review["plan"]["accounts"], repair["accounts"]);
        assert_eq!(
            review["previous"]["steps"][0]["accounts"][0]["change"],
            "replace"
        );
        assert!(!review["previous"].to_string().contains(&source_key));
        accounts
            .reconnect(&actor, &source, b"changed again")
            .unwrap();
        assert!(apply(review).await.is_err());
        apply(propose(repair).await.ok().unwrap())
            .await
            .ok()
            .unwrap();
        let saved = store.list_recurring("tracker", 1).unwrap().pop().unwrap();
        assert_ne!(
            saved.steps[0].selected_accounts().unwrap()["work"],
            source_key
        );
        assert_eq!(
            saved.steps[1].selected_accounts().unwrap()["work"],
            dest_key
        );
    }

    #[tokio::test]
    #[ignore = "Requires approved runner assets"]
    async fn a_standalone_schedule_keeps_its_reviewed_identity_after_repair_and_restart() {
        let (_dir, host, actor, _) = review_host();
        let app = "tracker";
        let agent = issue(&host, &actor);
        let propose = |plan| review_workflow(&host, &agent, app, plan);
        let apply = |review| activate_workflow(&host, &actor, &agent, app, review, work_id());
        let now = now_millis();
        let due = now + 60_000;
        let rule = host
            .jobs
            .as_ref()
            .unwrap()
            .create_recurring_as(
                Schedule {
                    app_id: app.into(),
                    version: host.apps.active_digest(app).unwrap().unwrap(),
                    tool: "deliver".into(),
                    input: json!({"message":"original"}),
                    due_at: due,
                    effect: Effect::External,
                },
                Cadence::Interval { every_seconds: 600 },
                false,
                now,
                RunIdentity::personal(&actor),
                None,
            )
            .unwrap();
        let (first, key) = link_work(&host, &actor, app, "First");
        let choose = |account: &str| json!({"schedule":rule.id,"accounts":{"tracker":account}});
        let review = propose(choose(&first)).await.ok().unwrap();
        assert_eq!(review["steps_replaced"], false);
        apply(review).await.ok().unwrap();
        let restart = || JobStore::open(host.profile_dir().join("jobs.sqlite")).unwrap();
        let store = restart();
        let run = store.claim_due(due).unwrap().unwrap();
        assert_eq!(run.job().selected_accounts.as_ref().unwrap()["work"], key);
        host.accounts.revoke(&actor, &first).unwrap();
        store
            .fail_known(&run, crate::jobs::Failure::AccessDenied, due + 1)
            .unwrap();
        assert!(propose(choose(&first)).await.is_err());
        let (second, _) = link_work(&host, &actor, app, "Second");
        let stale = propose(choose(&second)).await.ok().unwrap();
        host.accounts.revoke(&actor, &second).unwrap();
        assert!(apply(stale).await.is_err());
        let (last, key) = link_work(&host, &actor, app, "Replacement");
        let review = propose(choose(&last)).await.ok().unwrap();
        assert_eq!(review["previous"]["last_failure"], "access_denied");
        assert_eq!(review["apps"][app]["accounts"][0]["label"], "Replacement");
        let updated = apply(review).await.ok().unwrap();
        assert_eq!(updated["id"], rule.id);
        assert_eq!(updated["suspended"], false);
        let store = restart();
        let next = store.claim_due(due + 600_000).unwrap().unwrap();
        assert_eq!(next.job().selected_accounts.as_ref().unwrap()["work"], key);
        assert_eq!(next.job().input, json!({"message":"original"}));
        assert_eq!(
            store.get(&run.job().summary.id).unwrap().summary.state,
            crate::jobs::State::Failed
        );
    }

    #[tokio::test]
    #[ignore = "Requires approved runner assets"]
    async fn reviewed_edits_keep_the_same_schedule_and_earlier_receipts() {
        let (_dir, host, actor, _) = review_host();
        let accounts = &host.accounts;
        let store = host.jobs.as_ref().unwrap();
        let app = "tracker";
        let first = issue(&host, &actor);
        let next = issue(&host, &actor);
        let due = now_millis() + 3_600_000;
        let plan = json!({"run_as":"personal","name":"Earlier","every_seconds":600,"due_at":due,
            "steps":[{"tool":"record","input":{"source":"private"}}]});
        let review = review_workflow(&host, &first, app, plan)
            .await
            .ok()
            .unwrap();
        let id = work_id();
        let saved = activate_workflow(&host, &actor, &first, app, review, id.clone())
            .await
            .ok()
            .unwrap();
        let propose = |plan| review_workflow(&host, &next, app, plan);
        let apply = |review, work| activate_workflow(&host, &actor, &next, app, review, work);
        let control = |action| workspace_control(&host, &actor, &next, app, &id, action);
        for invalid in [
            json!({"schedule":id}),
            json!({"schedule":id,"run_as":"app","name":"Changed owner"}),
            json!({"schedule":id,"steps":[]}),
            json!({"schedule":id,"every_seconds":59}),
            json!({"schedule":id,"due_at":-1}),
            json!({"schedule":id,"steps":[{"app_id":"outbox","tool":"record","input":{}}]}),
        ] {
            assert!(propose(invalid).await.is_err());
        }
        let edit = json!({"schedule":id,"name":"Later","cron":{"expression":"0 13 * * MON","timezone":"UTC"}});
        let stale = propose(edit.clone()).await.ok().unwrap();
        assert_eq!(stale["previous"]["next_due"], due);
        assert_eq!(stale["previous"]["name"], "Earlier");
        assert_eq!(stale["steps_replaced"], false);
        assert_eq!(stale["plan"]["run_as"], "personal");
        assert_eq!(stale["plan"]["steps"][0]["input"]["source"], "private");
        assert!(stale["plan"].get("every_seconds").is_none());
        assert!(stale["plan"].get("due_at").is_none());
        assert_eq!(
            store.list_recurring(app, 10).unwrap()[0].name.as_deref(),
            Some("Earlier")
        );
        control("pause").await.ok().unwrap();
        assert!(apply(stale, work_id()).await.is_err());
        let pending_stop = workspace_schedule(&host, &next, app, &id, "cancel")
            .await
            .ok()
            .unwrap();
        let approved = propose(edit).await.ok().unwrap();
        let change = work_id();
        let changed = apply(approved.clone(), change.clone()).await.ok().unwrap();
        assert_eq!(changed["id"], id);
        assert_eq!(changed["created_at"], saved["created_at"]);
        assert_eq!(changed["paused"], true);
        assert_eq!(changed["next_due"], Value::Null);
        assert_eq!(changed["cron"]["expression"], "0 13 * * MON");
        assert_eq!(changed["steps"][0]["approval_required"], true);
        assert!(apply(approved, work_id()).await.is_err());
        assert!(
            crate::jobs::workspace_control(&host, &actor, &next, app, &pending_stop, work_id())
                .await
                .is_err()
        );
        let replacement = json!({"schedule":id,"every_seconds":120,
            "steps":[{"tool":"record","input":{"source":"new"}}]});
        let review = propose(replacement.clone()).await.ok().unwrap();
        assert_eq!(review["steps_replaced"], true);
        assert_eq!(review["plan"]["name"], "Later");
        assert_eq!(review["plan"]["every_seconds"], 120);
        assert!(review["plan"].get("cron").is_none());
        let conflict = propose(json!({"schedule":id,"name":"Competing"}))
            .await
            .ok()
            .unwrap();
        let update = work_id();
        let changed = apply(review, update.clone()).await.ok().unwrap();
        assert!(apply(conflict, work_id()).await.is_err());
        assert_eq!(changed["id"], id);
        assert_eq!(changed["paused"], true);
        let rows = workspace_schedules(&host, &next, app).await.ok().unwrap();
        assert_eq!(rows.as_array().unwrap().len(), 1);
        assert!(!rows.to_string().contains("private"));
        let created_via = |agent: &AuthorizedAgent| {
            let mut ids = Vec::new();
            store
                .visit_active_schedules(actor.subject(), "", None, Some(agent.grant_id()), |rule| {
                    ids.push(rule.id);
                    Ok(ControlFlow::Continue(()))
                })
                .unwrap();
            ids
        };
        assert_eq!(created_via(&first), std::slice::from_ref(&id));
        assert!(created_via(&next).is_empty());
        let reopened = JobStore::open(host.profile_dir().join("jobs.sqlite")).unwrap();
        for (work, name, due) in [
            (&id, "Earlier", Some(due)),
            (&change, "Later", None),
            (&update, "Later", None),
        ] {
            assert_eq!(
                reopened.saved_plan(app, work).unwrap().unwrap(),
                json!({"id":id,"name":name,"next_due":due})
            );
            assert!(reopened.saved_plan("other", work).unwrap().is_none());
        }
        control("resume").await.ok().unwrap();
        let before_run = propose(json!({"schedule":id,"name":"Won't apply"}))
            .await
            .ok()
            .unwrap();
        let pending_run = workspace_schedule(&host, &next, app, &id, "run")
            .await
            .ok()
            .unwrap();
        let job = control("run").await.ok().unwrap();
        let job = store.get(job["job"]["id"].as_str().unwrap()).unwrap();
        assert_eq!(job.input, json!({"source":"new"}));
        assert!(apply(before_run, work_id()).await.is_err());
        assert!(propose(replacement).await.is_err());
        store.cancel(&job.summary.id, now_millis()).unwrap();
        assert!(
            crate::jobs::workspace_control(&host, &actor, &next, app, &pending_run, work_id())
                .await
                .is_err()
        );
        assert!(!accounts.workspace_editor(&next, app).unwrap());
    }

    #[tokio::test]
    #[ignore = "Requires approved runner assets"]
    async fn repairs_keep_selected_accounts_and_never_adopt_relinked_credentials() {
        let (_dir, host, actor, other) = review_host();
        let accounts = &host.accounts;
        let store = host.jobs.as_ref().unwrap();
        let app = "tracker";
        let agent = issue(&host, &actor);
        let slot = Slot {
            name: "work",
            scope: SlotScope::Personal,
            oauth_origin: None,
            provider: "https://work.example",
            many: false,
        };
        let link = |label| {
            let account = accounts
                .create_account(&actor, slot.provider, label, b"fixture")
                .unwrap();
            accounts
                .link(app, &actor, &slot, Some(&account.id))
                .unwrap();
            account.id
        };
        let selected = link("Selected");
        let key = accounts
            .workflow_approval_key(app, crate::access::Caller::User(&actor), &slot, &selected)
            .unwrap();
        let pins = BTreeMap::from([(slot.name.to_owned(), key)]);
        let version = host.apps.active_digest(app).unwrap().unwrap();
        let now = now_millis();
        let request = WorkflowRequest::new(
            app.into(),
            vec![WorkflowStep {
                selected_accounts: Some(pins.clone()),
                approval_required: false,
                from_previous: Default::default(),
                target: Schedule {
                    app_id: app.into(),
                    tool: "record".into(),
                    input: json!({"query":"old"}),
                    version: version.clone(),
                    due_at: now,
                    effect: Effect::External,
                },
            }],
            Some(WorkflowOwner {
                subject: actor.subject().into(),
                personal: true,
            }),
        );
        let cadence = Cadence::Interval { every_seconds: 600 };
        let original = store
            .schedule_workflow(request, &version, cadence, None, None, now)
            .unwrap();
        let first = store.claim_due(now).unwrap().unwrap();
        store
            .fail_known(&first, crate::jobs::Failure::AccessDenied, now + 1)
            .unwrap();
        let rename = json!({"schedule":original.id,"name":"Renamed"});
        let repair =
            json!({"schedule":original.id,"steps":[{"tool":"record","input":{"query":"new"}}]});
        let propose = |plan| review_workflow(&host, &agent, app, plan);
        let apply = |review| activate_workflow(&host, &actor, &agent, app, review, work_id());
        assert!(propose(rename.clone()).await.is_err());
        accounts
            .set_role(app, &actor, &other, Some(AppRole::Editor))
            .unwrap();
        let other_agent = issue(&host, &other);
        assert!(
            review_workflow(&host, &other_agent, app, repair.clone())
                .await
                .is_err()
        );
        let review = propose(repair.clone()).await.ok().unwrap();
        assert_eq!(review["previous"]["last_failure"], "access_denied");
        assert_eq!(review["apps"][app]["accounts"][0]["label"], "Selected");
        assert_eq!(review["selected_accounts"], true);
        let saved = apply(review).await.ok().unwrap();
        assert_eq!(saved["id"], original.id);
        assert_eq!(saved["suspended"], false);
        assert_eq!(saved["next_due"], now + 600_000);
        let run = workspace_control(&host, &actor, &agent, app, &original.id, "run")
            .await
            .ok()
            .unwrap();
        let job = store.get(run["job"]["id"].as_str().unwrap()).unwrap();
        assert_eq!(job.selected_accounts, Some(pins));
        assert_eq!(job.input, json!({"query":"new"}));
        store.cancel(&job.summary.id, now_millis()).unwrap();
        let stale = propose(rename).await.ok().unwrap();
        link("Different");
        assert!(apply(stale).await.is_err());
        assert!(propose(repair).await.is_err());
    }

    #[tokio::test]
    #[ignore = "Requires approved runner assets"]
    async fn moving_a_standalone_action_keeps_its_approval_after_restart() {
        let (_dir, host, actor, _) = review_host();
        let app = "tracker";
        let agent = issue(&host, &actor);
        let now = now_millis();
        let due = now + 60_000;
        let target = Schedule {
            app_id: app.into(),
            version: host.apps.active_digest(app).unwrap().unwrap(),
            tool: "deliver".into(),
            input: json!({"message":"original"}),
            due_at: due,
            effect: Effect::External,
        };
        let rule = host
            .jobs
            .as_ref()
            .unwrap()
            .create_recurring_as(
                target,
                Cadence::Interval { every_seconds: 600 },
                true,
                now,
                RunIdentity::personal(&actor),
                None,
            )
            .unwrap();
        let change = json!({"schedule":rule.id,"steps":[
            {"tool":"lookup","input":{},"approval_required":true},
            {"tool":"deliver","input":{},"approval_required":false,"from_previous":{"message":"/text"}}
        ]});
        let review = review_workflow(&host, &agent, app, change)
            .await
            .ok()
            .unwrap();
        activate_workflow(&host, &actor, &agent, app, review.clone(), work_id())
            .await
            .ok()
            .unwrap();
        let store = JobStore::open(host.profile_dir().join("jobs.sqlite")).unwrap();
        assert!(store.claim_due(due).unwrap().is_none());
        let workflow = store.list_workflows(app, 1).unwrap().pop().unwrap();
        store.approve(app, &workflow.steps[0].id).unwrap();
        let lookup = store.claim_due(due).unwrap().unwrap();
        assert_eq!(lookup.job().summary.tool, "lookup");
        store.mark_dispatched(&lookup, due).unwrap();
        store
            .complete(&lookup, &json!({"text":"resolved"}), due + 1)
            .unwrap();
        let delivery = store.get(&workflow.steps[1].id).unwrap();
        assert_eq!(delivery.summary.state, crate::jobs::State::AwaitingApproval);
        assert_eq!(
            store.approval_input(app, &delivery.summary.id).unwrap(),
            json!({"message":"resolved"})
        );
        assert!(store.claim_due(due + 2).unwrap().is_none());
        assert_eq!(review["plan"]["steps"][1]["approval_required"], true);
    }

    #[tokio::test]
    #[ignore = "Requires approved runner assets"]
    async fn shared_edits_require_maintenance_and_exclude_declared_schedules() {
        use crate::jobs::recurring::ScheduleName;
        let (_dir, host, actor, _) = review_host();
        let app = "tracker";
        let store = host.jobs.as_ref().unwrap();
        let agent = issue(&host, &actor);
        let version = host.apps.active_digest(app).unwrap().unwrap();
        let now = now_millis();
        let target = Schedule {
            app_id: app.into(),
            tool: "record".into(),
            input: json!({}),
            version: version.clone(),
            due_at: now + 60_000,
            effect: Effect::Local,
        };
        let shared = store
            .create_recurring(target.clone(), 60, true, now)
            .unwrap();
        let declared = store
            .create_recurring_as(
                target,
                Cadence::Interval { every_seconds: 60 },
                true,
                now,
                RunIdentity::App,
                Some(ScheduleName::Declared {
                    name: "configured",
                    automatic: false,
                }),
            )
            .unwrap();
        let propose =
            |id: &str| review_workflow(&host, &agent, app, json!({"schedule":id,"name":"Changed"}));
        assert!(propose(&shared.id).await.is_err());
        host.accounts
            .grant_workspace_tools(&agent, &actor, (app, &version), &[], true, None)
            .unwrap();
        assert!(propose(&declared.id).await.is_err());
        let allowed = propose(&shared.id).await.ok().unwrap();
        let changed = activate_workflow(&host, &actor, &agent, app, allowed, work_id())
            .await
            .ok()
            .unwrap();
        assert_eq!(changed["run_as"], "app");
        assert_eq!(changed["tool"], "record");
        assert_eq!(changed["name"], "Changed");
        assert_eq!(changed["id"], shared.id);
    }

    #[tokio::test]
    #[ignore = "Requires approved runner assets"]
    async fn review_pins_identity_versions_links_and_payload_before_scheduling() {
        let (_dir, host, actor, owner) = review_host();
        let accounts = &host.accounts;
        let store = host.jobs.as_ref().unwrap();
        let role = |role| accounts.set_role("outbox", &owner, &actor, role).unwrap();
        role(Some(AppRole::User));
        let slot = Slot {
            name: "work",
            scope: SlotScope::Personal,
            oauth_origin: None,
            provider: "https://work.example",
            many: false,
        };
        let relink = || {
            let account = accounts
                .create_account(&actor, slot.provider, "Work", b"fixture value")
                .unwrap();
            accounts
                .link("outbox", &actor, &slot, Some(&account.id))
                .unwrap();
        };
        relink();
        let plan = json!({"name":"Monday digest","run_as":"personal","cron":{"expression":"0 9 * * MON","timezone":"UTC"},
            "steps":[{"tool":"record","input":{"id":9007199254740993_u64}},
                {"app_id":"outbox","tool":"record","input":{},"from_previous":{"message":"/saved"}}]});
        let audience = "https://runtap.test/mcp";
        let grant = accounts
            .issue_workspace(&actor, audience, Transport::Http, Duration::from_secs(60))
            .unwrap();
        let agent = accounts
            .authenticate_agent(grant.token(), audience, Transport::Http)
            .unwrap();
        let preview = |plan| review_workflow(&host, &agent, "tracker", plan);
        let activate =
            |review| activate_workflow(&host, &actor, &agent, "tracker", review, work_id());
        let no_interactive_access = || {
            assert!(accounts.agent_tools(&agent).unwrap().is_empty());
            for id in ["tracker", "outbox"] {
                assert!(
                    accounts
                        .check_agent_tool(&agent, id, "record", None)
                        .is_err()
                );
                assert!(!accounts.workspace_editor(&agent, id).unwrap());
            }
        };
        no_interactive_access();
        let unauthorized = preview(plan.clone()).await.ok().unwrap();
        assert!(
            activate_workflow(&host, &owner, &agent, "tracker", unauthorized, work_id())
                .await
                .is_err()
        );
        let mut wrong = plan.clone();
        wrong.as_object_mut().unwrap().remove("run_as");
        assert!(matches!(
            preview(wrong.clone()).await,
            Err(ApiError(StatusCode::BAD_REQUEST, _))
        ));
        wrong["run_as"] = json!("app");
        let mut shared = wrong.clone();
        shared["steps"].as_array_mut().unwrap().truncate(1);
        let shared = preview(shared).await.ok().unwrap();
        assert_eq!(shared["owner"], "App tracker");
        assert_eq!(shared["submitted_by"], actor.subject());
        assert!(preview(wrong).await.is_err());
        let mut wrong = plan.clone();
        wrong["steps"][1]["tool"] = json!("unknown");
        assert!(preview(wrong).await.is_err());
        let mut wrong = plan.clone();
        wrong["steps"][1]["from_previous"]["message"] = json!("not a pointer");
        assert!(matches!(
            preview(wrong).await,
            Err(ApiError(StatusCode::BAD_REQUEST, _))
        ));
        for name in ["", "  ", "misleading\nlabel", "A\u{202e}B", &"x".repeat(97)] {
            let mut invalid = plan.clone();
            invalid["name"] = json!(name);
            assert!(matches!(
                preview(invalid).await,
                Err(ApiError(StatusCode::BAD_REQUEST, _))
            ));
        }
        let review = preview(plan.clone()).await.ok().unwrap();
        let mut renamed = review.clone();
        renamed["plan"]["name"] = json!("Another plan");
        assert!(matches!(
            activate(renamed).await,
            Err(ApiError(StatusCode::CONFLICT, _))
        ));
        assert_eq!(review["apps"]["outbox"]["accounts"][0]["label"], "Work");
        assert_eq!(review["steps"][1]["approval_required"], true);
        assert!(
            review["plan_json"]
                .as_str()
                .unwrap()
                .contains("9007199254740993")
        );
        assert!(!review.to_string().contains("fixture value"));
        let mut changed = review.clone();
        changed["plan"]["steps"][0]["input"]["id"] = json!(42);
        assert!(matches!(
            activate(changed).await,
            Err(ApiError(StatusCode::CONFLICT, _))
        ));
        relink();
        assert!(matches!(
            activate(review).await,
            Err(ApiError(StatusCode::CONFLICT, _))
        ));
        let review = preview(plan.clone()).await.ok().unwrap();
        let second = deploy(&host, "outbox", "release two");
        assert!(activate(review.clone()).await.is_err());
        assert!(matches!(
            activate(review).await,
            Err(ApiError(StatusCode::CONFLICT, _))
        ));
        let review = preview(plan.clone()).await.ok().unwrap();
        role(None);
        assert!(activate(review.clone()).await.is_err());
        assert!(store.list_recurring("tracker", 100).unwrap().is_empty());
        role(Some(AppRole::User));
        assert!(activate(review.clone()).await.is_err());
        assert!(
            accounts
                .linked_accounts("outbox", &actor, &slot)
                .unwrap()
                .is_empty()
        );
        assert!(matches!(
            activate(review).await,
            Err(ApiError(StatusCode::CONFLICT, _))
        ));
        relink();
        let fresh = preview(plan).await.ok().unwrap();
        let saved = activate(fresh.clone()).await.ok().unwrap();
        assert_eq!(saved["steps"][1]["version"], second);
        assert_eq!(saved["run_as"], "personal");
        let id = saved["id"].as_str().unwrap();
        let list = || workspace_schedules(&host, &agent, "tracker");
        let control = |action| workspace_control(&host, &actor, &agent, "tracker", id, action);
        let rows = list().await.ok().unwrap();
        assert_eq!(rows[0]["id"], id);
        assert_eq!(rows[0]["name"], "Monday digest");
        assert!(!rows.to_string().contains("9007199254740993"));
        assert!(!rows.to_string().contains("fixture value"));
        assert!(
            workspace_control(&host, &actor, &agent, "outbox", id, "cancel")
                .await
                .is_err()
        );
        assert!(control("unknown").await.is_err());
        assert!(control("pause").await.is_ok());
        assert_eq!(list().await.ok().unwrap()[0]["paused"], true);
        assert!(control("run").await.is_err());
        let inspect = |action| workspace_schedule(&host, &agent, "tracker", id, action);
        let resume = inspect("resume").await.ok().unwrap();
        let execution = &resume["execution"];
        assert_eq!(execution["apps"]["outbox"]["accounts"][0]["label"], "Work");
        assert_eq!(
            execution["plan"]["steps"][1]["from_previous"]["message"],
            "/saved"
        );
        assert!(
            execution["plan_json"]
                .as_str()
                .unwrap()
                .contains("9007199254740993")
        );
        assert!(!resume.to_string().contains("fixture value"));
        relink();
        assert!(matches!(
            crate::jobs::workspace_control(&host, &actor, &agent, "tracker", &resume, work_id())
                .await,
            Err(ApiError(StatusCode::CONFLICT, _))
        ));
        assert_eq!(list().await.ok().unwrap()[0]["paused"], true);
        assert!(control("resume").await.is_ok());
        let run = inspect("run").await.ok().unwrap();
        relink();
        assert!(matches!(
            crate::jobs::workspace_control(&host, &actor, &agent, "tracker", &run, work_id()).await,
            Err(ApiError(StatusCode::CONFLICT, _))
        ));
        assert_eq!(list().await.ok().unwrap()[0]["last_job"], Value::Null);
        assert!(control("run").await.ok().unwrap()["job"]["id"].is_string());
        let busy = &list().await.ok().unwrap()[0];
        assert_eq!(busy["last_state"], "awaiting_approval");
        assert!(matches!(
            inspect("run").await,
            Err(ApiError(StatusCode::CONFLICT, _))
        ));
        assert_eq!(
            list().await.ok().unwrap()[0]["last_workflow"],
            busy["last_workflow"]
        );
        assert!(inspect("pause").await.is_ok());
        let retired = deploy(&host, "outbox", "retirement check");
        let preview = inspect("cancel").await.ok().unwrap();
        assert_eq!(preview["retired"], true);
        assert_eq!(preview["schedule"]["steps"][1]["retired"], true);
        assert_eq!(list().await.ok().unwrap()[0]["steps"][1]["retired"], true);
        assert!(matches!(
            inspect("run").await,
            Err(ApiError(StatusCode::CONFLICT, _))
        ));
        assert!(matches!(
            inspect("resume").await,
            Err(ApiError(StatusCode::CONFLICT, _))
        ));
        assert_ne!(retired, second);
        host.apps.activate("outbox", &second).unwrap();
        assert!(control("cancel").await.is_ok());
        assert!(list().await.ok().unwrap()[0]["cancelled_at"].is_number());
        no_interactive_access();
        let member = review_workflow(&host, &agent, "outbox", fresh["plan"].clone())
            .await
            .ok()
            .unwrap();
        let personal = activate_workflow(&host, &actor, &agent, "outbox", member, work_id())
            .await
            .ok()
            .unwrap();
        let series = personal["id"].as_str().unwrap();
        assert_eq!(
            workspace_schedules(&host, &agent, "outbox")
                .await
                .ok()
                .unwrap()[0]["id"],
            series
        );
        assert!(
            workspace_control(&host, &actor, &agent, "outbox", series, "pause")
                .await
                .is_ok()
        );
        let other = accounts
            .issue_workspace(&owner, audience, Transport::Http, Duration::from_secs(60))
            .unwrap();
        let other = accounts
            .authenticate_agent(other.token(), audience, Transport::Http)
            .unwrap();
        assert_eq!(
            workspace_schedules(&host, &other, "outbox")
                .await
                .ok()
                .unwrap(),
            json!([])
        );
        assert!(
            workspace_control(&host, &owner, &other, "outbox", series, "resume")
                .await
                .is_err()
        );
        let single = Schedule {
            app_id: "outbox".into(),
            tool: "record".into(),
            version: second,
            input: json!({"message":"private"}),
            due_at: 60000,
            effect: Effect::External,
        };
        let personal = store
            .create_recurring_as(
                single.clone(),
                Cadence::Interval { every_seconds: 60 },
                true,
                1,
                RunIdentity::personal(&actor),
                None,
            )
            .unwrap();
        let review = workspace_schedule(&host, &agent, "outbox", &personal.id, "run")
            .await
            .ok()
            .unwrap();
        assert_eq!(
            review["execution"]["plan"]["steps"][0]["input"]["message"],
            "private"
        );
        assert_eq!(
            review["execution"]["apps"]["outbox"]["accounts"][0]["label"],
            "Work"
        );
        let updated = deploy(&host, "outbox", "single target drift");
        assert_ne!(updated, personal.version);
        assert!(
            crate::jobs::workspace_control(&host, &actor, &agent, "outbox", &review, work_id())
                .await
                .is_err()
        );
        assert_eq!(
            workspace_schedule(&host, &agent, "outbox", &personal.id, "cancel")
                .await
                .ok()
                .unwrap()["retired"],
            true
        );
        host.apps.activate("outbox", &personal.version).unwrap();
        let shared = store.create_recurring(single, 60, true, 1).unwrap();
        let rows = workspace_schedules(&host, &agent, "outbox")
            .await
            .ok()
            .unwrap();
        assert!(
            rows.as_array()
                .unwrap()
                .iter()
                .any(|row| row["id"] == personal.id)
        );
        assert!(!rows.to_string().contains("private"));
        assert!(
            workspace_control(&host, &actor, &agent, "outbox", &personal.id, "pause")
                .await
                .is_ok()
        );
        let resume = workspace_schedule(&host, &agent, "outbox", &personal.id, "resume")
            .await
            .ok()
            .unwrap();
        assert_eq!(resume["schedule"]["next_due"], Value::Null);
        assert_eq!(resume["execution"]["plan"]["due_at"], 60000);
        assert_eq!(
            workspace_schedules(&host, &other, "outbox")
                .await
                .ok()
                .unwrap(),
            json!([])
        );
        assert!(
            workspace_control(&host, &owner, &other, "outbox", &shared.id, "pause")
                .await
                .is_err()
        );
        accounts
            .grant_workspace_tools(&other, &owner, ("outbox", &shared.version), &[], true, None)
            .unwrap();
        assert_eq!(
            workspace_schedules(&host, &other, "outbox")
                .await
                .ok()
                .unwrap()[0]["id"],
            shared.id
        );
        assert!(
            workspace_control(&host, &owner, &other, "outbox", &shared.id, "pause")
                .await
                .is_ok()
        );
        assert!(
            workspace_control(&host, &owner, &other, "outbox", &personal.id, "cancel")
                .await
                .is_err()
        );
        no_interactive_access();
        accounts.revoke_agent(&actor, agent.grant_id()).unwrap();
        assert!(list().await.is_err());
        assert!(
            workspace_control(&host, &actor, &agent, "outbox", series, "resume")
                .await
                .is_err()
        );
        assert!(activate(fresh).await.is_err());
        assert_eq!(store.list_recurring("tracker", 100).unwrap().len(), 1);
    }
}
