use std::collections::{BTreeMap, BTreeSet};

use axum::{
    Extension, Json,
    extract::{Path, State},
    http::StatusCode,
};
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};

use super::{
    AccountError, Accounts, AgentPermissions, OAuth, Principal, ToolAccess, digest, secret_syntax,
};
use crate::{
    access::{
        AppToolMode, AppToolScope,
        grants::{now, require_current_principal, validate_tool_scope},
    },
    service::HostState,
    service::api::{ApiError, Reply},
};
use std::sync::Arc;

type Result<T> = std::result::Result<T, AccountError>;

#[derive(Clone, Deserialize, Eq, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct EventAccess {
    pub app: String,
    pub event: String,
}

#[derive(Clone, Deserialize, PartialEq, Eq, Serialize)]
#[serde(tag = "mode", rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum Events {
    Disabled,
    All,
    Selected { events: Vec<EventAccess> },
}

impl Events {
    fn loses_access(&self, next: &Self) -> bool {
        match (self, next) {
            (Self::Disabled, _) | (_, Self::All) => false,
            (Self::All, _) | (Self::Selected { .. }, Self::Disabled) => true,
            (Self::Selected { events: before }, Self::Selected { events: after }) => {
                before.iter().any(|entry| !after.contains(entry))
            }
        }
    }
}

#[derive(Serialize)]
pub(in crate::access) struct Scope {
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub(in crate::access) workspace: bool,
    pub(in crate::access) tools: Vec<ToolAccess>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub(in crate::access) app_tools: Vec<AppToolScope>,
    pub(super) events: Events,
    #[serde(skip)]
    pub(super) schedule: bool,
    #[serde(skip)]
    pub(super) read_runs: bool,
}

#[derive(Serialize)]
pub(super) struct ScopeView {
    revision: String,
    suspended_tools: Vec<ToolAccess>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    suspended_app_tools: Vec<AppToolScope>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    remote_endpoints: BTreeMap<String, String>,
    #[serde(flatten)]
    scope: Scope,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ScopeUpdate {
    revision: String,
    tools: Vec<ToolAccess>,
    #[serde(default)]
    app_tools: Vec<AppToolScope>,
    events: Events,
    #[serde(default)]
    restore_tools: bool,
}

impl ScopeUpdate {
    fn authorizing<'a>(&'a self, old: &'a Scope) -> impl Iterator<Item = &'a ToolAccess> {
        self.tools.iter().filter(|tool| {
            self.restore_tools
                || !old
                    .tools
                    .iter()
                    .any(|entry| entry.app == tool.app && entry.tool == tool.tool)
        })
    }

    fn authorizing_apps<'a>(&'a self, old: &'a Scope) -> impl Iterator<Item = &'a AppToolScope> {
        self.app_tools
            .iter()
            .filter(|scope| self.restore_tools || !old.app_tools.contains(scope))
    }
}

impl Scope {
    pub(super) fn workspace() -> Self {
        Self {
            workspace: true,
            tools: Vec::new(),
            app_tools: Vec::new(),
            events: Events::Disabled,
            schedule: false,
            read_runs: false,
        }
    }

    pub(super) fn sort_app_tools<'a>(
        tools: impl Iterator<Item = &'a str>,
        app_tools: &mut [AppToolScope],
    ) -> Result<()> {
        app_tools.sort_unstable_by(|a, b| a.app.cmp(&b.app));
        if app_tools.windows(2).any(|pair| pair[0].app == pair[1].app)
            || tools.into_iter().any(|app| {
                app_tools
                    .binary_search_by(|scope| scope.app.as_str().cmp(app))
                    .is_ok()
            })
        {
            return Err(AccountError::Invalid);
        }
        Ok(())
    }

