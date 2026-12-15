mod deploy_ci;
mod lifecycle;

use axum::{
    Json, Router,
    extract::{DefaultBodyLimit, Path, Query, State},
    http::{HeaderMap, HeaderValue, StatusCode, header::RETRY_AFTER},
    response::{IntoResponse, Response},
    routing::{get, post, put},
};
use base64::{Engine, engine::general_purpose::STANDARD};
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::{
    access::{AccountError, DeployToken, Principal, Publication},
    runner::RunnerError,
    service::{
        HostState,
        api::{ApiError, Reply, blocking},
    },
};

use super::{
    AppSummary, Editor, SourceFile, StoreError, Version,
    deployment::{Activation, DeploymentBase},
    runtime::{
        DeploymentInput, InvocationError, InvokeAs, PROVIDER_GONE_GUIDANCE, RUNNER_BUSY_GUIDANCE,
        RUNNER_DEADLINE_GUIDANCE, provider_retry_guidance,
    },
    valid_app_id,
};

impl From<StoreError> for ApiError {
    fn from(error: StoreError) -> Self {
        match error {
            StoreError::NotFound(_) => Self::not_found(),
            StoreError::AlreadyExists => Self(StatusCode::CONFLICT, "That app already exists."),
            StoreError::Migration { .. } => Self(
                StatusCode::UNPROCESSABLE_ENTITY,
                "A database migration failed. Check the SQL against the app’s current schema.",
            ),
            StoreError::IncompatibleMigrations => Self(
                StatusCode::CONFLICT,
                "The retained version requires a different database schema.",
            ),
            StoreError::StaleVersion => Self(
                StatusCode::CONFLICT,
                "The active build changed. Reload this app.",
            ),
            StoreError::StaleSource => Self(
                StatusCode::CONFLICT,
                "The working source changed. Reopen this app.",
            ),
            StoreError::StaleReview => Self(
                StatusCode::CONFLICT,
                "The activation review changed. Open a new review.",
            ),
            StoreError::ScheduleConflict(reason) => Self(StatusCode::CONFLICT, reason),
            StoreError::Invalid(_) => {
                Self(StatusCode::BAD_REQUEST, "Invalid app source or identity.")
            }
            error if error.busy() => Self(
                StatusCode::SERVICE_UNAVAILABLE,
                "This app is running work. Try again when it finishes.",
            ),
            _ => Self::internal(),
        }
    }
}

impl From<AccountError> for ApiError {
    fn from(error: AccountError) -> Self {
        match error {
            AccountError::ChooseAccount => Self(
                StatusCode::CONFLICT,
                "Choose one personal account for this app before requesting a review.",
            ),
            AccountError::OutsideConnection => Self(
                StatusCode::FORBIDDEN,
                "Allow this personal account for the agent in Connections, then request review again.",
            ),
            AccountError::StaleApproval => Self(
                StatusCode::CONFLICT,
                "A reviewed personal account changed or is unavailable. Restore its link if the credential is unchanged. Otherwise request fresh approval with the current account.",
            ),
            AccountError::Forbidden => Self::not_found(),
            AccountError::Invalid => Self(StatusCode::BAD_REQUEST, "Invalid account settings."),
            AccountError::Locked => Self(StatusCode::LOCKED, "The account vault is locked."),
            AccountError::AppExists => StoreError::AlreadyExists.into(),
            _ => Self::internal(),
        }
    }
}

