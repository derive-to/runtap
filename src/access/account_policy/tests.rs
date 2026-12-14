use std::{sync::Arc, time::Duration};

use zeroize::Zeroizing;

use super::*;
use crate::access::{
    AgentPermissions, Caller, GrantScope, Slot, SlotScope, SourceAccount, ToolAccess, Transport,
    VaultKey,
    grants::RefreshOutcome,
    oauth::{ClientRegistration, OAuth},
};

const AUDIENCE: &str = "https://runtap.test/mcp";
const APP: &str = "repo";
const PROVIDER: &str = "https://api.github.com";
const PERSONAL: Slot<'_> = Slot {
    name: "personal",
    oauth_origin: None,
    provider: PROVIDER,
    scope: SlotScope::Personal,
    many: false,
};
const SHARED: Slot<'_> = Slot {
    name: "shared",
    oauth_origin: None,
    provider: PROVIDER,
    scope: SlotScope::App,
    many: false,
};

#[test]
fn connection_account_policy_is_live_bound_and_distinct_from_tool_access() {
    let profile = tempfile::tempdir().unwrap();
    let accounts = Arc::new(Accounts::open(profile.path()).unwrap());
    accounts
        .unlock(VaultKey::new(Zeroizing::new([1; 32])))
        .unwrap();
    let owner = crate::access::users::fixture_principal(profile.path(), "owner");
    let other = crate::access::users::fixture_principal(profile.path(), "other");
    let oauth = OAuth::new(accounts.clone());
    for app in [APP, "other-app"] {
        accounts.register_app(app, &owner).unwrap();
    }
    let selected = accounts
        .create_account(&owner, PROVIDER, "Selected", b"first")
        .unwrap();
    let alternate = accounts
        .create_account(&owner, PROVIDER, "Other", b"second")
        .unwrap();
    let shared = accounts
        .create_account(&owner, PROVIDER, "Shared", b"shared")
        .unwrap();
    accounts
        .link(APP, &owner, &PERSONAL, Some(&selected.id))
        .unwrap();
    accounts
        .link("other-app", &owner, &PERSONAL, Some(&selected.id))
        .unwrap();
    accounts
        .link(APP, &owner, &SHARED, Some(&shared.id))
        .unwrap();

    let register_client = |name: &str| {
        oauth
            .register_client(
                &owner,
                ClientRegistration {
                    app_tools: Vec::new(),
                    name: name.into(),
                    redirect_uri: "http://127.0.0.1:32891/callback".into(),
                    tools: vec![ToolAccess {
                        app: APP.into(),
                        tool: "lookup".into(),
                    }],
                    permissions: AgentPermissions {
                        subscribe: true,
                        ..Default::default()
                    },
                },
            )
            .unwrap()
    };
    let client = register_client("Account scope");
    let other_client = register_client("Independent connection");
    let tools = [ToolAccess {
        app: APP.into(),
        tool: "lookup".into(),
    }];
    let grant_scope = || GrantScope {
        tools: &tools,
        ..GrantScope::default()
    };
    let oauth_grant = accounts
        .issue_oauth_fixture_grant(&owner, &client, AUDIENCE, &[])
        .unwrap();
    let oauth_agent = accounts
        .authenticate_agent(oauth_grant.access.token(), AUDIENCE, Transport::Http)
        .unwrap();
    let other_grant = accounts
        .issue_oauth_fixture_grant(&owner, &other_client, AUDIENCE, &[])
        .unwrap();
    let other_agent = accounts
        .authenticate_agent(other_grant.access.token(), AUDIENCE, Transport::Http)
        .unwrap();
    let manual_grant = accounts
        .issue_agent_grant(
            &owner,
            AUDIENCE,
            Transport::Stdio,
            grant_scope(),
            Duration::from_secs(60),
        )
        .unwrap();
    let manual_agent = accounts
        .authenticate_agent(manual_grant.token(), AUDIENCE, Transport::Stdio)
        .unwrap();
    let oauth_caller = Caller::Agent(&oauth_agent);
    assert_eq!(
        accounts.oauth_account_policy(&owner, &client).unwrap(),
        PersonalAccountPolicy::Linked {}
    );
    assert_eq!(
        accounts.resolve(APP, oauth_caller, &PERSONAL).unwrap().id,
        selected.id
    );
    assert!(matches!(
        accounts.oauth_account_policy(&other, &client),
        Err(AccountError::Forbidden)
    ));

    let choose = |app: &str, account: &str| ConnectionAccount {
        app: app.into(),
        account: account.into(),
    };
    let choices = accounts
        .oauth_account_settings(&owner, &client)
        .unwrap()
        .choices;
    assert_eq!(choices.len(), 1);
    assert_eq!(choices[0].account, selected.id);
    assert_eq!(choices[0].label, selected.label);
    for invalid in [choose(APP, &shared.id), choose("other-app", &selected.id)] {
        assert!(
            accounts
                .replace_oauth_account_policy(&owner, &client, &[invalid])
                .is_err()
        );
        assert_eq!(
            accounts.oauth_account_policy(&owner, &client).unwrap(),
            PersonalAccountPolicy::Linked {}
        );
    }

    let allowed = choose(APP, &selected.id);
    accounts
        .replace_oauth_account_policy(&owner, &client, std::slice::from_ref(&allowed))
        .unwrap();
    assert_eq!(
        accounts.oauth_account_policy(&owner, &client).unwrap(),
        PersonalAccountPolicy::Selected {
            accounts: vec![allowed]
        }
    );
    let event = std::collections::BTreeMap::from([(
        tools[0].app.clone(),
        std::collections::BTreeSet::from([SourceAccount {
            account: selected.id.clone(),
            slot: PERSONAL.name.into(),
            personal: true,
        }]),
    )]);
    let epoch = accounts
        .require_agent_event(&oauth_agent, &tools[0], "note.updated", false)
        .unwrap();
    assert!(
        accounts
            .authorize_event_delivery(
                &oauth_agent,
                &tools[0],
                "note.updated",
                epoch,
                false,
                &event
            )
            .unwrap()
    );
    assert_eq!(
        accounts.resolve(APP, oauth_caller, &PERSONAL).unwrap().id,
        selected.id
    );

    accounts
        .link(APP, &owner, &PERSONAL, Some(&alternate.id))
        .unwrap();
    assert!(matches!(
        accounts.resolve(APP, oauth_caller, &PERSONAL),
        Err(AccountError::OutsideConnection)
    ));
    assert_eq!(
        accounts
            .resolve(APP, Caller::User(&owner), &PERSONAL)
            .unwrap()
            .id,
        alternate.id
    );
    assert_eq!(
        accounts
            .resolve(APP, Caller::Agent(&manual_agent), &PERSONAL)
            .unwrap()
            .id,
        alternate.id
    );

    accounts
        .link(APP, &owner, &PERSONAL, Some(&selected.id))
        .unwrap();
    accounts
        .replace_oauth_account_policy(&owner, &client, &[])
        .unwrap();
    assert_eq!(
        accounts.oauth_account_policy(&owner, &client).unwrap(),
        PersonalAccountPolicy::Selected { accounts: vec![] }
    );
    assert!(matches!(
        accounts.resolve(APP, oauth_caller, &PERSONAL),
        Err(AccountError::OutsideConnection)
    ));
    let current_epoch = accounts
        .require_agent_event(&oauth_agent, &tools[0], "note.updated", false)
        .unwrap();
    assert_eq!(current_epoch, epoch + 1);
    assert!(matches!(
        accounts.authorize_event_delivery(
            &oauth_agent,
            &tools[0],
            "note.updated",
            epoch,
            false,
            &event
        ),
        Err(AccountError::Forbidden)
    ));
    assert!(
        !accounts
            .authorize_event_delivery(
                &oauth_agent,
                &tools[0],
                "note.updated",
                current_epoch,
                false,
                &event
            )
            .unwrap()
    );
    assert_eq!(
        accounts.resolve(APP, oauth_caller, &SHARED).unwrap().id,
        shared.id
    );
    accounts
        .require_agent_tool(&oauth_agent, APP, "lookup")
        .unwrap();
    let reopened = Accounts::open(profile.path()).unwrap();
    assert_eq!(
        reopened.oauth_account_policy(&owner, &client).unwrap(),
        PersonalAccountPolicy::Selected { accounts: vec![] }
    );
    assert!(matches!(
        reopened.resolve(APP, oauth_caller, &PERSONAL),
        Err(AccountError::OutsideConnection)
    ));
    let RefreshOutcome::Issued(rotated) = accounts
        .rotate_oauth_grant(&client, AUDIENCE, &oauth_grant.refresh)
        .unwrap()
    else {
        panic!("expected the connection to renew");
    };
    let rotated_agent = accounts
        .authenticate_agent(rotated.access.token(), AUDIENCE, Transport::Http)
        .unwrap();
    assert!(matches!(
        accounts.resolve(APP, Caller::Agent(&rotated_agent), &PERSONAL),
        Err(AccountError::OutsideConnection)
    ));
    assert_eq!(
        accounts
            .resolve(APP, Caller::Agent(&other_agent), &PERSONAL)
            .unwrap()
            .id,
        selected.id
    );
    accounts
        .reset_oauth_account_policy(&owner, &client)
        .unwrap();
    assert_eq!(
        accounts.oauth_account_policy(&owner, &client).unwrap(),
        PersonalAccountPolicy::Linked {}
    );
    assert_eq!(
        accounts
            .resolve(APP, Caller::Agent(&rotated_agent), &PERSONAL)
            .unwrap()
            .id,
        selected.id
    );

    accounts
        .replace_oauth_account_policy(&owner, &client, &[choose(APP, &selected.id)])
        .unwrap();
    accounts.revoke(&owner, &selected.id).unwrap();
    assert_eq!(
        accounts.oauth_account_policy(&owner, &client).unwrap(),
        PersonalAccountPolicy::Selected { accounts: vec![] }
    );
    accounts.revoke_oauth_client(&owner, &client).unwrap();
    accounts
        .link(APP, &owner, &PERSONAL, Some(&alternate.id))
        .unwrap();
    assert!(matches!(
        accounts.resolve(APP, Caller::Agent(&rotated_agent), &PERSONAL),
        Err(AccountError::Forbidden)
    ));
    assert_eq!(
        accounts
            .resolve(APP, Caller::Agent(&other_agent), &PERSONAL)
            .unwrap()
            .id,
        alternate.id
    );
}

