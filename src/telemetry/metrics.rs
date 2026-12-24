use std::collections::BTreeMap;
use std::fmt::Write;
use std::sync::{Arc, Mutex};

use opentelemetry::metrics::{Counter, Histogram, Meter, MeterProvider};
use opentelemetry::KeyValue;

const HISTOGRAM_BUCKETS: [f64; 12] = [
    0.005, 0.01, 0.025, 0.05, 0.1, 0.25, 0.5, 1.0, 2.5, 5.0, 10.0, 30.0,
];

#[derive(Debug, Clone)]
struct HistogramBucketState {
    buckets: Vec<u64>,
    count: u64,
    sum: f64,
}

impl HistogramBucketState {
    fn new() -> Self {
        Self {
            buckets: vec![0; HISTOGRAM_BUCKETS.len()],
            count: 0,
            sum: 0.0,
        }
    }

    fn observe(&mut self, value: f64) {
        self.count += 1;
        if value.is_finite() {
            self.sum += value;
        }
        for (idx, bound) in HISTOGRAM_BUCKETS.iter().enumerate() {
            if value <= *bound {
                self.buckets[idx] += 1;
            }
        }
    }
}

#[derive(Debug, Default)]
struct PrometheusStore {
    requests: BTreeMap<(String, String, String), u64>,
    request_durations: BTreeMap<(String, String, String), HistogramBucketState>,
    refusals: BTreeMap<(String, String, String), u64>,
    executions: BTreeMap<(String, String), u64>,
    execution_durations: BTreeMap<(String, String), HistogramBucketState>,
}

#[derive(Clone, Debug)]
pub struct TelemetryMetrics {
    store: Arc<Mutex<PrometheusStore>>,
    requests_total: Counter<u64>,
    request_duration_seconds: Histogram<f64>,
    refusals_total: Counter<u64>,
    executions_total: Counter<u64>,
    execution_duration_seconds: Histogram<f64>,
}

impl TelemetryMetrics {
    pub fn from_meter_provider(provider: &dyn MeterProvider) -> Self {
        Self::from_meter(provider.meter("isobox"))
    }

    pub fn from_global() -> Self {
        Self::from_meter(opentelemetry::global::meter("isobox"))
    }

    pub fn from_meter(meter: Meter) -> Self {
        let requests_total = meter
            .u64_counter("isobox_requests_total")
            .with_description("Total requests handled by method and result code")
            .build();
        let request_duration_seconds = meter
            .f64_histogram("isobox_request_duration_seconds")
            .with_description("Request latency distribution in seconds")
            .with_unit("s")
            .build();
        let refusals_total = meter
            .u64_counter("isobox_refusals_total")
            .with_description("Total refused requests by fixed reason code")
            .build();
        let executions_total = meter
            .u64_counter("isobox_executions_total")
            .with_description("Total code executions by language and outcome")
            .build();
        let execution_duration_seconds = meter
            .f64_histogram("isobox_execution_duration_seconds")
            .with_description("Code execution latency distribution in seconds")
            .with_unit("s")
            .build();

        Self {
            store: Arc::new(Mutex::new(PrometheusStore::default())),
            requests_total,
            request_duration_seconds,
            refusals_total,
            executions_total,
            execution_duration_seconds,
        }
    }

    pub fn record_request(
        &self,
        protocol: &str,
        method: &str,
        result_code: &str,
        duration_secs: f64,
    ) {
        let attrs = [
            KeyValue::new("protocol", protocol.to_string()),
            KeyValue::new("method", method.to_string()),
            KeyValue::new("result_code", result_code.to_string()),
        ];
        self.requests_total.add(1, &attrs);
        self.request_duration_seconds.record(duration_secs, &attrs);

        let key = (
            protocol.to_string(),
            method.to_string(),
            result_code.to_string(),
        );
        let mut store = self.store.lock().unwrap_or_else(|e| e.into_inner());
        *store.requests.entry(key.clone()).or_insert(0) += 1;
        store
            .request_durations
            .entry(key)
            .or_insert_with(HistogramBucketState::new)
            .observe(duration_secs);
    }

