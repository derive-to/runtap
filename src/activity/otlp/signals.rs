use std::{
    sync::{Arc, Mutex, atomic::AtomicU64},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use serde_json::{Value, json};
use tokio::{
    sync::{mpsc, oneshot},
    time::{MissedTickBehavior, interval_at, timeout_at},
};

use super::{
    AsyncInstant, Collector, Destination, ExportWorker, Signal, attribute, batch_worker, enqueue,
    nanos, resource, warn,
};
use crate::{access::random_secret, activity::Run, jobs::now_millis};

const METRIC_INTERVAL: Duration = Duration::from_secs(30);
const SOURCES: [&str; 3] = ["user", "mcp", "job"];
const OUTCOMES: [&str; 3] = ["completed", "failed", "cancelled"];
const BOUNDS_MS: [u64; 6] = [5, 20, 100, 500, 2_000, 10_000];

#[derive(Clone, Copy)]
struct Observation {
    source: usize,
    outcome: usize,
    duration_ms: u64,
    ended_at_ms: u64,
}

impl Observation {
    fn from_run(run: &Run) -> Option<Self> {
        let source = SOURCES.iter().position(|source| *source == run.source)?;
        let outcome = OUTCOMES
            .iter()
            .position(|outcome| *outcome == run.outcome)?;
        let duration_ms = u64::try_from(run.duration_ms).unwrap_or_default();
        Some(Self {
            source,
            outcome,
            duration_ms,
            ended_at_ms: u64::try_from(run.started_at)
                .unwrap_or_default()
                .saturating_add(duration_ms),
        })
    }
}

#[derive(Clone)]
pub(in crate::activity) struct Signals {
    logs: LogExporter,
    metrics: Arc<Metrics>,
}

impl Signals {
    pub(in crate::activity) fn start(collector: &Collector) -> (Self, [ExportWorker; 2]) {
        let (queue, dropped, log_worker) =
            batch_worker(collector.destination(Signal::Logs), log_payload);
        let logs = LogExporter { queue, dropped };
        let now = u64::try_from(now_millis()).unwrap_or_default();
        logs.record(LogEvent::LoggingEnabled(now));

        let metrics = Arc::new(Metrics::new());
        let metric_worker = metrics_worker(
            collector.destination(Signal::Metrics),
            metrics.clone(),
            METRIC_INTERVAL,
        );
        (Self { logs, metrics }, [log_worker, metric_worker])
    }

    pub(in crate::activity) fn run(&self, run: &Run) {
        if let Some(observation) = Observation::from_run(run) {
            self.logs.record(LogEvent::Run {
                observation,
                observed_at_ms: u64::try_from(now_millis()).unwrap_or_default(),
            });
            self.metrics.record(observation);
        }
    }
}

#[derive(Clone)]
struct LogExporter {
    queue: mpsc::Sender<LogEvent>,
    dropped: Arc<AtomicU64>,
}

impl LogExporter {
    fn record(&self, event: LogEvent) {
        enqueue(&self.queue, &self.dropped, event);
    }
}

enum LogEvent {
    LoggingEnabled(u64),
    Run {
        observation: Observation,
        observed_at_ms: u64,
    },
}

fn log_payload(events: &[LogEvent]) -> serde_json::Result<Vec<u8>> {
    let records: Vec<_> = events
        .iter()
        .map(|event| match event {
            LogEvent::LoggingEnabled(time) => json!({
                "timeUnixNano": nanos(*time),
                "observedTimeUnixNano": nanos(*time),
                "severityNumber": 9,
                "body": {"stringValue": "runtap.diagnostics.logs.enabled"},
            }),
            LogEvent::Run {
                observation,
                observed_at_ms,
            } => {
                let mut attributes = attributes(observation.source, observation.outcome);
                attributes.push(json!({
                    "key": "runtap.duration_ms",
                    "value": {"intValue": observation.duration_ms.to_string()},
                }));
                let severity = [9, 17, 13][observation.outcome];
                json!({
                    "timeUnixNano": nanos(observation.ended_at_ms),
                    "observedTimeUnixNano": nanos(*observed_at_ms),
                    "severityNumber": severity,
                    "body": {"stringValue": "runtap.tool.finished"},
                    "attributes": attributes,
                })
            }
        })
        .collect();
    serde_json::to_vec(&json!({"resourceLogs": [{
        "resource": resource(),
        "scopeLogs": [{"scope": {"name": "runtap.diagnostics"}, "logRecords": records}],
    }]}))
}

fn attributes(source: usize, outcome: usize) -> Vec<Value> {
    vec![
        attribute("runtap.source", SOURCES[source]),
        attribute("runtap.outcome", OUTCOMES[outcome]),
    ]
}

#[derive(Clone, Copy, Default)]
struct Distribution {
    count: u64,
    sum: u64,
    buckets: [u64; BOUNDS_MS.len() + 1],
}

type Distributions = [[Distribution; OUTCOMES.len()]; SOURCES.len()];

struct Interval {
    start_ns: u64,
    values: Distributions,
}

struct Metrics {
    interval: Mutex<Interval>,
}

fn now_unix_ns() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|elapsed| u64::try_from(elapsed.as_nanos()).ok())
        .unwrap_or_default()
}

