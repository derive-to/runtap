mod signals;

use std::{
    env,
    io::{Write, stderr},
    sync::{
        Arc, OnceLock,
        atomic::{AtomicU64, Ordering},
        mpsc::{SyncSender, sync_channel},
    },
    time::{Duration, Instant},
};

use percent_encoding::percent_decode_str;
use reqwest::{
    Client, StatusCode,
    header::{ACCEPT, CONTENT_TYPE, HeaderMap, HeaderName, HeaderValue},
};
use serde::Serialize;
use serde_json::{Value, json};
use tokio::{
    sync::{mpsc, oneshot},
    task::JoinHandle,
    time::{Instant as AsyncInstant, timeout, timeout_at},
};

use url::Url;

use super::{CapabilitySpan, HttpTraceContext, Run, Trace, http::HttpSpan};
use crate::access::digest;

const QUEUE_SIZE: usize = 128;
const BATCH_SIZE: usize = 16;
const BATCH_WINDOW: Duration = Duration::from_millis(100);
const MAX_BODY_BYTES: usize = 512 * 1024;
const MAX_RESPONSE_BYTES: usize = 16 * 1024;
const REQUEST_TIMEOUT: Duration = Duration::from_secs(3);

#[derive(Clone, Copy)]
enum Signal {
    Traces,
    Logs,
    Metrics,
}

impl Signal {
    fn name(self) -> &'static str {
        match self {
            Self::Traces => "traces",
            Self::Logs => "logs",
            Self::Metrics => "metrics",
        }
    }

    fn rejected_field(self) -> &'static str {
        match self {
            Self::Traces => "rejectedSpans",
            Self::Logs => "rejectedLogRecords",
            Self::Metrics => "rejectedDataPoints",
        }
    }
}

pub(super) struct Collector {
    endpoint: Url,
    client: Client,
}

struct Destination {
    signal: Signal,
    endpoint: Url,
    client: Client,
}

impl Collector {
    pub(super) fn from_env() -> Option<Self> {
        let result = (|| {
            match setting("RUNTAP_TELEMETRY_EXPORT")?.as_deref() {
                None | Some("0") => return Ok(None),
                Some("1") => {}
                _ => return Err("set RUNTAP_TELEMETRY_EXPORT to 1 to enable export"),
            }
            let endpoint = setting("OTEL_EXPORTER_OTLP_ENDPOINT")?
                .ok_or("set OTEL_EXPORTER_OTLP_ENDPOINT to the collector's base URL")?;
            let protocol = setting("OTEL_EXPORTER_OTLP_PROTOCOL")?;
            let headers = setting("OTEL_EXPORTER_OTLP_HEADERS")?;
            Self::configured(&endpoint, protocol.as_deref(), headers.as_deref()).map(Some)
        })();
        match result {
            Ok(collector) => collector,
            Err(reason) => {
                warn(format!("Runtap disabled telemetry export. {reason}."));
                None
            }
        }
    }

    fn configured(
        endpoint: &str,
        protocol: Option<&str>,
        headers: Option<&str>,
    ) -> Result<Self, &'static str> {
        if protocol.is_some_and(|protocol| protocol != "http/json") {
            return Err("Runtap OTLP export uses the http/json protocol");
        }
        let endpoint = endpoint_url(endpoint)
            .ok_or("use an HTTP or HTTPS endpoint without credentials, a query, or a fragment")?;
        let headers = request_headers(headers, endpoint.scheme())?;
        let client = Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .retry(reqwest::retry::never())
            .timeout(REQUEST_TIMEOUT)
            .default_headers(headers)
            .build()
            .map_err(|_| "the OTLP client could not be initialized")?;
        Ok(Self { endpoint, client })
    }

    fn destination(&self, signal: Signal) -> Destination {
        let mut endpoint = self.endpoint.clone();
        let base = endpoint.path().trim_end_matches('/');
        endpoint.set_path(&format!("{base}/v1/{}", signal.name()));
        Destination {
            signal,
            endpoint,
            client: self.client.clone(),
        }
    }
}

fn setting(name: &str) -> Result<Option<String>, &'static str> {
    match env::var(name) {
        Ok(value) => Ok((!value.is_empty()).then_some(value)),
        Err(env::VarError::NotPresent) => Ok(None),
        Err(env::VarError::NotUnicode(_)) => Err("use UTF-8 for telemetry settings"),
    }
}

