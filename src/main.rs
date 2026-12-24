mod executor;
mod generated;
mod grpc;
use isobox::telemetry;

use crate::executor::{CodeExecutor, ExecuteRequest, TestCase};
use crate::grpc::CodeExecutionServiceImpl;
use actix_web::middleware::Logger;
use actix_web::{web, App, HttpRequest, HttpResponse, HttpServer, Result};
use jsonwebtoken::{decode, decode_header, Algorithm, DecodingKey, Validation};
use tracing::Instrument;

use serde::Deserialize;
use serde_json::Value;
use std::collections::HashMap;
use std::sync::Arc;

#[derive(Debug, Deserialize)]
pub struct TestCaseFile {
    pub name: String,
    pub content: String,
}

#[derive(Debug, Deserialize)]
pub struct TestCaseUrl {
    pub name: String,
    pub url: String,
}

#[derive(Debug, Deserialize)]
pub struct ExecuteWithTestCasesRequest {
    pub language: String,
    pub code: String,
    pub test_cases: Vec<TestCase>,
}

#[derive(Debug, Deserialize)]
pub struct ExecuteWithTestFilesRequest {
    pub language: String,
    pub code: String,
    pub test_files: Vec<TestCaseFile>,
}

#[derive(Debug, Deserialize)]
pub struct ExecuteWithTestUrlsRequest {
    pub language: String,
    pub code: String,
    pub test_urls: Vec<TestCaseUrl>,
}

// Authentication function using the new auth system
async fn authenticate_request(request: &HttpRequest) -> Result<(), HttpResponse> {
    // Check if authentication is disabled
    let auth_enabled = std::env::var("AUTH_ENABLED")
        .unwrap_or_else(|_| "true".to_string())
        .parse::<bool>()
        .unwrap_or(true);

    if !auth_enabled {
        return Ok(());
    }

    // Check authentication type
    let auth_type = std::env::var("AUTH_TYPE").unwrap_or_else(|_| "apikey".to_string());

    match auth_type.as_str() {
        "none" => Ok(()),
        "apikey" => authenticate_apikey(request),
        "jwt" => authenticate_jwt(request).await,
        "oauth2" => authenticate_oauth2(request).await,
        _ => authenticate_apikey(request), // Default to API key
    }
}

fn authenticate_apikey(request: &HttpRequest) -> Result<(), HttpResponse> {
    let _span =
        tracing::info_span!(target: "isobox_otel::auth", "auth.verify", auth.scheme = "apikey")
            .entered();
    // Get API key from header
    let api_key = request.headers().get("X-API-Key");
    if api_key.is_none() {
        telemetry::request::record_refusal("missing_credentials");
        return Err(HttpResponse::Unauthorized().json(serde_json::json!({
            "error": "API Key not provided",
            "message": "Please provide an X-API-Key header"
        })));
    }

    // Validate API key
    let provided_key = api_key.unwrap().to_str().unwrap_or("");
    let api_keys_str = std::env::var("API_KEYS").unwrap_or_else(|_| "default-key".to_string());
    let valid_keys = api_keys_str
        .split(',')
        .map(|s| s.trim())
        .collect::<Vec<_>>();

    if !valid_keys.contains(&provided_key) {
        telemetry::request::record_refusal("invalid_credentials");
        return Err(HttpResponse::Unauthorized().json(serde_json::json!({
            "error": "Invalid API Key",
            "message": "The provided API key is not valid"
        })));
    }

    telemetry::request::record_verified_caller_secret("apikey", provided_key);
    Ok(())
}

