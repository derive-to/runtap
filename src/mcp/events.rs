mod subscriptions;

use std::{
    path::Path,
    sync::{Arc, Mutex, MutexGuard},
    time::Duration,
};

use base64::{Engine as _, engine::general_purpose::STANDARD};
use futures::{StreamExt, stream};
use hmac::{Hmac, Mac};
use reqwest::{
    Method, StatusCode,
    header::{CONTENT_TYPE, HeaderMap, HeaderValue},
};
use rmcp::ErrorData;
use rusqlite::{Connection, OptionalExtension, params};
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::Sha256;
use tokio::{
    sync::{Notify, Semaphore},
    task::JoinHandle,
};
use url::Url;

use crate::{
    access::{AccountError, Accounts, AgentPermission, AuthorizedAgent, ToolAccess, random_secret},
    apps::{AppStore, StoreError, manifest},
    jobs::now_millis,
    net::{NetworkError, PublicHttp, Reply, check_destination},
};

const MAX_ACTIVE: i64 = 256;
const MAX_PER_SUBJECT: i64 = 16;
const TTL_MS: i64 = 24 * 60 * 60 * 1000;
const IDLE_MS: i64 = 5000;
const MAX_ATTEMPTS: i64 = 14;
pub(super) struct Subscriptions {
    db: Mutex<Connection>,
    apps: AppStore,
    accounts: Arc<Accounts>,
    http: PublicHttp,
    changed: Notify,
    verification: Semaphore,
}

struct Subscription {
    id: String,
    grant: String,
    subject: String,
    selection: String,
    callback: String,
    epoch: i64,
}

impl Subscription {
    fn read(row: &rusqlite::Row<'_>) -> rusqlite::Result<Self> {
        Ok(Self {
            id: row.get(0)?,
            grant: row.get(1)?,
            subject: row.get(2)?,
            selection: row.get(3)?,
            callback: row.get(4)?,
            epoch: row.get(5)?,
        })
    }
}

pub struct EventWorker(JoinHandle<()>);

impl EventWorker {
    pub(crate) async fn stop(mut self) {
        self.0.abort();
        let _ = (&mut self.0).await;
    }
}

impl Drop for EventWorker {
    fn drop(&mut self) {
        self.0.abort();
    }
}

impl Subscriptions {
    pub(super) fn open(
        profile: &Path,
        apps: AppStore,
        accounts: Arc<Accounts>,
        http: PublicHttp,
    ) -> rusqlite::Result<Self> {
        let db = Connection::open(profile.join("events.sqlite"))?;
        db.busy_timeout(Duration::from_secs(2))?;
        db.execute_batch(
            "PRAGMA journal_mode=WAL;
             PRAGMA synchronous=FULL;
             PRAGMA foreign_keys=ON;
             CREATE TABLE IF NOT EXISTS event_subscriptions (
                 id TEXT PRIMARY KEY NOT NULL, grant_id TEXT NOT NULL, subject TEXT NOT NULL,
                 selection TEXT NOT NULL, callback TEXT NOT NULL, expires_at INTEGER NOT NULL,
                 next_attempt INTEGER NOT NULL, epoch INTEGER NOT NULL, secret BLOB NOT NULL,
                 verified INTEGER NOT NULL, generation INTEGER NOT NULL DEFAULT 0,
                 UNIQUE(grant_id,selection,callback)
             ) STRICT;
             CREATE TABLE IF NOT EXISTS event_subscription_cursors (
                 subscription TEXT NOT NULL REFERENCES event_subscriptions(id) ON DELETE CASCADE,
                 app TEXT NOT NULL, position INTEGER NOT NULL, attempts INTEGER NOT NULL DEFAULT 0,
                 retry_event TEXT, retry_at INTEGER NOT NULL DEFAULT 0, PRIMARY KEY(subscription,app)
             ) WITHOUT ROWID;
             CREATE INDEX IF NOT EXISTS event_delivery ON event_subscriptions(next_attempt,id);",
        )?;
        Ok(Self {
            db: Mutex::new(db),
            apps,
            accounts,
            http,
            changed: Notify::new(),
            verification: Semaphore::new(4),
        })
    }

    pub(super) fn start(self: &Arc<Self>) -> EventWorker {
        let subscriptions = self.clone();
        let task = tokio::spawn(async move {
            loop {
                let signal = subscriptions.changed.notified();
                let due = subscriptions.pending();
                match due {
                    Ok(items) if !items.is_empty() => {
                        let failed = stream::iter(items)
                            .map(|entry| subscriptions.deliver(entry))
                            .buffer_unordered(4)
                            .fold(
                                false,
                                |failed, result| async move { failed || result.is_err() },
                            )
                            .await;
                        if failed {
                            tokio::time::sleep(Duration::from_secs(1)).await;
                        }
                        continue;
                    }
                    Ok(_) => match subscriptions.next_check() {
                        Ok(None) => signal.await,
                        Ok(Some(at)) => {
                            let delay = at.saturating_sub(now_millis()).max(1) as u64;
                            tokio::select! {
                                _ = signal => {}
                                _ = tokio::time::sleep(Duration::from_millis(delay)) => {}
                            }
                        }
                        Err(_) => tokio::time::sleep(Duration::from_secs(1)).await,
                    },
                    Err(_) => tokio::time::sleep(Duration::from_secs(1)).await,
                }
            }
        });
        EventWorker(task)
    }

