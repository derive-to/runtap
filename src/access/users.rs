#[cfg(test)]
use std::time::Duration;
use std::{
    io,
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

use rusqlite::{Connection, OptionalExtension, Row, params};
use serde::Serialize;
use sha2::{Digest, Sha256};
use thiserror::Error;
use zeroize::Zeroizing;

use super::{Principal, random_secret};

const INVITE_SECONDS: i64 = 15 * 60;
const SESSION_SECONDS: i64 = 12 * 60 * 60;
pub(super) const LOCAL_OPERATOR: &str = "local-operator";

pub type Result<T> = std::result::Result<T, UserError>;

#[derive(Debug, Error)]
pub enum UserError {
    #[error("User authentication or authorization denied")]
    Denied,
    #[error("The operator has already enrolled")]
    OperatorEnrolled,
    #[error("The invitation has changed")]
    InviteChanged,
    #[error("Invalid user settings")]
    Invalid,
    #[error("Could not generate user credentials")]
    Random,
    #[error("User store unavailable")]
    Io(#[from] io::Error),
    #[error("User database unavailable")]
    Sql(#[from] rusqlite::Error),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum UserRole {
    Operator,
    Admin,
    Member,
}

impl UserRole {
    pub fn manages_instance(self) -> bool {
        matches!(self, Self::Operator | Self::Admin)
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct User {
    pub id: String,
    pub label: String,
    pub role: UserRole,
}

impl User {
    pub fn principal(&self) -> Principal {
        Principal::new(self.id.clone())
    }

    fn from_row(row: &Row<'_>) -> rusqlite::Result<Self> {
        Ok(Self {
            id: row.get(0)?,
            label: row.get(1)?,
            role: if row.get::<_, bool>(2)? {
                UserRole::Operator
            } else if row.get::<_, bool>(3)? {
                UserRole::Admin
            } else {
                UserRole::Member
            },
        })
    }
}

#[derive(Serialize)]
pub(super) struct MemberView {
    pub id: String,
    pub label: String,
    pub role: UserRole,
    pub active: bool,
    pub invited: bool,
    pub invite_revision: Option<String>,
    pub revoked: bool,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    recovery: Vec<departure::Recovery>,
}

pub struct Invite {
    pub subject: String,
    pub token: Zeroizing<String>,
    pub expires_at: i64,
    pub(super) revision: String,
}

pub struct Enrollment {
    pub user: User,
    pub sign_in_key: Zeroizing<String>,
}

pub struct Session {
    pub user: User,
    pub token: Zeroizing<String>,
    pub expires_at: i64,
}

pub struct Users {
    database: PathBuf,
    pub(super) company_sso: super::sso::CompanySso,
}

mod departure;
pub(crate) use departure::Revocations;
pub(super) mod profile;
mod sso;

pub(super) const SCHEMA: &str = "CREATE TABLE IF NOT EXISTS hosted_users (
                id TEXT PRIMARY KEY NOT NULL,
                label TEXT NOT NULL,
                operator INTEGER NOT NULL CHECK(operator IN (0,1)),
                administrator INTEGER NOT NULL DEFAULT 0 CHECK(administrator IN (0,1)),
                sign_in_hash BLOB UNIQUE CHECK(sign_in_hash IS NULL OR length(sign_in_hash)=32),
                revoked_at INTEGER,
                CHECK(revoked_at IS NULL OR sign_in_hash IS NULL)
            ) STRICT;
            CREATE UNIQUE INDEX IF NOT EXISTS hosted_single_operator
                ON hosted_users (operator) WHERE operator=1;
            CREATE TABLE IF NOT EXISTS hosted_invites (
                subject TEXT PRIMARY KEY REFERENCES hosted_users(id),
                digest BLOB NOT NULL UNIQUE CHECK(length(digest)=32),
                expires_at INTEGER NOT NULL,
                inviter TEXT REFERENCES hosted_users(id)
            ) STRICT;
            CREATE TABLE IF NOT EXISTS hosted_sessions (
                digest BLOB PRIMARY KEY NOT NULL CHECK(length(digest)=32),
                subject TEXT NOT NULL REFERENCES hosted_users(id),
                expires_at INTEGER NOT NULL,
                device TEXT NOT NULL DEFAULT ''
            ) STRICT;
            CREATE INDEX IF NOT EXISTS hosted_sessions_subject ON hosted_sessions (subject);
            CREATE TABLE IF NOT EXISTS hosted_oidc_identities (
                issuer TEXT NOT NULL,
                subject TEXT NOT NULL,
                user TEXT NOT NULL UNIQUE REFERENCES hosted_users(id),
                PRIMARY KEY (issuer, subject)
            ) STRICT, WITHOUT ROWID;
";

impl Users {
    pub fn open(profile: &Path) -> Result<Self> {
        let store = Self {
            database: profile.canonicalize()?.join("host.sqlite"),
            company_sso: super::sso::CompanySso::from_env(),
        };
        super::initialize(&mut store.connect(true)?)?;
        Ok(store)
    }

    pub(crate) fn prepare_local_operator(&self) -> Result<()> {
        self.write(|tx| {
            tx.execute(
                "INSERT INTO hosted_users(id,label,operator)
             SELECT ?1,'Local operator',1 WHERE NOT EXISTS (SELECT 1 FROM hosted_users WHERE operator=1)",
                [LOCAL_OPERATOR],
            )?;
            local_operator(tx)?;
            Ok(())
        })
    }

    pub(super) fn sign_in_local(&self, now: i64) -> Result<Session> {
        self.write(|tx| issue_session(tx, local_operator(tx)?, now, "Local browser"))
    }

    /// The local deployment operator can reissue an unconsumed operator invitation.
    pub fn provision_operator(&self, label: &str, now: i64) -> Result<Invite> {
        let label = checked_label(label)?;
        self.write(|tx| {
            let existing = tx
                .query_row(
                    "SELECT id,sign_in_hash IS NOT NULL FROM hosted_users WHERE operator=1",
                    [],
                    |row| Ok((row.get::<_, String>(0)?, row.get::<_, bool>(1)?)),
                )
                .optional()?;
            let subject = match existing {
                Some((_, true)) => return Err(UserError::OperatorEnrolled),
                Some((id, _)) if id == LOCAL_OPERATOR => return Err(UserError::OperatorEnrolled),
                Some((id, false)) => {
                    tx.execute(
                        "UPDATE hosted_users SET label=?2 WHERE id=?1",
                        params![id, label],
                    )?;
                    id
                }
                None => insert_user(tx, label, true)?,
            };
            issue_invite(tx, subject, None, now)
        })
    }

    pub(super) fn members(&self, actor: &Principal) -> Result<Vec<MemberView>> {
        let db = self.connect(false)?;
        let tx = db.unchecked_transaction()?;
        require_operator(&tx, actor)?;
        let mut recovery = departure::recoveries(&tx, actor, None)?;
        let mut query = tx.prepare(
            "SELECT u.id,u.label,u.operator,u.administrator,u.active,u.revoked,
                EXISTS(SELECT 1 FROM eligible_invites i WHERE i.subject=u.id AND i.expires_at>?1),
                pending.digest
             FROM member_directory u
             LEFT JOIN hosted_invites pending ON pending.subject=u.id AND pending.expires_at>?1
             ORDER BY u.operator DESC,u.label COLLATE NOCASE,u.id",
        )?;
        Ok(query
            .query_map([now_secs()], |row| {
                let user = User::from_row(row)?;
                Ok(MemberView {
                    recovery: recovery.remove(&user.id).unwrap_or_default(),
                    id: user.id,
                    label: user.label,
                    role: user.role,
                    active: row.get(4)?,
                    revoked: row.get(5)?,
                    invited: row.get(6)?,
                    invite_revision: row
                        .get::<_, Option<Vec<u8>>>(7)?
                        .as_deref()
                        .map(invite_revision),
                })
            })?
            .collect::<rusqlite::Result<_>>()?)
    }

    pub fn invite_member(&self, operator: &Principal, label: &str, now: i64) -> Result<Invite> {
        self.invite_member_with_role(operator, label, false, now)
    }

    pub(super) fn invite_member_with_role(
        &self,
        operator: &Principal,
        label: &str,
        admin: bool,
        now: i64,
    ) -> Result<Invite> {
        let label = checked_label(label)?;
        self.write(|tx| {
            require_operator(tx, operator)?;
            let subject = insert_user(tx, label, false)?;
            if admin {
                tx.execute(
                    "UPDATE hosted_users SET administrator=1 WHERE id=?1",
                    [&subject],
                )?;
            }
            issue_invite(tx, subject, Some(operator.subject()), now)
        })
    }

    pub fn renew_member_invite(
        &self,
        operator: &Principal,
        subject: &str,
        expected: Option<&str>,
        now: i64,
    ) -> Result<Invite> {
        self.write(|tx| {
            require_operator(tx, operator)?;
            require_current_invite(tx, subject, expected, now)?;
            issue_invite(tx, subject.to_owned(), Some(operator.subject()), now)
        })
    }

    pub(super) fn cancel_member_invite(
        &self,
        actor: &Principal,
        subject: &str,
        expected: &str,
        now: i64,
    ) -> Result<()> {
        self.write(|tx| {
            require_operator(tx, actor)?;
            require_current_invite(tx, subject, Some(expected), now)?;
            tx.execute("DELETE FROM hosted_invites WHERE subject=?1", [subject])?;
            Ok(())
        })
    }

    /// Reissue the operator credential from the local deployment console.
    pub fn reset_operator_sign_in(&self, now: i64) -> Result<Invite> {
        self.write(|tx| {
            let subject: String = tx
                .query_row(
                    "SELECT id FROM hosted_users WHERE operator=1 AND id<>?1",
                    [LOCAL_OPERATOR],
                    |row| row.get(0),
                )
                .optional()?
                .ok_or(UserError::Denied)?;
            reset_sign_in(tx, subject, None, now)
        })
    }

    pub fn reset_member_sign_in(
        &self,
        operator: &Principal,
        subject: &str,
        now: i64,
    ) -> Result<Invite> {
        self.write(|tx| {
            require_operator(tx, operator)?;
            let member: bool = tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM hosted_users WHERE id=?1 AND operator=0 AND revoked_at IS NULL
             AND NOT EXISTS(SELECT 1 FROM hosted_oidc_identities WHERE user=?1))",
                [subject],
                |row| row.get(0),
            )?;
            if !member {
                return Err(UserError::Denied);
            }
            reset_sign_in(tx, subject.to_owned(), Some(operator.subject()), now)
        })
    }

    pub fn enroll(&self, subject: &str, invite: &str, now: i64) -> Result<Enrollment> {
        let digest = secret_hash(b"invitation", invite)?;
        if now < 0 {
            return Err(UserError::Invalid);
        }
        self.write(|tx| {
            let consumed = tx.execute(
                "DELETE FROM hosted_invites WHERE subject=?1 AND digest=?2
                 AND EXISTS(SELECT 1 FROM eligible_invites WHERE subject=?1 AND expires_at>?3)",
                params![subject, digest, now],
            )?;
            if consumed != 1 {
                return Err(UserError::Denied);
            }
            let sign_in_key = new_secret()?;
            let key_hash = secret_hash(b"sign-in", sign_in_key.as_str())?;
            let user = tx
                .query_row(
                    "UPDATE hosted_users SET sign_in_hash=?2
             WHERE id=?1 AND sign_in_hash IS NULL AND revoked_at IS NULL
             RETURNING id,label,operator,administrator",
                    params![subject, key_hash],
                    User::from_row,
                )
                .optional()?
                .ok_or(UserError::Denied)?;
            Ok(Enrollment { user, sign_in_key })
        })
    }

    pub fn sign_in(&self, subject: &str, key: &str, now: i64) -> Result<Session> {
        self.sign_in_with_device(subject, key, now, "API client")
    }

    pub(super) fn sign_in_with_device(
        &self,
        subject: &str,
        key: &str,
        now: i64,
        device: &str,
    ) -> Result<Session> {
        let sign_in_hash = secret_hash(b"sign-in", key)?;
        self.write(|tx| {
            let user = tx
                .query_row(
                    "SELECT id,label,operator,administrator FROM hosted_users
             WHERE id=?1 AND sign_in_hash=?2 AND revoked_at IS NULL",
                    params![subject, sign_in_hash],
                    User::from_row,
                )
                .optional()?
                .ok_or(UserError::Denied)?;
            issue_session(tx, user, now, device)
        })
    }

    pub fn authenticate(&self, token: &str, now: i64) -> Result<User> {
        self.session_user(&secret_hash(b"session", token)?, now)
    }

    pub(super) fn browser_principal(&self, token: &str, now: i64) -> Result<Principal> {
        let digest = secret_hash(b"session", token)?;
        let user = self.session_user(&digest, now)?;
        Ok(Principal {
            browser_session: Some(digest),
            ..Principal::new(user.id)
        })
    }

    fn session_user(&self, digest: &[u8; 32], now: i64) -> Result<User> {
        if now < 0 {
            return Err(UserError::Invalid);
        }
        self.connect(false)?
            .query_row(
                "SELECT u.id,u.label,u.operator,u.administrator FROM hosted_sessions s
             JOIN hosted_active_users u ON u.id=s.subject
             WHERE s.digest=?1 AND s.expires_at>?2",
                params![digest, now],
                User::from_row,
            )
            .optional()?
            .ok_or(UserError::Denied)
    }

    pub fn sign_out(&self, token: &str) -> Result<()> {
        let digest = secret_hash(b"session", token)?;
        self.connect(false)?
            .execute("DELETE FROM hosted_sessions WHERE digest=?1", [digest])?;
        Ok(())
    }

    pub(crate) fn require_operator_session(&self, actor: &Principal) -> Result<()> {
        if actor.browser_session.is_none() {
            return Err(UserError::Denied);
        }
        require_operator(&self.connect(false)?, actor)
    }

    pub(super) fn display_name(&self, subject: &str) -> Result<Option<String>> {
        self.connect(false)?
            .query_row(
                "SELECT CASE WHEN u.label GLOB '* · ????????' OR EXISTS (
                    SELECT 1 FROM hosted_active_users other WHERE other.label=u.label AND other.id<>u.id
                 ) THEN u.label || ' · ' || substr(u.id,1,8) ELSE u.label END
                 FROM hosted_active_users u WHERE u.id=?1",
                [subject],
                |row| row.get(0),
            )
            .optional()
            .map_err(Into::into)
    }

    pub fn active_user(&self, subject: &str) -> Result<Option<User>> {
        self.connect(false)?
            .query_row(
                "SELECT id,label,operator,administrator FROM hosted_active_users WHERE id=?1",
                [subject],
                User::from_row,
            )
            .optional()
            .map_err(Into::into)
    }

    pub fn revoke_member(&self, operator: &Principal, subject: &str, now: i64) -> Result<()> {
        if operator.subject() == subject {
            return Err(UserError::Denied);
        }
        if now < 0 {
            return Err(UserError::Invalid);
        }
        self.write(|tx| {
            require_operator(tx, operator)?;
            let updated = tx.execute(
                "UPDATE hosted_users SET sign_in_hash=NULL,revoked_at=?2
             WHERE id=?1 AND operator=0 AND revoked_at IS NULL",
                params![subject, now],
            )?;
            if updated != 1 {
                return Err(UserError::Denied);
            }
            invalidate_sessions(tx, subject)?;
            profile::retire_shared_clients(tx, subject)?;
            tx.execute(
                "DELETE FROM hosted_invites WHERE subject=?1 OR inviter=?1",
                [subject],
            )?;
            tx.execute("DELETE FROM group_members WHERE subject=?1", [subject])?;
            tx.execute(
                "DELETE FROM account_links WHERE subject=?1 OR account IN (
                     SELECT id FROM provider_accounts WHERE owner=?1
                 )",
                [subject],
            )?;
            tx.execute("DELETE FROM app_access WHERE subject=?1", [subject])?;
            Ok(())
        })
    }

    fn write<T>(&self, action: impl FnOnce(&rusqlite::Transaction<'_>) -> Result<T>) -> Result<T> {
        crate::sqlite::write(&self.database, action)
    }

    fn connect(&self, create: bool) -> Result<Connection> {
        Ok(crate::sqlite::connect(&self.database, create)?)
    }
}

pub fn now_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
        .try_into()
        .unwrap_or(i64::MAX)
}

