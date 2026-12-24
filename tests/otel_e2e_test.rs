use std::collections::HashSet;
use std::fs;
use std::io::{BufRead, BufReader, Read};
use std::net::TcpListener;
use std::os::unix::fs::PermissionsExt;
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use actix_web::{web, App, HttpRequest, HttpResponse, HttpServer};
use flate2::read::GzDecoder;
use opentelemetry_proto::tonic::collector::logs::v1::{
    ExportLogsServiceRequest, ExportLogsServiceResponse,
};
use opentelemetry_proto::tonic::collector::metrics::v1::{
    ExportMetricsServiceRequest, ExportMetricsServiceResponse,
};
use opentelemetry_proto::tonic::collector::trace::v1::{
    ExportTraceServiceRequest, ExportTraceServiceResponse,
};
use opentelemetry_proto::tonic::trace::v1::status::StatusCode;
use prost_otlp::Message;
use tempfile::TempDir;

#[derive(Default)]
struct CollectorState {
    traces_raw: Vec<Vec<u8>>,
    metrics_raw: Vec<Vec<u8>>,
    logs_raw: Vec<Vec<u8>>,
    trace_reqs: Vec<ExportTraceServiceRequest>,
    metric_reqs: Vec<ExportMetricsServiceRequest>,
    log_reqs: Vec<ExportLogsServiceRequest>,
}

fn free_port() -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind ephemeral port");
    listener.local_addr().unwrap().port()
}

fn decode_body(req: &HttpRequest, body: &[u8]) -> Vec<u8> {
    let is_gzip = req
        .headers()
        .get("content-encoding")
        .and_then(|v| v.to_str().ok())
        .map(|s| s.eq_ignore_ascii_case("gzip"))
        .unwrap_or(false);
    if !is_gzip {
        return body.to_vec();
    }
    let mut decoder = GzDecoder::new(body);
    let mut out = Vec::new();
    decoder.read_to_end(&mut out).unwrap_or_default();
    out
}

async fn handle_traces(
    state: web::Data<Arc<Mutex<CollectorState>>>,
    req: HttpRequest,
    body: web::Bytes,
) -> HttpResponse {
    let raw = decode_body(&req, &body);
    if let Ok(decoded) = ExportTraceServiceRequest::decode(raw.as_slice()) {
        let mut guard = state.lock().unwrap();
        guard.traces_raw.push(raw);
        guard.trace_reqs.push(decoded);
    }
    HttpResponse::Ok()
        .content_type("application/x-protobuf")
        .body(ExportTraceServiceResponse::default().encode_to_vec())
}

async fn handle_metrics(
    state: web::Data<Arc<Mutex<CollectorState>>>,
    req: HttpRequest,
    body: web::Bytes,
) -> HttpResponse {
    let raw = decode_body(&req, &body);
    if let Ok(decoded) = ExportMetricsServiceRequest::decode(raw.as_slice()) {
        let mut guard = state.lock().unwrap();
        guard.metrics_raw.push(raw);
        guard.metric_reqs.push(decoded);
    }
    HttpResponse::Ok()
        .content_type("application/x-protobuf")
        .body(ExportMetricsServiceResponse::default().encode_to_vec())
}

async fn handle_logs(
    state: web::Data<Arc<Mutex<CollectorState>>>,
    req: HttpRequest,
    body: web::Bytes,
) -> HttpResponse {
    let raw = decode_body(&req, &body);
    if let Ok(decoded) = ExportLogsServiceRequest::decode(raw.as_slice()) {
        let mut guard = state.lock().unwrap();
        guard.logs_raw.push(raw);
        guard.log_reqs.push(decoded);
    }
    HttpResponse::Ok()
        .content_type("application/x-protobuf")
        .body(ExportLogsServiceResponse::default().encode_to_vec())
}

fn create_fake_docker_bin() -> TempDir {
    let dir = TempDir::new().expect("create temp bin dir");
    let script_path = dir.path().join("docker");
    let script = r#"#!/bin/sh
case "$1" in
  --version)
    echo "Docker version 24.0.0"
    exit 0
    ;;
  info)
    echo "Server Version: 24.0.0"
    exit 0
    ;;
  run)
    input="$(cat 2>/dev/null || true)"
    case "$input" in
      *SLEEP_TIMEOUT*)
        sleep 3
        exit 0
        ;;
    esac
    echo "ok_from_sandbox"
    exit 0
    ;;
