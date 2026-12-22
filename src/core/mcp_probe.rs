//! On-demand MCP protocol handshake prober (`initialize` + `tools/list`) and Schema Token estimator.
//!
//! Strictly zero background polling: runs only when invoked via `preen doctor` or the GUI "握手自检" button.
//! Supports:
//! - `Stdio` (JSON-RPC over stdin/stdout)
//! - `Streamable HTTP` (`POST` JSON or SSE frame response with `Mcp-Session-Id`)
//! - Legacy `HTTP+SSE` (`2024-11-05`: `GET` event stream -> `event: endpoint` -> `POST` JSON-RPC)

use std::{
    io::{BufRead, BufReader, Write},
    process::{Command, Stdio},
    sync::mpsc,
    thread,
    time::{Duration, Instant},
};

use anyhow::{Context, Result, bail};
use reqwest::blocking::Client;
use reqwest::header::{ACCEPT, CONTENT_TYPE, HeaderMap, HeaderName, HeaderValue};
use serde_json::{Value, json};

use crate::{
    core::model::{McpProbeReport, McpServerEntry, McpTransport, ProbedToolInfo},
    secret::expand_env_placeholders,
};

const MCP_PROTOCOL_VERSION: &str = "2025-06-18";
const LEGACY_SSE_PROTOCOL_VERSION: &str = "2024-11-05";

/// Probes a single MCP server (`stdio`, `http`, or `sse`) with a bounded timeout and estimates
/// its permanent system-prompt tool schema Token overhead.
pub fn probe_mcp_server(
    server_id: &str,
    entry: &McpServerEntry,
    timeout: Duration,
) -> McpProbeReport {
    probe_mcp_server_with_paths(None, server_id, entry, timeout)
}

/// Probes multiple MCP servers concurrently using a bounded worker pool (up to 6 threads),
/// cutting multi-server `preen doctor` and GUI Probe-All latency from `N * timeout` to `~timeout`.
pub fn probe_mcp_servers_concurrent(
    paths: &crate::platform::PreenPaths,
    targets: &[(String, McpServerEntry)],
    timeout: Duration,
) -> Vec<McpProbeReport> {
    if targets.is_empty() {
        return Vec::new();
    }
    if targets.len() == 1 {
        let (id, entry) = &targets[0];
        return vec![probe_mcp_server_with_paths(Some(paths), id, entry, timeout)];
    }
    let worker_count = targets.len().min(6);
    let next_idx = std::sync::atomic::AtomicUsize::new(0);
    let results: std::sync::Mutex<Vec<(usize, McpProbeReport)>> =
        std::sync::Mutex::new(Vec::with_capacity(targets.len()));

    thread::scope(|s| {
        for _ in 0..worker_count {
            s.spawn(|| {
                loop {
                    let idx = next_idx.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    if idx >= targets.len() {
                        break;
                    }
                    let (id, entry) = &targets[idx];
                    let rep = probe_mcp_server_with_paths(Some(paths), id, entry, timeout);
                    if let Ok(mut guard) = results.lock() {
                        guard.push((idx, rep));
                    }
                }
            });
        }
    });

    let mut collected = results.into_inner().unwrap_or_default();
    collected.sort_by_key(|(idx, _)| *idx);
    collected.into_iter().map(|(_, rep)| rep).collect()
}

