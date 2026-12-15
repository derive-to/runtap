use std::{
    path::Path,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    time::Instant,
};

use base64::{Engine as _, engine::general_purpose::STANDARD};
use reqwest::{
    Method,
    header::{HeaderMap, HeaderName, HeaderValue, RETRY_AFTER},
};
use rusqlite::TransactionBehavior;
use serde_json::{Value, json};
use tokio::sync::OnceCell;
use url::Url;

use crate::{
    access::{
        AccountError, Accounts, AgentPermission, AuthorizedAgent, Caller as AccountCaller,
        DeployToken, Principal, ResultSources, ReviewLink, Slot, SlotScope, SourceAccount,
    },
    activity::{Activity, TraceRecorder},
    elicitation::{AWAITING_FORM, FormClock, FormDelivery, FormError, INPUT_TIMEOUT, Prompt},
    jobs::{
        ApprovalBindings, Effect, Job, JobSummary, RunIdentity, RunMode, authored::InvocationPhase,
        now_millis,
    },
    net::{NetworkError, PublicHttp, check_destination},
    runner::{
        AccountScope, Admission, ApprovalDecision, Caller, Capabilities, CapabilityRequest,
        CapabilityResult, Destination, EventVisibility, FetchOptions, Invocation, Manifest, Runner,
        RunnerError, ToolDefinition, WORKERD, WorkerdBuild,
    },
};

use super::{
    AppData, AppStore, Build, StoreError, Version, cache,
    events::{
        EventSource, MAX_EVENT_BYTES, MAX_EVENTS, Occurrences, PendingEvent, PendingEvents,
        ToolOutput,
    },
    files, manifest, query,
    transaction::{InvocationTransaction, Mode},
};

pub(crate) enum DeploymentInput {
    Staged(String),
    Catalog {
        files: Vec<super::SourceFile>,
        release: crate::catalog::Release,
        reviewed: String,
        active: String,
    },
    Checkout {
        commit: String,
        files: Vec<super::SourceFile>,
    },
}

mod authored;
pub(crate) use authored::{StepAccess, WriteDelivery};
mod health;
mod managed_hook;
pub(crate) use managed_hook::{HookAction, managed_definition, managed_slot};

#[derive(Debug, thiserror::Error)]
pub enum InvocationError {
    #[error("The caller cannot use this app or tool")]
    Forbidden,
    #[error("This app has no deployed version")]
    Undeployed,
    #[error("The input does not match the tool schema")]
    Input,
    #[error("This tool requires approval")]
    ApprovalRequired,
    #[error("The app's approval rule denied this tool call")]
    ApprovalDenied,
    #[error("Account credentials changed while the workflow step was running")]
    WorkflowCredentialsChanged,
    #[error("Could not record workflow dispatch")]
    WorkflowStorageUnavailable,
    #[error("This step exceeds the workflow history limit")]
    CheckpointLimit,
    #[error("App storage is unavailable")]
    Store(#[from] StoreError),
    #[error("Account access is unavailable")]
    Account(#[from] AccountError),
    #[error("{0}")]
    Runner(#[from] RunnerError),
    #[error("The app refused a workflow step")]
    Refused(Box<InvocationError>),
    #[error("This run may have made changes. Check the destination before retrying.")]
    Uncertain,
    #[error("The provider request is unavailable")]
    Network(#[from] NetworkError),
    #[error("The provider returned HTTP {status}")]
    ProviderStatus {
        status: u16,
        retry_after_seconds: Option<u32>,
    },
}

type Result<T> = std::result::Result<T, InvocationError>;

#[derive(Clone)]
pub enum InvokeAs {
    User(Principal),
    Agent(AuthorizedAgent),
    Background,
    ScheduledUser(Principal, Option<Arc<ApprovalBindings>>),
    ScheduledAgent(AuthorizedAgent),
    ScheduledWorkflow {
        actor: Principal,
        personal: bool,
        apps: Arc<[String]>,
        selected_by_app: Arc<crate::jobs::WorkflowSelections>,
        selected_accounts: Option<Arc<ApprovalBindings>>,
    },
}

impl InvokeAs {
    fn carries_result(&self) -> bool {
        matches!(
            self,
            Self::ScheduledWorkflow { .. } | Self::ScheduledAgent(_)
        )
    }

    fn selected_accounts(&self) -> Option<&ApprovalBindings> {
        match self {
            Self::ScheduledUser(_, selected)
            | Self::ScheduledWorkflow {
                selected_accounts: selected,
                personal: true,
                ..
            } => selected.as_deref(),
            _ => None,
        }
    }

    fn account_caller(&self) -> AccountCaller<'_> {
        match self {
            Self::Agent(actor) | Self::ScheduledAgent(actor) => AccountCaller::Agent(actor),
            caller => match (caller.principal(), caller.selected_accounts()) {
                (Some(actor), Some(selection)) => AccountCaller::Selected(actor, selection),
                (Some(actor), None) => AccountCaller::User(actor),
                (None, _) => AccountCaller::Background,
            },
        }
    }

    fn principal(&self) -> Option<&Principal> {
        match self {
            Self::User(principal) | Self::ScheduledUser(principal, _) => Some(principal),
            Self::Agent(agent) | Self::ScheduledAgent(agent) => Some(agent.principal()),
            Self::ScheduledWorkflow {
                actor,
                personal: true,
                ..
            } => Some(actor),
            Self::Background
            | Self::ScheduledWorkflow {
                personal: false, ..
            } => None,
        }
    }

    fn runner_caller(&self, app: &str) -> Caller {
        match self.principal() {
            Some(principal) => Caller::User {
                id: principal.subject().to_owned(),
            },
            None => Caller::App { id: app.to_owned() },
        }
    }

    fn confirm(
        &self,
        accounts: &Accounts,
        app: &str,
        tool: &str,
        read_only: Option<bool>,
    ) -> Result<()> {
        match self {
            Self::User(principal) if accounts.can_use(app, principal)? => Ok(()),
            Self::User(_) => Err(InvocationError::Forbidden),
            Self::ScheduledUser(principal, _)
                if accounts.can_run_personal_job(app, principal)? =>
            {
                Ok(())
            }
            Self::ScheduledUser(..) => Err(InvocationError::Forbidden),
            Self::Agent(agent) => Ok(accounts.check_agent_tool(agent, app, tool, read_only)?),
            Self::ScheduledAgent(agent) => {
                accounts.require_agent_permission(agent, AgentPermission::Schedule)?;
                Ok(accounts.check_agent_tool(agent, app, tool, read_only)?)
            }
            Self::ScheduledWorkflow {
                actor,
                personal,
                apps,
                ..
            } if accounts.can_run_workflow(apps, actor, !personal)? => Ok(()),
            Self::ScheduledWorkflow { .. } => Err(InvocationError::Forbidden),
            Self::Background if accounts.app_exists(app)? => Ok(()),
            Self::Background => Err(InvocationError::Forbidden),
        }
    }
}

#[derive(Clone)]
pub struct AppRuntime {
    apps: AppStore,
    accounts: Arc<Accounts>,
    runner: Runner,
    catalog_build: Arc<Mutex<Option<Build>>>,
    http: PublicHttp,
    activity: Option<Activity>,
    jobs: Option<crate::jobs::JobStore>,
    #[cfg(test)]
    pub(crate) child_start_requested: Arc<tokio::sync::Notify>,
    pub(crate) stopping: tokio::sync::watch::Sender<bool>,
}

pub(crate) struct PreparedInvocation {
    sources: ResultSources,
    app: String,
    version: String,
    tool_index: usize,
    input: Value,
    caller: InvokeAs,
    build: Arc<WorkerdBuild>,
    receipt_key: Option<String>,
    job_id: Option<String>,
    approved_bindings: Option<ApprovalBindings>,
    workflow: Option<authored::WorkflowLease>,
    forms: Option<Arc<dyn FormDelivery>>,
}

impl PreparedInvocation {
    pub(crate) fn review_destinations(&mut self, accounts: &Accounts) -> Result<Option<String>> {
        let manifest = self.build.manifest();
        let tool = self.definition();
        let slots = review_slots(manifest, &self.caller, Some(tool));
        let origins = tool.origins(manifest);
        if slots.is_empty() && origins.is_empty() {
            return Ok(None);
        }
        let owner = self.caller.principal().ok_or(InvocationError::Forbidden)?;
        let (labels, bindings) = accounts.with_review_links(
            &self.app,
            owner,
            self.caller.account_caller(),
            &slots,
            |links| review_accounts(manifest, &slots, links),
        )??;
        use sha2::{Digest, Sha256};
        let digest =
            Sha256::digest(serde_json::to_vec(&bindings).map_err(|_| InvocationError::Input)?);
        let display = json!({"accounts":labels, "public_origins":origins});
        self.approved_bindings = Some(bindings);
        let mut snapshot = json!({"display":display, "fingerprint":hex::encode(digest)});
        if let InvokeAs::Agent(actor) = &self.caller
            && let Some(id) = actor.selected_account(&self.app)
        {
            snapshot["account"] = json!(id);
        }
        Ok(Some(snapshot.to_string()))
    }

    pub(crate) fn with_forms(mut self, forms: Option<Arc<dyn FormDelivery>>) -> Self {
        self.forms = forms;
        self
    }
    fn definition(&self) -> &ToolDefinition {
        &self.build.manifest().tools[self.tool_index]
    }
}

pub(crate) struct ReviewedInvocation {
    invocation: PreparedInvocation,
    admission: Option<Admission>,
    deadline: Option<tokio::time::Instant>,
}

impl ReviewedInvocation {
    fn new(invocation: PreparedInvocation) -> Self {
        Self {
            invocation,
            admission: None,
            deadline: None,
        }
    }

    pub(crate) fn with_forms(mut self, forms: Option<Arc<dyn FormDelivery>>) -> Self {
        self.invocation.forms = forms;
        self
    }
}

pub(crate) struct Proposal<'a> {
    pub caller: &'a InvokeAs,
    pub app: &'a str,
    pub tool: &'a str,
    pub version: &'a str,
    pub input: &'a Value,
    pub read_only: bool,
}

impl PreparedInvocation {
    pub(crate) fn proposal(&self) -> Proposal<'_> {
        Proposal {
            caller: &self.caller,
            app: &self.app,
            tool: &self.definition().name,
            version: &self.version,
            input: &self.input,
            read_only: self.definition().read_only,
        }
    }
}

pub(crate) enum InvocationReview {
    Ready(ReviewedInvocation),
    Pending(PreparedInvocation),
}

impl InvocationReview {
    pub(crate) fn without_approval(self) -> Result<ReviewedInvocation> {
        match self {
            Self::Ready(reviewed) => Ok(reviewed),
            Self::Pending(_) => Err(InvocationError::ApprovalRequired),
        }
    }

