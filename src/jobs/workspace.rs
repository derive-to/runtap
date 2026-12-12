use std::collections::BTreeMap;

use axum::{
    extract::{Path, State},
    http::StatusCode,
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::{
    access::{AuthorizedAgent, Principal, ReviewLink, Slot},
    runner::Manifest,
    service::{
        HostState,
        api::{ApiError, Reply},
    },
};

use super::{
    WorkflowRequest,
    web::{job_scope, review_accounts, submit_workflow},
};

pub(crate) async fn review_workflow(
    state: &HostState,
    actor: &Principal,
    app: &str,
    plan: Value,
) -> Reply<Value> {
    WorkflowReview {
        plan,
        expected: None,
    }
    .submit(state, actor, app)
    .await
}

pub(crate) async fn activate_workflow(
    state: &HostState,
    actor: &Principal,
    agent: &AuthorizedAgent,
    app: &str,
    review: Value,
) -> Reply<Value> {
    WorkflowReview {
        plan: review["plan"].clone(),
        expected: Some((agent.clone(), review)),
    }
    .submit(state, actor, app)
    .await
}

pub(super) struct WorkflowReview {
    plan: Value,
    expected: Option<(AuthorizedAgent, Value)>,
}

impl WorkflowReview {
    pub(super) fn agent(&self) -> Option<&AuthorizedAgent> {
        self.expected.as_ref().map(|(agent, _)| agent)
    }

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
        job_scope(
            (State(state.clone()), actor.clone(), Path(app.into())),
            move |scope| submit_workflow(scope, body, Some(self)),
        )
        .await
    }

    pub(super) fn check(
        self,
        actor: &Principal,
        request: &WorkflowRequest,
        targets: &BTreeMap<String, (String, Manifest)>,
        slots: &BTreeMap<&str, Vec<Slot<'_>>>,
        mut links: BTreeMap<&str, Vec<Vec<ReviewLink>>>,
    ) -> Reply<Option<Value>> {
        let mut apps = BTreeMap::new();
        let mut bindings = BTreeMap::new();
        for (id, (version, manifest)) in targets {
            let (accounts, keys) = review_accounts(
                manifest,
                &slots[id.as_str()],
                links.remove(id.as_str()).unwrap_or_default(),
            )?;
            apps.insert(
                id,
                json!({
                    "version":version,"accounts":accounts,"public_origins":manifest.public_origins,
                }),
            );
            bindings.insert(id, keys);
        }
        let mut steps = Vec::new();
        for step in &request.steps {
            let target = &step.target;
            let tool = targets[&target.app_id]
                .1
                .tools
                .iter()
                .find(|tool| tool.name == target.tool)
                .ok_or_else(ApiError::not_found)?;
            steps.push(json!({
                "app_id":target.app_id,"tool":target.tool,
                "approval_required":step.approval_required,"approval_policy":tool.approval_policy,
            }));
        }
        let plan_json =
            serde_json::to_string_pretty(&self.plan).map_err(|_| ApiError::internal())?;
        let owner = request
            .owner
            .as_ref()
            .map(|o| o.subject.clone())
            .unwrap_or_else(|| format!("App {}", request.app_id));
        let mut review = json!({
            "app_id": request.app_id, "owner": owner, "submitted_by": actor.subject(),
            "plan": self.plan, "plan_json": plan_json, "apps": apps, "steps": steps,
        });
        let bytes = serde_json::to_vec(&(&review, bindings)).map_err(|_| ApiError::internal())?;
        review["token"] = json!(hex::encode(Sha256::digest(bytes)));
        match self.expected {
            None => Ok(Some(review)),
            Some((_, expected)) if expected == review => Ok(None),
            Some(_) => Err(ApiError(
                StatusCode::CONFLICT,
                "Workflow changed. Review the current apps and accounts again.",
            )),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::jobs::{workspace_control, workspace_schedules};
    use crate::{
        access::{Accounts, AppRole, SlotScope, Transport, VaultKey, users::Users},
        apps::{Build, SourceFile},
        jobs::JobStore,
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
        let plan = json!({"run_as":"personal","cron":{"expression":"0 9 * * MON","timezone":"UTC"},
            "steps":[{"tool":"record","input":{"id":9007199254740993_u64}},
                {"app_id":"outbox","tool":"record","input":{},"from_previous":{"message":"/saved"}}]});
        let preview = |plan| review_workflow(&host, &actor, "tracker", plan);
        let audience = "https://runtap.test/mcp";
        let grant = accounts
            .issue_workspace(&actor, audience, Transport::Http, Duration::from_secs(60))
            .unwrap();
        let agent = accounts
            .authenticate_agent(grant.token(), audience, Transport::Http)
            .unwrap();
        let authorize = |id| {
            let version = host.apps.active(id).unwrap().unwrap().digest;
            accounts
                .grant_workspace_tools(&agent, &actor, id, &["record".into()], &version, false)
                .unwrap();
        };
        let activate = |review| activate_workflow(&host, &actor, &agent, "tracker", review);
        authorize("tracker");
        let unauthorized = preview(plan.clone()).await.ok().unwrap();
        assert!(activate(unauthorized).await.is_err());
        authorize("outbox");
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
        let review = preview(plan.clone()).await.ok().unwrap();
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
        authorize("outbox");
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
        authorize("outbox");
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
        let list = || workspace_schedules(&host, &actor, "tracker");
        let control = |action| workspace_control(&host, &actor, "tracker", id, action);
        let rows = list().await.ok().unwrap();
        assert_eq!(rows[0]["id"], id);
        assert!(!rows.to_string().contains("9007199254740993"));
        assert!(!rows.to_string().contains("fixture value"));
        assert!(
            workspace_control(&host, &actor, "outbox", id, "cancel")
                .await
                .is_err()
        );
        assert!(control("unknown").await.is_err());
        assert!(control("pause").await.is_ok());
        assert_eq!(list().await.ok().unwrap()[0]["paused"], true);
        assert!(control("run").await.is_err());
        assert!(control("resume").await.is_ok());
        assert!(control("run").await.ok().unwrap()["job"]["id"].is_string());
        assert!(control("cancel").await.is_ok());
        assert!(list().await.ok().unwrap()[0]["cancelled_at"].is_number());
        accounts.revoke_agent(&actor, agent.grant_id()).unwrap();
        assert!(activate(fresh).await.is_err());
        assert_eq!(store.list_recurring("tracker", 100).unwrap().len(), 1);
    }
}
