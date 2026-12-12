use std::collections::{BTreeMap, BTreeSet};

use crate::apps::events::{EventRecord, EventSource};
use rmcp::model::ErrorCode;
use serde::Serialize;
use subtle::ConstantTimeEq;
use zeroize::Zeroizing;

use super::*;

const SHARED: &str = "runtap.app_event";
const MAX_TTL: i64 = 7 * TTL_MS;
const ROTATION: i64 = 5 * 60 * 1000;

#[derive(Deserialize, Serialize)]
struct Selector {
    name: String,
    app: Option<String>,
    event: Option<String>,
    filters: BTreeMap<String, Value>,
}

impl Selector {
    fn parse(name: String, mut filters: BTreeMap<String, Value>) -> Result<Self, ErrorData> {
        let invalid = || {
            ErrorData::invalid_params(
                "Select an app and event before adding scalar filters.",
                None,
            )
        };
        let (app, event) = if name == SHARED {
            let mut field = |key| {
                filters
                    .remove(key)
                    .map(|value| {
                        value
                            .as_str()
                            .filter(|s| !s.is_empty())
                            .map(str::to_owned)
                            .ok_or_else(invalid)
                    })
                    .transpose()
            };
            (field("app")?, field("event")?)
        } else {
            let (app, event) = name
                .split_once('.')
                .filter(|(app, event)| !app.is_empty() && !event.is_empty())
                .ok_or_else(not_found)?;
            (Some(app.to_owned()), Some(event.to_owned()))
        };
        if (event.is_some() && app.is_none())
            || (!filters.is_empty() && event.is_none())
            || name.len() > 385
            || filters.len() > 16
            || filters
                .values()
                .any(|value| !(value.is_string() || value.is_boolean() || value.is_number()))
            || serde_json::to_vec(&filters).map_err(|_| invalid())?.len() > 4096
        {
            return Err(invalid());
        }
        for value in filters.values_mut() {
            if let Some(number) = value.as_f64() {
                *value = Value::from(if number == 0.0 { 0.0 } else { number });
            }
        }
        Ok(Self {
            name,
            app,
            event,
            filters,
        })
    }

