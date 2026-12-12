use axum::{
    Extension, Json, Router,
    extract::{Path, State},
    http::StatusCode,
    routing::get,
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use crate::{
    access::{AuthorizedAgent, Principal, random_secret},
    apps::manifest,
    catalog::{self, web::Install},
    service::{
        HostState,
        api::{ApiError, Reply},
    },
};

pub(crate) struct Workspace {
    pub(super) host: HostState,
    requests: Mutex<HashMap<String, Request>>,
}

struct Request {
    actor: AuthorizedAgent,
    expires: Instant,
    review: Value,
    grant: Value,
    change: Option<Change>,
    receipt: Value,
}

enum Change {
    Install(Install),
    Access(String),
    Workflow,
    Control(String, String),
    Deploy(Box<super::author::Prepared>),
}

#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum Proposal {
    Install {
        app: String,
        tools: Vec<String>,
        entry: Option<String>,
        origin: Option<String>,
    },
    Access {
        app: String,
        #[serde(default)]
        tools: Vec<String>,
        #[serde(default)]
        edit: bool,
    },
    Deploy {
        app: String,
        #[serde(default)]
        tools: Vec<String>,
        files: std::collections::BTreeMap<String, String>,
        base: Option<String>,
    },
    Workflow {
        app: String,
        plan: Value,
    },
    Control {
        app: String,
        schedule: String,
        command: String,
    },
}

fn invalid(message: &'static str) -> ApiError {
    ApiError(StatusCode::BAD_REQUEST, message)
}

impl Workspace {
    pub(crate) fn new(host: HostState) -> Self {
        Self {
            host,
            requests: Mutex::default(),
        }
    }

    pub(super) async fn propose(
        &self,
        actor: &AuthorizedAgent,
        proposal: Proposal,
    ) -> Reply<Value> {
        let host = &self.host;
        let (change, mut review, app, tools) = match proposal {
            Proposal::Control {
                app,
                schedule,
                command,
            } => {
                self.require_editor(actor, &app)?;
                if !matches!(command.as_str(), "run" | "pause" | "resume" | "cancel") {
                    return Err(invalid("Choose run, pause, resume or cancel."));
                }
                let row = crate::jobs::workspace_schedule(host, actor.principal(), &app, &schedule)
                    .await?;
                return self.submit(actor,json!({"action":"control","app":app,"tools":[],"control":{"action":command,"schedule":row}}),Change::Control(schedule,command));
            }
            Proposal::Workflow { app, plan } => {
                let steps = plan["steps"]
                    .as_array()
                    .ok_or_else(|| invalid("Provide workflow steps."))?;
                self.require_steps(actor, &app, steps)?;
                let workflow =
                    crate::jobs::review_workflow(host, actor.principal(), &app, plan).await?;
                return self.submit(
                    actor,
                    json!({"action":"workflow","app":app,"tools":[],"workflow":workflow}),
                    Change::Workflow,
                );
            }
            Proposal::Deploy {
                app,
                tools,
                files,
                base,
            } => {
                if base.is_some() && !host.accounts.workspace_editor(actor, &app)? {
                    return Err(invalid(
                        "Request maintenance access before updating an app.",
                    ));
                }
                let mut prepared =
                    super::author::preview(host, actor.principal(), &app, files, base).await?;
                let mut review = std::mem::take(&mut prepared.review);
                review["action"] = json!("deploy");
                review["edit"] = json!(true);
                (Change::Deploy(Box::new(prepared)), review, app, tools)
            }
            Proposal::Install {
                app,
                tools,
                entry,
                origin,
            } => {
                if host.accounts.app_exists(&app)? {
                    return Err(invalid(
                        "App ID unavailable. Request access to an existing app or choose a new ID.",
                    ));
                }
                let mut review = json!({"action":"install","origin":origin});
                let entry = entry.unwrap_or_else(|| app.clone());
                let feed = if catalog::Catalog::bundled()
                    .map_err(|_| ApiError::internal())?
                    .get(&entry)
                    .is_ok()
                {
                    None
                } else {
                    Some(
                        catalog::suggested()
                            .ok_or_else(|| invalid("Search the available catalog first."))?,
                    )
                };
                let index = catalog::web::catalog(&host.public_http, feed.as_deref()).await?;
                review["entry"] = json!(entry);
                review["feed"] = json!(feed.as_deref().unwrap_or("built-in"));
                let mut install = Install {
                    feed,
                    entry,
                    id: app.clone(),
                    origin,
                    index_digest: Some(index.digest().to_owned()),
                    reviewed: None,
                };
                let Json(manifest) = catalog::web::inspect(
                    State(host.clone()),
                    actor.principal().clone(),
                    Json(install.clone()),
                )
                .await?;
                install.reviewed = manifest["reviewed"].as_str().map(str::to_owned);
                review["manifest"] = manifest;
                (Change::Install(install), review, app, tools)
            }
            Proposal::Access { app, tools, edit } => {
                if !host.accounts.can_use(&app, actor.principal())?
                    || (edit && !host.accounts.can_edit(&app, actor.principal())?)
                {
                    return Err(ApiError::not_found());
                }
                let (version, manifest) = host.runtime()?.active_manifest(&app)?;
                (
                    Change::Access(version),
                    json!({"action":"access","edit":edit,"manifest":manifest}),
                    app,
                    tools,
                )
            }
        };
        if !crate::apps::valid_app_id(&app)
            || (tools.is_empty() && review["edit"] != true)
            || tools.len() > 64
        {
            return Err(invalid(
                "Provide a valid app ID and up to 64 tool names, or request maintenance access.",
            ));
        }
        host.accounts
            .check_workspace_capacity(actor, &app, &tools)?;
        if !tools
            .iter()
            .all(|tool| manifest::tool(&review["manifest"], tool).is_some())
        {
            return Err(invalid(
                "Unknown tool. Search for the integration and use its exact tool names without the app prefix.",
            ));
        }
        review["app"] = json!(app);
        review["tools"] = json!(tools);
        self.submit(actor, review, change)
    }

