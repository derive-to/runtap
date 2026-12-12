import json
import re
import sys
import threading
from collections import Counter
from http.server import ThreadingHTTPServer
from pathlib import Path

from verify import Collector, run_sdk


SOURCES = {"user", "job", "mcp"}
OUTCOMES = {"completed", "failed", "cancelled"}


def fields(attributes):
    result = {entry["key"]: entry["value"] for entry in attributes}
    assert len(result) == len(attributes)
    return result


def resource(packet, signal):
    [envelope] = packet[f"resource{signal}"]
    tags = fields(envelope["resource"]["attributes"])
    assert tags.pop("service.name") == {"stringValue": "runtap"}
    assert tags.pop("service.version")["stringValue"]
    identity = None
    if signal == "Metrics":
        identity = tags.pop("service.instance.id")["stringValue"]
        assert re.fullmatch(r"[a-f0-9]{64}", identity)
    assert not tags
    [scope] = envelope[f"scope{signal}"]
    assert scope["scope"] == {"name": "runtap.diagnostics"}
    return identity, scope


def dimensions(tags):
    source = tags.pop("runtap.source")["stringValue"]
    outcome = tags.pop("runtap.outcome")["stringValue"]
    assert not tags and source in SOURCES and outcome in OUTCOMES
    return source, outcome


def check_logs(packets):
    counts = Counter()
    enabled = 0
    for packet in packets:
        _, scope = resource(packet, "Logs")
        records = scope["logRecords"]
        assert 1 <= len(records) <= 16
        for record in records:
            kind = record["body"]["stringValue"]
            assert all(isinstance(record[key], str) and int(record[key]) > 0
                       for key in ("timeUnixNano", "observedTimeUnixNano"))
            assert set(record) <= {"body", "severityNumber", "timeUnixNano", "observedTimeUnixNano", "attributes"}
            if kind == "runtap.diagnostics.logs.enabled":
                enabled += 1
                assert "attributes" not in record and record["severityNumber"] == 9
                continue
            assert kind == "runtap.tool.finished"
            tags = fields(record["attributes"])
            duration = tags.pop("runtap.duration_ms")["intValue"]
            assert isinstance(duration, str) and int(duration) >= 0
            source, outcome = dimensions(tags)
            assert record["severityNumber"] == {"completed": 9, "failed": 17, "cancelled": 13}[outcome]
            counts[source, outcome] += 1
    assert enabled == 1 and counts["mcp", "completed"] > 0
    return counts


def check_metrics(packets):
    instances = set()
    counts = Counter()
    for packet in packets:
        identity, scope = resource(packet, "Metrics")
        instances.add(identity)
        counter, duration = scope["metrics"]
        assert counter["name"] == "runtap.tool.runs" and counter["unit"] == "{run}"
        assert duration["name"] == "runtap.tool.duration" and duration["unit"] == "ms"
        assert counter["sum"]["aggregationTemporality"] == 1 and counter["sum"]["isMonotonic"] is True
        assert duration["histogram"]["aggregationTemporality"] == 1
        counter_points = counter["sum"]["dataPoints"]
        histograms = duration["histogram"]["dataPoints"]
        assert 0 < len(counter_points) == len(histograms) <= len(SOURCES) * len(OUTCOMES)
        for number, histogram in zip(counter_points, histograms, strict=True):
            assert set(number) == {"attributes", "startTimeUnixNano", "timeUnixNano", "asInt"}
            assert set(histogram) == {"attributes", "startTimeUnixNano", "timeUnixNano", "sum", "count", "explicitBounds", "bucketCounts"}
            for field in ("attributes", "startTimeUnixNano", "timeUnixNano"):
                assert number[field] == histogram[field]
            assert 0 < int(number["startTimeUnixNano"]) < int(number["timeUnixNano"])
            assert histogram["explicitBounds"] == [5, 20, 100, 500, 2000, 10000]
            assert histogram["sum"] >= 0
            assert len(histogram["bucketCounts"]) == 7
            samples = int(number["asInt"])
            assert samples == int(histogram["count"]) == sum(map(int, histogram["bucketCounts"]))
            counts[dimensions(fields(number["attributes"]))] += samples
    assert len(instances) == 1 and counts["mcp", "completed"] > 0
    return instances.pop(), counts


def main():
    binary = str(Path(sys.argv[1]).resolve())
    with ThreadingHTTPServer(("127.0.0.1", 0), Collector) as server:
        server.requests = []
        loop = threading.Thread(target=server.serve_forever, daemon=True)
        loop.start()
        base = f"http://127.0.0.1:{server.server_port}"
        try:
            settings = {
                "RUNTAP_TELEMETRY_EXPORT": "1",
                "OTEL_EXPORTER_OTLP_ENDPOINT": base + "/otel//",
            }
            run_sdk(binary, **settings)
            assert {path for path, _ in server.requests} == {
                "/otel/v1/traces", "/otel/v1/logs", "/otel/v1/metrics",
            }
            logs = check_logs([json.loads(body) for path, body in server.requests if path == "/otel/v1/logs"])
            instance, metrics = check_metrics([json.loads(body) for path, body in server.requests if path == "/otel/v1/metrics"])
            assert logs == metrics, (logs, metrics)
            print("PASS official MCP calls produced matching redacted logs and delta histograms at one OTLP endpoint", flush=True)
            server.requests.clear()
            run_sdk(binary, **settings, OTEL_EXPORTER_OTLP_PROTOCOL="grpc")
            assert not server.requests
            print("PASS unsupported protocol leaves MCP available and sends no telemetry", flush=True)
            run_sdk(binary, **settings, OTEL_EXPORTER_OTLP_PROTOCOL="http/json")
            next_instance, _ = check_metrics([json.loads(body) for path, body in server.requests if path == "/otel/v1/metrics"])
            assert next_instance != instance
            print("PASS metric streams identify each daemon independently", flush=True)
        finally:
            server.shutdown()
            loop.join()


if __name__ == "__main__":
    main()
