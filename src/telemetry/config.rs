use std::collections::HashMap;
use std::env;
use std::fmt;
use std::time::Duration;
use url::Url;

const DEFAULT_SERVICE_NAME: &str = "isobox";
const DEFAULT_LOG_FILTER: &str = "info";
const DEFAULT_EXPORT_TIMEOUT_MS: u64 = 10_000;
const DEFAULT_METRIC_INTERVAL_MS: u64 = 60_000;
const DEFAULT_SHUTDOWN_TIMEOUT_MS: u64 = 5_000;
const MIN_METRIC_INTERVAL_MS: u64 = 10;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OtlpProtocol {
    HttpProtobuf,
    Grpc,
}

impl OtlpProtocol {
    pub fn parse(raw: &str) -> Result<Self, TelemetryConfigError> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "" | "http/protobuf" => Ok(Self::HttpProtobuf),
            "grpc" => Ok(Self::Grpc),
            other => Err(TelemetryConfigError::InvalidValue {
                var: "OTEL_EXPORTER_OTLP_PROTOCOL",
                reason: format!(
                    "unsupported protocol '{other}' (expected 'http/protobuf' or 'grpc')"
                ),
            }),
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum TraceSampler {
    AlwaysOn,
    AlwaysOff,
    TraceIdRatio(f64),
    ParentBasedAlwaysOn,
    ParentBasedAlwaysOff,
    ParentBasedTraceIdRatio(f64),
}

impl TraceSampler {
    pub fn parse(name: &str, arg: Option<&str>) -> Result<Self, TelemetryConfigError> {
        let normalized = name.trim().to_ascii_lowercase();
        let parse_ratio = |default: f64| -> Result<f64, TelemetryConfigError> {
            match arg.map(str::trim).filter(|s| !s.is_empty()) {
                None => Ok(default),
                Some(raw) => {
                    let ratio: f64 =
                        raw.parse()
                            .map_err(|_| TelemetryConfigError::InvalidValue {
                                var: "OTEL_TRACES_SAMPLER_ARG",
                                reason: format!("invalid sampling ratio '{raw}'"),
                            })?;
                    if !ratio.is_finite() || !(0.0..=1.0).contains(&ratio) {
                        return Err(TelemetryConfigError::InvalidValue {
                            var: "OTEL_TRACES_SAMPLER_ARG",
                            reason: format!("sampling ratio {ratio} must be in [0.0, 1.0]"),
                        });
                    }
                    Ok(ratio)
                }
            }
        };

        match normalized.as_str() {
            "" | "parentbased_always_on" => Ok(Self::ParentBasedAlwaysOn),
            "parentbased_always_off" => Ok(Self::ParentBasedAlwaysOff),
            "always_on" => Ok(Self::AlwaysOn),
            "always_off" => Ok(Self::AlwaysOff),
            "traceidratio" => Ok(Self::TraceIdRatio(parse_ratio(1.0)?)),
            "parentbased_traceidratio" => Ok(Self::ParentBasedTraceIdRatio(parse_ratio(1.0)?)),
            other => Err(TelemetryConfigError::InvalidValue {
                var: "OTEL_TRACES_SAMPLER",
                reason: format!("unsupported sampler '{other}'"),
            }),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TelemetryConfigError {
    InvalidEndpoint { var: &'static str, reason: String },
    InvalidValue { var: &'static str, reason: String },
}

impl fmt::Display for TelemetryConfigError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidEndpoint { var, reason } => write!(f, "invalid {var}: {reason}"),
            Self::InvalidValue { var, reason } => write!(f, "invalid {var}: {reason}"),
        }
    }
}

impl std::error::Error for TelemetryConfigError {}

#[derive(Debug, Clone)]
pub struct TelemetryConfig {
    pub disabled: bool,
    pub service_name: String,
    pub service_version: String,
    pub base_endpoint: Option<String>,
    pub traces_endpoint_override: Option<String>,
    pub metrics_endpoint_override: Option<String>,
    pub logs_endpoint_override: Option<String>,
    pub traces_protocol: OtlpProtocol,
    pub metrics_protocol: OtlpProtocol,
    pub logs_protocol: OtlpProtocol,
    pub headers: Vec<(String, String)>,
    pub traces_headers: Option<Vec<(String, String)>>,
    pub metrics_headers: Option<Vec<(String, String)>>,
    pub logs_headers: Option<Vec<(String, String)>>,
    pub sampler: TraceSampler,
    pub export_timeout: Duration,
    pub metric_interval: Duration,
    pub shutdown_timeout: Duration,
    pub log_filter: String,
    pub trusted_callers: Vec<String>,
    pub trust_all_callers: bool,
}

impl Default for TelemetryConfig {
    fn default() -> Self {
        Self {
            disabled: false,
            service_name: DEFAULT_SERVICE_NAME.to_string(),
            service_version: env!("CARGO_PKG_VERSION").to_string(),
            base_endpoint: None,
            traces_endpoint_override: None,
            metrics_endpoint_override: None,
            logs_endpoint_override: None,
            traces_protocol: OtlpProtocol::HttpProtobuf,
            metrics_protocol: OtlpProtocol::HttpProtobuf,
            logs_protocol: OtlpProtocol::HttpProtobuf,
            headers: Vec::new(),
            traces_headers: None,
            metrics_headers: None,
            logs_headers: None,
            sampler: TraceSampler::ParentBasedAlwaysOn,
            export_timeout: Duration::from_millis(DEFAULT_EXPORT_TIMEOUT_MS),
            metric_interval: Duration::from_millis(DEFAULT_METRIC_INTERVAL_MS),
            shutdown_timeout: Duration::from_millis(DEFAULT_SHUTDOWN_TIMEOUT_MS),
            log_filter: DEFAULT_LOG_FILTER.to_string(),
            trusted_callers: Vec::new(),
            trust_all_callers: false,
        }
    }
}

impl TelemetryConfig {
    pub fn from_env() -> Result<Self, TelemetryConfigError> {
        let map: HashMap<String, String> = env::vars().collect();
        Self::from_map(&map)
    }

    pub fn from_map(vars: &HashMap<String, String>) -> Result<Self, TelemetryConfigError> {
        let get = |k: &str| -> Option<String> {
            vars.get(k)
                .map(|v| v.trim().to_string())
                .filter(|v| !v.is_empty())
        };

        let disabled = match get("OTEL_SDK_DISABLED") {
            Some(v) => parse_bool("OTEL_SDK_DISABLED", &v)?,
            None => false,
        };

        let service_name =
            get("OTEL_SERVICE_NAME").unwrap_or_else(|| DEFAULT_SERVICE_NAME.to_string());

        let service_version =
            get("OTEL_SERVICE_VERSION").unwrap_or_else(|| env!("CARGO_PKG_VERSION").to_string());

        let base_endpoint = match get("OTEL_EXPORTER_OTLP_ENDPOINT") {
            Some(ep) => Some(validate_endpoint("OTEL_EXPORTER_OTLP_ENDPOINT", &ep)?),
            None => None,
        };
        let traces_endpoint_override = match get("OTEL_EXPORTER_OTLP_TRACES_ENDPOINT") {
            Some(ep) => Some(validate_endpoint(
                "OTEL_EXPORTER_OTLP_TRACES_ENDPOINT",
                &ep,
            )?),
            None => None,
        };
        let metrics_endpoint_override = match get("OTEL_EXPORTER_OTLP_METRICS_ENDPOINT") {
            Some(ep) => Some(validate_endpoint(
                "OTEL_EXPORTER_OTLP_METRICS_ENDPOINT",
                &ep,
            )?),
            None => None,
        };
        let logs_endpoint_override = match get("OTEL_EXPORTER_OTLP_LOGS_ENDPOINT") {
            Some(ep) => Some(validate_endpoint("OTEL_EXPORTER_OTLP_LOGS_ENDPOINT", &ep)?),
            None => None,
        };

        let base_protocol =
            OtlpProtocol::parse(get("OTEL_EXPORTER_OTLP_PROTOCOL").as_deref().unwrap_or(""))?;
        let traces_protocol = match get("OTEL_EXPORTER_OTLP_TRACES_PROTOCOL") {
            Some(p) => OtlpProtocol::parse(&p)?,
            None => base_protocol.clone(),
        };
        let metrics_protocol = match get("OTEL_EXPORTER_OTLP_METRICS_PROTOCOL") {
            Some(p) => OtlpProtocol::parse(&p)?,
            None => base_protocol.clone(),
        };
        let logs_protocol = match get("OTEL_EXPORTER_OTLP_LOGS_PROTOCOL") {
            Some(p) => OtlpProtocol::parse(&p)?,
            None => base_protocol,
        };

        let headers = parse_headers(get("OTEL_EXPORTER_OTLP_HEADERS").as_deref());
        let traces_headers =
            get("OTEL_EXPORTER_OTLP_TRACES_HEADERS").map(|h| parse_headers(Some(&h)));
        let metrics_headers =
            get("OTEL_EXPORTER_OTLP_METRICS_HEADERS").map(|h| parse_headers(Some(&h)));
        let logs_headers = get("OTEL_EXPORTER_OTLP_LOGS_HEADERS").map(|h| parse_headers(Some(&h)));

        let sampler = TraceSampler::parse(
            get("OTEL_TRACES_SAMPLER").as_deref().unwrap_or(""),
            get("OTEL_TRACES_SAMPLER_ARG").as_deref(),
        )?;

        let export_timeout_ms = match get("OTEL_EXPORTER_OTLP_TIMEOUT") {
            Some(raw) => parse_positive_u64("OTEL_EXPORTER_OTLP_TIMEOUT", &raw, 1)?,
            None => DEFAULT_EXPORT_TIMEOUT_MS,
        };
        let metric_interval_ms = match get("OTEL_METRIC_EXPORT_INTERVAL") {
            Some(raw) => {
                parse_positive_u64("OTEL_METRIC_EXPORT_INTERVAL", &raw, MIN_METRIC_INTERVAL_MS)?
            }
            None => DEFAULT_METRIC_INTERVAL_MS,
        };

        // Existing RUST_LOG always wins over OTEL_LOG_LEVEL.
        let log_filter = get("RUST_LOG")
            .or_else(|| get("OTEL_LOG_LEVEL"))
            .unwrap_or_else(|| DEFAULT_LOG_FILTER.to_string());

        let trusted_callers = get("ISOBOX_TRACE_TRUSTED_CALLERS")
            .map(|raw| {
                raw.split(',')
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string)
                    .collect()
            })
            .unwrap_or_default();

        let trust_all_callers = match get("ISOBOX_TRACE_ALL_CALLERS") {
            Some(v) => parse_bool("ISOBOX_TRACE_ALL_CALLERS", &v)?,
            None => false,
        };

        Ok(Self {
            disabled,
            service_name,
            service_version,
            base_endpoint,
            traces_endpoint_override,
            metrics_endpoint_override,
            logs_endpoint_override,
            traces_protocol,
            metrics_protocol,
            logs_protocol,
            headers,
            traces_headers,
            metrics_headers,
            logs_headers,
            sampler,
            export_timeout: Duration::from_millis(export_timeout_ms),
            metric_interval: Duration::from_millis(metric_interval_ms),
            shutdown_timeout: Duration::from_millis(DEFAULT_SHUTDOWN_TIMEOUT_MS),
            log_filter,
            trusted_callers,
            trust_all_callers,
        })
    }

    pub fn traces_endpoint(&self) -> Option<String> {
        self.resolve_endpoint(
            &self.traces_endpoint_override,
            &self.traces_protocol,
            "/v1/traces",
        )
    }

    pub fn metrics_endpoint(&self) -> Option<String> {
        self.resolve_endpoint(
            &self.metrics_endpoint_override,
            &self.metrics_protocol,
            "/v1/metrics",
        )
    }

    pub fn logs_endpoint(&self) -> Option<String> {
        self.resolve_endpoint(
            &self.logs_endpoint_override,
            &self.logs_protocol,
            "/v1/logs",
        )
    }

    pub fn otlp_enabled(&self) -> bool {
        self.traces_endpoint().is_some()
            || self.metrics_endpoint().is_some()
            || self.logs_endpoint().is_some()
    }

    pub fn is_trusted_caller(&self, caller: &str) -> bool {
        if self.trust_all_callers {
            return true;
        }
        let caller = caller.trim();
        !caller.is_empty()
            && self
                .trusted_callers
                .iter()
                .any(|c| c.eq_ignore_ascii_case(caller))
    }

    pub fn headers_for_traces(&self) -> &[(String, String)] {
        self.traces_headers.as_deref().unwrap_or(&self.headers)
    }

    pub fn headers_for_metrics(&self) -> &[(String, String)] {
        self.metrics_headers.as_deref().unwrap_or(&self.headers)
    }

    pub fn headers_for_logs(&self) -> &[(String, String)] {
        self.logs_headers.as_deref().unwrap_or(&self.headers)
    }

    fn resolve_endpoint(
        &self,
        override_ep: &Option<String>,
        protocol: &OtlpProtocol,
        http_suffix: &str,
    ) -> Option<String> {
        if self.disabled {
            return None;
        }
        if let Some(ep) = override_ep {
            return Some(ep.clone());
        }
        let base = self.base_endpoint.as_deref()?;
        match protocol {
            OtlpProtocol::Grpc => Some(base.to_string()),
            OtlpProtocol::HttpProtobuf => Some(append_signal_path(base, http_suffix)),
        }
    }
}

pub fn validate_endpoint(var: &'static str, raw: &str) -> Result<String, TelemetryConfigError> {
    let parsed = Url::parse(raw.trim()).map_err(|e| TelemetryConfigError::InvalidEndpoint {
        var,
        reason: format!("malformed URL: {e}"),
    })?;
    if parsed.scheme() != "http" && parsed.scheme() != "https" {
        return Err(TelemetryConfigError::InvalidEndpoint {
            var,
            reason: format!(
                "unsupported scheme '{}' (expected 'http' or 'https')",
                parsed.scheme()
            ),
        });
    }
    if parsed.host_str().is_none() {
        return Err(TelemetryConfigError::InvalidEndpoint {
            var,
            reason: "missing host".to_string(),
        });
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err(TelemetryConfigError::InvalidEndpoint {
            var,
            reason: "credentials must not be embedded in endpoint URL".to_string(),
        });
    }
    if parsed.query().is_some() || parsed.fragment().is_some() {
        return Err(TelemetryConfigError::InvalidEndpoint {
            var,
            reason: "query parameters and fragments are not permitted in endpoint URL".to_string(),
        });
    }
    Ok(raw.trim().trim_end_matches('/').to_string())
}

fn append_signal_path(base: &str, suffix: &str) -> String {
    let trimmed = base.trim_end_matches('/');
    if trimmed.ends_with(suffix) {
        trimmed.to_string()
    } else {
        format!("{trimmed}{suffix}")
    }
}

fn parse_bool(var: &'static str, raw: &str) -> Result<bool, TelemetryConfigError> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "true" | "1" | "yes" => Ok(true),
        "false" | "0" | "no" => Ok(false),
        other => Err(TelemetryConfigError::InvalidValue {
            var,
            reason: format!("invalid boolean '{other}'"),
        }),
    }
}

fn parse_positive_u64(
    var: &'static str,
    raw: &str,
    min_value: u64,
) -> Result<u64, TelemetryConfigError> {
    let val: u64 = raw
        .trim()
        .parse()
        .map_err(|_| TelemetryConfigError::InvalidValue {
            var,
            reason: format!("invalid integer '{raw}'"),
        })?;
    if val < min_value {
        return Err(TelemetryConfigError::InvalidValue {
            var,
            reason: format!("value {val} must be >= {min_value}"),
        });
    }
    Ok(val)
}

fn parse_headers(raw: Option<&str>) -> Vec<(String, String)> {
    let Some(raw) = raw else {
        return Vec::new();
    };
    raw.split(',')
        .filter_map(|pair| {
            let (k, v) = pair.split_once('=')?;
            let k = k.trim();
            let v = v.trim();
            if k.is_empty() {
                None
            } else {
                Some((k.to_string(), v.to_string()))
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_config_is_opt_in_off() {
        let cfg = TelemetryConfig::from_map(&HashMap::new()).unwrap();
        assert!(!cfg.otlp_enabled());
        assert_eq!(cfg.service_name, "isobox");
        assert_eq!(cfg.log_filter, "info");
        assert!(cfg.traces_endpoint().is_none());
        assert!(cfg.metrics_endpoint().is_none());
        assert!(cfg.logs_endpoint().is_none());
        assert!(!cfg.is_trusted_caller("gateway"));
    }

    #[test]
    fn rust_log_wins_over_otel_log_level() {
        let mut vars = HashMap::new();
        vars.insert("OTEL_LOG_LEVEL".to_string(), "debug".to_string());
        vars.insert("RUST_LOG".to_string(), "warn".to_string());
        let cfg = TelemetryConfig::from_map(&vars).unwrap();
        assert_eq!(cfg.log_filter, "warn");
    }

    #[test]
    fn base_http_and_https_endpoints_resolve_paths() {
        let mut vars = HashMap::new();
        vars.insert(
            "OTEL_EXPORTER_OTLP_ENDPOINT".to_string(),
            "https://otel.example.com:4318/".to_string(),
        );
        let cfg = TelemetryConfig::from_map(&vars).unwrap();
        assert!(cfg.otlp_enabled());
        assert_eq!(
            cfg.traces_endpoint().as_deref(),
            Some("https://otel.example.com:4318/v1/traces")
        );
        assert_eq!(
            cfg.metrics_endpoint().as_deref(),
            Some("https://otel.example.com:4318/v1/metrics")
        );
        assert_eq!(
            cfg.logs_endpoint().as_deref(),
            Some("https://otel.example.com:4318/v1/logs")
        );
    }

    #[test]
    fn otel_sdk_disabled_turns_off_export() {
        let mut vars = HashMap::new();
        vars.insert(
            "OTEL_EXPORTER_OTLP_ENDPOINT".to_string(),
            "http://127.0.0.1:4318".to_string(),
        );
        vars.insert("OTEL_SDK_DISABLED".to_string(), "true".to_string());
        let cfg = TelemetryConfig::from_map(&vars).unwrap();
        assert!(!cfg.otlp_enabled());
        assert!(cfg.traces_endpoint().is_none());
    }

    #[test]
    fn invalid_endpoints_rejected() {
        for bad in [
            "ftp://otel.example.com",
            "otel.example.com:4318",
            "http://user:pass@otel.example.com:4318",
            "https://otel.example.com/v1/traces?secret=1",
            "https://otel.example.com/v1/traces#frag",
        ] {
            let mut vars = HashMap::new();
            vars.insert("OTEL_EXPORTER_OTLP_ENDPOINT".to_string(), bad.to_string());
            assert!(
                TelemetryConfig::from_map(&vars).is_err(),
                "expected error for {bad}"
            );
        }
    }

    #[test]
    fn sampling_and_trusted_callers_parse() {
        let mut vars = HashMap::new();
        vars.insert(
            "OTEL_TRACES_SAMPLER".to_string(),
            "parentbased_traceidratio".to_string(),
        );
        vars.insert("OTEL_TRACES_SAMPLER_ARG".to_string(), "0.25".to_string());
        vars.insert(
            "ISOBOX_TRACE_TRUSTED_CALLERS".to_string(),
            "api-gateway, worker-proxy".to_string(),
        );
        let cfg = TelemetryConfig::from_map(&vars).unwrap();
        assert_eq!(cfg.sampler, TraceSampler::ParentBasedTraceIdRatio(0.25));
        assert!(cfg.is_trusted_caller("api-gateway"));
        assert!(cfg.is_trusted_caller("WORKER-PROXY"));
        assert!(!cfg.is_trusted_caller("untrusted"));

        vars.insert("OTEL_TRACES_SAMPLER_ARG".to_string(), "1.5".to_string());
        assert!(TelemetryConfig::from_map(&vars).is_err());
    }
}