pub fn probe_mcp_server_with_paths(
    paths: Option<&crate::platform::PreenPaths>,
    server_id: &str,
    entry: &McpServerEntry,
    timeout: Duration,
) -> McpProbeReport {
    let started = Instant::now();
    let outcome = match entry.transport {
        McpTransport::Stdio => probe_stdio(paths, entry, timeout),
        McpTransport::Http => probe_http_with_fallback(entry, timeout, false),
        McpTransport::Sse => probe_http_with_fallback(entry, timeout, true),
    };
    let latency_ms = started.elapsed().as_millis() as u64;

    match outcome {
        Ok((protocol_version, server_name, tools)) => {
            let estimated_tokens = tools.iter().map(|t| t.estimated_tokens).sum();
            McpProbeReport {
                server_id: server_id.to_owned(),
                transport: entry.transport.as_str().to_owned(),
                ok: true,
                latency_ms,
                protocol_version,
                server_name,
                tools,
                estimated_tokens,
                error: None,
            }
        }
        Err(err) => McpProbeReport {
            server_id: server_id.to_owned(),
            transport: entry.transport.as_str().to_owned(),
            ok: false,
            latency_ms,
            protocol_version: None,
            server_name: None,
            tools: Vec::new(),
            estimated_tokens: 0,
            error: Some(format!("{err:#}")),
        },
    }
}

fn probe_stdio(
    paths: Option<&crate::platform::PreenPaths>,
    entry: &McpServerEntry,
    timeout: Duration,
) -> Result<(Option<String>, Option<String>, Vec<ProbedToolInfo>)> {
    let raw_cmd = entry
        .command
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .context("未配置 Stdio 启动命令")?;
    let expanded_cmd = expand_env_placeholders(raw_cmd);

    let mut cmd = Command::new(&expanded_cmd);
    crate::platform::configure_hidden_process(&mut cmd);
    crate::platform::configure_isolated_process_group(&mut cmd);
    if let Some(p) = paths
        && !p.is_sandboxed()
    {
        cmd.env(
            "PATH",
            crate::core::agent_manager::build_augmented_path_env(p, None),
        );
    } else if paths.is_none()
        && let Ok(resolved) = crate::platform::PreenPaths::resolve()
        && !resolved.is_sandboxed()
    {
        cmd.env(
            "PATH",
            crate::core::agent_manager::build_augmented_path_env(&resolved, None),
        );
    }
    for arg in &entry.args {
        cmd.arg(expand_env_placeholders(arg));
    }
    for (k, v) in &entry.env {
        cmd.env(k, expand_env_placeholders(v));
    }
    cmd.stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    let mut child = cmd
        .spawn()
        .with_context(|| format!("启动 Stdio MCP 子进程失败：`{expanded_cmd}`"))?;

    let mut stdin = child.stdin.take().context("无法获取子进程 stdin")?;
    let stdout = child.stdout.take().context("无法获取子进程 stdout")?;
    let stderr = child.stderr.take();

    let stderr_handle = thread::Builder::new()
        .name("preen-mcp-stdio-err".into())
        .spawn(move || -> String {
            use std::io::Read as _;
            let mut buf = [0u8; 4096];
            if let Some(mut err_pipe) = stderr
                && let Ok(n) = err_pipe.read(&mut buf)
                && n > 0
            {
                return String::from_utf8_lossy(&buf[..n]).trim().to_string();
            }
            String::new()
        })
        .ok();

    let (tx, rx) = mpsc::channel::<Value>();
    let stdout_handle = thread::Builder::new()
        .name("preen-mcp-stdio-probe".into())
        .spawn(move || {
            let reader = BufReader::new(stdout);
            for line in reader.lines().map_while(Result::ok) {
                let trimmed = line.trim();
                if trimmed.is_empty() {
                    continue;
                }
                if let Ok(json_msg) = serde_json::from_str::<Value>(trimmed)
                    && tx.send(json_msg).is_err()
                {
                    break;
                }
            }
        })
        .ok();

    let deadline = Instant::now() + timeout;
    let init_req = build_initialize_request(MCP_PROTOCOL_VERSION);

    let result = (|| -> Result<(Option<String>, Option<String>, Vec<ProbedToolInfo>)> {
        writeln!(stdin, "{init_req}").context("发送 initialize 请求失败")?;
        stdin.flush().ok();

        let init_resp =
            wait_for_rpc_id(&rx, 1, deadline).context("等待 initialize 握手响应超时")?;
        let (protocol_version, server_name) = parse_initialize_result(&init_resp)?;

        let initialized_notif = build_initialized_notification();
        let tools_req = build_tools_list_request();
        writeln!(stdin, "{initialized_notif}").ok();
        writeln!(stdin, "{tools_req}").context("发送 tools/list 请求失败")?;
        stdin.flush().ok();

        let tools_resp = wait_for_rpc_id(&rx, 2, deadline).context("等待 tools/list 响应超时")?;
        let tools = extract_tools_from_response(&tools_resp)?;
        Ok((protocol_version, server_name, tools))
    })();

    drop(stdin);
    drop(rx);
    crate::platform::kill_process_tree_safe(&mut child);
    if let Some(h) = stdout_handle {
        let _ = h.join();
    }
    let stderr_snippet = stderr_handle
        .and_then(|h| h.join().ok())
        .unwrap_or_default();
    match result {
        Ok(ok) => Ok(ok),
        Err(err) if !stderr_snippet.is_empty() => {
            Err(err.context(format!("stderr: {stderr_snippet}")))
        }
        Err(err) => Err(err),
    }
}