    pub fn read(db: &Connection, actor: &Principal, client: &str) -> Result<Self> {
        let (tools, schedule, read_runs, subscribe, selection, app_tools, workspace) = db
            .query_row(
                "SELECT c.tools,c.schedule,c.read,c.subscribe,c.selection,
                  (SELECT json_group_array(json_object('app',a.app,'mode',a.mode) ORDER BY a.app)
                   FROM oauth_client_app_scope a WHERE a.client_id=c.id), c.workspace FROM oauth_clients c
             WHERE c.id=?1 AND c.owner=?2 AND c.registration IS NULL",
                params![client, actor.subject()],
                |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get(1)?,
                        row.get(2)?,
                        row.get::<_, bool>(3)?,
                        row.get::<_, Option<String>>(4)?,
                        row.get::<_, String>(5)?,
                        row.get(6)?,
                    ))
                },
            )
            .optional()?
            .ok_or(AccountError::Forbidden)?;
        let tools = decode(&tools)?;
        let events = match (subscribe, selection) {
            (false, _) => Events::Disabled,
            (true, Some(selection)) => Events::Selected {
                events: decode(&selection)?,
            },
            (true, None) => Events::All,
        };
        Ok(Self {
            workspace,
            tools,
            app_tools: decode(&app_tools)?,
            events,
            schedule,
            read_runs,
        })
    }

    pub(in crate::access) fn permissions(&self) -> AgentPermissions {
        AgentPermissions {
            schedule: self.schedule,
            read: self.read_runs,
            subscribe: self.events != Events::Disabled,
        }
    }

    pub fn fingerprint(&self) -> Result<[u8; 32]> {
        Ok(digest(
            &serde_json::to_vec(&(self, self.permissions())).map_err(|_| AccountError::Store)?,
        ))
    }

    fn view(self, db: &Connection, client: &str) -> Result<ScopeView> {
        let mut query = db.prepare(
            "SELECT DISTINCT json_extract(t.value,'$.app'),json_extract(t.value,'$.tool')
             FROM oauth_clients c, json_each(c.tools) t WHERE c.id=?1
             AND EXISTS (
                 SELECT 1 FROM oauth_grant_sessions s JOIN agent_grants g ON g.id=s.grant_id
                 WHERE s.client_id=c.id AND g.expires_at>?2 AND NOT EXISTS (
                     SELECT 1 FROM tool_access a WHERE a.grant_id=g.id
                     AND a.app=json_extract(t.value,'$.app') AND a.tool=json_extract(t.value,'$.tool')
                 )
             ) ORDER BY 1,2",
        )?;
        let suspended_tools = query
            .query_map(params![client, now()], |r| {
                Ok(ToolAccess {
                    app: r.get(0)?,
                    tool: r.get(1)?,
                })
            })?
            .collect::<rusqlite::Result<_>>()?;
        let mut query = db.prepare(
            "SELECT a.app,a.mode FROM oauth_client_app_scope a WHERE a.client_id=?1
             AND EXISTS (
                 SELECT 1 FROM oauth_grant_sessions s JOIN agent_grants g ON g.id=s.grant_id
                 WHERE s.client_id=a.client_id AND g.expires_at>?2 AND NOT EXISTS (
                     SELECT 1 FROM grant_app_access p WHERE p.grant_id=g.id AND p.app=a.app AND p.mode=a.mode
                 )
             ) ORDER BY a.app",
        )?;
        let suspended_app_tools = query
            .query_map(params![client, now()], AppToolScope::read)?
            .collect::<rusqlite::Result<_>>()?;
        let mut remote_endpoints = BTreeMap::new();
        let mut revisions = Vec::new();
        let remote_apps: BTreeSet<_> = self
            .tools
            .iter()
            .map(|tool| &tool.app)
            .chain(self.app_tools.iter().map(|scope| &scope.app))
            .filter(|app| crate::remote::connector_id(app))
            .collect();
        for app in remote_apps {
            let current: Option<(String, i64)> = db
                .query_row(
                    "SELECT url,revision FROM remote_connectors WHERE app=?1",
                    [app],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )
                .optional()?;
            if let Some((url, revision)) = current {
                remote_endpoints.insert(app.clone(), url);
                revisions.push((app, revision));
            }
        }
        let snapshot = encode(&(
            self.fingerprint()?,
            &suspended_tools,
            &suspended_app_tools,
            revisions,
        ))?;
        Ok(ScopeView {
            revision: hex::encode(digest(snapshot.as_bytes())),
            suspended_tools,
            suspended_app_tools,
            remote_endpoints,
            scope: self,
        })
    }
}