#[test]
fn desktop_grants_keep_separate_accounts_and_an_absolute_local_deadline() {
    use crate::mcp::STDIO_AUDIENCE;
    let dir = tempfile::tempdir().unwrap();
    let accounts = Accounts::open(dir.path()).unwrap();
    accounts
        .unlock(VaultKey::new(Zeroizing::new([2; 32])))
        .unwrap();
    let owner = crate::access::users::fixture_principal(dir.path(), "owner");
    let member = crate::access::users::fixture_principal(dir.path(), "member");
    accounts.register_app(APP, &owner).unwrap();
    let linked = accounts
        .create_account(&owner, PROVIDER, "Work", b"fixture")
        .unwrap();
    accounts
        .link(APP, &owner, &PERSONAL, Some(&linked.id))
        .unwrap();
    let login = |token: &str| accounts.authenticate_agent(token, STDIO_AUDIENCE, Transport::Stdio);
    let first = accounts.issue_desktop(&owner).unwrap();
    let second = accounts.issue_desktop(&owner).unwrap();
    let separate = accounts.issue_desktop(&member).unwrap();
    assert!(
        accounts
            .authenticate_agent(first.token(), STDIO_AUDIENCE, Transport::Http)
            .is_err()
    );
    assert!(
        accounts
            .authenticate_agent(first.token(), AUDIENCE, Transport::Stdio)
            .is_err()
    );
    assert!(accounts.oauth_account_settings(&member, &first.id).is_err());
    assert!(accounts.revoke_agent(&owner, &separate.id).is_err());
    for grant in [&first, &second] {
        let actor = login(grant.token()).unwrap();
        accounts
            .grant_workspace_tools(&actor, &owner, (APP, "v1"), &["lookup".into()], false, None)
            .unwrap();
        assert!(
            accounts
                .resolve(APP, Caller::Agent(&actor), &PERSONAL)
                .is_err()
        );
    }
    accounts
        .replace_oauth_account_policy(
            &owner,
            &first.id,
            &[ConnectionAccount {
                app: APP.into(),
                account: linked.id.clone(),
            }],
        )
        .unwrap();
    accounts
        .db()
        .unwrap()
        .execute_batch(
            "UPDATE agent_grants SET expires_at=expires_at-13*3600000;
        UPDATE oauth_grant_sessions SET access_expires_at=access_expires_at-13*3600000;",
        )
        .unwrap();
    let active = login(first.token()).unwrap();
    assert!(
        accounts
            .resolve(APP, Caller::Agent(&active), &PERSONAL)
            .is_ok()
    );
    assert!(
        accounts
            .resolve(
                APP,
                Caller::Agent(&login(second.token()).unwrap()),
                &PERSONAL
            )
            .is_err()
    );
    accounts
        .db()
        .unwrap()
        .execute(
            "UPDATE agent_grants SET expires_at=0 WHERE id=?1",
            [&first.id],
        )
        .unwrap();
    assert!(login(first.token()).is_err());
    assert!(!accounts.workspace_allowed(&active).unwrap());
    assert!(login(second.token()).is_ok());
    assert!(login(separate.token()).is_ok());
}