    fn accepts(&self, values: &Value) -> bool {
        self.filters.iter().all(|(name, value)| {
            values.get(name).is_some_and(|actual| {
                actual == value
                    || (actual.is_number()
                        && value.is_number()
                        && actual.as_f64() == value.as_f64())
            })
        })
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Subscribe {
    name: String,
    #[serde(default)]
    arguments: BTreeMap<String, Value>,
    delivery: Delivery,
    #[serde(default = "default_ttl")]
    ttl_ms: Option<u64>,
    cursor: Option<Value>,
}

#[allow(clippy::unnecessary_wraps)]
fn default_ttl() -> Option<u64> {
    Some(TTL_MS as u64)
}

#[derive(Deserialize)]
struct Delivery {
    mode: String,
    url: String,
    secret: Option<String>,
}

#[derive(Deserialize, Serialize)]
struct Keys {
    current: Vec<u8>,
    previous: Option<KeyOverlap>,
}

#[derive(Deserialize, Serialize)]
struct KeyOverlap {
    key: Vec<u8>,
    until: i64,
}

impl Drop for Keys {
    fn drop(&mut self) {
        use zeroize::Zeroize;
        self.current.zeroize();
        if let Some(previous) = &mut self.previous {
            previous.key.zeroize();
        }
    }
}

impl Keys {
    fn active(&self, now: i64) -> Vec<&[u8]> {
        let mut keys = vec![self.current.as_slice()];
        if let Some(previous) = &self.previous
            && previous.until > now
        {
            keys.push(&previous.key);
        }
        keys
    }
}

#[derive(Default)]
struct Position {
    seq: i64,
    attempts: i64,
    retry_event: Option<String>,
    retry_at: i64,
}

struct Stored {
    id: String,
    cipher: Vec<u8>,
    verified: i64,
    generation: i64,
    epoch: i64,
}

impl Subscriptions {
    pub(in crate::mcp) async fn call(
        &self,
        actor: &AuthorizedAgent,
        method: &str,
        params: Option<Value>,
    ) -> Result<Value, ErrorData> {
        self.accounts
            .require_agent_permission(actor, AgentPermission::SubscribeEvents)
            .map_err(account_error)?;
        if method == "events/list" {
            return self.list(actor);
        }
        let Subscribe {
            name,
            arguments,
            delivery,
            ttl_ms,
            cursor,
        } = serde_json::from_value(params.unwrap_or(Value::Null)).map_err(|_| {
            ErrorData::invalid_params(
                "Provide the event selector, delivery mode and callback URL.",
                None,
            )
        })?;
        if delivery.mode != "webhook" || cursor.is_some() {
            return Err(unsupported(
                "Only webhook delivery without cursor replay is supported.",
            ));
        }
        let selector = Selector::parse(name, arguments)?;
        let selection = serde_json::to_string(&selector).map_err(|_| unavailable())?;
        let url = callback_url(&delivery.url)?;
        if method == "events/unsubscribe" {
            self.db()?.execute(
                "DELETE FROM event_subscriptions WHERE grant_id=?1 AND subject=?2 AND selection=?3 AND callback=?4",
                params![actor.grant_id(), actor.principal().subject(), selection, url.as_str()],
            ).map_err(|_| unavailable())?;
            return Ok(json!({"resultType":"complete"}));
        }
        let ttl = match ttl_ms {
            None => MAX_TTL,
            Some(0) => {
                return Err(ErrorData::invalid_params(
                    "ttlMs must be a positive integer or null.",
                    None,
                ));
            }
            Some(value) => value.clamp(60_000, MAX_TTL as u64) as i64,
        };
        let key = parse_secret(
            delivery
                .secret
                .map(Zeroizing::new)
                .as_deref()
                .map(String::as_str),
        )?;
        self.subscribe(actor, &selector, &selection, url, key, ttl)
            .await
    }

    fn list(&self, actor: &AuthorizedAgent) -> Result<Value, ErrorData> {
        let mut events = vec![json!({
            "name": SHARED, "title":"Runtap app events", "delivery":["webhook"],
            "description":"Receive signed events from all accessible apps, one app, or one filtered app event.",
            "inputSchema":{"type":"object", "properties":{"app":{"type":"string"},"event":{"type":"string"}}, "additionalProperties":{"type":["string","number","boolean"]}},
            "payloadSchema":{"type":"object", "properties":{"app":{"type":"string"},"event":{"type":"string"},"data":{}}, "required":["app","event","data"],"additionalProperties":false}
        })];
        for app in self.visible_apps(actor)? {
            let manifest = match self.active_manifest(&app) {
                Ok((_, manifest)) => manifest,
                Err(error) if error.code == ErrorCode(-32011) => continue,
                Err(error) => return Err(error),
            };
            for (event, declaration) in manifest["events"].as_object().into_iter().flatten() {
                let name = format!("{app}.{event}");
                if name == SHARED {
                    continue;
                }
                match self.accounts.require_agent_app_event(actor, &app, event) {
                    Ok(_) => {}
                    Err(AccountError::Forbidden) => continue,
                    Err(error) => return Err(account_error(error)),
                }
                events.push(json!({
                    "name":name, "delivery":["webhook"],
                    "inputSchema":{
                        "type":"object", "additionalProperties":false,
                        "properties":declaration["filters"].as_object().cloned().unwrap_or_default(),
                    },
                    "payloadSchema":declaration["payload"]
                }));
            }
        }
        Ok(json!({"resultType":"complete","events":events}))
    }

    async fn subscribe(
        &self,
        actor: &AuthorizedAgent,
        selector: &Selector,
        selection: &str,
        url: Url,
        key: Zeroizing<Vec<u8>>,
        ttl: i64,
    ) -> Result<Value, ErrorData> {
        let now = now_millis();
        let epoch = self
            .accounts
            .event_grant_epoch(actor)
            .map_err(account_error)?;
        let subject = actor.principal().subject();
        let existing = self
            .db()?
            .query_row(
                "SELECT id,secret,verified,generation,epoch FROM event_subscriptions
             WHERE grant_id=?1 AND subject=?2 AND selection=?3 AND callback=?4 AND expires_at>?5",
                params![actor.grant_id(), subject, selection, url.as_str(), now],
                |row| {
                    Ok(Stored {
                        id: row.get(0)?,
                        cipher: row.get(1)?,
                        verified: row.get(2)?,
                        generation: row.get(3)?,
                        epoch: row.get(4)?,
                    })
                },
            )
            .optional()
            .map_err(|_| unavailable())?;
        let (existing, obsolete) = match existing {
            Some(prior) if prior.epoch != epoch => (None, Some(prior.id)),
            existing => (existing, None),
        };
        let scoped = self.validate_selector(actor, selector, existing.is_some())?;
        if existing.is_none()
            && !self
                .db()?
                .query_row(
                    "SELECT count(*)<?4 AND count(*) FILTER (WHERE subject=?1)<?5
                   FROM event_subscriptions WHERE expires_at>?2 AND id IS NOT ?3",
                    params![
                        subject,
                        now,
                        obsolete.as_deref(),
                        MAX_ACTIVE,
                        MAX_PER_SUBJECT
                    ],
                    |row| row.get::<_, bool>(0),
                )
                .map_err(|_| unavailable())?
        {
            return Err(ErrorData::invalid_params(
                "The event subscription limit was reached.",
                None,
            ));
        }
        let id = match &existing {
            Some(prior) => prior.id.clone(),
            None => random_secret().map_err(|_| unavailable())?,
        };
        let old_keys = existing
            .as_ref()
            .map(|prior| self.read_keys(&id, prior.cipher.clone()))
            .transpose()?;
        let rotated = old_keys
            .as_ref()
            .is_some_and(|old| !same_secret(&old.current, &key));
        let previous = old_keys.and_then(|mut old| {
            if rotated {
                Some(KeyOverlap {
                    key: std::mem::take(&mut old.current),
                    until: now + ROTATION,
                })
            } else {
                old.previous.take().filter(|previous| previous.until > now)
            }
        });
        let keys = Keys {
            current: key.to_vec(),
            previous,
        };
        let cipher = {
            let encoded = Zeroizing::new(serde_json::to_vec(&keys).map_err(|_| unavailable())?);
            self.accounts
                .seal_webhook_secret(&id, &encoded)
                .map_err(secret_error)?
        };
        let needs_challenge = rotated
            || existing
                .as_ref()
                .is_none_or(|prior| prior.verified <= now - TTL_MS);
        let verified = if needs_challenge {
            self.verify(&id, url.clone(), &keys).await?;
            self.validate_selector(actor, selector, existing.is_some())?;
            now_millis()
        } else {
            existing.as_ref().map_or(now, |prior| prior.verified)
        };
        if self
            .accounts
            .event_grant_epoch(actor)
            .map_err(account_error)?
            != epoch
        {
            return Err(concurrent_change());
        }
        let checked_at = now_millis();
        let expiry = checked_at.saturating_add(ttl).min(
            self.accounts
                .require_agent_permission(actor, AgentPermission::SubscribeEvents)
                .map_err(account_error)?,
        );
        if needs_challenge {
            self.accounts
                .open_webhook_secret(&id, cipher.clone())
                .map_err(secret_error)?;
        }
        let cursors = if existing.is_none() {
            scoped
                .iter()
                .map(|app| {
                    self.apps
                        .event_head(app)
                        .map(|cursor| (app, cursor))
                        .map_err(|_| unavailable())
                })
                .collect::<Result<Vec<_>, _>>()?
        } else {
            Vec::new()
        };
        let mut db = self.db()?;
        let tx = db.transaction().map_err(|_| unavailable())?;
        remove_expired(&tx, checked_at)?;
        if let Some(obsolete) = obsolete {
            tx.execute("DELETE FROM event_subscriptions WHERE id=?1", [obsolete])
                .map_err(|_| unavailable())?;
        }
        if let Some(prior) = existing {
            let changed = tx.execute(
                "UPDATE event_subscriptions SET secret=?2,verified=?3,expires_at=?4,generation=generation+1
                 WHERE id=?1 AND generation=?5",
                params![id,cipher,verified,expiry,prior.generation],
            ).map_err(|_| unavailable())?;
            if changed != 1 {
                return Err(concurrent_change());
            }
        } else {
            let added = tx.execute(
                "INSERT INTO event_subscriptions
                    (id,grant_id,subject,selection,callback,expires_at,next_attempt,epoch,secret,verified)
                 SELECT ?1,?2,?3,?4,?5,?6,?7,?8,?9,?10 WHERE (
                    SELECT count(*)<?11 AND count(*) FILTER (WHERE subject=?3)<?12 FROM event_subscriptions
                 ) ON CONFLICT(grant_id,selection,callback) DO NOTHING",
                params![id,actor.grant_id(),subject,selection,url.as_str(),expiry,checked_at,epoch,cipher,verified,MAX_ACTIVE,MAX_PER_SUBJECT],
            ).map_err(|_| unavailable())?;
            if added != 1 {
                return Err(concurrent_change());
            }
            for (app, cursor) in cursors {
                tx.execute(
                    "INSERT INTO event_subscription_cursors(subscription,app,position) VALUES (?1,?2,?3)",
                    params![id, app, cursor],
                )
                .map_err(|_| unavailable())?;
            }
        }
        tx.commit().map_err(|_| unavailable())?;
        self.changed.notify_one();
        Ok(
            json!({"resultType":"complete","id":id,"refreshBefore":timestamp(expiry)?,"cursor":null,"truncated":false}),
        )
    }

    async fn verify(&self, id: &str, url: Url, keys: &Keys) -> Result<(), ErrorData> {
        let _slot = self
            .verification
            .try_acquire()
            .map_err(|_| callback_error("receiver_busy"))?;
        let challenge = random_secret().map_err(|_| unavailable())?;
        let message = format!("msg_verification_{challenge}");
        let request = standard_request(
            url,
            id,
            &message,
            json!({"type":"verification","challenge":challenge}),
            &keys.active(now_millis()),
        )?;
        let reply = request
            .send_challenge(&self.http)
            .await
            .map_err(|_| callback_error("endpoint_unavailable"))?;
        if !reply.status.is_success() {
            return Err(callback_error("endpoint_rejected"));
        }
        let valid = serde_json::from_slice::<Value>(&reply.body)
            .ok()
            .and_then(|value| {
                value["challenge"]
                    .as_str()
                    .map(|echo| bool::from(echo.as_bytes().ct_eq(challenge.as_bytes())))
            })
            .unwrap_or(false);
        if !valid {
            return Err(callback_error("challenge_failed"));
        }
        Ok(())
    }

    fn read_keys(&self, id: &str, encrypted: Vec<u8>) -> Result<Keys, ErrorData> {
        let encoded = self
            .accounts
            .open_webhook_secret(id, encrypted)
            .map_err(|_| unavailable())?;
        serde_json::from_slice(&encoded).map_err(|_| unavailable())
    }

    fn visible_apps(&self, actor: &AuthorizedAgent) -> Result<BTreeSet<String>, ErrorData> {
        let (tools, scopes) = self.accounts.agent_scope(actor).map_err(account_error)?;
        Ok(tools
            .into_iter()
            .map(|tool| tool.app)
            .chain(scopes.into_iter().map(|scope| scope.app))
            .filter(|app| !crate::remote::connector_id(app))
            .collect())
    }

    fn validate_selector(
        &self,
        actor: &AuthorizedAgent,
        selector: &Selector,
        renewal: bool,
    ) -> Result<BTreeSet<String>, ErrorData> {
        let apps = self.visible_apps(actor)?;
        let Some(app) = selector.app.as_deref() else {
            return Ok(apps);
        };
        if !apps.contains(app) {
            return Err(not_found());
        }
        let (_, manifest) = self.active_manifest(app)?;
        if let Some(name) = selector.event.as_deref() {
            self.accounts
                .require_agent_app_event(actor, app, name)
                .map_err(account_error)?;
            let declaration = manifest
                .get("events")
                .and_then(|events| events.get(name))
                .ok_or_else(not_found)?;
            if !selector.filters.iter().all(|(key, value)| {
                declaration["filters"].get(key).is_some_and(|schema| {
                    jsonschema::options()
                        .offline()
                        .build(schema)
                        .is_ok_and(|schema| schema.is_valid(value))
                })
            }) {
                return Err(if renewal {
                    unsupported("The event filter schema changed. Review it and subscribe again.")
                } else {
                    ErrorData::invalid_params(
                        "Use declared event filters with values that match their schema.",
                        None,
                    )
                });
            }
        }
        Ok([app.to_owned()].into())
    }

    pub(super) async fn deliver(&self, entry: Subscription) -> Result<(), ErrorData> {
        let actor = match self
            .accounts
            .resume_event_agent(entry.subject.clone(), entry.grant.clone())
        {
            Ok(actor) => actor,
            Err(AccountError::Forbidden) => return self.delete(&entry.id),
            Err(error) => return Err(account_error(error)),
        };
        match self.accounts.event_grant_epoch(&actor) {
            Ok(epoch) if epoch == entry.epoch => {}
            Ok(_) | Err(AccountError::Forbidden) => return self.delete(&entry.id),
            Err(error) => return Err(account_error(error)),
        }
        let selector: Selector =
            serde_json::from_str(&entry.selection).map_err(|_| unavailable())?;
        let visible = match self.validate_selector(&actor, &selector, true) {
            Ok(visible) => visible,
            Err(error) if matches!(error.code.0, -32011 | -32012 | -32014) => {
                return self.schedule(&entry.id, now_millis() + IDLE_MS);
            }
            Err(error) => return Err(error),
        };
        let mut chosen = None;
        let now = now_millis();
        let mut next = now + IDLE_MS;
        for app in visible {
            let position = self.cursor(&entry.id, &app)?;
            if position.retry_at > now {
                next = next.min(position.retry_at);
                continue;
            }
            let event = self
                .apps
                .next_event(
                    &app,
                    selector.event.as_deref(),
                    &entry.subject,
                    position.seq,
                )
                .map_err(|_| unavailable())?;
            let Some(event) = event else {
                continue;
            };
            if chosen
                .as_ref()
                .is_none_or(|(_, _, prior): &(_, _, EventRecord)| event.time < prior.time)
            {
                chosen = Some((app, position, event));
            }
        }
        let Some((app, position, event)) = chosen else {
            return self.schedule(&entry.id, next);
        };
        let complete = || {
            self.advance(
                &entry.id,
                &app,
                Position {
                    seq: event.seq,
                    ..Position::default()
                },
            )
        };
        if !selector.accepts(&event.filters) {
            return complete();
        }
        let (active, manifest) = match self.active_manifest(&app) {
            Ok(value) => value,
            Err(error) if error.code == ErrorCode(-32011) => return complete(),
            Err(error) => return Err(error),
        };
        if active != event.version || manifest["events"].get(&event.name).is_none() {
            return complete();
        }
        let tool = match &event.source {
            EventSource::Tool(name) => {
                let Some(tool) = manifest::tool(&manifest, name) else {
                    return complete();
                };
                Some((
                    ToolAccess {
                        app: app.clone(),
                        tool: name.clone(),
                    },
                    tool.read_only(),
                ))
            }
            EventSource::ManagedWebhook(name) => {
                if manifest["webhooks"].get(name).is_none() || event.accounts.is_empty() {
                    return complete();
                }
                None
            }
        };
        let cipher = self
            .db()?
            .query_row(
                "SELECT secret FROM event_subscriptions WHERE id=?1 AND expires_at>?2",
                params![entry.id, now_millis()],
                |row| row.get::<_, Vec<u8>>(0),
            )
            .optional()
            .map_err(|_| unavailable())?;
        let Some(cipher) = cipher else {
            return Ok(());
        };
        let keys = self.read_keys(&entry.id, cipher)?;
        let (name, data) = if selector.name == SHARED {
            (
                SHARED.to_owned(),
                json!({"app":app,"event":event.name,"data":event.payload}),
            )
        } else {
            (format!("{app}.{}", event.name), event.payload)
        };
        let value = json!({"eventId":event.id,"name":name,"timestamp":timestamp(event.time)?,"data":data,"cursor":null});
        let signed = standard_request(
            callback_url(&entry.callback)?,
            &entry.id,
            &event.id,
            value,
            &keys.active(now_millis()),
        )?;
        if signed.body.len() > 256 * 1024 {
            return complete();
        }
        let authorized = match tool {
            Some((access, read_only)) => self.accounts.authorize_event_delivery(
                &actor,
                &access,
                &event.name,
                entry.epoch,
                read_only,
                &event.accounts,
            ),
            None => self.accounts.authorize_app_event_delivery(
                &actor,
                &app,
                &event.name,
                entry.epoch,
                &event.accounts,
            ),
        };
        match authorized {
            Ok(true) => {}
            Ok(false) | Err(AccountError::Forbidden) => return complete(),
            Err(error) => return Err(account_error(error)),
        }
        let attempts = attempt_number(
            position.attempts,
            position.retry_event.as_deref(),
            &event.id,
        );
        match signed.send_event(&self.http, attempts).await {
            DeliveryOutcome::Complete => complete(),
            DeliveryOutcome::Retry => self.advance(
                &entry.id,
                &app,
                Position {
                    seq: position.seq,
                    attempts,
                    retry_event: Some(event.id.clone()),
                    retry_at: now_millis() + retry_delay(attempts).min(60 * 60 * 1000),
                },
            ),
        }
    }

    fn cursor(&self, id: &str, app: &str) -> Result<Position, ErrorData> {
        let cursor = self.db()?.query_row(
            "SELECT position,attempts,retry_event,retry_at FROM event_subscription_cursors WHERE subscription=?1 AND app=?2",
            params![id, app], |row| Ok(Position { seq:row.get(0)?, attempts:row.get(1)?, retry_event:row.get(2)?, retry_at:row.get(3)? }),
        ).optional().map_err(|_| unavailable())?;
        let Some(cursor) = cursor else {
            let head = self.apps.event_head(app).map_err(|_| unavailable())?;
            self.db()?.execute(
                "INSERT OR IGNORE INTO event_subscription_cursors(subscription,app,position) SELECT id,?2,?3 FROM event_subscriptions WHERE id=?1",
                params![id,app,head],
            ).map_err(|_| unavailable())?;
            return Ok(Position {
                seq: head,
                ..Position::default()
            });
        };
        Ok(cursor)
    }

    fn advance(&self, id: &str, app: &str, position: Position) -> Result<(), ErrorData> {
        let mut db = self.db()?;
        let tx = db.transaction().map_err(|_| unavailable())?;
        tx.execute("UPDATE event_subscription_cursors SET position=?3,attempts=?4,retry_event=?5,retry_at=?6 WHERE subscription=?1 AND app=?2",
            params![id,app,position.seq,position.attempts,position.retry_event,position.retry_at]).map_err(|_| unavailable())?;
        tx.execute(
            "UPDATE event_subscriptions SET next_attempt=?2 WHERE id=?1",
            params![id, now_millis()],
        )
        .map_err(|_| unavailable())?;
        tx.commit().map_err(|_| unavailable())
    }
}

fn parse_secret(secret: Option<&str>) -> Result<Zeroizing<Vec<u8>>, ErrorData> {
    let invalid = || {
        ErrorData::invalid_params(
            "Use a whsec_ Standard Webhooks secret containing 24–64 base64-encoded bytes.",
            None,
        )
    };
    let body = secret
        .and_then(|secret| secret.strip_prefix("whsec_"))
        .filter(|body| body.len() <= 88)
        .ok_or_else(invalid)?;
    let bytes = Zeroizing::new(STANDARD.decode(body).map_err(|_| invalid())?);
    if !(24..=64).contains(&bytes.len()) {
        return Err(invalid());
    }
    Ok(bytes)
}

fn same_secret(a: &[u8], b: &[u8]) -> bool {
    let digest = |key: &[u8]| {
        let mut mac = Hmac::<Sha256>::new_from_slice(key).expect("HMAC accepts any key length");
        mac.update(b"runtap-event-secret-identity");
        mac
    };
    digest(a)
        .verify_slice(&digest(b).finalize().into_bytes())
        .is_ok()
}

fn timestamp(ms: i64) -> Result<String, ErrorData> {
    jiff::Timestamp::from_millisecond(ms)
        .map(|value| value.to_string())
        .map_err(|_| unavailable())
}

pub(super) fn not_found() -> ErrorData {
    ErrorData::new(
        ErrorCode(-32011),
        "No accessible event with this selector.",
        None,
    )
}
fn not_allowed() -> ErrorData {
    ErrorData::new(
        ErrorCode(-32012),
        "This connection is not authorized for the event.",
        None,
    )
}
fn unsupported(message: &'static str) -> ErrorData {
    ErrorData::new(ErrorCode(-32014), message, None)
}
fn callback_error(reason: &'static str) -> ErrorData {
    ErrorData::new(
        ErrorCode(-32015),
        "The callback endpoint failed verification.",
        Some(json!({"reason":reason})),
    )
}
fn concurrent_change() -> ErrorData {
    ErrorData::invalid_params(
        "The subscription changed or its limit was reached. Review existing subscriptions and retry.",
        None,
    )
}
fn secret_error(error: AccountError) -> ErrorData {
    if matches!(error, AccountError::Locked) {
        ErrorData::invalid_params("Unlock the account vault before subscribing.", None)
    } else {
        unavailable()
    }
}
fn account_error(error: AccountError) -> ErrorData {
    if matches!(error, AccountError::Forbidden) {
        not_allowed()
    } else {
        unavailable()
    }
}