fn build_custom_headers(entry: &McpServerEntry) -> HeaderMap {
    let mut headers = HeaderMap::new();
    for (k, v) in &entry.headers {
        let expanded_v = expand_env_placeholders(v);
        if let (Ok(name), Ok(val)) = (
            HeaderName::from_bytes(k.trim().as_bytes()),
            HeaderValue::from_str(expanded_v.trim()),
        ) {
            headers.insert(name, val);
        }
    }
    headers
}

fn probe_http_with_fallback(
    entry: &McpServerEntry,
    timeout: Duration,
    prefer_legacy_sse: bool,
) -> Result<(Option<String>, Option<String>, Vec<ProbedToolInfo>)> {
    let raw_url = entry
        .url
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .context("未配置 HTTP/SSE URL")?;
    let url = expand_env_placeholders(raw_url);
    let deadline = Instant::now() + timeout;

    if prefer_legacy_sse {
        match probe_legacy_sse(&url, entry, deadline) {
            Ok(ok) => Ok(ok),
            Err(sse_err) => {
                let remaining = deadline.saturating_duration_since(Instant::now());
                if remaining < Duration::from_millis(200) {
                    return Err(sse_err);
                }
                probe_streamable_http(&url, entry, remaining).map_err(|http_err| {
                    anyhow::anyhow!(
                        "SSE 握手失败（{sse_err:#}）；回退 Streamable HTTP 亦失败（{http_err:#}）"
                    )
                })
            }
        }
    } else {
        match probe_streamable_http(&url, entry, timeout) {
            Ok(ok) => Ok(ok),
            Err(http_err) => {
                // Fall back to legacy HTTP+SSE when endpoint rejects direct POST (e.g. 405/404)
                let msg = format!("{http_err:#}");
                let remaining = deadline.saturating_duration_since(Instant::now());
                if (msg.contains("405") || msg.contains("404") || msg.contains("400"))
                    && remaining >= Duration::from_millis(300)
                {
                    probe_legacy_sse(&url, entry, deadline).map_err(|_| http_err)
                } else {
                    Err(http_err)
                }
            }
        }
    }
}