impl From<InvocationError> for ApiError {
    fn from(error: InvocationError) -> Self {
        match error {
            InvocationError::Forbidden | InvocationError::Account(AccountError::Forbidden) => {
                Self::not_found()
            }
            InvocationError::Undeployed => {
                Self(StatusCode::CONFLICT, "Deploy the app before using it.")
            }
            InvocationError::Account(AccountError::Locked) => {
                Self(StatusCode::LOCKED, "The account vault is locked.")
            }
            InvocationError::Account(AccountError::MissingLink) => Self(
                StatusCode::CONFLICT,
                "Link the required provider account before calling this tool.",
            ),
            InvocationError::Account(AccountError::StaleApproval) => Self(
                StatusCode::CONFLICT,
                "A reviewed account changed. Restore its link if the credential is unchanged. Otherwise request a new run with the current account.",
            ),
            InvocationError::Account(AccountError::Reconnect) => Self(
                StatusCode::CONFLICT,
                "Check this app’s account links. The account owner can reconnect if offered or connect a new account.",
            ),
            InvocationError::Account(AccountError::ProviderUnavailable)
            | InvocationError::Network(_) => Self(
                StatusCode::BAD_GATEWAY,
                "The provider is unavailable. Check the provider connection and retry.",
            ),
            InvocationError::ProviderStatus { status: 400, .. } => Self(
                StatusCode::BAD_REQUEST,
                "The provider rejected the input. Check the fields and identifiers.",
            ),
            InvocationError::ProviderStatus {
                status: 401 | 403, ..
            } => Self(
                StatusCode::FORBIDDEN,
                "The provider denied access. Check the linked account and its permissions.",
            ),
            InvocationError::ProviderStatus { status: 404, .. } => Self(
                StatusCode::NOT_FOUND,
                "The provider resource could not be found. Check the input and account access.",
            ),
            InvocationError::ProviderStatus { status: 410, .. } => {
                Self(StatusCode::GONE, PROVIDER_GONE_GUIDANCE)
            }
            InvocationError::ProviderStatus { status: 503, .. } => Self(
                StatusCode::SERVICE_UNAVAILABLE,
                "The provider is temporarily unavailable. Retry later.",
            ),
            InvocationError::ProviderStatus { status: 429, .. } => Self(
                StatusCode::TOO_MANY_REQUESTS,
                "The provider is rate limiting this tool. Retry later.",
            ),
            InvocationError::ProviderStatus { .. } => Self(
                StatusCode::BAD_GATEWAY,
                "The provider rejected the request. Check the input, permissions, and Activity.",
            ),
            InvocationError::Input => Self(
                StatusCode::BAD_REQUEST,
                "The input does not match the tool schema.",
            ),
            InvocationError::ApprovalDenied => Self(
                StatusCode::FORBIDDEN,
                "The app's approval rule denied this input.",
            ),
            InvocationError::ApprovalRequired => Self(
                StatusCode::CONFLICT,
                "This tool requires review. Run it from the Runtap dashboard.",
            ),
            InvocationError::Store(error) => Self::from(error),
            InvocationError::Runner(RunnerError::Busy) => {
                Self(StatusCode::SERVICE_UNAVAILABLE, RUNNER_BUSY_GUIDANCE)
            }
            InvocationError::Runner(RunnerError::Deadline) => {
                Self(StatusCode::GATEWAY_TIMEOUT, RUNNER_DEADLINE_GUIDANCE)
            }
            InvocationError::Runner(_) => Self(
                StatusCode::UNPROCESSABLE_ENTITY,
                "The isolated app could not complete the request.",
            ),
            _ => Self::internal(),
        }
    }
}

#[derive(Deserialize)]
struct Create {
    id: String,
}

#[derive(Serialize, Deserialize)]
struct File {
    path: String,
    base64: String,
}

#[derive(Serialize, Deserialize)]
struct Source {
    revision: Option<String>,
    files: Vec<File>,
    #[serde(skip_serializing_if = "Option::is_none")]
    git_commit: Option<String>,
}

pub(crate) fn routes() -> Router<HostState> {
    Router::new()
        .merge(deploy_ci::routes())
        .merge(lifecycle::routes())
        .route("/api/apps", get(list).post(create))
        .route(
            "/api/apps/{id}",
            put(create_checkout).layer(DefaultBodyLimit::max(super::GIT_UPLOAD_LIMIT)),
        )
        .route("/api/apps/{id}/copy", post(copy))
        .route(
            "/api/apps/{id}/deploy",
            post(deploy).layer(DefaultBodyLimit::max(super::GIT_UPLOAD_LIMIT)),
        )
        .route("/api/apps/{id}/manifest", get(manifest))
        .route("/api/apps/{id}/active", post(activate))
        .route("/api/apps/{id}/activation-review", post(approve_activation))
        .route("/api/apps/{id}/versions", get(versions))
        .route(
            "/api/apps/{id}/tools/{tool}",
            post(invoke).layer(DefaultBodyLimit::max(4 * 1024 * 1024)),
        )
        .route(
            "/api/apps/{id}/source",
            get(read_source)
                .put(write_source)
                .layer(DefaultBodyLimit::max(8 * 1024 * 1024)),
        )
}