#[test]
fn renewable_workspace_starts_empty_and_enforces_account_policy_at_enqueue() {
    let dir = tempfile::tempdir().unwrap();
    let accounts = Arc::new(Accounts::open(dir.path()).unwrap());
    accounts
        .unlock(VaultKey::new(Zeroizing::new([2; 32])))
        .unwrap();
    let owner = crate::access::users::fixture_principal(dir.path(), "owner");
    let oauth = OAuth::new(accounts.clone());
    let registration = || ClientRegistration {
        app_tools: vec![],
        tools: vec![],
        name: "Assistant".into(),
        redirect_uri: "http://127.0.0.1:32891/callback".into(),
        permissions: AgentPermissions::default(),
    };
    assert!(matches!(
        oauth.register_client(&owner, registration()),
        Err(AccountError::Invalid)
    ));
    let mut scoped = registration();
    scoped.permissions.schedule = true;
    assert!(matches!(
        oauth.register(&owner, scoped, true),
        Err(AccountError::Invalid)
    ));
    let mut mixed = registration();
    mixed.tools.push(ToolAccess {
        app: APP.into(),
        tool: "lookup".into(),
    });
    assert!(matches!(
        oauth.register(&owner, mixed, true),
        Err(AccountError::Invalid)
    ));
    let client = oauth.register(&owner, registration(), true).unwrap();
    let issue = || {
        accounts
            .issue_oauth_fixture_grant(&owner, &client, AUDIENCE, &[])
            .unwrap()
    };
    let login = |token: &str| {
        accounts
            .authenticate_agent(token, AUDIENCE, Transport::Http)
            .unwrap()
    };
    let tokens = issue();
    let first = login(tokens.access.token());
    assert!(accounts.workspace_allowed(&first).unwrap());
    assert!(accounts.agent_tools(&first).unwrap().is_empty());
    assert!(
        accounts
            .require_agent_permission(&first, crate::access::AgentPermission::Schedule)
            .is_err()
    );
    accounts.register_app(APP, &owner).unwrap();
    let linked = accounts
        .create_account(&owner, PROVIDER, "My account", b"fixture")
        .unwrap();
    accounts
        .link(APP, &owner, &PERSONAL, Some(&linked.id))
        .unwrap();
    let settings = || accounts.oauth_account_settings(&owner, &client).unwrap();
    assert_eq!(
        settings().policy,
        PersonalAccountPolicy::Selected { accounts: vec![] }
    );
    assert_eq!(settings().choices[0].account, linked.id);
    assert!(accounts.agent_tools(&first).unwrap().is_empty());
    accounts
        .grant_workspace_tools(&first, &owner, (APP, "v1"), &["lookup".into()], true, None)
        .unwrap();
    assert_eq!(settings().choices[0].account, linked.id);
    let tools = accounts.agent_tools(&first).unwrap();
    let enqueue = |actor: &AuthorizedAgent| {
        accounts.with_job_access(
            [(APP, &[PERSONAL][..], None)],
            &owner,
            false,
            Some(actor),
            |_| (),
        )
    };
    assert!(matches!(
        enqueue(&first),
        Err(AccountError::OutsideConnection)
    ));
    assert!(
        accounts
            .resolve(APP, Caller::Agent(&first), &PERSONAL)
            .is_err()
    );
    accounts
        .replace_oauth_account_policy(
            &owner,
            &client,
            &[ConnectionAccount {
                app: APP.into(),
                account: linked.id.clone(),
            }],
        )
        .unwrap();
    enqueue(&first).unwrap();
    let RefreshOutcome::Issued(next) = accounts
        .rotate_oauth_grant(&client, AUDIENCE, &tokens.refresh)
        .unwrap()
    else {
        panic!("refresh failed")
    };
    let renewed = login(next.access.token());
    assert_eq!(renewed.grant_id(), first.grant_id());
    assert_eq!(accounts.agent_tools(&renewed).unwrap(), tools);
    assert!(accounts.workspace_editor(&renewed, APP).unwrap());
    assert_eq!(
        accounts
            .resolve(APP, Caller::Agent(&renewed), &PERSONAL)
            .unwrap()
            .id,
        linked.id
    );
    assert!(
        accounts
            .authenticate_agent(tokens.access.token(), AUDIENCE, Transport::Http)
            .is_err()
    );
    let other = login(issue().access.token());
    assert!(accounts.agent_tools(&other).unwrap().is_empty());
    assert!(!accounts.workspace_editor(&other, APP).unwrap());
    accounts
        .replace_oauth_account_policy(&owner, &client, &[])
        .unwrap();
    assert!(matches!(
        enqueue(&renewed),
        Err(AccountError::OutsideConnection)
    ));
    accounts.revoke_oauth_client(&owner, &client).unwrap();
    assert!(!accounts.workspace_allowed(&renewed).unwrap());
    assert!(!accounts.workspace_allowed(&other).unwrap());
    assert!(
        accounts
            .rotate_oauth_grant(&client, AUDIENCE, &next.refresh)
            .is_err()
    );
}

