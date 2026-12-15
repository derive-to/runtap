use super::*;
use crate::access::{
    AccountError, Accounts, AppRole, Caller, GrantScope, Slot, SlotScope, ToolAccess, Transport,
    VaultKey,
};
use std::thread;

fn store() -> (tempfile::TempDir, Users) {
    let dir = tempfile::tempdir().unwrap();
    let users = Users::open(dir.path()).unwrap();
    (dir, users)
}

fn operator(users: &Users, now: i64) -> Enrollment {
    let invite = users.provision_operator("Operator", now).unwrap();
    users.enroll(&invite.subject, &invite.token, now).unwrap()
}

fn member(users: &Users, owner: &Enrollment, label: &str, now: i64) -> Enrollment {
    let invite = users
        .invite_member(&owner.user.principal(), label, now)
        .unwrap();
    users.enroll(&invite.subject, &invite.token, now).unwrap()
}

#[test]
fn local_pairing_uses_shared_operator_permissions_and_preserves_owned_credentials() {
    let dir = tempfile::tempdir().unwrap();
    let users = Users::open(dir.path()).unwrap();
    users.prepare_local_operator().unwrap();
    users.prepare_local_operator().unwrap();
    let accounts = Accounts::open(dir.path()).unwrap();
    accounts
        .unlock(VaultKey::new(Zeroizing::new([67; 32])))
        .unwrap();
    let owner = Principal::new(LOCAL_OPERATOR.into());
    accounts.register_app("ledger", &owner).unwrap();
    let account = accounts
        .create_account(&owner, "fixture", "Local provider", b"fixture marker")
        .unwrap();
    let slot = Slot {
        name: "source",
        oauth_origin: None,
        provider: "fixture",
        scope: SlotScope::Personal,
        many: false,
    };
    accounts
        .link("ledger", &owner, &slot, Some(&account.id))
        .unwrap();

    let now = now_secs();
    let session = users.sign_in_local(now).unwrap();
    let operator = users.browser_principal(&session.token, now).unwrap();
    users.require_operator_session(&operator).unwrap();
    assert_eq!(operator.subject(), LOCAL_OPERATOR);
    assert!(matches!(
        users.provision_operator("Other", now),
        Err(UserError::OperatorEnrolled)
    ));
    assert!(matches!(
        users.reset_operator_sign_in(now),
        Err(UserError::Denied)
    ));
    assert!(matches!(
        users.sign_in(LOCAL_OPERATOR, &session.token, now),
        Err(UserError::Denied)
    ));
    assert_eq!(
        accounts
            .resolve("ledger", Caller::User(&operator), &slot)
            .unwrap()
            .broker_secret(),
        b"fixture marker"
    );
    let invite = users.invite_member(&operator, "Reader", now).unwrap();
    let member = users.enroll(&invite.subject, &invite.token, now).unwrap();
    let signed = users
        .sign_in(&member.user.id, &member.sign_in_key, now)
        .unwrap();
    let reader = users.browser_principal(&signed.token, now).unwrap();
    let group = accounts.create_group(&operator, "Readers").unwrap();
    accounts
        .set_group_member(&operator, &group.id, reader.subject(), true, None)
        .unwrap();
    accounts
        .set_group_role(&operator, "ledger", &group.id, Some(AppRole::User), None)
        .unwrap();
    assert!(accounts.can_run_personal_job("ledger", &reader).unwrap());
    assert!(matches!(
        accounts.resolve("ledger", Caller::User(&reader), &slot),
        Err(AccountError::MissingLink)
    ));
    drop(users);

    let reopened = Users::open(dir.path()).unwrap();
    reopened.prepare_local_operator().unwrap();
    assert_eq!(
        reopened.authenticate(&session.token, now).unwrap().role,
        UserRole::Operator
    );
    reopened.sign_out(&session.token).unwrap();
    assert!(matches!(
        reopened.require_operator_session(&operator),
        Err(UserError::Denied)
    ));
    assert_eq!(
        reopened.authenticate(&signed.token, now).unwrap().role,
        UserRole::Member
    );
}