fn decode<T: serde::de::DeserializeOwned>(stored: &str) -> Result<T> {
    serde_json::from_str(stored).map_err(|_| AccountError::Store)
}

fn encode<T: Serialize>(value: &T) -> Result<String> {
    serde_json::to_string(value).map_err(|_| AccountError::Store)
}

pub(super) fn save_app_tools(
    db: &Connection,
    client: &str,
    app_tools: &[AppToolScope],
) -> Result<()> {
    db.execute(
        "DELETE FROM oauth_client_app_scope WHERE client_id=?1",
        [client],
    )?;
    for scope in app_tools {
        db.execute(
            "INSERT INTO oauth_client_app_scope VALUES (?1,?2,?3)",
            params![client, scope.app, scope.mode.as_str()],
        )?;
    }
    Ok(())
}

impl Accounts {
    fn update_client_scope(
        &self,
        actor: &Principal,
        client: &str,
        update: ScopeUpdate,
        remote: &[(String, i64)],
    ) -> Result<ScopeView> {
        self.write(|tx| {
            require_current_principal(tx, actor)?;
            let current = Scope::read(tx, actor, client)?.view(tx, client)?;
            if current.revision != update.revision {
                return Err(AccountError::PolicyChanged);
            }
            let old = current.scope;
            if old.workspace {
                return Err(AccountError::Forbidden);
            }
            let previous: BTreeSet<_> = old
                .tools
                .iter()
                .map(|tool| (tool.app.as_str(), tool.tool.as_str()))
                .collect();
            let selected: BTreeSet<_> = update
                .tools
                .iter()
                .map(|tool| (tool.app.as_str(), tool.tool.as_str()))
                .collect();

            if old.events.loses_access(&update.events)
                || previous
                    .difference(&selected)
                    .any(|(app, _)| !crate::remote::connector_id(app))
                || old.app_tools.iter().any(|prior| {
                    !crate::remote::connector_id(&prior.app)
                        && update
                            .app_tools
                            .iter()
                            .find(|next| next.app == prior.app)
                            .is_none_or(|next| {
                                prior.mode == AppToolMode::All && next.mode == AppToolMode::ReadOnly
                            })
                })
                || update.restore_tools
            {
                crate::access::accounts::advance_event_epoch(tx, client)?;
            }
            let new_app = |app: &str| {
                update.restore_tools
                    || !(old.tools.iter().any(|tool| tool.app == app)
                        || old.app_tools.iter().any(|scope| scope.app == app))
            };
            for tool in update.authorizing(&old) {
                validate_tool_scope(tx, actor, tool, remote)?;
                let ToolAccess { app, tool } = tool;
                tx.execute(
                    "INSERT INTO tool_access SELECT g.id,?2,?3 FROM oauth_grant_sessions s
                 JOIN agent_grants g ON g.id=s.grant_id
                 WHERE s.client_id=?1 AND g.subject=?4 AND g.expires_at>?5 AND (?6 OR EXISTS (
                     SELECT 1 FROM agent_tool_scope p WHERE p.grant_id=g.id AND p.app=?2
                 )) ON CONFLICT DO NOTHING",
                    params![client, app, tool, actor.subject(), now(), new_app(app)],
                )?;
            }
            for next in update.authorizing_apps(&old) {
                next.validate(tx, actor, remote)?;
                tx.execute(
                    "INSERT INTO grant_app_access SELECT g.id,?2,?3 FROM oauth_grant_sessions s
                 JOIN agent_grants g ON g.id=s.grant_id
                 WHERE s.client_id=?1 AND g.subject=?4 AND g.expires_at>?5 AND (?6 OR EXISTS (
                    SELECT 1 FROM agent_tool_scope p WHERE p.grant_id=g.id AND p.app=?2
                 )) ON CONFLICT(grant_id,app) DO UPDATE SET mode=excluded.mode",
                    params![
                        client,
                        next.app,
                        next.mode.as_str(),
                        actor.subject(),
                        now(),
                        new_app(&next.app)
                    ],
                )?;
            }
            for (app, tool) in previous.difference(&selected) {
                tx.execute(
                    "DELETE FROM tool_access WHERE app=?2 AND tool=?3 AND grant_id IN
                 (SELECT grant_id FROM oauth_grant_sessions WHERE client_id=?1)",
                    params![client, app, tool],
                )?;
            }
            for prior in &old.app_tools {
                if !update.app_tools.iter().any(|next| next.app == prior.app) {
                    tx.execute(
                        "DELETE FROM grant_app_access WHERE app=?2 AND grant_id IN (
                        SELECT grant_id FROM oauth_grant_sessions WHERE client_id=?1
                     )",
                        params![client, prior.app],
                    )?;
                }
            }
            let scope = Scope {
                workspace: old.workspace,
                schedule: old.schedule,
                read_runs: old.read_runs,
                tools: update.tools,
                app_tools: update.app_tools,
                events: update.events,
            };
            save_app_tools(tx, client, &scope.app_tools)?;
            let subscribe = scope.permissions().subscribe;
            let selection = match &scope.events {
                Events::Selected {events}=>Some(encode(events)?),
                _=>None,
            };
            tx.execute("UPDATE oauth_clients SET tools=?2,subscribe=?3,selection=?4 WHERE id=?1",params![client,encode(&scope.tools)?,subscribe,selection])?;
            tx.execute(
                "DELETE FROM oauth_account_access
             WHERE client_id=?1 AND NOT EXISTS (
                 SELECT 1 FROM oauth_client_apps c WHERE c.client_id=?1 AND c.app=oauth_account_access.app
             )",
                [client],
            )?;
            tx.execute(
                "UPDATE agent_grants SET subscribe=?2 WHERE subject=?3 AND expires_at>?4
                 AND id IN (SELECT grant_id FROM oauth_grant_sessions WHERE client_id=?1)",
                params![client, subscribe, actor.subject(), now()],
            )?;
            scope.view(tx, client)
        })
    }
}

