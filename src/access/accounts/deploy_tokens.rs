use rusqlite::{OptionalExtension, params};
use serde::{Deserialize, Serialize};

use super::{
    AccountError, Accounts, Principal, Result, allowed, can_use, require_app_access,
    require_current_session,
};
use crate::access::{digest, random_secret};

pub(super) const SCHEMA: &str = "
    CREATE TABLE IF NOT EXISTS deploy_tokens (
        hash BLOB PRIMARY KEY NOT NULL CHECK(length(hash)=32),
        app TEXT NOT NULL REFERENCES apps(app) ON DELETE CASCADE,
        subject TEXT NOT NULL CHECK(subject <> ''),
        label TEXT NOT NULL CHECK(length(label) BETWEEN 1 AND 80),
        expires_at INTEGER NOT NULL,
        scope TEXT NOT NULL CHECK(scope IN ('stage','deploy'))
    ) STRICT, WITHOUT ROWID;
    CREATE INDEX IF NOT EXISTS deploy_tokens_owner ON deploy_tokens(app,subject,expires_at);
";

const TOKEN_PREFIX: &str = "rtd_";

#[derive(Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum DeployScope {
    Stage,
    Deploy,
}

impl DeployScope {
    fn name(self) -> &'static str {
        match self {
            Self::Stage => "stage",
            Self::Deploy => "deploy",
        }
    }
}

#[derive(Serialize)]
pub(crate) struct DeployTokenInfo {
    id: String,
    label: String,
    expires_at: i64,
    scope: DeployScope,
}

#[derive(Serialize)]
pub(crate) struct IssuedDeployToken {
    token: String,
    #[serde(flatten)]
    info: DeployTokenInfo,
}

#[derive(Clone)]
pub(crate) struct DeployToken([u8; 32]);

impl DeployToken {
    pub(crate) fn parse(value: &str) -> Option<Self> {
        let secret = value.strip_prefix(TOKEN_PREFIX)?;
        valid_hex(secret).then(|| Self(digest(value.as_bytes())))
    }
}