    pub(crate) fn approved(self) -> ReviewedInvocation {
        match self {
            Self::Ready(reviewed) => reviewed,
            Self::Pending(prepared) => ReviewedInvocation::new(prepared),
        }
    }
}

impl AppRuntime {
    pub(crate) fn isolated_runner(&self) -> Runner {
        self.runner.clone()
    }

    pub fn open(path: &Path, apps: AppStore, accounts: Arc<Accounts>) -> Result<Self> {
        Self::with_client(path, apps, accounts, PublicHttp::new()?)
    }

    pub(crate) fn with_client(
        path: &Path,
        apps: AppStore,
        accounts: Arc<Accounts>,
        http: PublicHttp,
    ) -> Result<Self> {
        let profile = apps
            .root
            .parent()
            .ok_or(StoreError::Invalid("app profile"))?;
        let runner = Runner::open(path, profile)?;
        Ok(Self {
            apps,
            accounts,
            runner,
            catalog_build: Arc::default(),
            http,
            activity: None,
            jobs: None,
            #[cfg(test)]
            child_start_requested: Arc::default(),
            stopping: tokio::sync::watch::channel(false).0,
        })
    }

    #[cfg(test)]
    pub(crate) fn with_fixture_http(mut self, http: PublicHttp) -> Self {
        self.http = http;
        self
    }

    pub(crate) fn with_activity(mut self, activity: Activity) -> Self {
        self.activity = Some(activity);
        self
    }

    fn require_deploy_access(
        &self,
        app: &str,
        actor: &Principal,
        token: Option<&DeployToken>,
    ) -> Result<()> {
        let authorized = match token {
            Some(token) => self
                .accounts
                .authorize_deploy_token(app, token, now_millis())?
                .is_some_and(|owner| owner.subject() == actor.subject()),
            None => self.accounts.can_edit(app, actor)?,
        };
        authorized.then_some(()).ok_or(InvocationError::Forbidden)
    }

    pub(crate) async fn stage_deployment(
        &self,
        app: &str,
        input: DeploymentInput,
        actor: &Principal,
        deploy_token: Option<&DeployToken>,
    ) -> Result<(Version, super::deployment::DeploymentBase)> {
        let runtime = self.clone();
        let app = app.to_owned();
        let actor = actor.clone();
        let deploy_token = deploy_token.cloned();
        let prepare = {
            let runtime = runtime.clone();
            let app = app.clone();
            let actor = actor.clone();
            let deploy_token = deploy_token.clone();
            move || -> Result<_> {
                runtime.require_deploy_access(&app, &actor, deploy_token.as_ref())?;
                let mut base = runtime.apps.deployment_base(&app)?;
                let (source, revision, commit, release) = match input {
                    DeploymentInput::Staged(revision) => {
                        base.staged = true;
                        if base.source.as_deref() != Some(&revision) {
                            return Err(StoreError::StaleSource.into());
                        }
                        (runtime.apps.source(&app, &revision)?, revision, None, None)
                    }
                    DeploymentInput::Checkout { commit, files } => {
                        let revision = super::source_digest(&files, Some(&commit))?;
                        (files, revision, Some(commit), None)
                    }
                    DeploymentInput::Catalog {
                        files,
                        release,
                        reviewed,
                        active,
                    } => {
                        if base.active.as_deref() != Some(&active) {
                            return Err(StoreError::StaleVersion.into());
                        }
                        let current = runtime.apps.get(&app)?;
                        if current.active.as_ref().map(|v| &v.source_revision)
                            != base.source.as_ref()
                        {
                            return Err(StoreError::StaleSource.into());
                        }
                        let revision = super::source_digest(&files, None)?;
                        (files, revision, None, Some((release, reviewed)))
                    }
                };
                Ok((base, source, revision, commit, release))
            }
        };
        let (base, source, revision, commit, release) = tokio::task::spawn_blocking(prepare)
            .await
            .map_err(|_| StoreError::Invalid("deployment task"))??;
        let build = Build::compile(&self.runner, &source, revision).await?;
        if let Some((release, reviewed)) = &release
            && &build.catalog_review(&app, Some(release))? != reviewed
        {
            return Err(StoreError::StaleVersion.into());
        }
        tokio::task::spawn_blocking(move || {
            let editor = super::Editor {
                accounts: &runtime.accounts,
                actor: &actor,
                publication: deploy_token
                    .as_ref()
                    .map(crate::access::Publication::Deploy),
            };
            let version = runtime.apps.persist_build(
                &app,
                &build,
                Some(super::DeploymentSource {
                    files: &source,
                    commit: commit.as_deref(),
                }),
                release.as_ref().map(|(r, _)| r),
                Some(editor),
            )?;
            Ok((version, base))
        })
        .await
        .map_err(|_| StoreError::Invalid("deployment task"))?
    }

    pub(crate) async fn catalog_build(&self, source: &[super::SourceFile]) -> Result<Build> {
        let revision = super::source_digest(source, None)?;
        if let Ok(cache) = self.catalog_build.lock()
            && let Some(build) = cache.as_ref()
            && build.source_revision == revision
        {
            return Ok(build.clone());
        }
        let build = Build::compile(&self.runner, source, revision).await?;
        if build.artifact.len() <= 2 * 1024 * 1024
            && let Ok(mut cache) = self.catalog_build.lock()
        {
            *cache = Some(build.clone());
        }
        Ok(build)
    }

    pub(crate) async fn build_new_source(&self, source: &[super::SourceFile]) -> Result<Build> {
        let revision = super::source_digest(source, None)?;
        Build::compile(&self.runner, source, revision).await
    }

    #[cfg(test)]
    pub(crate) async fn deploy_new(
        &self,
        app: &str,
        revision: &str,
        actor: &Principal,
    ) -> Result<Version> {
        let (version, base) = self
            .stage_deployment(app, DeploymentInput::Staged(revision.into()), actor, None)
            .await?;
        let runtime = self.clone();
        let app = app.to_owned();
        let actor = actor.clone();
        tokio::task::spawn_blocking(move || {
            let editor = super::Editor {
                accounts: &runtime.accounts,
                actor: &actor,
                publication: None,
            };
            runtime
                .apps
                .activate_new(&app, &version.digest, base, Some(editor))
                .map_err(Into::into)
        })
        .await
        .map_err(|_| StoreError::Invalid("deployment task"))?
    }

    #[cfg(test)]
    async fn deploy(&self, app: &str, revision: &str, actor: &Principal) -> Result<Version> {
        let (version, _) = self
            .stage_deployment(app, DeploymentInput::Staged(revision.into()), actor, None)
            .await?;
        self.apps.activate(app, &version.digest).map_err(Into::into)
    }

    pub fn manifest(&self, app: &str) -> Result<Value> {
        self.active_manifest(app).map(|(_, manifest)| manifest)
    }

    pub(crate) fn active_manifest(&self, app: &str) -> Result<(String, Value)> {
        self.apps
            .active_manifest(app)?
            .ok_or(InvocationError::Undeployed)
    }

    fn workerd_build(&self, app: &str, version: &str) -> Result<WorkerdBuild> {
        Ok(WorkerdBuild::restore(
            self.apps.verified_build(app, version)?,
        )?)
    }

    pub(crate) fn require_agent_tool_at(
        &self,
        actor: &AuthorizedAgent,
        app: &str,
        tool: &str,
        version: &str,
    ) -> Result<()> {
        self.accounts.check_agent_tool(actor, app, tool, None)?;
        let build = self.apps.build(app, version)?;
        let tool = manifest::tool(&build.manifest, tool).ok_or(InvocationError::Forbidden)?;
        Ok(self
            .accounts
            .check_agent_tool(actor, app, tool.name, Some(tool.read_only()))?)
    }

    pub async fn invoke(
        &self,
        app: &str,
        tool: &str,
        input: Value,
        caller: InvokeAs,
    ) -> Result<Value> {
        self.invoke_at(app, tool, input, caller, None).await
    }

    pub(crate) async fn invoke_at(
        &self,
        app: &str,
        tool: &str,
        input: Value,
        caller: InvokeAs,
        version: Option<String>,
    ) -> Result<Value> {
        let prepared = self
            .prepare_invocation(app, tool, input, caller, version)
            .await?;
        let reviewed = self.review_invocation(prepared).await?.without_approval()?;
        self.invoke_prepared(reviewed).await
    }

    pub(crate) async fn prepare_invocation(
        &self,
        app: &str,
        tool: &str,
        input: Value,
        caller: InvokeAs,
        version: Option<String>,
    ) -> Result<PreparedInvocation> {
        if matches!(
            caller,
            InvokeAs::Background
                | InvokeAs::ScheduledUser(..)
                | InvokeAs::ScheduledAgent(_)
                | InvokeAs::ScheduledWorkflow { .. }
        ) {
            return Err(InvocationError::Forbidden);
        }
        let runtime = self.clone();
        let app = app.to_owned();
        let tool = tool.to_owned();
        tokio::task::spawn_blocking(move || {
            runtime.prepare(app, tool, input, caller, None, version.as_deref())
        })
        .await
        .map_err(|_| StoreError::Invalid("invocation task"))?
    }

    pub(crate) async fn plan_run(
        &self,
        call: PreparedInvocation,
        due_at: i64,
        run_as: RunMode,
        require_review: bool,
    ) -> Result<(crate::jobs::Schedule, bool)> {
        let review = self.review_policy(&call).await? || require_review;
        let target = crate::jobs::Schedule {
            tool: call.definition().name.clone(),
            effect: effect(
                call.build.manifest(),
                call.definition(),
                run_as != RunMode::App,
            ),
            app_id: call.app,
            version: call.version,
            input: call.input,
            due_at,
        };
        Ok((target, review))
    }

    async fn review_policy(&self, prepared: &PreparedInvocation) -> Result<bool> {
        requires_approval(
            &self.runner,
            &prepared.build,
            prepared.definition(),
            &prepared.input,
        )
        .await
    }

    pub(crate) async fn review_invocation(
        &self,
        prepared: PreparedInvocation,
    ) -> Result<InvocationReview> {
        Ok(if self.review_policy(&prepared).await? {
            InvocationReview::Pending(prepared)
        } else {
            InvocationReview::Ready(ReviewedInvocation::new(prepared))
        })
    }

    pub(crate) fn pin_job_target<T>(
        &self,
        app: String,
        version: String,
        enqueue: impl FnOnce() -> T,
    ) -> Result<T> {
        self.apps
            .pin_versions([(app, version)], enqueue)
            .map_err(Into::into)
    }

    pub(crate) fn try_pin_recurring(
        &self,
        app: &str,
        version: &str,
    ) -> super::Result<impl Sized + use<>> {
        let db = self.apps.connect(app, false, std::time::Duration::ZERO)?;
        db.execute_batch("BEGIN IMMEDIATE")?;
        AppStore::require_active_manifest(&db, version)?;
        Ok(db)
    }