    fn db(&self) -> Result<MutexGuard<'_, Connection>, ErrorData> {
        self.db.lock().map_err(|_| unavailable())
    }

    fn active_manifest(&self, app: &str) -> Result<(String, Value), ErrorData> {
        self.apps
            .active_manifest(app)
            .map_err(|error| match error {
                StoreError::NotFound(_) => subscriptions::not_found(),
                _ => unavailable(),
            })?
            .ok_or_else(subscriptions::not_found)
    }

    fn delete(&self, id: &str) -> Result<(), ErrorData> {
        self.db()?
            .execute("DELETE FROM event_subscriptions WHERE id=?1", [id])
            .map_err(|_| unavailable())?;
        Ok(())
    }

    fn pending(&self) -> Result<Vec<Subscription>, ErrorData> {
        let db = self.db()?;
        let now = now_millis();
        remove_expired(&db, now)?;
        let mut stmt = db
            .prepare(
                "SELECT id,grant_id,subject,selection,callback,epoch FROM event_subscriptions
            WHERE next_attempt<=?1 ORDER BY next_attempt,id LIMIT 16",
            )
            .map_err(|_| unavailable())?;
        stmt.query_map([now], Subscription::read)
            .and_then(Iterator::collect)
            .map_err(|_| unavailable())
    }

    fn next_check(&self) -> Result<Option<i64>, ErrorData> {
        self.db()?
            .query_row(
                "SELECT min(min(next_attempt,expires_at)) FROM event_subscriptions",
                [],
                |row| row.get(0),
            )
            .map_err(|_| unavailable())
    }

    fn schedule(&self, id: &str, at: i64) -> Result<(), ErrorData> {
        self.db()?
            .execute(
                "UPDATE event_subscriptions SET next_attempt=?2 WHERE id=?1",
                params![id, at],
            )
            .map_err(|_| unavailable())?;
        Ok(())
    }
}

fn remove_expired(db: &Connection, now: i64) -> Result<(), ErrorData> {
    db.execute(
        "DELETE FROM event_subscriptions WHERE expires_at<=?1",
        [now],
    )
    .map_err(|_| unavailable())?;
    Ok(())
}

fn attempt_number(prior_attempts: i64, prior_event: Option<&str>, event: &str) -> i64 {
    1 + if prior_event == Some(event) {
        prior_attempts
    } else {
        0
    }
}

fn retry_delay(attempts: i64) -> i64 {
    2500 * (1 << attempts)
}

struct SignedRequest {
    callback: Url,
    headers: HeaderMap,
    body: Vec<u8>,
}

enum DeliveryOutcome {
    Complete,
    Retry,
}

impl SignedRequest {
    async fn send_challenge(self, http: &PublicHttp) -> Result<Reply, NetworkError> {
        http.request(
            &self.callback,
            self.callback.clone(),
            Method::POST,
            self.headers,
            self.body,
            2048,
        )
        .await
    }

    async fn send_event(self, http: &PublicHttp, attempts: i64) -> DeliveryOutcome {
        match http
            .post_status(self.callback, self.headers, self.body)
            .await
        {
            Ok(status)
                if status.is_success()
                    || matches!(status, StatusCode::GONE | StatusCode::PAYLOAD_TOO_LARGE) =>
            {
                DeliveryOutcome::Complete
            }
            _ if attempts >= MAX_ATTEMPTS => DeliveryOutcome::Complete,
            _ => DeliveryOutcome::Retry,
        }
    }
}

fn standard_request(
    callback: Url,
    subscription: &str,
    message_id: &str,
    body: Value,
    keys: &[&[u8]],
) -> Result<SignedRequest, ErrorData> {
    let body = serde_json::to_vec(&body).map_err(|_| unavailable())?;
    let timestamp = (now_millis() / 1000).to_string();
    let prefix = format!("{message_id}.{timestamp}.");
    let signatures = keys
        .iter()
        .map(|key| {
            let mut mac = Hmac::<Sha256>::new_from_slice(key).map_err(|_| unavailable())?;
            mac.update(prefix.as_bytes());
            mac.update(&body);
            Ok(format!(
                "v1,{}",
                STANDARD.encode(mac.finalize().into_bytes())
            ))
        })
        .collect::<Result<Vec<_>, ErrorData>>()?
        .join(" ");
    let mut headers = HeaderMap::new();
    headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
    for (name, value) in [
        ("webhook-id", message_id),
        ("webhook-timestamp", &timestamp),
        ("webhook-signature", &signatures),
        ("x-mcp-subscription-id", subscription),
    ] {
        headers.insert(
            name,
            HeaderValue::from_str(value).map_err(|_| unavailable())?,
        );
    }
    Ok(SignedRequest {
        callback,
        headers,
        body,
    })
}

fn callback_url(value: &str) -> Result<Url, ErrorData> {
    let invalid = || {
        ErrorData::invalid_params(
            "Use a public HTTPS callback URL without credentials or a fragment.",
            None,
        )
    };
    if value.len() > 1024 {
        return Err(invalid());
    }
    let url = Url::parse(value).map_err(|_| invalid())?;
    check_destination(&url, &url).map_err(|_| invalid())?;
    Ok(url)
}

fn unavailable() -> ErrorData {
    ErrorData::internal_error("Event subscriptions are unavailable.", None)
}

#[cfg(test)]
mod tests;
