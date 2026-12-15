use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
    sync::Arc,
};

use rmcp::{
    ErrorData,
    model::{JsonObject, Tool, ToolAnnotations},
};
use serde_json::{Value, json};

use crate::{
    access::{AccountError, Accounts, AuthorizedAgent, ToolAccess},
    apps::{
        AppStore, StoreError, manifest,
        runtime::{
            AppRuntime, InvocationError, InvokeAs, PROVIDER_GONE_GUIDANCE, RUNNER_BUSY_GUIDANCE,
            RUNNER_DEADLINE_GUIDANCE, provider_retry_guidance,
        },
    },
    jobs::JobStore,
    net::PublicHttp,
    remote::Remote,
    runner::RunnerError,
};

use super::{
    Approvals, PublishedSkill,
    approvals::{ApprovalRequest, SubmitError},
    events::{EventWorker, Subscriptions},
    skills,
};

pub(super) enum ToolOutcome {
    Completed(Value),
    ApprovalRequired(ApprovalRequest),
}

pub(super) struct ToolInfo {
    pub definition: Tool,
    version: ToolVersion,
    pub approval_required: bool,
    conditional: bool,
}

enum ToolVersion {
    Native(String),
    Remote(i64),
}

impl ToolInfo {
    fn remote(app: &str, verified: crate::remote::VerifiedTool) -> Self {
        let crate::remote::VerifiedTool {
            definition: mut tool,
            revision,
        } = verified;
        tool.name = format!("{app}.{}", tool.name).into();
        Self {
            definition: tool,
            version: ToolVersion::Remote(revision),
            approval_required: false,
            conditional: false,
        }
    }

    fn native(app: &str, version: &str, declaration: manifest::Tool<'_>) -> Option<Self> {
        let definition = declaration.definition;
        let mut schema = match &definition["input"] {
            Value::Object(schema) => schema.clone(),
            Value::Bool(true) => JsonObject::new(),
            Value::Bool(false) => JsonObject::from_iter([("not".into(), json!({}))]),
            _ => return None,
        };
        schema.entry("type").or_insert_with(|| json!("object"));
        let description = definition["description"].as_str().map(str::to_owned);
        let mut tool = Tool::new_with_raw(
            format!("{app}.{}", declaration.name),
            description.map(Into::into),
            Arc::new(schema),
        );
        if declaration.read_only() {
            tool = tool.annotate(ToolAnnotations::new().read_only(true));
        }
        Some(Self {
            definition: tool,
            version: ToolVersion::Native(version.to_owned()),
            conditional: definition["approvalPolicy"] == "input",
            approval_required: definition["approval"].as_bool() == Some(true),
        })
    }

    pub(super) fn current(&self, accounts: &Accounts, actor: &AuthorizedAgent, app: &str) -> bool {
        match &self.version {
            ToolVersion::Native(version) => accounts
                .check_workspace_version(actor, app, version)
                .is_ok(),
            ToolVersion::Remote(_) => true,
        }
    }

    pub(super) fn read_only(&self) -> bool {
        self.definition
            .annotations
            .as_ref()
            .and_then(|annotations| annotations.read_only_hint)
            == Some(true)
    }

    pub fn inspect(self) -> Value {
        let mut info = json!(self.definition);
        match self.version {
            ToolVersion::Native(version) => info["version"] = json!(version),
            ToolVersion::Remote(revision) => {
                info["version"] = Value::Null;
                info["connectorRevision"] = json!(revision);
            }
        }
        if self.conditional {
            info["approvalPolicy"] = json!("input");
        } else {
            info["approvalRequired"] = json!(self.approval_required);
        }
        info
    }
}

pub struct PublishedTools {
    pub(super) workspace: Option<Arc<super::workspace::Workspace>>,
    runtime: Option<AppRuntime>,
    jobs: Option<JobStore>,
    remote: Remote,
    approvals: Arc<Approvals>,
    events: Arc<Subscriptions>,
    programs: super::programs::Programs,
    pub(super) http_forms: super::http_input::HttpForms,
}