pub(super) fn session_current(
    db: &Connection,
    subject: &str,
    digest: &[u8; 32],
) -> rusqlite::Result<bool> {
    db.query_row(
        "SELECT EXISTS(SELECT 1 FROM hosted_sessions s JOIN hosted_active_users u ON u.id=s.subject
         WHERE s.digest=?1 AND s.subject=?2 AND s.expires_at>?3)",
        params![digest, subject, now_secs()],
        |row| row.get(0),
    )
}

pub(crate) fn user_active(db: &Connection, subject: &str) -> rusqlite::Result<bool> {
    db.query_row(
        "SELECT EXISTS(SELECT 1 FROM hosted_active_users WHERE id=?1)",
        [subject],
        |row| row.get(0),
    )
}

fn issue_session(db: &Connection, user: User, now: i64, device: &str) -> Result<Session> {
    let expires_at = expires(now, SESSION_SECONDS)?;
    let token = new_secret()?;
    let digest = secret_hash(b"session", token.as_str())?;
    db.execute("DELETE FROM hosted_sessions WHERE expires_at<=?1", [now])?;
    db.execute(
        "INSERT INTO hosted_sessions(digest,subject,expires_at,device) VALUES (?1,?2,?3,?4)",
        params![digest, user.id, expires_at, device],
    )?;
    Ok(Session {
        user,
        token,
        expires_at,
    })
}

