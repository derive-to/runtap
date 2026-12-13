use crate::{
    jobs::{
        AuthoredListInput, AuthoredRun, AuthoredStart, AuthoredStartInput, Claim, JobStore,
        Schedule,
        authored::{AuthoredState, CheckpointBudget, WorkflowAccess},
    },
    runner::WorkflowAction,
};

use super::*;

#[derive(Clone, Copy)]
pub(crate) enum StepAccess {
    External,
    Query,
    Mutation(CheckpointBudget),
}

#[derive(Clone)]
pub(super) struct WorkflowLease {
    store: JobStore,
    claim: Arc<Claim>,
    access: StepAccess,
    scope: Arc<WorkflowAccess>,
    external: Option<Arc<ExternalStep>>,
    tool: Option<(Arc<Manifest>, usize)>,
}

#[derive(Default)]
struct Writes {
    sent: usize,
    acknowledged: usize,
    last_status: Option<u16>,
    deferred: bool,
}

#[derive(PartialEq, Eq)]
pub(crate) enum WriteDelivery {
    Unconfirmed,
    Refused(u16),
    Acknowledged,
}

pub(super) struct ExternalStep {
    key: String,
    retrying: bool,
    writes: Mutex<Option<Writes>>,
}

impl ExternalStep {
    pub(super) fn acknowledge(&self, status: u16) -> Result<()> {
        let mut open = self.writes.lock().map_err(|_| InvocationError::Uncertain)?;
        if let Some(writes) = open.as_mut() {
            writes.acknowledged += 1;
            writes.last_status = Some(status);
        }
        Ok(())
    }

    fn close(&self) -> Result<WriteDelivery> {
        let writes = self
            .writes
            .lock()
            .ok()
            .and_then(|mut slot| slot.take())
            .ok_or(InvocationError::Uncertain)?;
        if writes.deferred {
            return Err(InvocationError::WorkflowStorageUnavailable);
        }
        if writes.sent != writes.acknowledged
            || self.retrying && !matches!(writes.last_status, Some(200..=299))
        {
            return Ok(WriteDelivery::Unconfirmed);
        }
        match (writes.sent, writes.last_status) {
            (1, Some(status @ (400 | 401 | 403..=405 | 410 | 412..=415 | 422))) => {
                Ok(WriteDelivery::Refused(status))
            }
            _ => Ok(WriteDelivery::Acknowledged),
        }
    }
}

impl WorkflowLease {
    pub(super) fn dispatch_tool(&self, runtime: &AppRuntime, caller: &InvokeAs) -> Result<()> {
        let (manifest, _) = self.tool.as_ref().ok_or(InvocationError::Forbidden)?;
        self.dispatch(runtime, caller, manifest, |_| match self.access {
            StepAccess::Query => self
                .store
                .check_authored_claim(&self.claim, InvocationPhase::BeforeDispatch),
            StepAccess::Mutation(_) => self.store.mark_mutation_in_flight(&self.claim),
            StepAccess::External => Err(crate::jobs::JobError::Conflict),
        })
    }

    fn dispatch(
        &self,
        runtime: &AppRuntime,
        caller: &InvokeAs,
        manifest: &Manifest,
        mark: impl FnOnce(&ApprovalBindings) -> crate::jobs::Result<()>,
    ) -> Result<()> {
        let job = self.claim.job();
        let app = &job.summary.app_id;
        runtime
            .accounts
            .try_dispatch_workflow(
                app,
                caller.account_caller(),
                &review_slots(manifest, caller, None),
                self.scope.origin_tool.as_deref(),
                |links| {
                    if job.approval_bindings.is_some() {
                        runtime
                            .apps
                            .connect(app, false, std::time::Duration::ZERO)
                            .and_then(|db| crate::apps::require_active(&db, &job.summary.version))
                            .map_err(|error| {
                                if error.busy() {
                                    InvocationError::WorkflowStorageUnavailable
                                } else {
                                    error.into()
                                }
                            })?;
                    }
                    self.check_links(
                        &links.identities,
                        &links.credentials,
                        InvocationPhase::BeforeDispatch,
                    )?;
                    mark(&links.credentials).map_err(|error| match error {
                        crate::jobs::JobError::Conflict => InvocationError::Forbidden,
                        _ => InvocationError::WorkflowStorageUnavailable,
                    })
                },
            )?
            .ok_or(InvocationError::WorkflowStorageUnavailable)?
    }

