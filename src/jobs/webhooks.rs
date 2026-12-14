use rusqlite::{OptionalExtension, Row, TransactionBehavior, params};
use serde::Serialize;
use serde_json::Value;
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;
use zeroize::Zeroizing;

use super::{
    Effect, JobError, JobStore, JobSummary, Result, SUMMARY_FIELDS, Schedule, insert_job,
    lower_hex, payload, random_id, valid_identifier, validate_target,
};

pub(super) const SCHEMA: &str = "
    CREATE TABLE IF NOT EXISTS webhooks (
        id TEXT PRIMARY KEY NOT NULL,
        app_id TEXT NOT NULL,
        version TEXT NOT NULL,
        tool TEXT NOT NULL,
        effect TEXT NOT NULL CHECK(effect IN ('local','external')),
        key_hash BLOB NOT NULL CHECK(length(key_hash)=32),
        created_at INTEGER NOT NULL,
        revoked_at INTEGER
    ) STRICT;
    CREATE INDEX IF NOT EXISTS webhooks_by_app ON webhooks(app_id,created_at,id);
    CREATE TABLE IF NOT EXISTS webhook_deliveries (
        webhook TEXT NOT NULL REFERENCES webhooks(id),
        delivery TEXT NOT NULL,
        job TEXT NOT NULL UNIQUE REFERENCES scheduled_jobs(id),
        PRIMARY KEY (webhook,delivery)
    ) STRICT;
";

const WEBHOOK_FIELDS: &str = "id,app_id,version,tool,effect,created_at,revoked_at";

pub struct WebhookRequest {
    pub app_id: String,
    pub version: String,
    pub tool: String,
    pub effect: Effect,
}

#[derive(Debug, Serialize)]
pub struct Webhook {
    pub id: String,
    pub app_id: String,
    pub version: String,
    pub tool: String,
    pub effect: Effect,
    pub created_at: i64,
    pub revoked_at: Option<i64>,
}

impl Webhook {
    fn from_row(row: &Row<'_>) -> rusqlite::Result<Self> {
        Ok(Self {
            id: row.get(0)?,
            app_id: row.get(1)?,
            version: row.get(2)?,
            tool: row.get(3)?,
            effect: Effect::from_row(row, 4)?,
            created_at: row.get(5)?,
            revoked_at: row.get(6)?,
        })
    }
}

pub struct IssuedWebhook {
    pub webhook: Webhook,
    pub key: Zeroizing<String>,
}

#[derive(Debug, Serialize)]
pub struct WebhookDelivery {
    pub job: JobSummary,
    pub replayed: bool,
}

pub struct WebhookTarget<'a> {
    pub active_version: Option<&'a str>,
    pub approval_required: bool,
}

impl JobStore {
    pub(crate) fn authenticate_webhook(&self, id: &str, key: &str) -> Result<Webhook> {
        authenticate(&self.connect(false)?, id, key)
    }

    pub fn create_webhook(&self, request: WebhookRequest, now: i64) -> Result<IssuedWebhook> {
        validate_target(&request.app_id, &request.version, &request.tool)?;
        if now < 0 {
            return Err(JobError::Invalid("timestamp"));
        }
        let id = random_id::<16>()?;
        let key = Zeroizing::new(random_id::<32>()?);
        self.write(|tx| {
            let webhook = tx.query_row(
                &format!(
                    "INSERT INTO webhooks (id,app_id,version,tool,effect,key_hash,created_at)
                 VALUES (?1,?2,?3,?4,?5,?6,?7) RETURNING {WEBHOOK_FIELDS}"
                ),
                params![
                    id,
                    request.app_id,
                    request.version,
                    request.tool,
                    request.effect.database(),
                    hash_key(&id, &key).as_slice(),
                    now,
                ],
                Webhook::from_row,
            )?;
            Ok(IssuedWebhook { webhook, key })
        })
    }