pub(super) async fn get(
    Extension(oauth): Extension<Arc<OAuth>>,
    actor: Principal,
    Path(id): Path<String>,
) -> Reply<Json<ScopeView>> {
    check_id(&id)?;
    let db = oauth.accounts.db().map_err(error)?;
    let read = db
        .unchecked_transaction()
        .map_err(AccountError::from)
        .map_err(error)?;
    Ok(Json(
        Scope::read(&read, &actor, &id)
            .and_then(|scope| scope.view(&read, &id))
            .map_err(error)?,
    ))
}

pub(super) async fn put(
    State(host): State<HostState>,
    actor: Principal,
    Path(id): Path<String>,
    Json(mut update): Json<ScopeUpdate>,
) -> Reply<Json<ScopeView>> {
    check_id(&id)?;
    if update.tools.len() + update.app_tools.len() > 128 || !secret_syntax(&update.revision) {
        return Err(error(AccountError::Invalid));
    }
    update.tools.sort_unstable();
    update.tools.dedup();
    Scope::sort_app_tools(
        update.tools.iter().map(|tool| tool.app.as_str()),
        &mut update.app_tools,
    )
    .map_err(error)?;
    update.events = match update.events {
        _ if update.tools.is_empty() && update.app_tools.is_empty() => Events::Disabled,
        Events::Selected { events } if events.is_empty() => Events::Disabled,
        Events::Selected { mut events } if events.len() <= 128 => {
            events.sort_unstable();
            events.dedup();
            Events::Selected { events }
        }
        Events::Selected { .. } => return Err(error(AccountError::Invalid)),
        other => other,
    };
    tokio::task::spawn_blocking(move || save(&host, &actor, &id, update))
        .await
        .map_err(|_| error(AccountError::Store))?
        .map(Json)
}

