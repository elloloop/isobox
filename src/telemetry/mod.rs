pub mod config;
pub mod grpc;
pub mod http;
pub mod metrics;
pub mod request;

use std::collections::HashMap;
use std::future::Future;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use opentelemetry::trace::TracerProvider as _;
use opentelemetry::{global, KeyValue};
use opentelemetry_appender_tracing::layer::OpenTelemetryTracingBridge;
use opentelemetry_otlp::tonic_types::metadata::MetadataMap;
use opentelemetry_otlp::{
    LogExporter, MetricExporter, Protocol, SpanExporter, WithExportConfig, WithHttpConfig,
    WithTonicConfig,
};
use opentelemetry_sdk::error::OTelSdkResult;
use opentelemetry_sdk::logs::{
    BatchLogProcessor, LogBatch, LogExporter as SdkLogExporter, SdkLoggerProvider,
};
use opentelemetry_sdk::metrics::data::ResourceMetrics;
use opentelemetry_sdk::metrics::exporter::PushMetricExporter;
use opentelemetry_sdk::metrics::{PeriodicReader, SdkMeterProvider, Temporality};
use opentelemetry_sdk::propagation::TraceContextPropagator;
use opentelemetry_sdk::trace::{
    BatchSpanProcessor, Sampler, SdkTracerProvider, SpanData, SpanExporter as SdkSpanExporter,
};
use opentelemetry_sdk::Resource;
use serde_json::json;
use tokio::sync::oneshot;
use tracing_subscriber::filter::filter_fn;
use tracing_subscriber::layer::SubscriberExt;
use tracing_subscriber::util::SubscriberInitExt;
use tracing_subscriber::{EnvFilter, Layer};

pub use config::{OtlpProtocol, TelemetryConfig, TelemetryConfigError, TraceSampler};

const ERROR_THROTTLE_WINDOW: Duration = Duration::from_secs(60);

/// Throttles OTLP export error notifications to at most once per minute per signal,
/// writing directly to stderr so a dead collector never loops back into OTLP logs or blocks traffic.
#[derive(Debug, Default)]
pub struct ErrorThrottle {
    window: Duration,
    last_reported: Mutex<HashMap<&'static str, Instant>>,
}

impl ErrorThrottle {
    pub fn new(window: Duration) -> Self {
        Self {
            window,
            last_reported: Mutex::new(HashMap::new()),
        }
    }

    pub fn should_report_at(&self, signal: &'static str, now: Instant) -> bool {
        let mut guard = self.last_reported.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(&prev) = guard.get(signal) {
            if now.saturating_duration_since(prev) < self.window {
                return false;
            }
        }
        guard.insert(signal, now);
        true
    }

    pub fn report(&self, signal: &'static str, err: &dyn std::fmt::Display) {
        if self.should_report_at(signal, Instant::now()) {
            let line = json!({
                "level": "WARN",
                "event": "otel_export_failed",
                "signal": signal,
                "cause": err.to_string(),
            });
            eprintln!("{line}");
        }
    }
}

#[derive(Debug)]
struct ThrottledSpanExporter {
    inner: SpanExporter,
    throttle: Arc<ErrorThrottle>,
}

impl SdkSpanExporter for ThrottledSpanExporter {
    fn export(&self, batch: Vec<SpanData>) -> impl Future<Output = OTelSdkResult> + Send {
        let fut = self.inner.export(batch);
        let throttle = Arc::clone(&self.throttle);
        async move {
            let res = fut.await;
            if let Err(ref err) = res {
                throttle.report("traces", err);
            }
            res
        }
    }

    fn shutdown_with_timeout(&self, timeout: Duration) -> OTelSdkResult {
        self.inner.shutdown_with_timeout(timeout)
    }

    fn force_flush(&self) -> OTelSdkResult {
        self.inner.force_flush()
    }
}

#[derive(Debug)]
struct ThrottledMetricExporter {
    inner: MetricExporter,
    throttle: Arc<ErrorThrottle>,
}

impl PushMetricExporter for ThrottledMetricExporter {
    fn export(&self, metrics: &ResourceMetrics) -> impl Future<Output = OTelSdkResult> + Send {
        let fut = self.inner.export(metrics);
        let throttle = Arc::clone(&self.throttle);
        async move {
            let res = fut.await;
            if let Err(ref err) = res {
                throttle.report("metrics", err);
            }
            res
        }
    }

