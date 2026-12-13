use rusqlite::{Connection, OptionalExtension, params};
use serde_json::Value;

use crate::{
    access::{ResultSources, random_secret},
    jobs::now_millis,
};

use super::{AppStore, Result, StoreError};

const RETENTION: i64 = 3 * 24 * 60 * 60 * 1000;
const MAX_RECORDS: i64 = 2_000;
pub(super) const MAX_EVENTS: usize = 16;
pub(super) const MAX_EVENT_BYTES: usize = 16 * 1024;

#[derive(Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub(crate) struct ToolOutput {
    pub value: Value,
    #[serde(default, skip_serializing_if = "ResultSources::is_empty")]
    pub sources: ResultSources,
}

impl From<Value> for ToolOutput {
    fn from(value: Value) -> Self {
        Self {
            value,
            sources: ResultSources::new(),
        }
    }
}

pub(super) struct PendingEvent {
    pub name: String,
    pub payload: String,
    pub shared: bool,
    pub filters: Option<String>,
}

const WEBHOOK_PREFIX: &str = "@webhook.";

pub(crate) enum EventSource<S> {
    Tool(S),
    ManagedWebhook(S),
}

pub(crate) struct EventRecord {
    pub seq: i64,
    pub id: String,
    pub version: String,
    pub name: String,
    pub source: EventSource<String>,
    pub time: i64,
    pub accounts: ResultSources,
    pub payload: Value,
    pub filters: Value,
}

#[derive(Default)]
pub(super) struct PendingEvents {
    pub records: Vec<PendingEvent>,
    pub accounts: ResultSources,
}

pub(super) struct Occurrences<'a> {
    pub source: EventSource<&'a str>,
    pub version: &'a str,
    pub subject: Option<&'a str>,
    pub accounts: &'a ResultSources,
    pub events: &'a [PendingEvent],
}

impl Occurrences<'_> {
    pub(super) fn insert(&self, db: &Connection) -> Result<()> {
        if self.events.is_empty() {
            return Ok(());
        }
        let time = now_millis();
        let accounts = serde_json::to_string(self.accounts)?;
        let personal = self
            .accounts
            .values()
            .flatten()
            .any(|source| source.personal);
        let origin = match self.source {
            EventSource::Tool(name) => std::borrow::Cow::Borrowed(name),
            EventSource::ManagedWebhook(name) => {
                std::borrow::Cow::Owned(format!("{WEBHOOK_PREFIX}{name}"))
            }
        };
        for event in self.events {
            let id = random_secret().map_err(|_| StoreError::Invalid("event identity"))?;
            db.execute(
                "INSERT INTO __runtap_app_events(id,tool,version,name,subject,accounts,time,payload,filters)
                 VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9)",
                params![
                    id, origin.as_ref(), self.version, event.name, self.subject.filter(|_| personal || !event.shared),
                    accounts, time, event.payload, event.filters.as_deref().unwrap_or("{}"),
                ],
            )?;
        }
        db.execute(
            "DELETE FROM __runtap_app_events WHERE time<?1 OR seq<=(SELECT max(seq) FROM __runtap_app_events)-?2",
            params![time.saturating_sub(RETENTION), MAX_RECORDS],
        )?;
        Ok(())
    }
}

impl AppStore {
    pub(crate) fn event_head(&self, app: &str) -> Result<i64> {
        Ok(self.app(app)?.query_row(
            "SELECT coalesce(max(seq),0) FROM __runtap_app_events",
            [],
            |row| row.get(0),
        )?)
    }