    pub fn record_refusal(&self, protocol: &str, method: &str, reason_code: &str) {
        let attrs = [
            KeyValue::new("protocol", protocol.to_string()),
            KeyValue::new("method", method.to_string()),
            KeyValue::new("reason_code", reason_code.to_string()),
        ];
        self.refusals_total.add(1, &attrs);

        let key = (
            protocol.to_string(),
            method.to_string(),
            reason_code.to_string(),
        );
        let mut store = self.store.lock().unwrap_or_else(|e| e.into_inner());
        *store.refusals.entry(key).or_insert(0) += 1;
    }

    pub fn record_execution(&self, language: &str, outcome: &str, duration_secs: f64) {
        let attrs = [
            KeyValue::new("language", language.to_string()),
            KeyValue::new("outcome", outcome.to_string()),
        ];
        self.executions_total.add(1, &attrs);
        self.execution_duration_seconds
            .record(duration_secs, &attrs);

        let key = (language.to_string(), outcome.to_string());
        let mut store = self.store.lock().unwrap_or_else(|e| e.into_inner());
        *store.executions.entry(key.clone()).or_insert(0) += 1;
        store
            .execution_durations
            .entry(key)
            .or_insert_with(HistogramBucketState::new)
            .observe(duration_secs);
    }

    pub fn render_prometheus(&self) -> String {
        let store = self.store.lock().unwrap_or_else(|e| e.into_inner());
        let mut out = String::new();

        let _ = writeln!(
            out,
            "# HELP isobox_requests_total Total requests handled by method and result code"
        );
        let _ = writeln!(out, "# TYPE isobox_requests_total counter");
        for ((protocol, method, result_code), count) in &store.requests {
            let _ = writeln!(
                out,
                "isobox_requests_total{{protocol=\"{}\",method=\"{}\",result_code=\"{}\"}} {}",
                escape_label(protocol),
                escape_label(method),
                escape_label(result_code),
                count
            );
        }

        let _ = writeln!(
            out,
            "# HELP isobox_request_duration_seconds Request latency distribution in seconds"
        );
        let _ = writeln!(out, "# TYPE isobox_request_duration_seconds histogram");
        for ((protocol, method, result_code), hist) in &store.request_durations {
            let labels = format!(
                "protocol=\"{}\",method=\"{}\",result_code=\"{}\"",
                escape_label(protocol),
                escape_label(method),
                escape_label(result_code)
            );
            render_histogram(&mut out, "isobox_request_duration_seconds", &labels, hist);
        }

        let _ = writeln!(
            out,
            "# HELP isobox_refusals_total Total refused requests by fixed reason code"
        );
        let _ = writeln!(out, "# TYPE isobox_refusals_total counter");
        for ((protocol, method, reason_code), count) in &store.refusals {
            let _ = writeln!(
                out,
                "isobox_refusals_total{{protocol=\"{}\",method=\"{}\",reason_code=\"{}\"}} {}",
                escape_label(protocol),
                escape_label(method),
                escape_label(reason_code),
                count
            );
        }

        let _ = writeln!(
            out,
            "# HELP isobox_executions_total Total code executions by language and outcome"
        );
        let _ = writeln!(out, "# TYPE isobox_executions_total counter");
        for ((language, outcome), count) in &store.executions {
            let _ = writeln!(
                out,
                "isobox_executions_total{{language=\"{}\",outcome=\"{}\"}} {}",
                escape_label(language),
                escape_label(outcome),
                count
            );
        }

        let _ = writeln!(
            out,
            "# HELP isobox_execution_duration_seconds Code execution latency distribution in seconds"
        );
        let _ = writeln!(out, "# TYPE isobox_execution_duration_seconds histogram");
        for ((language, outcome), hist) in &store.execution_durations {
            let labels = format!(
                "language=\"{}\",outcome=\"{}\"",
                escape_label(language),
                escape_label(outcome)
            );
            render_histogram(&mut out, "isobox_execution_duration_seconds", &labels, hist);
        }

        out
    }
}

