use std::time::Duration;

use hmac::{Hmac, Mac};
use rusqlite::{OptionalExtension, TransactionBehavior, params};
use sha2::Sha256;
use subtle::ConstantTimeEq;
use zeroize::Zeroizing;

use super::{
    AccountError, Accounts, GrantScope, IssuedGrant, Principal, Result, Transport, digest, now,
    random_secret, require_current_principal, write_agent_grant,
};
use crate::access::oauth::Policy;
#[cfg(test)]
use crate::access::oauth::scope::Scope;

const ACCESS_TTL_MS: i64 = 60 * 60 * 1000;
pub(crate) const CONNECTION_TTL_MS: i64 = 30 * 24 * ACCESS_TTL_MS;
const MAX_ROTATIONS: u32 = 16_384;
const RETRY_WINDOW_MS: i64 = 10_000;

pub(crate) struct OAuthTokens {
    pub access: IssuedGrant,
    pub refresh: Zeroizing<String>,
    pub expires_in: u64,
}

pub(crate) enum RefreshOutcome {
    Issued(OAuthTokens),
    Retry,
}

struct RefreshGrant {
    id: String,
    subject: String,
    expires_at: i64,
    rotations: u32,
    hash: Vec<u8>,
    previous: bool,
    access_expiry: i64,
    consumed_at: Option<i64>,
}

pub(super) const SCHEMA: &str = "CREATE TABLE IF NOT EXISTS oauth_registrations (
                id TEXT PRIMARY KEY NOT NULL, name TEXT NOT NULL, redirects TEXT NOT NULL,
                pending_at INTEGER DEFAULT (unixepoch())
             );
             CREATE INDEX IF NOT EXISTS oauth_registration_queue ON oauth_registrations(pending_at) WHERE pending_at IS NOT NULL;
             CREATE TABLE IF NOT EXISTS oauth_clients (
                id TEXT PRIMARY KEY NOT NULL, owner TEXT NOT NULL, name TEXT NOT NULL,
                redirect_uri TEXT NOT NULL, tools TEXT NOT NULL,
                schedule INTEGER NOT NULL CHECK(schedule IN (0,1)),
                read INTEGER NOT NULL CHECK(read IN (0,1)),
                subscribe INTEGER NOT NULL CHECK(subscribe IN (0,1)),
                selection TEXT CHECK(selection IS NULL OR (subscribe=1 AND json_type(selection)='array')),
                workspace INTEGER NOT NULL CHECK(workspace IN (0,1)),
                registration TEXT CHECK(registration IS NULL OR workspace=1),
                epoch INTEGER NOT NULL DEFAULT 0,
                CHECK(workspace=0 OR (tools='[]' AND schedule=0 AND read=0 AND subscribe=0))
             ) WITHOUT ROWID;
             CREATE TABLE IF NOT EXISTS oauth_grant_sessions (
                grant_id TEXT PRIMARY KEY NOT NULL REFERENCES agent_grants(id) ON DELETE CASCADE,
                client_id TEXT NOT NULL REFERENCES oauth_clients(id), access_expires_at INTEGER NOT NULL,
                access_hash BLOB UNIQUE NOT NULL, refresh_hash BLOB UNIQUE NOT NULL,
                rotations INTEGER NOT NULL DEFAULT 0, previous_refresh_hash BLOB
             ) WITHOUT ROWID;
             CREATE TRIGGER IF NOT EXISTS remove_automatic_client AFTER DELETE ON oauth_grant_sessions
                BEGIN DELETE FROM oauth_clients WHERE id=OLD.client_id AND registration IS NOT NULL; END;
             CREATE INDEX IF NOT EXISTS oauth_sessions_by_client ON oauth_grant_sessions(client_id);
             CREATE TABLE IF NOT EXISTS oauth_refresh_history (
                token_hash BLOB PRIMARY KEY NOT NULL, consumed_at INTEGER NOT NULL,
                grant_id TEXT NOT NULL REFERENCES oauth_grant_sessions(grant_id) ON DELETE CASCADE
             ) WITHOUT ROWID;
             CREATE INDEX IF NOT EXISTS oauth_refresh_by_grant ON oauth_refresh_history(grant_id);";