impl Metrics {
    fn new() -> Self {
        Self {
            interval: Mutex::new(Interval {
                start_ns: now_unix_ns(),
                values: Distributions::default(),
            }),
        }
    }

    fn record(&self, observation: Observation) {
        if let Ok(mut interval) = self.interval.lock() {
            let distribution = &mut interval.values[observation.source][observation.outcome];
            let bucket = BOUNDS_MS.partition_point(|bound| *bound < observation.duration_ms);
            distribution.count = distribution.count.saturating_add(1);
            distribution.sum = distribution.sum.saturating_add(observation.duration_ms);
            distribution.buckets[bucket] = distribution.buckets[bucket].saturating_add(1);
        }
    }

    fn take(&self) -> Option<IntervalSample> {
        let mut interval = self.interval.lock().ok()?;
        let end_ns = now_unix_ns().max(interval.start_ns.saturating_add(1));
        let start_ns = std::mem::replace(&mut interval.start_ns, end_ns);
        let values = std::mem::take(&mut interval.values);
        drop(interval);
        values
            .iter()
            .flatten()
            .any(|series| series.count > 0)
            .then_some(IntervalSample {
                start_ns,
                end_ns,
                values,
            })
    }
}

struct IntervalSample {
    start_ns: u64,
    end_ns: u64,
    values: Distributions,
}

fn metric_payload(sample: &IntervalSample, resource: &Value) -> serde_json::Result<Vec<u8>> {
    let mut counts = Vec::new();
    let mut durations = Vec::new();
    let start = sample.start_ns.to_string();
    let end = sample.end_ns.to_string();
    for (source, outcomes) in sample.values.iter().enumerate() {
        for (outcome, series) in outcomes.iter().enumerate() {
            if series.count == 0 {
                continue;
            }
            let labels = attributes(source, outcome);
            counts.push(json!({
                "attributes": labels,
                "startTimeUnixNano": start,
                "timeUnixNano": end,
                "asInt": series.count.min(i64::MAX as u64).to_string(),
            }));
            durations.push(json!({
                "attributes": labels,
                "startTimeUnixNano": start,
                "timeUnixNano": end,
                "count": series.count.to_string(),
                "sum": series.sum as f64,
                "explicitBounds": BOUNDS_MS,
                "bucketCounts": series.buckets.map(|count| count.to_string()),
            }));
        }
    }
    serde_json::to_vec(&json!({"resourceMetrics": [{
        "resource": resource,
        "scopeMetrics": [{"scope": {"name": "runtap.diagnostics"}, "metrics": [
            {"name": "runtap.tool.runs", "unit": "{run}", "sum": {
                "aggregationTemporality": 1,
                "isMonotonic": true,
                "dataPoints": counts,
            }},
            {"name": "runtap.tool.duration", "unit": "ms", "histogram": {
                "aggregationTemporality": 1,
                "dataPoints": durations,
            }},
        ]}],
    }]}))
}

fn metrics_worker(
    destination: Destination,
    metrics: Arc<Metrics>,
    period: Duration,
) -> ExportWorker {
    let (shutdown, mut stopping) = oneshot::channel();
    let mut resource = resource();
    if let Ok(instance) = random_secret() {
        resource["attributes"]
            .as_array_mut()
            .expect("resource attributes")
            .push(attribute("service.instance.id", &instance));
    }
    let task = tokio::spawn(async move {
        let mut ticks = interval_at(AsyncInstant::now() + period, period);
        ticks.set_missed_tick_behavior(MissedTickBehavior::Delay);
        let mut report_at = AsyncInstant::now();
        loop {
            let deadline = tokio::select! {
                biased;
                until = &mut stopping => {
                    let Ok(until) = until else { break };
                    Some(until)
                }
                _ = ticks.tick() => None,
            };
            if let Some(sample) = metrics.take() {
                let send = destination.submit(metric_payload(&sample, &resource));
                let result = if let Some(until) = deadline {
                    timeout_at(until, send)
                        .await
                        .unwrap_or(Err("shutdown timed out"))
                } else {
                    send.await
                };
                if let Err(reason) = result
                    && AsyncInstant::now() >= report_at
                {
                    warn(format!(
                        "Runtap OTLP metrics export reported a problem ({reason})."
                    ));
                    report_at = AsyncInstant::now() + METRIC_INTERVAL;
                }
            }
            if deadline.is_some() {
                break;
            }
        }
    });
    ExportWorker {
        signal: Signal::Metrics,
        shutdown,
        task,
    }
}

#[cfg(test)]
mod tests;
