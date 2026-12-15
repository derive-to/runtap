use std::{
    convert::Infallible,
    time::{Duration, UNIX_EPOCH},
};

use axum::{
    Router,
    extract::State,
    response::sse::{Event, KeepAlive, Sse},
    routing::get,
};
use futures::stream::{self, Stream};
use serde_json::json;
use tokio::sync::{
    broadcast::{self, error::RecvError},
    watch,
};

use crate::access::Principal;

use super::HostState;

const CAPACITY: usize = 256;
const KEEP_ALIVE: Duration = Duration::from_secs(15);

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ChangeEvent {
    pub(crate) topic: String,
    pub(crate) timestamp_ms: u64,
}

#[derive(Clone, Debug)]
pub(crate) struct EventBus {
    tx: broadcast::Sender<ChangeEvent>,
    shutdown: watch::Sender<bool>,
}

impl Default for EventBus {
    fn default() -> Self {
        Self::new()
    }
}

impl EventBus {
    pub(crate) fn new() -> Self {
        let (tx, _) = broadcast::channel(CAPACITY);
        let (shutdown, _) = watch::channel(false);
        Self { tx, shutdown }
    }

    pub(crate) fn publish(&self, topic: impl Into<String>) {
        let _ = self.tx.send(ChangeEvent {
            topic: topic.into(),
            timestamp_ms: now_ms(),
        });
    }

    pub(crate) fn subscribe(&self) -> broadcast::Receiver<ChangeEvent> {
        self.tx.subscribe()
    }

    pub(crate) fn subscribe_shutdown(&self) -> watch::Receiver<bool> {
        self.shutdown.subscribe()
    }

    pub(crate) fn close(&self) {
        let _ = self.shutdown.send(true);
    }
}

fn now_ms() -> u64 {
    UNIX_EPOCH
        .elapsed()
        .unwrap_or_default()
        .as_millis()
        .min(u64::MAX as u128) as u64
}

fn encode_event(topic: &str, ts: u64) -> Event {
    Event::default()
        .event("change")
        .data(json!({ "topic": topic, "ts": ts }).to_string())
}

async fn wait_shutdown(shutdown: &mut watch::Receiver<bool>) {
    if *shutdown.borrow() {
        return;
    }
    while shutdown.changed().await.is_ok() {
        if *shutdown.borrow() {
            return;
        }
    }
}

fn event_stream(
    rx: broadcast::Receiver<ChangeEvent>,
    shutdown: watch::Receiver<bool>,
) -> impl Stream<Item = Result<Event, Infallible>> {
    stream::unfold((rx, shutdown), |(mut rx, mut shutdown)| async move {
        if *shutdown.borrow() {
            return None;
        }
        tokio::select! {
            biased;
            _ = wait_shutdown(&mut shutdown) => None,
            item = rx.recv() => match item {
                Ok(event) => Some((Ok(encode_event(&event.topic, event.timestamp_ms)), (rx, shutdown))),
                Err(RecvError::Lagged(_)) => Some((Ok(encode_event("resync", now_ms())), (rx, shutdown))),
                Err(RecvError::Closed) => None,
            },
        }
    })
}

pub(crate) fn routes() -> Router<HostState> {
    Router::new().route("/api/events", get(stream_events))
}

async fn stream_events(
    State(host): State<HostState>,
    _principal: Principal,
) -> Sse<impl Stream<Item = Result<Event, Infallible>>> {
    Sse::new(event_stream(
        host.events.subscribe(),
        host.events.subscribe_shutdown(),
    ))
    .keep_alive(KeepAlive::new().interval(KEEP_ALIVE).text("keep-alive"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::response::IntoResponse;
    use futures::StreamExt;
    use http_body_util::BodyExt;

    #[tokio::test]
    async fn publish_and_subscribe_delivers_events() {
        let bus = EventBus::new();
        let mut rx = bus.subscribe();

        bus.publish("approvals");
        bus.publish("activity");

        let first = rx.recv().await.unwrap();
        assert_eq!(first.topic, "approvals");
        assert!(first.timestamp_ms > 0);

        let second = rx.recv().await.unwrap();
        assert_eq!(second.topic, "activity");
        assert!(second.timestamp_ms >= first.timestamp_ms);
    }

    #[tokio::test]
    async fn lagged_subscriber_emits_resync_event() {
        let bus = EventBus::new();
        let rx = bus.subscribe();

        for i in 0..(CAPACITY + 10) {
            bus.publish(format!("topic-{i}"));
        }

        let mut stream = Box::pin(event_stream(rx, bus.subscribe_shutdown()));
        let lagged_item = stream.next().await.unwrap().unwrap();
        let response = Sse::new(stream::once(
            async move { Ok::<_, Infallible>(lagged_item) },
        ))
        .into_response();
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        let text = String::from_utf8(bytes.to_vec()).unwrap();
        assert!(text.contains("event: change\n"), "got: {text}");
        assert!(text.contains("\"topic\":\"resync\""), "got: {text}");

        // Subsequent events continue flowing after resync.
        let next_item = stream.next().await.unwrap().unwrap();
        let response =
            Sse::new(stream::once(async move { Ok::<_, Infallible>(next_item) })).into_response();
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        let text = String::from_utf8(bytes.to_vec()).unwrap();
        assert!(text.contains("\"topic\":\"topic-"), "got: {text}");
    }

    #[tokio::test]
    async fn close_terminates_active_streams() {
        let bus = EventBus::new();
        let mut stream = Box::pin(event_stream(bus.subscribe(), bus.subscribe_shutdown()));
        bus.close();
        assert!(stream.next().await.is_none());
    }
}
