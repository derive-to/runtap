use crate::{jobs::now_millis, mcp::approvals::Approvals};
use axum::{
    Extension, Json, Router,
    extract::{Path, State},
    http::StatusCode,
    routing::get,
};
use rusqlite::{OptionalExtension, params};
use serde::Deserialize;
use serde_json::{Value, json};
use std::sync::Arc;

use crate::{
    access::{AccountSelection, AuthorizedAgent, Principal, random_secret},
    apps::manifest,
    catalog::{self, web::Install},
    service::{
        HostState,
        api::{ApiError, Reply},
    },
};

pub(crate) struct Workspace {
    pub(super) host: HostState,
    approvals: Arc<Approvals>,
}

struct Request {
    actor: AuthorizedAgent,
    review: Value,
    grant: Value,
    change: Option<Change>,
    receipt: Value,
    decision_due_at: Option<i64>,
}

#[derive(serde::Serialize, Deserialize)]
enum Change {
    Install(Install),
    Access(String),
    Workflow,
    Control,
    Deploy,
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
    pub(crate) fn new(host: HostState, approvals: Arc<Approvals>) -> Self {
        Self { host, approvals }
    }

    pub(super) async fn propose(
        &self,
        actor: &AuthorizedAgent,
        proposal: Proposal,
    ) -> Reply<Value> {
        let host = &self.host;
        let proposal = match proposal {
            Proposal::Access {
                app,
                tools,
                edit: false,
            } if !tools.is_empty() => match self.installed_app(actor, &app)? {
                Some(app) => Proposal::Access {
                    app,
                    tools,
                    edit: false,
                },
                None => Proposal::Install {
                    app,
                    tools,
                    entry: None,
                    origin: None,
                },
            },
            other => other,
        };
        let (change, mut review, app, mut tools) = match proposal {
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
                let prepared =
                    super::author::preview(host, actor.principal(), &app, files, base).await?;
                let mut review = prepared.review;
                review["action"] = json!("deploy");
                review["edit"] = json!(true);
                (Change::Deploy, review, app, tools)
            }
            Proposal::Install {
                app,
                tools,
                entry,
                origin,
            } => {
                let mut review = json!({"action":"install","origin":origin});
                let requested = entry.as_ref().map(|_| app.as_str());
                let entry = entry.as_deref().unwrap_or(&app);
                let (mut install, _) = Install::select(host, entry, &app, origin).await?;
                let app = catalog::web::install_id(host, actor.principal(), entry, requested)?;
                install.id = app.clone();
                review["entry"] = json!(entry);
                review["feed"] = json!(install.feed.as_deref().unwrap_or("built-in"));
                let manifest = catalog::web::preview(host, &install).await?;
                install.reviewed = Some(
                    manifest["reviewed"]
                        .as_str()
                        .ok_or_else(ApiError::internal)?
                        .to_owned(),
                );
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
        if let Change::Access(version) = &change {
            let edit = review["edit"] == true;
            let granted = host.accounts.workspace_tools(actor, &app, version, edit)?;
            let current = if tools.is_empty() {
                edit && host.accounts.workspace_editor(actor, &app)?
            } else {
                tools.iter().all(|tool| granted.contains(tool))
            };
            if current {
                host.apps.require_active(&app, version)?;
                let mut receipt = json!({"status":"approved","app":app,"tools":tools,"already_granted":true,"version":version});
                self.describe_access(actor, &mut receipt);
                return Ok(receipt);
            }
            review["reviewed"] = json!(crate::apps::catalog_review_id(&app, version));
            if !edit {
                tools.retain(|name| !granted.contains(name));
                let mut scope: crate::runner::Manifest =
                    serde_json::from_value(review["manifest"].take())
                        .map_err(|_| ApiError::internal())?;
                scope.retain_tool_network(&tools.iter().map(String::as_str).collect::<Vec<_>>());
                scope.tools.retain(|tool| tools.contains(&tool.name));
                review["manifest"] = json!(scope);
            }
        }
        review["app"] = json!(app);
        review["tools"] = json!(tools);
        self.submit(actor, review, change)
    }

    fn pending_receipt(&self, id: &str, scopes: Vec<Value>) -> Value {
        let mut receipt = json!({
            "status":"pending",
            "request_id":id,
            "approval_url":format!("{}/connection?request={id}",self.host.origin()),
            "next":"End your turn with this link. Do not poll. After the user replies, call runtap_status. The user must decide within 15 minutes of the original request and before the connection expires."
        });
        if !scopes.is_empty() {
            receipt["pending"] = Value::Array(scopes);
        }
        receipt
    }

    pub(super) fn receipts(&self, mut results: Vec<Value>) -> Value {
        if results.len() == 1 {
            return results.remove(0);
        }
        let mut pending = Vec::new();
        let mut scopes = Vec::new();
        results.retain(|result| {
            if result["status"] == "pending"
                && let Some(id) = result["request_id"].as_str()
            {
                pending.push(id.to_owned());
                if let Some(items) = result["pending"].as_array() {
                    scopes.extend_from_slice(items);
                }
                return false;
            }
            true
        });
        if !pending.is_empty() {
            let mut receipt = self.pending_receipt(&pending.join("."), scopes);
            if !results.is_empty() {
                receipt["results"] = json!(results);
            }
            return receipt;
        }
        let status = if results.iter().all(|r| r["status"] == results[0]["status"]) {
            &results[0]["status"]
        } else {
            &json!("partial")
        };
        json!({"status":status,"results":results})
    }

    fn submit(&self, actor: &AuthorizedAgent, review: Value, change: Change) -> Reply<Value> {
        let id = random_secret().map_err(|_| ApiError::internal())?;
        let now = now_millis();
        let mut db = self.approvals.db.lock().map_err(|_| ApiError::internal())?;
        let tx = db
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
            .map_err(internal)?;
        Approvals::prune_requests(&tx, now).map_err(internal)?;
        let change_json = serde_json::to_string(&change).map_err(|_| ApiError::internal())?;
        let review_json = review.to_string();
        let existing: Option<String> = tx.query_row(
            "SELECT r.id FROM workspace_requests r JOIN agent_grants g ON g.id=r.grant_id
             WHERE r.grant_id=?1 AND r.pending=?2 AND r.review=?3 AND g.subject=?4 AND g.expires_at>?5",
            params![actor.grant_id(),change_json,review_json,actor.principal().subject(),now], |row| row.get(0)
        ).optional().map_err(internal)?;
        let receipt =
            |id: &str| self.pending_receipt(id, request_scope(&review).into_iter().collect());
        if let Some(id) = existing {
            tx.commit().map_err(internal)?;
            return Ok(receipt(&id));
        }
        let allowed: bool = tx
            .query_row(
                "SELECT count(*)<128 AND count(*) FILTER(WHERE grant_id=?1)<32
              AND (NOT ?2 OR count(*) FILTER(WHERE pending=?3)<12)
             FROM workspace_requests WHERE pending IS NOT NULL OR expires_at IS NULL",
                params![
                    actor.grant_id(),
                    matches!(change, Change::Deploy),
                    change_json
                ],
                |row| row.get(0),
            )
            .map_err(internal)?;
        if !allowed {
            return Err(ApiError(
                StatusCode::TOO_MANY_REQUESTS,
                "Too many requests. Check existing requests before trying again.",
            ));
        }
        let inserted = tx.execute(
            "INSERT INTO workspace_requests(id,grant_id,expires_at,review,pending,receipt)
             SELECT ?1,w.grant_id,?3,?4,?5,json_object('status','pending') FROM workspace_grants w JOIN agent_grants g ON g.id=w.grant_id
             WHERE w.grant_id=?2 AND g.subject=?6 AND g.expires_at>?7",
            params![id,actor.grant_id(),now+900_000,review_json,change_json,actor.principal().subject(),now]
        ).map_err(internal)?;
        if inserted == 0 {
            return Err(missing());
        }
        tx.commit().map_err(internal)?;
        Ok(receipt(&id))
    }

    pub(super) fn statuses(&self, actor: &AuthorizedAgent, id: &str) -> Reply<Value> {
        let mut results = Vec::new();
        for request in id.split('.') {
            if results.len() == 4 || !crate::access::secret_syntax(request) {
                return Err(invalid(
                    "Provide one request_id as returned by runtap_request.",
                ));
            }
            results.push(match self.status(actor, request) {
                Ok(receipt) => receipt,
                Err(ApiError(StatusCode::NOT_FOUND, _)) => {
                    json!({"status":"unavailable","request_id":request,
                        "next":"Check the original connection and current access before requesting anything again."})
                }
                Err(error) => return Err(error),
            });
        }
        if results.iter().all(|r| r["status"] == "unavailable") {
            return Err(missing());
        }
        Ok(self.receipts(results))
    }

    fn status(&self, actor: &AuthorizedAgent, id: &str) -> Reply<Value> {
        let db = self.approvals.db.lock().map_err(|_| ApiError::internal())?;
        let (value, review): (String, Option<String>) = db
            .query_row(
                "SELECT CASE WHEN expires_at<=?3 THEN json_object('status','expired')
                         WHEN pending IS NULL THEN json_set(receipt,'$.app',review->>'app') ELSE receipt END,
                         CASE WHEN review->>'action' IN ('access','install') AND receipt->>'status' IN ('pending','expired','denied')
                            THEN json_set(json_remove(review,'$.manifest'),'$.reviewed',
                                coalesce(review->>'reviewed',review->>'$.manifest.reviewed')) END
                 FROM workspace_requests
                 WHERE id=?1 AND grant_id=?2 AND (expires_at IS NULL OR expires_at>?3
                     OR (expires_at>?3-86400000 AND review->>'action' IN ('access','install')
                         AND receipt->>'status' IN ('pending','expired')))",
                params![id, actor.grant_id(), now_millis()],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()
            .map_err(internal)?
            .ok_or_else(missing)?;
        drop(db);
        let mut result: Value = serde_json::from_str(&value).map_err(|_| ApiError::internal())?;
        let review: Value = review
            .as_deref()
            .map(serde_json::from_str)
            .transpose()
            .map_err(|_| ApiError::internal())?
            .unwrap_or_default();
        let scope = request_scope(&review);
        if result["status"] == "pending" {
            return Ok(self.pending_receipt(id, scope.into_iter().collect()));
        }
        if let Some(mut scope) = scope {
            scope["status"] = result["status"].take();
            result = scope;
        }
        if result["status"] == "approved" {
            self.describe_access(actor, &mut result);
        } else if result["status"] == "expired" {
            result["next"] = json!(self.remaining_access(actor, &mut result, review["reviewed"].as_str())
                .unwrap_or("Couldn't verify current access. Check this app before requesting access again."));
        }
        Ok(result)
    }

    fn remaining_access(
        &self,
        actor: &AuthorizedAgent,
        result: &mut Value,
        reviewed: Option<&str>,
    ) -> Reply<&'static str> {
        let app = result["app"].as_str().ok_or_else(ApiError::internal)?;
        if !self.host.accounts.can_use(app, actor.principal())? {
            return Ok(
                "Check availability before retrying. Use the original catalog entry and settings for installation.",
            );
        }
        let version = self.host.apps.active_digest(app)?.ok_or_else(missing)?;
        if reviewed != Some(crate::apps::catalog_review_id(app, &version).as_str()) {
            return Ok(
                "This app now has a different build or destination. Confirm which one to use before requesting access again.",
            );
        }
        let maintenance =
            result["edit"] == true && !self.host.accounts.workspace_editor(actor, app)?;
        let granted = self
            .host
            .accounts
            .workspace_tools(actor, app, &version, false)?;
        if result["edit"] == true && !maintenance {
            result["edit"] = json!(false);
        }
        let tools = result["tools"]
            .as_array_mut()
            .ok_or_else(ApiError::internal)?;
        tools.retain(|tool| !tool.as_str().is_some_and(|name| granted.contains(name)));
        Ok(if maintenance {
            "Maintenance still needs approval. Request access with edit=true and only the remaining tools if needed."
        } else if tools.is_empty() {
            "Check current access. No outstanding tool request is needed."
        } else {
            "Request only the remaining tools if still needed. Respect denials."
        })
    }

    fn describe_access(&self, actor: &AuthorizedAgent, receipt: &mut Value) {
        let (Some(app), Some(version), Some(tools)) = (
            receipt["app"].as_str(),
            receipt["version"].as_str(),
            receipt["tools"].as_array(),
        ) else {
            return;
        };
        if tools.is_empty() {
            return;
        }
        let names = tools.iter().filter_map(Value::as_str).collect::<Vec<_>>();
        let current = self
            .host
            .accounts
            .workspace_covers(actor, app, version, &names, false);
        if names.len() != tools.len()
            || !matches!(current, Ok(true))
            || !matches!(self.host.apps.active_digest(app),Ok(Some(v)) if v==version)
        {
            receipt
                .as_object_mut()
                .unwrap()
                .remove("use_runtap_query_for");
            receipt["next"] =
                json!("This is a past approval. Search again to check current access.");
            return;
        }
        if let Ok(Some((active, manifest))) = self.host.apps.active_manifest::<Value>(app)
            && active == version
        {
            let mut advice = json!({});
            super::inline_tools(&mut advice, app, &manifest, &names, &names);
            if advice.get("tool").is_none()
                || self
                    .annotate_tool(actor, app, Some(&active), &manifest, &mut advice)
                    .is_ok()
            {
                receipt
                    .as_object_mut()
                    .unwrap()
                    .append(advice.as_object_mut().unwrap());
            }
        }
    }

    fn request(&self, id: &str, user: &Principal) -> Reply<Request> {
        if user.cli.is_some() {
            return Err(missing());
        }
        let (grant_id, review, pending, receipt, decision_due_at) = {
            let db = self.approvals.db.lock().map_err(|_| ApiError::internal())?;
            db.query_row(
                "SELECT r.grant_id,r.review,r.pending,r.receipt,
                        CASE WHEN r.pending IS NOT NULL THEN min(r.expires_at,g.expires_at) END
                 FROM workspace_requests r JOIN agent_grants g ON g.id=r.grant_id
                 WHERE r.id=?1 AND g.subject=?2 AND (r.expires_at IS NULL OR r.expires_at>?3) AND g.expires_at>?3",
                params![id,user.subject(),now_millis()],
                |r| Ok((
                    r.get(0)?, r.get::<_, String>(1)?, r.get::<_, Option<String>>(2)?,
                    r.get::<_, String>(3)?, r.get(4)?,
                ))
            ).optional().map_err(internal)?.ok_or_else(missing)?
        };
        let actor = self.host.accounts.resume_workspace(user, grant_id)?;
        Ok(Request {
            grant: self.host.accounts.workspace_info(&actor)?,
            actor,
            review: serde_json::from_str(&review).map_err(|_| ApiError::internal())?,
            change: pending
                .map(|text| serde_json::from_str(&text))
                .transpose()
                .map_err(|_| ApiError::internal())?,
            receipt: serde_json::from_str(&receipt).map_err(|_| ApiError::internal())?,
            decision_due_at,
        })
    }

    fn claim(&self, id: &str, approve: bool) -> Reply<()> {
        let db = self.approvals.db.lock().map_err(|_| ApiError::internal())?;
        let state = if approve { "applying" } else { "denied" };
        let claimed = db
            .execute(
                "UPDATE workspace_requests SET pending=NULL,
                    receipt=json_object('status',?2),
                    expires_at=CASE WHEN ?2='denied' THEN ?3+86400000 END,
                    review=CASE WHEN ?2='denied' AND review->>'action' IN ('access','install')
                        THEN json_remove(review,'$.manifest','$.reviewed')
                    WHEN ?2='applying' AND review->>'$.control.action'='run' THEN
                        json_object('action','control','app',review->>'app','run',json_object(
                          'schedule',review->>'$.control.schedule.id','command','run',
                          'name',review->>'$.control.schedule.name'))
                    ELSE json_object('action',review->>'action','app',review->>'app') END
                 WHERE id=?1 AND pending IS NOT NULL AND expires_at>?3 AND EXISTS(
                    SELECT 1 FROM agent_grants WHERE id=workspace_requests.grant_id AND expires_at>?3)",
                params![id, state, now_millis()],
            )
            .map_err(internal)?;
        if claimed == 0 {
            return Err(already_decided());
        }
        Ok(())
    }

    fn pending(&self, user: &Principal) -> Reply<Vec<Value>> {
        let db = self.approvals.db.lock().map_err(|_| ApiError::internal())?;
        let mut stmt = db
            .prepare(
                "SELECT r.id,r.review->>'action',r.review->>'app',r.receipt->>'status',
                        min(r.expires_at,g.expires_at) AS deadline,
                        coalesce(r.review->>'$.workflow.plan.name',r.review->>'$.control.schedule.name',
                                 CASE WHEN json_array_length(r.review,'$.workflow.steps')=1 THEN r.review->>'$.workflow.steps[0].tool' END,
                                 CASE WHEN json_array_length(r.review,'$.control.schedule.steps')=1 THEN r.review->>'$.control.schedule.steps[0].tool' END,
                                 CASE WHEN json_array_length(r.review,'$.tools')=1 THEN r.review->>'$.tools[0]' END),
                        CASE WHEN r.review->>'$.workflow.previous.id' IS NOT NULL THEN 'change'
                             ELSE r.review->>'$.control.action' END, json_array_length(r.review,'$.tools'),
                        r.review->>'action'='access' AND coalesce(r.review->>'edit',0)
                 FROM workspace_requests r JOIN agent_grants g ON g.id=r.grant_id
                 WHERE g.subject=?1 AND g.expires_at>?2 AND r.expires_at>?2
                   AND (r.pending IS NOT NULL OR r.receipt->>'status'='uncertain')
                 ORDER BY deadline,r.id",
            )
            .map_err(internal)?;
        stmt.query_map(params![user.subject(), now_millis()], |row| {
            let mut item = json!({
                "id":row.get::<_, String>(0)?, "action":row.get::<_, String>(1)?,
                "app":row.get::<_, String>(2)?, "status":row.get::<_, String>(3)?,
            });
            if item["status"] == "pending" {
                decision_deadline(&mut item, row.get(4)?);
                item["name"] = json!(row.get::<_, Option<String>>(5)?);
                item["command"] = json!(row.get::<_, Option<String>>(6)?);
                if let Some(count) = row.get::<_, Option<i64>>(7)?
                    && count > 1
                {
                    item["tool_count"] = json!(count);
                }
                if row.get::<_, bool>(8)? {
                    item["edit"] = json!(true);
                }
            }
            Ok(item)
        })
        .map_err(internal)?
        .collect::<rusqlite::Result<_>>()
        .map_err(internal)
    }

    async fn apply(
        &self,
        request_id: &str,
        reviewer: &Principal,
        actor: &AuthorizedAgent,
        change: Change,
        review: &Value,
        accounts: Option<&AccountSelection>,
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
            Change::Deploy => {
                if !review["base"].is_null() && !host.accounts.workspace_editor(actor, app)? {
                    return Err(missing());
                }
                let files = serde_json::from_value(review["files"].clone())
                    .map_err(|_| ApiError::internal())?;
                let base = review["base"].as_str().map(str::to_owned);
                let prepared = super::author::preview(host, reviewer, app, files, base).await?;
                let current = prepared.review.as_object().ok_or_else(ApiError::internal)?;
                if current
                    .iter()
                    .any(|(field, value)| review.get(field) != Some(value))
                {
                    return Err(ApiError(
                        StatusCode::CONFLICT,
                        "The build or affected work changed. Ask your agent to submit a new review.",
                    ));
                }
                prepared.apply(host, reviewer, app).await?
            }
            Change::Control => {
                let result = crate::jobs::workspace_control(
                    host,
                    reviewer,
                    actor,
                    app,
                    &review["control"],
                    work_id(request_id),
                )
                .await?;
                let schedule = &review["control"]["schedule"];
                let receipt = json!({
                    "schedule":result["id"], "command":result["action"], "name":schedule["name"],
                });
                return Ok(self.work_receipt(app, receipt, result.get("job"), &schedule["steps"]));
            }
            Change::Workflow => {
                let workflow = &review["workflow"];
                let run = crate::jobs::activate_workflow(
                    host,
                    reviewer,
                    actor,
                    app,
                    workflow.clone(),
                    work_id(request_id),
                )
                .await?;
                return Ok(self.plan_receipt(app, &run));
            }
        };
        let scope = accounts.map(|_| account_scope(review)).transpose()?;
        let linked = host
            .runtime()?
            .pin_job_target(app.to_owned(), version.clone(), || {
                host.accounts.grant_workspace_tools(
                    actor,
                    reviewer,
                    (app, &version),
                    &tools,
                    review["edit"] == true,
                    scope.as_ref().zip(accounts),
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
        let mut receipt = json!({"status":"approved","app":app,"tools":tools,"version":version,"app_url":format!("{}/apps?app={app}",host.origin())});
        if !reads.is_empty() {
            receipt["use_runtap_query_for"] = json!(reads);
        }
        Ok(receipt)
    }

    pub(crate) fn recover_plans(&self) -> rusqlite::Result<()> {
        let Some(jobs) = &self.host.jobs else {
            return Ok(());
        };
        let db = self
            .approvals
            .db
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let plans = db
            .prepare(
                "SELECT id,review->>'app',review->>'run' FROM workspace_requests
                 WHERE receipt->>'status'='uncertain' AND
                 (review->>'action'='workflow' OR review->>'$.run.command'='run')",
            )?
            .query_map([], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    crate::sqlite::optional_json::<Value>(row, 2)?,
                ))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        for (request, app, control) in plans {
            let receipt = match (jobs.saved_plan(&app, &work_id(&request))?, control) {
                (Some(run), Some(receipt)) => {
                    self.work_receipt(&app, receipt, run["steps"].get(0), &run["steps"])
                }
                (Some(run), None) => self.plan_receipt(&app, &run),
                (None, Some(_)) => {
                    json!({"status":"failed","error":"Runtap stopped before starting this run. Ask your agent to try again."})
                }
                (None, None) => {
                    json!({"status":"failed","error":"Runtap stopped before creating this automation. Ask your agent to try again."})
                }
            };
            db.execute(
                "UPDATE workspace_requests SET receipt=?2 WHERE id=?1",
                params![request, receipt.to_string()],
            )?;
        }
        Ok(())
    }

    fn plan_receipt(&self, app: &str, run: &Value) -> Value {
        let mut receipt = json!({
            "id":run["id"], "name":run["name"], "next_due":run["next_due"],
        });
        let job = if run.get("next_due").is_some() {
            receipt["schedule"] = run["id"].clone();
            None
        } else {
            run["steps"].get(0)
        };
        self.work_receipt(app, receipt, job, &run["steps"])
    }

    fn work_receipt(
        &self,
        app: &str,
        mut receipt: Value,
        job: Option<&Value>,
        steps: &Value,
    ) -> Value {
        receipt["status"] = json!("approved");
        receipt["app"] = json!(app);
        let origin = self.host.origin();
        let job = job.unwrap_or(&Value::Null);
        receipt["job"] = job["id"].clone();
        if let (Some(target), Some(id)) = (job["app_id"].as_str(), job["id"].as_str()) {
            receipt["job_app"] = json!(target);
            receipt["step_count"] = json!(steps.as_array().map_or(1, Vec::len));
            receipt["runs_url"] = json!(format!("{origin}/apps?app={target}&view=runs&run={id}"));
        } else if let Some(id) = receipt["schedule"].as_str()
            && receipt["command"] != "cancel"
        {
            receipt["runs_url"] = json!(format!("{origin}/apps?app={app}&view=runs&schedule={id}"));
        }
        receipt
    }
}

fn work_id(request: &str) -> String {
    hex::encode(&crate::access::digest(request.as_bytes())[..16])
}

fn internal(_: rusqlite::Error) -> ApiError {
    ApiError::internal()
}

fn already_decided() -> ApiError {
    ApiError(
        StatusCode::CONFLICT,
        "Already reviewed. Check the request status.",
    )
}

fn missing() -> ApiError {
    ApiError(
        StatusCode::NOT_FOUND,
        "Request unavailable. Check your account, grant and request expiry.",
    )
}

fn decision_deadline(item: &mut Value, deadline: i64) {
    item["decision_due_at"] = json!(deadline);
    item["server_time"] = json!(now_millis());
}

fn account_hint(host: &HostState, request: &Request) -> Option<Value> {
    use manifest::Connection::{NoAccount, Reconnect, Unavailable};

    let source = match request.receipt["status"].as_str()? {
        "pending" => &request.review,
        "approved" => &request.receipt,
        _ => return None,
    };
    let app = source["app"].as_str()?;
    let tools = Vec::<&str>::deserialize(&source["tools"]).ok()?;
    if tools.is_empty() {
        return None;
    }
    let actor = &request.actor;
    let accounts = &host.accounts;
    let current;
    let version = request.receipt["version"].as_str();
    let manifest = if let Some(version) = version {
        if !accounts
            .workspace_covers(actor, app, version, &tools, false)
            .ok()?
        {
            return None;
        }
        let (active, installed) = host.apps.active_manifest::<Value>(app).ok()??;
        if active != version {
            return None;
        }
        current = installed;
        &current
    } else {
        &source["manifest"]
    };
    let requirements = manifest::Requirements::deserialize(manifest).ok()?;
    if tools
        .iter()
        .all(|tool| requirements.preview(tool) == NoAccount)
    {
        return Some(json!({"state":NoAccount}));
    }
    let caller = crate::access::Caller::Agent(actor);
    let states = requirements
        .resolve(
            accounts,
            caller,
            app,
            version?,
            manifest::ConnectionView::Member,
        )
        .ok()?
        .tools;
    let tool = tools
        .into_iter()
        .find(|name| matches!(states.get(*name), Some(Unavailable | Reconnect)))?;
    let mut hint = json!({"tool":tool,"state":states[tool]});
    if states[tool] == Unavailable {
        let mut scope = crate::runner::Manifest::deserialize(manifest).ok()?;
        scope.retain_tool_network(&[tool]);
        if let Some(options) = accounts
            .workspace_account_options(actor, app, &scope)
            .ok()?
        {
            let ids: Vec<_> = options
                .choices
                .into_iter()
                .map(|choice| choice.id)
                .collect();
            hint["accounts"] = json!(ids);
        }
    }
    Some(hint)
}

fn display(ws: &Workspace, request: &Request) -> Value {
    let mut result = request.receipt.clone();
    result["review"] = request.review.clone();
    result["grant"] = request.grant.clone();
    if let Some(hint) = account_hint(&ws.host, request) {
        result["account"] = hint;
    }
    if let Some(deadline) = request.decision_due_at {
        decision_deadline(&mut result, deadline);
    }
    result
}

fn request_scope(review: &Value) -> Option<Value> {
    if !matches!(review["action"].as_str(), Some("access" | "install"))
        || !review["tools"].is_array()
    {
        return None;
    }
    let mut scope =
        json!({"app":review["app"], "action":review["action"], "tools":review["tools"]});
    for field in ["entry", "origin", "edit"] {
        if !review[field].is_null() && review[field] != false {
            scope[field] = review[field].clone();
        }
    }
    Some(scope)
}

fn account_scope(review: &Value) -> Reply<crate::runner::Manifest> {
    if review["action"] != "access" || review["edit"] == true {
        return Err(invalid("Choose accounts when reviewing tool access."));
    }
    serde_json::from_value(review["manifest"].clone()).map_err(|_| ApiError::internal())
}

async fn get_request(
    Extension(ws): Extension<Arc<Workspace>>,
    user: Principal,
    Path(id): Path<String>,
) -> Reply<(StatusCode, Json<Value>)> {
    let request = ws.request(&id, &user)?;
    let mut result = display(&ws, &request);
    let agent = request.actor;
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
        .await;
        let message = match current {
            Ok(now)
                if now["execution"] == control["execution"]
                    && now["revision"] == control["revision"] =>
            {
                review["control"] = now;
                None
            }
            Ok(_) => Some("Schedule or accounts changed. Ask your agent for a new request."),
            Err(ApiError(StatusCode::NOT_FOUND, _)) => Some(
                "This schedule is no longer available. Deny the request or ask your agent for a new one.",
            ),
            Err(ApiError(StatusCode::CONFLICT, reason)) => Some(reason),
            Err(error) => return Err(error),
        };
        if let Some(message) = message {
            let mut conflict = json!({"error": message});
            if let Some(deadline) = request.decision_due_at {
                decision_deadline(&mut conflict, deadline);
            }
            return Ok((StatusCode::CONFLICT, Json(conflict)));
        }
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
            match ws.host.accounts.authorized_accounts(
                app,
                crate::access::Caller::Agent(&agent),
                &slot,
            ) {
                Ok(links) => {
                    let names = links.into_iter().map(|link| link.label).collect::<Vec<_>>();
                    labels.insert(name.clone(), json!(names));
                }
                Err(crate::access::AccountError::Forbidden) => continue,
                Err(error) => return Err(error.into()),
            }
        }
        if pending
            && review["action"] == "access"
            && review["edit"] != true
            && let Some(options) =
                ws.host
                    .accounts
                    .workspace_account_options(&agent, app, &account_scope(review)?)?
        {
            review["account_options"] = json!(options);
        }
        review["linked"] = Value::Object(labels);
    }
    Ok((StatusCode::OK, Json(result)))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Decision {
    approve: bool,
    accounts: Option<AccountSelection>,
}

async fn decide(
    Extension(ws): Extension<Arc<Workspace>>,
    user: Principal,
    Path(id): Path<String>,
    Json(decision): Json<Decision>,
) -> Reply<Json<Value>> {
    let request = ws.request(&id, &user)?;
    let change = request.change.ok_or_else(already_decided)?;
    if decision.accounts.is_some() && !matches!(change, Change::Access(_)) {
        return Err(invalid("Choose accounts when reviewing tool access."));
    }
    ws.claim(&id, decision.approve)?;
    if !decision.approve {
        return Ok(Json(display(&ws, &ws.request(&id, &user)?)));
    }
    tokio::spawn(async move {
        let reviewer = user.clone().reviewing(&request.actor);
        let receipt = ws
            .apply(
                &id,
                &reviewer,
                &request.actor,
                change,
                &request.review,
                decision.accounts.as_ref(),
            )
            .await
            .unwrap_or_else(|e| json!({"status":"failed","error":e.1}));
        let changed = ws
            .approvals
            .db
            .lock()
            .map_err(|_| ApiError::internal())?
            .execute(
                "UPDATE workspace_requests SET receipt=?2, expires_at=?3+86400000
             WHERE id=?1 AND expires_at IS NULL",
                params![id, receipt.to_string(), now_millis()],
            )
            .map_err(internal)?;
        if changed != 1 {
            return Err(ApiError(
                StatusCode::CONFLICT,
                "The agent disconnected. Check Activity before trying this change again.",
            ));
        }
        Ok(Json(display(&ws, &ws.request(&id, &user)?)))
    })
    .await
    .map_err(|_| ApiError::internal())?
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
        let mut jobs = ws
            .host
            .jobs()?
            .pending_reviews(&user, &ws.host.accounts)
            .map_err(|_| ApiError::internal())?;
        let contexts = crate::jobs::selections::review_contexts(
            &ws.host,
            &user,
            jobs.iter().filter_map(|job| job["id"].as_str()),
        )
        .map_err(|_| ApiError::internal())?;
        for job in &mut jobs {
            if let Some(context) = job["id"].as_str().and_then(|id| contexts.get(id)) {
                if context.version_unavailable {
                    job["version_unavailable"] = json!(true);
                }
                if let Some(issue) = &context.issue {
                    job["account_change"] = json!(issue.account_change);
                }
                if let Some(plan) = &context.plan {
                    job["plan"] = json!(plan);
                }
            }
        }
        let tools =
            crate::mcp::approvals::waiting(&approvals, &user).map_err(|_| ApiError::internal())?;
        let requests = ws.pending(&user)?;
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        access::{
            Accounts, Transport,
            users::{Users, fixture_principal},
        },
        net::PublicHttp,
        service::{Profile, hosted_test_state},
    };
    use std::time::Duration;

