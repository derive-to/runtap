use std::{
    collections::BTreeSet,
    path::Path as FsPath,
    sync::{Arc, Mutex},
    time::{Duration, UNIX_EPOCH},
};

use axum::{
    Extension, Json, Router,
    extract::{DefaultBodyLimit, Path},
    http::{HeaderMap, StatusCode, header},
    response::{ErrorResponse, IntoResponse, Response, Result as HttpResult},
    routing::{delete, get, post},
};
use rmcp::{
    ErrorData,
    model::{JsonObject, Tool, ToolAnnotations},
};
use rusqlite::{Connection, OptionalExtension, Row, params};
use serde::Deserialize;
use serde_json::{Value, json};

use super::{
    ToolOutcome,
    form_input::{BrowserAnswer, BrowserForms},
};
use crate::{
    access::{AccountError, Accounts, AuthorizedAgent, Principal, random_secret},
    apps::{
        StoreError,
        runtime::{
            AppRuntime, InvocationError, InvocationReview, InvokeAs, PreparedInvocation, Proposal,
        },
    },
    service::HostState,
};

pub(super) const STATUS_TOOL: &str = "__runtap.approval";
const MAX_PAYLOAD: usize = 4 * 1024 * 1024;
const INPUT_TOO_LARGE: &str = "approval_input_too_large";
const INPUT_LIMIT_MESSAGE: &str =
    "The request exceeds the 4 MiB JSON limit. Shorten the text or include fewer items.";
const DEFAULT_RULE_TTL_SECS: u64 = 7 * 24 * 60 * 60;
const MAX_RULE_TTL_SECS: u64 = 30 * 24 * 60 * 60;
const MAX_RULE_FIELDS: usize = 32;
type Reply<T> = Result<T, StatusCode>;

pub struct Approvals {
    pub(super) db: Mutex<Connection>,
    live_programs: Mutex<BTreeSet<String>>,
    accounts: Arc<Accounts>,
    runtime: Option<AppRuntime>,
    forms: BrowserForms,
    events: crate::service::events::EventBus,
}

pub(super) struct ApprovalRequest {
    pub(super) id: String,
}

impl ApprovalRequest {
    pub(super) fn url(&self, origin: &str) -> String {
        format!("{origin}/approvals?approval={}", self.id)
    }

    pub(super) fn receipt(&self, url: Option<&str>) -> Value {
        let mut receipt =
            json!({"status":"approval_required","approval_id":self.id,"status_tool":STATUS_TOOL});
        if let Some(url) = url {
            receipt["approval_url"] = json!(url);
        }
        receipt
    }
}

struct Entry {
    id: String,
    app: String,
    tool: String,
    version: String,
    input: String,
    state: String,
    created_at: i64,
    result: Option<String>,
    grant: String,
    program: Option<String>,
    destinations: Option<String>,
}

impl Entry {
    fn read(row: &Row<'_>) -> rusqlite::Result<Self> {
        Ok(Self {
            id: row.get(0)?,
            app: row.get(1)?,
            tool: row.get(2)?,
            version: row.get(3)?,
            input: row.get(4)?,
            state: row.get(5)?,
            created_at: row.get(6)?,
            result: row.get(7)?,
            grant: row.get(8)?,
            program: row.get(9)?,
            destinations: row.get(10)?,
        })
    }

    fn browser_view(&self) -> Reply<Value> {
        let destinations = self
            .destinations
            .as_deref()
            .map(serde_json::from_str::<Value>)
            .transpose()
            .map_err(internal)?;
        let requester = if self.grant.is_empty() {
            "Dashboard"
        } else if self.grant.starts_with("cli:") {
            "CLI"
        } else {
            &self.grant
        };
        Ok(json!({
            "destinations":destinations.and_then(|snapshot| snapshot.get("display").cloned()),
            "requester":requester,
            "input_json":self.input,
            "id":self.id, "app":self.app, "tool":self.tool, "version":self.version,
            "state":self.state, "created_at":self.created_at,
            "input":serde_json::from_str::<Value>(&self.input).map_err(internal)?,
        }))
    }

    fn receipt(&self) -> Result<Value, ErrorData> {
        let mut receipt = json!({"approval_id":self.id, "status":self.state});
        self.include_result(&mut receipt)
            .map_err(|_| ErrorData::internal_error("Approval result unavailable", None))?;
        Ok(receipt)
    }

    fn include_result(&self, receipt: &mut Value) -> serde_json::Result<()> {
        if let Some(result) = &self.result {
            receipt["result"] = serde_json::from_str(result)?;
        } else if self.state == "succeeded" {
            receipt["result_omitted"] = json!(true);
            receipt["message"] = json!(
                "The tool ran successfully. The result exceeded 4 MiB, so Runtap did not save it. Check the destination instead of running the tool again."
            );
        }
        Ok(())
    }
}

pub(super) enum SubmitError {
    Invocation(InvocationError),
    Approval(ErrorData),
}

