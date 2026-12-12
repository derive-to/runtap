use std::sync::atomic::Ordering;

use axum::{Json, Router, routing::post};
use tokio::{net::TcpListener, time::timeout};

use super::*;
use crate::activity::otlp::{QUEUE_SIZE, acknowledgement};

fn run(source: &str, outcome: &str, duration_ms: i64) -> Run {
    Run {
        id: "private-run-id".into(),
        app: "private-tenant-app".into(),
        tool: "private-tool-name".into(),
        source: source.into(),
        started_at: 1700000000000,
        duration_ms,
        outcome: outcome.into(),
    }
}

fn metrics(packet: &Value) -> &Value {
    &packet["resourceMetrics"][0]["scopeMetrics"][0]["metrics"]
}

#[test]
fn log_payload_has_only_known_safe_fields_and_outcome_severity() {
    let completed = Observation::from_run(&run("mcp", "completed", 41)).unwrap();
    let failed = Observation::from_run(&run("user", "failed", 11)).unwrap();
    let cancelled = Observation::from_run(&run("job", "cancelled", 6)).unwrap();
    assert!(Observation::from_run(&run("private-source", "completed", 1)).is_none());
    assert!(Observation::from_run(&run("mcp", "private-outcome", 1)).is_none());
    let payload = log_payload(&[
        LogEvent::LoggingEnabled(4),
        LogEvent::Run {
            observation: completed,
            observed_at_ms: 1700000000100,
        },
        LogEvent::Run {
            observation: failed,
            observed_at_ms: 1700000000100,
        },
        LogEvent::Run {
            observation: cancelled,
            observed_at_ms: 1700000000100,
        },
    ])
    .unwrap();
    assert!(!String::from_utf8_lossy(&payload).contains("private-"));
    let value: Value = serde_json::from_slice(&payload).unwrap();
    let records = value["resourceLogs"][0]["scopeLogs"][0]["logRecords"]
        .as_array()
        .unwrap();
    assert_eq!(records.len(), 4);
    assert_eq!(
        records[0]["body"]["stringValue"],
        "runtap.diagnostics.logs.enabled"
    );
    let record = &records[1];
    assert_eq!(record["body"]["stringValue"], "runtap.tool.finished");
    assert_eq!(record["timeUnixNano"], "1700000000041000000");
    assert_eq!(record["observedTimeUnixNano"], "1700000000100000000");
    assert_eq!(record["severityNumber"], 9);
    assert_eq!(
        record["attributes"],
        json!([
            attribute("runtap.source", "mcp"),
            attribute("runtap.outcome", "completed"),
            {"key": "runtap.duration_ms", "value": {"intValue": "41"}},
        ])
    );
    assert_eq!(records[2]["severityNumber"], 17);
    assert_eq!(records[3]["severityNumber"], 13);
}

#[test]
fn logging_queue_drops_excess_without_waiting() {
    let (queue, receiver) = mpsc::channel(QUEUE_SIZE);
    let dropped = Arc::new(AtomicU64::new(0));
    let log = LogExporter {
        queue,
        dropped: dropped.clone(),
    };
    for _ in 0..QUEUE_SIZE + 3 {
        log.record(LogEvent::LoggingEnabled(1));
    }
    assert_eq!(receiver.len(), QUEUE_SIZE);
    assert_eq!(dropped.load(Ordering::Relaxed), 3);
}

#[test]
fn metric_points_have_disjoint_intervals_and_fixed_dimension_histograms() {
    let metric = Metrics::new();
    assert!(metric.take().is_none());
    for duration in [0, 5, 6, 20, 100, 10_000, 10_001] {
        metric.record(Observation::from_run(&run("mcp", "completed", duration)).unwrap());
    }
    let first = metric.take().unwrap();
    assert!(first.start_ns <= first.end_ns);
    metric.record(Observation::from_run(&run("mcp", "failed", 2)).unwrap());
    let second = metric.take().unwrap();
    assert_eq!(first.end_ns, second.start_ns);
    assert!(metric.take().is_none());

    let packet: Value =
        serde_json::from_slice(&metric_payload(&first, &resource()).unwrap()).unwrap();
    let data = metrics(&packet);
    assert_eq!(data[0]["sum"]["aggregationTemporality"], 1);
    assert_eq!(data[0]["sum"]["isMonotonic"], true);
    assert_eq!(data[0]["sum"]["dataPoints"][0]["asInt"], "7");
    let histogram = &data[1]["histogram"]["dataPoints"][0];
    assert_eq!(data[1]["histogram"]["aggregationTemporality"], 1);
    assert_eq!(histogram["count"], "7");
    assert_eq!(histogram["sum"], 20132.0);
    assert_eq!(
        histogram["explicitBounds"],
        json!([5, 20, 100, 500, 2000, 10000])
    );
    assert_eq!(
        histogram["bucketCounts"],
        json!(["2", "2", "1", "0", "0", "1", "1"])
    );
    assert_eq!(histogram["attributes"], json!(attributes(1, 0)));
    assert_eq!(second.values[1][0].count, 0);
    assert_eq!(second.values[1][1].count, 1);
}

#[tokio::test]
async fn metric_worker_reports_periodically_and_flushes_a_final_delta() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let (send, mut received) = mpsc::channel(4);
    let app = Router::new().route(
        "/v1/metrics",
        post(move |Json(packet): Json<Value>| {
            let send = send.clone();
            async move {
                send.send(packet).await.unwrap();
                Json(json!({}))
            }
        }),
    );
    let collector = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    let destination = || {
        Collector::configured(&format!("http://{address}"), None, None)
            .unwrap()
            .destination(Signal::Metrics)
    };
    let aggregate = Arc::new(Metrics::new());
    let observe = || aggregate.record(Observation::from_run(&run("mcp", "completed", 2)).unwrap());
    let worker = metrics_worker(destination(), aggregate.clone(), Duration::from_millis(10));
    observe();
    let first = timeout(Duration::from_secs(2), received.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(metrics(&first)[0]["sum"]["dataPoints"][0]["asInt"], "1");
    let identity = |packet: &Value| {
        packet["resourceMetrics"][0]["resource"]["attributes"][2]["value"]["stringValue"]
            .as_str()
            .unwrap()
            .to_owned()
    };
    assert_eq!(identity(&first).len(), 64);
    worker.stop().await;
    assert!(received.try_recv().is_err());

    let worker = metrics_worker(destination(), aggregate.clone(), Duration::from_secs(20));
    observe();
    observe();
    assert!(received.try_recv().is_err());
    worker.stop().await;
    let second = received.try_recv().unwrap();
    assert_eq!(metrics(&second)[0]["sum"]["dataPoints"][0]["asInt"], "2");
    assert_ne!(identity(&first), identity(&second));
    collector.abort();
}

#[test]
fn shared_collector_routes_and_rejections_are_signal_specific() {
    for (signal, suffix, field) in [
        (Signal::Logs, "logs", "rejectedLogRecords"),
        (Signal::Metrics, "metrics", "rejectedDataPoints"),
    ] {
        let collector =
            Collector::configured("http://collector.local:4318/team//", None, None).unwrap();
        assert_eq!(
            collector.destination(signal).endpoint.path(),
            format!("/team/v1/{suffix}")
        );
        let body = json!({"partialSuccess":{field:"2"}}).to_string();
        assert_eq!(
            acknowledgement(signal, body.as_bytes(), true),
            Err("collector reported partial success")
        );
    }
}