    pub(super) fn confirm(
        &self,
        runtime: &AppRuntime,
        caller: &InvokeAs,
        app: &str,
        phase: InvocationPhase,
    ) -> Result<()> {
        self.store
            .check_authored_claim(&self.claim, phase)
            .map_err(|error| match error {
                crate::jobs::JobError::Sql(ref e) if crate::sqlite::busy(e) => {
                    InvocationError::WorkflowStorageUnavailable
                }
                other => workflow_error(other),
            })?;
        if let Some(tool) = &self.scope.origin_tool {
            caller.confirm(&runtime.accounts, app, tool, Some(false))?;
        }
        let Some((manifest, _)) = &self.tool else {
            return Ok(());
        };
        let job = self.claim.job();
        if job.approval_bindings.is_some() {
            runtime.apps.require_active(app, &job.summary.version)?;
        }
        let links = runtime.accounts.workflow_links(
            app,
            caller.account_caller(),
            &review_slots(manifest, caller, None),
            self.scope.origin_tool.as_deref(),
        )?;
        self.check_links(&links.identities, &links.credentials, phase)
    }

    fn check_links(
        &self,
        identities: &ApprovalBindings,
        credentials: &ApprovalBindings,
        phase: InvocationPhase,
    ) -> Result<()> {
        if identities != &self.scope.bindings {
            return Err(AccountError::StaleApproval.into());
        }
        self.check_credentials(credentials, phase)
    }

    fn check_credentials(
        &self,
        credentials: &ApprovalBindings,
        phase: InvocationPhase,
    ) -> Result<()> {
        let Some(approved) = &self.claim.job().approval_bindings else {
            return Ok(());
        };
        let (manifest, index) = self.tool.as_ref().ok_or(InvocationError::Forbidden)?;
        let tool = &manifest.tools[*index];
        if !credentials
            .iter()
            .filter(|(key, _)| tool.permits_account(binding_slot(key)))
            .eq(approved)
        {
            return Err(match phase {
                InvocationPhase::BeforeDispatch => InvocationError::ApprovalRequired,
                InvocationPhase::Running | InvocationPhase::SettlingWrite => {
                    InvocationError::WorkflowCredentialsChanged
                }
            });
        }
        Ok(())
    }

    pub(super) fn check_output(&self, output: &Value) -> Result<()> {
        if let StepAccess::Mutation(limit) = self.access
            && !limit.permits(output)
        {
            return Err(InvocationError::CheckpointLimit);
        }
        Ok(())
    }

    pub(super) fn check_capability(&self, request: &CapabilityRequest) -> Result<()> {
        let allowed = match self.access {
            StepAccess::External => matches!(
                request,
                CapabilityRequest::Fetch { .. } | CapabilityRequest::Accounts { .. }
            ),
            StepAccess::Query => matches!(
                request,
                CapabilityRequest::SqlQuery { .. }
                    | CapabilityRequest::Workflow {
                        action: WorkflowAction::Get { .. } | WorkflowAction::List { .. }
                    }
            ),
            StepAccess::Mutation(_) => !matches!(
                request,
                CapabilityRequest::Fetch { .. }
                    | CapabilityRequest::Workflow {
                        action: WorkflowAction::Terminate { .. }
                    }
            ),
        };
        allowed.then_some(()).ok_or(InvocationError::Forbidden)
    }

    pub(super) fn allows_header(&self, name: &str, value: &str) -> bool {
        name == "idempotency-key" && self.external.as_ref().is_some_and(|step| step.key == value)
    }