impl Accounts {
    pub(crate) fn issue_desktop(&self, caller: &Principal) -> Result<IssuedGrant> {
        Ok(self
            .issue_oauth_grant(caller, &Policy::Desktop, crate::mcp::STDIO_AUDIENCE, &[])?
            .access)
    }

    #[cfg(test)]
    pub(crate) fn issue_oauth_fixture_grant(
        &self,
        caller: &Principal,
        client: &str,
        audience: &str,
        connector_revisions: &[(String, i64)],
    ) -> Result<OAuthTokens> {
        let snapshot = self
            .oauth_account_settings(caller, client)?
            .consent_snapshot()?;
        let scope_snapshot = {
            let db = self.db()?;
            Scope::read(&db, caller, client)?.fingerprint()?
        };
        self.issue_oauth_grant(
            caller,
            &Policy::Saved {
                id: client.to_owned(),
                accounts: snapshot,
                scope: scope_snapshot,
            },
            audience,
            connector_revisions,
        )
    }

    pub(in crate::access) fn issue_oauth_grant(
        &self,
        caller: &Principal,
        policy: &Policy,
        audience: &str,
        connector_revisions: &[(String, i64)],
    ) -> Result<OAuthTokens> {
        self.write(|tx| {
            let scope = policy.reviewed_scope(tx, caller)?;
            let (transport, lifetime) = match policy {
                Policy::Desktop => (Transport::Stdio, CONNECTION_TTL_MS),
                _ => (Transport::Http, ACCESS_TTL_MS),
            };
            let now = now();
            tx.execute("DELETE FROM agent_grants WHERE expires_at<=?1", [now])?;
            let access = write_agent_grant(
                tx,
                caller,
                audience,
                transport,
                (!scope.workspace).then_some(GrantScope {
                    tools: &scope.tools,
                    app_tools: &scope.app_tools,
                    permissions: scope.permissions(),
                    connector_revisions,
                }),
                now + CONNECTION_TTL_MS,
            )?;
            let access = IssuedGrant {
                id: access.id,
                token: token()?,
            };
            let client = policy.bind(tx, caller, &access.id)?;
            let refresh = token()?;
            tx.execute(
                "INSERT INTO oauth_grant_sessions(grant_id,client_id,access_expires_at,access_hash,refresh_hash)
             VALUES (?1,?2,?3,?4,?5)",
                params![
                    access.id,
                    client,
                    now + lifetime,
                    digest(access.token.as_bytes()),
                    digest(refresh.as_bytes())
                ],
            )?;
            Ok(OAuthTokens {
                access,
                refresh,
                expires_in: seconds(lifetime),
            })
        })
    }

