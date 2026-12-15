mod broker;
mod process;

use crate::apps::{
    MAX_SOURCE_BYTES, MAX_SOURCE_FILES, SourceFile, VerifiedBuild, portable_source_path, write_file,
};
use axum::{
    body::Bytes,
    http::{Request, header},
};
use http_body_util::{BodyExt, Full, Limited};
use hyper::client::conn::http1;
use hyper_util::rt::TokioIo;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    borrow::Cow,
    collections::{BTreeMap, HashSet},
    fs,
    future::Future,
    io,
    os::unix::net::UnixListener,
    path::Path,
    pin::Pin,
    process::Stdio,
    sync::Arc,
    time::Duration,
};
use tokio::{
    io::AsyncReadExt,
    net::UnixStream,
    sync::{OwnedSemaphorePermit, Semaphore},
    time::timeout,
};

use self::process::{Programs, Scratch};

pub const SDK_SOURCES: &[(&str, &[u8])] = &[
    (
        "package.json",
        b"{\"type\":\"module\",\"exports\":\"./index.ts\"}\n",
    ),
    ("index.ts", include_bytes!("../../sdk/src/index.ts")),
    ("runtime.ts", include_bytes!("../../sdk/src/runtime.ts")),
    ("workflows.ts", include_bytes!("../../sdk/src/workflows.ts")),
    ("webhooks.ts", include_bytes!("../../sdk/src/webhooks.ts")),
    (
        "elicitation.ts",
        include_bytes!("../../sdk/src/elicitation.ts"),
    ),
    ("openapi.ts", include_bytes!("../../sdk/src/openapi.ts")),
    ("graphql.ts", include_bytes!("../../sdk/src/graphql.ts")),
];
const BUNDLE_LIMIT: usize = 16 * 1024 * 1024;
const MAX_SANDBOXES: usize = 2;
const MAX_CALLERS: usize = 8;
const REPLY_LIMIT: usize = 2 * 1024 * 1024;
const INVOCATION_LIMIT: Duration = Duration::from_secs(8);
const WEBHOOK_LIMIT: Duration = Duration::from_secs(45);
const COMPILE_LIMIT: Duration = Duration::from_secs(20);

pub type Result<T> = std::result::Result<T, RunnerError>;