impl Approvals {
    pub(super) fn open(
        profile: &FsPath,
        accounts: Arc<Accounts>,
        runtime: Option<AppRuntime>,
    ) -> rusqlite::Result<Self> {
        let db = Connection::open(profile.join("host.sqlite"))?;
        db.busy_timeout(Duration::from_secs(2))?;
        db.pragma_update(None, "foreign_keys", true)?;
        db.execute_batch(
            "CREATE TABLE IF NOT EXISTS workspace_requests (
                id TEXT PRIMARY KEY NOT NULL,
                grant_id TEXT NOT NULL REFERENCES workspace_grants(grant_id) ON DELETE CASCADE,
                expires_at INTEGER, review TEXT NOT NULL,
                pending TEXT, receipt TEXT NOT NULL
             ) WITHOUT ROWID;
             UPDATE workspace_requests SET expires_at=unixepoch('subsec')*1000+86400000, receipt=json_object('status','uncertain','error','Runtap stopped during approval. Check the app or automation before requesting this change again.')
               WHERE receipt->>'status'='applying';
             CREATE TABLE IF NOT EXISTS mcp_approvals (
                 id TEXT PRIMARY KEY NOT NULL, owner TEXT NOT NULL, grant_id TEXT NOT NULL,
                 app TEXT NOT NULL, tool TEXT NOT NULL, version TEXT NOT NULL, input TEXT NOT NULL,
                 state TEXT NOT NULL CHECK(state IN ('waiting','running','succeeded','denied','uncertain')),
                 created_at INTEGER NOT NULL, result TEXT, program TEXT
             ) WITHOUT ROWID;
             CREATE TABLE IF NOT EXISTS approval_destinations (
                 id TEXT PRIMARY KEY NOT NULL REFERENCES mcp_approvals(id), snapshot TEXT NOT NULL
             ) WITHOUT ROWID;
             CREATE INDEX IF NOT EXISTS mcp_approvals_by_owner ON mcp_approvals(owner,created_at);
             CREATE INDEX IF NOT EXISTS mcp_approvals_by_grant ON mcp_approvals(grant_id,owner);
             CREATE TABLE IF NOT EXISTS approval_rules (
                 id TEXT PRIMARY KEY NOT NULL,
                 subject TEXT NOT NULL,
                 grant TEXT NOT NULL,
                 app TEXT NOT NULL,
                 tool TEXT NOT NULL,
                 scope TEXT NOT NULL CHECK(scope IN ('tool','exact_input','fields')),
                 match_json TEXT,
                 created_at INTEGER NOT NULL,
                 expires_at INTEGER NOT NULL
             ) WITHOUT ROWID;
             CREATE INDEX IF NOT EXISTS approval_rules_lookup ON approval_rules(subject,grant,app,tool,expires_at);
             UPDATE mcp_approvals SET state='uncertain' WHERE state='running';
             UPDATE mcp_approvals SET state='denied' WHERE program IS NOT NULL AND state='waiting';",
        )?;
        Self::prune_requests(&db, crate::jobs::now_millis())?;
        Ok(Self {
            db: Mutex::new(db),
            live_programs: Mutex::default(),
            accounts,
            runtime,
            forms: BrowserForms::default(),
            events: crate::service::events::EventBus::new(),
        })
    }

    pub(super) fn with_events(mut self, events: crate::service::events::EventBus) -> Self {
        self.events = events;
        self
    }

    pub(super) fn prune_requests(db: &Connection, now: i64) -> rusqlite::Result<()> {
        db.execute(
            "UPDATE workspace_requests SET pending=NULL,
                receipt=json_object('status','expired'),
                review=json_set(json_remove(review,'$.manifest'),'$.reviewed',
                    coalesce(review->>'reviewed',review->>'$.manifest.reviewed'))
             WHERE pending IS NOT NULL AND expires_at<=?1 AND review->>'action' IN ('access','install')",
            [now],
        )?;
        db.execute(
            "DELETE FROM workspace_requests WHERE expires_at<=?1
                AND (expires_at<=?1-86400000 OR receipt->>'status'!='expired')",
            [now],
        )?;
        db.execute("DELETE FROM approval_rules WHERE expires_at<=?1", [now])?;
        Ok(())
    }

    pub(super) async fn submit(
        &self,
        runtime: &AppRuntime,
        prepared: PreparedInvocation,
        program: Option<&str>,
    ) -> Result<ToolOutcome, SubmitError> {
        let mut pending = match runtime
            .review_invocation(prepared)
            .await
            .map_err(SubmitError::Invocation)?
        {
            InvocationReview::Ready(call) => {
                return runtime
                    .invoke_prepared(call)
                    .await
                    .map(ToolOutcome::Completed)
                    .map_err(SubmitError::Invocation);
            }
            InvocationReview::Pending(call) => call,
        };
        let destinations = pending
            .review_destinations(&self.accounts)
            .map_err(SubmitError::Invocation)?;
        let proposal = pending.proposal();
        let (owner, grant_id) = self
            .authorize_proposal(&proposal, program)
            .map_err(SubmitError::Approval)?;
        if self
            .matches_rule(
                owner.subject(),
                &grant_id,
                proposal.app,
                proposal.tool,
                proposal.input,
                crate::jobs::now_millis(),
            )
            .map_err(SubmitError::Approval)?
        {
            let audit_id = self
                .record_auto_approved(&proposal, owner, &grant_id, program, destinations)
                .map_err(SubmitError::Approval)?;
            let reviewed = InvocationReview::Pending(pending).approved();
            let result = runtime.invoke_prepared(reviewed).await;
            if self
                .finish_outcome(&audit_id, result.as_ref().ok())
                .is_err()
            {
                eprintln!("Could not record a rule-approved call's outcome.");
            }
            return result
                .map(ToolOutcome::Completed)
                .map_err(SubmitError::Invocation);
        }
        self.request_for(proposal, program, destinations)
            .map(ToolOutcome::ApprovalRequired)
            .map_err(SubmitError::Approval)
    }

    fn authorize_proposal<'a>(
        &self,
        proposal: &Proposal<'a>,
        program: Option<&str>,
    ) -> Result<(&'a Principal, String), ErrorData> {
        let forbidden = || ErrorData::invalid_params("Tool unavailable", None);
        match proposal.caller {
            InvokeAs::Agent(actor) => {
                self.accounts
                    .check_agent_tool(actor, proposal.app, proposal.tool, Some(proposal.read_only))
                    .map_err(|_| forbidden())?;
                Ok((actor.principal(), actor.grant_id().to_owned()))
            }
            InvokeAs::User(owner) if program.is_none() => Ok((
                owner,
                owner
                    .cli
                    .as_ref()
                    .map(|cli| cli.grant())
                    .unwrap_or_default(),
            )),
            _ => Err(forbidden()),
        }
    }

    fn record_auto_approved(
        &self,
        proposal: &Proposal<'_>,
        owner: &Principal,
        grant_id: &str,
        program: Option<&str>,
        destinations: Option<String>,
    ) -> Result<String, ErrorData> {
        let unavailable = |_| ErrorData::internal_error("Approval request unavailable", None);
        let input = serde_json::to_string(proposal.input)
            .map_err(|_| ErrorData::invalid_params("Invalid approval input", None))?;
        if input.len() > MAX_PAYLOAD {
            return Err(ErrorData::invalid_params(
                INPUT_LIMIT_MESSAGE,
                Some(json!({"reason": INPUT_TOO_LARGE})),
            ));
        }
        let id = random_secret()
            .map_err(|_| ErrorData::internal_error("Approval request unavailable", None))?;
        let mut conn = self
            .db
            .lock()
            .map_err(|_| ErrorData::internal_error("Approval request unavailable", None))?;
        let db = conn.transaction().map_err(unavailable)?;
        db.execute(
            "INSERT INTO mcp_approvals(id,owner,grant_id,app,tool,version,input,state,created_at,program)
             VALUES(?1,?2,?3,?4,?5,?6,?7,'running',?8,?9)",
            params![
                id,
                owner.subject(),
                grant_id,
                proposal.app,
                proposal.tool,
                proposal.version,
                input,
                UNIX_EPOCH.elapsed().unwrap_or_default().as_millis() as i64,
                program,
            ],
        )
        .map_err(unavailable)?;
        if let Some(snapshot) = destinations {
            db.execute(
                "INSERT INTO approval_destinations(id,snapshot) VALUES(?1,?2)",
                params![id, snapshot],
            )
            .map_err(unavailable)?;
        }
        db.commit().map_err(unavailable)?;
        self.events.publish("approvals");
        self.events.publish("activity");
        Ok(id)
    }

    fn matches_rule(
        &self,
        subject: &str,
        grant: &str,
        app: &str,
        tool: &str,
        input: &Value,
        now: i64,
    ) -> Result<bool, ErrorData> {
        let unavailable = |_| ErrorData::internal_error("Approval rules unavailable", None);
        let db = self
            .db
            .lock()
            .map_err(|_| ErrorData::internal_error("Approval rules unavailable", None))?;
        let mut stmt = db
            .prepare(
                "SELECT scope, match_json FROM approval_rules
                 WHERE subject=?1 AND grant=?2 AND app=?3 AND tool=?4 AND expires_at>?5",
            )
            .map_err(unavailable)?;
        let rows = stmt
            .query_map(params![subject, grant, app, tool, now], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, Option<String>>(1)?))
            })
            .map_err(unavailable)?;
        let mut canonical_input: Option<String> = None;
        for row in rows {
            let (scope, match_json) = row.map_err(unavailable)?;
            match scope.as_str() {
                "tool" => return Ok(true),
                "exact_input" => {
                    let Some(expected) = match_json else {
                        continue;
                    };
                    let got = match &canonical_input {
                        Some(cached) => cached.as_str(),
                        None => {
                            let encoded = canonical_json(input).map_err(|_| {
                                ErrorData::internal_error("Approval rules unavailable", None)
                            })?;
                            canonical_input.insert(encoded).as_str()
                        }
                    };
                    if got == expected {
                        return Ok(true);
                    }
                }
                "fields" => {
                    let Some(expected_raw) = match_json else {
                        continue;
                    };
                    let Ok(Value::Object(expected)) = serde_json::from_str::<Value>(&expected_raw)
                    else {
                        continue;
                    };
                    if expected.is_empty() {
                        continue;
                    }
                    let Some(actual) = input.as_object() else {
                        continue;
                    };
                    if expected
                        .iter()
                        .all(|(k, v)| actual.get(k).is_some_and(|got| canonicalize(got) == *v))
                    {
                        return Ok(true);
                    }
                }
                _ => {}
            }
        }
        Ok(false)
    }

    #[cfg(test)]
    fn create_rule(
        &self,
        subject: &str,
        grant: &str,
        app: &str,
        tool: &str,
        rule: &PreparedRule,
    ) -> Reply<String> {
        let now = crate::jobs::now_millis();
        let expires_at = now.saturating_add(rule.ttl_ms);
        let id = random_secret().map_err(internal)?;
        let mut conn = self.db.lock().map_err(internal)?;
        let db = conn.transaction().map_err(internal)?;
        db.execute("DELETE FROM approval_rules WHERE expires_at<=?1", [now])
            .map_err(internal)?;
        db.execute(
            "DELETE FROM approval_rules
             WHERE subject=?1 AND grant=?2 AND app=?3 AND tool=?4 AND scope=?5 AND match_json IS ?6",
            params![subject, grant, app, tool, rule.scope, rule.match_json],
        )
        .map_err(internal)?;
        db.execute(
            "INSERT INTO approval_rules(id,subject,grant,app,tool,scope,match_json,created_at,expires_at)
             VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9)",
            params![
                id,
                subject,
                grant,
                app,
                tool,
                rule.scope,
                rule.match_json,
                now,
                expires_at
            ],
        )
        .map_err(internal)?;
        db.commit().map_err(internal)?;
        self.events.publish("approvals");
        Ok(id)
    }

    fn list_rules(&self, owner: &Principal) -> Reply<Vec<Value>> {
        let now = crate::jobs::now_millis();
        let db = self.db.lock().map_err(internal)?;
        let mut stmt = db
            .prepare(
                "SELECT id,subject,grant,app,tool,scope,match_json,created_at,expires_at
                 FROM approval_rules WHERE subject=?1 AND expires_at>?2
                 ORDER BY created_at DESC, id",
            )
            .map_err(internal)?;
        let mut rules = Vec::new();
        for row in stmt
            .query_map(params![owner.subject(), now], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, String>(3)?,
                    row.get::<_, String>(4)?,
                    row.get::<_, String>(5)?,
                    row.get::<_, Option<String>>(6)?,
                    row.get::<_, i64>(7)?,
                    row.get::<_, i64>(8)?,
                ))
            })
            .map_err(internal)?
        {
            let (id, subject, grant, app, tool, scope, match_json, created_at, expires_at) =
                row.map_err(internal)?;
            let matched = match_json
                .as_deref()
                .map(serde_json::from_str::<Value>)
                .transpose()
                .map_err(internal)?;
            rules.push(json!({
                "id": id,
                "subject": subject,
                "grant": grant,
                "app": app,
                "tool": tool,
                "scope": scope,
                "match": matched,
                "created_at": created_at,
                "expires_at": expires_at,
            }));
        }
        Ok(rules)
    }

    fn delete_rule(&self, owner: &Principal, id: &str) -> Reply<()> {
        let deleted = self
            .db
            .lock()
            .map_err(internal)?
            .execute(
                "DELETE FROM approval_rules WHERE id=?1 AND subject=?2",
                params![id, owner.subject()],
            )
            .map_err(internal)?;
        if deleted == 0 {
            return Err(StatusCode::NOT_FOUND);
        }
        self.events.publish("approvals");
        Ok(())
    }

    fn request_for(
        &self,
        proposal: Proposal<'_>,
        program: Option<&str>,
        destinations: Option<String>,
    ) -> Result<ApprovalRequest, ErrorData> {
        let (owner, grant_id) = self.authorize_proposal(&proposal, program)?;
        let Proposal {
            app,
            tool,
            version,
            input,
            ..
        } = proposal;
        let unavailable = |_| ErrorData::internal_error("Approval request unavailable", None);
        let input = serde_json::to_string(input)
            .map_err(|_| ErrorData::invalid_params("Invalid approval input", None))?;
        if input.len() > MAX_PAYLOAD {
            return Err(ErrorData::invalid_params(
                INPUT_LIMIT_MESSAGE,
                Some(json!({"reason": INPUT_TOO_LARGE})),
            ));
        }
        let mut conn = self
            .db
            .lock()
            .map_err(|_| ErrorData::internal_error("Approval request unavailable", None))?;
        let db = conn.transaction().map_err(unavailable)?;
        let owner = owner.subject();
        let duplicate = db
            .query_row(
                "SELECT id FROM mcp_approvals LEFT JOIN approval_destinations USING(id)
                 WHERE owner=?1 AND grant_id=?2 AND app=?3 AND tool=?4 AND version=?5
                   AND input=?6 AND program IS ?7 AND snapshot IS ?8 AND state='waiting' ORDER BY created_at,id LIMIT 1",
                params![
                    owner,
                    grant_id,
                    app,
                    tool,
                    version,
                    input,
                    program, destinations
                ],
                |row| row.get::<_, String>(0),
            )
            .optional()
            .map_err(unavailable)?;
        if let Some(id) = duplicate {
            return Ok(ApprovalRequest { id });
        }
        let id = random_secret()
            .map_err(|_| ErrorData::internal_error("Approval request unavailable", None))?;
        let inserted = db.execute(
            "INSERT INTO mcp_approvals(id,owner,grant_id,app,tool,version,input,state,created_at,program)
             SELECT ?1,?2,?3,?4,?5,?6,?7,'waiting',?8,?9 WHERE (
                 SELECT count(*) FROM mcp_approvals WHERE owner=?2 AND state IN ('waiting','running')
             )<64",
            params![id, owner, grant_id, app, tool,
                version, input, UNIX_EPOCH.elapsed().unwrap_or_default().as_millis() as i64, program],
        ).map_err(unavailable)?;
        if inserted == 0 {
            return Err(ErrorData::internal_error(
                "Too many pending approvals",
                None,
            ));
        }
        if let Some(snapshot) = destinations {
            db.execute(
                "INSERT INTO approval_destinations(id,snapshot) VALUES(?1,?2)",
                params![id, snapshot],
            )
            .map_err(unavailable)?;
        }
        db.commit().map_err(unavailable)?;
        self.events.publish("approvals");
        self.events.publish("activity");
        Ok(ApprovalRequest { id })
    }

    pub(super) fn open_program(&self, program: &str) -> Reply<()> {
        self.live_programs
            .lock()
            .map_err(internal)?
            .insert(program.to_owned());
        Ok(())
    }

    pub(super) fn close_program(&self, actor: &AuthorizedAgent, program: &str) -> Reply<()> {
        self.live_programs.lock().map_err(internal)?.remove(program);
        let changed = self
            .db
            .lock()
            .map_err(internal)?
            .execute(
                "UPDATE mcp_approvals SET state='denied'
             WHERE owner=?1 AND grant_id=?2 AND program=?3 AND state='waiting'",
                params![actor.principal().subject(), actor.grant_id(), program],
            )
            .map_err(internal)?;
        if changed > 0 {
            self.events.publish("approvals");
        }
        Ok(())
    }

    pub(super) fn can_list_status(&self, actor: &AuthorizedAgent) -> bool {
        self.db
            .lock()
            .ok()
            .and_then(|db| {
                db.query_row(
                    "SELECT EXISTS(SELECT 1 FROM mcp_approvals WHERE grant_id=?1 AND owner=?2)",
                    params![actor.grant_id(), actor.principal().subject()],
                    |row| row.get::<_, bool>(0),
                )
                .ok()
            })
            .unwrap_or(false)
    }

    pub(super) fn status(
        &self,
        actor: &AuthorizedAgent,
        input: JsonObject,
    ) -> Result<Value, ErrorData> {
        let unavailable = || ErrorData::invalid_params("Approval unavailable", None);
        if input.len() != 1 {
            return Err(unavailable());
        }
        let id = input
            .get("approval_id")
            .and_then(Value::as_str)
            .ok_or_else(unavailable)?;
        let entry = self
            .entry(actor.principal(), id)
            .map_err(|_| unavailable())?;
        if entry.grant != actor.grant_id()
            || self.runtime.as_ref().is_none_or(|runtime| {
                runtime
                    .require_agent_tool_at(actor, &entry.app, &entry.tool, &entry.version)
                    .is_err()
            })
        {
            return Err(unavailable());
        }
        entry.receipt()
    }

    fn entry(&self, owner: &Principal, id: &str) -> Reply<Entry> {
        let db = self.db.lock().map_err(internal)?;
        db.query_row(
            "SELECT id,app,tool,version,input,state,created_at,result,grant_id,program,snapshot
             FROM mcp_approvals LEFT JOIN approval_destinations USING(id) WHERE id=?1 AND owner=?2",
            params![id, owner.subject()],
            Entry::read,
        )
        .optional()
        .map_err(internal)?
        .ok_or(StatusCode::NOT_FOUND)
    }

    fn decision_entry(&self, owner: &Principal, id: &str) -> Reply<Entry> {
        let entry = self.entry(owner, id)?;
        if owner.cli.is_some() && !self.accounts.can_use(&entry.app, owner).map_err(internal)? {
            return Err(StatusCode::NOT_FOUND);
        }
        Ok(entry)
    }

    fn change(
        &self,
        owner: &Principal,
        id: &str,
        state: &str,
        input: Option<&Value>,
        remember: Option<(&str, &str, &str, &PreparedRule)>,
    ) -> Reply<()> {
        let input = input
            .map(serde_json::to_string)
            .transpose()
            .map_err(internal)?;
        if input
            .as_ref()
            .is_some_and(|input| input.len() > MAX_PAYLOAD)
        {
            return Err(StatusCode::PAYLOAD_TOO_LARGE);
        }
        let mut conn = self.db.lock().map_err(internal)?;
        let tx = conn.transaction().map_err(internal)?;
        let changed = tx
            .execute(
                "UPDATE mcp_approvals SET state=?3,input=coalesce(?4,input)
             WHERE id=?1 AND owner=?2 AND state='waiting'",
                params![id, owner.subject(), state, input],
            )
            .map_err(internal)?;
        if changed != 1 {
            return Err(StatusCode::CONFLICT);
        }
        if let Some((grant, app, tool, rule)) = remember {
            let now = crate::jobs::now_millis();
            let expires_at = now.saturating_add(rule.ttl_ms);
            let rule_id = random_secret().map_err(internal)?;
            tx.execute("DELETE FROM approval_rules WHERE expires_at<=?1", [now])
                .map_err(internal)?;
            tx.execute(
                "DELETE FROM approval_rules
                 WHERE subject=?1 AND grant=?2 AND app=?3 AND tool=?4 AND scope=?5 AND match_json IS ?6",
                params![owner.subject(), grant, app, tool, rule.scope, rule.match_json],
            )
            .map_err(internal)?;
            tx.execute(
                "INSERT INTO approval_rules(id,subject,grant,app,tool,scope,match_json,created_at,expires_at)
                 VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9)",
                params![
                    rule_id,
                    owner.subject(),
                    grant,
                    app,
                    tool,
                    rule.scope,
                    rule.match_json,
                    now,
                    expires_at
                ],
            )
            .map_err(internal)?;
        }
        tx.commit().map_err(internal)?;
        Ok(())
    }

    fn finish(&self, id: &str, result: Result<Value, InvocationError>) -> Reply<()> {
        self.finish_outcome(id, result.as_ref().ok())
    }

    fn finish_outcome(&self, id: &str, ok_value: Option<&Value>) -> Reply<()> {
        let state = if ok_value.is_some() {
            "succeeded"
        } else {
            "uncertain"
        };
        let result = ok_value
            .and_then(|value| serde_json::to_string(value).ok())
            .filter(|value| value.len() <= MAX_PAYLOAD);
        self.db
            .lock()
            .map_err(internal)?
            .execute(
                "UPDATE mcp_approvals SET state=?2,result=?3 WHERE id=?1 AND state='running'",
                params![id, state, result],
            )
            .map_err(internal)?;
        self.events.publish("approvals");
        self.events.publish("activity");
        Ok(())
    }
}