    pub(super) fn before_fetch(
        &self,
        context: &ApplicationContext,
        account: Option<(String, &String)>,
        method: &Method,
        keyed: Option<[u8; 32]>,
    ) -> Result<Option<&ExternalStep>> {
        let step = self.external.as_deref().ok_or(InvocationError::Forbidden)?;
        let mut open = step.writes.lock().map_err(|_| InvocationError::Uncertain)?;
        let writes = open.as_mut().ok_or(InvocationError::Forbidden)?;
        if writes.deferred {
            return Err(InvocationError::WorkflowStorageUnavailable);
        }
        if method.is_safe() {
            if keyed.is_some() && (step.retrying || writes.sent != writes.acknowledged) {
                return Err(InvocationError::Uncertain);
            }
            return Ok(None);
        }
        let single = keyed.filter(|_| writes.sent == 0);
        let sent = self.dispatch(
            &context.runtime,
            &context.caller,
            &context.manifest,
            |credentials| {
                if let Some((key, expected)) = account
                    && credentials.get(&key) != Some(expected)
                {
                    return Err(crate::jobs::JobError::Conflict);
                }
                self.store
                    .mark_authored_in_flight(&self.claim, single, step.retrying)
            },
        );
        writes.deferred =
            writes.sent == 0 && matches!(sent, Err(InvocationError::WorkflowStorageUnavailable));
        sent?;
        writes.sent += 1;
        Ok(Some(step))
    }
}

pub(super) fn write_digest(
    method: &Method,
    via: &Destination,
    url: &Url,
    approval_key: Option<&str>,
    headers: &HeaderMap,
    body: &str,
) -> Result<[u8; 32]> {
    use sha2::{Digest, Sha256};
    let fields = headers
        .iter()
        .map(|(name, value)| (name.as_str(), value.as_bytes()))
        .collect::<std::collections::BTreeMap<_, _>>();
    let request = (method.as_str(), via, url.as_str(), approval_key, fields);
    let encoded = serde_json::to_vec(&request).map_err(|_| InvocationError::Input)?;
    Ok(Sha256::new()
        .chain_update(encoded)
        .chain_update(body)
        .finalize()
        .into())
}

pub(crate) struct AuthoredCaller {
    pub(super) caller: InvokeAs,
    credentials: ApprovalBindings,
}

pub(crate) struct WorkflowReplay {
    pub reply: Value,
    pub delivery: WriteDelivery,
}

pub(crate) struct AuthoredExecution {
    runtime: AppRuntime,
    retrying_write: bool,
    build: Arc<WorkerdBuild>,
    lease: WorkflowLease,
}

enum WorkflowApproval {
    Credentials(ApprovalBindings),
    Identities(ApprovalBindings),
    Parent(WorkflowLease),
}

impl WorkflowApproval {
    fn check(
        &self,
        identities: &ApprovalBindings,
        credentials: &ApprovalBindings,
    ) -> Result<Option<&Claim>> {
        let current = match self {
            Self::Credentials(expected) => expected == credentials,
            Self::Identities(expected) => expected == identities,
            Self::Parent(lease) => {
                lease.check_links(identities, credentials, InvocationPhase::Running)?;
                return Ok(Some(&lease.claim));
            }
        };
        if !current {
            return Err(AccountError::StaleApproval.into());
        }
        Ok(None)
    }
}

impl InvokeAs {
    fn authored_identity(&self) -> RunIdentity {
        match self {
            Self::Agent(agent) | Self::ScheduledAgent(agent) => RunIdentity::agent(agent),
            Self::ScheduledWorkflow {
                actor,
                personal,
                apps,
                selected_by_app,
                ..
            } => RunIdentity::Workflow {
                subject: actor.subject().into(),
                personal: *personal,
                apps: apps.to_vec(),
                selected_by_app: (**selected_by_app).clone(),
            },
            _ => self
                .principal()
                .map_or(RunIdentity::App, RunIdentity::personal),
        }
    }
}

impl AppRuntime {
    pub(crate) fn with_jobs(mut self, jobs: Option<JobStore>) -> Self {
        self.jobs = jobs;
        self
    }