    pub fn scheduled_effect(&self, app: &str, version: &str, tool: &str) -> Result<Effect> {
        self.scheduled_effect_for(app, version, tool, RunMode::App)
    }

    pub fn scheduled_effect_for(
        &self,
        app: &str,
        version: &str,
        tool: &str,
        run_as: RunMode,
    ) -> Result<Effect> {
        let (active, manifest) = self
            .apps
            .active_manifest::<Manifest>(app)?
            .ok_or(InvocationError::Undeployed)?;
        if active != version {
            return Err(StoreError::StaleVersion.into());
        }
        let tool = manifest
            .tools
            .iter()
            .find(|t| t.name == tool)
            .ok_or(InvocationError::Forbidden)?;
        Ok(effect(&manifest, tool, run_as != RunMode::App))
    }

    pub(crate) fn validate_workflow_input(
        &self,
        app: &str,
        version: &str,
        tool: &str,
        input: &Value,
    ) -> Result<()> {
        let manifest: Manifest = self.apps.manifest_at(app, version)?;
        let target = manifest
            .tools
            .iter()
            .find(|t| t.name == tool)
            .ok_or(InvocationError::Forbidden)?;
        validate_tool_input(&target.input, input)
    }

    pub(crate) async fn admit_job(
        &self,
        prepared: PreparedInvocation,
        approved: bool,
    ) -> Result<ReviewedInvocation> {
        let review = self.review_invocation(prepared).await?;
        let mut reviewed = if approved {
            review.approved()
        } else {
            review.without_approval()?
        };
        reviewed.admission = Some(self.runner.admit().await?);
        Ok(reviewed)
    }

    pub(crate) async fn job_receipt(&self, job: &Job, key: String) -> Result<Option<ToolOutput>> {
        let app = job.summary.app_id.clone();
        let version = job.summary.version.clone();
        let store = self.apps.clone();
        Ok(tokio::task::spawn_blocking(move || {
            InvocationTransaction::receipt(&store, &app, &version, &key)
        })
        .await
        .map_err(|_| StoreError::Invalid("job receipt"))??)
    }

    pub(crate) fn release_receipt(&self, job: &JobSummary, key: &str) {
        let deleted = self
            .apps
            .connect(&job.app_id, false, std::time::Duration::ZERO)
            .and_then(|db| {
                db.execute(
                    "DELETE FROM __runtap_job_receipts WHERE job=?1 AND version=?2",
                    [key, &job.version],
                )
                .map_err(Into::into)
            });
        if let Err(error) = deleted
            && !error.busy()
        {
            eprintln!("runtap: could not reclaim committed job receipt");
        }
    }

    pub(crate) fn prepare_job(&self, job: &Job) -> Result<PreparedInvocation> {
        let summary = &job.summary;
        let caller = self.scheduled_caller(job)?;
        let mut prepared = self.prepare(
            summary.app_id.clone(),
            summary.tool.clone(),
            job.input.clone(),
            caller,
            Some(summary),
            Some(&summary.version),
        )?;
        if prepared.definition().static_approval() && !job.approved() {
            return Err(InvocationError::ApprovalRequired);
        }
        if let Some(bindings) = job
            .approval_bindings
            .as_ref()
            .or(job.selected_accounts.as_ref())
        {
            let mut slots = review_slots(
                prepared.build.manifest(),
                &prepared.caller,
                Some(prepared.definition()),
            );
            if job.approval_bindings.is_none() {
                slots.retain(|slot| slot.scope == SlotScope::Personal);
            }
            match self.accounts.approved_links_current(
                &summary.app_id,
                prepared.caller.account_caller(),
                &slots,
                bindings,
            ) {
                Ok(true) => {}
                Ok(false) if job.approval_bindings.is_some() => {
                    return Err(InvocationError::ApprovalRequired);
                }
                Ok(false) | Err(AccountError::StaleApproval) => {
                    return Err(InvocationError::Forbidden);
                }
                Err(error) => return Err(error.into()),
            }
        }
        prepared.approved_bindings = job.approval_bindings.clone();
        prepared.sources = job.sources.clone();
        Ok(prepared)
    }

    fn scheduled_caller(&self, job: &Job) -> Result<InvokeAs> {
        let summary = &job.summary;
        Ok(match &job.identity {
            RunIdentity::App => InvokeAs::Background,
            RunIdentity::Personal { subject } => InvokeAs::ScheduledUser(
                Principal::new(subject.clone()),
                job.selected_accounts.clone().map(Arc::new),
            ),
            RunIdentity::Workflow {
                subject,
                personal,
                apps,
                selected_by_app,
            } => InvokeAs::ScheduledWorkflow {
                actor: Principal::new(subject.clone()),
                personal: *personal,
                apps: Arc::from(apps.clone()),
                selected_by_app: Arc::new(selected_by_app.clone()),
                selected_accounts: job.selected_accounts.clone().map(Arc::new),
            },
            RunIdentity::Agent { subject, grant } => {
                InvokeAs::ScheduledAgent(self.accounts.resume_agent(
                    &Principal::new(subject.clone()),
                    grant,
                    &summary.app_id,
                    &summary.tool,
                )?)
            }
        })
    }