#[derive(Deserialize)]
struct ListOptions {
    #[serde(default)]
    connections: bool,
}

fn read_app(
    state: &HostState,
    options: &ListOptions,
    id: &str,
) -> super::Result<(AppSummary, Option<super::manifest::Requirements>)> {
    let summary = state.apps.get(id)?;
    let requirements = match &summary.active {
        Some(active) if options.connections => state
            .apps
            .active_manifest(id)?
            .filter(|(version, _)| version == &active.digest)
            .map(|(_, requirements)| requirements),
        _ => None,
    };
    Ok((summary, requirements))
}

#[derive(Serialize)]
struct Listing {
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    integration: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    connection: Option<super::manifest::Connections>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    without_account: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    instance_entry: Option<String>,
    #[serde(flatten)]
    summary: AppSummary,
    editable: bool,
    owned: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    name: Option<String>,
}

fn listing(
    state: &HostState,
    actor: &Principal,
    options: &ListOptions,
    access: crate::access::AppAccess,
) -> Reply<Listing> {
    let app = read_app(state, options, &access.id)?;
    visible_listing(state, actor, options, access, app)
}

fn visible_listing(
    state: &HostState,
    actor: &Principal,
    options: &ListOptions,
    access: crate::access::AppAccess,
    (mut summary, requirements): (AppSummary, Option<super::manifest::Requirements>),
) -> Reply<Listing> {
    let integration = summary.catalog.is_some() && !summary.page;
    let mut instance_entry = None;
    if !access.editable {
        summary.copied_from = None;
        if let Some(release) = summary.catalog.take()
            && integration
            && (options.connections || release.feed == "local")
            && crate::catalog::suggested().as_ref() == Some(&release.feed)
        {
            instance_entry = Some(release.entry);
        }
    }
    let mut without_account = Vec::new();
    let connection = if let (Some(active), Some(requirements)) = (&summary.active, requirements) {
        let mut connection = requirements.resolve(
            &state.accounts,
            crate::access::Caller::User(actor),
            &summary.id,
            &active.digest,
            super::manifest::ConnectionView::Summary {
                editable: access.editable,
            },
        )?;
        if integration {
            without_account = requirements
                .account_free_reads()
                .into_iter()
                .map(str::to_owned)
                .collect();
        } else {
            connection.tools.clear();
        }
        Some(connection)
    } else {
        None
    };
    Ok(Listing {
        integration,
        connection,
        without_account,
        instance_entry,
        summary,
        editable: access.editable,
        owned: access.owned,
        name: access.name,
    })
}

#[derive(Serialize)]
#[serde(untagged)]
enum DirectoryEntry {
    Available(Box<Listing>),
    Unavailable {
        id: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        name: Option<String>,
        unavailable: bool,
    },
}

async fn list(
    State(state): State<HostState>,
    actor: Principal,
    Query(options): Query<ListOptions>,
) -> Reply<Json<Vec<DirectoryEntry>>> {
    blocking(move || {
        let mut apps = Vec::new();
        for access in state.accounts.native_apps(&actor)? {
            let app = match read_app(&state, &options, &access.id) {
                Ok(app) => app,
                Err(StoreError::NotFound(_)) => continue,
                Err(StoreError::Sql(_) | StoreError::Io(_) | StoreError::Manifest(_)) => {
                    apps.push(DirectoryEntry::Unavailable {
                        id: access.id,
                        name: access.name,
                        unavailable: true,
                    });
                    continue;
                }
                Err(error) => return Err(error.into()),
            };
            match visible_listing(&state, &actor, &options, access, app) {
                Ok(app) => apps.push(DirectoryEntry::Available(Box::new(app))),
                Err(ApiError(StatusCode::NOT_FOUND, _)) => {}
                Err(error) => return Err(error),
            }
        }
        Ok(Json(apps))
    })
    .await
}

async fn create(
    State(state): State<HostState>,
    actor: Principal,
    Json(input): Json<Create>,
) -> Reply<(StatusCode, Json<AppSummary>)> {
    if !valid_app_id(&input.id) {
        return Err(ApiError(StatusCode::BAD_REQUEST, "Use a valid app ID."));
    }
    let summary = publish_app(&state, &actor, &input.id, NewApp::Empty).await?;
    Ok((StatusCode::CREATED, Json(summary)))
}