    fn force_flush(&self) -> OTelSdkResult {
        self.inner.force_flush()
    }

    fn shutdown_with_timeout(&self, timeout: Duration) -> OTelSdkResult {
        self.inner.shutdown_with_timeout(timeout)
    }

    fn temporality(&self) -> Temporality {
        self.inner.temporality()
    }
}

#[derive(Debug)]
struct ThrottledLogExporter {
    inner: LogExporter,
    throttle: Arc<ErrorThrottle>,
}

impl SdkLogExporter for ThrottledLogExporter {
    fn export(&self, batch: LogBatch<'_>) -> impl Future<Output = OTelSdkResult> + Send {
        let fut = self.inner.export(batch);
        let throttle = Arc::clone(&self.throttle);
        async move {
            let res = fut.await;
            if let Err(ref err) = res {
                throttle.report("logs", err);
            }
            res
        }
    }

    fn shutdown_with_timeout(&self, timeout: Duration) -> OTelSdkResult {
        self.inner.shutdown_with_timeout(timeout)
    }
}

pub struct TelemetryGuard {
    config: Arc<TelemetryConfig>,
    metrics: Arc<metrics::TelemetryMetrics>,
    tracer_provider: Option<SdkTracerProvider>,
    meter_provider: Option<SdkMeterProvider>,
    logger_provider: Option<SdkLoggerProvider>,
    throttle: Arc<ErrorThrottle>,
}

impl TelemetryGuard {
    pub fn config(&self) -> &TelemetryConfig {
        &self.config
    }

    pub fn config_arc(&self) -> Arc<TelemetryConfig> {
        Arc::clone(&self.config)
    }

    pub fn metrics_arc(&self) -> Arc<metrics::TelemetryMetrics> {
        Arc::clone(&self.metrics)
    }

    pub fn throttle(&self) -> &Arc<ErrorThrottle> {
        &self.throttle
    }

    pub fn tracer_provider(&self) -> Option<&SdkTracerProvider> {
        self.tracer_provider.as_ref()
    }

    pub fn meter_provider(&self) -> Option<&SdkMeterProvider> {
        self.meter_provider.as_ref()
    }

    /// Flushes and shuts down OpenTelemetry providers without exceeding `shutdown_timeout`.
    pub async fn shutdown(self) {
        let timeout_dur = self.config.shutdown_timeout;
        let tp = self.tracer_provider;
        let mp = self.meter_provider;
        let lp = self.logger_provider;
        let throttle = Arc::clone(&self.throttle);

        let (tx, rx) = oneshot::channel();
        std::thread::spawn(move || {
            if let Some(p) = tp {
                if let Err(e) = p.shutdown_with_timeout(timeout_dur) {
                    throttle.report("traces_shutdown", &e);
                }
            }
            if let Some(p) = mp {
                if let Err(e) = p.shutdown_with_timeout(timeout_dur) {
                    throttle.report("metrics_shutdown", &e);
                }
            }
            if let Some(p) = lp {
                if let Err(e) = p.shutdown_with_timeout(timeout_dur) {
                    throttle.report("logs_shutdown", &e);
                }
            }
            let _ = tx.send(());
        });

        let _ = tokio::time::timeout(timeout_dur + Duration::from_millis(500), rx).await;
    }
}

pub fn init_from_env() -> Result<TelemetryGuard, Box<dyn std::error::Error + Send + Sync>> {
    let config = TelemetryConfig::from_env()?;
    init_with_config(config, true)
}

