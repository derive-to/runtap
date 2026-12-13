import json
import os
import re
import subprocess
import sys
import threading
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path


ROOT = Path(__file__).resolve().parents[3]
TRACE_ENV = {
    "RUNTAP_TELEMETRY_EXPORT",
    "RUNTAP_TRACE_HTTP",
    "RUNTAP_HTTP_TRACE_PROBE",
    "OTEL_EXPORTER_OTLP_ENDPOINT",
    "OTEL_EXPORTER_OTLP_HEADERS",
    "OTEL_EXPORTER_OTLP_PROTOCOL",
    "RUNTAP_MCP_BROWSER_MODULE",
}


class Collector(BaseHTTPRequestHandler):
    def log_message(self, *_):
        pass

    def do_GET(self):
        self.server.requests.append((self.path, None))
        self.send_error(404)

    def do_POST(self):
        length = int(self.headers["Content-Length"])
        if not 0 < length <= 512 * 1024 or self.headers["Content-Type"] != "application/json":
            self.send_error(400)
            return
        body = self.rfile.read(length)
        self.server.requests.append((self.path, body))
        if self.path.startswith("/redirect/"):
            self.send_response(307)
            self.send_header("Location", "/leak")
            self.end_headers()
            return
        self.send_response(200)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", "2")
        self.end_headers()
        self.wfile.write(b"{}")


def run_sdk(binary, **settings):
    env = {key: value for key, value in os.environ.items() if key not in TRACE_ENV}
    subprocess.run(
        [env.get("NODE", "node"), "src/mcp/fixtures/verify.mjs", binary],
        cwd=ROOT, env={**env, **settings}, check=True, timeout=100,
    )


def check_traces(requests, endpoint):
    roots = []
    kinds = set()
    operations = set()
    for path, body in requests:
        assert path == endpoint and body, (path, endpoint)
        assert b"through OAuth" not in body
        packet = json.loads(body)
        [resource] = packet["resourceSpans"]
        keys = {item["key"] for item in resource["resource"]["attributes"]}
        assert keys == {"service.name", "service.version"}
        [scope] = resource["scopeSpans"]
        assert scope["scope"] == {"name": "runtap.activity"}
        spans = scope["spans"]
        assert 1 <= sum("parentSpanId" not in span for span in spans) <= 16
        identities = {(span["traceId"], span["spanId"]): span for span in spans}
        assert len(identities) == len(spans)
        for span in spans:
            assert re.fullmatch(r"[a-f0-9]{32}", span["traceId"])
            assert re.fullmatch(r"[a-f0-9]{16}", span["spanId"])
            assert isinstance(span["startTimeUnixNano"], str)
            assert isinstance(span["endTimeUnixNano"], str)
            assert 0 < int(span["startTimeUnixNano"]) <= int(span["endTimeUnixNano"])
            assert span["kind"] == 1
            assert span["status"] == {"code": 1}
            if "parentSpanId" in span:
                root = identities[(span["traceId"], span["parentSpanId"])]
                assert root["name"] == "runtap.tool"
                assert int(root["startTimeUnixNano"]) <= int(span["startTimeUnixNano"])
                assert int(span["endTimeUnixNano"]) <= int(root["endTimeUnixNano"])
                assert set(span) == {
                    "traceId", "spanId", "parentSpanId", "name", "kind", "status",
                    "startTimeUnixNano", "endTimeUnixNano",
                }
                operations.add(span["name"])
            else:
                assert span["name"] == "runtap.tool"
                attributes = {item["key"]: item["value"] for item in span["attributes"]}
                assert set(attributes) == {
                    "runtap.app", "runtap.tool", "runtap.source", "runtap.version",
                    "runtap.outcome", "runtap.omitted_capabilities",
                }
                assert attributes["runtap.app"] == {"stringValue": "ledger"}
                assert attributes["runtap.outcome"] == {"stringValue": "completed"}
                kinds.add(attributes["runtap.tool"]["stringValue"])
                roots.append(span["traceId"])
    assert len(roots) == len(set(roots)) and len(roots) >= 2
    assert kinds == {"list", "record", "future_read"}, kinds
    assert operations == {"database read", "database write"}, operations
    print(f"PASS {endpoint} accepted {len(roots)} redacted tool traces with valid OTLP JSON spans", flush=True)