    pub(crate) fn with_job_account_review<T>(
        &self,
        job: &Job,
        approver: &Principal,
        manifest: &Manifest,
        workflow: Option<&crate::jobs::authored::WorkflowAccess>,
        review: impl FnOnce(&[Slot<'_>], Vec<Vec<ReviewLink>>, &[String]) -> T,
    ) -> Result<T> {
        let summary = &job.summary;
        let caller = match workflow {
            Some(access) => self.authored_caller(job, manifest, access)?.caller,
            None => self.scheduled_caller(job)?,
        };
        let tool = manifest
            .tools
            .iter()
            .find(|tool| tool.name == summary.tool)
            .ok_or(InvocationError::Forbidden)?;
        caller.confirm(
            &self.accounts,
            &summary.app_id,
            &summary.tool,
            Some(tool.read_only),
        )?;
        let slots = review_slots(manifest, &caller, Some(tool));
        Ok(self.accounts.with_review_links(
            &summary.app_id,
            approver,
            caller.account_caller(),
            &slots,
            |links| review(&slots, links, tool.origins(manifest)),
        )?)
    }

    fn prepare(
        &self,
        app: String,
        tool: String,
        input: Value,
        caller: InvokeAs,
        scheduled: Option<&JobSummary>,
        expected_version: Option<&str>,
    ) -> Result<PreparedInvocation> {
        caller.confirm(&self.accounts, &app, &tool, None)?;
        let (version, build) = self
            .apps
            .active_build(&app, expected_version)?
            .ok_or(InvocationError::Undeployed)?;
        if let InvokeAs::Agent(agent) = &caller {
            self.accounts
                .check_workspace_version(agent, &app, &version)?;
        }
        let build = Arc::new(WorkerdBuild::restore(build)?);
        let manifest = build.manifest();
        let tool_index = manifest
            .tools
            .iter()
            .position(|definition| definition.name == tool)
            .ok_or(InvocationError::Forbidden)?;
        let tool_definition = &manifest.tools[tool_index];
        if scheduled.is_some_and(|job| {
            job.effect != effect(manifest, tool_definition, caller.principal().is_some())
        }) {
            return Err(StoreError::StaleVersion.into());
        }
        caller.confirm(&self.accounts, &app, &tool, Some(tool_definition.read_only))?;
        validate_tool_input(&tool_definition.input, &input)?;
        if let InvokeAs::Agent(agent) = &caller {
            let choice = agent.selected_account(&app);
            if let Some(slot) = super::manifest::personal_slot(&manifest.accounts, tool_definition)
            {
                let allowed =
                    self.accounts
                        .authorized_accounts(&app, AccountCaller::Agent(agent), &slot)?;
                if allowed.len() > 1 {
                    return Err(AccountError::ChooseAccount.into());
                }
                if choice.is_some() && allowed.is_empty() {
                    return Err(AccountError::OutsideConnection.into());
                }
            } else if choice.is_some() {
                return Err(AccountError::OutsideConnection.into());
            }
        }
        Ok(PreparedInvocation {
            sources: ResultSources::new(),
            app,
            version,
            tool_index,
            input,
            caller,
            build,
            receipt_key: scheduled
                .filter(|job| job.effect == Effect::Local)
                .map(|job| job.id.clone()),
            job_id: scheduled.map(|job| job.id.clone()),
            approved_bindings: None,
            workflow: None,
            forms: None,
        })
    }

    pub(crate) async fn invoke_prepared(&self, reviewed: ReviewedInvocation) -> Result<Value> {
        Ok(self.invoke_with_sources(reviewed).await?.value)
    }

    pub(crate) async fn invoke_with_sources(
        &self,
        reviewed: ReviewedInvocation,
    ) -> Result<ToolOutput> {
        let invocation = &reviewed.invocation;
        if let Some(lease) = &invocation.workflow {
            let tool = invocation.definition();
            invocation.caller.confirm(
                &self.accounts,
                &invocation.app,
                &tool.name,
                Some(tool.read_only),
            )?;
            lease.dispatch_tool(self, &invocation.caller)?;
        }
        let source = match invocation.caller {
            InvokeAs::User(_) => "user",
            InvokeAs::Agent(_) => "mcp",
            InvokeAs::Background
            | InvokeAs::ScheduledUser(..)
            | InvokeAs::ScheduledAgent(_)
            | InvokeAs::ScheduledWorkflow { .. } => "job",
        };
        let span = self.activity.as_ref().map(|activity| {
            activity.start(
                &invocation.app,
                &invocation.definition().name,
                source,
                &invocation.version,
                invocation.caller.principal().map(Principal::subject),
                invocation.job_id.as_deref(),
            )
        });
        let recorder = span.as_ref().map(crate::activity::Span::recorder);
        let result = self.execute(reviewed, recorder).await;
        if let Some(span) = span {
            span.finish(result.is_ok()).await;
        }
        result
    }

    async fn execute(
        &self,
        ReviewedInvocation {
            invocation,
            admission,
            deadline,
        }: ReviewedInvocation,
        trace: Option<TraceRecorder>,
    ) -> Result<ToolOutput> {
        let PreparedInvocation {
            sources,
            app,
            version,
            tool_index,
            input,
            caller,
            build,
            receipt_key,
            job_id,
            approved_bindings,
            workflow,
            forms,
        } = invocation;
        let admitted_workflow = workflow.is_some() && admission.is_some();
        let external_job = job_id.is_some() && receipt_key.is_none() && workflow.is_none();
        let manifest = build.manifest();
        let tool = &manifest.tools[tool_index];
        let form_input = forms.map(FormInput::new);
        let input_clock = form_input.as_ref().map(|input| input.clock.clone());
        let transaction =
            (workflow.is_some() || receipt_key.is_some() || !manifest.events.is_empty())
                .then(OnceCell::new);
        let transaction_mode = if workflow.is_some() {
            Mode::Workflow {
                receipt: receipt_key,
                migrations: manifest.migrations.len(),
            }
        } else if transaction.is_some() && receipt_key.is_none() && tool.read_only {
            Mode::Snapshot
        } else {
            Mode::Active(receipt_key)
        };
        let context = Arc::new(ApplicationContext {
            events: Mutex::new(PendingEvents {
                accounts: sources,
                ..Default::default()
            }),
            transaction,
            transaction_mode,
            approved_bindings,
            authority: workflow.map_or(ExecutionAuthority::Active, ExecutionAuthority::Workflow),
            trace,
            input: form_input,
            ..ApplicationContext::new(
                self,
                app.clone(),
                version,
                tool.name.clone(),
                tool.read_only,
                manifest.clone(),
                caller.clone(),
            )
        });
        let run = async {
            let sandbox = match admission {
                Some(sandbox) => sandbox,
                None => self.runner.admit().await?,
            };
            if !admitted_workflow {
                context.confirm()?;
            }
            let reply = sandbox
                .execute(
                    &build,
                    if matches!(context.authority, ExecutionAuthority::Workflow(_)) {
                        Invocation::WorkflowTool(tool_index, input)
                    } else {
                        Invocation::Tool(tool_index, input)
                    },
                    Some((caller.runner_caller(&app), context.clone())),
                    input_clock,
                )
                .await;
            let failure = context.failure.lock().ok().and_then(|mut slot| slot.take());
            match failure {
                Some(error @ InvocationError::Store(StoreError::IncompatibleMigrations)) => {
                    Err(error)
                }
                _ => reply.map_err(|error| invocation_failure(error, failure)),
            }
        };
        let result = match deadline {
            Some(at) => tokio::time::timeout_at(at, run)
                .await
                .unwrap_or(Err(RunnerError::Deadline.into())),
            None => run.await,
        };
        let outcome = match result {
            Ok(value)
                if context.transaction.is_some()
                    || context.caller.carries_result()
                    || matches!(context.authority, ExecutionAuthority::Workflow(_)) =>
            {
                context.clone().commit(value).await
            }
            Ok(value) => context.confirm().map(|()| value.into()),
            Err(error) => Err(error),
        };
        if external_job && outcome.is_err() && context.possible_writes.load(Ordering::Acquire) > 0 {
            return Err(InvocationError::Uncertain);
        }
        outcome
    }
}

pub(crate) fn effect(manifest: &Manifest, tool: &ToolDefinition, personal: bool) -> Effect {
    let has_account = manifest.accounts.iter().any(|(name, slot)| {
        tool.permits_account(name) && (personal || slot.scope == AccountScope::App)
    });
    if !has_account && tool.origins(manifest).is_empty() && !tool.can_change_workflows(manifest) {
        Effect::Local
    } else {
        Effect::External
    }
}

impl Build {
    pub(super) async fn compile(
        runner: &Runner,
        source: &[super::SourceFile],
        revision: String,
    ) -> Result<Build> {
        let build = runner.build(source).await?;
        tokio::task::spawn_blocking(move || {
            validate_manifest_input_schemas(&build.manifest)?;
            Ok(Build {
                source_revision: revision,
                runtime: WORKERD.to_owned(),
                artifact: build.artifact,
                manifest: serde_json::to_value(&build.manifest)
                    .map_err(|_| RunnerError::Protocol)?,
            })
        })
        .await
        .map_err(|_| StoreError::Invalid("deployment task"))?
    }
}

async fn requires_approval(
    runner: &Runner,
    build: &WorkerdBuild,
    tool: &ToolDefinition,
    input: &Value,
) -> Result<bool> {
    if tool.approval_policy.is_none() {
        return Ok(tool.approval == Some(true));
    }
    match runner.check_approval(build, &tool.name, input).await? {
        ApprovalDecision::Approved => Ok(false),
        ApprovalDecision::Denied => Err(InvocationError::ApprovalDenied),
        ApprovalDecision::UserApproval => Ok(true),
    }
}

pub fn validate_manifest_input_schemas(manifest: &Manifest) -> crate::runner::Result<()> {
    for tool in &manifest.tools {
        jsonschema::options()
            .offline()
            .build(&tool.input)
            .map_err(|_| RunnerError::Invalid("tool input schema"))?;
    }
    Ok(())
}

pub struct OfflineApp {
    runner: Runner,
    build: WorkerdBuild,
    storage: Arc<OfflineSql>,
}

struct OfflineSql {
    db: Arc<tokio::sync::Mutex<tempfile::NamedTempFile>>,
    files: Arc<tempfile::TempDir>,
}

fn offline_connection(file: &tempfile::NamedTempFile) -> super::Result<rusqlite::Connection> {
    let db = super::app_connection(crate::sqlite::connect(file.path(), false)?)?;
    db.execute_batch("PRAGMA max_page_count=2048;")?;
    Ok(db)
}

impl OfflineApp {
    pub async fn check(runner: Runner, files: &[super::SourceFile]) -> Result<Self> {
        let revision = super::source_digest(files, None)?;
        let build = Build::compile(&runner, files, revision).await?;
        Self::new(runner, build, files)
    }

    pub(crate) fn new(runner: Runner, build: Build, files: &[super::SourceFile]) -> Result<Self> {
        let create = || -> super::Result<_> {
            let file = tempfile::NamedTempFile::new_in(std::env::temp_dir().canonicalize()?)?;
            let mut db = offline_connection(&file)?;
            db.execute_batch(super::SCHEMA)?;
            db.execute("INSERT INTO __runtap_app(id) VALUES (1)", [])?;
            let gate = super::sql::Gate::install(&mut db)?;
            let tx = db.transaction()?;
            super::insert_source(&tx, &build.source_revision, files, None)?;
            let version = build.insert(&tx, &build.validated_manifest()?, None)?;
            super::stage_activation(&tx, &gate, &version.digest)?;
            let verified = super::read_verified_build(&tx, &version.digest)?;
            tx.commit()?;
            let files_dir = tempfile::tempdir_in(std::env::temp_dir().canonicalize()?)?;
            Ok((
                verified,
                OfflineSql {
                    db: Arc::new(tokio::sync::Mutex::new(file)),
                    files: Arc::new(files_dir),
                },
            ))
        };
        let (verified, sql) = create()?;
        Ok(Self {
            runner,
            build: WorkerdBuild::restore(verified)?,
            storage: Arc::new(sql),
        })
    }

    pub fn manifest(&self) -> &Manifest {
        self.build.manifest()
    }

    pub async fn call(&self, name: &str, input: Value) -> Result<Value> {
        let (index, tool) = self
            .build
            .manifest()
            .tools
            .iter()
            .enumerate()
            .find(|(_, tool)| tool.name == name)
            .ok_or(RunnerError::Invalid("tool name"))?;
        validate_tool_input(&tool.input, &input)?;
        if requires_approval(&self.runner, &self.build, tool, &input).await? {
            return Err(InvocationError::ApprovalRequired);
        }
        let caller = Caller::User { id: "test".into() };
        Ok(self
            .runner
            .admit()
            .await?
            .execute(
                &self.build,
                Invocation::Tool(index, input),
                Some((caller, self.storage.clone())),
                None,
            )
            .await?)
    }
}

impl Capabilities for OfflineSql {
    fn call(&self, request: CapabilityRequest) -> CapabilityResult<'_> {
        let storage = self.db.clone();
        let files_dir = self.files.clone();
        Box::pin(async move {
            let file = storage.lock_owned().await;
            let mut query_task = tokio::task::JoinSet::new();
            query_task.spawn_blocking(move || -> super::Result<Value> {
                let mut db = offline_connection(&file)?;
                match request {
                    CapabilityRequest::SqlExecute { statement, params } => {
                        let gate = super::sql::Gate::install(&mut db)?;
                        let tx = db.transaction()?;
                        let output = gate.restricted(&tx, super::sql::Access::Data, |db| {
                            query::execute(AppData::new(db, Some(&gate)), &statement, &params)
                        })?;
                        tx.commit()?;
                        Ok(output)
                    }
                    CapabilityRequest::SqlQuery { statement, params } => {
                        let gate = super::sql::Gate::install(&mut db)?;
                        let tx = db.transaction()?;
                        let output = gate.restricted(&tx, super::sql::Access::Data, |db| {
                            query::query(AppData::new(db, Some(&gate)), &statement, &params)
                        })?;
                        tx.commit()?;
                        Ok(output)
                    }
                    CapabilityRequest::SqlTransaction { operations } => {
                        let gate = super::sql::Gate::install(&mut db)?;
                        let tx = db.transaction()?;
                        let output = gate.restricted(&tx, super::sql::Access::Data, |db| {
                            query::transaction(AppData::new(db, Some(&gate)), &operations)
                                .map(Value::Array)
                        })?;
                        tx.commit()?;
                        Ok(output)
                    }
                    CapabilityRequest::FilePut {
                        path,
                        base64,
                        content_type,
                    } => {
                        let bytes = STANDARD
                            .decode(base64.as_bytes())
                            .map_err(|_| StoreError::Invalid("file base64"))?;
                        let meta = files::put(
                            &mut db,
                            files_dir.path(),
                            &path,
                            &bytes,
                            content_type.as_deref(),
                        )?;
                        Ok(serde_json::to_value(meta)?)
                    }
                    CapabilityRequest::FileGet { path } => {
                        match files::get(&db, files_dir.path(), &path)? {
                            Some(record) => Ok(json!({
                                "path": record.meta.path,
                                "sha256": record.meta.sha256,
                                "contentType": record.meta.content_type,
                                "size": record.meta.size,
                                "updatedAt": record.meta.updated_at,
                                "base64": STANDARD.encode(&record.bytes),
                            })),
                            None => Ok(Value::Null),
                        }
                    }
                    CapabilityRequest::FileDelete { path } => {
                        let deleted = files::delete(&mut db, files_dir.path(), &path)?;
                        Ok(json!({ "deleted": deleted }))
                    }
                    CapabilityRequest::FileList { prefix } => {
                        let items = files::list(&db, prefix.as_deref())?;
                        Ok(serde_json::to_value(items)?)
                    }
                    CapabilityRequest::CacheGet { scope, key } => {
                        if scope != "app" {
                            return Err(StoreError::Invalid("cache scope"));
                        }
                        Ok(cache::get(&db, &scope, &key)?
                            .map_or(Value::Null, |entry| entry.to_json()))
                    }
                    CapabilityRequest::CacheSet {
                        scope,
                        key,
                        value,
                        fresh_ms,
                        stale_ms,
                    } => {
                        if scope != "app" {
                            return Err(StoreError::Invalid("cache scope"));
                        }
                        cache::set(&mut db, &scope, &key, &value, fresh_ms, stale_ms)?;
                        Ok(Value::Null)
                    }
                    CapabilityRequest::CacheDelete { scope, key } => {
                        if scope != "app" {
                            return Err(StoreError::Invalid("cache scope"));
                        }
                        let deleted = cache::delete(&mut db, &scope, &key)?;
                        Ok(json!({ "deleted": deleted }))
                    }
                    _ => Err(StoreError::Invalid("offline capability")),
                }
            });
            query_task
                .join_next()
                .await
                .ok_or(RunnerError::CapabilityRefused)?
                .map_err(|_| RunnerError::CapabilityRefused)?
                .map_err(|_| RunnerError::CapabilityRefused)
        })
    }
}

fn validate_tool_input(schema: &Value, input: &Value) -> Result<()> {
    check_input_numbers(input).map_err(|_| InvocationError::Input)?;
    validate_schema(schema, input)
}

pub(crate) fn check_input_numbers(input: &Value) -> std::result::Result<(), &'static str> {
    exact_numbers(input).then_some(()).ok_or("Use strings for large identifiers. Tool numbers must be within the JavaScript safe integer range.")
}

fn exact_numbers(input: &Value) -> bool {
    match input {
        Value::Number(number) => number
            .as_f64()
            .is_some_and(|n| n.abs() <= query::MAX_SAFE_INTEGER as f64),
        Value::Object(fields) => fields.values().all(exact_numbers),
        Value::Array(values) => values.iter().all(exact_numbers),
        _ => true,
    }
}

pub(crate) fn validate_schema(schema: &Value, value: &Value) -> Result<()> {
    jsonschema::options()
        .offline()
        .build(schema)
        .is_ok_and(|schema| schema.is_valid(value))
        .then_some(())
        .ok_or(InvocationError::Input)
}

#[derive(serde::Serialize)]
pub(crate) struct ApprovalAccount {
    slot: String,
    origin: String,
    scope: &'static str,
    label: Option<String>,
    hint: Option<String>,
}

pub(crate) fn review_accounts(
    manifest: &Manifest,
    slots: &[Slot<'_>],
    links: Vec<Vec<ReviewLink>>,
) -> Result<(Vec<ApprovalAccount>, ApprovalBindings)> {
    if slots.len() != links.len() {
        return Err(InvocationError::Forbidden);
    }
    let mut bindings = ApprovalBindings::new();
    let mut accounts = Vec::new();
    for (slot, links) in slots.iter().zip(links) {
        let origin = &manifest
            .accounts
            .get(slot.name)
            .ok_or(InvocationError::Forbidden)?
            .origin;
        let scope = if slot.scope == SlotScope::Personal {
            "personal"
        } else {
            "app"
        };
        let record = |label, hint| ApprovalAccount {
            slot: slot.name.into(),
            origin: origin.clone(),
            scope,
            label,
            hint,
        };
        if links.is_empty() {
            accounts.push(record(None, None));
        }
        for link in links {
            bindings.insert(slot.binding_key(&link.account), link.approval_key);
            accounts.push(record(
                Some(link.label),
                Some(link.account.chars().take(8).collect()),
            ));
        }
    }
    Ok((accounts, bindings))
}

fn review_slots<'a>(
    manifest: &'a Manifest,
    caller: &InvokeAs,
    tool: Option<&ToolDefinition>,
) -> Vec<Slot<'a>> {
    manifest
        .accounts
        .iter()
        .filter(|(name, _)| tool.is_none_or(|t| t.permits_account(name)))
        .map(|(name, account)| Slot::for_account(name, account))
        .filter(|slot| caller.principal().is_some() || slot.scope == SlotScope::App)
        .collect()
}