pub(super) fn status_tool() -> Tool {
    let schema = json!({
        "type":"object","properties":{"approval_id":{"type":"string"}},
        "required":["approval_id"],"additionalProperties":false,
    });
    let Value::Object(schema) = schema else {
        unreachable!()
    };
    Tool::new_with_raw(
        STATUS_TOOL,
        Some("Read the outcome of an approved tool call".into()),
        Arc::new(schema),
    )
    .annotate(ToolAnnotations::new().read_only(true))
}

pub(super) fn waiting(store: &Approvals, owner: &Principal) -> Reply<i64> {
    store
        .db
        .lock()
        .map_err(internal)?
        .query_row(
            "SELECT count(*) FROM mcp_approvals WHERE owner=?1 AND state='waiting'",
            [owner.subject()],
            |row| row.get(0),
        )
        .map_err(internal)
}

pub(super) fn routes(approvals: Arc<Approvals>) -> Router<HostState> {
    let report_limit = axum::middleware::map_response(input_limit_response);
    Router::new()
        .route("/api/mcp/approvals", get(list))
        .route("/api/mcp/approvals/{id}", get(browser_receipt))
        .route(
            "/api/mcp/approvals/{id}/approve",
            post(approve)
                .layer(DefaultBodyLimit::max(MAX_PAYLOAD))
                .layer(report_limit.clone()),
        )
        .route("/api/mcp/approvals/{id}/deny", post(deny))
        .route("/api/mcp/approval-rules", get(list_rules))
        .route("/api/mcp/approval-rules/{id}", delete(delete_rule))
        .route("/api/mcp/forms/{id}", get(form_prompt).post(form_answer))
        .route(
            "/api/apps/{id}/tools/{tool}/dashboard-run",
            post(dashboard_run)
                .layer(DefaultBodyLimit::max(MAX_PAYLOAD))
                .layer(report_limit),
        )
        .layer(Extension(approvals))
}