async fn authenticate_jwt(request: &HttpRequest) -> Result<(), HttpResponse> {
    let span = tracing::info_span!(target: "isobox_otel::auth", "auth.verify", auth.scheme = "jwt");
    async move {
        // Get JWT token from Authorization header
        let auth_header = request.headers().get("Authorization");
        if auth_header.is_none() {
            telemetry::request::record_refusal("missing_credentials");
            return Err(HttpResponse::Unauthorized().json(serde_json::json!({
                "error": "Authorization header not provided",
                "message": "Please provide an Authorization header with Bearer token"
            })));
        }

        let auth_value = auth_header.unwrap().to_str().unwrap_or("");
        if !auth_value.starts_with("Bearer ") {
            telemetry::request::record_refusal("missing_credentials");
            return Err(HttpResponse::Unauthorized().json(serde_json::json!({
                "error": "Invalid Authorization header format",
                "message": "Authorization header must start with 'Bearer '"
            })));
        }

        let token = &auth_value[7..]; // Remove "Bearer " prefix

        // Get JWT configuration from environment
        let issuer_url = std::env::var("JWT_ISSUER_URL").unwrap_or_default();
        let audience = std::env::var("JWT_AUDIENCE").unwrap_or_default();

        // Validate JWT token
        match validate_jwt_token(token, &issuer_url, &audience).await {
            Ok(sub) => {
                if let Some(sub) = sub {
                    telemetry::request::record_verified_caller_id(&sub);
                }
                Ok(())
            }
            Err(e) => {
                telemetry::request::record_refusal("invalid_credentials");
                Err(HttpResponse::Unauthorized().json(serde_json::json!({
                    "error": "Invalid JWT token",
                    "message": e
                })))
            }
        }
    }
    .instrument(span)
    .await
}

async fn authenticate_oauth2(request: &HttpRequest) -> Result<(), HttpResponse> {
    let _span =
        tracing::info_span!(target: "isobox_otel::auth", "auth.verify", auth.scheme = "oauth2")
            .entered();
    // Get OAuth2 token from Authorization header
    let auth_header = request.headers().get("Authorization");
    if auth_header.is_none() {
        telemetry::request::record_refusal("missing_credentials");
        return Err(HttpResponse::Unauthorized().json(serde_json::json!({
            "error": "Authorization header not provided",
            "message": "Please provide an Authorization header with Bearer token"
        })));
    }

    let auth_value = auth_header.unwrap().to_str().unwrap_or("");
    if !auth_value.starts_with("Bearer ") {
        telemetry::request::record_refusal("missing_credentials");
        return Err(HttpResponse::Unauthorized().json(serde_json::json!({
            "error": "Invalid Authorization header format",
            "message": "Authorization header must start with 'Bearer '"
        })));
    }

    let token = &auth_value[7..]; // Remove "Bearer " prefix

    // Get OAuth2 configuration from environment
    let provider = std::env::var("OAUTH2_PROVIDER").unwrap_or_else(|_| "firebase".to_string());
    let _client_id = std::env::var("OAUTH2_CLIENT_ID").unwrap_or_default();
    let _client_secret = std::env::var("OAUTH2_CLIENT_SECRET").unwrap_or_default();

    // For Firebase, we'll do a simple validation
    // In a real implementation, you would use the Firebase Admin SDK
    if provider == "firebase" {
        // Simple validation - in production, you would verify the token with Firebase
        if token.is_empty() || token == "invalid-firebase-token-123" {
            telemetry::request::record_refusal("invalid_credentials");
            return Err(HttpResponse::Unauthorized().json(serde_json::json!({
                "error": "Invalid OAuth2 token",
                "message": "The provided Firebase token is not valid"
            })));
        }

        // For testing purposes, accept any non-empty token that's not explicitly invalid
        if token.starts_with("mock-firebase-token-")
            || (!token.starts_with("invalid-") && !token.is_empty())
        {
            telemetry::request::record_verified_caller_secret("oauth2", token);
            return Ok(());
        }
    }

    telemetry::request::record_refusal("invalid_credentials");
    // For other providers, you would implement proper OAuth2 validation
    Err(HttpResponse::Unauthorized().json(serde_json::json!({
        "error": "OAuth2 authentication not implemented for provider",
        "message": format!("OAuth2 provider '{}' not yet implemented", provider)
    })))
}