    fn submit(&self, actor: &AuthorizedAgent, review: Value, change: Change) -> Reply<Value> {
        let grant = self.host.accounts.workspace_info(actor)?;
        let id = random_secret().map_err(|_| ApiError::internal())?;
        let now = Instant::now();
        let mut pending = self.requests.lock().map_err(|_| ApiError::internal())?;
        pending.retain(|_, r| r.expires > now);
        let deployments = pending
            .values()
            .filter(|r| matches!(r.change, Some(Change::Deploy(_))))
            .count();
        if (matches!(change, Change::Deploy(_)) && deployments >= 12)
            || pending.len() >= 128
            || pending
                .values()
                .filter(|r| r.actor.grant_id() == actor.grant_id())
                .count()
                >= 32
        {
            return Err(ApiError(
                StatusCode::TOO_MANY_REQUESTS,
                "Too many requests. Check existing requests before trying again.",
            ));
        }
        let receipt = json!({"status":"pending","request_id":id,"approval_url":format!("{}/connection?request={id}",self.host.origin()),"next":"Give this link to the user. Wait for their decision, then use runtap_status. Requests expire in 15 minutes."});
        pending.insert(
            id,
            Request {
                actor: actor.clone(),
                grant,
                expires: now + Duration::from_secs(900),
                review,
                change: Some(change),
                receipt: receipt.clone(),
            },
        );
        Ok(receipt)
    }

    pub(super) fn status(&self, actor: &AuthorizedAgent, id: &str) -> Reply<Value> {
        let entries = self.requests.lock().map_err(|_| ApiError::internal())?;
        let request = entries
            .get(id)
            .filter(|r| r.expires > Instant::now() && r.actor.grant_id() == actor.grant_id())
            .ok_or_else(missing)?;
        Ok(request.receipt.clone())
    }

    fn with_request<T>(
        &self,
        id: &str,
        reviewer: &Principal,
        operation: impl FnOnce(&mut Request) -> Reply<T>,
    ) -> Reply<T> {
        let mut entries = self.requests.lock().map_err(|_| ApiError::internal())?;
        let request = entries
            .get_mut(id)
            .filter(|r| {
                r.expires > Instant::now() && r.actor.principal().subject() == reviewer.subject()
            })
            .ok_or_else(missing)?;
        if reviewer.cli.is_some() || !self.host.accounts.workspace_allowed(&request.actor)? {
            return Err(missing());
        }
        operation(request)
    }

    fn require_steps(&self, actor: &AuthorizedAgent, app: &str, steps: &[Value]) -> Reply<()> {
        let mut rooted = false;
        for step in steps {
            let target = step["app_id"].as_str().unwrap_or(app);
            rooted |= target == app;
            let name = step["tool"]
                .as_str()
                .ok_or_else(|| invalid("Use a tool name in each step."))?;
            self.host
                .accounts
                .check_agent_tool(actor, target, name, None)
                .map_err(|_| {
                    invalid(
                        "Request access to each step's exact tool before proposing this workflow.",
                    )
                })?;
        }
        if !rooted {
            return Err(invalid("Choose an app used in the workflow as its owner."));
        }
        Ok(())
    }