fn binding_slot(key: &str) -> &str {
    key.split_once('/').map_or(key, |(slot, _)| slot)
}

fn bind_sources(
    sources: &mut ResultSources,
    app: &str,
    manifest: &Manifest,
    bindings: &ApprovalBindings,
) -> Result<()> {
    for (key, account) in bindings {
        let slot = binding_slot(key);
        let declaration = manifest
            .accounts
            .get(slot)
            .ok_or(InvocationError::Forbidden)?;
        sources
            .entry(app.into())
            .or_default()
            .insert(SourceAccount {
                slot: slot.into(),
                account: account.clone(),
                personal: declaration.scope == AccountScope::Personal,
            });
    }
    Ok(())
}

struct ApplicationContext {
    runtime: AppRuntime,
    app: String,
    version: String,
    tool: String,
    read_only: bool,
    manifest: Arc<Manifest>,
    caller: InvokeAs,
    transaction: Option<OnceCell<Arc<InvocationTransaction>>>,
    transaction_mode: Mode,
    approved_bindings: Option<ApprovalBindings>,
    failure: Mutex<Option<InvocationError>>,
    possible_writes: AtomicUsize,
    events: Mutex<PendingEvents>,
    trace: Option<TraceRecorder>,
    authority: ExecutionAuthority,
    input: Option<FormInput>,
}

enum ExecutionAuthority {
    Active,
    Workflow(authored::WorkflowLease),
    ManagedWebhook(Box<managed_hook::HookLease>),
}

impl ExecutionAuthority {
    fn allows_header(&self, name: &str, value: &str) -> bool {
        match self {
            Self::Active => false,
            Self::Workflow(lease) => lease.allows_header(name, value),
            Self::ManagedWebhook(lease) => lease.allows_header(name, value),
        }
    }
}

struct FormInput {
    delivery: Arc<dyn FormDelivery>,
    clock: FormClock,
    remaining: tokio::sync::Mutex<u8>,
}

impl FormInput {
    fn new(delivery: Arc<dyn FormDelivery>) -> Self {
        Self {
            delivery,
            clock: FormClock::default(),
            remaining: tokio::sync::Mutex::new(4),
        }
    }
}

struct SqlLease(Arc<AtomicBool>);

impl Drop for SqlLease {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

impl ApplicationContext {
    fn new(
        runtime: &AppRuntime,
        app: String,
        version: String,
        tool: String,
        read_only: bool,
        manifest: Arc<Manifest>,
        caller: InvokeAs,
    ) -> Self {
        Self {
            runtime: runtime.clone(),
            app,
            version,
            tool,
            read_only,
            manifest,
            caller,
            transaction: None,
            transaction_mode: Mode::Active(None),
            approved_bindings: None,
            failure: Mutex::new(None),
            possible_writes: AtomicUsize::new(0),
            events: Mutex::new(PendingEvents::default()),
            trace: None,
            authority: ExecutionAuthority::Active,
            input: None,
        }
    }

    async fn commit(self: Arc<Self>, value: Value) -> Result<ToolOutput> {
        if let ExecutionAuthority::Workflow(lease) = &self.authority {
            lease.check_output(&value)?;
        }
        let mut events = std::mem::take(
            &mut *self
                .events
                .lock()
                .map_err(|_| StoreError::Invalid("event buffer"))?,
        );
        if !self.transaction_mode.has_receipt()
            && self.transaction.as_ref().is_none_or(|tx| !tx.initialized())
            && events.records.is_empty()
        {
            self.confirm()?;
            return Ok(ToolOutput {
                value,
                sources: events.accounts,
            });
        }
        let transaction = self
            .data_transaction()
            .await?
            .ok_or(StoreError::Invalid("app commit"))?;
        tokio::task::spawn_blocking(move || {
            self.confirm()?;
            if !events.records.is_empty()
                && matches!(self.authority, ExecutionAuthority::ManagedWebhook(_))
            {
                let origin = self
                    .approved_bindings
                    .as_ref()
                    .ok_or(InvocationError::Forbidden)?;
                bind_sources(&mut events.accounts, &self.app, &self.manifest, origin)?;
            }
            let source: EventSource<&str> =
                if matches!(self.authority, ExecutionAuthority::ManagedWebhook(_)) {
                    EventSource::ManagedWebhook(&self.tool)
                } else {
                    EventSource::Tool(&self.tool)
                };
            let output = ToolOutput {
                value,
                sources: events.accounts,
            };
            let occurrences = Occurrences {
                source,
                version: &self.version,
                subject: self.caller.principal().map(Principal::subject),
                accounts: &output.sources,
                events: &events.records,
            };
            if !self.read_only {
                self.possible_writes.fetch_add(1, Ordering::Release);
            }
            transaction.finish(Some(&output), Some(occurrences))?;
            Ok(output)
        })
        .await
        .map_err(|_| StoreError::Invalid("app commit"))?
    }

    fn remember_failure(&self, error: InvocationError) {
        if let Ok(mut failure) = self.failure.lock()
            && (failure.is_none()
                || matches!(
                    error,
                    InvocationError::Store(StoreError::IncompatibleMigrations)
                ))
        {
            *failure = Some(error);
        }
    }

    fn confirm(&self) -> Result<()> {
        self.confirm_phase(InvocationPhase::Running)
    }

    fn confirm_phase(&self, phase: InvocationPhase) -> Result<()> {
        self.caller.confirm(
            &self.runtime.accounts,
            &self.app,
            &self.tool,
            Some(self.read_only),
        )?;
        match &self.authority {
            ExecutionAuthority::Active => {
                Ok(self.runtime.apps.require_active(&self.app, &self.version)?)
            }
            ExecutionAuthority::Workflow(lease) => {
                lease.confirm(&self.runtime, &self.caller, &self.app, phase)
            }
            ExecutionAuthority::ManagedWebhook(lease) => {
                lease.confirm(&self.runtime, &self.caller, &self.manifest)
            }
        }
    }