async fn copy(
    State(state): State<HostState>,
    actor: Principal,
    Path(source): Path<String>,
    Json(input): Json<Create>,
) -> Reply<(StatusCode, Json<Listing>)> {
    let summary = publish_app(&state, &actor, &input.id, NewApp::Copy(source)).await?;
    Ok((
        StatusCode::CREATED,
        Json(Listing {
            integration: false,
            connection: None,
            without_account: Vec::new(),
            instance_entry: None,
            summary,
            editable: true,
            owned: true,
            name: None,
        }),
    ))
}

pub(crate) enum NewApp {
    Empty,
    Copy(String),
    Source(
        Vec<SourceFile>,
        super::Build,
        Option<crate::catalog::Release>,
    ),
    Checkout(Vec<SourceFile>, super::Build, String),
}

pub(crate) async fn publish_app(
    state: &HostState,
    actor: &Principal,
    id: &str,
    app: NewApp,
) -> Reply<AppSummary> {
    let change = state.lock_app_lifecycle(id).await;
    let (state, actor, id) = (state.clone(), actor.clone(), id.to_owned());
    blocking(move || {
        let _change = change;
        let (source, prepared) = match app {
            NewApp::Copy(source) => {
                state.accounts.check_app_copy(&source, &id, &actor)?;
                let prepared = state.apps.prepare_copy(&source, &id)?;
                (Some(source), prepared)
            }
            other => {
                if state
                    .apps
                    .database_path_occupied(&id)
                    .map_err(|_| ApiError::internal())?
                    && !state.accounts.owns_app(&id, &actor)?
                {
                    return Err(ApiError::not_found());
                }
                let prepared = state.apps.prepare_app(&id, |staged| {
                    let (build, release) = match other {
                        NewApp::Source(files, build, release) => {
                            staged.replace_source(&id, None, &files)?;
                            (build, release)
                        }
                        NewApp::Checkout(files, build, commit) => {
                            staged.replace_git_source(&id, None, &files, &commit)?;
                            (build, None)
                        }
                        NewApp::Empty | NewApp::Copy(_) => return Ok(()),
                    };
                    let version =
                        staged.persist_build(&id, &build, None, release.as_ref(), None)?;
                    staged.activate_initial(&id, &version.digest)?;
                    Ok(())
                })?;
                (None, prepared)
            }
        };
        let outcome = state.accounts.publish_app(
            source.as_deref(),
            &id,
            prepared.stage(),
            &actor,
            || prepared.publish(),
            || prepared.discard(),
        );
        let summary = match outcome {
            Ok(result) => result?,
            Err(error) => {
                if state
                    .accounts
                    .publication_pending(&id, prepared.stage())
                    .unwrap_or(true)
                {
                    prepared.keep_for_recovery();
                }
                return Err(error.into());
            }
        };
        state.notify("apps");
        state.notify(format!("app:{id}"));
        Ok(summary)
    })
    .await
}

async fn read_source(
    State(state): State<HostState>,
    actor: Principal,
    Path(id): Path<String>,
) -> Reply<Json<Source>> {
    blocking(move || {
        if !state.accounts.can_edit(&id, &actor)? {
            return Err(ApiError::not_found());
        }
        let app = state.apps.get(&id)?;
        let files = if let Some(revision) = &app.source_revision {
            state
                .apps
                .source(&id, revision)?
                .into_iter()
                .map(|file| File {
                    path: file.path,
                    base64: STANDARD.encode(file.bytes),
                })
                .collect()
        } else {
            Vec::new()
        };
        let git_commit = app
            .source_revision
            .as_deref()
            .map(|revision| state.apps.git_commit(&id, revision))
            .transpose()?
            .flatten();
        Ok(Json(Source {
            revision: app.source_revision,
            files,
            git_commit,
        }))
    })
    .await
}

async fn write_source(
    State(state): State<HostState>,
    actor: Principal,
    Path(id): Path<String>,
    Json(input): Json<Source>,
) -> Reply<Json<serde_json::Value>> {
    blocking(move || save_source(&state, &actor, &id, input, None)).await
}