    async fn apply(
        &self,
        reviewer: &Principal,
        actor: &AuthorizedAgent,
        change: Change,
        review: &Value,
    ) -> Reply<Value> {
        let host = &self.host;
        let app = review["app"].as_str().ok_or_else(ApiError::internal)?;
        let tools: Vec<String> =
            serde_json::from_value(review["tools"].clone()).map_err(|_| ApiError::internal())?;
        host.accounts.check_workspace_capacity(actor, app, &tools)?;
        let version = match change {
            Change::Install(install) => {
                let Json(result) =
                    catalog::web::install(State(host.clone()), reviewer.clone(), Json(install))
                        .await?;
                result["version"]["digest"]
                    .as_str()
                    .ok_or_else(ApiError::internal)?
                    .to_owned()
            }
            Change::Access(version) => version,
            Change::Deploy(prepared) => {
                if !review["base"].is_null() && !host.accounts.workspace_editor(actor, app)? {
                    return Err(missing());
                }
                prepared.apply(host, reviewer, app).await?
            }
            Change::Control(id, command) => {
                self.require_editor(actor, app)?;
                let result =
                    crate::jobs::workspace_control(host, reviewer, app, &id, &command).await?;
                return Ok(
                    json!({"status":"approved","app":app,"schedule":id,"job":result["job"]["id"]}),
                );
            }
            Change::Workflow => {
                let workflow = &review["workflow"];
                self.require_steps(
                    actor,
                    app,
                    workflow["plan"]["steps"]
                        .as_array()
                        .ok_or_else(ApiError::internal)?,
                )?;
                let run =
                    crate::jobs::activate_workflow(host, reviewer, actor, app, workflow.clone())
                        .await?;
                return Ok(
                    json!({"status":"approved","app":app,"id":run["id"],"next_due":run["next_due"],
                    "runs_url":format!("{}/apps?app={app}&view=runs",host.origin())}),
                );
            }
        };
        let linked = host
            .runtime()?
            .pin_job_target(app.to_owned(), version.clone(), || {
                host.accounts.grant_workspace_tools(
                    actor,
                    reviewer,
                    app,
                    &tools,
                    &version,
                    review["edit"] == true,
                )
            });
        if !matches!(linked, Ok(Ok(()))) {
            return Err(ApiError(
                StatusCode::CONFLICT,
                if review["action"] == "access" {
                    "App or connection changed. Review access again."
                } else {
                    "App published but agent access was not granted. Request access to the installed app."
                },
            ));
        }
        Ok(
            json!({"status":"approved","app":app,"tools":tools,"app_url":format!("{}/apps?app={app}",host.origin())}),
        )
    }
}

fn missing() -> ApiError {
    ApiError(
        StatusCode::NOT_FOUND,
        "Request unavailable. Check your account, grant and request expiry.",
    )
}
fn display(request: &Request) -> Value {
    let mut result = request.receipt.clone();
    result["review"] = request.review.clone();
    result["grant"] = request.grant.clone();
    result
}

async fn get_request(
    Extension(ws): Extension<Arc<Workspace>>,
    user: Principal,
    Path(id): Path<String>,
) -> Reply<Json<Value>> {
    ws.with_request(&id, &user, |r| Ok(Json(display(r))))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Decision {
    approve: bool,
}

async fn decide(
    Extension(ws): Extension<Arc<Workspace>>,
    user: Principal,
    Path(id): Path<String>,
    Json(decision): Json<Decision>,
) -> Reply<Json<Value>> {
    let (actor, change, review) = ws.with_request(&id, &user, |r| {
        let change = r.change.take().ok_or(ApiError(
            StatusCode::CONFLICT,
            "Already reviewed. Check the request status.",
        ))?;
        r.receipt = json!({"status":if decision.approve {"applying"} else {"denied"}});
        Ok((r.actor.clone(), change, r.review.clone()))
    })?;
    if decision.approve {
        let outcome = ws
            .apply(&user, &actor, change, &review)
            .await
            .unwrap_or_else(|e| json!({"status":"failed","error":e.1}));
        ws.with_request(&id, &user, |r| {
            r.receipt = outcome;
            Ok(())
        })?;
    }
    ws.with_request(&id, &user, |r| Ok(Json(display(r))))
}

pub(in crate::mcp) fn routes(workspace: Arc<Workspace>) -> Router<HostState> {
    Router::new()
        .route("/api/mcp/requests/{id}", get(get_request).post(decide))
        .layer(Extension(workspace))
}
