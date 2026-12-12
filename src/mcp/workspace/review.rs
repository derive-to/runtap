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
    change: Option<Change>,
    receipt: Value,
}

enum Change {
    Install(Install),
    Access(String),
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Proposal {
    action: String,
    app: String,
    #[serde(default)]
    tools: Vec<String>,
    entry: Option<String>,
    origin: Option<String>,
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
        let Proposal {
            action,
            app,
            tools,
            entry,
            origin,
        } = proposal;
        if !crate::apps::valid_app_id(&app) || tools.is_empty() || tools.len() > 64 {
            return Err(invalid(
                "Provide a valid app ID and 1–64 specific tool names.",
            ));
        }
        let host = &self.host;
        let mut review = json!({"action":action,"app":app,"tools":tools});
        let (change, manifest) = match action.as_str() {
            "install" => {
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
                (Change::Install(install), manifest)
            }
            "access" if entry.is_none() && origin.is_none() => {
                if host
                    .accounts
                    .app_access(actor.principal(), Some(&app))?
                    .is_empty()
                {
                    return Err(ApiError::not_found());
                }
                let (version, manifest) = host.runtime()?.active_manifest(&app)?;
                (Change::Access(version), manifest)
            }
            _ => {
                return Err(invalid(
                    "Use install for a catalog entry or access for an existing app.",
                ));
            }
        };
        if !tools
            .iter()
            .all(|tool| manifest::tool(&manifest, tool).is_some())
        {
            return Err(invalid(
                "Unknown tool. Search for the integration and use its exact tool names without the app prefix.",
            ));
        }
        review["manifest"] = manifest;
        self.submit(actor, review, change)
    }

    fn submit(&self, actor: &AuthorizedAgent, review: Value, change: Change) -> Reply<Value> {
        let id = random_secret().map_err(|_| ApiError::internal())?;
        let now = Instant::now();
        let mut pending = self.requests.lock().map_err(|_| ApiError::internal())?;
        pending.retain(|_, r| r.expires > now);
        if pending.len() >= 256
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
        };
        host.runtime()?
            .pin_job_target(app.to_owned(), version, || {
                host.accounts
                    .grant_workspace_tools(actor, reviewer, app, &tools)
            })??;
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