impl PublishedTools {
    pub(crate) fn for_host(host: &crate::service::HostState) -> rusqlite::Result<Self> {
        let mut tools = Self::new(
            host.profile_dir(),
            host.accounts.clone(),
            host.runtime.clone(),
            host.jobs.clone(),
            host.remote.clone(),
            host.apps.clone(),
            host.public_http.clone(),
        )?;
        let workspace = super::workspace::Workspace::new(host.clone(), tools.approvals.clone());
        workspace.recover_plans()?;
        tools.workspace = Some(Arc::new(workspace));
        Ok(tools)
    }

    pub fn new(
        profile: &Path,
        accounts: Arc<Accounts>,
        runtime: Option<AppRuntime>,
        jobs: Option<JobStore>,
        remote: Remote,
        apps: AppStore,
        public_http: PublicHttp,
    ) -> rusqlite::Result<Self> {
        let approvals = Arc::new(Approvals::open(profile, accounts.clone(), runtime.clone())?);
        let events = Arc::new(Subscriptions::open(profile, apps, accounts, public_http)?);
        Ok(Self {
            workspace: None,
            runtime,
            jobs,
            remote,
            approvals,
            events,
            programs: super::programs::Programs::default(),
            http_forms: super::http_input::HttpForms::default(),
        })
    }

    pub fn spawn_event_delivery(&self) -> EventWorker {
        self.events.start()
    }

    pub(super) fn events(&self) -> &Subscriptions {
        &self.events
    }

    pub(super) fn background(&self) -> Option<(&AppRuntime, &JobStore)> {
        self.runtime.as_ref().zip(self.jobs.as_ref())
    }

    pub(super) fn programs(&self) -> Option<(&super::programs::Programs, crate::runner::Runner)> {
        Some((&self.programs, self.runtime.as_ref()?.isolated_runner()))
    }

    pub(super) fn describe(&self, access: &ToolAccess) -> Option<ToolInfo> {
        if crate::remote::connector_id(&access.app) {
            return Some(ToolInfo::remote(&access.app, self.remote.describe(access)?));
        }
        let (version, manifest) = self.runtime.as_ref()?.active_manifest(&access.app).ok()?;
        ToolInfo::native(
            &access.app,
            &version,
            manifest::tool(&manifest, &access.tool)?,
        )
    }

    pub(super) fn describe_app(
        &self,
        app: &str,
        allowed: impl Fn(&str, bool) -> bool,
    ) -> Vec<(ToolAccess, ToolInfo)> {
        let access = |tool: &str| ToolAccess {
            app: app.to_owned(),
            tool: tool.to_owned(),
        };
        if crate::remote::connector_id(app) {
            return self
                .remote
                .verified_tools(app)
                .into_iter()
                .flatten()
                .filter_map(|verified| {
                    let name = &verified.definition.name;
                    let read_only = verified
                        .definition
                        .annotations
                        .as_ref()
                        .and_then(|annotations| annotations.read_only_hint)
                        == Some(true);
                    if !allowed(name, read_only) {
                        return None;
                    }
                    let access = access(name);
                    Some((access, ToolInfo::remote(app, verified)))
                })
                .collect();
        }
        let Some((version, manifest)) = self
            .runtime
            .as_ref()
            .and_then(|runtime| runtime.active_manifest(app).ok())
        else {
            return Vec::new();
        };
        manifest::tools(&manifest)
            .filter(|tool| allowed(tool.name, tool.read_only()))
            .filter_map(|tool| Some((access(tool.name), ToolInfo::native(app, &version, tool)?)))
            .collect()
    }

    pub(super) fn approvals(&self) -> &Arc<Approvals> {
        &self.approvals
    }