    async fn perform(&self, request: CapabilityRequest) -> Result<Value> {
        self.confirm()?;
        if let CapabilityRequest::Elicit { form } = request {
            let result = self.request_input(form).await;
            self.confirm()?;
            return Ok(result);
        }
        match &self.authority {
            ExecutionAuthority::Active
                if self.transaction.is_some()
                    && matches!(
                        request,
                        CapabilityRequest::Workflow {
                            action: crate::runner::WorkflowAction::Terminate { .. }
                        }
                    ) =>
            {
                self.data_transaction().await?;
                self.confirm()?;
            }
            ExecutionAuthority::Active => {}
            ExecutionAuthority::Workflow(lease) => lease.check_capability(&request)?,
            ExecutionAuthority::ManagedWebhook(lease) => lease.check(&request)?,
        }
        match request {
            CapabilityRequest::Emit {
                name,
                payload,
                filters,
            } => self.emit(name, payload, filters),
            CapabilityRequest::SqlExecute { statement, params } => {
                if self.transaction.is_none() {
                    self.possible_writes.fetch_add(1, Ordering::Release);
                }
                self.sql(TransactionBehavior::Immediate, move |data| {
                    query::execute(data, &statement, &params)
                })
                .await
            }
            CapabilityRequest::SqlQuery { statement, params } => {
                self.sql(TransactionBehavior::Deferred, move |data| {
                    query::query(data, &statement, &params)
                })
                .await
            }
            CapabilityRequest::SqlTransaction { operations } => {
                let has_writes = operations
                    .iter()
                    .any(|op| matches!(op, query::SqlOp::Execute { .. }));
                if self.read_only && has_writes {
                    return Err(InvocationError::Forbidden);
                }
                if has_writes && self.transaction.is_none() {
                    self.possible_writes.fetch_add(1, Ordering::Release);
                }
                let behavior = if has_writes {
                    TransactionBehavior::Immediate
                } else {
                    TransactionBehavior::Deferred
                };
                self.sql(behavior, move |data| {
                    query::transaction(data, &operations).map(Value::Array)
                })
                .await
            }
            CapabilityRequest::FilePut {
                path,
                base64,
                content_type,
            } => self.file_put(path, base64, content_type).await,
            CapabilityRequest::FileGet { path } => self.file_get(path).await,
            CapabilityRequest::FileDelete { path } => self.file_delete(path).await,
            CapabilityRequest::FileList { prefix } => self.file_list(prefix).await,
            CapabilityRequest::CacheGet { scope, key } => self.cache_get(scope, key).await,
            CapabilityRequest::CacheSet {
                scope,
                key,
                value,
                fresh_ms,
                stale_ms,
            } => self.cache_set(scope, key, value, fresh_ms, stale_ms).await,
            CapabilityRequest::CacheDelete { scope, key } => self.cache_delete(scope, key).await,
            CapabilityRequest::Accounts { .. } | CapabilityRequest::Fetch { .. }
                if self.transaction_mode.has_receipt() =>
            {
                Err(InvocationError::Forbidden)
            }
            CapabilityRequest::Accounts { slot, scope } => {
                let (_, requirement) = self.account_requirement(&slot, scope)?;
                if !requirement.many {
                    return Err(InvocationError::Forbidden);
                }
                let mut ids = self.runtime.accounts.linked_account_ids(
                    &self.app,
                    self.caller.account_caller(),
                    &requirement,
                )?;
                if let Some(bindings) = &self.approved_bindings {
                    ids.retain(|id| bindings.contains_key(&requirement.binding_key(id)));
                }
                self.track_accounts(&requirement, &ids)?;
                Ok(json!(ids))
            }
            CapabilityRequest::Fetch { via, url, init } => self.fetch(via, &url, init).await,
            CapabilityRequest::Workflow { action } => {
                use crate::runner::WorkflowAction;
                if !matches!(
                    action,
                    WorkflowAction::Start { .. } | WorkflowAction::Terminate { .. }
                ) {
                    return self.workflow_control(action).await;
                }
                self.possible_writes.fetch_add(1, Ordering::Release);
                let result = self.workflow_control(action).await;
                if matches!(
                    result,
                    Err(InvocationError::Forbidden
                        | InvocationError::Input
                        | InvocationError::Account(_))
                ) {
                    self.possible_writes.fetch_sub(1, Ordering::Release);
                }
                result
            }
            CapabilityRequest::Elicit { .. } => unreachable!(),
            _ => Err(InvocationError::Forbidden),
        }
    }

    async fn request_input(&self, form: Value) -> Value {
        let Some(input) = &self.input else {
            return FormError::Unavailable.reply();
        };
        let Ok(mut remaining) = input.remaining.try_lock() else {
            return FormError::Unavailable.reply();
        };
        if *remaining == 0 {
            return FormError::Unavailable.reply();
        }
        *remaining -= 1;
        let prompt = match Prompt::parse(form) {
            Ok(prompt) => prompt,
            Err(error) => return error.reply(),
        };
        let Ok(_permit) = AWAITING_FORM.try_acquire() else {
            return FormError::Unavailable.reply();
        };
        let _paused = input.clock.pause();
        let mut stopping = self.runtime.stopping.subscribe();
        tokio::select! {
            biased;
            _ = stopping.wait_for(|stop| *stop) => FormError::Interrupted.reply(),
            _ = tokio::time::sleep(INPUT_TIMEOUT) => FormError::Interrupted.reply(),
            response = input.delivery.ask(prompt.clone()) => match response {
                Ok(answer) => match prompt.check(&answer) {
                    Ok(()) => json!(answer),
                    Err(error) => error.reply(),
                },
                Err(error) => error.reply(),
            },
        }
    }

    fn emit(
        &self,
        name: String,
        payload: Value,
        filters: std::collections::BTreeMap<String, Value>,
    ) -> Result<Value> {
        let encoded = serde_json::to_string(&payload).map_err(StoreError::from)?;
        if encoded.len() > MAX_EVENT_BYTES {
            return Err(StoreError::Invalid("event payload size").into());
        }
        let declared = self
            .manifest
            .events
            .get(&name)
            .ok_or(InvocationError::Forbidden)?;
        if validate_schema(&declared.payload, &payload).is_err() {
            return Err(StoreError::Invalid("event payload schema").into());
        }
        if filters.len() != declared.filters.len()
            || !filters.iter().all(|(name, value)| {
                (value.is_string() || value.is_boolean() || value.is_number())
                    && declared
                        .filters
                        .get(name)
                        .is_some_and(|schema| validate_schema(schema, value).is_ok())
            })
        {
            return Err(StoreError::Invalid("event filters").into());
        }
        let filters = if filters.is_empty() {
            None
        } else {
            let encoded = serde_json::to_string(&filters).map_err(StoreError::from)?;
            if encoded.len() > 4096 {
                return Err(StoreError::Invalid("event filters").into());
            }
            Some(encoded)
        };
        let mut events = self
            .events
            .lock()
            .map_err(|_| StoreError::Invalid("event buffer"))?;
        if events.records.len() >= MAX_EVENTS {
            return Err(StoreError::Invalid("event count").into());
        }
        let shared = declared.visibility == EventVisibility::App
            && self
                .manifest
                .accounts
                .values()
                .all(|slot| slot.scope != AccountScope::Personal);
        events.records.push(PendingEvent {
            name,
            payload: encoded,
            shared,
            filters,
        });
        Ok(Value::Null)
    }

    fn track_accounts(&self, slot: &Slot<'_>, ids: &[String]) -> Result<()> {
        if ids.is_empty()
            || !matches!(self.authority, ExecutionAuthority::Active)
            || (self.manifest.events.is_empty() && !self.caller.carries_result())
        {
            return Ok(());
        }
        let mut events = self
            .events
            .lock()
            .map_err(|_| StoreError::Invalid("event buffer"))?;
        events
            .accounts
            .entry(self.app.clone())
            .or_default()
            .extend(ids.iter().map(|account| SourceAccount {
                slot: slot.name.to_owned(),
                account: account.clone(),
                personal: slot.scope == SlotScope::Personal,
            }));
        Ok(())
    }

    async fn data_transaction(&self) -> Result<Option<Arc<InvocationTransaction>>> {
        let Some(cell) = &self.transaction else {
            return Ok(None);
        };
        let opened = cell
            .get_or_try_init(|| async {
                if let Some(input) = &self.input {
                    *input.remaining.lock().await = 0;
                }
                let store = self.runtime.apps.clone();
                let app = self.app.clone();
                let version = self.version.clone();
                let mode = self.transaction_mode.clone();
                let transaction = tokio::task::spawn_blocking(move || {
                    InvocationTransaction::begin(&store, &app, &version, mode)
                })
                .await
                .map_err(|_| StoreError::Invalid("app transaction"))??;
                Ok::<_, InvocationError>(Arc::new(transaction))
            })
            .await?;
        Ok(Some(opened.clone()))
    }

    async fn sql(
        &self,
        behavior: TransactionBehavior,
        operation: impl FnOnce(AppData<'_>) -> rusqlite::Result<Value> + Send + 'static,
    ) -> Result<Value> {
        let store = self.runtime.apps.clone();
        let accounts = self.runtime.accounts.clone();
        let app = self.app.clone();
        let version = self.version.clone();
        let transaction = self.data_transaction().await?;
        let caller = self.caller.clone();
        let tool = self.tool.clone();
        let read_only = self.read_only;
        let lease = Arc::new(AtomicBool::new(true));
        let _expiry = SqlLease(Arc::clone(&lease));
        Ok(tokio::task::spawn_blocking(move || {
            let checked = |data: AppData<'_>| {
                if !lease.load(Ordering::Acquire)
                    || caller
                        .confirm(&accounts, &app, &tool, Some(read_only))
                        .is_err()
                {
                    return Err(rusqlite::Error::InvalidQuery);
                }
                operation(data)
            };
            match transaction {
                Some(transaction) => transaction.sql(checked),
                None => store.data_transaction(&app, &version, behavior, checked),
            }
        })
        .await
        .map_err(|_| StoreError::Invalid("SQL operation"))??)
    }

    async fn file_put(
        &self,
        path: String,
        base64: String,
        content_type: Option<String>,
    ) -> Result<Value> {
        if self.read_only {
            return Err(InvocationError::Forbidden);
        }
        let bytes = STANDARD
            .decode(base64.as_bytes())
            .map_err(|_| InvocationError::Input)?;
        self.possible_writes.fetch_add(1, Ordering::Release);
        let transaction = self.data_transaction().await?;
        let store = self.runtime.apps.clone();
        let app = self.app.clone();
        let meta = tokio::task::spawn_blocking(move || -> super::Result<files::FileMeta> {
            let dir = store.files_dir(&app)?;
            match transaction {
                Some(tx) => tx.file_put(&dir, &path, &bytes, content_type.as_deref()),
                None => {
                    let mut db = store.app(&app)?;
                    files::put(&mut db, &dir, &path, &bytes, content_type.as_deref())
                }
            }
        })
        .await
        .map_err(|_| StoreError::Invalid("file put"))??;
        self.confirm()?;
        Ok(serde_json::to_value(meta).map_err(StoreError::from)?)
    }

    async fn file_get(&self, path: String) -> Result<Value> {
        let transaction = self.data_transaction().await?;
        let store = self.runtime.apps.clone();
        let app = self.app.clone();
        let record =
            tokio::task::spawn_blocking(move || -> super::Result<Option<files::FileRecord>> {
                let dir = store.files_dir(&app)?;
                match transaction {
                    Some(tx) => tx.file_get(&dir, &path),
                    None => {
                        let db = store.app(&app)?;
                        files::get(&db, &dir, &path)
                    }
                }
            })
            .await
            .map_err(|_| StoreError::Invalid("file get"))??;
        self.confirm()?;
        Ok(match record {
            Some(record) => json!({
                "path": record.meta.path,
                "sha256": record.meta.sha256,
                "contentType": record.meta.content_type,
                "size": record.meta.size,
                "updatedAt": record.meta.updated_at,
                "base64": STANDARD.encode(&record.bytes),
            }),
            None => Value::Null,
        })
    }