fn endpoint_url(value: &str) -> Option<Url> {
    let url = Url::parse(value).ok()?;
    (matches!(url.scheme(), "http" | "https")
        && url.host().is_some()
        && url.username().is_empty()
        && url.password().is_none()
        && url.query().is_none()
        && url.fragment().is_none())
    .then_some(url)
}

fn request_headers(value: Option<&str>, scheme: &str) -> Result<HeaderMap, &'static str> {
    const INVALID_HEADERS: &str = "use valid OTLP headers with an HTTPS endpoint";
    let mut headers = HeaderMap::new();
    if let Some(value) = value {
        if scheme != "https" || value.len() > 8192 {
            return Err(INVALID_HEADERS);
        }
        for field in value.split(',') {
            let (name, value) = field.split_once('=').ok_or(INVALID_HEADERS)?;
            let name =
                HeaderName::from_bytes(name.trim().as_bytes()).map_err(|_| INVALID_HEADERS)?;
            if matches!(
                name.as_str(),
                "accept"
                    | "connection"
                    | "content-encoding"
                    | "content-length"
                    | "content-type"
                    | "expect"
                    | "host"
                    | "proxy-authorization"
                    | "proxy-connection"
                    | "te"
                    | "trailer"
                    | "transfer-encoding"
                    | "upgrade"
            ) || headers.contains_key(&name)
            {
                return Err(INVALID_HEADERS);
            }
            let decoded = percent_decode_str(value.trim()).collect::<Vec<_>>();
            let mut value = HeaderValue::from_bytes(&decoded).map_err(|_| INVALID_HEADERS)?;
            value.set_sensitive(true);
            headers.insert(name, value);
        }
    }
    headers.insert(ACCEPT, HeaderValue::from_static("application/json"));
    headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
    Ok(headers)
}

impl Destination {
    async fn submit(&self, body: serde_json::Result<Vec<u8>>) -> Result<(), &'static str> {
        let body = body.map_err(|_| "encoding failed")?;
        if body.len() > MAX_BODY_BYTES {
            return Err("batch exceeded the size limit");
        }
        let mut response = self
            .client
            .post(self.endpoint.clone())
            .body(body)
            .send()
            .await
            .map_err(|_| "collector connection failed")?;
        if !response.status().is_success() {
            return Err("collector rejected the batch");
        }
        if response.status() != StatusCode::OK {
            return Ok(());
        }
        let json_content = response
            .headers()
            .get(CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.split(';').next())
            .is_some_and(|value| value.trim().eq_ignore_ascii_case("application/json"));
        let mut body = Vec::new();
        while let Some(chunk) = response
            .chunk()
            .await
            .map_err(|_| "collector response failed")?
        {
            if chunk.len() > MAX_RESPONSE_BYTES - body.len() {
                return Err("collector response exceeded the size limit");
            }
            body.extend_from_slice(&chunk);
        }
        acknowledgement(self.signal, &body, json_content)
    }
}

fn acknowledgement(signal: Signal, body: &[u8], json_content: bool) -> Result<(), &'static str> {
    if body.is_empty() {
        return Ok(());
    }
    const INVALID_RESPONSE: &str = "collector response was not OTLP JSON";
    if !json_content {
        return Err(INVALID_RESPONSE);
    }
    let result: Value = serde_json::from_slice(body).map_err(|_| INVALID_RESPONSE)?;
    let result = result.as_object().ok_or(INVALID_RESPONSE)?;
    let Some(partial) = result
        .get("partialSuccess")
        .filter(|value| !value.is_null())
    else {
        return Ok(());
    };
    let partial = partial.as_object().ok_or(INVALID_RESPONSE)?;
    let rejected = match partial.get(signal.rejected_field()) {
        None => 0,
        Some(value) => value
            .as_u64()
            .or_else(|| value.as_str()?.parse().ok())
            .ok_or(INVALID_RESPONSE)?,
    };
    let message = match partial.get("errorMessage") {
        None => "",
        Some(value) => value.as_str().ok_or(INVALID_RESPONSE)?,
    };
    if rejected > 0 || !message.is_empty() {
        return Err("collector reported partial success");
    }
    Ok(())
}