#[test]
fn operator_provisioning_is_unique_and_pending_invitation_reissuable() {
    let (_dir, users) = store();
    let first = users.provision_operator("Operator", 10).unwrap();
    assert!(matches!(
        users.prepare_local_operator(),
        Err(UserError::Denied)
    ));
    assert!(matches!(
        users.enroll(&first.subject, &first.token, first.expires_at),
        Err(UserError::Denied)
    ));
    let next = users
        .provision_operator("New operator label", 10 + INVITE_SECONDS)
        .unwrap();
    assert_eq!(next.subject, first.subject);
    assert_ne!(next.token.as_str(), first.token.as_str());
    assert!(matches!(
        users.enroll(&first.subject, &first.token, 20),
        Err(UserError::Denied)
    ));
    assert!(matches!(
        users.sign_in(&next.subject, &next.token, 20),
        Err(UserError::Denied)
    ));
    let enrolled = users
        .enroll(&next.subject, &next.token, 10 + INVITE_SECONDS)
        .unwrap();
    assert_eq!(enrolled.user.role, UserRole::Operator);
    assert_eq!(enrolled.user.label, "New operator label");
    assert_ne!(enrolled.sign_in_key.as_str(), next.token.as_str());
    assert!(matches!(
        users.enroll(&next.subject, &next.token, next.expires_at - 1),
        Err(UserError::Denied)
    ));
    assert!(matches!(
        users.provision_operator("Another operator", 1_000),
        Err(UserError::OperatorEnrolled)
    ));
}

#[test]
fn directory_labels_distinguish_a_member_name_from_another_members_qualifier() {
    let (_dir, users) = store();
    let actor = operator(&users, 0).user.principal();
    let original = users.invite_member(&actor, "Lee", 1).unwrap();
    users.invite_member(&actor, "Lee", 2).unwrap();
    let name = format!("Lee · {}", &original.subject[..8]);
    users.invite_member(&actor, &name, 3).unwrap();
    let members = users.members(&actor).unwrap();
    let names = members
        .iter()
        .map(|m| &m.label)
        .collect::<std::collections::BTreeSet<_>>();
    assert_eq!(names.len(), members.len());
    assert!(names.contains(&name));
}

#[test]
fn member_invitation_binds_a_subject_survives_reopen_and_consumes_once() {
    let (dir, users) = store();
    let ops = operator(&users, 0).user.principal();
    let alice = users.invite_member(&ops, "Alice", 1).unwrap();
    let bob = users.invite_member(&ops, "Bob", 2).unwrap();
    assert_ne!(alice.subject, bob.subject);
    assert!(users.active_user(&alice.subject).unwrap().is_none());
    assert!(matches!(
        users.enroll(&alice.subject, &bob.token, 4),
        Err(UserError::Denied)
    ));
    let minted = users
        .renew_member_invite(&ops, &bob.subject, Some(&bob.revision), 5)
        .unwrap();
    assert!(matches!(
        users.renew_member_invite(&ops, &bob.subject, Some(&bob.revision), 5),
        Err(UserError::InviteChanged)
    ));
    assert_eq!(bob.subject, minted.subject);
    assert!(matches!(
        users.enroll(&bob.subject, &bob.token, 6),
        Err(UserError::Denied)
    ));
    drop(users);

    let reopened = Users::open(dir.path()).unwrap();
    let won = reopened.enroll(&minted.subject, &minted.token, 7).unwrap();
    assert_eq!(won.user.label, "Bob");
    assert_eq!(won.user.role, UserRole::Member);
    assert!(matches!(
        reopened.enroll(&minted.subject, &minted.token, 8),
        Err(UserError::Denied)
    ));
    let other = reopened.enroll(&alice.subject, &alice.token, 8).unwrap();
    assert!(matches!(
        reopened.sign_in(&won.user.id, &other.sign_in_key, 9),
        Err(UserError::Denied)
    ));
    assert!(matches!(
        reopened.invite_member(&won.user.principal(), "Outsider", 10),
        Err(UserError::Denied)
    ));
    assert!(matches!(
        reopened.revoke_member(&won.user.principal(), &other.user.id, 10),
        Err(UserError::Denied)
    ));
}