    pub(crate) fn rotate_oauth_grant(
        &self,
        client: &str,
        audience: &str,
        refresh: &str,
    ) -> Result<RefreshOutcome> {
        let hash = digest(refresh.as_bytes());
        let mut db = self.db()?;
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let now = now();
        let found = tx
            .query_row(
                "SELECT g.id,g.subject,g.expires_at,s.rotations,s.refresh_hash,
                    coalesce(s.previous_refresh_hash=?1,0),s.access_expires_at,
                    (SELECT consumed_at FROM oauth_refresh_history WHERE token_hash=?1)
             FROM oauth_grant_sessions s
             JOIN agent_grants g ON g.id=s.grant_id
             JOIN oauth_clients c ON c.id=s.client_id AND c.owner=g.subject
             WHERE s.grant_id IN (
                SELECT grant_id FROM oauth_grant_sessions WHERE refresh_hash=?1
                UNION ALL
                SELECT grant_id FROM oauth_refresh_history WHERE token_hash=?1
             ) AND coalesce(c.registration,c.id)=?2 AND g.audience=?3 AND g.expires_at>?4",
                params![hash, client, audience, now],
                |row| {
                    Ok(RefreshGrant {
                        id: row.get(0)?,
                        subject: row.get(1)?,
                        expires_at: row.get(2)?,
                        rotations: row.get(3)?,
                        hash: row.get(4)?,
                        previous: row.get(5)?,
                        access_expiry: row.get(6)?,
                        consumed_at: row.get(7)?,
                    })
                },
            )
            .optional()?
            .ok_or(AccountError::Forbidden)?;
        let active = crate::access::users::user_active(&tx, &found.subject)?;
        let current = bool::from(hash.ct_eq(&found.hash));
        let recent = found
            .consumed_at
            .is_some_and(|at| (at..at + RETRY_WINDOW_MS).contains(&now));
        if !active || (!current && !recent) {
            tx.execute("DELETE FROM agent_grants WHERE id=?1", [&found.id])?;
            tx.commit()?;
            return Err(AccountError::Forbidden);
        }
        if !current {
            if found.previous && found.access_expiry > now {
                let retry = rotated_tokens(
                    found.id,
                    refresh,
                    &self.oauth_retry_key,
                    found.access_expiry - now,
                )?;
                if bool::from(digest(retry.refresh.as_bytes()).ct_eq(&found.hash)) {
                    return Ok(RefreshOutcome::Issued(retry));
                }
            }
            return Ok(RefreshOutcome::Retry);
        }
        if found.rotations >= MAX_ROTATIONS {
            return Ok(RefreshOutcome::Retry);
        }
        let access_expiry = found.expires_at.min(now + ACCESS_TTL_MS);
        let tokens = rotated_tokens(
            found.id,
            refresh,
            &self.oauth_retry_key,
            access_expiry - now,
        )?;
        tx.execute(
            "UPDATE oauth_grant_sessions SET access_hash=?2,refresh_hash=?3,
                  access_expires_at=?4,rotations=rotations+1,previous_refresh_hash=?5
             WHERE grant_id=?1",
            params![
                tokens.access.id,
                digest(tokens.access.token.as_bytes()),
                digest(tokens.refresh.as_bytes()),
                access_expiry,
                hash
            ],
        )?;
        tx.execute(
            "INSERT INTO oauth_refresh_history(token_hash,grant_id,consumed_at) VALUES (?1,?2,?3)",
            params![hash, tokens.access.id, now],
        )?;
        tx.commit()?;
        Ok(RefreshOutcome::Issued(tokens))
    }

    pub(crate) fn revoke_oauth_client(&self, actor: &Principal, client: &str) -> Result<()> {
        self.write(|tx| {
            require_current_principal(tx, actor)?;
            tx.execute(
                "DELETE FROM agent_grants WHERE subject=?1 AND id IN
                (SELECT s.grant_id FROM oauth_grant_sessions s JOIN oauth_clients c ON s.client_id=c.id
                 WHERE c.id=?2 AND c.registration IS NULL)",
                params![actor.subject(), client],
            )?;
            let deleted = tx.execute(
                "DELETE FROM oauth_clients WHERE id=?1 AND owner=?2 AND registration IS NULL",
                params![client, actor.subject()],
            )?;
            if deleted == 0 {
                return Err(AccountError::Forbidden);
            }
            Ok(())
        })
    }
}

fn rotated_tokens(id: String, previous: &str, key: &[u8; 32], ttl_ms: i64) -> Result<OAuthTokens> {
    let derive = |kind| {
        let mut mac = Hmac::<Sha256>::new_from_slice(key).map_err(|_| AccountError::Store)?;
        mac.update(kind);
        mac.update(previous.as_bytes());
        Ok::<_, AccountError>(Zeroizing::new(hex::encode(mac.finalize().into_bytes())))
    };
    Ok(OAuthTokens {
        access: IssuedGrant {
            id,
            token: derive(b"access")?,
        },
        refresh: derive(b"refresh")?,
        expires_in: seconds(ttl_ms),
    })
}