#[test]
fn reviewed_personal_selection_limits_direct_broker_calls_and_rechecks_credentials() {
    let dir = tempfile::tempdir().unwrap();
    let accounts = Accounts::open(dir.path()).unwrap();
    accounts
        .unlock(VaultKey::new(Zeroizing::new([2; 32])))
        .unwrap();
    let owner = crate::access::users::fixture_principal(dir.path(), "owner");
    accounts.register_app(APP, &owner).unwrap();
    let inbox = Slot {
        many: true,
        ..PERSONAL
    };
    let connect = |label: &str, slot: &Slot<'_>| {
        let saved = accounts
            .create_account(&owner, PROVIDER, label, b"fixture")
            .unwrap();
        accounts.link(APP, &owner, slot, Some(&saved.id)).unwrap();
        saved.id
    };
    let work = connect("Work", &inbox);
    let home = connect("Personal", &inbox);
    let team = connect("Team", &SHARED);
    let key = accounts
        .workflow_approval_key(APP, Caller::User(&owner), &inbox, &work)
        .unwrap();
    let pins = [(inbox.binding_key(&work), key)].into();
    let actor = Caller::Selected(&owner, &pins);
    let fetch =
        |account: &str| accounts.resolve_credential(APP, actor, &inbox, Some(account), None);
    assert!(fetch(&work).is_ok());
    assert!(matches!(fetch(&home), Err(AccountError::MissingLink)));
    assert_eq!(accounts.resolve(APP, actor, &SHARED).unwrap().id, team);
    let later = connect("Other", &inbox);
    assert!(matches!(fetch(&later), Err(AccountError::MissingLink)));
    assert_eq!(
        accounts.linked_account_ids(APP, actor, &inbox).unwrap(),
        std::slice::from_ref(&work)
    );
    assert!(
        accounts
            .linked_account_ids(APP, Caller::Selected(&owner, &Default::default()), &inbox)
            .unwrap()
            .is_empty()
    );
    accounts.reconnect(&owner, &work, b"changed").unwrap();
    assert!(matches!(fetch(&work), Err(AccountError::MissingLink)));
    assert!(matches!(
        accounts.linked_account_ids(APP, actor, &inbox),
        Err(AccountError::StaleApproval)
    ));
    assert!(
        accounts
            .resolve_credential(APP, Caller::User(&owner), &inbox, Some(&work), None)
            .is_ok()
    );
}