fn save_source(
    state: &HostState,
    actor: &Principal,
    id: &str,
    input: Source,
    token: Option<&DeployToken>,
) -> Reply<Json<serde_json::Value>> {
    if !state.accounts.can_edit(id, actor)? {
        return Err(ApiError::not_found());
    }
    let files = decode_files(input.files)?;
    let expected = input.revision.as_deref();
    let editor = Editor {
        accounts: &state.accounts,
        actor,
        publication: token.map(Publication::Stage),
    };
    let revision = state.apps.write_source(
        id,
        &files,
        Some(expected),
        input.git_commit.as_deref(),
        Some(editor),
    )?;
    state.events.publish("apps");
    state.events.publish(format!("app:{id}"));
    Ok(Json(json!({"revision":revision})))
}

fn decode_files(files: Vec<File>) -> Reply<Vec<SourceFile>> {
    files
        .into_iter()
        .map(|file| {
            let bytes = STANDARD
                .decode(file.base64)
                .map_err(|_| ApiError(StatusCode::BAD_REQUEST, "Invalid source file encoding."))?;
            Ok(SourceFile {
                path: file.path,
                bytes,
            })
        })
        .collect()
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Checkout {
    git_commit: String,
    files: Vec<File>,
}

async fn create_checkout(
    State(state): State<HostState>,
    actor: Principal,
    Path(id): Path<String>,
    Json(checkout): Json<Checkout>,
) -> Reply<(StatusCode, Json<Version>)> {
    if !valid_app_id(&id) {
        return Err(ApiError(StatusCode::BAD_REQUEST, "Use a valid app ID."));
    }
    let files = decode_files(checkout.files)?;
    let revision = super::source_digest(&files, Some(&checkout.git_commit))?;
    let runner = state.runtime()?.isolated_runner();
    let build = super::Build::compile(&runner, &files, revision).await?;
    let source = NewApp::Checkout(files, build, checkout.git_commit);
    let app = publish_app(&state, &actor, &id, source).await?;
    let version = app.active.ok_or_else(ApiError::internal)?;
    Ok((StatusCode::CREATED, Json(version)))
}

#[derive(Deserialize)]
#[serde(untagged, deny_unknown_fields)]
enum Deploy {
    Staged { revision: String },
    Checkout(Checkout),
}

impl Deploy {
    fn input(self) -> Reply<DeploymentInput> {
        Ok(match self {
            Self::Staged { revision } => DeploymentInput::Staged(revision),
            Self::Checkout(Checkout { git_commit, files }) => DeploymentInput::Checkout {
                commit: git_commit,
                files: decode_files(files)?,
            },
        })
    }
}

async fn deploy(
    State(state): State<HostState>,
    actor: Principal,
    Path(id): Path<String>,
    Json(input): Json<Deploy>,
) -> Reply<impl IntoResponse> {
    let runtime = state.runtime()?;
    let (version, base) = runtime
        .stage_deployment(&id, input.input()?, &actor, None)
        .await?;
    blocking(move || activation(&state, &actor, &id, &version.digest, Some(base), None)).await
}

async fn manifest(
    State(state): State<HostState>,
    actor: Principal,
    Path(id): Path<String>,
) -> Reply<Json<serde_json::Value>> {
    blocking(move || {
        if !state.accounts.can_use(&id, &actor)? {
            return Err(ApiError::not_found());
        }
        let (digest, mut manifest, page) = state
            .apps
            .active_manifest_record::<serde_json::Value>(&id, Some(super::page::ENTRY_FILE))?
            .ok_or(InvocationError::Undeployed)?;
        let requirements = super::manifest::Requirements::deserialize(&manifest)
            .map_err(|_| ApiError::internal())?;
        let connections = requirements.resolve(
            &state.accounts,
            crate::access::Caller::User(&actor),
            &id,
            &digest,
            super::manifest::ConnectionView::Detail {
                editable: state.accounts.can_edit(&id, &actor)?,
            },
        )?;
        if let Some(fields) = manifest.as_object_mut() {
            fields.insert("connections".into(), json!(connections.tools));
            if !connections.bot.is_empty() {
                fields.insert("bot".into(), json!(connections.bot));
            }
            if !connections.replacements.is_empty() {
                fields.insert("replacements".into(), json!(connections.replacements));
            }
            fields.remove("migrations");
            fields.insert("digest".into(), json!(digest));
            fields.insert("page".into(), json!(page));
        }
        Ok(Json(manifest))
    })
    .await
}

async fn invoke(
    State(state): State<HostState>,
    actor: Principal,
    Path((id, tool)): Path<(String, String)>,
    headers: HeaderMap,
    Json(input): Json<serde_json::Value>,
) -> Reply<Response> {
    let runtime = state.runtime()?;
    let version = headers
        .get("x-runtap-app-version")
        .map(|value| value.to_str().map(str::to_owned))
        .transpose()
        .map_err(|_| ApiError(StatusCode::BAD_REQUEST, "Invalid app version."))?;
    let outcome = runtime
        .invoke_at(&id, &tool, input, InvokeAs::User(actor), version)
        .await;
    state.notify("activity");
    state.notify(format!("app:{id}"));
    Ok(match outcome {
        Ok(value) => Json(value).into_response(),
        Err(error) => invocation_error_response(error),
    })
}

pub(crate) fn invocation_error_response(error: InvocationError) -> Response {
    match error {
        InvocationError::ProviderStatus {
            status,
            retry_after_seconds: Some(seconds),
        } => (
            ApiError::from(error).0,
            [(RETRY_AFTER, seconds.to_string())],
            Json(json!({"error": provider_retry_guidance(status, seconds)})),
        )
            .into_response(),
        _ => ApiError::from(error).into_response(),
    }
}

async fn versions(
    State(state): State<HostState>,
    actor: Principal,
    Path(id): Path<String>,
) -> Reply<Json<Vec<Version>>> {
    blocking(move || {
        if !state.accounts.can_edit(&id, &actor)? {
            return Err(ApiError::not_found());
        }
        Ok(Json(state.apps.versions(&id)?))
    })
    .await
}

#[derive(Deserialize)]
struct Activate {
    digest: String,
}

async fn activate(
    State(state): State<HostState>,
    actor: Principal,
    Path(id): Path<String>,
    Json(input): Json<Activate>,
) -> Reply<impl IntoResponse> {
    blocking(move || activation(&state, &actor, &id, &input.digest, None, None)).await
}

pub(crate) fn activation(
    state: &HostState,
    actor: &Principal,
    id: &str,
    digest: &str,
    base: Option<DeploymentBase>,
    token: Option<&DeployToken>,
) -> Reply<(StatusCode, HeaderMap, Json<Activation>)> {
    if !state.accounts.can_edit(id, actor)? {
        return Err(ApiError::not_found());
    }
    let base = match base {
        Some(base) => base,
        None => state.apps.deployment_base(id)?,
    };
    let jobs = state.jobs()?;
    let editor = Editor {
        accounts: &state.accounts,
        actor,
        publication: token.map(Publication::Deploy),
    };
    let outcome = state.apps.review_activation(
        id,
        digest,
        base,
        actor.subject(),
        Some(jobs),
        Some(editor),
    )?;
    let mut headers = HeaderMap::new();
    let status = match outcome {
        Activation::Unchanged(_) => {
            headers.insert("runtap-deployment", HeaderValue::from_static("unchanged"));
            StatusCode::OK
        }
        Activation::Active(_) => {
            state.notify("apps");
            state.notify(format!("app:{id}"));
            tokio::spawn(crate::jobs::managed_hooks::web::after_activation(
                state.clone(),
                actor.clone(),
                id.to_owned(),
            ));
            StatusCode::OK
        }
        Activation::Review { .. } => StatusCode::ACCEPTED,
    };
    Ok((status, headers, Json(outcome)))
}

#[derive(Deserialize)]
struct ApproveActivation {
    token: String,
}

async fn approve_activation(
    State(state): State<HostState>,
    actor: Principal,
    Path(id): Path<String>,
    Json(input): Json<ApproveActivation>,
) -> Reply<Json<Version>> {
    blocking(move || {
        if !state.accounts.can_edit(&id, &actor)? {
            return Err(ApiError::not_found());
        }
        let jobs = state.jobs()?;
        let editor = Editor {
            accounts: &state.accounts,
            actor: &actor,
            publication: None,
        };
        let version = state.apps.approve_activation(
            &id,
            &input.token,
            actor.subject(),
            Some(jobs),
            Some(editor),
        )?;
        tokio::spawn(crate::jobs::managed_hooks::web::after_activation(
            state, actor, id,
        ));
        Ok(Json(version))
    })
    .await
}
