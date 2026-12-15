use rusqlite::{Connection, OptionalExtension, params};
use serde::Serialize;
use sha2::{Digest, Sha256};
use zeroize::Zeroizing;

use super::{
    Principal, Result, SESSION_SECONDS, UserError, Users, checked_label, new_secret, now_secs,
    require_operator, secret_hash,
};

pub(in crate::access) const SCHEMA: &str = "CREATE VIEW IF NOT EXISTS hosted_active_users AS
            SELECT u.id,u.label,u.operator,u.administrator FROM hosted_users u
            WHERE u.revoked_at IS NULL AND (
                (u.operator=1 AND u.id='local-operator') OR u.sign_in_hash IS NOT NULL OR EXISTS (
                    SELECT 1 FROM hosted_oidc_identities i WHERE i.user=u.id
                )
            );
         CREATE VIEW IF NOT EXISTS member_directory AS
            SELECT u.id,
                CASE WHEN count(*) OVER (PARTITION BY u.label)>1 OR u.label GLOB '* · ????????'
                     THEN u.label || ' · ' || substr(u.id,1,8) ELSE u.label END AS label,
                u.operator,u.administrator,a.id IS NOT NULL AS active,u.revoked_at IS NOT NULL AS revoked
            FROM hosted_users u LEFT JOIN hosted_active_users a ON a.id=u.id;
         CREATE VIEW IF NOT EXISTS eligible_invites AS
            SELECT i.subject,i.expires_at FROM hosted_invites i
            JOIN hosted_users u ON u.id=i.subject
            LEFT JOIN hosted_active_users issuer ON issuer.id=i.inviter
            WHERE u.revoked_at IS NULL AND u.sign_in_hash IS NULL
              AND ((i.inviter IS NULL AND u.operator=1) OR issuer.operator=1 OR issuer.administrator=1);
         CREATE TABLE IF NOT EXISTS instance_identity (
            id INTEGER PRIMARY KEY CHECK(id=1), name TEXT NOT NULL,
            icon BLOB, icon_version INTEGER NOT NULL DEFAULT 0
         ) STRICT;
         INSERT INTO instance_identity(id,name) VALUES(1,'Runtap')
            ON CONFLICT(id) DO NOTHING;";

pub(super) fn retire_shared_clients(db: &Connection, subject: &str) -> Result<()> {
    db.execute(
        "DELETE FROM provider_oauth_client_groups WHERE access IN (
            SELECT a.id FROM provider_oauth_client_access a JOIN provider_oauth_clients c ON a.client=c.id WHERE c.owner=?1
        )",
        [subject],
    )?;
    db.execute(
        "UPDATE provider_oauth_clients SET revision=CASE WHEN revision<9223372036854775807 THEN revision+1 ELSE revision END
         WHERE owner=?1 AND id IN (SELECT client FROM provider_oauth_client_access WHERE audience<>'private')",
        [subject],
    )?;
    db.execute(
        "UPDATE provider_oauth_client_access SET audience='private'
         WHERE client IN (SELECT id FROM provider_oauth_clients WHERE owner=?1) AND audience<>'private'",
        [subject],
    )?;
    Ok(())
}

#[derive(Serialize)]
pub(in crate::access) struct BrowserSession {
    id: String,
    device: String,
    current: bool,
    signed_in_at: i64,
    expires_at: i64,
}

#[derive(Serialize)]
pub(in crate::access) struct PersonalProfile {
    label: String,
    can_rotate_key: bool,
    sessions: Vec<BrowserSession>,
}

#[derive(Serialize)]
pub(crate) struct WorkspaceIdentity {
    pub name: String,
    pub icon_version: Option<i64>,
}

impl Users {
    pub(in crate::access) fn profile(&self, actor: &Principal) -> Result<PersonalProfile> {
        let db = self.connect(false)?;
        let tx = db.unchecked_transaction()?;
        let current = browser(&tx, actor)?;
        let (label, can_rotate_key) = tx.query_row(
            "SELECT label,sign_in_hash IS NOT NULL FROM hosted_users WHERE id=?1",
            [actor.subject()],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )?;
        let mut query = tx.prepare(
            "SELECT digest,device,expires_at FROM hosted_sessions
             WHERE subject=?1 AND expires_at>?2 ORDER BY expires_at DESC,digest",
        )?;
        let sessions = query
            .query_map(params![actor.subject(), now_secs()], |row| {
                let digest: Vec<u8> = row.get(0)?;
                let device: String = row.get(1)?;
                let expires_at: i64 = row.get(2)?;
                Ok(BrowserSession {
                    id: session_id(&digest),
                    device: if device.is_empty() {
                        "Browser or API client".into()
                    } else {
                        device
                    },
                    current: digest == current,
                    signed_in_at: expires_at - SESSION_SECONDS,
                    expires_at,
                })
            })?
            .collect::<rusqlite::Result<_>>()?;
        Ok(PersonalProfile {
            label,
            can_rotate_key,
            sessions,
        })
    }

    pub(in crate::access) fn rename_profile(&self, actor: &Principal, label: &str) -> Result<()> {
        let label = checked_label(label)?;
        self.write(|tx| {
            browser(tx, actor)?;
            tx.execute(
                "UPDATE hosted_users SET label=?2 WHERE id=?1",
                params![actor.subject(), label],
            )?;
            Ok(())
        })
    }