fn probe_streamable_http(
    url: &str,
    entry: &McpServerEntry,
    timeout: Duration,
) -> Result<(Option<String>, Option<String>, Vec<ProbedToolInfo>)> {
    let mut headers = build_custom_headers(entry);
    headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
    headers.insert(
        ACCEPT,
        HeaderValue::from_static("application/json, text/event-stream"),
    );

    let client = Client::builder()
        .timeout(timeout)
        .default_headers(headers)
        .build()
        .context("初始化 HTTP 探测客户端失败")?;

    let deadline = Instant::now() + timeout;

    let step_timeout = |dl: Instant| -> Result<Duration> {
        let rem = dl.saturating_duration_since(Instant::now());
        if rem < Duration::from_millis(50) {
            bail!("HTTP MCP 握手总耗时超过设定超时");
        }
        Ok(rem)
    };

    let init_req = build_initialize_request(MCP_PROTOCOL_VERSION);
    let init_http = client
        .post(url)
        .timeout(step_timeout(deadline)?)
        .json(&init_req)
        .send()
        .with_context(|| format!("连接 HTTP MCP 端点失败：{url}"))?;

    let status = init_http.status();
    let session_id = init_http
        .headers()
        .get("mcp-session-id")
        .and_then(|v| v.to_str().ok())
        .map(ToOwned::to_owned);
    let body_text = init_http.text().unwrap_or_default();
    if !status.is_success() {
        bail!("HTTP 状态码异常 ({status})");
    }

    let init_resp = parse_json_or_sse(&body_text).context("解析 HTTP initialize 响应失败")?;
    let (protocol_version, server_name) = parse_initialize_result(&init_resp)?;

    // Send notifications/initialized (best-effort) + tools/list within shared deadline
    let notif = build_initialized_notification();
    if let Ok(rem) = step_timeout(deadline) {
        let mut notif_builder = client.post(url).timeout(rem).json(&notif);
        if let Some(ref sid) = session_id {
            notif_builder = notif_builder.header("Mcp-Session-Id", sid);
        }
        let _ = notif_builder.send();
    }

    let tools_req = build_tools_list_request();
    let mut tools_builder = client
        .post(url)
        .timeout(step_timeout(deadline)?)
        .json(&tools_req);
    if let Some(ref sid) = session_id {
        tools_builder = tools_builder.header("Mcp-Session-Id", sid);
    }
    let tools_http = tools_builder.send().context("请求 HTTP tools/list 失败")?;
    if !tools_http.status().is_success() {
        bail!("tools/list 返回 HTTP 状态码 {}", tools_http.status());
    }
    let tools_body = tools_http.text().unwrap_or_default();
    let tools_resp = parse_json_or_sse(&tools_body).context("解析 tools/list 响应失败")?;
    let tools = extract_tools_from_response(&tools_resp)?;

    Ok((protocol_version, server_name, tools))
}

#[derive(Debug)]
enum SseEventItem {
    Endpoint(String),
    Message(Value),
    Error(String),
}