    pub(super) fn skills(
        &self,
        grants: &[ToolAccess],
        allowed: impl Fn(&str, &str) -> bool,
    ) -> Vec<PublishedSkill> {
        let Some(runtime) = &self.runtime else {
            return Vec::new();
        };
        let mut apps = BTreeMap::<&str, BTreeSet<&str>>::new();
        for grant in grants {
            if !crate::remote::connector_id(&grant.app) {
                apps.entry(&grant.app).or_default().insert(&grant.tool);
            }
        }
        apps.into_iter()
            .filter_map(|(app, granted)| {
                let (version, manifest) = runtime.active_manifest(app).ok()?;
                allowed(app, &version).then_some((app, manifest, granted))
            })
            .flat_map(|(app, manifest, granted)| skills::published(app, &manifest, &granted))
            .collect()
    }
}

impl super::Mcp {
    pub(super) async fn invoke(
        &self,
        actor: &AuthorizedAgent,
        access: &ToolAccess,
        arguments: JsonObject,
        invocation: super::Invocation<'_>,
        forms: Option<Arc<dyn crate::elicitation::FormDelivery>>,
    ) -> Result<ToolOutcome, ErrorData> {
        let query = matches!(invocation, super::Invocation::Query);
        let report = |error| invocation_error(error, &self.origin, actor, access);
        if crate::remote::connector_id(&access.app) {
            if query {
                return Err(ErrorData::invalid_params(
                    "Use runtap_call for remote tools.",
                    None,
                ));
            }
            return self
                .dispatch
                .remote
                .invoke(actor, access, arguments)
                .await
                .map(ToolOutcome::Completed)
                .map_err(|error| {
                    if error
                        .data
                        .as_ref()
                        .is_some_and(|data| data["reason"] == "account_outside_connection")
                    {
                        report(InvocationError::Account(AccountError::OutsideConnection))
                    } else {
                        error
                    }
                });
        }
        let runtime = self
            .dispatch
            .runtime
            .as_ref()
            .ok_or_else(|| ErrorData::internal_error("App runner unavailable", None))?;
        let prepared = runtime
            .prepare_invocation(
                &access.app,
                &access.tool,
                Value::Object(arguments),
                InvokeAs::Agent(actor.clone()),
                None,
            )
            .await
            .map_err(report)?
            .with_forms(forms);
        if query && !prepared.proposal().read_only {
            return Err(ErrorData::invalid_params(
                "This tool can write. Use runtap_call if intended.",
                None,
            ));
        }
        let program = match invocation {
            super::Invocation::Program(id) => Some(id),
            _ => None,
        };
        self.dispatch
            .approvals
            .submit(runtime, prepared, program)
            .await
            .map_err(|error| match error {
                SubmitError::Invocation(error) => report(error),
                SubmitError::Approval(error) => error,
            })
    }
}

pub(super) fn setup_url(origin: &str, app: &str, tool: &str) -> String {
    format!("{origin}/apps?app={app}&view=access&tool={tool}")
}

pub(super) fn connection_url(origin: &str, actor: &AuthorizedAgent) -> String {
    format!("{origin}/connection?grant={}", actor.grant_id())
}