fn expires(now: i64, ttl: i64) -> Result<i64> {
    (now >= 0)
        .then(|| now.checked_add(ttl))
        .flatten()
        .ok_or(UserError::Invalid)
}

fn checked_label(label: &str) -> Result<&str> {
    let label = label.trim();
    if label.is_empty()
        || label.len() > 96
        || label.chars().any(|c| {
            c.is_control()
                || matches!(c, '\u{061c}' | '\u{200e}'..='\u{200f}'
            | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
        })
    {
        return Err(UserError::Invalid);
    }
    Ok(label)
}

fn new_secret() -> Result<Zeroizing<String>> {
    random_secret()
        .map(Zeroizing::new)
        .map_err(|_| UserError::Random)
}

fn secret_hash(domain: &[u8], secret: &str) -> Result<[u8; 32]> {
    if secret.len() != 64
        || !secret
            .bytes()
            .all(|c| c.is_ascii_digit() || matches!(c, b'a'..=b'f'))
    {
        return Err(UserError::Denied);
    }
    let mut digest = Sha256::new();
    digest.update(b"runtap-hosted-v1");
    digest.update(domain);
    digest.update(secret);
    Ok(digest.finalize().into())
}

fn insert_user(db: &Connection, label: &str, operator: bool) -> Result<String> {
    let mut bytes = [0; 16];
    getrandom::fill(&mut bytes).map_err(|_| UserError::Random)?;
    let id = hex::encode(bytes);
    db.execute(
        "INSERT INTO hosted_users(id,label,operator) VALUES (?1,?2,?3)",
        params![id, label, operator],
    )?;
    Ok(id)
}

pub(super) fn admin_role(db: &Connection, subject: &str) -> rusqlite::Result<Option<UserRole>> {
    db.query_row(
        "SELECT operator FROM hosted_active_users WHERE id=?1 AND (operator=1 OR administrator=1)",
        [subject],
        |row| {
            Ok(if row.get(0)? {
                UserRole::Operator
            } else {
                UserRole::Admin
            })
        },
    )
    .optional()
}

fn require_operator(db: &Connection, principal: &Principal) -> Result<()> {
    (admin_role(db, principal.subject())?.is_some() && principal.session_current(db)?)
        .then_some(())
        .ok_or(UserError::Denied)
}

fn local_operator(db: &Connection) -> Result<User> {
    db.query_row(
        "SELECT id,label,operator,administrator FROM hosted_active_users WHERE id=?1 AND operator=1",
        [LOCAL_OPERATOR],
        User::from_row,
    )
    .optional()?
    .ok_or(UserError::Denied)
}

fn invalidate_sessions(db: &Connection, subject: &str) -> Result<()> {
    for sql in [
        "DELETE FROM hosted_sessions WHERE subject=?1",
        "DELETE FROM cli_sessions WHERE subject=?1",
        "DELETE FROM agent_grants WHERE subject=?1",
        "DELETE FROM deploy_tokens WHERE subject=?1",
    ] {
        db.execute(sql, [subject])?;
    }
    Ok(())
}

fn reset_sign_in(
    db: &Connection,
    subject: String,
    inviter: Option<&str>,
    now: i64,
) -> Result<Invite> {
    db.execute(
        "UPDATE hosted_users SET sign_in_hash=NULL WHERE id=?1",
        [&subject],
    )?;
    invalidate_sessions(db, &subject)?;
    issue_invite(db, subject, inviter, now)
}

fn require_current_invite(
    db: &Connection,
    subject: &str,
    expected: Option<&str>,
    now: i64,
) -> Result<()> {
    let current = db
        .query_row(
            "SELECT i.digest FROM hosted_users u
         LEFT JOIN hosted_invites i ON i.subject=u.id AND (i.expires_at>?2 OR ?3)
         WHERE u.id=?1 AND u.operator=0 AND u.revoked_at IS NULL
         AND NOT EXISTS(SELECT 1 FROM hosted_active_users WHERE id=?1)",
            params![subject, now, expected.is_some()],
            |row| row.get::<_, Option<Vec<u8>>>(0),
        )
        .optional()?;
    match current {
        None if expected.is_none() => Err(UserError::Denied),
        Some(digest) if digest.as_deref().map(invite_revision).as_deref() == expected => Ok(()),
        _ => Err(UserError::InviteChanged),
    }
}

fn invite_revision(digest: &[u8]) -> String {
    hex::encode(super::digest(digest))
}

fn issue_invite(
    db: &Connection,
    subject: String,
    inviter: Option<&str>,
    now: i64,
) -> Result<Invite> {
    let expires_at = expires(now, INVITE_SECONDS)?;
    let token = new_secret()?;
    let digest = secret_hash(b"invitation", token.as_str())?;
    db.execute("DELETE FROM hosted_invites WHERE expires_at<=?1", [now])?;
    db.execute(
        "INSERT INTO hosted_invites(subject,digest,expires_at,inviter) VALUES (?1,?2,?3,?4)
         ON CONFLICT(subject) DO UPDATE SET digest=excluded.digest,expires_at=excluded.expires_at,inviter=excluded.inviter",
        params![subject, digest, expires_at, inviter],
    )?;
    Ok(Invite {
        subject,
        token,
        expires_at,
        revision: invite_revision(&digest),
    })
}

#[cfg(test)]
pub(crate) fn fixture_principal(profile: &Path, subject: &str) -> Principal {
    Users::open(profile)
        .unwrap()
        .write(|tx| {
            tx.execute(
                "INSERT INTO hosted_users(id,label,operator,sign_in_hash) VALUES(?1,?1,0,?2)",
                params![subject, super::digest(subject.as_bytes())],
            )?;
            Ok(())
        })
        .unwrap();
    Principal::new(subject.into())
}

#[cfg(test)]
mod tests;
