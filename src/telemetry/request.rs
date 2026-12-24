use std::sync::{Arc, Mutex};

use opentelemetry::propagation::{Extractor, Injector};
use opentelemetry::trace::TraceContextExt;
use opentelemetry::{global, Context};
use sha2::{Digest, Sha256};
use tracing_opentelemetry::OpenTelemetrySpanExt;
use uuid::Uuid;

use super::config::TelemetryConfig;

const MAX_IDENTIFIER_LEN: usize = 64;

tokio::task_local! {
    static CURRENT_REQUEST: RequestTelemetry;
}

#[derive(Debug, Default)]
struct RequestTelemetryInner {
    method: String,
    request_id: String,
    calling_service: String,
    trace_id: String,
    verified_caller_ids: Vec<String>,
    refusal_reason: Option<&'static str>,
    error_cause: Option<String>,
}

#[derive(Clone, Debug)]
pub struct RequestTelemetry {
    inner: Arc<Mutex<RequestTelemetryInner>>,
}

impl RequestTelemetry {
    pub fn trace_id(&self) -> String {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .trace_id
            .clone()
    }

    pub fn request_id(&self) -> String {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .request_id
            .clone()
    }

    pub fn calling_service(&self) -> String {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .calling_service
            .clone()
    }

    pub fn record_verified_caller_id(&self, id: &str) {
        let safe = sanitize_caller_sub(id);
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if !guard.verified_caller_ids.contains(&safe) {
            guard.verified_caller_ids.push(safe);
        }
    }

    pub fn record_verified_caller_secret(&self, kind: &str, secret: &str) {
        let hashed = hash_caller_secret(kind, secret);
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if !guard.verified_caller_ids.contains(&hashed) {
            guard.verified_caller_ids.push(hashed);
        }
    }

    pub fn record_refusal(&self, reason_code: &'static str) {
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        guard.refusal_reason = Some(reason_code);
    }

    pub fn record_error(&self, cause: &str) {
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        guard.error_cause = Some(sanitize_cause(cause));
    }
}

pub async fn with_request_telemetry<F, R>(telemetry: RequestTelemetry, fut: F) -> R
where
    F: std::future::Future<Output = R>,
{
    CURRENT_REQUEST.scope(telemetry, fut).await
}

pub fn record_verified_caller_id(id: &str) {
    let _ = CURRENT_REQUEST.try_with(|t| t.record_verified_caller_id(id));
}

pub fn record_verified_caller_secret(kind: &str, secret: &str) {
    let _ = CURRENT_REQUEST.try_with(|t| t.record_verified_caller_secret(kind, secret));
}

pub fn record_refusal(reason_code: &'static str) {
    let _ = CURRENT_REQUEST.try_with(|t| t.record_refusal(reason_code));
}

pub fn record_error(cause: &str) {
    let _ = CURRENT_REQUEST.try_with(|t| t.record_error(cause));
}

pub fn hash_caller_secret(kind: &str, secret: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(secret.as_bytes());
    let digest = hasher.finalize();
    let encoded = hex::encode(digest);
    format!("{kind}:{}", &encoded[..12])
}

pub fn sanitize_caller_sub(sub: &str) -> String {
    let trimmed = sub.trim();
    if is_safe_identifier(trimmed) {
        format!("sub:{trimmed}")
    } else {
        hash_caller_secret("sub_sha256", trimmed)
    }
}

pub fn sanitize_identifier(raw: Option<&str>, fallback: &str) -> String {
    match raw.map(str::trim) {
        Some(val) if is_safe_identifier(val) => val.to_string(),
        _ => fallback.to_string(),
    }
}

fn is_safe_identifier(val: &str) -> bool {
    !val.is_empty()
        && val.len() <= MAX_IDENTIFIER_LEN
        && val
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
}

pub fn sanitize_url_label(raw: &str) -> String {
    match url::Url::parse(raw.trim()) {
        Ok(u) => {
            let host = u.host_str().unwrap_or("unknown");
            match u.port() {
                Some(port) => format!("{}://{host}:{port}{}", u.scheme(), u.path()),
                None => format!("{}://{host}{}", u.scheme(), u.path()),
            }
        }
        Err(_) => "invalid_url".to_string(),
    }
}

pub fn sanitize_cause(raw: &str) -> String {
    let clean: String = raw
        .chars()
        .take(128)
        .map(|c| if c.is_ascii_control() { ' ' } else { c })
        .collect();
    if clean.trim().is_empty() {
        "internal_error".to_string()
    } else {
        clean.trim().to_string()
    }
}

pub struct HeaderPairsExtractor<'a>(pub &'a [(String, String)]);

impl Extractor for HeaderPairsExtractor<'_> {
    fn get(&self, key: &str) -> Option<&str> {
        self.0
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(key))
            .map(|(_, v)| v.as_str())
    }

    fn keys(&self) -> Vec<&str> {
        self.0.iter().map(|(k, _)| k.as_str()).collect()
    }
}