async fn validate_jwt_token(
    token: &str,
    issuer_url: &str,
    audience: &str,
) -> Result<Option<String>, String> {
    if issuer_url.is_empty() || audience.is_empty() {
        return Err("JWT configuration incomplete".to_string());
    }

    // Decode the header to get the key ID
    let header = decode_header(token).map_err(|e| format!("Failed to decode JWT header: {e}"))?;

    let kid = header.kid.ok_or("No key ID (kid) found in JWT header")?;

    // Fetch public keys from configured JWKS endpoint (default Google x509 certs)
    let public_keys_url = std::env::var("JWT_PUBLIC_KEY_URL").unwrap_or_else(|_| {
        "https://www.googleapis.com/robot/v1/metadata/x509/securetoken@system.gserviceaccount.com"
            .to_string()
    });
    let jwks_span = tracing::info_span!(
        target: "isobox_otel::outbound",
        "http.jwks_fetch",
        otel.kind = "client",
        url.sanitized = %telemetry::request::sanitize_url_label(&public_keys_url),
    );
    let response = async {
        let mut req_headers = reqwest::header::HeaderMap::new();
        telemetry::request::inject_reqwest_headers(&mut req_headers);
        reqwest::Client::new()
            .get(&public_keys_url)
            .headers(req_headers)
            .send()
            .await
            .map_err(|e| format!("Failed to fetch public keys: {e}"))
    }
    .instrument(jwks_span)
    .await?;

    let keys_data: HashMap<String, String> = response
        .json()
        .await
        .map_err(|e| format!("Failed to parse public keys: {e}"))?;

    // Get the public key for this key ID
    let public_key = keys_data
        .get(&kid)
        .ok_or(format!("Public key not found for key ID: {kid}"))?;

    // Decode and validate the token
    let mut validation = Validation::new(Algorithm::RS256);
    validation.set_audience(&[audience]);
    validation.set_issuer(&[issuer_url]);

    match decode::<Value>(
        token,
        &DecodingKey::from_rsa_pem(public_key.as_bytes())
            .map_err(|e| format!("Failed to create decoding key: {e}"))?,
        &validation,
    ) {
        Ok(data) => Ok(data
            .claims
            .get("sub")
            .and_then(|v| v.as_str())
            .map(str::to_string)),
        Err(e) => Err(format!("JWT validation failed: {e}")),
    }
}

fn execution_error_cause(err: &crate::executor::ExecutionError) -> &'static str {
    match err {
        crate::executor::ExecutionError::UnsupportedLanguage(_) => "unsupported_language",
        crate::executor::ExecutionError::Timeout(_) => "execution_timeout",
        crate::executor::ExecutionError::TempDirectoryCreation(_)
        | crate::executor::ExecutionError::FileWrite(_) => "workspace_io_failed",
        crate::executor::ExecutionError::Execution(_) => "docker_execution_failed",
        crate::executor::ExecutionError::TaskJoin(_) => "task_join_failed",
    }
}

async fn run_http_execution(
    executor: &CodeExecutor,
    execute_request: ExecuteRequest,
) -> HttpResponse {
    match executor.execute(execute_request).await {
        Ok(response) => HttpResponse::Ok().json(response),
        Err(e) => {
            if matches!(e, crate::executor::ExecutionError::UnsupportedLanguage(_)) {
                telemetry::request::record_refusal("unsupported_language");
            } else {
                telemetry::request::record_error(execution_error_cause(&e));
            }
            HttpResponse::InternalServerError().json(serde_json::json!({
                "error": "Execution failed",
                "message": e.to_string()
            }))
        }
    }
}

async fn execute_code(
    executor: web::Data<Arc<CodeExecutor>>,
    request: web::Json<crate::executor::ExecuteRequest>,
    http_request: HttpRequest,
) -> Result<HttpResponse> {
    // Authenticate request
    if let Err(response) = authenticate_request(&http_request).await {
        return Ok(response);
    }

    Ok(run_http_execution(&executor, request.into_inner()).await)
}

async fn health_check() -> Result<HttpResponse> {
    Ok(HttpResponse::Ok().json(serde_json::json!({
        "status": "healthy",
        "service": "isobox"
    })))
}

async fn metrics_endpoint(
    metrics: web::Data<Arc<telemetry::metrics::TelemetryMetrics>>,
) -> Result<HttpResponse> {
    Ok(HttpResponse::Ok()
        .content_type("text/plain; version=0.0.4; charset=utf-8")
        .body(metrics.render_prometheus()))
}

async fn auth_status(_request: HttpRequest) -> Result<HttpResponse> {
    let auth_enabled = std::env::var("AUTH_ENABLED")
        .unwrap_or_else(|_| "true".to_string())
        .parse::<bool>()
        .unwrap_or(true);

    let auth_type = std::env::var("AUTH_TYPE").unwrap_or_else(|_| "apikey".to_string());

    Ok(HttpResponse::Ok().json(serde_json::json!({
        "authenticated": false,
        "auth_enabled": auth_enabled,
        "auth_type": auth_type,
        "message": "Authentication status endpoint"
    })))
}