    pub(crate) fn begin_authored_run(
        &self,
        store: &JobStore,
        actor: &Principal,
        app: &str,
        shared: bool,
        input: AuthoredStartInput,
    ) -> Result<AuthoredRun> {
        let caller = if shared {
            InvokeAs::Background
        } else {
            InvokeAs::User(actor.clone())
        };
        let (version, manifest) = self
            .apps
            .active_manifest(app)?
            .ok_or(InvocationError::Undeployed)?;
        self.enqueue_authored(
            store,
            app,
            &version,
            &manifest,
            &caller,
            Some(actor),
            None,
            input,
            ResultSources::new(),
            None,
            None,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn enqueue_authored(
        &self,
        store: &JobStore,
        app: &str,
        version: &str,
        manifest: &Manifest,
        caller: &InvokeAs,
        actor: Option<&Principal>,
        origin_tool: Option<&str>,
        request: AuthoredStartInput,
        mut sources: ResultSources,
        approval: Option<&WorkflowApproval>,
        transaction: Option<&InvocationTransaction>,
    ) -> Result<AuthoredRun> {
        let definition = manifest
            .workflows
            .get(&request.workflow)
            .ok_or(InvocationError::Forbidden)?;
        validate_tool_input(&definition.input, &request.input)?;
        let origin_tool = match approval {
            Some(WorkflowApproval::Parent(lease)) => lease.scope.origin_tool.as_deref(),
            _ => origin_tool,
        };
        let identity = caller.authored_identity();
        let slots = review_slots(manifest, caller, None);
        let enqueue = |active: Option<&str>| {
            self.accounts.with_workflow_links(
                app,
                actor,
                caller.account_caller(),
                &slots,
                origin_tool,
                |bindings, credentials| {
                    let parent = match approval {
                        Some(review) => review.check(&bindings, &credentials)?,
                        None => None,
                    };
                    bind_sources(&mut sources, app, manifest, &bindings)?;
                    let due_at = now_millis();
                    store
                        .start_authored(
                            AuthoredStart {
                                sources,
                                target: Schedule {
                                    app_id: app.into(),
                                    version: version.into(),
                                    tool: request.workflow,
                                    input: request.input,
                                    due_at,
                                    effect: Effect::Local,
                                },
                                identity,
                                key: request.key,
                                origin_tool: origin_tool.map(str::to_owned),
                                bindings,
                                selected_accounts: caller.selected_accounts().cloned(),
                            },
                            active == Some(version),
                            parent,
                        )
                        .map_err(workflow_error)
                },
            )?
        };

        if let Some(transaction) = transaction {
            transaction.with_active_version(enqueue)?
        } else {
            self.apps.with_active_version(app, enqueue)?
        }
    }

    pub(super) fn authored_caller(
        &self,
        job: &Job,
        manifest: &Manifest,
        scope: &WorkflowAccess,
    ) -> Result<AuthoredCaller> {
        let summary = &job.summary;
        let caller = match &job.identity {
            RunIdentity::App => InvokeAs::Background,
            RunIdentity::Personal { subject } => {
                let principal = Principal::new(subject.clone());
                if !self
                    .accounts
                    .can_run_personal_job(&summary.app_id, &principal)?
                {
                    return Err(InvocationError::Forbidden);
                }
                InvokeAs::ScheduledUser(principal, job.selected_accounts.clone().map(Arc::new))
            }
            RunIdentity::Agent { subject, grant } => {
                let origin = scope
                    .origin_tool
                    .as_ref()
                    .ok_or(InvocationError::Forbidden)?;
                let actor = self.accounts.resume_agent(
                    &Principal::new(subject.clone()),
                    grant,
                    &summary.app_id,
                    origin,
                )?;
                InvokeAs::ScheduledAgent(actor)
            }
            RunIdentity::Workflow { .. } => {
                let caller = self.scheduled_caller(job)?;
                caller.confirm(&self.accounts, &summary.app_id, &summary.tool, None)?;
                caller
            }
        };
        let links = self.accounts.workflow_links(
            &summary.app_id,
            caller.account_caller(),
            &review_slots(manifest, &caller, None),
            scope.origin_tool.as_deref(),
        )?;
        if links.identities != scope.bindings {
            return Err(AccountError::StaleApproval.into());
        }
        Ok(AuthoredCaller {
            caller,
            credentials: links.credentials,
        })
    }

    pub(crate) async fn authored_receipt(
        &self,
        job: &Job,
        key: String,
    ) -> Result<Option<ToolOutput>> {
        let app = job.summary.app_id.clone();
        let version = job.summary.version.clone();
        let store = self.apps.clone();
        Ok(tokio::task::spawn_blocking(move || {
            InvocationTransaction::receipt(&store, &app, &version, &key)
        })
        .await
        .map_err(|_| StoreError::Invalid("workflow receipt"))??)
    }

    pub(crate) fn authored_execution(
        &self,
        store: JobStore,
        claim: Claim,
        spec: &AuthoredState,
    ) -> Result<AuthoredExecution> {
        let summary = &claim.job().summary;
        let build = Arc::new(self.workerd_build(&summary.app_id, &summary.version)?);
        let lease = WorkflowLease {
            store,
            claim: Arc::new(claim),
            access: StepAccess::External,
            scope: Arc::new(spec.access.clone()),
            external: None,
            tool: None,
        };
        Ok(AuthoredExecution {
            runtime: self.clone(),
            retrying_write: spec.pending_write.is_some(),
            build,
            lease,
        })
    }
}

impl AuthoredExecution {
    pub(crate) fn authorize(&self) -> Result<AuthoredCaller> {
        let job = self.lease.claim.job();
        let authorized =
            self.runtime
                .authored_caller(job, self.build.manifest(), &self.lease.scope)?;
        self.lease.confirm(
            &self.runtime,
            &authorized.caller,
            &job.summary.app_id,
            InvocationPhase::BeforeDispatch,
        )?;
        Ok(authorized)
    }

    pub(crate) async fn replay(
        &self,
        history: &[Value],
        external: Option<(&str, &str, AuthoredCaller, std::time::Duration)>,
    ) -> Result<WorkflowReplay> {
        let job = self.lease.claim.job();
        let summary = &job.summary;
        let mut attempt = json!({"run":summary.id,"input":job.input,"history":history});
        let timeout = external.as_ref().map(|(.., timeout)| *timeout);
        let step = external.as_ref().map(|(_, key, ..)| {
            Arc::new(ExternalStep {
                key: (*key).into(),
                retrying: self.retrying_write,
                writes: Mutex::new(Some(Writes::default())),
            })
        });
        let authority = external.map(|(name, key, AuthoredCaller { caller, .. }, _)| {
            attempt["external"] = json!({"name":name,"key":key});
            let mut workflow = self.lease.clone();
            workflow.external = step.clone();
            let context: Arc<dyn Capabilities> = Arc::new(ApplicationContext {
                approved_bindings: Some(self.lease.scope.bindings.clone()),
                authority: ExecutionAuthority::Workflow(workflow),
                ..ApplicationContext::new(
                    &self.runtime,
                    summary.app_id.clone(),
                    summary.version.clone(),
                    self.lease
                        .scope
                        .origin_tool
                        .clone()
                        .unwrap_or_else(|| summary.tool.clone()),
                    false,
                    self.build.manifest().clone(),
                    caller.clone(),
                )
            });
            (caller.runner_caller(&summary.app_id), context)
        });
        let sandbox = self.runtime.runner.admit().await?;
        let run = sandbox.execute(
            &self.build,
            Invocation::Workflow(&summary.tool, attempt),
            authority,
            None,
        );
        let result = match timeout {
            Some(limit) => tokio::time::timeout(limit, run)
                .await
                .unwrap_or(Err(RunnerError::Deadline)),
            None => run.await,
        };
        let delivery = step.map_or(Ok(WriteDelivery::Acknowledged), |step| step.close())?;
        match result {
            Ok(reply) => Ok(WorkflowReplay { reply, delivery }),
            Err(error) => Err(match delivery {
                WriteDelivery::Unconfirmed => InvocationError::Uncertain,
                WriteDelivery::Refused(status) => InvocationError::ProviderStatus {
                    status,
                    retry_after_seconds: None,
                },
                WriteDelivery::Acknowledged => error.into(),
            }),
        }
    }

    pub(crate) fn validate_output(&self, output: &Value) -> Result<()> {
        let definition = self
            .build
            .manifest()
            .workflows
            .get(&self.lease.claim.job().summary.tool)
            .ok_or(InvocationError::Forbidden)?;
        if let Some(schema) = &definition.output {
            validate_schema(schema, output)?;
        }
        Ok(())
    }

    pub(crate) async fn tool(
        &self,
        AuthoredCaller {
            caller,
            credentials,
        }: AuthoredCaller,
        tool: String,
        input: Value,
        access: StepAccess,
        key: String,
        timeout: std::time::Duration,
    ) -> Result<ToolOutput> {
        let job = self.lease.claim.job();
        let summary = &job.summary;
        let tool_index = self
            .build
            .manifest()
            .tools
            .iter()
            .position(|definition| definition.name == tool)
            .ok_or(InvocationError::Forbidden)?;
        let definition = &self.build.manifest().tools[tool_index];
        caller.confirm(
            &self.runtime.accounts,
            &summary.app_id,
            &tool,
            Some(definition.read_only),
        )?;
        if definition.read_only != matches!(access, StepAccess::Query) {
            return Err(InvocationError::Forbidden);
        }
        validate_tool_input(&definition.input, &input)?;
        let mut workflow = self.lease.clone();
        workflow.access = access;
        workflow.tool = Some((Arc::clone(self.build.manifest()), tool_index));
        if job.approval_bindings.is_some() {
            self.runtime
                .apps
                .require_active(&summary.app_id, &summary.version)?;
            workflow.check_credentials(&credentials, InvocationPhase::BeforeDispatch)?;
        }
        let prepared = PreparedInvocation {
            sources: job.sources.clone(),
            app: summary.app_id.clone(),
            version: summary.version.clone(),
            tool_index,
            input,
            caller,
            build: self.build.clone(),
            receipt_key: matches!(access, StepAccess::Mutation(_)).then_some(key),
            job_id: Some(summary.id.clone()),
            approved_bindings: Some(self.lease.scope.bindings.clone()),
            workflow: Some(workflow),
            forms: None,
        };
        let mut reviewed = self
            .runtime
            .admit_job(prepared, job.approval_bindings.is_some())
            .await?;
        reviewed.deadline = Some(tokio::time::Instant::now() + timeout);
        self.runtime.invoke_with_sources(reviewed).await
    }
}

impl ApplicationContext {
    pub(super) async fn workflow_control(&self, action: WorkflowAction) -> Result<Value> {
        let jobs = self
            .runtime
            .jobs
            .clone()
            .ok_or(InvocationError::Forbidden)?;
        let app = self.app.clone();
        let version = self.version.clone();
        let manifest = self.manifest.clone();
        let runtime = self.runtime.clone();
        let source = self.tool.clone();
        let approval = match &self.authority {
            ExecutionAuthority::Workflow(lease) => Some(WorkflowApproval::Parent(lease.clone())),
            ExecutionAuthority::Active => self
                .approved_bindings
                .clone()
                .map(WorkflowApproval::Credentials),
            ExecutionAuthority::ManagedWebhook(_) => self
                .approved_bindings
                .clone()
                .map(WorkflowApproval::Identities),
        };
        let transaction = match action {
            WorkflowAction::Start { .. } => {
                #[cfg(test)]
                runtime.child_start_requested.notify_one();
                self.data_transaction().await?
            }
            _ => None,
        };
        let caller = self.caller.clone();
        let read_only = self.read_only;
        let inherited = if matches!(action, WorkflowAction::Start { .. }) {
            self.events
                .lock()
                .map_err(|_| StoreError::Invalid("event buffer"))?
                .accounts
                .clone()
        } else {
            ResultSources::new()
        };
        let response = tokio::task::spawn_blocking(move || {
            let can_read = match &caller {
                InvokeAs::Agent(agent) | InvokeAs::ScheduledAgent(agent) => {
                    let accounts = &runtime.accounts;
                    if matches!(action, WorkflowAction::Terminate { .. }) {
                        accounts.require_agent_permission(agent, AgentPermission::Schedule)?;
                    }
                    let control = matches!(
                        action,
                        WorkflowAction::Start { .. } | WorkflowAction::Terminate { .. }
                    );
                    match accounts.require_agent_permission(agent, AgentPermission::ReadRun) {
                        Ok(_) => true,
                        Err(AccountError::Forbidden) if control => false,
                        Err(error) => return Err(error.into()),
                    }
                }
                _ => true,
            };
            let sources_allowed = |sources: &ResultSources| match &caller {
                InvokeAs::Agent(agent) | InvokeAs::ScheduledAgent(agent) => runtime
                    .accounts
                    .agent_can_read_sources(agent, &app, sources)
                    .unwrap_or(false),
                _ => true,
            };
            let scope = caller.authored_identity();
            let visible = |job: &Job| match (&caller, &job.identity) {
                (InvokeAs::Agent(_) | InvokeAs::ScheduledAgent(_), _)
                | (_, RunIdentity::Workflow { .. }) => {
                    job.identity == scope
                        && job.selected_accounts.as_ref() == caller.selected_accounts()
                        && sources_allowed(&job.sources)
                }
                (_, RunIdentity::App) => caller
                    .principal()
                    .is_none_or(|actor| runtime.accounts.can_edit(&app, actor).unwrap_or(false)),
                (_, RunIdentity::Personal { subject }) => {
                    caller
                        .principal()
                        .is_some_and(|actor| actor.subject() == subject)
                        && caller
                            .selected_accounts()
                            .is_none_or(|pins| job.selected_accounts.as_ref() == Some(pins))
                }
                _ => false,
            };
            let encode = |run: AuthoredRun| -> Result<ToolOutput> {
                if !can_read {
                    return Ok(json!({
                        "id": run.id, "app": run.app, "workflow": run.workflow,
                        "version": run.version, "status": run.status, "created_at": run.created_at
                    })
                    .into());
                }
                Ok(ToolOutput {
                    value: serde_json::to_value(&run).map_err(StoreError::from)?,
                    sources: run.sources,
                })
            };
            match action {
                WorkflowAction::Start {
                    workflow,
                    input,
                    key,
                } if !read_only => {
                    let origin = matches!(caller, InvokeAs::Agent(_) | InvokeAs::ScheduledAgent(_))
                        .then_some(source.as_str());
                    let run = runtime.enqueue_authored(
                        &jobs,
                        &app,
                        &version,
                        &manifest,
                        &caller,
                        caller.principal(),
                        origin,
                        AuthoredStartInput {
                            workflow,
                            input,
                            key: Some(key),
                        },
                        inherited,
                        approval.as_ref(),
                        transaction.as_deref(),
                    )?;
                    if !sources_allowed(&run.sources) {
                        return Err(match caller {
                            InvokeAs::ScheduledAgent(_) => InvocationError::Uncertain,
                            _ => InvocationError::Forbidden,
                        });
                    }
                    encode(run)
                }
                WorkflowAction::Get { run } => encode(
                    jobs.authored_run(&app, &run, visible)
                        .map_err(workflow_error)?,
                ),
                WorkflowAction::List { input } => {
                    let input: AuthoredListInput =
                        serde_json::from_value(input).map_err(StoreError::from)?;
                    let page = jobs
                        .authored_page(&app, input, visible)
                        .map_err(workflow_error)?;
                    let value = serde_json::to_value(&page).map_err(StoreError::from)?;
                    let mut sources = ResultSources::new();
                    for run in page.items {
                        merge_sources(&mut sources, run.sources);
                    }
                    Ok(ToolOutput { value, sources })
                }
                WorkflowAction::Terminate { run } if !read_only => encode(
                    jobs.terminate_authored(&app, &run, visible)
                        .map_err(workflow_error)?,
                ),
                _ => Err(InvocationError::Forbidden),
            }
        })
        .await
        .map_err(|_| StoreError::Invalid("workflow control"))??;
        if !response.sources.is_empty() {
            let mut events = self
                .events
                .lock()
                .map_err(|_| StoreError::Invalid("event buffer"))?;
            merge_sources(&mut events.accounts, response.sources);
        }
        Ok(response.value)
    }
}

fn merge_sources(target: &mut ResultSources, other: ResultSources) {
    for (app, accounts) in other {
        target.entry(app).or_default().extend(accounts);
    }
}

fn workflow_error(error: crate::jobs::JobError) -> InvocationError {
    match error {
        crate::jobs::JobError::Invalid(_) => InvocationError::Input,
        crate::jobs::JobError::NotFound | crate::jobs::JobError::Conflict => {
            InvocationError::Forbidden
        }
        crate::jobs::JobError::ScheduleConflict(_) => StoreError::AlreadyExists.into(),
        _ => StoreError::Invalid("workflow store").into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn delegated_work_cannot_adopt_an_unreviewed_identity_or_rotated_token() {
        let pins = |id: &str| ApprovalBindings::from([("calendar".into(), id.into())]);
        let direct = WorkflowApproval::Credentials(pins("home:1"));
        let nested = WorkflowApproval::Identities(pins("home"));
        assert!(direct.check(&pins("home"), &pins("home:1")).is_ok());
        assert!(direct.check(&pins("home"), &pins("home:2")).is_err());
        assert!(nested.check(&pins("home"), &pins("home:2")).is_ok());
        for review in [direct, nested] {
            assert!(review.check(&pins("team"), &pins("team:1")).is_err());
            assert!(
                review
                    .check(&ApprovalBindings::new(), &ApprovalBindings::new())
                    .is_err()
            );
        }
    }
}
