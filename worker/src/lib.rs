//! Pure-WASM Cloudflare Worker exposing crates.io HTTP API MCP tools over
//! stateless Streamable HTTP MCP (`/mcp`, `/`, `/health`).

use anyhow::{Result, anyhow};
use async_trait::async_trait;
use crates_io_publisher_mcp::http_backend::{HttpBackend, HttpMethod, HttpResponse};
use crates_io_publisher_mcp::mode::Mode;
use crates_io_publisher_mcp::worker_core::{CratesHttpService, WorkerConfig};
use serde_json::{Value, json};
use worker::{Context, Env, Fetch, Headers, Method, Request, RequestInit, Response, event};

const SERVER_NAME: &str = "cratesdotio-mcp";
const SERVER_VERSION: &str = env!("CARGO_PKG_VERSION");
const DEFAULT_PROTOCOL_VERSION: &str = "2025-06-18";

#[derive(Clone, Default)]
struct WorkerHttpClient;

#[async_trait]
impl HttpBackend for WorkerHttpClient {
    async fn request(
        &self,
        method: HttpMethod,
        url: &str,
        headers: &[(&str, &str)],
        body: Option<&str>,
    ) -> Result<HttpResponse> {
        let url = url.to_string();
        let headers: Vec<(String, String)> = headers
            .iter()
            .map(|(k, v)| ((*k).to_string(), (*v).to_string()))
            .collect();
        let body = body.map(str::to_string);
        let (sender, receiver) = futures::channel::oneshot::channel();
        wasm_bindgen_futures::spawn_local(async move {
            let result = request_inner(method, &url, &headers, body.as_deref()).await;
            let _ = sender.send(result);
        });
        receiver
            .await
            .map_err(|_| anyhow!("worker fetch task dropped before completing"))?
    }
}

async fn request_inner(
    method: HttpMethod,
    url: &str,
    headers: &[(String, String)],
    body: Option<&str>,
) -> Result<HttpResponse> {
    let request_headers = Headers::new();
    for (k, v) in headers {
        request_headers
            .set(k, v)
            .map_err(|e| anyhow!("setting header {k}: {e}"))?;
    }

    let worker_method = match method {
        HttpMethod::Get => Method::Get,
        HttpMethod::Post => Method::Post,
        HttpMethod::Put => Method::Put,
        HttpMethod::Patch => Method::Patch,
        HttpMethod::Delete => Method::Delete,
    };

    let mut init = RequestInit::new();
    if !is_https(url) {
        return Err(anyhow!("HTTPS required"));
    }
    init.with_redirect(worker::RequestRedirect::Error)
        .with_method(worker_method)
        .with_headers(request_headers);
    if let Some(body) = body {
        init.with_body(Some(wasm_bindgen::JsValue::from_str(body)));
    }

    let request = Request::new_with_init(url, &init)
        .map_err(|e| anyhow!("building request to {url}: {e}"))?;
    let mut response = Fetch::Request(request)
        .send()
        .await
        .map_err(|e| anyhow!("fetching {url}: {e}"))?;

    let status = response.status_code();
    let text = response
        .text()
        .await
        .map_err(|e| anyhow!("reading body from {url}: {e}"))?;

    Ok(HttpResponse { status, body: text })
}

fn env_var(env: &Env, key: &str) -> Option<String> {
    env.var(key)
        .ok()
        .map(|v| v.to_string())
        .or_else(|| env.secret(key).ok().map(|v| v.to_string()))
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty())
}

fn parse_mode(env: &Env) -> Mode {
    match env_var(env, "CRATES_MCP_MODE").as_deref() {
        Some("write") => Mode::Write,
        Some("publish") => Mode::Publish,
        Some("admin") => Mode::Admin,
        _ => Mode::ReadOnly,
    }
}

fn service_from_env(env: &Env) -> Result<CratesHttpService<WorkerHttpClient>> {
    let mode = parse_mode(env);
    let base_url = env_var(env, "CRATES_MCP_BASE_URL");
    let api_token =
        env_var(env, "CRATES_IO_TOKEN").or_else(|| env_var(env, "CARGO_REGISTRY_TOKEN"));
    let session_cookie = env_var(env, "CRATES_IO_COOKIE");
    let config = WorkerConfig::new(mode, base_url, api_token, session_cookie)?;
    Ok(CratesHttpService::new(WorkerHttpClient, config))
}