pub fn init_with_config(
    config: TelemetryConfig,
    install_global_subscriber: bool,
) -> Result<TelemetryGuard, Box<dyn std::error::Error + Send + Sync>> {
    let throttle = Arc::new(ErrorThrottle::new(ERROR_THROTTLE_WINDOW));
    global::set_text_map_propagator(TraceContextPropagator::new());

    let resource = Resource::builder()
        .with_service_name(config.service_name.clone())
        .with_attribute(KeyValue::new(
            "service.version",
            config.service_version.clone(),
        ))
        .build();

    let mut tracer_provider = None;
    let mut meter_provider = None;
    let mut logger_provider = None;

    if let Some(endpoint) = config.traces_endpoint() {
        let exporter = build_span_exporter(
            &endpoint,
            &config.traces_protocol,
            config.headers_for_traces(),
            config.export_timeout,
        )?;
        let throttled = ThrottledSpanExporter {
            inner: exporter,
            throttle: Arc::clone(&throttle),
        };
        let processor = BatchSpanProcessor::builder(throttled).build();
        let tp = SdkTracerProvider::builder()
            .with_resource(resource.clone())
            .with_sampler(to_sdk_sampler(&config.sampler))
            .with_span_processor(processor)
            .build();
        global::set_tracer_provider(tp.clone());
        tracer_provider = Some(tp);
    }

    if let Some(endpoint) = config.metrics_endpoint() {
        let exporter = build_metric_exporter(
            &endpoint,
            &config.metrics_protocol,
            config.headers_for_metrics(),
            config.export_timeout,
        )?;
        let throttled = ThrottledMetricExporter {
            inner: exporter,
            throttle: Arc::clone(&throttle),
        };
        let reader = PeriodicReader::builder(throttled)
            .with_interval(config.metric_interval)
            .build();
        let mp = SdkMeterProvider::builder()
            .with_resource(resource.clone())
            .with_reader(reader)
            .build();
        global::set_meter_provider(mp.clone());
        meter_provider = Some(mp);
    }

    if let Some(endpoint) = config.logs_endpoint() {
        let exporter = build_log_exporter(
            &endpoint,
            &config.logs_protocol,
            config.headers_for_logs(),
            config.export_timeout,
        )?;
        let throttled = ThrottledLogExporter {
            inner: exporter,
            throttle: Arc::clone(&throttle),
        };
        let processor = BatchLogProcessor::builder(throttled).build();
        let lp = SdkLoggerProvider::builder()
            .with_resource(resource)
            .with_log_processor(processor)
            .build();
        logger_provider = Some(lp);
    }

    if install_global_subscriber {
        install_subscriber(&config, tracer_provider.as_ref(), logger_provider.as_ref());
    }

    let metrics = match meter_provider.as_ref() {
        Some(mp) => Arc::new(metrics::TelemetryMetrics::from_meter_provider(mp)),
        None => Arc::new(metrics::TelemetryMetrics::from_global()),
    };

    let config = Arc::new(config);
    Ok(TelemetryGuard {
        config,
        metrics,
        tracer_provider,
        meter_provider,
        logger_provider,
        throttle,
    })
}

fn install_subscriber(
    config: &TelemetryConfig,
    tracer_provider: Option<&SdkTracerProvider>,
    logger_provider: Option<&SdkLoggerProvider>,
) {
    let filter = EnvFilter::try_new(&config.log_filter).unwrap_or_else(|_| EnvFilter::new("info"));

    let json_layer = tracing_subscriber::fmt::layer()
        .json()
        .with_current_span(false)
        .with_span_list(false)
        .with_target(true)
        .flatten_event(true);

    let otel_trace_layer = tracer_provider.map(|tp| {
        tracing_opentelemetry::layer()
            .with_tracer(tp.tracer("isobox"))
            .with_filter(filter_fn(|meta| meta.target().starts_with("isobox_otel::")))
    });
    let otel_log_layer = logger_provider.map(|lp| {
        OpenTelemetryTracingBridge::new(lp)
            .with_filter(filter_fn(|meta| meta.target().starts_with("isobox_otel::")))
    });

    let _ = tracing_subscriber::registry()
        .with(filter)
        .with(json_layer)
        .with(otel_trace_layer)
        .with(otel_log_layer)
        .try_init();
}

fn to_sdk_sampler(s: &TraceSampler) -> Sampler {
    match s {
        TraceSampler::AlwaysOn => Sampler::AlwaysOn,
        TraceSampler::AlwaysOff => Sampler::AlwaysOff,
        TraceSampler::TraceIdRatio(r) => Sampler::TraceIdRatioBased(*r),
        TraceSampler::ParentBasedAlwaysOn => Sampler::ParentBased(Box::new(Sampler::AlwaysOn)),
        TraceSampler::ParentBasedAlwaysOff => Sampler::ParentBased(Box::new(Sampler::AlwaysOff)),
        TraceSampler::ParentBasedTraceIdRatio(r) => {
            Sampler::ParentBased(Box::new(Sampler::TraceIdRatioBased(*r)))
        }
    }
}