#[derive(Clone)]
pub(super) struct Exporter {
    signals: signals::Signals,
    queue: mpsc::Sender<Sample>,
    dropped: Arc<AtomicU64>,
    http: bool,
}

pub(crate) struct ExportWorker {
    signal: Signal,
    shutdown: oneshot::Sender<AsyncInstant>,
    task: JoinHandle<()>,
}

impl ExportWorker {
    pub(crate) async fn stop(mut self) {
        let deadline = AsyncInstant::now() + REQUEST_TIMEOUT;
        let _ = self.shutdown.send(deadline);
        if timeout_at(deadline, &mut self.task).await.is_err() {
            self.task.abort();
            warn(format!(
                "Runtap OTLP {} export stopped at its shutdown deadline.",
                self.signal.name()
            ));
        }
    }
}

enum Sample {
    Invocation(Invocation),
    Request(HttpSpan),
}

pub(super) struct HttpPermit<'a>(mpsc::Permit<'a, Sample>);

impl HttpPermit<'_> {
    pub(super) fn record(self, span: HttpSpan) {
        self.0.send(Sample::Request(span));
    }
}

struct Invocation {
    run: Run,
    parent: Option<HttpTraceContext>,
    version: String,
    capabilities: Vec<CapabilitySpan>,
    omitted: u32,
}

impl Exporter {
    pub(super) fn start(collector: &Collector) -> (Self, super::ExportWorkers) {
        let destination = collector.destination(Signal::Traces);
        let (queue, dropped, traces) = batch_worker(destination, payload);
        let (signals, [logs, metrics]) = signals::Signals::start(collector);
        let http = match env::var("RUNTAP_TRACE_HTTP").as_deref() {
            Ok("1") => true,
            Ok("" | "0") | Err(env::VarError::NotPresent) => false,
            _ => {
                warn(
                    "Runtap disabled HTTP trace export. Set RUNTAP_TRACE_HTTP=1 to enable it."
                        .into(),
                );
                false
            }
        };
        (
            Self {
                signals,
                queue,
                dropped,
                http,
            },
            super::ExportWorkers([traces, logs, metrics]),
        )
    }

    pub(super) fn http_enabled(&self) -> bool {
        self.http
    }

    pub(super) fn record(&self, run: Run, detail: Trace, parent: Option<HttpTraceContext>) {
        self.signals.run(&run);
        enqueue(
            &self.queue,
            &self.dropped,
            Sample::Invocation(Invocation {
                run,
                parent,
                version: detail.version,
                capabilities: detail.capabilities,
                omitted: detail.omitted,
            }),
        );
    }

    pub(super) fn reserve_http(&self) -> Option<HttpPermit<'_>> {
        if self.queue.capacity() > QUEUE_SIZE / 2
            && let Ok(permit) = self.queue.try_reserve()
        {
            return Some(HttpPermit(permit));
        }
        self.dropped.fetch_add(1, Ordering::Relaxed);
        None
    }
}

fn enqueue<T>(queue: &mpsc::Sender<T>, dropped: &AtomicU64, sample: T) {
    if let Err(mpsc::error::TrySendError::Full(_)) = queue.try_send(sample) {
        dropped.fetch_add(1, Ordering::Relaxed);
    }
}

fn batch_worker<T: Send + 'static>(
    destination: Destination,
    encode: fn(&[T]) -> serde_json::Result<Vec<u8>>,
) -> (mpsc::Sender<T>, Arc<AtomicU64>, ExportWorker) {
    let (queue, receiver) = mpsc::channel(QUEUE_SIZE);
    let (shutdown, stopping) = oneshot::channel();
    let dropped = Arc::new(AtomicU64::new(0));
    let signal = destination.signal;
    let task = tokio::spawn(deliver(
        destination,
        encode,
        receiver,
        stopping,
        dropped.clone(),
    ));
    (
        queue,
        dropped,
        ExportWorker {
            signal,
            shutdown,
            task,
        },
    )
}

