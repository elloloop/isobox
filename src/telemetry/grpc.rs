use std::future::Future;
use std::sync::Arc;
use std::time::Instant;

use tonic::metadata::MetadataMap;
use tonic::{Code, Response, Status};
use tracing::Instrument;

use super::config::TelemetryConfig;
use super::metrics::TelemetryMetrics;
use super::request::{finish_request, start_request_span, with_request_telemetry};

const PROPAGATION_META: [&str; 5] = [
    "traceparent",
    "tracestate",
    "baggage",
    "x-calling-service",
    "x-request-id",
];

fn extract_safe_metadata(meta: &MetadataMap) -> Vec<(String, String)> {
    let mut out = Vec::new();
    for key in PROPAGATION_META {
        if let Some(val) = meta.get(key).and_then(|v| v.to_str().ok()) {
            out.push((key.to_string(), val.to_string()));
        }
    }
    out
}

fn grpc_code_label(code: Code) -> &'static str {
    match code {
        Code::Ok => "OK",
        Code::Cancelled => "CANCELLED",
        Code::Unknown => "UNKNOWN",
        Code::InvalidArgument => "INVALID_ARGUMENT",
        Code::DeadlineExceeded => "DEADLINE_EXCEEDED",
        Code::NotFound => "NOT_FOUND",
        Code::AlreadyExists => "ALREADY_EXISTS",
        Code::PermissionDenied => "PERMISSION_DENIED",
        Code::ResourceExhausted => "RESOURCE_EXHAUSTED",
        Code::FailedPrecondition => "FAILED_PRECONDITION",
        Code::Aborted => "ABORTED",
        Code::OutOfRange => "OUT_OF_RANGE",
        Code::Unimplemented => "UNIMPLEMENTED",
        Code::Internal => "INTERNAL",
        Code::Unavailable => "UNAVAILABLE",
        Code::DataLoss => "DATA_LOSS",
        Code::Unauthenticated => "UNAUTHENTICATED",
    }
}

fn default_grpc_refusal(code: Code) -> Option<&'static str> {
    match code {
        Code::Unauthenticated => Some("unauthorized"),
        Code::PermissionDenied => Some("forbidden"),
        Code::InvalidArgument => Some("invalid_request"),
        Code::NotFound => Some("not_found"),
        _ => None,
    }
}

fn is_grpc_server_fault(code: Code) -> bool {
    matches!(
        code,
        Code::Internal
            | Code::Unavailable
            | Code::Unknown
            | Code::DataLoss
            | Code::DeadlineExceeded
    )
}

#[allow(clippy::result_large_err)]
pub async fn trace_grpc_request<T, F>(
    config: &TelemetryConfig,
    metrics: Option<&Arc<TelemetryMetrics>>,
    rpc_method: &str,
    metadata: &MetadataMap,
    fut: F,
) -> Result<Response<T>, Status>
where
    F: Future<Output = Result<Response<T>, Status>>,
{
    let start = Instant::now();
    let headers = extract_safe_metadata(metadata);
    let (span, req_tel) = start_request_span(config, "grpc", rpc_method, &headers);
    let span_for_logs = span.clone();
    let metrics = metrics.map(Arc::clone);

    with_request_telemetry(
        req_tel.clone(),
        async move {
            let res = fut.await;
            let elapsed_secs = start.elapsed().as_secs_f64();
            let duration_ms = elapsed_secs * 1000.0;
            match res {
                Ok(resp) => {
                    if let Some(ref m) = metrics {
                        m.record_request("grpc", rpc_method, "OK", elapsed_secs);
                    }
                    if let Some(reason) =
                        finish_request(&span_for_logs, &req_tel, "OK", duration_ms, None, false)
                    {
                        if let Some(ref m) = metrics {
                            m.record_refusal("grpc", rpc_method, reason);
                        }
                    }
                    Ok(resp)
                }
                Err(status) => {
                    let code = status.code();
                    let label = grpc_code_label(code);
                    if let Some(ref m) = metrics {
                        m.record_request("grpc", rpc_method, label, elapsed_secs);
                    }
                    if let Some(reason) = finish_request(
                        &span_for_logs,
                        &req_tel,
                        label,
                        duration_ms,
                        default_grpc_refusal(code),
                        is_grpc_server_fault(code),
                    ) {
                        if let Some(ref m) = metrics {
                            m.record_refusal("grpc", rpc_method, reason);
                        }
                    }
                    Err(status)
                }
            }
        }
        .instrument(span),
    )
    .await
}