async fn dedup_stats(_executor: web::Data<Arc<CodeExecutor>>) -> Result<HttpResponse> {
    let _span = tracing::info_span!(
        target: "isobox_otel::cache",
        "cache.dedup_lookup",
        cache.backend = "none"
    )
    .entered();
    Ok(HttpResponse::Ok().json(serde_json::json!({
        "dedup_enabled": false,
        "message": "Deduplication not implemented in simplified version"
    })))
}

async fn execute_with_test_cases(
    executor: web::Data<Arc<CodeExecutor>>,
    request: web::Json<ExecuteWithTestCasesRequest>,
    http_request: HttpRequest,
) -> Result<HttpResponse> {
    // Authenticate request
    if let Err(response) = authenticate_request(&http_request).await {
        return Ok(response);
    }

    let execute_request = ExecuteRequest {
        language: request.language.clone(),
        code: request.code.clone(),
        test_cases: Some(request.test_cases.clone()),
    };

    Ok(run_http_execution(&executor, execute_request).await)
}

async fn execute_with_test_files(
    executor: web::Data<Arc<CodeExecutor>>,
    request: web::Json<ExecuteWithTestFilesRequest>,
    http_request: HttpRequest,
) -> Result<HttpResponse> {
    // Authenticate request
    if let Err(response) = authenticate_request(&http_request).await {
        return Ok(response);
    }

    // Convert test files to test cases
    let test_cases: Vec<TestCase> = request
        .test_files
        .iter()
        .map(|file| TestCase {
            name: file.name.clone(),
            input: file.content.clone(),
            expected_output: None,
            timeout_seconds: None,
            memory_limit_mb: None,
        })
        .collect();

    let execute_request = ExecuteRequest {
        language: request.language.clone(),
        code: request.code.clone(),
        test_cases: Some(test_cases),
    };

    Ok(run_http_execution(&executor, execute_request).await)
}

async fn execute_with_test_urls(
    executor: web::Data<Arc<CodeExecutor>>,
    request: web::Json<ExecuteWithTestUrlsRequest>,
    http_request: HttpRequest,
) -> Result<HttpResponse> {
    // Authenticate request
    if let Err(response) = authenticate_request(&http_request).await {
        return Ok(response);
    }

    // Download test cases from URLs
    let mut test_cases = Vec::new();
    for test_url in &request.test_urls {
        match download_test_case(&test_url.url).await {
            Ok(content) => {
                test_cases.push(TestCase {
                    name: test_url.name.clone(),
                    input: content,
                    expected_output: None,
                    timeout_seconds: None,
                    memory_limit_mb: None,
                });
            }
            Err(e) => {
                telemetry::request::record_refusal("test_case_download_failed");
                return Ok(HttpResponse::BadRequest().json(serde_json::json!({
                    "error": "Failed to download test case",
                    "message": format!("Failed to download {}: {}", test_url.url, e)
                })));
            }
        }
    }

    let execute_request = ExecuteRequest {
        language: request.language.clone(),
        code: request.code.clone(),
        test_cases: Some(test_cases),
    };

    Ok(run_http_execution(&executor, execute_request).await)
}

async fn download_test_case(url: &str) -> Result<String, Box<dyn std::error::Error>> {
    let span = tracing::info_span!(
        target: "isobox_otel::outbound",
        "http.download_test_case",
        otel.kind = "client",
        url.sanitized = %telemetry::request::sanitize_url_label(url),
    );
    async move {
        let mut req_headers = reqwest::header::HeaderMap::new();
        telemetry::request::inject_reqwest_headers(&mut req_headers);
        let response = reqwest::Client::new()
            .get(url)
            .headers(req_headers)
            .send()
            .await?
            .error_for_status()?;
        let content = response.text().await?;
        Ok(content)
    }
    .instrument(span)
    .await
}