esac
exit 0
"#;
    fs::write(&script_path, script).expect("write fake docker script");
    let mut perms = fs::metadata(&script_path).unwrap().permissions();
    perms.set_mode(0o755);
    fs::set_permissions(&script_path, perms).unwrap();
    dir
}

struct ChildGuard(Option<Child>);

impl Drop for ChildGuard {
    fn drop(&mut self) {
        if let Some(mut child) = self.0.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

async fn wait_for_health(client: &reqwest::Client, base_url: &str) {
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        if let Ok(resp) = client.get(format!("{base_url}/health")).send().await {
            if resp.status().is_success() {
                return;
            }
        }
        assert!(
            Instant::now() < deadline,
            "isobox server did not become healthy in time"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

fn parse_hex_16(hex_str: &str) -> Vec<u8> {
    (0..hex_str.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&hex_str[i..i + 2], 16).unwrap())
        .collect()
}

#[actix_web::test]
async fn otlp_e2e_succeed_refuse_fail_and_privacy() {
    let collector_state = Arc::new(Mutex::new(CollectorState::default()));
    let collector_port = free_port();
    let collector_state_data = web::Data::new(Arc::clone(&collector_state));
    let collector_srv = HttpServer::new(move || {
        App::new()
            .app_data(collector_state_data.clone())
            .route("/v1/traces", web::post().to(handle_traces))
            .route("/v1/metrics", web::post().to(handle_metrics))
            .route("/v1/logs", web::post().to(handle_logs))
    })
    .bind(("127.0.0.1", collector_port))
    .expect("bind collector")
    .run();
    let _collector_handle = tokio::spawn(collector_srv);

    // Fake test-case HTTP server capturing outbound traceparent and returning 500.
    let outbound_traceparents = Arc::new(Mutex::new(Vec::<String>::new()));
    let outbound_tp_data = web::Data::new(Arc::clone(&outbound_traceparents));
    let target_port = free_port();
    let target_srv = HttpServer::new(move || {
        let tp_data = outbound_tp_data.clone();
        App::new().route(
            "/case",
            web::get().to(move |req: HttpRequest| {
                let tp_data = tp_data.clone();
                async move {
                    if let Some(tp) = req
                        .headers()
                        .get("traceparent")
                        .and_then(|v| v.to_str().ok())
                    {
                        tp_data.lock().unwrap().push(tp.to_string());
                    }
                    HttpResponse::InternalServerError().body("secret-upstream-case-error")
                }
            }),
        )
    })
    .bind(("127.0.0.1", target_port))
    .expect("bind fake test-url server")
    .run();
    let _target_handle = tokio::spawn(target_srv);

    let fake_bin = create_fake_docker_bin();
    let orig_path = std::env::var("PATH").unwrap_or_default();
    let test_path = format!("{}:{orig_path}", fake_bin.path().display());

    let http_port = free_port();
    let grpc_port = free_port();
    let api_secret = "secret-api-key-123";

    let mut cmd = Command::new(env!("CARGO_BIN_EXE_isobox"));
    cmd.env("PATH", &test_path)
        .env("PORT", http_port.to_string())
        .env("GRPC_PORT", grpc_port.to_string())
        .env("AUTH_TYPE", "apikey")
        .env("API_KEYS", api_secret)
        .env(
            "OTEL_EXPORTER_OTLP_ENDPOINT",
            format!("http://127.0.0.1:{collector_port}"),
        )
        .env("OTEL_EXPORTER_OTLP_PROTOCOL", "http/protobuf")
        .env("OTEL_METRIC_EXPORT_INTERVAL", "200")
        .env("ISOBOX_TRACE_TRUSTED_CALLERS", "trusted-gateway")
        .env("RUST_LOG", "info")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    let mut child = cmd.spawn().expect("spawn isobox binary");
    let stdout = child.stdout.take().expect("capture stdout");
    let stdout_lines = Arc::new(Mutex::new(Vec::<String>::new()));
    let lines_sink = Arc::clone(&stdout_lines);
    let reader_handle = std::thread::spawn(move || {
        let reader = BufReader::new(stdout);
        for line in reader.lines().map_while(Result::ok) {
            lines_sink.lock().unwrap().push(line);
        }
    });
    let mut guard = ChildGuard(Some(child));

    let base_url = format!("http://127.0.0.1:{http_port}");
    let client = reqwest::Client::new();
    wait_for_health(&client, &base_url).await;

    let trusted_trace = "4bf92f3577b34da6a3ce929d0e0e4736";
    let untrusted_trace = "aaaa2f3577b34da6a3ce929d0e0e9999";

    // 1. Succeed (trusted caller trace join + hashed verified_caller_ids + execution span/metrics).
    let ok_resp = client
        .post(format!("{base_url}/api/v1/execute"))
        .header("X-API-Key", api_secret)
        .header("x-calling-service", "trusted-gateway")
        .header("x-request-id", "req-succeed-1")
        .header(
            "traceparent",
            format!("00-{trusted_trace}-00f067aa0ba902b7-01"),
        )
        .json(&serde_json::json!({
            "language": "python",
            "code": "print('alice@example.com 555-0199 secret_code_payload')"
        }))
        .send()
        .await
        .expect("succeed execute request");
    assert_eq!(ok_resp.status().as_u16(), 200);

    // 2. Cache lookup child span check (/admin/dedup/stats).
    let dedup_resp = client
        .get(format!("{base_url}/admin/dedup/stats"))
        .header("x-request-id", "req-dedup-1")
        .send()
        .await
        .expect("dedup request");
    assert_eq!(dedup_resp.status().as_u16(), 200);

    // 3. Refused: missing API key -> 401.
    let refused_key_resp = client
        .post(format!("{base_url}/api/v1/execute"))
        .header("x-calling-service", "alice@example.com")
        .header("x-request-id", "req-refuse-key")
        .json(&serde_json::json!({
            "language": "python",
            "code": "print('hi')"
        }))
        .send()
        .await
        .expect("missing key request");
    assert_eq!(refused_key_resp.status().as_u16(), 401);

    // 4. Refused: untrusted caller -> new trace linked + outbound test-url download span failing cleanly.
    let refused_url_resp = client
        .post(format!("{base_url}/api/v1/execute/test-urls"))
        .header("X-API-Key", api_secret)
        .header("x-calling-service", "external-client")
        .header("x-request-id", "req-refuse-url")
        .header("traceparent", format!("00-{untrusted_trace}-11f067aa0ba902b7-01"))
        .json(&serde_json::json!({
            "language": "python",
            "code": "print(input())",
            "test_urls": [{"name": "t1", "url": format!("http://127.0.0.1:{target_port}/case?token=secret-url-token")}]
        }))
        .send()
        .await
        .expect("test-urls request");
    assert_eq!(refused_url_resp.status().as_u16(), 400);

    // 5. Refused: unsupported language.
    let refused_lang_resp = client
        .post(format!("{base_url}/api/v1/execute"))
        .header("X-API-Key", api_secret)
        .header("x-request-id", "req-refuse-lang")
        .json(&serde_json::json!({
            "language": "unsupported_secret_lang",
            "code": "secret_code_payload"
        }))
        .send()
        .await
        .expect("unsupported language request");
    assert_eq!(refused_lang_resp.status().as_u16(), 500);

    // 6. Fail (internal fault): execution timeout -> 500 + request_error.
    let fail_resp = client
        .post(format!("{base_url}/api/v1/execute/test-cases"))
        .header("X-API-Key", api_secret)
        .header("x-request-id", "req-fail-timeout")
        .json(&serde_json::json!({
            "language": "python",
            "code": "print(input())",
            "test_cases": [{"name": "slow", "input": "SLEEP_TIMEOUT", "timeout_seconds": 1}]
        }))
        .send()
        .await
        .expect("fail timeout request");
    assert_eq!(fail_resp.status().as_u16(), 500);

    // 7. Scrape /metrics before shutdown and check Prometheus exposition names.
    let prom_body = client
        .get(format!("{base_url}/metrics"))
        .send()
        .await
        .expect("metrics scrape")
        .text()
        .await
        .unwrap();
    for expected in [
        "isobox_requests_total{",
        "isobox_request_duration_seconds_count{",
        "isobox_refusals_total{",
        "isobox_executions_total{language=\"python\",outcome=\"success\"} 1",
        "isobox_executions_total{language=\"python\",outcome=\"timeout\"} 1",
        "isobox_executions_total{language=\"unsupported\",outcome=\"unsupported_language\"} 1",
    ] {
        assert!(
            prom_body.contains(expected),
            "Prometheus /metrics missing {expected}:\n{prom_body}"
        );
    }
    assert!(
        !prom_body.contains("unsupported_secret_lang"),
        "/metrics leaked unregistered language label"
    );
    assert!(!prom_body.contains(api_secret), "/metrics leaked API key");

    // Gracefully signal shutdown to trigger bounded OTLP flush.
    let pid = guard.0.as_ref().unwrap().id();
    let _ = Command::new("kill")
        .args(["-INT", &pid.to_string()])
        .status();
    let exit_status = guard
        .0
        .take()
        .unwrap()
        .wait()
        .expect("wait for isobox exit");
    assert!(
        exit_status.success(),
        "expected clean shutdown exit, got {exit_status}"
    );
    let _ = reader_handle.join();

    // Check stdout JSON log events.
    let lines = stdout_lines.lock().unwrap().clone();
    let mut events = Vec::<serde_json::Value>::new();
    for line in &lines {
        if let Ok(v) = serde_json::from_str::<serde_json::Value>(line) {
            events.push(v);
        }
    }
    assert!(
        !events.is_empty(),
        "expected JSON lines on stdout, got: {lines:?}"
    );

    let ok_req_log = events
        .iter()
        .find(|e| {
            e.get("event").and_then(|v| v.as_str()) == Some("request")
                && e.get("request_id").and_then(|v| v.as_str()) == Some("req-succeed-1")
        })
        .expect("missing req-succeed-1 request JSON log");
    assert_eq!(ok_req_log["method"], "POST /api/v1/execute");
    assert_eq!(ok_req_log["result_code"], "200");
    assert_eq!(ok_req_log["trace_id"], trusted_trace);
    assert_eq!(ok_req_log["calling_service"], "trusted-gateway");
    let callers = ok_req_log["verified_caller_ids"].as_str().unwrap_or("");
    assert!(
        callers.starts_with("apikey:"),
        "expected hashed apikey caller id, got {callers}"
    );
    assert!(
        !callers.contains(api_secret),
        "raw API key leaked in verified_caller_ids"
    );

    let refused_reasons: HashSet<String> = events
        .iter()
        .filter(|e| e.get("event").and_then(|v| v.as_str()) == Some("refusal"))
        .filter_map(|e| {
            e.get("reason_code")
                .and_then(|v| v.as_str())
                .map(str::to_string)
        })
        .collect();
    for reason in [
        "missing_credentials",
        "test_case_download_failed",
        "unsupported_language",
    ] {
        assert!(
            refused_reasons.contains(reason),
            "missing refusal reason '{reason}' in {refused_reasons:?}"
        );
    }

    let err_log = events
        .iter()
        .find(|e| e.get("event").and_then(|v| v.as_str()) == Some("request_error"))
        .expect("missing request_error JSON log");
    assert_eq!(err_log["cause"], "execution_timeout");

    // Check sanitized header rejection for PII calling_service.
    let refused_key_log = events
        .iter()
        .find(|e| {
            e.get("event").and_then(|v| v.as_str()) == Some("request")
                && e.get("request_id").and_then(|v| v.as_str()) == Some("req-refuse-key")
        })
        .expect("missing req-refuse-key request log");
    assert_eq!(refused_key_log["calling_service"], "unknown");

    // Check outbound traceparent injection to test-url server.
    assert!(
        !outbound_traceparents.lock().unwrap().is_empty(),
        "expected outbound HTTP call to carry traceparent header"
    );

    // Check exported OTLP traces, metrics, and logs.
    let state = collector_state.lock().unwrap();
    let all_spans: Vec<_> = state
        .trace_reqs
        .iter()
        .flat_map(|r| r.resource_spans.iter())
        .flat_map(|rs| rs.scope_spans.iter())
        .flat_map(|ss| ss.spans.iter())
        .collect();
    let span_names: Vec<&str> = all_spans.iter().map(|s| s.name.as_str()).collect();
    for expected_span in [
        "POST /api/v1/execute",
        "auth.verify",
        "executor.execute",
        "docker.run",
        "cache.dedup_lookup",
        "http.download_test_case",
    ] {
        assert!(
            span_names.contains(&expected_span),
            "missing span {expected_span} in {span_names:?}"
        );
    }

    // Trusted caller joined trace vs untrusted linked new trace.
    let trusted_bytes = parse_hex_16(trusted_trace);
    let untrusted_bytes = parse_hex_16(untrusted_trace);
    assert!(
        all_spans
            .iter()
            .any(|s| s.name == "POST /api/v1/execute" && s.trace_id == trusted_bytes),
        "trusted request did not join caller trace"
    );
    let untrusted_span = all_spans
        .iter()
        .find(|s| s.name == "POST /api/v1/execute/test-urls")
        .expect("missing untrusted test-urls span");
    assert_ne!(
        untrusted_span.trace_id, untrusted_bytes,
        "untrusted caller must not join trace"
    );
    assert!(
        untrusted_span
            .links
            .iter()
            .any(|l| l.trace_id == untrusted_bytes),
        "untrusted caller span missing link to remote trace"
    );

    // Failing 500 timeout span has ERROR status.
    assert!(
        all_spans.iter().any(|s| {
            s.name == "POST /api/v1/execute/test-cases"
                && s.status.as_ref().map(|st| st.code) == Some(StatusCode::Error as i32)
        }),
        "missing ERROR status on failing test-cases span"
    );

    // Exported OTLP metric names match /metrics.
    let otlp_metric_names: HashSet<String> = state
        .metric_reqs
        .iter()
        .flat_map(|r| r.resource_metrics.iter())
        .flat_map(|rm| rm.scope_metrics.iter())
        .flat_map(|sm| sm.metrics.iter())
        .map(|m| m.name.clone())
        .collect();
    for expected in [
        "isobox_requests_total",
        "isobox_request_duration_seconds",
        "isobox_refusals_total",
        "isobox_executions_total",
        "isobox_execution_duration_seconds",
    ] {
        assert!(
            otlp_metric_names.contains(expected),
            "missing OTLP metric {expected} in {otlp_metric_names:?}"
        );
    }

    // Exported OTLP logs contain request, refusal, and request_error.
    let otlp_log_count: usize = state
        .log_reqs
        .iter()
        .flat_map(|r| r.resource_logs.iter())
        .flat_map(|rl| rl.scope_logs.iter())
        .map(|sl| sl.log_records.len())
        .sum();
    assert!(
        otlp_log_count >= 5,
        "expected OTLP log records, got {otlp_log_count}"
    );

    // Privacy check across all structured event JSONs + raw OTLP payloads.
    let combined_events: String = events
        .iter()
        .filter(|e| e.get("event").is_some())
        .map(|e| e.to_string())
        .collect::<Vec<_>>()
        .join("\n");
    let combined_otlp = format!(
        "{}\n{}\n{}",
        String::from_utf8_lossy(&state.traces_raw.concat()),
        String::from_utf8_lossy(&state.metrics_raw.concat()),
        String::from_utf8_lossy(&state.logs_raw.concat())
    );
    for forbidden in [
        api_secret,
        "alice@example.com",
        "555-0199",
        "secret_code_payload",
        "secret-url-token",
        "SLEEP_TIMEOUT",
        "unsupported_secret_lang",
        "secret-upstream-case-error",
    ] {
        assert!(
            !combined_events.contains(forbidden),
            "structured JSON log leaked forbidden string {forbidden}: {combined_events}"
        );
        assert!(
            !combined_otlp.contains(forbidden),
            "OTLP export leaked forbidden string {forbidden}"
        );
    }
}

#[actix_web::test]
async fn opt_in_off_by_default_works_without_collector() {
    let fake_bin = create_fake_docker_bin();
    let orig_path = std::env::var("PATH").unwrap_or_default();
    let test_path = format!("{}:{orig_path}", fake_bin.path().display());

    let http_port = free_port();
    let grpc_port = free_port();
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_isobox"));
    cmd.env("PATH", &test_path)
        .env("PORT", http_port.to_string())
        .env("GRPC_PORT", grpc_port.to_string())
        .env("AUTH_TYPE", "none")
        .env_remove("OTEL_EXPORTER_OTLP_ENDPOINT")
        .env_remove("OTEL_EXPORTER_OTLP_TRACES_ENDPOINT")
        .env_remove("OTEL_EXPORTER_OTLP_METRICS_ENDPOINT")
        .env_remove("OTEL_EXPORTER_OTLP_LOGS_ENDPOINT")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    let child = cmd.spawn().expect("spawn isobox binary");
    let mut guard = ChildGuard(Some(child));
    let base_url = format!("http://127.0.0.1:{http_port}");
    let client = reqwest::Client::new();
    wait_for_health(&client, &base_url).await;

    let ok_resp = client
        .post(format!("{base_url}/api/v1/execute"))
        .json(&serde_json::json!({ "language": "python", "code": "print(1)" }))
        .send()
        .await
        .unwrap();
    assert_eq!(ok_resp.status().as_u16(), 200);

    let pid = guard.0.as_ref().unwrap().id();
    let _ = Command::new("kill")
        .args(["-INT", &pid.to_string()])
        .status();
    let status = guard.0.take().unwrap().wait().unwrap();
    assert!(status.success());
}