async fn input_limit_response(response: Response) -> Response {
    if response.status() == StatusCode::PAYLOAD_TOO_LARGE {
        return (
            StatusCode::PAYLOAD_TOO_LARGE,
            Json(json!({"reason": INPUT_TOO_LARGE, "error": INPUT_LIMIT_MESSAGE})),
        )
            .into_response();
    }
    response
}

async fn dashboard_run(
    Extension(store): Extension<Arc<Approvals>>,
    owner: Principal,
    Path((app, tool)): Path<(String, String)>,
    headers: HeaderMap,
    Json(input): Json<Value>,
) -> Result<Response, crate::service::api::ApiError> {
    let runtime = store.runtime.as_ref().ok_or(crate::service::api::ApiError(
        StatusCode::SERVICE_UNAVAILABLE,
        "The app runner is unavailable.",
    ))?;
    let delivery = headers
        .get("x-runtap-form-session")
        .map(|session| {
            let session = session.to_str().map_err(|_| StatusCode::BAD_REQUEST)?;
            if session.len() != 32 {
                return Err(StatusCode::BAD_REQUEST);
            }
            store.forms.start(session, &owner)
        })
        .transpose()
        .map_err(|status| {
            crate::service::api::ApiError(status, "Tool input session is unavailable.")
        })?;
    let version = crate::service::api::expected_version(&headers)?;
    let prepared = runtime
        .prepare_invocation(&app, &tool, input, InvokeAs::User(owner.clone()), version)
        .await?
        .with_forms(delivery);
    match store.submit(runtime, prepared, None).await {
        Ok(ToolOutcome::Completed(result)) => {
            store.events.publish("activity");
            Ok(Json(json!({"status":"completed","result":result})).into_response())
        }
        Ok(ToolOutcome::ApprovalRequired(request)) => {
            Ok(Json(request.receipt(None)).into_response())
        }
        Err(SubmitError::Invocation(error)) => {
            Ok(crate::apps::web::invocation_error_response(error))
        }
        Err(SubmitError::Approval(ErrorData {
            data: Some(data), ..
        })) if data["reason"] == INPUT_TOO_LARGE => {
            Ok(StatusCode::PAYLOAD_TOO_LARGE.into_response())
        }
        Err(SubmitError::Approval(_)) => Err(crate::service::api::ApiError(
            StatusCode::CONFLICT,
            "The approval could not be saved.",
        )),
    }
}