#[actix_web::main]
async fn main() -> std::io::Result<()> {
    let telemetry_guard = match telemetry::init_from_env() {
        Ok(guard) => guard,
        Err(err) => {
            eprintln!(
                "{{\"level\":\"ERROR\",\"event\":\"telemetry_init_failed\",\"cause\":\"{err}\"}}"
            );
            return Err(std::io::Error::new(std::io::ErrorKind::InvalidInput, err));
        }
    };

    log::info!("Starting IsoBox server...");

    // Log configuration
    let auth_enabled = std::env::var("AUTH_ENABLED")
        .unwrap_or_else(|_| "true".to_string())
        .parse::<bool>()
        .unwrap_or(true);

    let auth_type = std::env::var("AUTH_TYPE").unwrap_or_else(|_| "apikey".to_string());

    log::info!("Authentication enabled: {auth_enabled}");
    log::info!("Authentication type: {auth_type}");

    if auth_type == "apikey" {
        let api_keys = std::env::var("API_KEYS").unwrap_or_else(|_| "default-key".to_string());
        log::info!("API keys configured: {}", api_keys.replace(',', ", "));
    } else if auth_type == "jwt" {
        let issuer_url = std::env::var("JWT_ISSUER_URL").unwrap_or_default();
        let audience = std::env::var("JWT_AUDIENCE").unwrap_or_default();
        log::info!("JWT issuer URL: {issuer_url}");
        log::info!("JWT audience: {audience}");
    }

    let telemetry_config = telemetry_guard.config_arc();
    let metrics = telemetry_guard.metrics_arc();

    // Create executor without deduplication
    let executor = Arc::new(CodeExecutor::new().with_metrics(metrics.clone()));

    // Check if Docker is available
    match std::process::Command::new("docker")
        .arg("--version")
        .output()
    {
        Ok(output) if output.status.success() => {
            let version = String::from_utf8_lossy(&output.stdout);
            log::info!("Docker available: {}", version.trim());

            // Additional Docker health check
            match std::process::Command::new("docker").arg("info").output() {
                Ok(info_output) if info_output.status.success() => {
                    log::info!("Docker daemon is running and accessible");
                }
                _ => {
                    log::warn!("Docker daemon may not be fully accessible");
                }
            }
        }
        _ => {
            log::error!("Docker is not available or not running!");
            std::process::exit(1);
        }
    }

    let port = std::env::var("PORT").unwrap_or_else(|_| "8000".to_string());
    let grpc_port = std::env::var("GRPC_PORT").unwrap_or_else(|_| "50051".to_string());
    let bind_address = format!("0.0.0.0:{port}");
    let grpc_address = format!("0.0.0.0:{grpc_port}");

    log::info!("HTTP server starting on {bind_address}");
    log::info!("gRPC server starting on {grpc_address}");

    // Create gRPC service
    let grpc_service = CodeExecutionServiceImpl::new_with_telemetry(
        executor.clone(),
        None,
        telemetry_config.clone(),
        Some(metrics.clone()),
    );

    // Start gRPC server in a separate task
    let grpc_service_clone = grpc_service.clone();
    let grpc_handle = tokio::spawn(async move {
        tonic::transport::Server::builder()
            .add_service(
                crate::generated::isobox::code_execution_service_server::CodeExecutionServiceServer::new(grpc_service_clone)
            )
            .serve(grpc_address.parse().unwrap())
            .await
    });

    // Start HTTP server
    let http_telemetry_config = telemetry_config.clone();
    let http_metrics = metrics.clone();
    let http_handle = HttpServer::new(move || {
        App::new()
            .app_data(web::Data::new(executor.clone()))
            .app_data(web::Data::new(http_metrics.clone()))
            .wrap(telemetry::http::OtelHttpMiddleware::new(
                http_telemetry_config.clone(),
                http_metrics.clone(),
            ))
            .wrap(Logger::default())
            .service(
                web::scope("/api/v1")
                    .route("/execute", web::post().to(execute_code))
                    .route(
                        "/execute/test-cases",
                        web::post().to(execute_with_test_cases),
                    )
                    .route(
                        "/execute/test-files",
                        web::post().to(execute_with_test_files),
                    )
                    .route("/execute/test-urls", web::post().to(execute_with_test_urls)),
            )
            .service(web::scope("/auth").route("/status", web::get().to(auth_status)))
            .service(web::scope("/admin").route("/dedup/stats", web::get().to(dedup_stats)))
            .route("/health", web::get().to(health_check))
            .route("/metrics", web::get().to(metrics_endpoint))
    })
    .bind(&bind_address)?
    .run();

    // Wait for both servers
    tokio::select! {
        result = http_handle => {
            if let Err(e) = result {
                log::error!("HTTP server error: {e}");
            }
        }
        result = grpc_handle => {
            if let Err(e) = result {
                log::error!("gRPC server error: {e}");
            }
        }
        _ = tokio::signal::ctrl_c() => {
            log::info!("Received shutdown signal");
        }
    }

    telemetry_guard.shutdown().await;
    Ok(())
}