fn token() -> Result<Zeroizing<String>> {
    random_secret()
        .map(Zeroizing::new)
        .map_err(|_| AccountError::Store)
}

fn seconds(ms: i64) -> u64 {
    Duration::from_millis(ms as u64).as_secs().max(1)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::access::{
        AgentPermission, AgentPermissions,
        oauth::{ClientRegistration, OAuth},
    };
    use std::sync::Arc;

    const AUDIENCE: &str = "https://runtap.example/mcp";

    #[test]
    fn refresh_after_access_expiration_survives_reopen_and_preserves_owned_resources() {
        let home = tempfile::tempdir().unwrap();
        let owner = crate::access::users::fixture_principal(home.path(), "local");
        let accounts = Arc::new(Accounts::open(home.path()).unwrap());
        let oauth = OAuth::new(accounts.clone());
        accounts.register_app("notes", &owner).unwrap();
        let client = oauth
            .register_client(
                &owner,
                ClientRegistration {
                    app_tools: Vec::new(),
                    name: "Fixture".to_owned(),
                    redirect_uri: "http://127.0.0.1:8080/callback".to_owned(),
                    tools: vec![crate::access::ToolAccess {
                        app: "notes".to_owned(),
                        tool: "view".to_owned(),
                    }],
                    permissions: AgentPermissions {
                        schedule: true,
                        ..AgentPermissions::default()
                    },
                },
            )
            .unwrap();
        let first = accounts
            .issue_oauth_fixture_grant(&owner, &client, AUDIENCE, &[])
            .unwrap();
        let metadata = serde_json::to_value(accounts.active_grants(&owner).unwrap()).unwrap();
        assert_eq!(metadata[0]["client"], "Fixture");
        assert_eq!(metadata[0]["client_id"], client);
        assert_eq!(metadata[0]["id"], first.access.id);
        accounts
            .db()
            .unwrap()
            .execute(
                "UPDATE oauth_grant_sessions SET access_expires_at=0 WHERE grant_id=?1",
                [&first.access.id],
            )
            .unwrap();
        assert!(
            accounts
                .authenticate_agent(first.access.token(), AUDIENCE, Transport::Http)
                .is_err()
        );
        assert!(
            accounts
                .resume_agent(&owner, &first.access.id, "notes", "view")
                .is_ok()
        );
        drop(oauth);
        drop(accounts);
        let accounts = Accounts::open(home.path()).unwrap();

        let RefreshOutcome::Issued(next) = accounts
            .rotate_oauth_grant(&client, AUDIENCE, &first.refresh)
            .unwrap()
        else {
            panic!("expected token rotation")
        };
        let RefreshOutcome::Issued(retry) = accounts
            .rotate_oauth_grant(&client, AUDIENCE, &first.refresh)
            .unwrap()
        else {
            panic!("expected retry in the same process")
        };
        assert!(retry.access.token() == next.access.token());
        assert!(retry.refresh == next.refresh);
        drop(accounts);
        let accounts = Accounts::open(home.path()).unwrap();
        assert!(matches!(
            accounts.rotate_oauth_grant(&client, AUDIENCE, &first.refresh),
            Ok(RefreshOutcome::Retry)
        ));
        let current = accounts
            .authenticate_agent(next.access.token(), AUDIENCE, Transport::Http)
            .unwrap();
        assert_eq!(current.grant_id(), first.access.id);
        assert!(
            accounts
                .require_agent_permission(&current, AgentPermission::Schedule)
                .is_ok()
        );
        accounts
            .db()
            .unwrap()
            .execute(
                "UPDATE agent_grants SET expires_at=0 WHERE id=?1",
                [&first.access.id],
            )
            .unwrap();
        assert!(
            accounts
                .rotate_oauth_grant(&client, AUDIENCE, &next.refresh)
                .is_err()
        );
        assert!(
            accounts
                .resume_agent(&owner, &first.access.id, "notes", "view")
                .is_err()
        );
    }
}