pub(super) fn invocation_error(
    error: InvocationError,
    origin: &str,
    actor: &AuthorizedAgent,
    access: &ToolAccess,
) -> ErrorData {
    if let InvocationError::ProviderStatus {
        status,
        retry_after_seconds: Some(seconds),
    } = error
    {
        return ErrorData::internal_error(
            provider_retry_guidance(status, seconds),
            Some(json!({
                "reason": if status == 429 { "provider_rate_limited" } else { "provider_unavailable" },
                "retry_after_seconds": seconds,
            })),
        );
    }
    let (reason, message, invalid) = match error {
        InvocationError::Forbidden | InvocationError::Account(AccountError::Forbidden) => (
            "forbidden",
            "Refresh tools/list or request access from the app owner.",
            true,
        ),
        InvocationError::Undeployed => (
            "undeployed",
            "Deploy the app before calling its tools.",
            true,
        ),
        InvocationError::Input => (
            "invalid_input",
            "Input does not match the tool schema or contains an unsafe number. Check runtap_read topic app if listed, otherwise tools/list. Use strings for large identifiers.",
            true,
        ),
        InvocationError::ApprovalDenied => (
            "approval_denied",
            "The app's approval rule denied this input. Check the app policy before retrying.",
            true,
        ),
        InvocationError::Account(AccountError::MissingLink) => (
            "account_required",
            "This tool needs an account. The user can connect one or select an existing account.",
            true,
        ),
        InvocationError::Account(AccountError::ChooseAccount) => (
            "choose_account",
            "Choose a personal account. Read this tool with runtap_read topic app and pass its account ID as account, alongside tool and input. Ask which identity to use if unclear.",
            true,
        ),
        InvocationError::Account(AccountError::OutsideConnection) => (
            "account_outside_connection",
            "This agent cannot use the selected account. Review Personal accounts on the connection. If you see Manage access, choose it first.",
            true,
        ),
        InvocationError::Account(AccountError::Reconnect) => (
            "account_reconnect",
            "The account owner should check the app’s account links. Reconnect if offered or connect a new account.",
            true,
        ),
        InvocationError::Store(StoreError::StaleVersion) => (
            "version_changed",
            "The active app version changed. Refresh the tool definition before retrying.",
            false,
        ),
        InvocationError::Account(AccountError::Locked) => (
            "vault_locked",
            "Ask the Runtap operator to unlock the account vault.",
            false,
        ),
        InvocationError::Store(error) if error.busy() => (
            "busy",
            "This app is running work. Try again when it finishes.",
            false,
        ),
        InvocationError::Runner(RunnerError::Busy) => ("busy", RUNNER_BUSY_GUIDANCE, false),
        InvocationError::Runner(RunnerError::Deadline) => {
            ("deadline", RUNNER_DEADLINE_GUIDANCE, false)
        }
        InvocationError::Account(AccountError::ProviderUnavailable)
        | InvocationError::Runner(RunnerError::CapabilityRefused)
        | InvocationError::Network(_) => (
            "provider_unavailable",
            "Check the app's account and provider access, then inspect Activity.",
            false,
        ),
        InvocationError::ProviderStatus {
            status: 401 | 403, ..
        } => (
            "provider_denied",
            "The provider denied the request. Check the linked account and its provider permissions.",
            false,
        ),
        InvocationError::ProviderStatus { status: 404, .. } => (
            "provider_not_found",
            "The provider could not find the requested resource. Check the arguments and account access.",
            true,
        ),
        InvocationError::ProviderStatus { status: 410, .. } => {
            ("provider_gone", PROVIDER_GONE_GUIDANCE, true)
        }
        InvocationError::ProviderStatus { status: 503, .. } => (
            "provider_unavailable",
            "The provider is temporarily unavailable. Retry later.",
            false,
        ),
        InvocationError::ProviderStatus { status: 429, .. } => (
            "provider_rate_limited",
            "The provider is rate limiting this account. Retry later.",
            false,
        ),
        InvocationError::ProviderStatus { .. } => (
            "provider_rejected",
            "The provider rejected the request. Check the arguments, permissions, and Activity.",
            false,
        ),
        InvocationError::Runner(RunnerError::InvocationFailed) => (
            "app_rejected",
            "The app could not complete the request. Check the arguments and Activity.",
            false,
        ),
        _ => (
            "unavailable",
            "The app could not run. Check Activity or contact the Runtap operator.",
            false,
        ),
    };
    let action = match reason {
        "account_required" | "account_reconnect" => {
            Some(setup_url(origin, &access.app, &access.tool))
        }
        "account_outside_connection" => Some(connection_url(origin, actor)),
        _ => None,
    };
    let mut data = json!({"reason": reason});
    let mut message = message.to_owned();
    if let Some(url) = action {
        message.push_str(&format!(" Ask the user to open {url}"));
        data["action_url"] = json!(url);
    }
    if invalid {
        ErrorData::invalid_params(message, Some(data))
    } else {
        ErrorData::internal_error(message, Some(data))
    }
}