    pub(in crate::access) fn revoke_session(&self, actor: &Principal, id: &str) -> Result<()> {
        self.write(|tx| {
            let current = browser(tx, actor)?;
            let selected = {
                let mut query = tx.prepare(
                    "SELECT digest FROM hosted_sessions WHERE subject=?1 AND expires_at>?2",
                )?;
                let mut rows = query.query(params![actor.subject(), now_secs()])?;
                let mut found = None;
                while let Some(row) = rows.next()? {
                    let digest: Vec<u8> = row.get(0)?;
                    if session_id(&digest) == id {
                        found = Some(digest);
                        break;
                    }
                }
                found
                    .filter(|digest| digest != current)
                    .ok_or(UserError::Denied)?
            };
            tx.execute(
                "DELETE FROM hosted_sessions WHERE subject=?1 AND digest=?2",
                params![actor.subject(), selected],
            )?;
            Ok(())
        })
    }

    pub(in crate::access) fn rotate_key(
        &self,
        actor: &Principal,
        old: &str,
    ) -> Result<Zeroizing<String>> {
        let old = secret_hash(b"sign-in", old)?;
        self.write(|tx| {
            browser(tx, actor)?;
            let new_key = new_secret()?;
            let hash = secret_hash(b"sign-in", &new_key)?;
            let changed = tx.execute(
                "UPDATE hosted_users SET sign_in_hash=?3 WHERE id=?1 AND sign_in_hash=?2",
                params![actor.subject(), old, hash],
            )?;
            if changed != 1 {
                return Err(UserError::Denied);
            }
            Ok(new_key)
        })
    }

    pub(in crate::access) fn revoke_other_sessions(&self, actor: &Principal) -> Result<()> {
        self.write(|tx| {
            let current = browser(tx, actor)?;
            tx.execute(
                "DELETE FROM hosted_sessions WHERE subject=?1 AND digest<>?2",
                params![actor.subject(), current],
            )?;
            Ok(())
        })
    }

    pub(in crate::access) fn change_role(
        &self,
        actor: &Principal,
        subject: &str,
        administrator: bool,
    ) -> Result<()> {
        if actor.subject() == subject {
            return Err(UserError::Denied);
        }
        self.write(|tx| {
            browser(tx, actor)?;
            require_operator(tx, actor)?;
            let updated = tx.execute(
                "UPDATE hosted_users SET administrator=?2 WHERE id=?1 AND operator=0
             AND id IN (SELECT id FROM hosted_active_users)",
                params![subject, administrator],
            )?;
            if updated != 1 {
                return Err(UserError::Denied);
            }
            if !administrator {
                tx.execute("DELETE FROM hosted_invites WHERE inviter=?1", [subject])?;
                retire_shared_clients(tx, subject)?;
            }
            Ok(())
        })
    }

    pub(crate) fn workspace_identity(&self) -> Result<WorkspaceIdentity> {
        self.connect(false)?.query_row(
            "SELECT name,CASE WHEN icon IS NOT NULL THEN icon_version END FROM instance_identity WHERE id=1",
            [],
            |row| Ok(WorkspaceIdentity { name: row.get(0)?, icon_version: row.get(1)? }),
        ).map_err(Into::into)
    }

    pub(in crate::access) fn rename_workspace(&self, actor: &Principal, name: &str) -> Result<()> {
        let name = if name.trim().is_empty() {
            "Runtap"
        } else {
            checked_label(name)?
        };
        self.write(|tx| {
            browser(tx, actor)?;
            require_operator(tx, actor)?;
            tx.execute("UPDATE instance_identity SET name=?1 WHERE id=1", [name])?;
            Ok(())
        })
    }

    pub(in crate::access) fn instance_icon(&self) -> Result<Option<Vec<u8>>> {
        Ok(self
            .connect(false)?
            .query_row("SELECT icon FROM instance_identity WHERE id=1", [], |row| {
                row.get(0)
            })
            .optional()?
            .flatten())
    }

    pub(in crate::access) fn set_instance_icon(
        &self,
        actor: &Principal,
        icon: Option<&[u8]>,
    ) -> Result<()> {
        if icon.is_some_and(|icon| !valid_icon(icon)) {
            return Err(UserError::Invalid);
        }
        self.write(|tx| {
            browser(tx, actor)?;
            require_operator(tx, actor)?;
            tx.execute(
                "UPDATE instance_identity SET icon=?1,icon_version=icon_version+1 WHERE id=1",
                [icon],
            )?;
            Ok(())
        })
    }
}

fn browser<'a>(db: &Connection, actor: &'a Principal) -> Result<&'a [u8; 32]> {
    actor.current_browser(db)?.ok_or(UserError::Denied)
}

pub(in crate::access) fn session_id(digest: &[u8]) -> String {
    let mut hash = Sha256::new();
    hash.update(b"runtap-session-id");
    hash.update(digest);
    hex::encode(hash.finalize())
}

pub(in crate::access) const MAX_ICON_BYTES: usize = 2 * 1024 * 1024;

fn valid_icon(bytes: &[u8]) -> bool {
    let Some(header) = bytes.get(..24) else {
        return false;
    };
    let header_valid = bytes.len() <= MAX_ICON_BYTES
        && header.starts_with(b"\x89PNG\r\n\x1a\n\0\0\0\x0dIHDR")
        && header[16..24].chunks_exact(4).all(|size| {
            size[..2] == [0, 0] && (1..=512).contains(&u16::from_be_bytes([size[2], size[3]]))
        });
    if !header_valid || bytes.len() < 33 {
        return false;
    }
    let mut image = false;
    let mut rest = &bytes[33..];
    while let Some(header) = rest.get(..8) {
        let length = u32::from_be_bytes([header[0], header[1], header[2], header[3]]) as usize;
        let Some(next) = length.checked_add(12).and_then(|end| rest.get(end..)) else {
            return false;
        };
        match &header[4..8] {
            b"IDAT" => image |= length > 0,
            b"IEND" => return image && length == 0 && next.is_empty(),
            _ => {}
        }
        rest = next;
    }
    false
}