async fn form_prompt(
    Extension(store): Extension<Arc<Approvals>>,
    owner: Principal,
    Path(id): Path<String>,
) -> Reply<Response> {
    let prompt = store.forms.view(&id, &owner)?;
    Ok(([(header::CACHE_CONTROL, "no-store")], Json(prompt)).into_response())
}

async fn form_answer(
    Extension(store): Extension<Arc<Approvals>>,
    owner: Principal,
    Path(id): Path<String>,
    Json(answer): Json<BrowserAnswer>,
) -> Reply<StatusCode> {
    store.forms.submit(&id, &owner, answer)?;
    Ok(StatusCode::NO_CONTENT)
}

async fn browser_receipt(
    Extension(store): Extension<Arc<Approvals>>,
    owner: Principal,
    Path(id): Path<String>,
) -> Reply<Response> {
    let entry = store.entry(&owner, &id)?;
    if let Some(cli) = &owner.cli
        && (entry.grant != cli.grant()
            || !cli.can_use(&entry.app)
            || !store
                .accounts
                .can_use(&entry.app, &owner)
                .map_err(internal)?)
    {
        return Err(StatusCode::NOT_FOUND);
    }
    let mut result = entry.browser_view()?;
    if entry.grant.is_empty() || entry.grant.starts_with("cli:") {
        entry.include_result(&mut result).map_err(internal)?;
    }
    Ok(([(header::CACHE_CONTROL, "no-store")], Json(result)).into_response())
}

#[derive(Deserialize)]
struct Reviewer {
    subject: Option<String>,
}