fn headers_to_map(headers: &[(String, String)]) -> HashMap<String, String> {
    headers.iter().cloned().collect()
}

fn build_tonic_metadata(headers: &[(String, String)]) -> MetadataMap {
    let mut header_map = ::http::HeaderMap::new();
    for (k, v) in headers {
        if let (Ok(name), Ok(val)) = (
            ::http::header::HeaderName::from_bytes(k.as_bytes()),
            ::http::header::HeaderValue::from_str(v),
        ) {
            header_map.insert(name, val);
        }
    }
    MetadataMap::from_headers(header_map)
}

fn build_span_exporter(
    endpoint: &str,
    protocol: &OtlpProtocol,
    headers: &[(String, String)],
    timeout: Duration,
) -> Result<SpanExporter, Box<dyn std::error::Error + Send + Sync>> {
    let map = headers_to_map(headers);
    let exporter = match protocol {
        OtlpProtocol::HttpProtobuf => SpanExporter::builder()
            .with_http()
            .with_protocol(Protocol::HttpBinary)
            .with_endpoint(endpoint)
            .with_timeout(timeout)
            .with_headers(map)
            .build()?,
        OtlpProtocol::Grpc => {
            let mut builder = SpanExporter::builder()
                .with_tonic()
                .with_endpoint(endpoint)
                .with_timeout(timeout);
            if !headers.is_empty() {
                builder = builder.with_metadata(build_tonic_metadata(headers));
            }
            builder.build()?
        }
    };
    Ok(exporter)
}

fn build_metric_exporter(
    endpoint: &str,
    protocol: &OtlpProtocol,
    headers: &[(String, String)],
    timeout: Duration,
) -> Result<MetricExporter, Box<dyn std::error::Error + Send + Sync>> {
    let map = headers_to_map(headers);
    let exporter = match protocol {
        OtlpProtocol::HttpProtobuf => MetricExporter::builder()
            .with_http()
            .with_protocol(Protocol::HttpBinary)
            .with_endpoint(endpoint)
            .with_timeout(timeout)
            .with_headers(map)
            .build()?,
        OtlpProtocol::Grpc => {
            let mut builder = MetricExporter::builder()
                .with_tonic()
                .with_endpoint(endpoint)
                .with_timeout(timeout);
            if !headers.is_empty() {
                builder = builder.with_metadata(build_tonic_metadata(headers));
            }
            builder.build()?
        }
    };
    Ok(exporter)
}

fn build_log_exporter(
    endpoint: &str,
    protocol: &OtlpProtocol,
    headers: &[(String, String)],
    timeout: Duration,
) -> Result<LogExporter, Box<dyn std::error::Error + Send + Sync>> {
    let map = headers_to_map(headers);
    let exporter = match protocol {
        OtlpProtocol::HttpProtobuf => LogExporter::builder()
            .with_http()
            .with_protocol(Protocol::HttpBinary)
            .with_endpoint(endpoint)
            .with_timeout(timeout)
            .with_headers(map)
            .build()?,
        OtlpProtocol::Grpc => {
            let mut builder = LogExporter::builder()
                .with_tonic()
                .with_endpoint(endpoint)
                .with_timeout(timeout);
            if !headers.is_empty() {
                builder = builder.with_metadata(build_tonic_metadata(headers));
            }
            builder.build()?
        }
    };
    Ok(exporter)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn throttle_emits_at_most_once_per_minute() {
        let t = ErrorThrottle::new(Duration::from_secs(60));
        let start = Instant::now();
        assert!(t.should_report_at("traces", start));
        assert!(!t.should_report_at("traces", start + Duration::from_secs(10)));
        assert!(!t.should_report_at("traces", start + Duration::from_secs(59)));
        assert!(t.should_report_at("metrics", start + Duration::from_secs(10)));
        assert!(t.should_report_at("traces", start + Duration::from_secs(60)));
    }

    #[tokio::test]
    async fn init_off_by_default_and_shuts_down_cleanly() {
        let guard = init_with_config(TelemetryConfig::default(), false).unwrap();
        assert!(guard.tracer_provider().is_none());
        assert!(guard.meter_provider().is_none());
        guard.shutdown().await;
    }
}