fn save(host: &HostState, actor: &Principal, id: &str, update: ScopeUpdate) -> Reply<ScopeView> {
    let old = {
        let db = host.accounts.db().map_err(error)?;
        let read = db
            .unchecked_transaction()
            .map_err(AccountError::from)
            .map_err(error)?;
        Scope::read(&read, actor, id)
            .and_then(|scope| scope.view(&read, id))
            .map_err(error)?
    };
    if old.revision != update.revision {
        return Err(error(AccountError::PolicyChanged));
    }
    let old = old.scope;
    let mut manifests = BTreeMap::new();
    for scope in update.authorizing_apps(&old) {
        if !host.accounts.can_use(&scope.app, actor).map_err(error)? {
            return Err(error(AccountError::Forbidden));
        }
        if !crate::remote::connector_id(&scope.app) {
            let runtime = host.runtime()?;
            manifests.insert(scope.app.clone(), runtime.active_manifest(&scope.app)?);
        }
    }
    for tool in update.authorizing(&old) {
        if !host.accounts.can_use(&tool.app, actor).map_err(error)? {
            return Err(ApiError(
                StatusCode::FORBIDDEN,
                "Some selected apps are unavailable. Remove their tools to save.",
            ));
        }
        if crate::remote::connector_id(&tool.app) {
            continue;
        }
        if !manifests.contains_key(&tool.app) {
            let runtime = host.runtime()?;
            manifests.insert(tool.app.clone(), runtime.active_manifest(&tool.app)?);
        }
        let manifest = &manifests[&tool.app].1;
        if crate::apps::manifest::tool(manifest, &tool.tool).is_none() {
            return Err(error(AccountError::Invalid));
        }
    }
    if let Events::Selected { events } = &update.events {
        for entry in events {
            if !(update.tools.iter().any(|tool| tool.app == entry.app)
                || update.app_tools.iter().any(|tool| tool.app == entry.app))
                || crate::remote::connector_id(&entry.app)
            {
                return Err(error(AccountError::Invalid));
            }
            if matches!(&old.events, Events::Selected { events } if events.contains(entry)) {
                continue;
            }
            if !host.accounts.can_use(&entry.app, actor).map_err(error)? {
                if old.events == Events::All && old.tools.iter().any(|tool| tool.app == entry.app) {
                    continue;
                }
                return Err(error(AccountError::Forbidden));
            }
            if !manifests.contains_key(&entry.app) {
                let runtime = host.runtime()?;
                manifests.insert(entry.app.clone(), runtime.active_manifest(&entry.app)?);
            }
            if manifests[&entry.app].1["events"]
                .get(&entry.event)
                .is_none()
            {
                return Err(error(AccountError::Invalid));
            }
        }
    }
    let additions: Vec<_> = update.authorizing(&old).cloned().collect();
    let app_additions: Vec<_> = update.authorizing_apps(&old).cloned().collect();
    let revisions = host
        .remote
        .scope_revisions(&additions, &app_additions)
        .map_err(|_| error(AccountError::Invalid))?;
    let versions = manifests.into_iter().map(|(app, (id, _))| (app, id));
    host.apps
        .pin_versions(versions, || {
            host.accounts
                .update_client_scope(actor, id, update, &revisions)
        })?
        .map_err(error)
}

fn check_id(id: &str) -> Reply<()> {
    if secret_syntax(id) {
        Ok(())
    } else {
        Err(error(AccountError::Forbidden))
    }
}