fn render_histogram(out: &mut String, name: &str, labels: &str, hist: &HistogramBucketState) {
    for (idx, bound) in HISTOGRAM_BUCKETS.iter().enumerate() {
        let _ = writeln!(
            out,
            "{name}_bucket{{{labels},le=\"{bound}\"}} {}",
            hist.buckets[idx]
        );
    }
    let _ = writeln!(out, "{name}_bucket{{{labels},le=\"+Inf\"}} {}", hist.count);
    let _ = writeln!(out, "{name}_sum{{{labels}}} {:.6}", hist.sum);
    let _ = writeln!(out, "{name}_count{{{labels}}} {}", hist.count);
}

fn escape_label(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            c => out.push(c),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use opentelemetry_sdk::error::OTelSdkResult;
    use opentelemetry_sdk::metrics::data::ResourceMetrics;
    use opentelemetry_sdk::metrics::exporter::PushMetricExporter;
    use opentelemetry_sdk::metrics::{PeriodicReader, SdkMeterProvider, Temporality};

    #[derive(Clone, Debug, Default)]
    struct MemMetrics(Arc<Mutex<Vec<String>>>);

    impl PushMetricExporter for MemMetrics {
        fn export(
            &self,
            metrics: &ResourceMetrics,
        ) -> impl std::future::Future<Output = OTelSdkResult> + Send {
            let names: Vec<String> = metrics
                .scope_metrics()
                .flat_map(|sm| sm.metrics())
                .map(|m| m.name().to_string())
                .collect();
            let store = Arc::clone(&self.0);
            async move {
                store.lock().unwrap().extend(names);
                Ok(())
            }
        }

        fn force_flush(&self) -> OTelSdkResult {
            Ok(())
        }

        fn shutdown_with_timeout(&self, _timeout: std::time::Duration) -> OTelSdkResult {
            Ok(())
        }

        fn temporality(&self) -> Temporality {
            Temporality::Cumulative
        }
    }

    #[test]
    fn records_same_metric_names_to_prometheus_and_otel() {
        let exporter = MemMetrics::default();
        let reader = PeriodicReader::builder(exporter.clone()).build();
        let mp = SdkMeterProvider::builder().with_reader(reader).build();
        let metrics = TelemetryMetrics::from_meter_provider(&mp);

        metrics.record_request("http", "POST /api/v1/execute", "200", 0.042);
        metrics.record_refusal("http", "POST /api/v1/execute", "missing_credentials");
        metrics.record_execution("python", "success", 0.035);

        let prom = metrics.render_prometheus();
        assert!(prom.contains("isobox_requests_total{protocol=\"http\",method=\"POST /api/v1/execute\",result_code=\"200\"} 1"));
        assert!(prom.contains("isobox_request_duration_seconds_count{protocol=\"http\",method=\"POST /api/v1/execute\",result_code=\"200\"} 1"));
        assert!(prom.contains("isobox_refusals_total{protocol=\"http\",method=\"POST /api/v1/execute\",reason_code=\"missing_credentials\"} 1"));
        assert!(prom.contains("isobox_executions_total{language=\"python\",outcome=\"success\"} 1"));
        assert!(prom.contains(
            "isobox_execution_duration_seconds_count{language=\"python\",outcome=\"success\"} 1"
        ));

        let _ = mp.force_flush();
        let exported_names = exporter.0.lock().unwrap().clone();
        for expected in [
            "isobox_requests_total",
            "isobox_request_duration_seconds",
            "isobox_refusals_total",
            "isobox_executions_total",
            "isobox_execution_duration_seconds",
        ] {
            assert!(
                exported_names.contains(&expected.to_string()),
                "missing OTel metric {expected} in {exported_names:?}"
            );
        }
    }
}