pub(crate) enum Publication<'a> {
    Stage(&'a DeployToken),
    Deploy(&'a DeployToken),
}

impl Accounts {
    pub(crate) fn with_app_editor<T>(
        &self,
        app: &str,
        actor: &Principal,
        publication: Option<Publication>,
        operation: impl FnOnce() -> T,
    ) -> Result<T> {
        let mut db = self.db()?;
        let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        if let Some(scope) = publication {
            let (token, stage_only) = match scope {
                Publication::Stage(t) => (t, true),
                Publication::Deploy(t) => (t, false),
            };
            let current =
                authorized_subject(&tx, app, &token.0, crate::jobs::now_millis(), stage_only)?;
            allowed(current.is_some_and(|user| user.subject() == actor.subject()))?;
        } else {
            require_app_access(&tx, app, actor, true)?;
        }
        Ok(operation())
    }

    pub(crate) fn issue_app_token(
        &self,
        app: &str,
        actor: &Principal,
        label: &str,
        days: u32,
        now: i64,
        scope: DeployScope,
    ) -> Result<IssuedDeployToken> {
        let label = label.trim();
        if label.is_empty()
            || label.chars().count() > 80
            || label.chars().any(char::is_control)
            || !(1..=90).contains(&days)
        {
            return Err(AccountError::Invalid);
        }
        let token = format!(
            "{TOKEN_PREFIX}{}",
            random_secret().map_err(|_| AccountError::Store)?
        );
        let hash = digest(token.as_bytes());
        let expires_at = now + i64::from(days) * 86_400_000;
        self.write(|tx| {
            require_app_access(tx, app, actor, true)?;
            tx.execute(
                "DELETE FROM deploy_tokens WHERE app=?1 AND subject=?2 AND expires_at<=?3",
                params![app, actor.subject(), now],
            )?;
            tx.execute(
                "INSERT INTO deploy_tokens (hash, app, subject, label, expires_at, scope) VALUES (?1,?2,?3,?4,?5,?6)",
                params![hash, app, actor.subject(), label, expires_at, scope.name()],
            )?;
            Ok(IssuedDeployToken {
                token,
                info: DeployTokenInfo {
                    id: hex::encode(hash),
                    label: label.to_owned(),
                    expires_at,
                    scope,
                },
            })
        })
    }

    pub(crate) fn deploy_tokens(
        &self,
        app: &str,
        actor: &Principal,
        now: i64,
    ) -> Result<Vec<DeployTokenInfo>> {
        let db = self.db()?;
        let tx = db.unchecked_transaction()?;
        require_app_access(&tx, app, actor, true)?;
        let mut select = tx.prepare(
            "SELECT lower(hex(hash)),label,expires_at,scope FROM deploy_tokens
             WHERE app=?1 AND subject=?2 AND expires_at>?3 ORDER BY expires_at DESC, hash",
        )?;
        Ok(select
            .query_map(params![app, actor.subject(), now], |row| {
                Ok(DeployTokenInfo {
                    id: row.get(0)?,
                    label: row.get(1)?,
                    expires_at: row.get(2)?,
                    scope: match row.get::<_, String>(3)?.as_str() {
                        "stage" => DeployScope::Stage,
                        "deploy" => DeployScope::Deploy,
                        _ => return Err(rusqlite::Error::InvalidQuery),
                    },
                })
            })?
            .collect::<rusqlite::Result<_>>()?)
    }

    pub(crate) fn revoke_deploy_token(&self, app: &str, actor: &Principal, id: &str) -> Result<()> {
        if !valid_hex(id) {
            return Err(AccountError::Forbidden);
        }
        let hash = hex::decode(id).map_err(|_| AccountError::Forbidden)?;
        self.write(|tx| {
            require_current_session(tx, actor)?;
            let deleted = tx.execute(
                "DELETE FROM deploy_tokens WHERE hash=?1 AND app=?2 AND subject=?3",
                params![hash, app, actor.subject()],
            )?;
            allowed(deleted == 1)?;
            Ok(())
        })
    }

    pub(crate) fn authorize_deploy_token(
        &self,
        app: &str,
        token: &DeployToken,
        now: i64,
    ) -> Result<Option<Principal>> {
        let db = self.db()?;
        let tx = db.unchecked_transaction()?;
        authorized_subject(&tx, app, &token.0, now, false)
    }

    pub(crate) fn authorize_upload(
        &self,
        app: &str,
        token: &DeployToken,
        now: i64,
    ) -> Result<Option<Principal>> {
        let db = self.db()?;
        let tx = db.unchecked_transaction()?;
        authorized_subject(&tx, app, &token.0, now, true)
    }
}

fn authorized_subject(
    db: &rusqlite::Connection,
    app: &str,
    hash: &[u8; 32],
    now: i64,
    upload_only: bool,
) -> Result<Option<Principal>> {
    let subject: Option<String> = db
        .query_row(
            "SELECT subject FROM deploy_tokens WHERE hash=?1 AND app=?2 AND expires_at>?3 AND (?4 OR scope='deploy')",
            params![hash, app, now, upload_only],
            |row| row.get(0),
        )
        .optional()?;
    let Some(subject) = subject else {
        return Ok(None);
    };
    Ok(can_use(db, app, &subject, true)?.then(|| Principal::new(subject)))
}

fn valid_hex(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::access::AppRole;

    #[test]
    fn deploy_tokens_check_scope_expiry_current_edit_access_and_revocation() {
        let home = tempfile::tempdir().unwrap();
        let db = Accounts::open(home.path()).unwrap();
        let owner = crate::access::users::fixture_principal(home.path(), "owner");
        let editor = crate::access::users::fixture_principal(home.path(), "editor");
        let other_editor = crate::access::users::fixture_principal(home.path(), "other-editor");
        db.register_app("first", &owner).unwrap();
        db.register_app("second", &owner).unwrap();
        db.set_role("first", &owner, &editor, Some(AppRole::Editor))
            .unwrap();
        db.set_role("second", &owner, &editor, Some(AppRole::Editor))
            .unwrap();
        db.set_role("first", &owner, &other_editor, Some(AppRole::Editor))
            .unwrap();

        let issued = db
            .issue_app_token("first", &editor, "release", 1, 1500, DeployScope::Deploy)
            .unwrap();
        let token = DeployToken::parse(&issued.token).unwrap();
        assert_eq!(
            db.deploy_tokens("first", &editor, 1500).unwrap()[0].label,
            "release"
        );
        assert!(
            db.deploy_tokens("first", &other_editor, 1500)
                .unwrap()
                .is_empty()
        );
        assert_eq!(
            db.authorize_deploy_token("first", &token, 1500)
                .unwrap()
                .unwrap()
                .subject(),
            "editor"
        );
        assert!(
            db.authorize_deploy_token("second", &token, 1500)
                .unwrap()
                .is_none()
        );
        assert!(
            db.authorize_deploy_token("first", &token, issued.info.expires_at)
                .unwrap()
                .is_none()
        );
        assert!(matches!(
            db.revoke_deploy_token("first", &other_editor, &issued.info.id),
            Err(AccountError::Forbidden)
        ));

        db.set_role("first", &owner, &editor, Some(AppRole::User))
            .unwrap();
        assert!(matches!(
            db.with_app_editor("first", &editor, None, || panic!(
                "editor action after demotion"
            )),
            Err(AccountError::Forbidden)
        ));
        assert!(
            db.authorize_deploy_token("first", &token, 1500)
                .unwrap()
                .is_none()
        );
        assert!(matches!(
            db.issue_app_token("first", &editor, "release", 1, 1500, DeployScope::Deploy),
            Err(AccountError::Forbidden)
        ));
        assert!(matches!(
            db.revoke_deploy_token("first", &editor, &issued.info.id),
            Err(AccountError::Forbidden)
        ));
        db.set_role("first", &owner, &editor, Some(AppRole::Editor))
            .unwrap();
        assert!(
            db.authorize_deploy_token("first", &token, 1500)
                .unwrap()
                .is_none()
        );
    }
    #[test]
    fn publication_rechecks_scope_and_revocation_after_build() {
        let home = tempfile::tempdir().unwrap();
        let db = Accounts::open(home.path()).unwrap();
        let owner = crate::access::users::fixture_principal(home.path(), "owner");
        db.register_app("first", &owner).unwrap();
        let now = crate::jobs::now_millis();
        let staging = db
            .issue_app_token("first", &owner, "stage", 1, now, DeployScope::Stage)
            .unwrap();
        let token = DeployToken::parse(&staging.token).unwrap();
        db.with_app_editor("first", &owner, Some(Publication::Stage(&token)), || ())
            .unwrap();
        assert!(matches!(
            db.with_app_editor(
                "first",
                &owner,
                Some(Publication::Deploy(&token)),
                || panic!("stage-only deploy")
            ),
            Err(AccountError::Forbidden)
        ));

        let issued = db
            .issue_app_token("first", &owner, "deploy", 1, now, DeployScope::Deploy)
            .unwrap();
        let token = DeployToken::parse(&issued.token).unwrap();
        let editor = db
            .authorize_deploy_token("first", &token, now)
            .unwrap()
            .unwrap();
        db.revoke_deploy_token("first", &owner, &issued.info.id)
            .unwrap();
        assert!(matches!(
            db.with_app_editor(
                "first",
                &editor,
                Some(Publication::Deploy(&token)),
                || panic!("revoked deploy")
            ),
            Err(AccountError::Forbidden)
        ));
    }

    #[test]
    fn resetting_hosted_sign_in_revokes_old_deploy_tokens_after_reenrollment() {
        let home = tempfile::tempdir().unwrap();
        let db = Accounts::open(home.path()).unwrap();
        let users = crate::access::users::Users::open(home.path()).unwrap();
        let now = crate::access::users::now_secs();
        let token_time = now * 1000;
        let sign_in = |invite: crate::access::users::Invite| {
            let enrollment = users.enroll(&invite.subject, &invite.token, now).unwrap();
            let session = users
                .sign_in(&invite.subject, &enrollment.sign_in_key, now)
                .unwrap();
            users.browser_principal(&session.token, now).unwrap()
        };
        let owner = sign_in(users.provision_operator("Operator", now).unwrap());
        db.register_app("first", &owner).unwrap();
        let issued = db
            .issue_app_token(
                "first",
                &owner,
                "release",
                1,
                token_time,
                DeployScope::Deploy,
            )
            .unwrap();
        let token = DeployToken::parse(&issued.token).unwrap();
        assert!(
            db.authorize_deploy_token("first", &token, token_time)
                .unwrap()
                .is_some()
        );

        let reenrolled = sign_in(users.reset_operator_sign_in(now).unwrap());
        assert_eq!(reenrolled.subject(), owner.subject());
        assert!(
            db.authorize_deploy_token("first", &token, token_time + 1)
                .unwrap()
                .is_none()
        );
        assert!(
            db.deploy_tokens("first", &reenrolled, token_time + 1)
                .unwrap()
                .is_empty()
        );
    }
}
