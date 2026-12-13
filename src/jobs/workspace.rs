use std::collections::BTreeMap;

use axum::{
    extract::{Path, State},
    http::StatusCode,
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::{
    access::{AuthorizedAgent, JobLinks, Principal, ReviewLink, Slot, SlotScope},
    apps::runtime::review_accounts,
    runner::Manifest,
    service::{
        HostState,
        api::{ApiError, Reply},
    },
};

use super::{
    RecurringSchedule, WorkflowRequest,
    web::{submit_workflow, tool_definition},
};

impl super::JobStore {
    pub(crate) fn saved_plan(&self, app: &str, id: &str) -> rusqlite::Result<Option<Value>> {
        use rusqlite::OptionalExtension;
        let db = crate::sqlite::connect(&self.database, false)?;
        if let Some(schedule) = db
            .query_row(
                "SELECT name,next_due FROM recurring_schedules WHERE id=?1 AND app_id=?2",
                [id, app],
                |row| {
                    Ok(json!({
                        "id": id, "name": row.get::<_, Option<String>>(0)?,
                        "next_due": row.get::<_, Option<i64>>(1)?
                    }))
                },
            )
            .optional()?
        {
            return Ok(Some(schedule));
        }
        let mut jobs = db.prepare(
            "SELECT j.id,j.app_id,j.ordinal FROM workflows AS w JOIN scheduled_jobs AS j ON j.workflow=w.id
             WHERE w.id=?1 AND w.app_id=?2
             UNION ALL
             SELECT id,app_id,0 FROM scheduled_jobs WHERE id=?1 AND app_id=?2 AND workflow IS NULL
             ORDER BY ordinal",
        )?;
        let steps = jobs
            .query_map([id, app], |row| {
                Ok(json!({ "id":row.get::<_, String>(0)?, "app_id":row.get::<_, String>(1)? }))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok((!steps.is_empty()).then(|| json!({"id":id,"steps":steps})))
    }
}

pub(crate) async fn review_workflow(
    state: &HostState,
    agent: &AuthorizedAgent,
    app: &str,
    plan: Value,
) -> Reply<Value> {
    WorkflowReview {
        agent: agent.clone(),
        plan,
        expected: None,
    }
    .submit(state, agent.principal(), app)
    .await
}

pub(crate) async fn activate_workflow(
    state: &HostState,
    actor: &Principal,
    agent: &AuthorizedAgent,
    app: &str,
    review: Value,
    id: String,
) -> Reply<Value> {
    WorkflowReview {
        agent: agent.clone(),
        plan: review["plan"].clone(),
        expected: Some((id, review)),
    }
    .submit(state, actor, app)
    .await
}

pub(super) struct WorkflowReview {
    pub(super) agent: AuthorizedAgent,
    plan: Value,
    expected: Option<(String, Value)>,
}

impl WorkflowReview {
    async fn submit(self, state: &HostState, actor: &Principal, app: &str) -> Reply<Value> {
        if !matches!(self.plan["run_as"].as_str(), Some("personal" | "app")) {
            return Err(ApiError(
                StatusCode::BAD_REQUEST,
                "Set run_as to personal or app.",
            ));
        }
        let body = serde_json::from_value(self.plan.clone()).map_err(|_| {
            ApiError(
                StatusCode::BAD_REQUEST,
                "Provide a workflow with a run time and one to sixteen tool steps.",
            )
        })?;
        submit_workflow(
            (State(state.clone()), actor.clone(), Path(app.into())),
            body,
            Some(self),
        )
        .await
    }

    pub(super) fn check(
        self,
        actor: &Principal,
        request: &mut WorkflowRequest,
        targets: &BTreeMap<String, (String, Manifest)>,
        slots: &BTreeMap<&str, Vec<Slot<'_>>>,
        links: JobLinks<'_>,
    ) -> Reply<Option<Value>> {
        request.select_accounts(targets, slots, &links)?;
        let review = request.review(&self.plan, Some(actor), targets, slots, links.accounts)?;
        match self.expected {
            None => Ok(Some(review)),
            Some((id, expected)) if expected == review => {
                request.approved_id = Some(id);
                Ok(None)
            }
            Some(_) => Err(ApiError(
                StatusCode::CONFLICT,
                "Workflow changed. Review the current apps and accounts again.",
            )),
        }
    }
}

impl WorkflowRequest {
    pub(super) fn schedule_plan(&self, rule: &RecurringSchedule) -> Value {
        let steps = self
            .steps
            .iter()
            .map(|step| {
                json!({
                    "app_id":step.target.app_id, "tool":step.target.tool, "input":step.target.input,
                    "from_previous":step.from_previous, "approval_required":step.approval_required,
                })
            })
            .collect::<Vec<_>>();
        let mut plan = json!(rule.cadence);
        if matches!(rule.cadence, super::Cadence::Interval { .. }) {
            plan["due_at"] = json!(rule.next_due);
        }
        plan["name"] = json!(rule.name);
        plan["run_as"] = json!(rule.run_as);
        plan["steps"] = Value::Array(steps);
        plan
    }

    pub(super) fn review(
        &self,
        plan: &Value,
        actor: Option<&Principal>,
        targets: &BTreeMap<String, (String, Manifest)>,
        slots: &BTreeMap<&str, Vec<Slot<'_>>>,
        mut links: BTreeMap<&str, Vec<Vec<ReviewLink>>>,
    ) -> Reply<Value> {
        let mut apps = BTreeMap::new();
        let mut bindings = BTreeMap::new();
        for (id, (version, manifest)) in targets {
            let (accounts, keys) = review_accounts(
                manifest,
                &slots[id.as_str()],
                links.remove(id.as_str()).unwrap_or_default(),
            )?;
            apps.insert(id, json!({"version":version,"accounts":accounts}));
            bindings.insert(id, keys);
        }
        let personal = self.owner.as_ref().is_some_and(|owner| owner.personal);
        let mut steps = Vec::new();
        for step in &self.steps {
            let target = &step.target;
            let manifest = &targets[&target.app_id].1;
            let tool = tool_definition(manifest, &target.tool)?;
            let excluded = !personal
                && manifest.accounts.iter().any(|(name, account)| {
                    account.scope == crate::runner::AccountScope::Personal
                        && tool.permits_account(name)
                });
            let account_slots: Vec<_> = slots[target.app_id.as_str()]
                .iter()
                .filter(|slot| tool.permits_account(slot.name))
                .map(|slot| slot.name)
                .collect();
            steps.push(json!({
                "account_slots":account_slots,
                "public_origins":tool.origins(manifest), "personal_accounts_excluded":excluded,
                "app_id":target.app_id,"tool":target.tool,
                "approval_required":step.approval_required,"approval_policy":tool.approval_policy,
            }));
        }
        let plan_json = serde_json::to_string_pretty(plan).map_err(|_| ApiError::internal())?;
        let owner = self
            .owner
            .as_ref()
            .map(|o| o.subject.clone())
            .unwrap_or_else(|| format!("App {}", self.app_id));
        let selected = self
            .steps
            .iter()
            .any(|step| step.selected_accounts.is_some());
        let mut review = json!({
            "selected_accounts": selected,
            "app_id": self.app_id, "owner": owner,
            "plan": plan, "plan_json": plan_json, "apps": apps, "steps": steps,
        });
        if let Some(actor) = actor {
            review["submitted_by"] = json!(actor.subject());
            let bytes =
                serde_json::to_vec(&(&review, bindings)).map_err(|_| ApiError::internal())?;
            review["token"] = json!(hex::encode(Sha256::digest(bytes)));
        }
        Ok(review)
    }

    fn select_accounts(
        &mut self,
        targets: &BTreeMap<String, (String, Manifest)>,
        slots: &BTreeMap<&str, Vec<Slot<'_>>>,
        links: &JobLinks<'_>,
    ) -> Reply<()> {
        if !links.selected {
            return Ok(());
        }
        for step in &mut self.steps {
            let app = step.target.app_id.as_str();
            let tool = tool_definition(&targets[app].1, &step.target.tool)?;
            let accounts = links.accounts.get(app).into_iter().flatten();
            let pins = slots[app]
                .iter()
                .zip(accounts)
                .filter(|(slot, _)| {
                    slot.scope == SlotScope::Personal && tool.permits_account(slot.name)
                })
                .flat_map(|(slot, rows)| {
                    rows.iter()
                        .map(|link| (slot.binding_key(&link.account), link.approval_key.clone()))
                })
                .collect();
            step.selected_accounts = Some(pins);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::jobs::workspace_schedule;

    async fn workspace_schedules(
        host: &HostState,
        agent: &AuthorizedAgent,
        app: &str,
    ) -> Reply<Value> {
        let mut page = crate::jobs::workspace_schedules(host, agent, app, None).await?;
        assert!(page.get("next_after").is_none());
        Ok(page["schedules"].take())
    }

    fn work_id() -> String {
        super::super::random_id::<16>().unwrap()
    }

    async fn workspace_control(
        host: &HostState,
        actor: &Principal,
        agent: &AuthorizedAgent,
        app: &str,
        id: &str,
        action: &str,
    ) -> Reply<Value> {
        let proposal = workspace_schedule(host, agent, app, id, action).await?;
        crate::jobs::workspace_control(host, actor, agent, app, &proposal, work_id()).await
    }
    use crate::{
        access::{Accounts, AppRole, SlotScope, Transport, VaultKey, users::Users},
        apps::{Build, SourceFile},
        jobs::{Cadence, Effect, JobStore, RunIdentity, Schedule},
        net::PublicHttp,
        service::{Profile, hosted_test_state},
    };
    use std::{path::Path as FsPath, sync::Arc, time::Duration};
    use zeroize::Zeroizing;

    fn deploy(host: &HostState, id: &str, content: &str) -> String {
        let source_revision = host
            .apps
            .save_source(
                id,
                &[SourceFile {
                    path: "app.ts".into(),
                    bytes: content.into(),
                }],
            )
            .unwrap();
        let version = host
            .apps
            .stage_build(
                id,
                &Build {
                    source_revision,
                    runtime: "fixture".into(),
                    artifact: content.into(),
                    manifest: json!({"migrations":[],"skills":{},"publicOrigins":[],
                "accounts":{"work":{"scope":"personal","origin":"https://work.example"}},
                "tools":[{"name":"record","input":{"type":"object"},"approval":true}]}),
                },
            )
            .unwrap();
        host.apps.activate(id, &version.digest).unwrap();
        version.digest
    }

    #[tokio::test]
    #[ignore = "Requires approved runner assets"]
    async fn review_pins_identity_versions_links_and_payload_before_scheduling() {
        let dir = tempfile::tempdir().unwrap();
        let profile = Profile::open(Some(dir.path().join("profile"))).unwrap();
        let accounts = Arc::new(Accounts::open(profile.dir()).unwrap());
        accounts
            .unlock(VaultKey::new(Zeroizing::new([47; 32])))
            .unwrap();
        let users = Arc::new(Users::open(profile.dir()).unwrap());
        let owner = crate::access::users::fixture_principal(profile.dir(), "owner");
        let actor = crate::access::users::fixture_principal(profile.dir(), "member");
        let store = JobStore::open(profile.dir().join("jobs.sqlite")).unwrap();
        let assets = std::env::var("RUNTAP_TEST_ASSETS").unwrap();
        let mut host = hosted_test_state(
            profile,
            accounts.clone(),
            users,
            PublicHttp::new().unwrap(),
            Some(FsPath::new(&assets)),
            "https://runtap.test",
        );
        Arc::get_mut(&mut host).unwrap().jobs = Some(store.clone());
        for (id, principal) in [("tracker", &actor), ("outbox", &owner)] {
            accounts.register_app(id, principal).unwrap();
            host.apps.create(id).unwrap();
            deploy(&host, id, "release one");
        }
        let role = |role| accounts.set_role("outbox", &owner, &actor, role).unwrap();
        role(Some(AppRole::User));
        let slot = Slot {
            name: "work",
            scope: SlotScope::Personal,
            oauth_origin: None,
            provider: "https://work.example",
            many: false,
        };
        let relink = || {
            let account = accounts
                .create_account(&actor, slot.provider, "Work", b"fixture value")
                .unwrap();
            accounts
                .link("outbox", &actor, &slot, Some(&account.id))
                .unwrap();
        };
        relink();
        let plan = json!({"name":"Monday digest","run_as":"personal","cron":{"expression":"0 9 * * MON","timezone":"UTC"},
            "steps":[{"tool":"record","input":{"id":9007199254740993_u64}},
                {"app_id":"outbox","tool":"record","input":{},"from_previous":{"message":"/saved"}}]});
        let audience = "https://runtap.test/mcp";
        let grant = accounts
            .issue_workspace(&actor, audience, Transport::Http, Duration::from_secs(60))
            .unwrap();
        let agent = accounts
            .authenticate_agent(grant.token(), audience, Transport::Http)
            .unwrap();
        let preview = |plan| review_workflow(&host, &agent, "tracker", plan);
        let activate =
            |review| activate_workflow(&host, &actor, &agent, "tracker", review, work_id());
        let no_interactive_access = || {
            assert!(accounts.agent_tools(&agent).unwrap().is_empty());
            for id in ["tracker", "outbox"] {
                assert!(
                    accounts
                        .check_agent_tool(&agent, id, "record", None)
                        .is_err()
                );
                assert!(!accounts.workspace_editor(&agent, id).unwrap());
            }
        };
        no_interactive_access();
        let unauthorized = preview(plan.clone()).await.ok().unwrap();
        assert!(
            activate_workflow(&host, &owner, &agent, "tracker", unauthorized, work_id())
                .await
                .is_err()
        );
        let mut wrong = plan.clone();
        wrong.as_object_mut().unwrap().remove("run_as");
        assert!(matches!(
            preview(wrong.clone()).await,
            Err(ApiError(StatusCode::BAD_REQUEST, _))
        ));
        wrong["run_as"] = json!("app");
        let mut shared = wrong.clone();
        shared["steps"].as_array_mut().unwrap().truncate(1);
        let shared = preview(shared).await.ok().unwrap();
        assert_eq!(shared["owner"], "App tracker");
        assert_eq!(shared["submitted_by"], actor.subject());
        assert!(preview(wrong).await.is_err());
        let mut wrong = plan.clone();
        wrong["steps"][1]["tool"] = json!("unknown");
        assert!(preview(wrong).await.is_err());
        let mut wrong = plan.clone();
        wrong["steps"][1]["from_previous"]["message"] = json!("not a pointer");
        assert!(matches!(
            preview(wrong).await,
            Err(ApiError(StatusCode::BAD_REQUEST, _))
        ));
        for name in ["", "  ", "misleading\nlabel", "A\u{202e}B", &"x".repeat(97)] {
            let mut invalid = plan.clone();
            invalid["name"] = json!(name);
            assert!(matches!(
                preview(invalid).await,
                Err(ApiError(StatusCode::BAD_REQUEST, _))
            ));
        }
        let review = preview(plan.clone()).await.ok().unwrap();
        let mut renamed = review.clone();
        renamed["plan"]["name"] = json!("Another plan");
        assert!(matches!(
            activate(renamed).await,
            Err(ApiError(StatusCode::CONFLICT, _))
        ));
        assert_eq!(review["apps"]["outbox"]["accounts"][0]["label"], "Work");
        assert_eq!(review["steps"][1]["approval_required"], true);
        assert!(
            review["plan_json"]
                .as_str()
                .unwrap()
                .contains("9007199254740993")
        );
        assert!(!review.to_string().contains("fixture value"));
        let mut changed = review.clone();
        changed["plan"]["steps"][0]["input"]["id"] = json!(42);
        assert!(matches!(
            activate(changed).await,
            Err(ApiError(StatusCode::CONFLICT, _))
        ));
        relink();
        assert!(matches!(
            activate(review).await,
            Err(ApiError(StatusCode::CONFLICT, _))
        ));
        let review = preview(plan.clone()).await.ok().unwrap();
        let second = deploy(&host, "outbox", "release two");
        assert!(activate(review.clone()).await.is_err());
        assert!(matches!(
            activate(review).await,
            Err(ApiError(StatusCode::CONFLICT, _))
        ));
        let review = preview(plan.clone()).await.ok().unwrap();
        role(None);
        assert!(activate(review.clone()).await.is_err());
        assert!(store.list_recurring("tracker", 100).unwrap().is_empty());
        role(Some(AppRole::User));
        assert!(activate(review.clone()).await.is_err());
        assert!(
            accounts
                .linked_accounts("outbox", &actor, &slot)
                .unwrap()
                .is_empty()
        );
        assert!(matches!(
            activate(review).await,
            Err(ApiError(StatusCode::CONFLICT, _))
        ));
        relink();
        let fresh = preview(plan).await.ok().unwrap();
        let saved = activate(fresh.clone()).await.ok().unwrap();
        assert_eq!(saved["steps"][1]["version"], second);
        assert_eq!(saved["run_as"], "personal");
        let id = saved["id"].as_str().unwrap();
        let list = || workspace_schedules(&host, &agent, "tracker");
        let control = |action| workspace_control(&host, &actor, &agent, "tracker", id, action);
        let rows = list().await.ok().unwrap();
        assert_eq!(rows[0]["id"], id);
        assert_eq!(rows[0]["name"], "Monday digest");
        assert!(!rows.to_string().contains("9007199254740993"));
        assert!(!rows.to_string().contains("fixture value"));
        assert!(
            workspace_control(&host, &actor, &agent, "outbox", id, "cancel")
                .await
                .is_err()
        );
        assert!(control("unknown").await.is_err());
        assert!(control("pause").await.is_ok());
        assert_eq!(list().await.ok().unwrap()[0]["paused"], true);
        assert!(control("run").await.is_err());
        let inspect = |action| workspace_schedule(&host, &agent, "tracker", id, action);
        let resume = inspect("resume").await.ok().unwrap();
        let execution = &resume["execution"];
        assert_eq!(execution["apps"]["outbox"]["accounts"][0]["label"], "Work");
        assert_eq!(
            execution["plan"]["steps"][1]["from_previous"]["message"],
            "/saved"
        );
        assert!(
            execution["plan_json"]
                .as_str()
                .unwrap()
                .contains("9007199254740993")
        );
        assert!(!resume.to_string().contains("fixture value"));
        relink();
        assert!(matches!(
            crate::jobs::workspace_control(&host, &actor, &agent, "tracker", &resume, work_id())
                .await,
            Err(ApiError(StatusCode::CONFLICT, _))
        ));
        assert_eq!(list().await.ok().unwrap()[0]["paused"], true);
        assert!(control("resume").await.is_ok());
        let run = inspect("run").await.ok().unwrap();
        relink();
        assert!(matches!(
            crate::jobs::workspace_control(&host, &actor, &agent, "tracker", &run, work_id()).await,
            Err(ApiError(StatusCode::CONFLICT, _))
        ));
        assert_eq!(list().await.ok().unwrap()[0]["last_job"], Value::Null);
        assert!(control("run").await.ok().unwrap()["job"]["id"].is_string());
        let busy = &list().await.ok().unwrap()[0];
        assert_eq!(busy["last_state"], "awaiting_approval");
        assert!(matches!(
            inspect("run").await,
            Err(ApiError(StatusCode::CONFLICT, _))
        ));
        assert_eq!(
            list().await.ok().unwrap()[0]["last_workflow"],
            busy["last_workflow"]
        );
        assert!(inspect("pause").await.is_ok());
        let retired = deploy(&host, "outbox", "retirement check");
        let preview = inspect("cancel").await.ok().unwrap();
        assert_eq!(preview["retired"], true);
        assert_eq!(preview["schedule"]["steps"][1]["retired"], true);
        assert_eq!(list().await.ok().unwrap()[0]["steps"][1]["retired"], true);
        assert!(matches!(
            inspect("run").await,
            Err(ApiError(StatusCode::CONFLICT, _))
        ));
        assert!(matches!(
            inspect("resume").await,
            Err(ApiError(StatusCode::CONFLICT, _))
        ));
        assert_ne!(retired, second);
        host.apps.activate("outbox", &second).unwrap();
        assert!(control("cancel").await.is_ok());
        assert!(list().await.ok().unwrap()[0]["cancelled_at"].is_number());
        no_interactive_access();
        let member = review_workflow(&host, &agent, "outbox", fresh["plan"].clone())
            .await
            .ok()
            .unwrap();
        let personal = activate_workflow(&host, &actor, &agent, "outbox", member, work_id())
            .await
            .ok()
            .unwrap();
        let series = personal["id"].as_str().unwrap();
        assert_eq!(
            workspace_schedules(&host, &agent, "outbox")
                .await
                .ok()
                .unwrap()[0]["id"],
            series
        );
        assert!(
            workspace_control(&host, &actor, &agent, "outbox", series, "pause")
                .await
                .is_ok()
        );
        let other = accounts
            .issue_workspace(&owner, audience, Transport::Http, Duration::from_secs(60))
            .unwrap();
        let other = accounts
            .authenticate_agent(other.token(), audience, Transport::Http)
            .unwrap();
        assert_eq!(
            workspace_schedules(&host, &other, "outbox")
                .await
                .ok()
                .unwrap(),
            json!([])
        );
        assert!(
            workspace_control(&host, &owner, &other, "outbox", series, "resume")
                .await
                .is_err()
        );
        let single = Schedule {
            app_id: "outbox".into(),
            tool: "record".into(),
            version: second,
            input: json!({"message":"private"}),
            due_at: 60000,
            effect: Effect::External,
        };
        let personal = store
            .create_recurring_as(
                single.clone(),
                Cadence::Interval { every_seconds: 60 },
                true,
                1,
                RunIdentity::personal(&actor),
                None,
            )
            .unwrap();
        let review = workspace_schedule(&host, &agent, "outbox", &personal.id, "run")
            .await
            .ok()
            .unwrap();
        assert_eq!(
            review["execution"]["plan"]["steps"][0]["input"]["message"],
            "private"
        );
        assert_eq!(
            review["execution"]["apps"]["outbox"]["accounts"][0]["label"],
            "Work"
        );
        let updated = deploy(&host, "outbox", "single target drift");
        assert_ne!(updated, personal.version);
        assert!(
            crate::jobs::workspace_control(&host, &actor, &agent, "outbox", &review, work_id())
                .await
                .is_err()
        );
        assert_eq!(
            workspace_schedule(&host, &agent, "outbox", &personal.id, "cancel")
                .await
                .ok()
                .unwrap()["retired"],
            true
        );
        host.apps.activate("outbox", &personal.version).unwrap();
        let shared = store.create_recurring(single, 60, true, 1).unwrap();
        let rows = workspace_schedules(&host, &agent, "outbox")
            .await
            .ok()
            .unwrap();
        assert!(
            rows.as_array()
                .unwrap()
                .iter()
                .any(|row| row["id"] == personal.id)
        );
        assert!(!rows.to_string().contains("private"));
        assert!(
            workspace_control(&host, &actor, &agent, "outbox", &personal.id, "pause")
                .await
                .is_ok()
        );
        assert_eq!(
            workspace_schedules(&host, &other, "outbox")
                .await
                .ok()
                .unwrap(),
            json!([])
        );
        assert!(
            workspace_control(&host, &owner, &other, "outbox", &shared.id, "pause")
                .await
                .is_err()
        );
        accounts
            .grant_workspace_tools(&other, &owner, "outbox", &[], &shared.version, true)
            .unwrap();
        assert_eq!(
            workspace_schedules(&host, &other, "outbox")
                .await
                .ok()
                .unwrap()[0]["id"],
            shared.id
        );
        assert!(
            workspace_control(&host, &owner, &other, "outbox", &shared.id, "pause")
                .await
                .is_ok()
        );
        assert!(
            workspace_control(&host, &owner, &other, "outbox", &personal.id, "cancel")
                .await
                .is_err()
        );
        no_interactive_access();
        accounts.revoke_agent(&actor, agent.grant_id()).unwrap();
        assert!(list().await.is_err());
        assert!(
            workspace_control(&host, &actor, &agent, "outbox", series, "resume")
                .await
                .is_err()
        );
        assert!(activate(fresh).await.is_err());
        assert_eq!(store.list_recurring("tracker", 100).unwrap().len(), 1);
    }
}