async fn list(
    Extension(store): Extension<Arc<Approvals>>,
    owner: Principal,
    axum::extract::Query(reviewer): axum::extract::Query<Reviewer>,
) -> Reply<Response> {
    if reviewer
        .subject
        .is_some_and(|subject| subject != owner.subject())
    {
        return Err(StatusCode::UNAUTHORIZED);
    }
    let db = store.db.lock().map_err(internal)?;
    let mut statement = db.prepare(
        "SELECT id,app,tool,version,input,state,created_at,result,grant_id,program,snapshot
         FROM mcp_approvals LEFT JOIN approval_destinations USING(id) WHERE owner=?1 ORDER BY (state='waiting') DESC,created_at DESC,id LIMIT 100",
    ).map_err(internal)?;
    let mut response = Vec::new();
    for row in statement
        .query_map([owner.subject()], Entry::read)
        .map_err(internal)?
    {
        response.push(row.map_err(internal)?.browser_view()?);
    }
    Ok(([(header::CACHE_CONTROL, "no-store")], Json(response)).into_response())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RememberRule {
    scope: String,
    #[serde(default)]
    fields: Vec<String>,
    ttl_seconds: Option<u64>,
}

struct PreparedRule {
    scope: String,
    match_json: Option<String>,
    ttl_ms: i64,
}

fn canonicalize(value: &Value) -> Value {
    match value {
        Value::Object(map) => {
            let sorted: std::collections::BTreeMap<&String, Value> =
                map.iter().map(|(k, v)| (k, canonicalize(v))).collect();
            Value::Object(sorted.into_iter().map(|(k, v)| (k.clone(), v)).collect())
        }
        Value::Array(items) => Value::Array(items.iter().map(canonicalize).collect()),
        other => other.clone(),
    }
}

fn canonical_json(value: &Value) -> Result<String, serde_json::Error> {
    serde_json::to_string(&canonicalize(value))
}

fn prepare_rule(remember: &RememberRule, input: &Value) -> Reply<PreparedRule> {
    let ttl_secs = remember.ttl_seconds.unwrap_or(DEFAULT_RULE_TTL_SECS);
    if ttl_secs == 0 || ttl_secs > MAX_RULE_TTL_SECS {
        return Err(StatusCode::BAD_REQUEST);
    }
    let ttl_ms = i64::try_from(ttl_secs)
        .ok()
        .and_then(|secs| secs.checked_mul(1000))
        .ok_or(StatusCode::BAD_REQUEST)?;
    let match_json = match remember.scope.as_str() {
        "tool" => {
            if !remember.fields.is_empty() {
                return Err(StatusCode::BAD_REQUEST);
            }
            None
        }
        "exact_input" => {
            if !remember.fields.is_empty() {
                return Err(StatusCode::BAD_REQUEST);
            }
            Some(canonical_json(input).map_err(internal)?)
        }
        "fields" => {
            if remember.fields.is_empty() || remember.fields.len() > MAX_RULE_FIELDS {
                return Err(StatusCode::BAD_REQUEST);
            }
            let obj = input.as_object().ok_or(StatusCode::BAD_REQUEST)?;
            let mut picked = std::collections::BTreeMap::new();
            for field in &remember.fields {
                if field.is_empty() {
                    return Err(StatusCode::BAD_REQUEST);
                }
                let value = obj.get(field).ok_or(StatusCode::BAD_REQUEST)?;
                picked.insert(field.as_str(), canonicalize(value));
            }
            Some(serde_json::to_string(&picked).map_err(internal)?)
        }
        _ => return Err(StatusCode::BAD_REQUEST),
    };
    Ok(PreparedRule {
        scope: remember.scope.clone(),
        match_json,
        ttl_ms,
    })
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Decision {
    input: Option<JsonObject>,
    remember: Option<RememberRule>,
}

async fn approve(
    Extension(store): Extension<Arc<Approvals>>,
    owner: Principal,
    Path(id): Path<String>,
    Json(decision): Json<Decision>,
) -> HttpResult<StatusCode> {
    let entry = store.decision_entry(&owner, &id)?;
    let from_cli = entry.grant.starts_with("cli:");
    if owner.cli.is_some() && !from_cli {
        return Err(StatusCode::FORBIDDEN.into());
    }
    let cli_caller = from_cli
        .then(|| store.accounts.resume_cli(&owner, &entry.grant, &entry.app))
        .transpose()
        .map_err(grant_rejection)?;
    if entry.state != "waiting" {
        return Err(closed_approval());
    }
    let runtime = store
        .runtime
        .clone()
        .ok_or(StatusCode::SERVICE_UNAVAILABLE)?;
    let caller = if let Some(caller) = cli_caller {
        InvokeAs::User(caller)
    } else if entry.grant.is_empty() {
        InvokeAs::User(owner.clone())
    } else {
        let mut agent = store
            .accounts
            .resume_agent(&owner, &entry.grant, &entry.app, &entry.tool)
            .map_err(super::grants::error_status)
            .map_err(grant_rejection)?;
        if let Some(snapshot) = &entry.destinations
            && let Some(account) =
                serde_json::from_str::<Value>(snapshot).map_err(internal)?["account"].as_str()
        {
            agent = agent.select_account(&entry.app, account);
        }
        InvokeAs::Agent(agent)
    };
    let input = match decision.input {
        Some(input) => Value::Object(input),
        None => serde_json::from_str(&entry.input).map_err(internal)?,
    };
    let prepared_rule = decision
        .remember
        .as_ref()
        .map(|remember| prepare_rule(remember, &input))
        .transpose()?;
    let mut prepared = runtime
        .prepare_invocation(
            &entry.app,
            &entry.tool,
            input.clone(),
            caller,
            Some(entry.version.clone()),
        )
        .await
        .map_err(|error| match error {
            InvocationError::Forbidden | InvocationError::Account(AccountError::Forbidden) => {
                approval_unavailable()
            }
            error => target_rejection(error),
        })?;
    if prepared
        .review_destinations(&store.accounts)
        .map_err(target_rejection)?
        != entry.destinations
    {
        return Err(rejection(
            StatusCode::CONFLICT,
            "account_changed",
            "The linked accounts changed. This includes renamed accounts. Deny this request and ask for a new one to review the current accounts.",
        ));
    }
    let reviewed = runtime
        .review_invocation(prepared)
        .await
        .map_err(invocation_status)?
        .approved();
    let app_name = entry.app.clone();
    let tool_name = entry.tool.clone();
    let grant_name = entry.grant.clone();
    let delivery = runtime
        .pin_job_target(entry.app, entry.version, || {
            let live = store.live_programs.lock().map_err(internal)?;
            if entry
                .program
                .as_ref()
                .is_some_and(|program| !live.contains(program))
            {
                return Err(StatusCode::CONFLICT);
            }
            let delivery = owner
                .cli
                .is_none()
                .then(|| store.forms.start(&id, &owner))
                .transpose()?;
            let remember = prepared_rule.as_ref().map(|rule| {
                (
                    grant_name.as_str(),
                    app_name.as_str(),
                    tool_name.as_str(),
                    rule,
                )
            });
            store.change(&owner, &id, "running", Some(&input), remember)?;
            Ok(delivery)
        })
        .map_err(target_rejection)?
        .map_err(decision_rejection)?;
    store.events.publish("approvals");
    store.events.publish("activity");
    let reviewed = reviewed.with_forms(delivery);
    tokio::spawn(async move {
        let result = runtime.invoke_prepared(reviewed).await;
        if store.finish(&id, result).is_err() {
            eprintln!("Could not record an approved call's outcome.");
        }
    });
    Ok(StatusCode::ACCEPTED)
}

async fn deny(
    Extension(store): Extension<Arc<Approvals>>,
    owner: Principal,
    Path(id): Path<String>,
) -> HttpResult<StatusCode> {
    let entry = store.decision_entry(&owner, &id)?;
    if owner.cli.is_some() {
        store
            .accounts
            .resume_cli(&owner, &entry.grant, &entry.app)?;
    }
    store
        .change(&owner, &id, "denied", None, None)
        .map_err(decision_rejection)?;
    store.events.publish("approvals");
    store.events.publish("activity");
    Ok(StatusCode::NO_CONTENT)
}

async fn list_rules(
    Extension(store): Extension<Arc<Approvals>>,
    owner: Principal,
) -> Reply<Response> {
    let rules = store.list_rules(&owner)?;
    Ok(([(header::CACHE_CONTROL, "no-store")], Json(rules)).into_response())
}

async fn delete_rule(
    Extension(store): Extension<Arc<Approvals>>,
    owner: Principal,
    Path(id): Path<String>,
) -> Reply<StatusCode> {
    store.delete_rule(&owner, &id)?;
    Ok(StatusCode::NO_CONTENT)
}

fn decision_rejection(status: StatusCode) -> ErrorResponse {
    match status {
        StatusCode::CONFLICT => closed_approval(),
        status => status.into(),
    }
}

fn target_rejection(error: InvocationError) -> ErrorResponse {
    match invocation_status(error) {
        StatusCode::CONFLICT => rejection(
            StatusCode::CONFLICT,
            "app_version_changed",
            "The app version changed. Deny this request and check the current app before calling the tool again.",
        ),
        status => status.into(),
    }
}

fn grant_rejection(status: StatusCode) -> ErrorResponse {
    match status {
        StatusCode::FORBIDDEN => approval_unavailable(),
        status => status.into(),
    }
}

fn closed_approval() -> ErrorResponse {
    rejection(
        StatusCode::CONFLICT,
        "approval_closed",
        "This approval is no longer waiting for a decision. Check its status before calling the tool again.",
    )
}

fn approval_unavailable() -> ErrorResponse {
    rejection(
        StatusCode::FORBIDDEN,
        "approval_unavailable",
        "This approval no longer has access to the app or tool. Reconnect or ask the app owner for access.",
    )
}

fn rejection(status: StatusCode, reason: &str, error: &str) -> ErrorResponse {
    (status, Json(json!({ "reason": reason, "error": error }))).into()
}

fn invocation_status(error: InvocationError) -> StatusCode {
    match error {
        InvocationError::Input => StatusCode::UNPROCESSABLE_ENTITY,
        InvocationError::ApprovalDenied => StatusCode::FORBIDDEN,
        InvocationError::Forbidden | InvocationError::Account(AccountError::Forbidden) => {
            StatusCode::FORBIDDEN
        }
        InvocationError::Undeployed | InvocationError::Store(StoreError::StaleVersion) => {
            StatusCode::CONFLICT
        }
        _ => StatusCode::INTERNAL_SERVER_ERROR,
    }
}

fn internal(_: impl std::fmt::Display) -> StatusCode {
    StatusCode::INTERNAL_SERVER_ERROR
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::access::{GrantScope, ToolAccess, Transport};

    #[test]
    fn identical_inputs_are_distinct_after_account_replacement() {
        let home = tempfile::tempdir().unwrap();
        let db = Arc::new(Accounts::open(home.path()).unwrap());
        let owner = crate::access::users::fixture_principal(home.path(), "operator");
        let store = Approvals::open(home.path(), db, None).unwrap();
        let caller = InvokeAs::User(owner.clone());
        let input = json!({"recipient":9007199254740993_u64});
        let request = |fingerprint: &str| {
            let snapshot =
                json!({"display":{"accounts":[{"label":"Work"}]}, "fingerprint":fingerprint});
            store
                .request_for(
                    Proposal {
                        app: "inbox",
                        tool: "send",
                        version: "v1",
                        caller: &caller,
                        input: &input,
                        read_only: false,
                    },
                    None,
                    Some(snapshot.to_string()),
                )
                .unwrap()
                .id
        };
        let first = request("original");
        assert_eq!(first, request("original"));
        assert_ne!(first, request("replacement"));
        let view = store.entry(&owner, &first).unwrap().browser_view().unwrap();
        assert_eq!(view["destinations"], json!({"accounts":[{"label":"Work"}]}));
        assert_eq!(view["input_json"], r#"{"recipient":9007199254740993}"#);
    }

    #[test]
    fn one_claim_survives_as_uncertain_and_waiting_is_restored() {
        let root = tempfile::tempdir().unwrap();
        let db = Arc::new(Accounts::open(root.path()).unwrap());
        let owner = crate::access::users::fixture_principal(root.path(), "operator");
        let other = crate::access::users::fixture_principal(root.path(), "another");
        let access = ToolAccess {
            app: "ledger".to_owned(),
            tool: "record".to_owned(),
        };
        db.register_app(&access.app, &owner).unwrap();
        let grant = db
            .issue_agent_grant(
                &owner,
                "runtap:stdio:local",
                Transport::Stdio,
                GrantScope {
                    tools: std::slice::from_ref(&access),
                    ..GrantScope::default()
                },
                Duration::from_secs(60),
            )
            .unwrap();
        let actor = db
            .resume_agent(&owner, &grant.id, &access.app, &access.tool)
            .unwrap();
        let store = Approvals::open(root.path(), db.clone(), None).unwrap();
        let caller = InvokeAs::Agent(actor.clone());
        let request_for = |input: &Value| {
            store
                .request_for(
                    Proposal {
                        caller: &caller,
                        app: &access.app,
                        tool: &access.tool,
                        version: "v1",
                        input,
                        read_only: false,
                    },
                    None,
                    None,
                )
                .map(|request| request.receipt(None))
        };
        let input = json!({"message":"first"});
        let request = request_for(&input).unwrap();
        let id = request["approval_id"].as_str().unwrap();
        assert_eq!(request_for(&input).unwrap(), request);
        let waiting = request_for(&json!({"message":"second"})).unwrap();
        let waiting = waiting["approval_id"].as_str().unwrap();
        assert_eq!(store.entry(&other, id).err(), Some(StatusCode::NOT_FOUND));
        std::thread::scope(|scope| {
            let claim = || store.change(&owner, id, "running", None, None);
            let one = scope.spawn(claim);
            let two = scope.spawn(claim);
            assert_eq!(
                [one.join().unwrap(), two.join().unwrap()]
                    .iter()
                    .filter(|result| result.is_ok())
                    .count(),
                1
            );
        });
        drop(store);
        let reopened = Approvals::open(root.path(), db.clone(), None).unwrap();
        assert_eq!(reopened.entry(&owner, id).unwrap().state, "uncertain");
        assert_eq!(reopened.entry(&owner, waiting).unwrap().state, "waiting");
        assert_eq!(
            reopened.change(&owner, id, "running", None, None),
            Err(StatusCode::CONFLICT)
        );
        reopened
            .change(&owner, waiting, "denied", None, None)
            .unwrap();
        assert_eq!(
            reopened.change(&owner, waiting, "running", None, None),
            Err(StatusCode::CONFLICT)
        );
        db.revoke_agent(&owner, &grant.id).unwrap();
        assert!(
            db.resume_agent(&owner, &grant.id, &access.app, &access.tool)
                .is_err()
        );
        assert!(
            reopened
                .status(
                    &actor,
                    json!({"approval_id":id}).as_object().unwrap().clone()
                )
                .is_err()
        );
    }

    #[test]
    fn approval_rules_match_tool_exact_input_and_fields() {
        let root = tempfile::tempdir().unwrap();
        let db = Arc::new(Accounts::open(root.path()).unwrap());
        let owner = crate::access::users::fixture_principal(root.path(), "operator");
        let store = Approvals::open(root.path(), db, None).unwrap();
        let now = crate::jobs::now_millis();

        // 1. exact_input rule matches canonicalized input regardless of key order
        let exact = prepare_rule(
            &RememberRule {
                scope: "exact_input".into(),
                fields: vec![],
                ttl_seconds: Some(3600),
            },
            &json!({"b": 2, "a": {"y": 1, "x": 0}}),
        )
        .unwrap();
        store
            .create_rule(owner.subject(), "g1", "mail", "send", &exact)
            .unwrap();
        assert!(
            store
                .matches_rule(
                    owner.subject(),
                    "g1",
                    "mail",
                    "send",
                    &json!({"a": {"x": 0, "y": 1}, "b": 2}),
                    now,
                )
                .unwrap()
        );
        assert!(
            !store
                .matches_rule(
                    owner.subject(),
                    "g1",
                    "mail",
                    "send",
                    &json!({"a": {"x": 0, "y": 2}, "b": 2}),
                    now,
                )
                .unwrap()
        );

        // 2. fields rule matches specified top-level key-value pairs only
        let fields = prepare_rule(
            &RememberRule {
                scope: "fields".into(),
                fields: vec!["channel".into(), "team".into()],
                ttl_seconds: None,
            },
            &json!({"channel": "#ops", "team": "core", "text": "deploy 1"}),
        )
        .unwrap();
        store
            .create_rule(owner.subject(), "g1", "slack", "post", &fields)
            .unwrap();
        assert!(
            store
                .matches_rule(
                    owner.subject(),
                    "g1",
                    "slack",
                    "post",
                    &json!({"channel": "#ops", "team": "core", "text": "deploy 2"}),
                    now,
                )
                .unwrap()
        );
        assert!(
            !store
                .matches_rule(
                    owner.subject(),
                    "g1",
                    "slack",
                    "post",
                    &json!({"channel": "#general", "team": "core", "text": "deploy 2"}),
                    now,
                )
                .unwrap()
        );

        // 3. tool rule matches any input for that tool
        let tool = prepare_rule(
            &RememberRule {
                scope: "tool".into(),
                fields: vec![],
                ttl_seconds: Some(MAX_RULE_TTL_SECS),
            },
            &json!({"any": true}),
        )
        .unwrap();
        store
            .create_rule(owner.subject(), "g1", "notes", "append", &tool)
            .unwrap();
        assert!(
            store
                .matches_rule(
                    owner.subject(),
                    "g1",
                    "notes",
                    "append",
                    &json!({"different": [1, 2, 3]}),
                    now,
                )
                .unwrap()
        );

        // Invalid rules are rejected
        assert_eq!(
            prepare_rule(
                &RememberRule {
                    scope: "invalid".into(),
                    fields: vec![],
                    ttl_seconds: None,
                },
                &json!({}),
            )
            .err(),
            Some(StatusCode::BAD_REQUEST)
        );
        assert_eq!(
            prepare_rule(
                &RememberRule {
                    scope: "tool".into(),
                    fields: vec![],
                    ttl_seconds: Some(MAX_RULE_TTL_SECS + 1),
                },
                &json!({}),
            )
            .err(),
            Some(StatusCode::BAD_REQUEST)
        );
        assert_eq!(
            prepare_rule(
                &RememberRule {
                    scope: "fields".into(),
                    fields: vec!["missing_key".into()],
                    ttl_seconds: None,
                },
                &json!({"present": 1}),
            )
            .err(),
            Some(StatusCode::BAD_REQUEST)
        );
    }

    #[test]
    fn approval_rules_enforce_expiry_revocation_and_isolation() {
        let root = tempfile::tempdir().unwrap();
        let db = Arc::new(Accounts::open(root.path()).unwrap());
        let owner = crate::access::users::fixture_principal(root.path(), "operator");
        let other = crate::access::users::fixture_principal(root.path(), "colleague");
        let store = Approvals::open(root.path(), db, None).unwrap();
        let now = crate::jobs::now_millis();

        let rule = prepare_rule(
            &RememberRule {
                scope: "tool".into(),
                fields: vec![],
                ttl_seconds: Some(60),
            },
            &json!({}),
        )
        .unwrap();
        let id = store
            .create_rule(owner.subject(), "grant-a", "mail", "send", &rule)
            .unwrap();

        // Isolated by subject, grant, app, and tool
        assert!(
            store
                .matches_rule(owner.subject(), "grant-a", "mail", "send", &json!({}), now)
                .unwrap()
        );
        assert!(
            !store
                .matches_rule(other.subject(), "grant-a", "mail", "send", &json!({}), now)
                .unwrap()
        );
        assert!(
            !store
                .matches_rule(owner.subject(), "grant-b", "mail", "send", &json!({}), now)
                .unwrap()
        );
        assert!(
            !store
                .matches_rule(owner.subject(), "grant-a", "other", "send", &json!({}), now)
                .unwrap()
        );
        assert!(
            !store
                .matches_rule(
                    owner.subject(),
                    "grant-a",
                    "mail",
                    "delete",
                    &json!({}),
                    now
                )
                .unwrap()
        );

        // Expired timestamp does not match
        let future = now + 120_000;
        assert!(
            !store
                .matches_rule(
                    owner.subject(),
                    "grant-a",
                    "mail",
                    "send",
                    &json!({}),
                    future
                )
                .unwrap()
        );

        // List shows only owner's rules
        assert_eq!(store.list_rules(&owner).unwrap().len(), 1);
        assert!(store.list_rules(&other).unwrap().is_empty());

        // Other user cannot revoke owner's rule
        assert_eq!(store.delete_rule(&other, &id), Err(StatusCode::NOT_FOUND));

        // Owner revokes rule -> stops matching and disappears from list
        store.delete_rule(&owner, &id).unwrap();
        assert!(store.list_rules(&owner).unwrap().is_empty());
        assert!(
            !store
                .matches_rule(owner.subject(), "grant-a", "mail", "send", &json!({}), now)
                .unwrap()
        );
    }

    #[test]
    fn auto_approved_audit_entry_and_revoked_grant_boundary() {
        let root = tempfile::tempdir().unwrap();
        let db = Arc::new(Accounts::open(root.path()).unwrap());
        let owner = crate::access::users::fixture_principal(root.path(), "operator");
        let access = ToolAccess {
            app: "ledger".into(),
            tool: "record".into(),
        };
        db.register_app(&access.app, &owner).unwrap();
        let grant = db
            .issue_agent_grant(
                &owner,
                "runtap:stdio:local",
                Transport::Stdio,
                GrantScope {
                    tools: std::slice::from_ref(&access),
                    ..GrantScope::default()
                },
                Duration::from_secs(60),
            )
            .unwrap();
        let actor = db
            .resume_agent(&owner, &grant.id, &access.app, &access.tool)
            .unwrap();
        let store = Approvals::open(root.path(), db.clone(), None).unwrap();
        let rule = prepare_rule(
            &RememberRule {
                scope: "tool".into(),
                fields: vec![],
                ttl_seconds: Some(300),
            },
            &json!({}),
        )
        .unwrap();
        store
            .create_rule(owner.subject(), &grant.id, &access.app, &access.tool, &rule)
            .unwrap();

        let caller = InvokeAs::Agent(actor.clone());
        let input = json!({"amount": 42});
        let proposal = Proposal {
            caller: &caller,
            app: &access.app,
            tool: &access.tool,
            version: "v1",
            input: &input,
            read_only: false,
        };
        let (resolved_owner, resolved_grant) = store.authorize_proposal(&proposal, None).unwrap();
        let audit_id = store
            .record_auto_approved(&proposal, resolved_owner, &resolved_grant, None, None)
            .unwrap();
        assert_eq!(store.entry(&owner, &audit_id).unwrap().state, "running");
        store
            .finish_outcome(&audit_id, Some(&json!({"recorded": true})))
            .unwrap();
        let finished = store.entry(&owner, &audit_id).unwrap();
        assert_eq!(finished.state, "succeeded");
        assert_eq!(finished.result.as_deref(), Some(r#"{"recorded":true}"#));

        // Revoking the agent grant blocks authorize_proposal even while rule is still active
        db.revoke_agent(&owner, &grant.id).unwrap();
        assert!(store.authorize_proposal(&proposal, None).is_err());
    }
}