async fn deliver<T>(
    destination: Destination,
    encode: fn(&[T]) -> serde_json::Result<Vec<u8>>,
    mut receiver: mpsc::Receiver<T>,
    mut stopping: oneshot::Receiver<AsyncInstant>,
    dropped: Arc<AtomicU64>,
) {
    let mut deadline = None;
    let mut report_at = Instant::now();
    loop {
        let first = tokio::select! {
            biased;
            until = &mut stopping, if deadline.is_none() => {
                let Ok(until) = until else { break };
                deadline = Some(until);
                receiver.close();
                receiver.recv().await
            }
            item = receiver.recv() => item,
        };
        let Some(first) = first else { break };
        let mut batch = Vec::with_capacity(BATCH_SIZE);
        batch.push(first);
        let _ = timeout(BATCH_WINDOW, async {
            while batch.len() < BATCH_SIZE {
                let Some(item) = receiver.recv().await else {
                    break;
                };
                batch.push(item);
            }
        })
        .await;
        if deadline.is_none() {
            match stopping.try_recv() {
                Ok(until) => {
                    deadline = Some(until);
                    receiver.close();
                }
                Err(oneshot::error::TryRecvError::Closed) => break,
                Err(oneshot::error::TryRecvError::Empty) => {}
            }
        }
        let result = if let Some(until) = deadline {
            if until.saturating_duration_since(AsyncInstant::now()) <= BATCH_WINDOW {
                break;
            }
            timeout_at(until, destination.submit(encode(&batch)))
                .await
                .unwrap_or(Err("shutdown timed out"))
        } else {
            destination.submit(encode(&batch)).await
        };
        if Instant::now() >= report_at {
            let missed = dropped.swap(0, Ordering::Relaxed);
            let signal = destination.signal.name();
            let warning = match (result, missed) {
                (Ok(()), 0) => None,
                (Ok(()), missed) => Some(format!(
                    "Runtap OTLP {signal} export queue dropped {missed} records."
                )),
                (Err(reason), 0) => Some(format!(
                    "Runtap OTLP {signal} export reported a problem ({reason})."
                )),
                (Err(reason), missed) => Some(format!(
                    "Runtap OTLP {signal} export reported a problem ({reason}) and the queue dropped {missed} records."
                )),
            };
            if let Some(warning) = warning {
                if !warn(warning) && missed > 0 {
                    dropped.fetch_add(missed, Ordering::Relaxed);
                }
                report_at = Instant::now() + Duration::from_secs(30);
            }
        }
    }
}

fn warn(message: String) -> bool {
    static WARNINGS: OnceLock<Option<SyncSender<String>>> = OnceLock::new();
    let sender = WARNINGS.get_or_init(|| {
        let (sender, receiver) = sync_channel::<String>(8);
        std::thread::Builder::new()
            .name("runtap-otlp-warning".into())
            .spawn(move || {
                while let Ok(message) = receiver.recv() {
                    let _ = writeln!(stderr().lock(), "{message}");
                }
            })
            .ok()
            .map(|_| sender)
    });
    sender
        .as_ref()
        .is_some_and(|sender| sender.try_send(message).is_ok())
}

fn payload(traces: &[Sample]) -> serde_json::Result<Vec<u8>> {
    #[derive(Serialize)]
    #[serde(rename_all = "camelCase")]
    struct Envelope {
        resource_spans: [ResourceSpans; 1],
    }
    #[derive(Serialize)]
    #[serde(rename_all = "camelCase")]
    struct ResourceSpans {
        resource: Value,
        scope_spans: [ScopeSpans; 1],
    }
    #[derive(Serialize)]
    struct ScopeSpans {
        scope: Value,
        spans: Vec<Value>,
    }
    let mut spans = Vec::new();
    for sample in traces {
        match sample {
            Sample::Invocation(trace) => spans.extend(trace.spans()),
            Sample::Request(span) => spans.push(span.value()),
        }
    }
    serde_json::to_vec(&Envelope {
        resource_spans: [ResourceSpans {
            resource: resource(),
            scope_spans: [ScopeSpans {
                scope: json!({"name":"runtap.activity"}),
                spans,
            }],
        }],
    })
}