/// Probes a legacy MCP HTTP+SSE (`2024-11-05`) endpoint:
/// 1. Opens `GET <url>` with `Accept: text/event-stream`
/// 2. Awaits `event: endpoint` with the session message POST URL
/// 3. POSTs `initialize`, `notifications/initialized`, and `tools/list` while receiving JSON-RPC
///    responses either inline on the POST reply or asynchronously over the GET SSE stream.
fn probe_legacy_sse(
    url: &str,
    entry: &McpServerEntry,
    deadline: Instant,
) -> Result<(Option<String>, Option<String>, Vec<ProbedToolInfo>)> {
    let remaining = deadline.saturating_duration_since(Instant::now());
    if remaining < Duration::from_millis(100) {
        bail!("超过最大握手等待时间");
    }

    let mut get_headers = build_custom_headers(entry);
    get_headers.insert(ACCEPT, HeaderValue::from_static("text/event-stream"));
    let stream_client = Client::builder()
        .connect_timeout(remaining.min(Duration::from_secs(5)))
        .timeout(remaining)
        .default_headers(get_headers)
        .build()
        .context("初始化 SSE 客户端失败")?;

    let mut post_headers = build_custom_headers(entry);
    post_headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
    post_headers.insert(
        ACCEPT,
        HeaderValue::from_static("application/json, text/event-stream"),
    );
    let post_client = Client::builder()
        .timeout(remaining)
        .default_headers(post_headers)
        .build()
        .context("初始化 SSE POST 客户端失败")?;

    let (tx, rx) = mpsc::channel::<SseEventItem>();
    let get_url = url.to_owned();
    thread::Builder::new()
        .name("preen-mcp-sse-probe".into())
        .spawn(move || {
            let resp = match stream_client.get(&get_url).send() {
                Ok(r) => r,
                Err(e) => {
                    let _ = tx.send(SseEventItem::Error(format!("连接 SSE 端点失败：{e}")));
                    return;
                }
            };
            if !resp.status().is_success() {
                let _ = tx.send(SseEventItem::Error(format!(
                    "SSE GET 返回状态码 ({})",
                    resp.status()
                )));
                return;
            }
            let content_type = resp
                .headers()
                .get(CONTENT_TYPE)
                .and_then(|v| v.to_str().ok())
                .unwrap_or("")
                .to_ascii_lowercase();
            if !content_type.is_empty() && !content_type.contains("text/event-stream") {
                let _ = tx.send(SseEventItem::Error(format!(
                    "SSE 端点 Content-Type 异常：{content_type}"
                )));
                return;
            }

            let reader = BufReader::new(resp);
            let mut event_name: Option<String> = None;
            let mut data_lines: Vec<String> = Vec::new();

            let flush_event = |event_name: &mut Option<String>,
                               data_lines: &mut Vec<String>,
                               tx: &mpsc::Sender<SseEventItem>|
             -> bool {
                if data_lines.is_empty() {
                    *event_name = None;
                    return true;
                }
                let payload = data_lines.join("\n");
                let trimmed = payload.trim();
                let ev = event_name.take();
                data_lines.clear();

                if trimmed.is_empty() {
                    return true;
                }

                if ev.as_deref() == Some("endpoint")
                    || (ev.is_none()
                        && (trimmed.starts_with('/')
                            || trimmed.starts_with("http://")
                            || trimmed.starts_with("https://")))
                {
                    return tx.send(SseEventItem::Endpoint(trimmed.to_owned())).is_ok();
                }

                if let Ok(val) = serde_json::from_str::<Value>(trimmed) {
                    return tx.send(SseEventItem::Message(val)).is_ok();
                }
                true
            };

            for line in reader.lines().map_while(Result::ok) {
                let line = line.trim_end_matches('\r');
                if line.is_empty() {
                    if !flush_event(&mut event_name, &mut data_lines, &tx) {
                        break;
                    }
                    continue;
                }
                if line.starts_with(':') {
                    continue;
                }
                if let Some(rest) = line.strip_prefix("event:") {
                    event_name = Some(rest.trim().to_owned());
                } else if let Some(rest) = line.strip_prefix("data:") {
                    data_lines.push(rest.strip_prefix(' ').unwrap_or(rest).to_owned());
                }
            }
            let _ = flush_event(&mut event_name, &mut data_lines, &tx);
        })
        .ok();

    // Wait for `event: endpoint`
    let endpoint_deadline = (Instant::now() + Duration::from_secs(4)).min(deadline);
    let raw_endpoint = loop {
        let now = Instant::now();
        if now >= endpoint_deadline {
            bail!("等待 SSE endpoint 事件超时");
        }
        match rx.recv_timeout(endpoint_deadline - now) {
            Ok(SseEventItem::Endpoint(ep)) => break ep,
            Ok(SseEventItem::Error(err)) => bail!("{err}"),
            Ok(SseEventItem::Message(_)) => continue,
            Err(_) => bail!("SSE 连接提前关闭或未返回 endpoint 事件"),
        }
    };
    let post_url = resolve_sse_endpoint_url(url, &raw_endpoint)?;

    // 1. Send `initialize`
    let init_req = build_initialize_request(LEGACY_SSE_PROTOCOL_VERSION);
    let init_resp = send_sse_rpc(&post_client, &post_url, &init_req, 1, &rx, deadline)
        .context("SSE initialize 握手失败")?;
    let (protocol_version, server_name) = parse_initialize_result(&init_resp)?;

    // 2. Best-effort `notifications/initialized`
    let _ = post_client
        .post(&post_url)
        .json(&build_initialized_notification())
        .send();

    // 3. Send `tools/list`
    let tools_req = build_tools_list_request();
    let tools_resp = send_sse_rpc(&post_client, &post_url, &tools_req, 2, &rx, deadline)
        .context("SSE tools/list 请求失败")?;
    let tools = extract_tools_from_response(&tools_resp)?;

    Ok((protocol_version, server_name, tools))
}