struct ReqwestHeaderInjector<'a>(&'a mut reqwest::header::HeaderMap);

impl Injector for ReqwestHeaderInjector<'_> {
    fn set(&mut self, key: &str, value: String) {
        if let (Ok(name), Ok(val)) = (
            reqwest::header::HeaderName::from_bytes(key.as_bytes()),
            reqwest::header::HeaderValue::from_str(&value),
        ) {
            self.0.insert(name, val);
        }
    }
}

pub fn inject_reqwest_headers(headers: &mut reqwest::header::HeaderMap) {
    let cx = tracing::Span::current().context();
    global::get_text_map_propagator(|propagator| {
        propagator.inject_context(&cx, &mut ReqwestHeaderInjector(headers));
    });
}

fn find_header<'a>(headers: &'a [(String, String)], name: &str) -> Option<&'a str> {
    headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case(name))
        .map(|(_, v)| v.as_str())
}

pub fn start_request_span(
    config: &TelemetryConfig,
    protocol: &str,
    method: &str,
    propagation_headers: &[(String, String)],
) -> (tracing::Span, RequestTelemetry) {
    let calling_service = sanitize_identifier(
        find_header(propagation_headers, "x-calling-service"),
        "unknown",
    );
    let fallback_req_id = Uuid::new_v4().to_string();
    let request_id = sanitize_identifier(
        find_header(propagation_headers, "x-request-id"),
        &fallback_req_id,
    );

    let parent_cx = global::get_text_map_propagator(|propagator| {
        propagator.extract(&HeaderPairsExtractor(propagation_headers))
    });
    let remote_sc = parent_cx.span().span_context().clone();
    let trusted = config.is_trusted_caller(&calling_service);

    let span = tracing::info_span!(
        target: "isobox_otel::request",
        "request",
        otel.name = %method,
        otel.kind = "server",
        rpc.system = %protocol,
        isobox.method = %method,
        isobox.calling_service = %calling_service,
        isobox.request_id = %request_id,
        isobox.trusted_caller = trusted,
        refusal.reason_code = tracing::field::Empty,
        error.type = tracing::field::Empty,
        otel.status_code = tracing::field::Empty,
    );

    if remote_sc.is_valid() {
        if trusted {
            let _ = span.set_parent(parent_cx);
        } else {
            let _ = span.set_parent(Context::new());
            span.add_link(remote_sc);
        }
    }

    let otel_cx = span.context();
    let sc = otel_cx.span().span_context().clone();
    let trace_id = if sc.is_valid() {
        sc.trace_id().to_string()
    } else {
        Uuid::new_v4().as_simple().to_string()
    };

    let telemetry = RequestTelemetry {
        inner: Arc::new(Mutex::new(RequestTelemetryInner {
            method: method.to_string(),
            request_id,
            calling_service,
            trace_id,
            verified_caller_ids: Vec::new(),
            refusal_reason: None,
            error_cause: None,
        })),
    };

    (span, telemetry)
}