    pub fn list_webhooks(&self, app: &str, limit: u32) -> Result<Vec<Webhook>> {
        let db = self.connect(false)?;
        let mut statement = db.prepare(&format!(
            "SELECT {WEBHOOK_FIELDS} FROM webhooks WHERE app_id=?1 AND revoked_at IS NULL
             ORDER BY created_at DESC,id LIMIT ?2"
        ))?;
        Ok(statement
            .query_map(params![app, limit.min(100)], Webhook::from_row)?
            .collect::<rusqlite::Result<_>>()?)
    }

    pub fn revoke_webhook(&self, app: &str, id: &str, now: i64) -> Result<()> {
        self.transition(
            "UPDATE webhooks SET revoked_at=coalesce(revoked_at,?3) WHERE id=?1 AND app_id=?2",
            params![id, app, now],
        )
    }

    pub fn deliver_webhook(
        &self,
        id: &str,
        key: &str,
        delivery: &str,
        input: Value,
        now: i64,
        target: WebhookTarget<'_>,
    ) -> Result<WebhookDelivery> {
        let mut db = self.connect(false)?;
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let webhook = authenticate(&tx, id, key)?;
        if !valid_identifier(delivery, 128, |byte| {
            byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.')
        }) {
            return Err(JobError::Invalid("webhook delivery ID"));
        }
        let prior: Option<(JobSummary, String)> = tx
            .query_row(
                &format!(
                    "SELECT {SUMMARY_FIELDS},input FROM scheduled_jobs
                 JOIN webhook_deliveries ON webhook_deliveries.job=scheduled_jobs.id
                 WHERE webhook_deliveries.webhook=?1 AND webhook_deliveries.delivery=?2"
                ),
                params![id, delivery],
                |row| Ok((JobSummary::from_row(row)?, row.get("input")?)),
            )
            .optional()?;
        if let Some((job, first_input)) = prior {
            if first_input != payload(&input)? {
                return Err(JobError::Conflict);
            }
            return Ok(WebhookDelivery {
                job,
                replayed: true,
            });
        }
        if target.active_version != Some(webhook.version.as_str()) {
            return Err(JobError::Conflict);
        }
        let job = insert_job(
            &tx,
            &Schedule {
                app_id: webhook.app_id,
                version: webhook.version,
                tool: webhook.tool,
                effect: webhook.effect,
                due_at: now,
                input,
            },
            now,
            target.approval_required,
            super::Origin::Direct(&super::RunIdentity::App, None),
            None,
        )?;
        tx.execute(
            "INSERT INTO webhook_deliveries (webhook,delivery,job) VALUES (?1,?2,?3)",
            params![id, delivery, job.id],
        )?;
        tx.commit()?;
        self.notify();
        Ok(WebhookDelivery {
            job,
            replayed: false,
        })
    }
}

fn authenticate(db: &rusqlite::Connection, id: &str, key: &str) -> Result<Webhook> {
    if id.len() != 32 || key.len() != 64 || !lower_hex(id) || !lower_hex(key) {
        return Err(JobError::Unauthorized);
    }
    let (webhook, expected): (Webhook, Vec<u8>) = db
        .query_row(
            &format!("SELECT {WEBHOOK_FIELDS},key_hash FROM webhooks WHERE id=?1"),
            [id],
            |row| Ok((Webhook::from_row(row)?, row.get(7)?)),
        )
        .optional()?
        .ok_or(JobError::Unauthorized)?;
    if !bool::from(expected.as_slice().ct_eq(&hash_key(id, key))) || webhook.revoked_at.is_some() {
        return Err(JobError::Unauthorized);
    }
    Ok(webhook)
}

fn hash_key(id: &str, key: &str) -> [u8; 32] {
    let mut digest = Sha256::new();
    digest.update(b"runtap-webhook-key-v1");
    digest.update(id.as_bytes());
    digest.update(key.as_bytes());
    digest.finalize().into()
}