fn send_sse_rpc(
    client: &Client,
    post_url: &str,
    payload: &Value,
    expected_id: i64,
    rx: &mpsc::Receiver<SseEventItem>,
    deadline: Instant,
) -> Result<Value> {
    let resp = client
        .post(post_url)
        .json(payload)
        .send()
        .with_context(|| format!("POST SSE 消息端点失败：{post_url}"))?;
    let status = resp.status();
    let body = resp.text().unwrap_or_default();
    if !status.is_success() {
        bail!("SSE POST 返回异常状态码 ({status})");
    }
    if !body.trim().is_empty()
        && let Ok(inline) = parse_json_or_sse(&body)
        && inline.get("id").and_then(Value::as_i64) == Some(expected_id)
    {
        return Ok(inline);
    }

    loop {
        let now = Instant::now();
        if now >= deadline {
            bail!("超过最大握手等待时间");
        }
        match rx.recv_timeout(deadline - now) {
            Ok(SseEventItem::Message(msg))
                if msg.get("id").and_then(Value::as_i64) == Some(expected_id) =>
            {
                return Ok(msg);
            }
            Ok(SseEventItem::Error(err)) => bail!("{err}"),
            Ok(_) => continue,
            Err(_) => bail!("等待 SSE 响应超时或流已关闭"),
        }
    }
}

/// Resolves a relative or absolute SSE `endpoint` event path against the base SSE URL.
pub(crate) fn resolve_sse_endpoint_url(base_url: &str, endpoint: &str) -> Result<String> {
    let ep = endpoint.trim();
    if ep.is_empty() {
        bail!("SSE endpoint 地址为空");
    }
    if ep.starts_with("http://") || ep.starts_with("https://") {
        return Ok(ep.to_owned());
    }
    let Some(scheme_pos) = base_url.find("://") else {
        bail!("非法的基础 URL：{base_url}");
    };
    let after_scheme = &base_url[scheme_pos + 3..];
    let origin_end = after_scheme
        .find('/')
        .map(|idx| scheme_pos + 3 + idx)
        .unwrap_or(base_url.len());
    let origin = &base_url[..origin_end];

    if ep.starts_with('/') {
        Ok(format!("{origin}{ep}"))
    } else {
        let base_no_query = base_url.split(&['?', '#'][..]).next().unwrap_or(base_url);
        let dir = match base_no_query.rfind('/') {
            Some(pos) if pos >= origin_end => &base_no_query[..=pos],
            _ => return Ok(format!("{origin}/{ep}")),
        };
        Ok(format!("{dir}{ep}"))
    }
}

fn build_initialize_request(protocol_version: &str) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "initialize",
        "params": {
            "protocolVersion": protocol_version,
            "capabilities": {},
            "clientInfo": {
                "name": "preen-doctor",
                "version": env!("CARGO_PKG_VERSION")
            }
        }
    })
}

fn build_initialized_notification() -> Value {
    json!({
        "jsonrpc": "2.0",
        "method": "notifications/initialized"
    })
}

fn build_tools_list_request() -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": 2,
        "method": "tools/list",
        "params": {}
    })
}

fn parse_initialize_result(init_resp: &Value) -> Result<(Option<String>, Option<String>)> {
    if let Some(err) = init_resp.get("error") {
        bail!("MCP initialize 返回错误：{err}");
    }
    let init_result = init_resp.get("result").cloned().unwrap_or(Value::Null);
    let protocol_version = init_result
        .get("protocolVersion")
        .and_then(Value::as_str)
        .map(ToOwned::to_owned);
    let server_name = init_result
        .get("serverInfo")
        .and_then(|s| s.get("name"))
        .and_then(Value::as_str)
        .map(ToOwned::to_owned);
    Ok((protocol_version, server_name))
}