    async fn file_delete(&self, path: String) -> Result<Value> {
        if self.read_only {
            return Err(InvocationError::Forbidden);
        }
        self.possible_writes.fetch_add(1, Ordering::Release);
        let transaction = self.data_transaction().await?;
        let store = self.runtime.apps.clone();
        let app = self.app.clone();
        let deleted = tokio::task::spawn_blocking(move || -> super::Result<bool> {
            let dir = store.files_dir(&app)?;
            match transaction {
                Some(tx) => tx.file_delete(&dir, &path),
                None => {
                    let mut db = store.app(&app)?;
                    files::delete(&mut db, &dir, &path)
                }
            }
        })
        .await
        .map_err(|_| StoreError::Invalid("file delete"))??;
        self.confirm()?;
        Ok(json!({ "deleted": deleted }))
    }

    async fn file_list(&self, prefix: Option<String>) -> Result<Value> {
        let transaction = self.data_transaction().await?;
        let store = self.runtime.apps.clone();
        let app = self.app.clone();
        let items = tokio::task::spawn_blocking(move || -> super::Result<Vec<files::FileMeta>> {
            match transaction {
                Some(tx) => tx.file_list(prefix.as_deref()),
                None => {
                    let db = store.app(&app)?;
                    files::list(&db, prefix.as_deref())
                }
            }
        })
        .await
        .map_err(|_| StoreError::Invalid("file list"))??;
        self.confirm()?;
        Ok(serde_json::to_value(items).map_err(StoreError::from)?)
    }

    fn authorize_cache_scope(&self, scope: &str) -> Result<String> {
        if !cache::valid_namespace(scope) {
            return Err(InvocationError::Forbidden);
        }
        if scope == "app" {
            return Ok(scope.to_owned());
        }
        let Some(account_id) = scope.strip_prefix("account:") else {
            return Err(InvocationError::Forbidden);
        };
        let tool = match self.authority {
            ExecutionAuthority::Active => self.manifest.tools.iter().find(|t| t.name == self.tool),
            _ => None,
        };
        for slot in review_slots(&self.manifest, &self.caller, tool) {
            let Ok(mut ids) = self.runtime.accounts.linked_account_ids(
                &self.app,
                self.caller.account_caller(),
                &slot,
            ) else {
                continue;
            };
            if let Some(bindings) = &self.approved_bindings {
                ids.retain(|id| bindings.contains_key(&slot.binding_key(id)));
            }
            if ids.iter().any(|id| id == account_id) {
                return Ok(scope.to_owned());
            }
        }
        Err(InvocationError::Forbidden)
    }

    async fn cache_get(&self, scope: String, key: String) -> Result<Value> {
        let namespace = self.authorize_cache_scope(&scope)?;
        let transaction = self.data_transaction().await?.filter(|tx| tx.is_writable());
        let store = self.runtime.apps.clone();
        let app = self.app.clone();
        let entry =
            tokio::task::spawn_blocking(move || -> super::Result<Option<cache::CacheEntry>> {
                match transaction {
                    Some(tx) => tx.cache_get(&namespace, &key),
                    None => {
                        let db = store.app(&app)?;
                        cache::get(&db, &namespace, &key)
                    }
                }
            })
            .await
            .map_err(|_| StoreError::Invalid("cache get"))??;
        self.confirm()?;
        Ok(entry.map_or(Value::Null, |entry| entry.to_json()))
    }

    async fn cache_set(
        &self,
        scope: String,
        key: String,
        value: Value,
        fresh_ms: u64,
        stale_ms: u64,
    ) -> Result<Value> {
        let namespace = self.authorize_cache_scope(&scope)?;
        let transaction = self.data_transaction().await?.filter(|tx| tx.is_writable());
        let store = self.runtime.apps.clone();
        let app = self.app.clone();
        tokio::task::spawn_blocking(move || -> super::Result<()> {
            match transaction {
                Some(tx) => tx.cache_set(&namespace, &key, &value, fresh_ms, stale_ms),
                None => {
                    let mut db = store.app(&app)?;
                    cache::set(&mut db, &namespace, &key, &value, fresh_ms, stale_ms)
                }
            }
        })
        .await
        .map_err(|_| StoreError::Invalid("cache set"))??;
        self.confirm()?;
        Ok(Value::Null)
    }

    async fn cache_delete(&self, scope: String, key: String) -> Result<Value> {
        let namespace = self.authorize_cache_scope(&scope)?;
        let transaction = self.data_transaction().await?.filter(|tx| tx.is_writable());
        let store = self.runtime.apps.clone();
        let app = self.app.clone();
        let deleted = tokio::task::spawn_blocking(move || -> super::Result<bool> {
            match transaction {
                Some(tx) => tx.cache_delete(&namespace, &key),
                None => {
                    let mut db = store.app(&app)?;
                    cache::delete(&mut db, &namespace, &key)
                }
            }
        })
        .await
        .map_err(|_| StoreError::Invalid("cache delete"))??;
        self.confirm()?;
        Ok(json!({ "deleted": deleted }))
    }

    fn account_requirement<'a: 'b, 'b>(
        &'a self,
        slot: &'b str,
        scope: AccountScope,
    ) -> Result<(&'a crate::runner::AccountSlot, Slot<'b>)> {
        let declaration = self
            .manifest
            .accounts
            .get(slot)
            .filter(|account| account.scope == scope)
            .ok_or(InvocationError::Forbidden)?;
        let requirement = Slot::for_account(slot, declaration);
        Ok((declaration, requirement))
    }

    async fn fetch(
        &self,
        via: Destination,
        url: &str,
        init: Option<FetchOptions>,
    ) -> Result<Value> {
        let mut url = Url::parse(url).map_err(|_| NetworkError::Destination)?;
        let init = init.unwrap_or(FetchOptions {
            method: None,
            headers: None,
            body: None,
        });
        let method = Method::from_bytes(init.method.as_deref().unwrap_or("GET").as_bytes())
            .map_err(|_| NetworkError::Destination)?;
        if !method.is_safe()
            && self.transaction.is_some()
            && matches!(self.authority, ExecutionAuthority::Active)
        {
            self.data_transaction().await?;
            self.confirm()?;
        }
        let (origin, account_slot, account) = match &via {
            Destination::Public => {
                let origin = self
                    .manifest
                    .public_origins
                    .iter()
                    .find(|known| *known == &url.origin().ascii_serialization())
                    .ok_or(NetworkError::Destination)?;
                (origin, None, None)
            }
            Destination::Account {
                slot,
                scope,
                account: id,
            } => {
                let (account, slot_requirement) = self.account_requirement(slot, *scope)?;
                if slot_requirement.many != id.is_some() {
                    return Err(InvocationError::Forbidden);
                }
                let approved =
                    Url::parse(&account.origin).map_err(|_| NetworkError::Destination)?;
                check_destination(&approved, &url)?;
                let binding_key = slot_requirement.binding_key(id.as_deref().unwrap_or_default());
                let mut approved_binding = self
                    .approved_bindings
                    .as_ref()
                    .map(|bindings| {
                        bindings
                            .get(&binding_key)
                            .cloned()
                            .ok_or(AccountError::StaleApproval)
                    })
                    .transpose()?;
                if !matches!(self.authority, ExecutionAuthority::Active) {
                    approved_binding = Some(
                        self.runtime.accounts.workflow_approval_key(
                            &self.app,
                            self.caller.account_caller(),
                            &slot_requirement,
                            approved_binding
                                .as_deref()
                                .ok_or(AccountError::StaleApproval)?,
                        )?,
                    );
                }
                let selected = self
                    .runtime
                    .accounts
                    .resolve_for_broker(
                        &self.runtime.http,
                        &self.app,
                        self.caller.account_caller(),
                        &slot_requirement,
                        id.as_deref(),
                        approved_binding.as_deref(),
                    )
                    .await?;
                let tool = || match self.authority {
                    ExecutionAuthority::Active => {
                        self.manifest.tools.iter().find(|t| t.name == self.tool)
                    }
                    _ => None,
                };
                if !selected.allows_request(account, tool, url.as_str(), &init) {
                    return Err(InvocationError::Forbidden);
                }
                self.track_accounts(&slot_requirement, std::slice::from_ref(&selected.id))?;
                (
                    &account.origin,
                    Some(account),
                    Some((selected, slot_requirement, approved_binding)),
                )
            }
        };
        let approved = Url::parse(origin).map_err(|_| NetworkError::Destination)?;
        let mut headers = HeaderMap::new();
        for (name, value) in init.headers.unwrap_or_default() {
            let name =
                HeaderName::from_bytes(name.as_bytes()).map_err(|_| NetworkError::Destination)?;
            let allowed = matches!(name.as_str(), "content-type" | "if-none-match" | "if-match")
                || (name == "prefer"
                    && matches!(
                        value.as_str(),
                        "return=representation" | "return=minimal" | "count=exact"
                    ))
                || provider_header(name.as_str())
                || self.authority.allows_header(name.as_str(), &value);
            if !allowed {
                return Err(NetworkError::Destination.into());
            }
            headers.insert(
                name,
                HeaderValue::from_str(&value).map_err(|_| NetworkError::Destination)?,
            );
        }
        let keyed = if matches!(self.authority, ExecutionAuthority::Workflow(_))
            && headers.contains_key("idempotency-key")
        {
            Some(authored::write_digest(
                &method,
                &via,
                &url,
                account
                    .as_ref()
                    .and_then(|(.., approved)| approved.as_deref()),
                &headers,
                init.body.as_deref().unwrap_or_default(),
            )?)
        } else {
            None
        };
        let mut redaction: Vec<Vec<u8>> = Vec::new();
        if let Some((account, ..)) = &account {
            if let Some(trace) = &self.trace {
                trace.account(&account.id);
            }
            let secret = account.broker_secret();
            redaction = crate::access::auth_placement::apply_auth(
                &mut url,
                &mut headers,
                account_slot.and_then(|slot| slot.authorization.as_deref()),
                account_slot.and_then(|slot| slot.placement.as_ref()),
                account_slot.and_then(|slot| slot.fields.as_ref()),
                secret,
            )
            .map_err(|_| AccountError::Cipher)?;
        }
        self.confirm()?;
        let write = match &self.authority {
            ExecutionAuthority::Workflow(workflow) => {
                let binding = match &account {
                    Some((selected, slot, approved)) => Some((
                        slot.binding_key(&selected.id),
                        approved.as_ref().ok_or(AccountError::StaleApproval)?,
                    )),
                    None => None,
                };
                workflow.before_fetch(self, binding, &method, keyed)?
            }
            _ => None,
        };
        let body = match init.body {
            Some(body) => body.into_bytes().map_err(|_| InvocationError::Input)?,
            None => Vec::new(),
        };
        if !method.is_safe() {
            self.possible_writes.fetch_add(1, Ordering::Release);
        }
        let reply = self
            .runtime
            .http
            .request(&approved, url, method, headers, body, 16 * 1024 * 1024)
            .await?;
        self.confirm_phase(if write.is_some() {
            InvocationPhase::SettlingWrite
        } else {
            InvocationPhase::Running
        })?;
        if let Some((account, slot, approved)) = &account {
            let current = self.runtime.accounts.workflow_approval_key(
                &self.app,
                self.caller.account_caller(),
                slot,
                &account.id,
            )?;
            if approved.as_ref().is_some_and(|key| *key != current) {
                return Err(AccountError::StaleApproval.into());
            }
        }
        let status = provider_status(&reply);
        let retry_after_seconds = match status {
            429 | 503 => provider_retry_after(&reply.headers),
            _ => None,
        };
        let reply = provider_reply(reply, &redaction)?;
        if let Some(write) = write {
            write.acknowledge(status)?;
        }
        match status {
            401 if account.as_ref().is_some_and(|(account, ..)| account.oauth) => {
                self.remember_failure(AccountError::Reconnect.into());
            }
            400..=599 => self.remember_failure(InvocationError::ProviderStatus {
                status,
                retry_after_seconds,
            }),
            _ => {}
        }
        Ok(reply)
    }
}