#[test]
fn separate_agents_keep_reviewed_single_accounts_and_scheduled_pins() {
    use crate::access::accounts::LinkChange;

    let dir = tempfile::tempdir().unwrap();
    let accounts = Arc::new(Accounts::open(dir.path()).unwrap());
    accounts
        .unlock(VaultKey::new(Zeroizing::new([2; 32])))
        .unwrap();
    let owner = crate::access::users::fixture_principal(dir.path(), "owner");
    accounts.register_app(APP, &owner).unwrap();
    let home = accounts
        .connect_token(APP, &owner, &PERSONAL, "Home", b"first")
        .unwrap()
        .id;
    let work = accounts
        .create_account(&owner, PROVIDER, "Work", b"second")
        .unwrap()
        .id;
    let change = |change| accounts.change_link(APP, &owner, &PERSONAL, &change, Some(&home));
    let oauth = OAuth::new(accounts.clone());
    let connect = |name: &str| {
        let client = oauth
            .register(
                &owner,
                ClientRegistration {
                    name: name.into(),
                    redirect_uri: "http://127.0.0.1:32891/callback".into(),
                    tools: Vec::new(),
                    app_tools: Vec::new(),
                    permissions: AgentPermissions::default(),
                },
                true,
            )
            .unwrap();
        let grant = accounts
            .issue_oauth_fixture_grant(&owner, &client, AUDIENCE, &[])
            .unwrap();
        let actor = accounts
            .authenticate_agent(grant.access.token(), AUDIENCE, Transport::Http)
            .unwrap();
        accounts
            .grant_workspace_tools(&actor, &owner, (APP, "v1"), &["lookup".into()], false, None)
            .unwrap();
        (client, actor)
    };
    let (a, personal) = connect("Personal agent");
    let (b, office) = connect("Work agent");
    let manual = accounts
        .issue_workspace(&owner, AUDIENCE, Transport::Stdio, Duration::from_secs(60))
        .unwrap();
    let direct = accounts
        .authenticate_agent(manual.token(), AUDIENCE, Transport::Stdio)
        .unwrap();
    let allow = |client: &str, ids: &[&str]| {
        let entries = ids
            .iter()
            .map(|id| ConnectionAccount {
                app: APP.into(),
                account: (*id).into(),
            })
            .collect::<Vec<_>>();
        accounts.replace_oauth_account_policy(&owner, client, &entries)
    };
    let call = |agent: &AuthorizedAgent| accounts.resolve(APP, Caller::Agent(agent), &PERSONAL);
    let list = |agent: &AuthorizedAgent| {
        accounts
            .authorized_accounts(APP, Caller::Agent(agent), &PERSONAL)
            .unwrap()
            .into_iter()
            .map(|entry| entry.label)
            .collect::<Vec<_>>()
    };
    allow(&a, &[&home]).unwrap();
    assert!(allow(&b, &[&work]).is_err());
    change(LinkChange::Add(work.clone())).unwrap();
    assert_eq!(
        accounts
            .oauth_account_settings(&owner, &b)
            .unwrap()
            .choices
            .len(),
        2
    );
    assert!(list(&office).is_empty());
    assert_eq!(list(&direct), ["Home"]);
    assert_eq!(list(&personal), ["Home"]);
    assert!(matches!(
        call(&direct.select_account(APP, &work)),
        Err(AccountError::OutsideConnection)
    ));
    allow(&b, &[&work]).unwrap();
    assert_eq!(list(&office), ["Work"]);
    assert_eq!(call(&office).unwrap().broker_secret(), b"second");
    assert_eq!(call(&personal).unwrap().broker_secret(), b"first");
    assert_eq!(
        accounts
            .resolve(APP, Caller::User(&owner), &PERSONAL)
            .unwrap()
            .id,
        home
    );

    let event = [(
        APP.into(),
        [SourceAccount {
            account: work.clone(),
            slot: PERSONAL.name.into(),
            personal: true,
        }]
        .into(),
    )]
    .into();
    let reads_event = |agent| accounts.agent_can_read_sources(agent, APP, &event).unwrap();
    assert!(reads_event(&office));
    assert!(!reads_event(&personal));
    assert!(!reads_event(&direct));

    let review = |agent, pins| {
        accounts.with_job_access(
            [(APP, &[PERSONAL][..], pins)],
            &owner,
            false,
            Some(agent),
            |links| {
                assert!(links.selected);
                let chosen = &links.accounts[APP][0];
                assert_eq!(chosen.len(), 1);
                assert_eq!(chosen[0].account, work);
                [(PERSONAL.name.to_owned(), chosen[0].approval_key.clone())].into()
            },
        )
    };
    let pins: std::collections::BTreeMap<_, _> = review(&office, None).unwrap();
    let scheduled = || accounts.resolve(APP, Caller::Selected(&owner, &pins), &PERSONAL);
    assert_eq!(scheduled().unwrap().id, work);
    assert!(matches!(
        review(&personal, Some(pins.clone())),
        Err(AccountError::OutsideConnection)
    ));
    assert!(matches!(
        review(&direct, Some(pins.clone())),
        Err(AccountError::OutsideConnection)
    ));
    allow(&b, &[&work, &home]).unwrap();
    assert!(matches!(call(&office), Err(AccountError::ChooseAccount)));
    assert!(matches!(
        review(&office, None),
        Err(AccountError::ChooseAccount)
    ));
    assert_eq!(call(&office.select_account(APP, &home)).unwrap().id, home);
    let narrowed = office.select_account(APP, &work);
    assert_eq!(review(&narrowed, None).unwrap(), pins);
    assert_eq!(review(&office, Some(pins.clone())).unwrap(), pins);
    let different = office.select_account(APP, &home);
    assert!(matches!(
        review(&different, Some(pins.clone())),
        Err(AccountError::OutsideConnection)
    ));
    assert!(matches!(
        call(&office.select_account(APP, "unknown")),
        Err(AccountError::OutsideConnection)
    ));
    allow(&b, &[&home]).unwrap();
    assert!(matches!(
        call(&narrowed),
        Err(AccountError::OutsideConnection)
    ));
    assert!(!reads_event(&office));
    accounts.reset_oauth_account_policy(&owner, &b).unwrap();
    assert_eq!(list(&office), ["Home"]);
    assert!(!reads_event(&office));
    allow(&b, &[&work]).unwrap();

    change(LinkChange::Unlink(home.clone())).unwrap();
    assert!(
        accounts
            .resolve(APP, Caller::User(&owner), &PERSONAL)
            .is_err()
    );
    assert!(call(&direct).is_err());
    assert!(call(&personal).is_err());
    assert_eq!(call(&office).unwrap().id, work);
    assert_eq!(scheduled().unwrap().id, work);
    accounts.link(APP, &owner, &PERSONAL, Some(&home)).unwrap();
    assert_eq!(call(&direct).unwrap().id, home);
    assert_eq!(scheduled().unwrap().id, work);
    change(LinkChange::Unlink(work.clone())).unwrap();
    assert!(!reads_event(&office));
    assert!(matches!(
        call(&office),
        Err(AccountError::OutsideConnection)
    ));
    assert!(matches!(scheduled(), Err(AccountError::StaleApproval)));
    change(LinkChange::Add(work.clone())).unwrap();
    assert_eq!(scheduled().unwrap().id, work);
    accounts.reconnect(&owner, &work, b"changed").unwrap();
    assert!(matches!(scheduled(), Err(AccountError::StaleApproval)));
    assert_eq!(call(&direct).unwrap().id, home);
}