    pub(crate) fn next_event(
        &self,
        app: &str,
        name: Option<&str>,
        subject: &str,
        after: i64,
    ) -> Result<Option<EventRecord>> {
        let entry = self
            .app(app)?
            .query_row(
                "SELECT seq,id,version,name,time,accounts,payload,tool,filters FROM __runtap_app_events
             WHERE (?1 IS NULL OR name=?1) AND (subject IS NULL OR subject=?2)
               AND version=(SELECT active_digest FROM __runtap_app WHERE id=1)
               AND seq>?3 AND time>=?4 ORDER BY seq LIMIT 1",
                params![
                    name,
                    subject,
                    after,
                    now_millis().saturating_sub(RETENTION)
                ],
                |row| {
                    Ok((
                        row.get(0)?,
                        row.get(1)?,
                        row.get(2)?,
                        row.get(3)?,
                        row.get(4)?,
                        row.get::<_, String>(5)?,
                        row.get::<_, String>(6)?,
                        row.get::<_, String>(7)?,
                        row.get::<_, String>(8)?,
                    ))
                },
            )
            .optional()?;
        entry
            .map(
                |(seq, id, version, name, time, accounts, payload, tool, filters)| {
                    Ok(EventRecord {
                        seq,
                        id,
                        version,
                        name,
                        source: match tool.strip_prefix(WEBHOOK_PREFIX) {
                            Some(webhook) => EventSource::ManagedWebhook(webhook.into()),
                            None => EventSource::Tool(tool),
                        },
                        time,
                        accounts: serde_json::from_str(&accounts)?,
                        payload: serde_json::from_str(&payload)?,
                        filters: serde_json::from_str(&filters)?,
                    })
                },
            )
            .transpose()
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::apps::{
        Build, SourceFile,
        transaction::{InvocationTransaction, Mode},
    };

    #[test]
    fn only_events_from_the_active_build_are_deliverable() {
        let root = tempfile::tempdir().unwrap();
        let store = AppStore::open(root.path()).unwrap();
        let app = "notes";
        store.create(app).unwrap();
        assert_eq!(store.event_head(app).unwrap(), 0);
        assert!(
            store
                .next_event(app, Some("note.saved"), "member", 0)
                .unwrap()
                .is_none()
        );
        let install = |source: u8, page: &str| {
            let revision = store
                .save_source(
                    app,
                    &[
                        SourceFile {
                            path: "app.ts".into(),
                            bytes: vec![source],
                        },
                        SourceFile {
                            path: "page.html".into(),
                            bytes: page.as_bytes().to_vec(),
                        },
                    ],
                )
                .unwrap();
            let version = store
                .stage_build(
                    app,
                    &Build {
                        source_revision: revision,
                        runtime: "workerd".into(),
                        artifact: vec![source],
                        manifest: json!({"migrations":[]}),
                    },
                )
                .unwrap();
            store.activate(app, &version.digest).unwrap()
        };
        let emit = |version: &str, data: &str, filters: Option<Value>| {
            let transaction =
                InvocationTransaction::begin(&store, app, version, Mode::Active(None)).unwrap();
            transaction
                .finish(
                    Some(&Value::Null.into()),
                    Some(Occurrences {
                        source: EventSource::Tool("write"),
                        version,
                        subject: Some("author"),
                        accounts: &ResultSources::new(),
                        events: &[PendingEvent {
                            name: "note.saved".into(),
                            payload: serde_json::to_string(data).unwrap(),
                            shared: true,
                            filters: filters.map(|value| value.to_string()),
                        }],
                    }),
                )
                .unwrap();
        };
        let before = install(1, "Notes");
        emit(&before.digest, "retired payload", None);
        let retired = store
            .next_event(app, Some("note.saved"), "member", 0)
            .unwrap()
            .unwrap();
        assert_eq!(retired.filters, json!({}));
        let after = install(2, "Notes");
        assert!(
            store
                .next_event(app, Some("note.saved"), "member", 0)
                .unwrap()
                .is_none()
        );
        let filters = json!({"recipient":"example"});
        emit(&after.digest, "current payload", Some(filters.clone()));
        let reopened = AppStore::open(root.path()).unwrap();
        let event = reopened
            .next_event(app, Some("note.saved"), "member", 0)
            .unwrap()
            .unwrap();
        assert_eq!(event.version, after.digest);
        assert_eq!(event.payload, "current payload");
        assert_eq!(event.filters, filters);

        let page = install(2, "Updated notes");
        emit(&page.digest, "after page update", None);
        let next = reopened
            .next_event(app, Some("note.saved"), "member", retired.seq)
            .unwrap()
            .unwrap();
        assert_eq!(next.payload, "after page update");
        store.activate(app, &after.digest).unwrap();
        assert!(
            reopened
                .next_event(app, Some("note.saved"), "member", next.seq)
                .unwrap()
                .is_none()
        );
    }
}