pub(crate) fn provider_header(name: &str) -> bool {
    matches!(name, "accept" | "user-agent" | "mcp-session-id") || name.ends_with("-version")
}

fn invocation_failure(error: RunnerError, previous: Option<InvocationError>) -> InvocationError {
    match error {
        RunnerError::Provider(status) => {
            let retry_after_seconds = match previous {
                Some(InvocationError::ProviderStatus {
                    status: prior,
                    retry_after_seconds,
                }) if prior == status => retry_after_seconds,
                _ => None,
            };
            InvocationError::ProviderStatus {
                status,
                retry_after_seconds,
            }
        }
        RunnerError::NonRetryable => {
            InvocationError::Refused(Box::new(previous.unwrap_or_else(|| error.into())))
        }
        RunnerError::InvocationFailed => previous.unwrap_or_else(|| error.into()),
        _ => error.into(),
    }
}

fn provider_status(reply: &crate::net::Reply) -> u16 {
    if reply.status.as_u16() == 403
        && (reply
            .headers
            .get("x-ratelimit-remaining")
            .is_some_and(|value| value == "0")
            || provider_retry_value(&reply.headers).is_some())
    {
        429
    } else {
        reply.status.as_u16()
    }
}

fn provider_retry_value(headers: &HeaderMap) -> Option<&str> {
    let value = headers.get(RETRY_AFTER)?.to_str().ok()?;
    (!value.is_empty() && value.bytes().all(|byte| byte.is_ascii_digit())).then_some(value)
}

fn provider_retry_after(headers: &HeaderMap) -> Option<u32> {
    provider_retry_value(headers)?
        .parse()
        .ok()
        .filter(|seconds| *seconds <= 86_400)
}

pub(crate) const RUNNER_BUSY_GUIDANCE: &str =
    "Runtap is busy. This run didn’t start. Try again shortly.";
pub(crate) const RUNNER_DEADLINE_GUIDANCE: &str =
    "The app timed out. Check Activity before trying again.";
pub(crate) const PROVIDER_GONE_GUIDANCE: &str = "The provider resource or cursor is gone. For incremental sync, start a full sync without the previous cursor.";

pub(crate) fn provider_retry_guidance(status: u16, seconds: u32) -> String {
    let cause = if status == 429 {
        "The provider is rate limiting this tool."
    } else {
        "The provider is temporarily unavailable."
    };
    let unit = if seconds == 1 { "second" } else { "seconds" };
    format!("{cause} Retry after {seconds} {unit}.")
}

pub(crate) fn provider_reply(reply: crate::net::Reply, secrets: &[Vec<u8>]) -> Result<Value> {
    if crate::access::auth_placement::response_leaks_secrets(&reply.body, &reply.headers, secrets) {
        return Err(NetworkError::Unavailable.into());
    }
    let headers = reply
        .headers
        .iter()
        .filter_map(|(name, value)| Some((name.as_str(), value.to_str().ok()?)))
        .collect::<std::collections::BTreeMap<_, _>>();
    let text_safe = !reply.body.contains(&0)
        && !reply
            .body
            .iter()
            .any(|&b| b < 0x20 && !matches!(b, b'\n' | b'\r' | b'\t'));
    let as_text = if text_safe {
        String::from_utf8(reply.body).map_err(|error| error.into_bytes())
    } else {
        Err(reply.body)
    };
    match as_text {
        Ok(body) => Ok(json!({
            "status": reply.status.as_u16(),
            "headers": headers,
            "body": body,
        })),
        Err(raw) => Ok(json!({
            "status": reply.status.as_u16(),
            "headers": headers,
            "bodyBase64": STANDARD.encode(raw),
            "binary": true,
        })),
    }
}

impl Capabilities for ApplicationContext {
    fn call(&self, request: CapabilityRequest) -> CapabilityResult<'_> {
        Box::pin(async move {
            let operation = match &request {
                CapabilityRequest::Workflow { .. } => "workflow control",
                CapabilityRequest::Elicit { .. } => "tool input",
                CapabilityRequest::Accounts { .. } => "linked accounts",
                CapabilityRequest::SqlExecute { .. } => "database write",
                CapabilityRequest::SqlTransaction { .. } => "database transaction",
                CapabilityRequest::Emit { .. } => "app event",
                CapabilityRequest::SqlQuery { .. } => "database read",
                CapabilityRequest::FilePut { .. } | CapabilityRequest::FileDelete { .. } => {
                    "file write"
                }
                CapabilityRequest::FileGet { .. } | CapabilityRequest::FileList { .. } => {
                    "file read"
                }
                CapabilityRequest::CacheGet { .. } => "cache read",
                CapabilityRequest::CacheSet { .. } | CapabilityRequest::CacheDelete { .. } => {
                    "cache write"
                }
                CapabilityRequest::Fetch {
                    via: Destination::Public,
                    ..
                } => "public HTTP",
                CapabilityRequest::Fetch {
                    via: Destination::Account { .. },
                    ..
                } => "account HTTP",
                _ => return Err(RunnerError::CapabilityRefused),
            };
            let started = Instant::now();
            let result = self.perform(request).await;
            if let Some(trace) = &self.trace {
                trace.capability(operation, started, result.is_ok());
            }
            result.map_err(|error| {
                self.remember_failure(error);
                RunnerError::CapabilityRefused
            })
        })
    }
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod binary_reply_tests {
    use super::*;
    use crate::net::Reply;
    use reqwest::StatusCode;

    #[test]
    fn provider_reply_returns_text_for_utf8_and_base64_for_binary() {
        let mut headers = HeaderMap::new();
        headers.insert("content-type", HeaderValue::from_static("text/plain"));
        let text = provider_reply(
            Reply {
                status: StatusCode::OK,
                headers: headers.clone(),
                body: b"hello world".to_vec(),
            },
            &[b"top-secret-token".to_vec()],
        )
        .unwrap();
        assert_eq!(text["status"], 200);
        assert_eq!(text["body"], "hello world");
        assert!(text.get("binary").is_none());

        let raw_binary = vec![0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0xff, 0xfe, 0x00];
        let mut bin_headers = HeaderMap::new();
        bin_headers.insert("content-type", HeaderValue::from_static("image/png"));
        let binary = provider_reply(
            Reply {
                status: StatusCode::OK,
                headers: bin_headers,
                body: raw_binary.clone(),
            },
            &[b"top-secret-token".to_vec()],
        )
        .unwrap();
        assert_eq!(binary["status"], 200);
        assert_eq!(binary["binary"], true);
        assert_eq!(binary["bodyBase64"], STANDARD.encode(&raw_binary));
        assert!(binary.get("body").is_none());
    }

    #[test]
    fn provider_reply_blocks_secret_leaks_in_binary_body_and_headers() {
        let secret = b"sk-live-secret-999";

        // Secret embedded inside non-UTF-8 binary payload must still be blocked
        let mut binary_with_secret = vec![0xff, 0xfe, 0x00];
        binary_with_secret.extend_from_slice(secret);
        binary_with_secret.push(0x80);
        let err = provider_reply(
            Reply {
                status: StatusCode::OK,
                headers: HeaderMap::new(),
                body: binary_with_secret,
            },
            &[secret.to_vec()],
        );
        assert!(matches!(
            err,
            Err(InvocationError::Network(NetworkError::Unavailable))
        ));

        // Secret leaked via response header must also be blocked
        let mut leaked_headers = HeaderMap::new();
        leaked_headers.insert(
            "x-echo",
            HeaderValue::from_str("prefix-sk-live-secret-999-suffix").unwrap(),
        );
        let err = provider_reply(
            Reply {
                status: StatusCode::OK,
                headers: leaked_headers,
                body: b"ok".to_vec(),
            },
            &[secret.to_vec()],
        );
        assert!(matches!(
            err,
            Err(InvocationError::Network(NetworkError::Unavailable))
        ));
    }

    #[test]
    fn fetch_options_deserializes_text_and_base64_and_rejects_both() {
        let text: FetchOptions = serde_json::from_value(json!({
            "method": "POST",
            "body": "hello"
        }))
        .unwrap();
        assert_eq!(text.body.unwrap().into_bytes().unwrap(), b"hello");

        let bin: FetchOptions = serde_json::from_value(json!({
            "method": "PUT",
            "bodyBase64": STANDARD.encode([0xde, 0xad, 0xbe, 0xef])
        }))
        .unwrap();
        assert_eq!(
            bin.body.unwrap().into_bytes().unwrap(),
            [0xde, 0xad, 0xbe, 0xef]
        );

        let snake: FetchOptions = serde_json::from_value(json!({
            "method": "PUT",
            "body_base64": STANDARD.encode([1, 2, 3])
        }))
        .unwrap();
        assert_eq!(snake.body.unwrap().into_bytes().unwrap(), [1, 2, 3]);

        // Specifying both body and body_base64 must fail deserialization
        assert!(
            serde_json::from_value::<FetchOptions>(json!({
                "method": "POST",
                "body": "a",
                "bodyBase64": STANDARD.encode(b"b")
            }))
            .is_err()
        );
    }
}