    #[tokio::test]
    #[ignore = "Requires pinned runner assets in RUNTAP_TEST_ASSETS"]
    async fn claimed_workspace_install_outlives_browser_but_not_revocation() {
        let home = tempfile::tempdir().unwrap();
        let profile = Profile::open(Some(home.path().join("profile"))).unwrap();
        let accounts = Arc::new(Accounts::open(profile.dir()).unwrap());
        let users = Arc::new(Users::open(profile.dir()).unwrap());
        let owner = fixture_principal(profile.dir(), "owner");
        let assets = std::env::var("RUNTAP_TEST_ASSETS").unwrap();
        let host = hosted_test_state(
            profile,
            accounts.clone(),
            users,
            PublicHttp::new().unwrap(),
            Some(std::path::Path::new(&assets)),
            "https://runtap.test",
        );
        let store = Arc::new(Approvals::open(host.profile_dir(), accounts.clone(), None).unwrap());
        let ws = Arc::new(Workspace::new(host.clone(), store));
        for (app, revoke) in [("keep", false), ("withdraw", true)] {
            let origin = "https://runtap.test/mcp";
            let grant = accounts
                .issue_workspace(&owner, origin, Transport::Http, Duration::from_secs(60))
                .unwrap();
            let agent = accounts
                .authenticate_agent(grant.token(), origin, Transport::Http)
                .unwrap();
            let proposal = ws
                .propose(
                    &agent,
                    Proposal::Install {
                        app: app.into(),
                        entry: Some("ledger".into()),
                        tools: vec![],
                        origin: None,
                    },
                )
                .await
                .ok()
                .unwrap();
            let id = proposal["request_id"].as_str().unwrap();
            let hold = host.lock_app_lifecycle(app).await;
            let response = tokio::spawn(decide(
                Extension(ws.clone()),
                owner.clone(),
                Path(id.to_owned()),
                Json(Decision {
                    approve: true,
                    accounts: None,
                }),
            ));
            let wait_for = |state: &'static str| {
                let (agent, ws) = (agent.clone(), ws.clone());
                tokio::time::timeout(Duration::from_secs(15), async move {
                    loop {
                        let current = ws.status(&agent, id).ok().unwrap();
                        if current["status"] == state {
                            return;
                        }
                        assert!(
                            matches!(current["status"].as_str(), Some("pending" | "applying")),
                            "{current}"
                        );
                        tokio::time::sleep(Duration::from_millis(10)).await;
                    }
                })
            };
            wait_for("applying").await.unwrap();
            if revoke {
                accounts.revoke_agent(&owner, agent.grant_id()).unwrap();
                drop(hold);
                assert!(response.await.unwrap().is_err());
                assert!(!accounts.app_exists(app).unwrap());
                assert!(!host.apps.database_path_occupied(app).unwrap());
            } else {
                response.abort();
                assert!(response.await.is_err());
                drop(hold);
                wait_for("approved").await.unwrap();
                assert!(accounts.owns_app(app, &owner).unwrap());
            }
        }
    }

    #[test]
    fn reviews_survive_restart_once_and_only_for_the_original_grant() {
        let home = tempfile::tempdir().unwrap();
        let profile = Profile::open(Some(home.path().join("profile"))).unwrap();
        let accounts = Arc::new(Accounts::open(profile.dir()).unwrap());
        let users = Arc::new(Users::open(profile.dir()).unwrap());
        let owner = fixture_principal(profile.dir(), "owner");
        let colleague = fixture_principal(profile.dir(), "colleague");
        let host = hosted_test_state(
            profile,
            accounts.clone(),
            users,
            PublicHttp::new().unwrap(),
            None,
            "https://runtap.test",
        );
        let open = || {
            Workspace::new(
                host.clone(),
                Arc::new(Approvals::open(host.profile_dir(), accounts.clone(), None).unwrap()),
            )
        };
        let issue = || {
            let origin = "https://runtap.test/mcp";
            let grant = accounts
                .issue_workspace(&owner, origin, Transport::Http, Duration::from_secs(60))
                .unwrap();
            accounts
                .authenticate_agent(grant.token(), origin, Transport::Http)
                .unwrap()
        };
        let agent = issue();
        let other = issue();
        let workspace = open();
        let submit = |tool: &str| {
            workspace
                .submit(
                    &agent,
                    json!({"app":"summary","action":"access","tools":[tool]}),
                    Change::Access("version-a".into()),
                )
                .ok()
                .unwrap()["request_id"]
                .as_str()
                .unwrap()
                .to_string()
        };
        let pending = submit("list");
        assert_eq!(
            submit("list"),
            pending,
            "retry must recover a pending decision"
        );
        let interrupted = submit("get");
        let denied = submit("update");
        let expired = submit("delete");
        workspace.claim(&interrupted, true).ok().unwrap();
        let expiry: Option<i64> = workspace
            .approvals
            .db
            .lock()
            .unwrap()
            .query_row(
                "SELECT expires_at FROM workspace_requests WHERE id=?1",
                [&interrupted],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(
            expiry, None,
            "submission expiry cannot delete a claimed request"
        );
        workspace.claim(&denied, false).ok().unwrap();
        workspace
            .approvals
            .db
            .lock()
            .unwrap()
            .execute(
                "UPDATE workspace_requests SET expires_at=0 WHERE id=?1",
                [&expired],
            )
            .unwrap();
        drop(workspace);
        let workspace = open();
        let before = now_millis();
        let inbox = workspace.pending(&owner).ok().unwrap();
        assert_eq!(inbox.len(), 2);
        let request = workspace.request(&pending, &owner).ok().unwrap();
        let deadline = &request.grant["expires_at"];
        assert_eq!(display(&workspace, &request)["decision_due_at"], *deadline);
        let item = inbox.iter().find(|item| item["id"] == pending).unwrap();
        let listed = item["server_time"].as_i64().unwrap();
        assert!((before..=now_millis()).contains(&listed));
        assert_eq!(
            *item,
            json!({
                "id":pending,"app":"summary","action":"access","status":"pending",
                "decision_due_at":deadline,"server_time":listed,"name":"list","command":null,
            })
        );
        assert!(inbox.contains(
            &json!({"id":interrupted,"app":"summary","action":"access","status":"uncertain"})
        ));
        for id in [&denied, &interrupted] {
            let receipt = display(&workspace, &workspace.request(id, &owner).ok().unwrap());
            assert!(receipt.get("decision_due_at").is_none());
        }
        assert!(workspace.pending(&colleague).ok().unwrap().is_empty());
        assert!(workspace.request(&pending, &colleague).is_err());
        assert!(workspace.status(&other, &pending).is_err());
        assert!(workspace.status(&agent, &expired).is_err());
        for (id, status) in [(&denied, "denied"), (&interrupted, "uncertain")] {
            assert_eq!(workspace.status(&agent, id).ok().unwrap()["status"], status);
            assert!(workspace.claim(id, true).is_err());
        }
        assert_eq!(request.receipt["status"], "pending");
        assert!(matches!(request.change, Some(Change::Access(version)) if version=="version-a"));
        let claims = std::thread::scope(|s| {
            let approvals = (0..4)
                .map(|_| s.spawn(|| workspace.claim(&pending, true).is_ok()))
                .collect::<Vec<_>>();
            approvals
                .into_iter()
                .filter_map(|task| task.join().ok())
                .filter(|won| *won)
                .count()
        });
        assert_eq!(claims, 1);
        accounts.revoke_agent(&owner, agent.grant_id()).unwrap();
        assert!(workspace.request(&pending, &owner).is_err());
        assert!(workspace.status(&agent, &pending).is_err());
    }
}