fn cors(mut response: Response) -> worker::Result<Response> {
    let headers = response.headers_mut();
    headers.set("Vary", "Origin")?;
    headers.set(
        "Access-Control-Allow-Headers",
        "Content-Type, Authorization, X-API-Key, Mcp-Session-Id, MCP-Protocol-Version",
    )?;
    headers.set("Access-Control-Allow-Methods", "GET, POST, OPTIONS")?;
    headers.set(
        "Access-Control-Expose-Headers",
        "Mcp-Session-Id, MCP-Protocol-Version",
    )?;
    Ok(response)
}

fn json_response(value: &Value) -> worker::Result<Response> {
    cors(Response::from_json(value)?)
}

fn rpc_error(id: Value, code: i64, message: &str) -> worker::Result<Response> {
    json_response(&json!({
        "jsonrpc": "2.0",
        "id": id,
        "error": { "code": code, "message": message }
    }))
}

fn tool_result(text: String) -> Value {
    json!({
        "content": [{ "type": "text", "text": text }],
        "isError": false
    })
}

fn tool_error(message: String) -> Value {
    json!({
        "content": [{ "type": "text", "text": message }],
        "isError": true
    })
}

fn authorized(req: &Request, env: &Env) -> bool {
    let expected = ["MCP_API_KEY", "CRATES_MCP_API_KEY", "MCP_AUTH_TOKEN"]
        .iter()
        .find_map(|name| env_var(env, name));
    let Some(expected) = expected else {
        return false;
    };
    let bearer = req
        .headers()
        .get("Authorization")
        .ok()
        .flatten()
        .and_then(|v| {
            v.split_once(' ').and_then(|(scheme, key)| {
                scheme
                    .eq_ignore_ascii_case("Bearer")
                    .then(|| key.trim().to_owned())
            })
        });
    let api_key = req.headers().get("X-API-Key").ok().flatten();
    bearer.is_some_and(|v| constant_time_eq(v.as_bytes(), expected.as_bytes()))
        || api_key.is_some_and(|v| constant_time_eq(v.as_bytes(), expected.as_bytes()))
}

fn constant_time_eq(left: &[u8], right: &[u8]) -> bool {
    if left.len() != right.len() {
        return false;
    }
    let mut diff = 0u8;
    for (a, b) in left.iter().zip(right.iter()) {
        diff |= a ^ b;
    }
    diff == 0
}

async fn handle_rpc(mut req: Request, env: &Env) -> worker::Result<Response> {
    let body: Value = match req.json().await {
        Ok(payload) => payload,
        Err(error) => {
            return rpc_error(Value::Null, -32700, &format!("Parse error: {error}"))
                .map(|r| r.with_status(400));
        }
    };
    let Ok(service) = service_from_env(env) else {
        return cors(Response::error("Invalid CRATES_MCP_BASE_URL", 500)?);
    };
    if body.get("jsonrpc").and_then(Value::as_str) != Some("2.0")
        || body.get("method").and_then(Value::as_str).is_none()
        || body
            .get("id")
            .is_some_and(|id| !id.is_number() && !id.is_string())
    {
        return cors(Response::from_json(&json!({"jsonrpc":"2.0","id":null,"error":{"code":-32600,"message":"Invalid Request"}}))?.with_status(400));
    }
    if body.get("id").is_none() {
        return cors(Response::empty()?.with_status(202));
    }
    match handle_one(&service, body).await {
        Some(resp) => json_response(&resp),
        None => cors(Response::empty()?.with_status(202)),
    }
}

