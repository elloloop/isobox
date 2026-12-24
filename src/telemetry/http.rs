use std::future::{ready, Ready};
use std::rc::Rc;
use std::sync::Arc;
use std::time::Instant;

use actix_web::dev::{forward_ready, Service, ServiceRequest, ServiceResponse, Transform};
use actix_web::Error;
use futures::future::LocalBoxFuture;
use tracing::Instrument;

use super::config::TelemetryConfig;
use super::request::{finish_request, start_request_span, with_request_telemetry};

#[derive(Clone)]
pub struct OtelHttpMiddleware {
    config: Arc<TelemetryConfig>,
}

impl OtelHttpMiddleware {
    pub fn new(config: Arc<TelemetryConfig>) -> Self {
        Self { config }
    }
}

impl<S, B> Transform<S, ServiceRequest> for OtelHttpMiddleware
where
    S: Service<ServiceRequest, Response = ServiceResponse<B>, Error = Error> + 'static,
    B: 'static,
{
    type Response = ServiceResponse<B>;
    type Error = Error;
    type InitError = ();
    type Transform = OtelHttpService<S>;
    type Future = Ready<Result<Self::Transform, Self::InitError>>;

    fn new_transform(&self, service: S) -> Self::Future {
        ready(Ok(OtelHttpService {
            service: Rc::new(service),
            config: Arc::clone(&self.config),
        }))
    }
}

pub struct OtelHttpService<S> {
    service: Rc<S>,
    config: Arc<TelemetryConfig>,
}

const PROPAGATION_HEADERS: [&str; 5] = [
    "traceparent",
    "tracestate",
    "baggage",
    "x-calling-service",
    "x-request-id",
];

fn extract_safe_headers(req: &ServiceRequest) -> Vec<(String, String)> {
    let mut out = Vec::new();
    for name in PROPAGATION_HEADERS {
        if let Some(val) = req.headers().get(name).and_then(|v| v.to_str().ok()) {
            out.push((name.to_string(), val.to_string()));
        }
    }
    out
}

fn default_http_refusal(status: u16) -> Option<&'static str> {
    match status {
        401 => Some("unauthorized"),
        403 => Some("forbidden"),
        404 => Some("not_found"),
        400..=499 => Some("invalid_request"),
        _ => None,
    }
}

impl<S, B> Service<ServiceRequest> for OtelHttpService<S>
where
    S: Service<ServiceRequest, Response = ServiceResponse<B>, Error = Error> + 'static,
    B: 'static,
{
    type Response = ServiceResponse<B>;
    type Error = Error;
    type Future = LocalBoxFuture<'static, Result<Self::Response, Self::Error>>;

    forward_ready!(service);

    fn call(&self, req: ServiceRequest) -> Self::Future {
        let start = Instant::now();
        let route = req
            .match_pattern()
            .unwrap_or_else(|| req.path().to_string());
        let method_label = format!("{} {}", req.method(), route);
        let headers = extract_safe_headers(&req);
        let (span, req_tel) = start_request_span(&self.config, "http", &method_label, &headers);
        let fut = self.service.call(req);
        let span_for_logs = span.clone();

        Box::pin(with_request_telemetry(
            req_tel.clone(),
            async move {
                let res = fut.await;
                let duration_ms = start.elapsed().as_secs_f64() * 1000.0;
                match res {
                    Ok(service_resp) => {
                        let status = service_resp.status().as_u16();
                        let code_str = status.to_string();
                        finish_request(
                            &span_for_logs,
                            &req_tel,
                            &code_str,
                            duration_ms,
                            default_http_refusal(status),
                            status >= 500,
                        );
                        Ok(service_resp)
                    }
                    Err(err) => {
                        let status = err.as_response_error().status_code().as_u16();
                        let code_str = status.to_string();
                        finish_request(
                            &span_for_logs,
                            &req_tel,
                            &code_str,
                            duration_ms,
                            default_http_refusal(status),
                            status >= 500,
                        );
                        Err(err)
                    }
                }
            }
            .instrument(span),
        ))
    }
}
