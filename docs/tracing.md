# Inspect and export tool traces

## Inspect instance activity

As the operator, open **Activity → Instance activity**. Search by app ID,
outcome, time range, run reference, or 32-character OTLP trace ID. The caller
filter accepts a user ID, `me`, or `shared` for runs without a personal caller.

Each search shows up to 100 matches from the last seven days. Open **Inspect
trace** to see the app build and capability timings. **My activity** shows
the runs available to your login.

Open **Activity → Diagnostics** to inspect request traces and diagnostic
logs as the instance operator. Runtap keeps sampled dashboard API and MCP
request spans in the Activity store by default. They show the HTTP method,
router template, status, duration, and parent span when present. Follow a
request's **Trace** link, then choose **Matching tool runs** to see its native
tool calls.

**Diagnostic logs** shows HTTP warnings and errors, cancelled requests,
and native tool completions. Search by an exact trace ID or browse recent
events. Logs show status and outcome instead of request values and error
bodies. Retained diagnostics omit raw paths, request headers and queries,
tool arguments and results, user and credential details.

The instance profile keeps roughly 2,000 request spans, 128 rejected
requests, and up to 1,000 native invocation records from the last seven
days. Capture is best effort under load. A normal redeploy with the same
profile keeps them.

## Query a profile from the terminal

Run diagnostics as the OS user that owns the existing private profile. The command reads the same SQLite Activity store as the dashboard and emits JSON. You can query an active or stopped profile. SQLite may create WAL coordination files during a read. The query leaves Activity records unchanged.

```sh
runtap --profile /path/to/profile diagnostics health
runtap --profile /path/to/profile diagnostics traces --hours 24 --limit 20 --app ledger
runtap --profile /path/to/profile diagnostics trace "$run_reference"
runtap --profile /path/to/profile diagnostics requests --reference "$trace_id"
runtap --profile /path/to/profile diagnostics logs --reference "$trace_id"
```

For running self-hosted instances, find the `runtap` container by its Compose
service label and use its name in `docker exec`. The command runs as the service
user and uses the container's configured profile.

```sh
sudo docker ps --filter label=com.docker.compose.service=runtap --format '{{.Names}}'
sudo docker exec "$container_name" runtap diagnostics health
```

`health` checks whether the Activity store can be read. `traces` defaults to the last hour and 20 runs. The maximums are seven days and 100 runs. Use `--reference` to search by a full run reference or a 32-character OTLP trace ID. One trace ID may group several runs. Give `trace` a full 64-character run reference from the list to inspect build and capability timings.

The CLI reports run metadata, a generic caller category, and capability spans. User IDs, connected accounts, job IDs, tool inputs and results stay out of its output.

`requests` and `logs` default to the last hour and 20 records. Both accept
`--hours`, `--limit`, and an optional exact 32-character `--reference`.
These commands query local retention with or without OTLP export.

## Export to a collector

Enable traces, logs, and metrics before starting the local daemon. Runtap sends
redacted telemetry using OTLP over HTTP with JSON encoding. [OpenTelemetry transport](https://opentelemetry.io/docs/specs/otlp/#otlphttp)

```sh
export RUNTAP_TELEMETRY_EXPORT=1
export OTEL_EXPORTER_OTLP_ENDPOINT=https://collector.example
```

For a self-hosted instance, set the same variables without `export` in
`/srv/runtap/runtap.env`, then run `sudo ./runtap-host start` from the extracted Linux release directory.
[Self-host configuration](../SELF-HOST.md)

Runtap appends `/v1/traces`, `/v1/logs`, and `/v1/metrics` to the collector's base URL. Set the collector's OTLP HTTP receiver to accept all three signals. A local collector can use `http://127.0.0.1:4318`. If you set `OTEL_EXPORTER_OTLP_PROTOCOL`, use `http/json`.

Use an HTTPS endpoint to configure authentication with `OTEL_EXPORTER_OTLP_HEADERS`. Separate header pairs with commas and percent-encode spaces and commas inside values. The headers go to the same collector for every signal. [OpenTelemetry exporter settings](https://opentelemetry.io/docs/specs/otel/protocol/exporter/#configuration-options)

Tool spans include the app and tool IDs, the active app version, invocation source and outcome, and capability timings. The export excludes user and account IDs, scheduled run IDs, credentials, request destinations, arguments and results. For a tool run outside an exported HTTP trace, the first 32 hex characters of its Activity run ID are its exported trace ID.

To include HTTP server spans, set `RUNTAP_TRACE_HTTP=1`. Each span records the method, router template, response status, and duration through response headers. Runtap excludes raw paths, query strings, bodies and headers. A valid sampled [W3C traceparent](https://www.w3.org/TR/trace-context/#traceparent-header) supplies the trace and parent IDs. A native tool invoked directly by the dashboard or MCP joins that HTTP trace. Unsampled requests, work executed after approval, and scheduled work still export tool spans with their own trace IDs.

Logs report when telemetry starts and when a tool run finishes. Tool records carry the invocation source, outcome, and duration. Metrics export `runtap.tool.runs` and the `runtap.tool.duration` histogram as 30-second deltas grouped by invocation source and outcome. A random identifier separates daemon metric streams. Logs and metrics omit app and tool names, run and user identifiers, inputs, outputs, credentials, and provider URLs.

Activity and Diagnostics stay available during collector or configuration
failures. Runtap gives tool spans priority over HTTP spans when export queues
fill. Look for export warnings in the container log or the output of `runtap serve`.