pub fn finish_request(
    span: &tracing::Span,
    state: &RequestTelemetry,
    result_code: &str,
    duration_ms: f64,
    fallback_refusal: Option<&'static str>,
    is_server_fault: bool,
) -> Option<&'static str> {
    let (
        method,
        request_id,
        calling_service,
        trace_id,
        verified_callers_csv,
        explicit_refusal,
        explicit_cause,
    ) = {
        let guard = state.inner.lock().unwrap_or_else(|e| e.into_inner());
        (
            guard.method.clone(),
            guard.request_id.clone(),
            guard.calling_service.clone(),
            guard.trace_id.clone(),
            guard.verified_caller_ids.join(","),
            guard.refusal_reason,
            guard.error_cause.clone(),
        )
    };

    let refusal = explicit_refusal.or(if is_server_fault {
        None
    } else {
        fallback_refusal
    });

    if let Some(reason) = refusal {
        span.record("refusal.reason_code", reason);
        tracing::warn!(
            target: "isobox_otel::audit",
            event = "refusal",
            reason_code = %reason,
            method = %method,
            result_code = %result_code,
            trace_id = %trace_id,
            request_id = %request_id,
            calling_service = %calling_service,
            verified_caller_ids = %verified_callers_csv,
            "request refused"
        );
    } else if is_server_fault || explicit_cause.is_some() {
        let cause = explicit_cause.unwrap_or_else(|| "internal_error".to_string());
        span.record("error.type", "internal_error");
        span.record("otel.status_code", "ERROR");
        tracing::error!(
            target: "isobox_otel::audit",
            event = "request_error",
            cause = %cause,
            method = %method,
            result_code = %result_code,
            trace_id = %trace_id,
            request_id = %request_id,
            calling_service = %calling_service,
            verified_caller_ids = %verified_callers_csv,
            "service request failed"
        );
    }

    tracing::info!(
        target: "isobox_otel::access",
        event = "request",
        method = %method,
        result_code = %result_code,
        duration_ms = duration_ms,
        trace_id = %trace_id,
        request_id = %request_id,
        calling_service = %calling_service,
        verified_caller_ids = %verified_callers_csv,
        "request finished"
    );

    refusal
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitize_identifier_rejects_free_text_and_emails() {
        assert_eq!(
            sanitize_identifier(Some("gateway-1"), "unknown"),
            "gateway-1"
        );
        assert_eq!(
            sanitize_identifier(Some("alice@example.com"), "unknown"),
            "unknown"
        );
        assert_eq!(
            sanitize_identifier(Some("free text spaces"), "unknown"),
            "unknown"
        );
        assert_eq!(sanitize_identifier(None, "unknown"), "unknown");
    }

    #[test]
    fn caller_secret_is_hashed_never_plain() {
        let hashed = hash_caller_secret("apikey", "my-secret-key-123");
        assert!(hashed.starts_with("apikey:"));
        assert!(!hashed.contains("my-secret-key-123"));
        assert_eq!(hashed.len(), "apikey:".len() + 12);
    }

    #[test]
    fn sanitize_url_strips_query_fragment_and_userinfo() {
        assert_eq!(
            sanitize_url_label("https://user:pass@tests.example.com:8443/case/1?token=abc#sec"),
            "https://tests.example.com:8443/case/1"
        );
    }

    #[test]
    fn trace_propagation_joins_trusted_and_links_untrusted() {
        use opentelemetry::trace::{SpanId, TraceFlags, TraceId, TracerProvider as _};
        use opentelemetry_sdk::error::OTelSdkResult;
        use opentelemetry_sdk::trace::{SdkTracerProvider, SpanData, SpanExporter};
        use tracing_subscriber::layer::SubscriberExt;

        #[derive(Clone, Debug, Default)]
        struct MemSpans(Arc<Mutex<Vec<SpanData>>>);

        impl SpanExporter for MemSpans {
            fn export(
                &self,
                batch: Vec<SpanData>,
            ) -> impl std::future::Future<Output = OTelSdkResult> + Send {
                let spans = Arc::clone(&self.0);
                async move {
                    spans.lock().unwrap().extend(batch);
                    Ok(())
                }
            }
        }

        let collector = MemSpans::default();
        let tp = SdkTracerProvider::builder()
            .with_simple_exporter(collector.clone())
            .build();
        global::set_text_map_propagator(
            opentelemetry_sdk::propagation::TraceContextPropagator::new(),
        );
        let otel_layer = tracing_opentelemetry::layer().with_tracer(tp.tracer("isobox-test"));
        let subscriber = tracing_subscriber::registry().with(otel_layer);
        let _guard = tracing::subscriber::set_default(subscriber);

        let caller_trace = TraceId::from_hex("4bf92f3577b34da6a3ce929d0e0e4736").unwrap();
        let caller_span = SpanId::from_hex("00f067aa0ba902b7").unwrap();
        let traceparent = format!("00-{caller_trace}-{caller_span}-01");

        let mut cfg = TelemetryConfig {
            trusted_callers: vec!["trusted-gateway".to_string()],
            ..TelemetryConfig::default()
        };

        // Untrusted caller -> new trace ID linked to caller.
        let untrusted_headers = vec![
            ("traceparent".to_string(), traceparent.clone()),
            (
                "x-calling-service".to_string(),
                "external-caller".to_string(),
            ),
        ];
        let (u_span, u_tel) =
            start_request_span(&cfg, "http", "POST /api/v1/execute", &untrusted_headers);
        drop(u_span);

        // Trusted caller -> joins caller's trace ID.
        let trusted_headers = vec![
            ("traceparent".to_string(), traceparent),
            (
                "x-calling-service".to_string(),
                "trusted-gateway".to_string(),
            ),
        ];
        let (t_span, t_tel) =
            start_request_span(&cfg, "http", "POST /api/v1/execute", &trusted_headers);
        drop(t_span);

        let _ = tp.force_flush();
        let spans = collector.0.lock().unwrap();
        assert_eq!(spans.len(), 2);

        let u_export = &spans[0];
        assert_ne!(u_export.span_context.trace_id(), caller_trace);
        assert_eq!(
            u_tel.trace_id(),
            u_export.span_context.trace_id().to_string()
        );
        assert_eq!(u_export.parent_span_id, SpanId::INVALID);
        assert_eq!(u_export.links.len(), 1);
        assert_eq!(u_export.links[0].span_context.trace_id(), caller_trace);
        assert_eq!(u_export.links[0].span_context.span_id(), caller_span);
        assert_eq!(
            u_export.links[0].span_context.trace_flags(),
            TraceFlags::SAMPLED
        );

        let t_export = &spans[1];
        assert_eq!(t_export.span_context.trace_id(), caller_trace);
        assert_eq!(t_export.parent_span_id, caller_span);
        assert!(t_export.links.is_empty());
        assert_eq!(t_tel.trace_id(), caller_trace.to_string());

        cfg.trust_all_callers = true;
        assert!(cfg.is_trusted_caller("anyone"));
    }
}