fn error(error: AccountError) -> ApiError {
    match error {
        AccountError::PolicyChanged => ApiError(
            StatusCode::CONFLICT,
            "Connection access changed. Reopen this editor to review it.",
        ),
        AccountError::Invalid => ApiError(
            StatusCode::BAD_REQUEST,
            "Select published tools and declared events in those apps.",
        ),
        error => error.into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::access::{AppRole, AppToolMode, Transport, oauth::ClientRegistration, users};

    #[test]
    fn unrelated_edit_does_not_restore_tools_revoked_by_group_access() {
        let directory = tempfile::tempdir().unwrap();
        let users = users::Users::open(directory.path()).unwrap();
        let accounts = Arc::new(Accounts::open(directory.path()).unwrap());
        let oauth = OAuth::new(accounts.clone());
        let now = users::now_secs();
        let signed_in = |invite: users::Invite| {
            let enrollment = users.enroll(&invite.subject, &invite.token, now).unwrap();
            let session = users
                .sign_in(&invite.subject, &enrollment.sign_in_key, now)
                .unwrap();
            users.browser_principal(&session.token, now).unwrap()
        };
        let operator = signed_in(users.provision_operator("Operator", now).unwrap());
        let member = signed_in(users.invite_member(&operator, "Member", now).unwrap());
        accounts.register_app("ledger", &operator).unwrap();
        let finance = accounts.create_group(&operator, "Finance").unwrap();
        accounts
            .set_group_role(&operator, "ledger", &finance.id, Some(AppRole::User), None)
            .unwrap();
        let set_member = |included| {
            accounts
                .set_group_member(&operator, &finance.id, member.subject(), included, None)
                .unwrap()
        };
        set_member(true);
        let id = oauth
            .register_client(
                &member,
                ClientRegistration {
                    app_tools: Vec::new(),
                    name: "Ledger connection".into(),
                    redirect_uri: "http://127.0.0.1:53201/callback".into(),
                    tools: vec![ToolAccess {
                        app: "ledger".into(),
                        tool: "list".into(),
                    }],
                    permissions: Default::default(),
                },
            )
            .unwrap();
        let tools = [ToolAccess {
            app: "ledger".into(),
            tool: "list".into(),
        }];
        let audience = "https://runtap.test/mcp";
        let grant = accounts
            .issue_oauth_fixture_grant(&member, &id, audience, &[])
            .unwrap();
        let actor = accounts
            .authenticate_agent(grant.access.token(), audience, Transport::Http)
            .unwrap();
        let modes = vec![AppToolScope {
            app: "ledger".into(),
            mode: AppToolMode::All,
        }];
        let read_id = oauth
            .register_client(
                &member,
                ClientRegistration {
                    name: "Read-only connection".into(),
                    redirect_uri: "http://127.0.0.1:53201/callback".into(),
                    tools: Vec::new(),
                    app_tools: modes.clone(),
                    permissions: Default::default(),
                },
            )
            .unwrap();
        let read_grant = accounts
            .issue_oauth_fixture_grant(&member, &read_id, audience, &[])
            .unwrap();
        let read_agent = accounts
            .authenticate_agent(read_grant.access.token(), audience, Transport::Http)
            .unwrap();
        assert_eq!(accounts.agent_scope(&read_agent).unwrap().1, modes);
        assert_eq!(accounts.agent_tools(&actor).unwrap(), tools);
        let settings = || {
            let db = accounts.db().unwrap();
            Scope::read(&db, &member, &id)
                .unwrap()
                .view(&db, &id)
                .unwrap()
        };
        let revision = settings().revision;
        {
            let db = accounts.db().unwrap();
            assert!(matches!(
                Scope::read(&db, &operator, &id),
                Err(AccountError::Forbidden)
            ));
        }
        set_member(false);
        set_member(true);
        assert!(accounts.agent_scope(&read_agent).unwrap().1.is_empty());
        let read_settings = {
            let db = accounts.db().unwrap();
            Scope::read(&db, &member, &read_id)
                .unwrap()
                .view(&db, &read_id)
                .unwrap()
        };
        assert_eq!(read_settings.suspended_app_tools, modes);
        let narrowed_modes = vec![AppToolScope {
            app: "ledger".into(),
            mode: AppToolMode::ReadOnly,
        }];
        let read_saved = accounts
            .update_client_scope(
                &member,
                &read_id,
                ScopeUpdate {
                    revision: read_settings.revision,
                    tools: Vec::new(),
                    app_tools: narrowed_modes.clone(),
                    events: Events::All,
                    restore_tools: false,
                },
                &[],
            )
            .unwrap();
        assert_eq!(read_saved.suspended_app_tools, narrowed_modes);
        assert!(matches!(
            accounts.check_agent_tool(&read_agent, "ledger", "list", Some(true)),
            Err(AccountError::Forbidden)
        ));
        assert!(accounts.agent_tools(&actor).unwrap().is_empty());
        assert_eq!(settings().suspended_tools, tools);
        assert!(matches!(
            accounts.update_client_scope(
                &member,
                &id,
                ScopeUpdate {
                    app_tools: Vec::new(),
                    revision,
                    tools: tools.to_vec(),
                    events: Events::All,
                    restore_tools: true,
                },
                &[]
            ),
            Err(AccountError::PolicyChanged)
        ));
        let saved = accounts
            .update_client_scope(
                &member,
                &id,
                ScopeUpdate {
                    app_tools: Vec::new(),
                    revision: settings().revision,
                    tools: tools.to_vec(),
                    events: Events::All,
                    restore_tools: false,
                },
                &[],
            )
            .unwrap();
        assert_eq!(saved.suspended_tools, tools);
        assert!(accounts.agent_tools(&actor).unwrap().is_empty());
        assert!(matches!(
            accounts.require_agent_tool(&actor, "ledger", "list"),
            Err(AccountError::Forbidden)
        ));

        let crate::access::grants::RefreshOutcome::Issued(renewed) = accounts
            .rotate_oauth_grant(&id, audience, &grant.refresh)
            .unwrap()
        else {
            panic!("expected an empty connection to remain renewable");
        };
        let actor = accounts
            .authenticate_agent(renewed.access.token(), audience, Transport::Http)
            .unwrap();
        assert_eq!(actor.grant_id(), grant.access.id);
        assert!(accounts.agent_tools(&actor).unwrap().is_empty());
        let restored = accounts
            .update_client_scope(
                &member,
                &id,
                ScopeUpdate {
                    app_tools: Vec::new(),
                    revision: saved.revision,
                    tools: tools.to_vec(),
                    events: Events::All,
                    restore_tools: true,
                },
                &[],
            )
            .unwrap();
        assert!(restored.suspended_tools.is_empty());
        assert_eq!(accounts.agent_tools(&actor).unwrap(), tools);

        let event = "note.recorded";
        let epoch = accounts
            .require_agent_event(&actor, &tools[0], event, false)
            .unwrap();
        let narrowed = accounts
            .update_client_scope(
                &member,
                &id,
                ScopeUpdate {
                    revision: restored.revision,
                    app_tools: Vec::new(),
                    tools: tools.to_vec(),
                    events: Events::Selected {
                        events: vec![EventAccess {
                            app: "ledger".into(),
                            event: "note.archived".into(),
                        }],
                    },
                    restore_tools: false,
                },
                &[],
            )
            .unwrap();
        assert!(matches!(
            accounts.require_agent_event(&actor, &tools[0], event, false),
            Err(AccountError::Forbidden)
        ));
        accounts
            .update_client_scope(
                &member,
                &id,
                ScopeUpdate {
                    revision: narrowed.revision,
                    app_tools: Vec::new(),
                    tools: tools.to_vec(),
                    events: Events::All,
                    restore_tools: false,
                },
                &[],
            )
            .unwrap();
        assert_eq!(
            accounts
                .require_agent_event(&actor, &tools[0], event, false)
                .unwrap(),
            epoch + 1
        );
    }
}