#[derive(Debug, thiserror::Error)]
pub enum RunnerError {
    #[error("A verified process launcher is unavailable on this platform")]
    UnsupportedPlatform,
    #[error("The {0} executable does not match the approved runtime build")]
    UnapprovedAsset(&'static str),
    #[error("The cached {0} executable under the profile's runner directory cannot be verified")]
    UnapprovedCache(&'static str),
    #[error("The Linux app sandbox could not start ({0})")]
    SandboxStartup(String),
    #[error("Cannot generate a private runner identifier")]
    Entropy,
    #[error("Invalid {0}")]
    Invalid(&'static str),
    #[error("The app did not compile ({0})")]
    BuildFailed(String),
    #[error("The isolated worker stopped ({0})")]
    WorkerStopped(String),
    #[error("The app rejected the invocation")]
    InvocationFailed,
    #[error("The app rejected the step without retry")]
    NonRetryable,
    #[error("The app reported a provider failure ({0})")]
    Provider(u16),
    #[error("The app capability was refused")]
    CapabilityRefused,
    #[error("The app runner is busy")]
    Busy,
    #[error("The runner exceeded its time limit")]
    Deadline,
    #[error("The program exceeded its memory budget")]
    ProgramMemory,
    #[error("The runner HTTP response was invalid")]
    Protocol,
    #[error("Runner I/O: {0}")]
    Io(#[from] io::Error),
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum Caller {
    User { id: String },
    App { id: String },
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum AccountScope {
    Personal,
    App,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(tag = "kind", rename_all = "camelCase", deny_unknown_fields)]
pub enum Destination {
    Public,
    Account {
        slot: String,
        scope: AccountScope,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        account: Option<String>,
    },
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FetchOptions {
    pub method: Option<String>,
    pub headers: Option<BTreeMap<String, String>>,
    pub body: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(tag = "operation", rename_all = "camelCase", deny_unknown_fields)]
pub enum CapabilityRequest {
    SqlExecute {
        statement: String,
        params: Vec<Value>,
    },
    SqlQuery {
        statement: String,
        params: Vec<Value>,
    },
    Emit {
        name: String,
        payload: Value,
        #[serde(default)]
        filters: BTreeMap<String, Value>,
    },
    Accounts {
        slot: String,
        scope: AccountScope,
    },
    Fetch {
        via: Destination,
        url: String,
        init: Option<FetchOptions>,
    },
    ProgramCall {
        tool: String,
        input: serde_json::Map<String, Value>,
        account: Option<String>,
    },
    ProgramSearch {
        query: String,
    },
    ProgramDescribe {
        tool: String,
    },
    Workflow {
        action: WorkflowAction,
    },
    Elicit {
        form: Value,
    },
}

#[derive(Debug, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase", deny_unknown_fields)]
pub enum WorkflowAction {
    Start {
        workflow: String,
        input: Value,
        key: String,
    },
    Get {
        run: String,
    },
    List {
        input: Value,
    },
    Terminate {
        run: String,
    },
}

pub type CapabilityResult<'a> = Pin<Box<dyn Future<Output = Result<Value>> + Send + 'a>>;

pub trait Capabilities: Send + Sync {
    fn call(&self, request: CapabilityRequest) -> CapabilityResult<'_>;
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct AccountSlot {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub purpose: Option<String>,
    pub scope: AccountScope,
    pub origin: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) authorization: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub many: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub health: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) oauth: Option<crate::access::OAuthAccount>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    provider: Option<String>,
}

pub(crate) fn valid_path_token(secret: &str) -> bool {
    !secret.is_empty()
        && secret
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_' | b':'))
}

pub(crate) fn valid_path_prefix(prefix: &str) -> bool {
    (1..=32).contains(&prefix.len()) && prefix.bytes().all(|c| c.is_ascii_alphanumeric())
}

impl AccountSlot {
    pub(crate) fn provider(&self) -> &str {
        self.provider.as_deref().unwrap_or(&self.origin)
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ToolDefinition {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub network: Option<ToolNetwork>,
    pub name: String,
    pub input: Value,
    pub description: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub approval: Option<bool>,
    #[serde(
        default,
        rename = "approvalPolicy",
        skip_serializing_if = "Option::is_none"
    )]
    pub approval_policy: Option<ApprovalPolicy>,
    #[serde(
        default,
        rename = "readOnly",
        skip_serializing_if = "std::ops::Not::not"
    )]
    pub read_only: bool,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum ApprovalPolicy {
    Input,
}

#[derive(Clone, Copy, Debug, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub(crate) enum ApprovalDecision {
    Approved,
    Denied,
    UserApproval,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum EventVisibility {
    #[default]
    Caller,
    App,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct EventDefinition {
    pub description: Option<String>,
    pub payload: Value,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub filters: BTreeMap<String, Value>,
    #[serde(default)]
    pub visibility: EventVisibility,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct WorkflowDefinition {
    pub description: Option<String>,
    pub input: Value,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub output: Option<Value>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct WebhookSetup {
    pub instructions: String,
    pub signing_secret: SigningSecret,
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum SigningSecret {
    Runtap,
    Provider,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct WebhookDefinition {
    pub account: String,
    pub config: Value,
    pub state: Value,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub setup: Option<WebhookSetup>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Manifest {
    pub name: Option<String>,
    pub accounts: BTreeMap<String, AccountSlot>,
    pub public_origins: Vec<String>,
    pub migrations: Vec<String>,
    pub skills: BTreeMap<String, Value>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub events: BTreeMap<String, EventDefinition>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub workflows: BTreeMap<String, WorkflowDefinition>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub webhooks: BTreeMap<String, WebhookDefinition>,
    pub tools: Vec<ToolDefinition>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub(crate) schedules: BTreeMap<String, crate::jobs::DeclaredSchedule>,
    #[serde(skip)]
    artifact_digest: Option<[u8; 32]>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct ToolNetwork {
    accounts: Vec<String>,
    public_origins: Vec<String>,
}

impl ToolDefinition {
    pub(crate) fn static_approval(&self) -> bool {
        self.approval == Some(true) && self.approval_policy.is_none()
    }

    pub(crate) fn can_change_workflows(&self, manifest: &Manifest) -> bool {
        !self.read_only && self.network.is_none() && !manifest.workflows.is_empty()
    }

    pub(crate) fn permits_account(&self, name: &str) -> bool {
        self.network
            .as_ref()
            .is_none_or(|net| net.accounts.iter().any(|slot| slot == name))
    }

    pub(crate) fn origins<'a>(&'a self, manifest: &'a Manifest) -> &'a [String] {
        self.network
            .as_ref()
            .map_or(&manifest.public_origins, |net| &net.public_origins)
    }
}

impl Manifest {
    pub(crate) fn retain_tool_network(&mut self, names: &[&str]) {
        let tools: Vec<_> = self
            .tools
            .iter()
            .filter(|tool| names.contains(&tool.name.as_str()))
            .collect();
        self.accounts
            .retain(|name, _| tools.iter().any(|tool| tool.permits_account(name)));
        self.public_origins.retain(|origin| {
            tools.iter().any(|tool| {
                tool.network
                    .as_ref()
                    .is_none_or(|net| net.public_origins.contains(origin))
            })
        });
    }
}

pub struct BuiltApp {
    pub artifact: Vec<u8>,
    pub manifest: Manifest,
}

pub(crate) enum Invocation<'a> {
    Tool(usize, Value),
    WorkflowTool(usize, Value),
    AccountHealth(&'a str, Option<&'a str>),
    Workflow(&'a str, Value),
    Webhook(&'a str, Value),
}

pub(crate) const WORKERD: &str = "workerd";

pub(crate) struct Executable<'a> {
    artifact: Cow<'a, [u8]>,
    manifest: Arc<Manifest>,
}

pub(crate) type WorkerdBuild = Executable<'static>;

impl WorkerdBuild {
    pub(crate) fn restore(build: VerifiedBuild) -> Result<Self> {
        let (runtime, artifact, manifest) = build.executable();
        if runtime != WORKERD {
            return Err(RunnerError::Invalid("build runtime"));
        }
        let manifest =
            serde_json::from_str(&manifest).map_err(|_| RunnerError::Invalid("app manifest"))?;
        let manifest = Arc::new(Runner::prepare_manifest(manifest)?);
        Ok(Self {
            artifact: Cow::Owned(artifact),
            manifest,
        })
    }

    pub(crate) fn manifest(&self) -> &Arc<Manifest> {
        &self.manifest
    }
}

#[derive(Clone)]
pub struct Runner {
    programs: Arc<Programs>,
    slots: Arc<Semaphore>,
    callers: Arc<Semaphore>,
}

pub(crate) struct Admission {
    runner: Runner,
    _caller: OwnedSemaphorePermit,
    _sandbox: OwnedSemaphorePermit,
}

impl Runner {
    pub fn open(asset_directory: &Path, profile_directory: &Path) -> Result<Self> {
        Ok(Self {
            programs: Arc::new(Programs::open(asset_directory, profile_directory)?),
            slots: Arc::new(Semaphore::new(MAX_SANDBOXES)),
            callers: Arc::new(Semaphore::new(MAX_CALLERS)),
        })
    }

    pub async fn build(&self, files: &[SourceFile]) -> Result<BuiltApp> {
        let artifact = self.compile(files).await?;
        let manifest = self.inspect(&artifact).await?;
        Ok(BuiltApp { artifact, manifest })
    }

    async fn compile(&self, files: &[SourceFile]) -> Result<Vec<u8>> {
        let _admission = self.reserve(COMPILE_LIMIT).await?;
        let stage = Scratch::new()?;
        let source = stage.dir("source")?;
        write_files(files, &source)?;
        let sdk = source.join("node_modules/@runtap/sdk");
        fs::create_dir_all(&sdk)?;
        for (name, contents) in SDK_SOURCES {
            fs::write(sdk.join(name), contents)?;
        }
        fs::write(
            source.join(".runtap-entry.mjs"),
            include_bytes!("entry.mjs"),
        )?;

        let mut command = process::command(&self.programs.esbuild, &source, None)?;
        command.stdout(Stdio::piped()).stderr(Stdio::piped()).args([
            ".runtap-entry.mjs",
            "--bundle",
            "--platform=browser",
            "--target=es2022",
            "--conditions=workerd",
            "--format=esm",
            "--log-level=error",
            "--log-limit=3",
            "--color=false",
        ]);
        let mut child = process::spawn(command)?;
        let stdout = child.stdout.take().ok_or(RunnerError::Protocol)?;
        let stderr = child.stderr.take().ok_or(RunnerError::Protocol)?;
        let result = timeout(COMPILE_LIMIT, async {
            async fn read_pipe(
                pipe: impl tokio::io::AsyncRead + Unpin,
                limit: u64,
            ) -> io::Result<Vec<u8>> {
                let mut bytes = Vec::new();
                pipe.take(limit).read_to_end(&mut bytes).await?;
                Ok(bytes)
            }
            let (artifact, diagnostic) = tokio::try_join!(
                read_pipe(stdout, BUNDLE_LIMIT as u64 + 1),
                read_pipe(stderr, 4096)
            )?;
            if artifact.len() > BUNDLE_LIMIT {
                return Err(RunnerError::Invalid("bundled app size"));
            }
            let status = child.wait().await?;
            if !status.success() {
                let mut detail = String::from_utf8_lossy(&diagnostic).into_owned();
                detail.retain(|c| !c.is_control() || c == '\n');
                if detail.trim().is_empty() {
                    detail = process::exit_detail(status);
                }
                return Err(RunnerError::BuildFailed(detail));
            }
            Ok(artifact)
        })
        .await;
        process::stop(&mut child).await;
        result.map_err(|_| RunnerError::Deadline)?
    }

    pub(crate) async fn admit(&self) -> Result<Admission> {
        self.reserve(INVOCATION_LIMIT).await
    }

    async fn reserve(&self, deadline: Duration) -> Result<Admission> {
        let caller = self
            .callers
            .clone()
            .try_acquire_owned()
            .map_err(|_| RunnerError::Busy)?;
        let sandbox = timeout(deadline, self.slots.clone().acquire_owned())
            .await
            .map_err(|_| RunnerError::Busy)?
            .map_err(|_| RunnerError::Protocol)?;
        Ok(Admission {
            runner: self.clone(),
            _caller: caller,
            _sandbox: sandbox,
        })
    }

    pub async fn inspect(&self, artifact: &[u8]) -> Result<Manifest> {
        let value = self
            .admit()
            .await?
            .run(artifact, json!({"operation":"inspect"}), None, None)
            .await?;
        let manifest =
            serde_json::from_value(value).map_err(|_| RunnerError::Invalid("app manifest"))?;
        let mut manifest = Self::prepare_manifest(manifest)?;
        manifest.artifact_digest = Some(Sha256::digest(artifact).into());
        Ok(manifest)
    }

    fn prepare_manifest(mut manifest: Manifest) -> Result<Manifest> {
        validate_manifest(&manifest)?;
        for account in manifest.accounts.values_mut() {
            account.origin = url::Url::parse(&account.origin)
                .map_err(|_| RunnerError::Invalid("OAuth API origin"))?
                .origin()
                .ascii_serialization();
            account.provider = if let Some(oauth) = &mut account.oauth {
                Some(oauth.prepare(&account.origin)?)
            } else {
                account
                    .authorization
                    .as_deref()
                    .filter(|s| s.starts_with("path:"))
                    .map(|scheme| format!("{}#{scheme}", account.origin))
            };
        }
        Ok(manifest)
    }

    pub(crate) async fn check_approval(
        &self,
        build: &WorkerdBuild,
        tool: &str,
        input: &Value,
    ) -> Result<ApprovalDecision> {
        let value = self
            .admit()
            .await?
            .run(
                &build.artifact,
                json!({"operation":"approval", "tool":tool, "input":input}),
                None,
                None,
            )
            .await?;
        serde_json::from_value(value).map_err(|_| RunnerError::Invalid("approval decision"))
    }

    pub async fn invoke(
        &self,
        artifact: &[u8],
        manifest: &Manifest,
        caller: Caller,
        tool: &str,
        input: Value,
        capabilities: Arc<dyn Capabilities>,
    ) -> Result<Value> {
        if manifest.artifact_digest != Some(Sha256::digest(artifact).into()) {
            return Err(RunnerError::Invalid("app manifest for artifact"));
        }
        let index = manifest
            .tools
            .iter()
            .position(|entry| entry.name == tool)
            .ok_or(RunnerError::Invalid("tool name"))?;
        let build = Executable {
            artifact: Cow::Borrowed(artifact),
            manifest: Arc::new(manifest.clone()),
        };
        self.admit()
            .await?
            .execute(
                &build,
                Invocation::Tool(index, input),
                Some((caller, capabilities)),
                None,
            )
            .await
    }
}

impl Admission {
    pub(crate) async fn execute(
        self,
        build: &Executable<'_>,
        invocation: Invocation<'_>,
        authority: Option<(Caller, Arc<dyn Capabilities>)>,
        prompt: Option<crate::elicitation::FormClock>,
    ) -> Result<Value> {
        let manifest = &build.manifest;
        let mut entry = broker::Entry::Restricted;
        let workflow_tool = matches!(invocation, Invocation::WorkflowTool(..));
        let mut command = match invocation {
            Invocation::Tool(index, input) | Invocation::WorkflowTool(index, input) => {
                let tool = manifest
                    .tools
                    .get(index)
                    .ok_or(RunnerError::Invalid("tool name"))?;
                entry = broker::Entry::Tool(index);
                json!({"operation":"call", "tool":tool.name, "input":input})
            }
            Invocation::AccountHealth(slot, account) => {
                if !manifest
                    .accounts
                    .get(slot)
                    .is_some_and(|slot| slot.health && slot.many == account.is_some())
                {
                    return Err(RunnerError::Invalid("account health manifest"));
                }
                let mut command = json!({"operation":"accountHealth","slot":slot});
                if let Some(account) = account {
                    command["account"] = json!(account);
                }
                command
            }
            Invocation::Workflow(name, attempt) => {
                if !manifest.workflows.contains_key(name) {
                    return Err(RunnerError::Invalid("workflow manifest"));
                }
                json!({"operation":"workflow","workflow":name,"attempt":attempt})
            }
            Invocation::Webhook(name, invocation) => {
                if !manifest.webhooks.contains_key(name) {
                    return Err(RunnerError::Invalid("webhook manifest"));
                }
                entry = broker::Entry::Webhook;
                json!({"operation":"webhook","name":name,"invocation":invocation})
            }
        };
        let authority = if let Some((caller, capabilities)) = authority {
            let lease = process::random_id()?;
            command["caller"] = json!(caller);
            command["lease"] = json!(lease);
            Some(broker::Authority::new(
                lease,
                caller,
                manifest.clone(),
                entry,
                capabilities,
            ))
        } else {
            None
        };
        match self.run(&build.artifact, command, authority, prompt).await {
            Err(RunnerError::NonRetryable) if !workflow_tool => Err(RunnerError::InvocationFailed),
            result => result,
        }
    }

    async fn run(
        self,
        artifact: &[u8],
        command: Value,
        authority: Option<broker::Authority>,
        prompt: Option<crate::elicitation::FormClock>,
    ) -> Result<Value> {
        let duration = if command["operation"] == "webhook" {
            WEBHOOK_LIMIT
        } else {
            INVOCATION_LIMIT
        };
        let timer = tokio::time::sleep(duration);
        let deadline = async {
            match prompt {
                Some(clock) => clock.deadline(duration).await,
                None => timer.await,
            }
        };
        self.runner
            .run_worker(artifact, None, command, authority, deadline)
            .await
    }
}

impl Runner {
    pub(crate) async fn run_program(
        &self,
        script: &str,
        tools: &[String],
        capabilities: Arc<dyn Capabilities>,
        deadline: impl Future<Output = ()> + Send,
    ) -> Result<Value> {
        let lease = process::random_id()?;
        let command = json!({"lease":lease, "tools":tools});
        self.run_worker(
            include_bytes!("program.mjs"),
            Some(script),
            command,
            Some(broker::Authority::program(lease, capabilities)),
            deadline,
        )
        .await
    }

    async fn run_worker(
        &self,
        artifact: &[u8],
        program: Option<&str>,
        command: Value,
        authority: Option<broker::Authority>,
        deadline: impl Future<Output = ()> + Send,
    ) -> Result<Value> {
        if artifact.is_empty() || artifact.len() > BUNDLE_LIMIT {
            return Err(RunnerError::Invalid("bundled app size"));
        }
        let body = serde_json::to_vec(&command).map_err(|_| RunnerError::Protocol)?;
        let tool_call = command["operation"] == "call";
        let webhook = command["operation"] == "webhook";
        let limit = if command["operation"] == "workflow" || webhook {
            REPLY_LIMIT
        } else {
            broker::REQUEST_LIMIT
        };
        if body.len() > limit {
            return Err(RunnerError::Invalid("invocation size"));
        }

        let stage = Scratch::new()?;
        let source = stage.dir("source")?;
        let ipc = stage.dir("ipc")?;
        fs::write(source.join("worker.mjs"), artifact)?;
        let config = match program {
            Some(script) => {
                fs::write(
                    source.join("source.mjs"),
                    format!("export default async function (tools) {{\n{script}\n}}"),
                )?;
                include_bytes!("program.capnp").as_slice()
            }
            None => include_bytes!("runtime.capnp").as_slice(),
        };
        fs::write(source.join("runtime.capnp"), config)?;
        let broker_socket = ipc.join("broker.sock");
        let _broker = if let Some(authority) = authority {
            Some(broker::Server::start(&broker_socket, authority)?)
        } else {
            None
        };
        let app_socket = ipc.join("app.sock");
        let listener = UnixListener::bind(&app_socket)?;
        let channel = UnixStream::connect(&app_socket).await?;
        fs::remove_file(&app_socket)?;
        let mut command = process::command(&self.programs.workerd, &source, Some(&ipc))?;
        #[cfg(target_os = "linux")]
        if program.is_some() {
            process::limit_program_memory(&mut command);
        }
        let listener_fd = process::pass_listener(&mut command, listener);
        command
            .args(["serve", "runtime.capnp", "--socket-fd"])
            .arg(format!("app={listener_fd}"))
            .arg("-e")
            .arg(format!("broker=unix:{}", broker_socket.display()));
        let mut child = process::spawn(command)?;
        let process_id = child.id();
        let exchange = async {
            let (mut client, connection) = http1::handshake(TokioIo::new(channel))
                .await
                .map_err(|_| RunnerError::Protocol)?;
            tokio::spawn(async move {
                let _ = connection.await;
            });
            let invocation = Request::post("/run")
                .header(header::HOST, "runtap.worker.internal")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Full::new(Bytes::from(body)))
                .map_err(|_| RunnerError::Protocol)?;
            let response = client
                .send_request(invocation)
                .await
                .map_err(|_| RunnerError::Protocol)?;
            let retry = response.headers().get("runtap-retry");
            match response.status().as_u16() {
                200 => {}
                status @ (400 | 403 | 404 | 429) => return Err(RunnerError::Provider(status)),
                502 if tool_call && retry.is_some_and(|value| value == "never") => {
                    return Err(RunnerError::NonRetryable);
                }
                _ => return Err(RunnerError::InvocationFailed),
            }
            let bytes = Limited::new(response.into_body(), REPLY_LIMIT)
                .collect()
                .await
                .map_err(|_| RunnerError::Protocol)?
                .to_bytes();
            #[derive(Deserialize)]
            #[serde(deny_unknown_fields)]
            struct Reply {
                value: Value,
            }
            serde_json::from_slice::<Reply>(&bytes)
                .map(|reply| reply.value)
                .map_err(|_| RunnerError::Protocol)
        };
        let result = tokio::select! {
            _ = deadline => Err(RunnerError::Deadline),
            _ = process::program_memory_budget(process_id), if program.is_some() => Err(RunnerError::ProgramMemory),
            result = exchange => result,
        };
        let stopped = if matches!(result, Err(RunnerError::Protocol)) {
            timeout(Duration::from_millis(100), child.wait())
                .await
                .ok()
                .and_then(std::result::Result::ok)
        } else {
            None
        };
        process::stop(&mut child).await;
        match stopped {
            Some(status) => Err(RunnerError::WorkerStopped(process::exit_detail(status))),
            None => result,
        }
    }
}

fn write_files(files: &[SourceFile], dir: &Path) -> Result<()> {
    if files.is_empty()
        || files.len() > MAX_SOURCE_FILES
        || !files.iter().any(|file| file.path == "app.ts")
    {
        return Err(RunnerError::Invalid("app.ts source"));
    }
    let mut total = 0usize;
    let mut seen = HashSet::new();
    for file in files {
        if !seen.insert(file.path.to_lowercase())
            || !portable_source_path(&file.path, |part| {
                !part.eq_ignore_ascii_case("node_modules")
                    && !part.eq_ignore_ascii_case(".runtap-entry.mjs")
            })
        {
            return Err(RunnerError::Invalid("source path"));
        }
        total = total.saturating_add(file.bytes.len());
        if total > MAX_SOURCE_BYTES {
            return Err(RunnerError::Invalid("source size"));
        }
        write_file(dir, file)?;
    }
    Ok(())
}

fn validate_manifest(manifest: &Manifest) -> Result<()> {
    let mut names = HashSet::new();
    if manifest.tools.len() > 512
        || !manifest.tools.iter().all(|tool| {
            valid_name(&tool.name)
                && names.insert(&tool.name)
                && tool.network.as_ref().is_none_or(|net| {
                    let mut slots = HashSet::new();
                    let mut origins = HashSet::new();
                    net.accounts
                        .iter()
                        .all(|slot| manifest.accounts.contains_key(slot) && slots.insert(slot))
                        && net.public_origins.iter().all(|origin| {
                            manifest.public_origins.contains(origin) && origins.insert(origin)
                        })
                })
                && (tool.input.is_object() || tool.input.is_boolean())
                && (tool.approval_policy.is_none() || tool.approval == Some(true))
        })
        || manifest.schedules.len() > 32
        || !manifest
            .schedules
            .iter()
            .all(|(name, schedule)| valid_name(name) && schedule.valid(&manifest.tools))
        || manifest.events.len() > 32
        || !manifest.events.iter().all(|(name, definition)| {
            valid_name(name)
                && name.len() <= 64
                && definition
                    .description
                    .as_ref()
                    .is_none_or(|text| text.len() <= 500)
                && jsonschema::options()
                    .offline()
                    .build(&definition.payload)
                    .is_ok()
                && definition.filters.len() <= 16
                && definition.filters.iter().all(|(name, schema)| {
                    valid_name(name) && jsonschema::options().offline().build(schema).is_ok()
                })
        })
        || manifest.accounts.len() > 128
        || manifest.webhooks.len() > 64
        || !manifest.webhooks.iter().all(|(name, definition)| {
            valid_name(name)
                && manifest
                    .accounts
                    .get(&definition.account)
                    .is_some_and(|slot| !slot.many)
                && definition.setup.as_ref().is_none_or(|setup| {
                    !setup.instructions.is_empty() && setup.instructions.len() <= 4000
                })
                && [&definition.config, &definition.state]
                    .iter()
                    .all(|schema| jsonschema::options().offline().build(schema).is_ok())
        })
        || manifest.workflows.len() > 128
        || !manifest.workflows.iter().all(|(name, definition)| {
            valid_name(name)
                && definition
                    .description
                    .as_ref()
                    .is_none_or(|value| value.len() <= 500)
                && std::iter::once(&definition.input)
                    .chain(definition.output.iter())
                    .all(|schema| jsonschema::options().offline().build(schema).is_ok())
        })
        || manifest.public_origins.len() > 128
        || !manifest.accounts.iter().all(|(name, account)| {
            valid_name(name)
                && broker::is_origin(&account.origin)
                && account.purpose.as_deref().is_none_or(|purpose| {
                    !purpose.is_empty()
                        && purpose.trim() == purpose
                        && purpose.chars().count() <= 96
                        && !purpose.chars().any(char::is_control)
                })
                && match account.authorization.as_deref() {
                    None | Some("Bearer") => true,
                    Some("Bot") => account.oauth.is_none(),
                    Some(scheme) => {
                        account.oauth.is_none()
                            && scheme.strip_prefix("path:").is_some_and(valid_path_prefix)
                    }
                }
        })
        || !manifest
            .public_origins
            .iter()
            .all(|url| broker::is_origin(url))
    {
        return Err(RunnerError::Invalid("app manifest"));
    }
    Ok(())
}

pub(crate) fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 128
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'))
}

#[cfg(test)]
mod tool_network_tests {
    use super::*;
    use crate::{apps::runtime::effect, jobs::Effect};

    fn mixed() -> Manifest {
        serde_json::from_value(json!({
            "accounts":{
                "reader":{"scope":"personal","origin":"https://read.example"},
                "writer":{"scope":"app","origin":"https://write.example"}
            },
            "migrations":[], "skills":{},
            "publicOrigins":["https://public.example","https://other.example"],
            "tools":[
                {"name":"cache","input":true,"network":{"accounts":[],"publicOrigins":[]}},
                {"name":"search","input":true,"network":{"accounts":[],"publicOrigins":["https://public.example"]}},
                {"name":"profile","input":true,"network":{"accounts":["reader"],"publicOrigins":[]}},
                {"name":"send","input":true,"network":{"accounts":["writer"],"publicOrigins":[]}},
                {"name":"all","input":true}
            ]
        })).unwrap()
    }

    #[test]
    fn declared_schedule_inputs_must_fit_the_job_store() {
        let mut app = mixed();
        let declaration = |n| {
            serde_json::from_value(json!({
                "tool":"cache", "input":{"text":"a".repeat(n)}, "run_as":"app",
                "cadence":{"every_seconds":3600}
            }))
            .unwrap()
        };
        app.schedules
            .insert("daily".into(), declaration(230 * 1024));
        validate_manifest(&app).unwrap();
        app.schedules
            .insert("daily".into(), declaration(250 * 1024));
        assert!(validate_manifest(&app).is_err());
    }

    #[test]
    fn custom_account_purpose_is_short_display_text() {
        let mut manifest = mixed();
        for (text, valid) in [
            ("Read mail", true),
            ("", false),
            (" Read", false),
            ("Send\nmail", false),
            (&"中".repeat(96), true),
            (&"a".repeat(97), false),
        ] {
            manifest.accounts.get_mut("reader").unwrap().purpose = Some(text.to_owned());
            assert_eq!(validate_manifest(&manifest).is_ok(), valid);
        }
    }

    #[test]
    fn reviews_and_recovery_follow_only_the_selected_tools_and_identity() {
        let manifest = mixed();
        validate_manifest(&manifest).unwrap();
        for (index, personal, shared) in [
            (0, Effect::Local, Effect::Local),
            (1, Effect::External, Effect::External),
            (2, Effect::External, Effect::Local),
            (3, Effect::External, Effect::External),
            (4, Effect::External, Effect::External),
        ] {
            assert_eq!(effect(&manifest, &manifest.tools[index], true), personal);
            assert_eq!(effect(&manifest, &manifest.tools[index], false), shared);
        }
        let mut review = manifest.clone();
        review.retain_tool_network(&["cache", "search", "send"]);
        assert_eq!(review.accounts.keys().collect::<Vec<_>>(), ["writer"]);
        assert_eq!(review.public_origins, ["https://public.example"]);
    }

    #[test]
    fn workflow_control_is_an_independent_effect() {
        let mut manifest = mixed();
        manifest.accounts.clear();
        manifest.public_origins.clear();
        manifest.workflows.insert(
            "report".into(),
            WorkflowDefinition {
                input: json!(true),
                output: None,
                description: None,
            },
        );
        let mut tool = manifest.tools[4].clone();
        assert_eq!(effect(&manifest, &tool, true), Effect::External);
        assert!(tool.can_change_workflows(&manifest));
        tool.read_only = true;
        assert_eq!(effect(&manifest, &tool, true), Effect::Local);
        assert!(!tool.can_change_workflows(&manifest));
        let local = &manifest.tools[0];
        assert_eq!(effect(&manifest, local, true), Effect::Local);
        assert!(!local.can_change_workflows(&manifest));
    }

    #[test]
    fn network_can_only_narrow_the_manifest() {
        let mut invalid = mixed();
        let scoped = invalid.tools[0].network.as_mut().unwrap();
        scoped.accounts.push("unknown".into());
        assert!(validate_manifest(&invalid).is_err());
        let mut invalid = mixed();
        let scoped = invalid.tools[0].network.as_mut().unwrap();
        scoped.public_origins.push("https://private.example".into());
        assert!(validate_manifest(&invalid).is_err());
    }
}
