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
    Control,
    Deploy(Box<super::author::Prepared>),
}

#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum Proposal {
    Install {
        app: String,
        #[serde(default)]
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
                if !matches!(command.as_str(), "run" | "pause" | "resume" | "cancel") {
                    return Err(invalid("Choose run, pause, resume or cancel."));
                }
                let control =
                    crate::jobs::workspace_schedule(host, actor, &app, &schedule, &command).await?;
                return self.submit(
                    actor,
                    json!({"action":"control","app":app,"tools":[],"control":control}),
                    Change::Control,
                );
            }
            Proposal::Workflow { app, plan } => {
                crate::apps::runtime::check_input_numbers(&plan["steps"]).map_err(invalid)?;
                let workflow = crate::jobs::review_workflow(host, actor, &app, plan).await?;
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
            || (tools.is_empty() && review["action"] == "access" && review["edit"] != true)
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
            Change::Control => {
                let result =
                    crate::jobs::workspace_control(host, reviewer, actor, app, &review["control"])
                        .await?;
                return Ok(
                    json!({"status":"approved","app":app,"schedule":result["id"],"job":result["job"]["id"]}),
                );
            }
            Change::Workflow => {
                let workflow = &review["workflow"];
                let run =
                    crate::jobs::activate_workflow(host, reviewer, actor, app, workflow.clone())
                        .await?;
                return Ok(
                    json!({"status":"approved","app":app,"id":run["id"],"name":run["name"],"next_due":run["next_due"],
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
        let reads: Vec<_> = tools
            .iter()
            .filter(|tool| {
                manifest::tool(&review["manifest"], tool).is_some_and(|entry| entry.read_only())
            })
            .collect();
        let mut receipt = json!({"status":"approved","app":app,"tools":tools,"app_url":format!("{}/apps?app={app}",host.origin())});
        if !reads.is_empty() {
            receipt["use_runtap_query_for"] = json!(reads);
        }
        Ok(receipt)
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
    if result["status"] != "pending"
        && let Some(control) = result["review"]["control"].as_object_mut()
    {
        control.remove("execution");
    }
    result["grant"] = request.grant.clone();
    result
}

async fn get_request(
    Extension(ws): Extension<Arc<Workspace>>,
    user: Principal,
    Path(id): Path<String>,
) -> Reply<Json<Value>> {
    let (mut result, agent) = ws.with_request(&id, &user, |r| Ok((display(r), r.actor.clone())))?;
    let pending = result["status"] == "pending";
    let review = &mut result["review"];
    if pending && review["action"] == "control" {
        let control = &review["control"];
        let current = crate::jobs::workspace_schedule(
            &ws.host,
            &agent,
            review["app"].as_str().ok_or_else(ApiError::internal)?,
            control["schedule"]["id"]
                .as_str()
                .ok_or_else(ApiError::internal)?,
            control["action"].as_str().ok_or_else(ApiError::internal)?,
        )
        .await.map_err(|error| {
            if error.0 == StatusCode::NOT_FOUND {
                ApiError(StatusCode::CONFLICT, "This schedule is no longer available. Deny the request or ask your agent for a new one.")
            } else { error }
        })?;
        if current["execution"] != control["execution"] {
            return Err(ApiError(
                StatusCode::CONFLICT,
                "Schedule or accounts changed. Ask your agent for a new request.",
            ));
        }
        review["control"] = current;
    }
    if let Some(app) = review["app"].as_str()
        && matches!(review["action"].as_str(), Some("access" | "deploy"))
        && ws.host.accounts.can_use(app, &user)?
        && let Some(entries) = review["manifest"]["accounts"].as_object()
    {
        let mut labels = serde_json::Map::new();
        for (name, entry) in entries {
            let declaration =
                serde_json::from_value(entry.clone()).map_err(|_| ApiError::internal())?;
            let slot = crate::access::Slot::for_account(name, &declaration);
            match ws.host.accounts.linked_accounts(app, &user, &slot) {
                Ok(links) => {
                    let names = links.into_iter().map(|link| link.label).collect::<Vec<_>>();
                    labels.insert(name.clone(), json!(names));
                }
                Err(crate::access::AccountError::Forbidden) => continue,
                Err(error) => return Err(error.into()),
            }
        }
        review["linked"] = Value::Object(labels);
    }
    Ok(Json(result))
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

async fn pending(
    Extension(ws): Extension<Arc<Workspace>>,
    Extension(approvals): Extension<Arc<crate::mcp::approvals::Approvals>>,
    user: Principal,
) -> Reply<impl axum::response::IntoResponse> {
    if user.cli.is_some() {
        return Err(missing());
    }
    crate::service::api::blocking(move || {
        let jobs = ws
            .host
            .jobs()?
            .pending_reviews(&user, &ws.host.accounts)
            .map_err(|_| ApiError::internal())?;
        let tools =
            crate::mcp::approvals::waiting(&approvals, &user).map_err(|_| ApiError::internal())?;
        let mut requests = Vec::new();
        let mut candidates: Vec<_> = ws
            .requests
            .lock()
            .map_err(|_| ApiError::internal())?
            .iter()
            .filter(|(_, r)| {
                r.change.is_some()
                    && r.expires > Instant::now()
                    && r.actor.principal().subject() == user.subject()
            })
            .map(|(id, r)| {
                (
                    r.expires,
                    r.actor.clone(),
                    json!({"id":id,"action":r.review["action"],"app":r.review["app"]}),
                )
            })
            .collect();
        candidates.sort_by_key(|(expires, _, _)| *expires);
        let mut allowed = std::collections::HashMap::new();
        for (_, actor, entry) in candidates {
            let current = match allowed.entry(actor.grant_id().to_owned()) {
                std::collections::hash_map::Entry::Occupied(e) => *e.get(),
                std::collections::hash_map::Entry::Vacant(e) => {
                    *e.insert(ws.host.accounts.workspace_allowed(&actor)?)
                }
            };
            if current {
                requests.push(entry);
            }
        }
        Ok((
            [(axum::http::header::CACHE_CONTROL, "no-store")],
            Json(json!({"subject":user.subject(),"tools":tools,"requests":requests,"jobs":jobs})),
        ))
    })
    .await
}

pub(in crate::mcp) fn routes(workspace: Arc<Workspace>) -> Router<HostState> {
    Router::new()
        .route("/api/mcp/pending", get(pending))
        .route("/api/mcp/requests/{id}", get(get_request).post(decide))
        .layer(Extension(workspace))
}