fn wait_for_rpc_id(
    rx: &mpsc::Receiver<Value>,
    expected_id: i64,
    deadline: Instant,
) -> Result<Value> {
    loop {
        let now = Instant::now();
        if now >= deadline {
            bail!("超过最大握手等待时间");
        }
        let msg = rx
            .recv_timeout(deadline - now)
            .map_err(|_| anyhow::anyhow!("子进程提前退出或握手超时"))?;
        if msg.get("id").and_then(Value::as_i64) == Some(expected_id) {
            return Ok(msg);
        }
    }
}

fn parse_json_or_sse(raw: &str) -> Result<Value> {
    let trimmed = raw.trim();
    if let Ok(direct) = serde_json::from_str::<Value>(trimmed) {
        return Ok(direct);
    }
    for line in trimmed.lines() {
        if let Some(data) = line.trim().strip_prefix("data:")
            && let Ok(val) = serde_json::from_str::<Value>(data.trim())
        {
            return Ok(val);
        }
    }
    bail!("响应既不是合法 JSON 也不是 SSE data 帧")
}

/// Extracts `tools` array and estimates context prompt Token cost (`~3.8 bytes/token + 10 framing tokens`).
pub fn extract_tools_from_response(resp: &Value) -> Result<Vec<ProbedToolInfo>> {
    if let Some(err) = resp.get("error") {
        bail!("tools/list 返回错误：{err}");
    }
    let Some(arr) = resp
        .get("result")
        .and_then(|r| r.get("tools"))
        .and_then(Value::as_array)
    else {
        return Ok(Vec::new());
    };

    let mut out = Vec::with_capacity(arr.len());
    for item in arr {
        let name = item
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or("unnamed")
            .to_owned();
        let description = item
            .get("description")
            .and_then(Value::as_str)
            .unwrap_or("")
            .lines()
            .next()
            .unwrap_or("")
            .trim()
            .to_owned();
        let serialized_len = serde_json::to_string(item).map(|s| s.len()).unwrap_or(64);
        // JSON Schema punctuation (`{"type":"string","properties":{...}}`) averages ~2.8 bytes per
        // BPE token (`o200k_base` / `cl100k_base`) plus ~14 tool-definition framing tokens.
        let estimated_tokens = (serialized_len * 10).div_ceil(28) + 14;
        out.push(ProbedToolInfo {
            name,
            description,
            estimated_tokens,
        });
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_sse_and_estimates_tool_schema_tokens() {
        let sse = "event: message\ndata: {\"jsonrpc\":\"2.0\",\"id\":2,\"result\":{\"tools\":[{\"name\":\"read_file\",\"description\":\"Read file contents\",\"inputSchema\":{\"type\":\"object\",\"properties\":{\"path\":{\"type\":\"string\"}}}}]}}\n\n";
        let val = parse_json_or_sse(sse).unwrap();
        let tools = extract_tools_from_response(&val).unwrap();
        assert_eq!(tools.len(), 1);
        assert_eq!(tools[0].name, "read_file");
        assert!(tools[0].estimated_tokens > 25);
    }

    #[test]
    fn resolves_relative_and_absolute_sse_endpoint_urls() {
        assert_eq!(
            resolve_sse_endpoint_url("http://127.0.0.1:8788/sse", "/messages?session=1").unwrap(),
            "http://127.0.0.1:8788/messages?session=1"
        );
        assert_eq!(
            resolve_sse_endpoint_url("https://mcp.example.com/v1/sse", "messages?s=2").unwrap(),
            "https://mcp.example.com/v1/messages?s=2"
        );
        assert_eq!(
            resolve_sse_endpoint_url("https://mcp.example.com/sse", "https://api.example.com/msg")
                .unwrap(),
            "https://api.example.com/msg"
        );
    }
}