impl Invocation {
    fn spans(&self) -> impl Iterator<Item = Value> {
        let start = u64::try_from(self.run.started_at).unwrap_or_default();
        let end = start.saturating_add(u64::try_from(self.run.duration_ms).unwrap_or_default());
        let id = digest(self.run.id.as_bytes());
        let trace_id = self.parent.map_or_else(
            || self.run.id[..32].to_owned(),
            |parent| hex::encode(parent.trace_id),
        );
        let root_span = hex::encode(&id[..8]);
        let mut root = json!({
            "traceId": trace_id, "spanId": root_span,
            "name": "runtap.tool", "kind": 1,
            "startTimeUnixNano": nanos(start), "endTimeUnixNano": nanos(end),
            "status": {"code": if self.run.outcome == "completed" {1} else {2}},
            "attributes": [
                attribute("runtap.app", &self.run.app),
                attribute("runtap.tool", &self.run.tool),
                attribute("runtap.source", &self.run.source),
                attribute("runtap.version", &self.version),
                attribute("runtap.outcome", &self.run.outcome),
                json!({"key":"runtap.omitted_capabilities","value":{"intValue":self.omitted.to_string()}}),
            ],
        });
        if let Some(parent) = self.parent {
            root["parentSpanId"] = json!(hex::encode(parent.span_id));
            root["flags"] = json!(0x101);
        }
        std::iter::once(root).chain(self.capabilities.iter().enumerate().map(move |(index, span)| {
            let id = digest(format!("{}/{index}", self.run.id).as_bytes());
            let begin = start.saturating_add(span.offset_ms).min(end);
            let finish = begin.saturating_add(span.duration_ms).min(end);
            json!({
                "traceId":trace_id, "spanId":hex::encode(&id[..8]), "parentSpanId":root_span,
                "name":span.operation, "kind":1,
                "startTimeUnixNano":nanos(begin), "endTimeUnixNano":nanos(finish),
                "status":{"code":if span.completed {1} else {2}},
            })
        }))
    }
}

fn resource() -> Value {
    json!({"attributes": [
        attribute("service.name", "runtap"),
        attribute("service.version", env!("CARGO_PKG_VERSION")),
    ]})
}

pub(super) fn attribute(key: &str, value: &str) -> Value {
    json!({"key":key,"value":{"stringValue":value}})
}

pub(super) fn nanos(milliseconds: u64) -> String {
    milliseconds.saturating_mul(1_000_000).to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn configured_endpoint_keeps_its_path_and_rejects_embedded_secrets() {
        assert_eq!(
            Collector::configured("http://collector.local:4318/team%20one//", None, None)
                .unwrap()
                .destination(Signal::Traces)
                .endpoint
                .as_str(),
            "http://collector.local:4318/team%20one/v1/traces"
        );
        assert_eq!(
            endpoint_url("https://collector.example/traces")
                .unwrap()
                .as_str(),
            "https://collector.example/traces"
        );
        for endpoint in [
            "file:///tmp/collector",
            "https://secret@collector.example",
            "https://collector.example/?token=embedded",
            "https://collector.example/#fragment",
        ] {
            assert!(endpoint_url(endpoint).is_none());
        }
    }

    #[test]
    fn configured_headers_are_sensitive_and_bound_to_https() {
        let value = "authorization=Bearer%20configured,x-tenant=a%2Cb";
        let headers = request_headers(Some(value), "https").unwrap();
        assert_eq!(headers["authorization"], "Bearer configured");
        assert!(headers["authorization"].is_sensitive());
        assert_eq!(headers["x-tenant"], "a,b");
        assert!(request_headers(Some(value), "http").is_err());
        for value in [
            "host=redirect",
            "content-length=0",
            "x-key=%0d%0aevil",
            "authorization=one,Authorization=two",
        ] {
            assert!(request_headers(Some(value), "https").is_err());
        }
    }

    #[test]
    fn collector_acknowledgements_accept_empty_success_and_detect_rejected_spans() {
        assert!(acknowledgement(Signal::Traces, b"", false).is_ok());
        assert!(acknowledgement(Signal::Traces, br#"{"partialSuccess":{}}"#, true).is_ok());
        assert!(
            acknowledgement(
                Signal::Traces,
                br#"{"partialSuccess":{"rejectedSpans":"0","errorMessage":""}}"#,
                true
            )
            .is_ok()
        );
        assert!(
            acknowledgement(
                Signal::Traces,
                br#"{"partialSuccess":{"rejectedSpans":"5"}}"#,
                true
            )
            .is_err()
        );
        assert!(
            acknowledgement(
                Signal::Traces,
                br#"{"partialSuccess":{"rejectedSpans":"0","errorMessage":"diagnostic"}}"#,
                true
            )
            .is_err()
        );
        assert!(acknowledgement(Signal::Traces, br#"{}"#, false).is_err());
    }
}