def check_http_context(requests):
    endpoint = "/v1/traces"
    spans = []
    for path, body in requests:
        assert path == endpoint and body, (path, endpoint)
        assert b"http-trace-private-" not in body
        assert b"through OAuth" not in body
        packet = json.loads(body)
        spans.extend(packet["resourceSpans"][0]["scopeSpans"][0]["spans"])
    upstream = "00f067aa0ba902b7"
    for trace, route, source in (
        ("4bf92f3577b34da6a3ce929d0e0e4736", "/mcp", "mcp"),
        ("84356cf08ec9929acca50a2b3c18ab34", "/api/apps/{id}/tools/{tool}", "user"),
    ):
        related = [span for span in spans if span["traceId"] == trace]
        [server] = [span for span in related if span["kind"] == 2]
        [tool] = [span for span in related if span["name"] == "runtap.tool"]
        [capability] = [span for span in related if span["name"] == "database read"]
        assert server["name"] == "POST " + route
        assert server["parentSpanId"] == upstream and server["flags"] == 769
        assert {attribute["key"]: attribute["value"] for attribute in server["attributes"]} == {
            "http.request.method": {"stringValue": "POST"},
            "http.response.status_code": {"intValue": "200"},
            "http.route": {"stringValue": route},
        }
        assert tool["parentSpanId"] == server["spanId"] and tool["flags"] == 257
        assert {"key": "runtap.source", "value": {"stringValue": source}} in tool["attributes"]
        assert capability["parentSpanId"] == tool["spanId"]
        assert int(server["startTimeUnixNano"]) <= int(tool["startTimeUnixNano"])
        assert int(tool["endTimeUnixNano"]) <= int(server["endTimeUnixNano"])
    assert not any(span["traceId"] == "1" * 32 for span in spans)
    unauthorized = {"key": "http.response.status_code", "value": {"intValue": "401"}}
    [anonymous] = [span for span in spans if span["name"] == "GET /api/apps/{id}/manifest"
                   and unauthorized in span["attributes"]]
    assert "parentSpanId" not in anonymous
    assert anonymous["kind"] == 2
    print("PASS HTTP spans correlated both tool invocations with their supplied parent, ignored duplicate parents, respected sampling and exported only router templates", flush=True)


def main():
    binary = str(Path(sys.argv[1]).resolve())
    with ThreadingHTTPServer(("127.0.0.1", 0), Collector) as server:
        server.requests = []
        loop = threading.Thread(target=server.serve_forever, daemon=True)
        loop.start()
        base = f"http://127.0.0.1:{server.server_port}"
        try:
            run_sdk(binary, OTEL_EXPORTER_OTLP_ENDPOINT=base + "/ambient")
            assert not server.requests
            print("PASS ambient OTLP settings alone do not enable telemetry", flush=True)
            run_sdk(binary, RUNTAP_TELEMETRY_EXPORT="1", OTEL_EXPORTER_OTLP_ENDPOINT=base,
                    OTEL_EXPORTER_OTLP_HEADERS="authorization=Bearer%20configured")
            assert not server.requests
            print("PASS invalid authentication settings leave MCP available", flush=True)
            run_sdk(binary, RUNTAP_TELEMETRY_EXPORT="1", OTEL_EXPORTER_OTLP_ENDPOINT=base + "/otel//")
            check_traces([(path, body) for path, body in server.requests if path == "/otel/v1/traces"],
                         "/otel/v1/traces")
            server.requests.clear()
            run_sdk(binary, RUNTAP_TELEMETRY_EXPORT="1", OTEL_EXPORTER_OTLP_ENDPOINT=base + "/redirect")
            assert {path for path, _ in server.requests} == {
                "/redirect/v1/traces", "/redirect/v1/logs", "/redirect/v1/metrics",
            }
            print("PASS collector redirects were refused while the same MCP fixture succeeded", flush=True)
            server.requests.clear()
            run_sdk(binary, RUNTAP_TELEMETRY_EXPORT="1", RUNTAP_TRACE_HTTP="1",
                    RUNTAP_HTTP_TRACE_PROBE="1", OTEL_EXPORTER_OTLP_ENDPOINT=base)
            check_http_context([(path, body) for path, body in server.requests if path == "/v1/traces"])
        finally:
            server.shutdown()
            loop.join()


if __name__ == "__main__":
    main()