async fn handle_one(
    service: &CratesHttpService<WorkerHttpClient>,
    payload: Value,
) -> Option<Value> {
    let id = payload.get("id").cloned().unwrap_or(Value::Null);
    let method = payload.get("method").and_then(Value::as_str).unwrap_or("");
    let params = payload.get("params").cloned().unwrap_or_else(|| json!({}));

    match method {
        "initialize" => {
            let protocol = DEFAULT_PROTOCOL_VERSION;
            Some(json!({
                "jsonrpc": "2.0",
                "id": id,
                "result": {
                    "protocolVersion": protocol,
                    "capabilities": { "tools": { "listChanged": false } },
                    "serverInfo": { "name": SERVER_NAME, "version": SERVER_VERSION },
                    "instructions": "MCP server for crates.io HTTP API tools (Cloudflare Worker). Local cargo/filesystem tools (scaffold_crate, publish_crate, generate_publish_workflow) are only available in the native binary."
                }
            }))
        }
        "ping" => Some(json!({ "jsonrpc": "2.0", "id": id, "result": {} })),
        "tools/list" => Some(json!({
            "jsonrpc": "2.0",
            "id": id,
            "result": { "tools": service.tools() }
        })),
        "tools/call" => {
            let name = params.get("name").and_then(Value::as_str).unwrap_or("");
            let arguments = params
                .get("arguments")
                .cloned()
                .unwrap_or_else(|| json!({}));
            let target = service.config().audit_target(name, &arguments);
            let outcome = service.call_tool(name, arguments).await;
            if let Some(target) = target {
                worker::console_log!(
                    "{}",
                    json!({
                        "event": "registry_audit",
                        "mode": service.config().mode.as_str(),
                        "action": name,
                        "target": target,
                        "result": if outcome.is_ok() { "success" } else { "failure" }
                    })
                );
            }
            let result = match outcome {
                Ok(text) => tool_result(text),
                Err(err) => tool_error(format!("{err:#}")),
            };
            Some(json!({ "jsonrpc": "2.0", "id": id, "result": result }))
        }
        _ => Some(json!({
            "jsonrpc": "2.0",
            "id": id,
            "error": { "code": -32601, "message": format!("Method not found: {method}") }
        })),
    }
}

#[event(fetch)]
async fn main(req: Request, env: Env, _ctx: Context) -> worker::Result<Response> {
    let origin = req.headers().get("Origin")?;
    if let Some(value) = origin.as_deref() {
        let allowed = env_var(&env, "MCP_ALLOWED_ORIGINS").unwrap_or_default();
        if !origin_allowed(value, &req.url()?.origin().ascii_serialization(), &allowed) {
            return Response::error("Origin not allowed", 403);
        }
    }
    let mut response = dispatch(req, env).await?;
    if let Some(value) = origin {
        response
            .headers_mut()
            .set("Access-Control-Allow-Origin", &value)?;
    }
    Ok(response)
}

fn origin_allowed(origin: &str, own: &str, allowed: &str) -> bool {
    let Ok(parsed) = worker::Url::parse(origin) else {
        return false;
    };
    parsed.scheme() == "https"
        && parsed.origin().ascii_serialization() == origin
        && (origin == own || allowed.split(',').any(|v| v.trim() == origin))
}

#[test]
fn configured_http_origins_are_rejected() {
    let own = "https://worker.example";
    for origin in [
        "http://app.example",
        "http://localhost:3000",
        "http://127.0.0.1:8080",
    ] {
        assert!(!origin_allowed(origin, own, origin));
    }
}

#[test]
fn exact_browser_origins_only() {
    let own = "https://worker.example";
    let allowed = "https://app.example, https://other.example";
    assert!(origin_allowed(own, own, ""));
    assert!(origin_allowed("https://other.example", own, allowed));
    for denied in [
        "https://app.example.evil",
        "https://app.example:8443",
        "http://app.example",
        "null",
        "*",
    ] {
        assert!(!origin_allowed(denied, own, allowed));
    }
}

async fn dispatch(req: Request, env: Env) -> worker::Result<Response> {
    let path = req.path();
    if req
        .headers()
        .get("MCP-Protocol-Version")?
        .is_some_and(|v| v != DEFAULT_PROTOCOL_VERSION)
    {
        return Response::error("Unsupported MCP version", 400);
    }
    if req.method() == Method::Options {
        return cors(Response::empty()?.with_status(204));
    }
    if path == "/health" {
        let mode = parse_mode(&env);
        return json_response(&json!({
            "status": "ok",
            "service": SERVER_NAME,
            "version": SERVER_VERSION,
            "mode": mode.as_str(),
            "transport": "streamable-http",
            "runtime": "cloudflare-workers"
        }));
    }
    if path != "/" && path != "/mcp" && !path.starts_with("/mcp/") {
        return cors(Response::error("Not found", 404)?);
    }
    if req.method() != Method::Post {
        return cors(Response::error("Use POST for Streamable HTTP MCP", 405)?);
    }
    if !authorized(&req, &env) {
        return cors(Response::error("Unauthorized", 401)?);
    }
    handle_rpc(req, &env).await
}

fn is_https(url: &str) -> bool {
    worker::Url::parse(url).is_ok_and(|u| u.scheme() == "https" && u.has_host())
}

#[test]
fn requires_https_regardless_of_case() {
    assert!(is_https("HTTPS://example.com/v1"));
    assert!(is_https("hTtPs://example.com/v1"));
    assert!(!is_https("http://example.com"));
    assert!(!is_https("https://"));
}