#[test]
fn two_concurrent_consumptions_produce_one_login_key() {
    let (_dir, users) = store();
    let ops = operator(&users, 0).user.principal();
    let invite = users.invite_member(&ops, "One member", 1).unwrap();
    let (a, b) = thread::scope(|scope| {
        let first = scope.spawn(|| users.enroll(&invite.subject, &invite.token, 2));
        let second = scope.spawn(|| users.enroll(&invite.subject, &invite.token, 2));
        (first.join().unwrap(), second.join().unwrap())
    });
    let accepted = match (a, b) {
        (Ok(enrolled), Err(UserError::Denied)) | (Err(UserError::Denied), Ok(enrolled)) => enrolled,
        _ => panic!("expected exactly one enrollment"),
    };
    assert!(
        users
            .sign_in(&accepted.user.id, &accepted.sign_in_key, 3)
            .is_ok()
    );
}

#[test]
fn sessions_are_distinct_per_subject_and_persistent_without_plaintext() {
    let (dir, users) = store();
    let ops = operator(&users, 0);
    let alice = member(&users, &ops, "Alice", 1);
    let bob = member(&users, &ops, "Bob", 2);
    let alpha = users
        .sign_in(&alice.user.id, &alice.sign_in_key, 3)
        .unwrap();
    let beta = users.sign_in(&bob.user.id, &bob.sign_in_key, 4).unwrap();
    assert_ne!(alpha.token.as_str(), beta.token.as_str());
    assert!(matches!(
        users.authenticate(&alice.sign_in_key, 5),
        Err(UserError::Denied)
    ));
    drop(users);
    let reopened = Users::open(dir.path()).unwrap();
    assert_eq!(reopened.authenticate(&alpha.token, 6).unwrap(), alice.user);
    assert_eq!(reopened.authenticate(&beta.token, 6).unwrap(), bob.user);
    assert!(matches!(
        reopened.authenticate(&beta.token, beta.expires_at),
        Err(UserError::Denied)
    ));

    let db = reopened.connect(false).unwrap();
    let stored_key: Vec<u8> = db
        .query_row(
            "SELECT sign_in_hash FROM hosted_users WHERE id=?1",
            [&alice.user.id],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(
        stored_key,
        secret_hash(b"sign-in", &alice.sign_in_key).unwrap()
    );
    assert_ne!(stored_key, alice.sign_in_key.as_bytes());
    let stored_session: Vec<u8> = db
        .query_row(
            "SELECT digest FROM hosted_sessions WHERE subject=?1",
            [&alice.user.id],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(
        stored_session,
        secret_hash(b"session", &alpha.token).unwrap()
    );
    assert_ne!(stored_session, alpha.token.as_bytes());
    reopened.sign_out(&alpha.token).unwrap();
    assert!(matches!(
        reopened.authenticate(&alpha.token, 7),
        Err(UserError::Denied)
    ));
    assert_eq!(reopened.authenticate(&beta.token, 7).unwrap(), bob.user);
    assert!(
        reopened
            .sign_in(&alice.user.id, &alice.sign_in_key, 8)
            .is_ok()
    );
}

#[test]
fn revoking_membership_blocks_the_key_session_and_linked_access_across_reopen() {
    let (dir, users) = store();
    let ops = operator(&users, 0);
    let alice = member(&users, &ops, "Alice", 1);
    let bob = member(&users, &ops, "Bob", 2);
    let alpha = users
        .sign_in(&alice.user.id, &alice.sign_in_key, 3)
        .unwrap();
    let beta = users.sign_in(&bob.user.id, &bob.sign_in_key, 3).unwrap();
    let ops = ops.user.principal();
    let alice_principal = alpha.user.principal();
    let bob_principal = beta.user.principal();
    let accounts = Accounts::open(dir.path()).unwrap();
    accounts
        .unlock(VaultKey::new(Zeroizing::new([67; 32])))
        .unwrap();
    accounts.register_app("ledger", &ops).unwrap();
    assert!(!accounts.can_use("ledger", &alice_principal).unwrap());
    assert!(!accounts.can_use("ledger", &bob_principal).unwrap());
    accounts
        .set_role("ledger", &ops, &alice_principal, Some(AppRole::Editor))
        .unwrap();
    accounts
        .set_role("ledger", &ops, &bob_principal, Some(AppRole::User))
        .unwrap();
    let saved = accounts
        .create_account(&alice_principal, "fixture", "Alice key", b"fixture marker")
        .unwrap();
    let slot = Slot {
        name: "shared",
        oauth_origin: None,
        provider: "fixture",
        scope: SlotScope::App,
        many: false,
    };
    accounts
        .link("ledger", &alice_principal, &slot, Some(&saved.id))
        .unwrap();
    assert!(
        accounts
            .resolve("ledger", Caller::Background, &slot)
            .is_ok()
    );
    let tool = ToolAccess {
        app: "ledger".into(),
        tool: "record".into(),
    };
    let grant = accounts
        .issue_agent_grant(
            &alice_principal,
            "https://runtap.example/mcp",
            Transport::Http,
            GrantScope {
                tools: &[tool],
                ..GrantScope::default()
            },
            Duration::from_secs(60),
        )
        .unwrap();
    assert!(
        accounts
            .authenticate_agent(grant.token(), "https://runtap.example/mcp", Transport::Http)
            .is_ok()
    );

    users.revoke_member(&ops, &alice.user.id, 4).unwrap();
    drop(users);
    let users = Users::open(dir.path()).unwrap();
    assert!(matches!(
        users.sign_in(&alice.user.id, &alice.sign_in_key, 5),
        Err(UserError::Denied)
    ));
    assert!(matches!(
        users.authenticate(&alpha.token, 5),
        Err(UserError::Denied)
    ));
    assert!(users.active_user(&alice.user.id).unwrap().is_none());
    assert_eq!(users.authenticate(&beta.token, 5).unwrap(), bob.user);
    assert!(!accounts.can_use("ledger", &alice_principal).unwrap());
    assert!(accounts.can_use("ledger", &bob_principal).unwrap());
    assert!(matches!(
        accounts.resolve("ledger", Caller::Background, &slot),
        Err(AccountError::MissingLink)
    ));
    assert!(
        accounts
            .authenticate_agent(grant.token(), "https://runtap.example/mcp", Transport::Http)
            .is_err()
    );
    assert_eq!(accounts.list(&alice_principal).unwrap().len(), 1);
}

#[test]
fn directory_reports_only_invitations_that_can_be_accepted() {
    let (_dir, users) = store();
    let now = now_secs();
    let ops = operator(&users, now).user.principal();
    let link = users
        .invite_member_with_role(&ops, "Admin", true, now)
        .unwrap();
    let admin = users
        .enroll(&link.subject, &link.token, now)
        .unwrap()
        .user
        .principal();
    let invite = users.invite_member(&admin, "Invited", now).unwrap();
    let pending = || {
        users
            .members(&ops)
            .unwrap()
            .iter()
            .any(|m| m.id == invite.subject && m.invited)
    };
    assert!(pending());
    let reset = users
        .reset_member_sign_in(&ops, admin.subject(), now)
        .unwrap();
    assert!(users.enroll(&invite.subject, &invite.token, now).is_err());
    assert!(!pending());
    users.enroll(&reset.subject, &reset.token, now).unwrap();
    assert!(pending());
    users.enroll(&invite.subject, &invite.token, now).unwrap();
    assert!(!pending());
}

#[test]
fn suspended_invitation_still_has_a_cancellable_revision() {
    let (_dir, users) = store();
    let now = now_secs();
    let ops = operator(&users, now).user.principal();
    let link = users
        .invite_member_with_role(&ops, "Admin", true, now)
        .unwrap();
    let admin = users
        .enroll(&link.subject, &link.token, now)
        .unwrap()
        .user
        .principal();
    let invite = users.invite_member(&admin, "Invited", now).unwrap();
    let target = || {
        let entry = users
            .members(&ops)
            .unwrap()
            .into_iter()
            .find(|m| m.id == invite.subject)
            .unwrap();
        serde_json::to_value(entry).unwrap()
    };
    let original = target();
    assert!(original["invite_revision"].is_string());
    let replacement = users
        .renew_member_invite(&admin, &invite.subject, Some(&invite.revision), now)
        .unwrap();
    let latest = target();
    assert_ne!(original["invite_revision"], latest["invite_revision"]);
    assert_ne!(latest["invite_revision"], replacement.token.as_str());
    let reset = users
        .reset_member_sign_in(&ops, admin.subject(), now)
        .unwrap();
    let held = target();
    assert_eq!(held["invited"], false);
    assert_eq!(held["invite_revision"], latest["invite_revision"]);
    assert!(matches!(
        users.cancel_member_invite(&ops, &invite.subject, &invite.revision, now),
        Err(UserError::InviteChanged)
    ));
    users
        .cancel_member_invite(&ops, &invite.subject, &replacement.revision, now)
        .unwrap();
    users.enroll(&reset.subject, &reset.token, now).unwrap();
    assert!(
        users
            .enroll(&invite.subject, &replacement.token, now)
            .is_err()
    );
    assert!(target()["invite_revision"].is_null());
}

#[test]
fn cancelling_an_invitation_only_withdraws_that_sign_in_link() {
    let (_dir, users) = store();
    let ops = operator(&users, 0);
    let alice = member(&users, &ops, "Alice", 1);
    let actor = ops.user.principal();
    let subject = &alice.user.id;
    let reset = users.reset_member_sign_in(&actor, subject, 2).unwrap();
    users
        .cancel_member_invite(&actor, subject, &reset.revision, 3)
        .unwrap();
    assert!(users.enroll(subject, &reset.token, 3).is_err());
    assert!(users.revoked_ids().unwrap().is_none());
    let replacement = users.renew_member_invite(&actor, subject, None, 4).unwrap();
    let joined = users.enroll(subject, &replacement.token, 5).unwrap();
    assert_eq!(joined.user, alice.user);
    assert!(matches!(
        users.cancel_member_invite(&actor, subject, &replacement.revision, 6),
        Err(UserError::InviteChanged)
    ));
    assert_eq!(users.active_user(subject).unwrap(), Some(alice.user));
}

#[test]
fn explicit_key_recovery_keeps_subjects_and_invalidates_old_sessions() {
    let (_dir, users) = store();
    let ops = operator(&users, 0);
    let alice = member(&users, &ops, "Alice", 1);
    let alpha = users
        .sign_in(&alice.user.id, &alice.sign_in_key, 2)
        .unwrap();

    let reissue = users
        .reset_member_sign_in(&ops.user.principal(), &alice.user.id, 3)
        .unwrap();
    assert_eq!(reissue.subject, alice.user.id);
    assert!(matches!(
        users.sign_in(&alice.user.id, &alice.sign_in_key, 4),
        Err(UserError::Denied)
    ));
    assert!(matches!(
        users.authenticate(&alpha.token, 4),
        Err(UserError::Denied)
    ));
    let replaced = users.enroll(&alice.user.id, &reissue.token, 4).unwrap();
    assert_eq!(replaced.user, alice.user);
    assert!(
        users
            .sign_in(&alice.user.id, &replaced.sign_in_key, 5)
            .is_ok()
    );

    let ops_session = users.sign_in(&ops.user.id, &ops.sign_in_key, 5).unwrap();
    let recover = users.reset_operator_sign_in(6).unwrap();
    assert_eq!(recover.subject, ops.user.id);
    assert!(matches!(
        users.sign_in(&ops.user.id, &ops.sign_in_key, 7),
        Err(UserError::Denied)
    ));
    assert!(matches!(
        users.authenticate(&ops_session.token, 7),
        Err(UserError::Denied)
    ));
    let ops_replaced = users.enroll(&ops.user.id, &recover.token, 7).unwrap();
    assert_eq!(ops_replaced.user, ops.user);
    assert!(
        users
            .sign_in(&ops.user.id, &ops_replaced.sign_in_key, 8)
            .is_ok()
    );
}

#[test]
fn app_recovery_rechecks_operator_active_editors_and_account_ownership() {
    let (dir, users) = store();
    let now = now_secs();
    let ops = operator(&users, now);
    let owner = member(&users, &ops, "Owner", now);
    let editor = member(&users, &ops, "Editor", now);
    let admin = users
        .invite_member_with_role(&ops.user.principal(), "Admin", true, now)
        .unwrap();
    let admin = users.enroll(&admin.subject, &admin.token, now).unwrap();
    let browser = |user: &Enrollment| {
        let session = users
            .sign_in(&user.user.id, &user.sign_in_key, now)
            .unwrap();
        users.browser_principal(&session.token, now).unwrap()
    };
    let (operator, owner, editor, admin) = (
        browser(&ops),
        browser(&owner),
        browser(&editor),
        browser(&admin),
    );
    let accounts = Accounts::open(dir.path()).unwrap();
    accounts
        .unlock(VaultKey::new(Zeroizing::new([67; 32])))
        .unwrap();
    let group = accounts.create_group(&operator, "Editors").unwrap();
    accounts
        .set_group_member(&operator, &group.id, editor.subject(), true, None)
        .unwrap();
    accounts.register_app("ledger", &owner).unwrap();
    accounts
        .set_group_role(&owner, "ledger", &group.id, Some(AppRole::Editor), None)
        .unwrap();
    let account = accounts
        .create_account(&owner, "fixture", "First account", b"fixture marker")
        .unwrap();
    let slot = Slot {
        name: "shared",
        oauth_origin: None,
        provider: "fixture",
        scope: SlotScope::App,
        many: false,
    };
    accounts
        .link("ledger", &owner, &slot, Some(&account.id))
        .unwrap();

    let handover = |requester: &Principal, target: &Principal| {
        users.reassign_app(requester, owner.subject(), "ledger", target.subject())
    };
    assert!(handover(&operator, &editor).is_err());
    users
        .revoke_member(&operator, owner.subject(), now)
        .unwrap();
    let can_recover = |actor: &Principal| {
        users
            .members(actor)
            .unwrap()
            .iter()
            .any(|entry| !entry.recovery.is_empty())
    };
    assert!(!can_recover(&admin));
    assert!(!can_recover(&ops.user.principal()));
    assert!(can_recover(&operator));
    assert!(handover(&admin, &admin).is_err());
    assert!(handover(&operator, &operator).is_err());
    users
        .reset_member_sign_in(&operator, editor.subject(), now)
        .unwrap();
    assert!(handover(&operator, &operator).is_err());
    assert!(handover(&operator, &editor).is_err());
    accounts
        .set_group_member(&operator, &group.id, editor.subject(), false, None)
        .unwrap();
    assert!(handover(&operator, &editor).is_err());
    handover(&operator, &operator).unwrap();
    assert!(!can_recover(&operator));
    assert!(accounts.app_groups(&operator, "ledger").is_ok());
    assert!(matches!(
        accounts.resolve("ledger", Caller::Background, &slot),
        Err(AccountError::MissingLink)
    ));
    assert!(
        accounts
            .link("ledger", &operator, &slot, Some(&account.id))
            .is_err()
    );
    let replacement = accounts
        .create_account(&operator, "fixture", "Replacement", b"new fixture")
        .unwrap();
    accounts
        .link("ledger", &operator, &slot, Some(&replacement.id))
        .unwrap();
    assert!(
        accounts
            .resolve("ledger", Caller::Background, &slot)
            .is_ok()
    );
    assert!(handover(&operator, &operator).is_err());
}
