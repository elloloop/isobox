# Upgrade Notes

## v0.2.0 — Opt-in OpenTelemetry Observability

`isobox` now supports opt-in OpenTelemetry logs, distributed traces, and metrics, alongside structured JSON stdout logging and a Prometheus `/metrics` scrape endpoint. All existing settings and API endpoints remain backward compatible, and OTLP export is **off by default**.

### New & Existing Settings

| Variable | Default | Description |
|---|---|---|
| `OTEL_SDK_DISABLED` | `false` | Disables all OTLP exports even if an endpoint is configured. |
| `OTEL_EXPORTER_OTLP_ENDPOINT` | unset (off) | Base `http://` or `https://` OTLP endpoint (appends `/v1/traces`, `/v1/metrics`, `/v1/logs` for `http/protobuf`). Embedded credentials, query strings, and fragments are rejected. |
| `OTEL_EXPORTER_OTLP_TRACES_ENDPOINT` | unset | Overrides base endpoint for traces (`http://` or `https://`). |
| `OTEL_EXPORTER_OTLP_METRICS_ENDPOINT` | unset | Overrides base endpoint for metrics (`http://` or `https://`). |
| `OTEL_EXPORTER_OTLP_LOGS_ENDPOINT` | unset | Overrides base endpoint for logs (`http://` or `https://`). |
| `OTEL_EXPORTER_OTLP_PROTOCOL` | `http/protobuf` | OTLP transport (`http/protobuf` or `grpc`). Per-signal `OTEL_EXPORTER_OTLP_{TRACES,METRICS,LOGS}_PROTOCOL` overrides this value. |
| `OTEL_EXPORTER_OTLP_HEADERS` | unset | Comma-separated `key=value` headers sent to OTLP collectors (and per-signal overrides). |
| `OTEL_TRACES_SAMPLER` | `parentbased_always_on` | Trace sampler (`always_on`, `always_off`, `traceidratio`, `parentbased_always_on`, `parentbased_always_off`, `parentbased_traceidratio`). |
| `OTEL_TRACES_SAMPLER_ARG` | unset (`1.0`) | Sampling ratio in `[0.0, 1.0]` for ratio samplers. |
| `OTEL_METRIC_EXPORT_INTERVAL` | `60000` (ms) | Periodic push interval for OTLP metrics (minimum `10` ms). |
| `OTEL_EXPORTER_OTLP_TIMEOUT` | `10000` (ms) | Export request timeout. |
| `OTEL_SERVICE_NAME` | `isobox` | OpenTelemetry `service.name` resource attribute. |
| `OTEL_SERVICE_VERSION` | `0.2.0` | OpenTelemetry `service.version` resource attribute. |
| `OTEL_LOG_LEVEL` | `info` | Default log level fallback when `RUST_LOG` is unset. Existing `RUST_LOG` takes precedence. |
| `ISOBOX_TRACE_TRUSTED_CALLERS` | unset (empty) | Comma-separated `x-calling-service` values permitted to continue an incoming `traceparent`. Unlisted callers receive a new trace linked to their `SpanContext`. |
| `ISOBOX_TRACE_ALL_CALLERS` | `false` | When `true`, trusts all callers' `traceparent` headers. |

### Structured Logs, Spans, and Metrics

- **JSON Logs (`stdout` + OTLP)**:
  - Finished request (`event="request"`): `method`, `result_code`, `duration_ms`, `trace_id`, `request_id`, sanitized `calling_service`, and hashed/opaque `verified_caller_ids`.
  - Refusal (`event="refusal"`): fixed `reason_code` (`missing_credentials`, `invalid_credentials`, `unsupported_language`, `test_case_download_failed`, `unauthorized`, `forbidden`, `not_found`, `invalid_request`).
  - Service fault (`event="request_error"`): sanitized internal `cause` (`execution_timeout`, `docker_execution_failed`, `workspace_io_failed`, `task_join_failed`, `internal_error`).
- **Traces**: Server spans per HTTP route and gRPC RPC (`trusted` join vs `untrusted` link), child spans for `auth.verify`, `cache.dedup_lookup`, `http.jwks_fetch`, `http.download_test_case` (injecting W3C `traceparent`), `executor.execute`, and `docker.run`.
- **Metrics (`/metrics` + OTLP push under identical names)**: `isobox_requests_total`, `isobox_request_duration_seconds`, `isobox_refusals_total`, `isobox_executions_total`, and `isobox_execution_duration_seconds` with bounded labels only.

### Safety & Privacy

- Dead collector export errors are throttled to at most one log line per minute per signal and never block or fail API traffic.
- OpenTelemetry providers flush within a bounded timeout (`5s`) on `SIGINT` shutdown.
- User source code, stdin/stdout/stderr, API keys, JWTs, emails, client IPs, and URL query strings are never recorded in telemetry logs, spans, or metric labels.
