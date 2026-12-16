//! On-demand MCP protocol handshake prober (`initialize` + `tools/list`) and Schema Token estimator.
//!
//! Strictly zero background polling: runs only when invoked via `preen doctor` or the GUI "握手自检" button.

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

/// Probes a single MCP server (`stdio`, `http`, or `sse`) with a bounded timeout and estimates
/// its permanent system-prompt tool schema Token overhead.
pub fn probe_mcp_server(
    server_id: &str,
    entry: &McpServerEntry,
    timeout: Duration,
) -> McpProbeReport {
    let started = Instant::now();
    let outcome = match entry.transport {
        McpTransport::Stdio => probe_stdio(entry, timeout),
        McpTransport::Http | McpTransport::Sse => probe_http(entry, timeout),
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
    for arg in &entry.args {
        cmd.arg(expand_env_placeholders(arg));
    }
    for (k, v) in &entry.env {
        cmd.env(k, expand_env_placeholders(v));
    }
    cmd.stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());

    let mut child = cmd
        .spawn()
        .with_context(|| format!("启动 Stdio MCP 子进程失败：`{expanded_cmd}`"))?;

    let mut stdin = child.stdin.take().context("无法获取子进程 stdin")?;
    let stdout = child.stdout.take().context("无法获取子进程 stdout")?;

    let (tx, rx) = mpsc::channel::<Value>();
    thread::Builder::new()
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

    let init_req = json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "initialize",
        "params": {
            "protocolVersion": MCP_PROTOCOL_VERSION,
            "capabilities": {},
            "clientInfo": {
                "name": "preen-doctor",
                "version": env!("CARGO_PKG_VERSION")
            }
        }
    });

    let result = (|| -> Result<(Option<String>, Option<String>, Vec<ProbedToolInfo>)> {
        writeln!(stdin, "{init_req}").context("发送 initialize 请求失败")?;
        stdin.flush().ok();

        let init_resp = wait_for_rpc_id(&rx, 1, deadline).context("等待 initialize 握手响应超时")?;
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

        let initialized_notif = json!({
            "jsonrpc": "2.0",
            "method": "notifications/initialized"
        });
        let tools_req = json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "tools/list",
            "params": {}
        });
        writeln!(stdin, "{initialized_notif}").ok();
        writeln!(stdin, "{tools_req}").context("发送 tools/list 请求失败")?;
        stdin.flush().ok();

        let tools_resp = wait_for_rpc_id(&rx, 2, deadline).context("等待 tools/list 响应超时")?;
        let tools = extract_tools_from_response(&tools_resp)?;
        Ok((protocol_version, server_name, tools))
    })();

    drop(stdin);
    let _ = child.kill();
    let _ = child.wait();
    result
}

fn wait_for_rpc_id(rx: &mpsc::Receiver<Value>, expected_id: i64, deadline: Instant) -> Result<Value> {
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

fn probe_http(
    entry: &McpServerEntry,
    timeout: Duration,
) -> Result<(Option<String>, Option<String>, Vec<ProbedToolInfo>)> {
    let raw_url = entry
        .url
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .context("未配置 HTTP/SSE URL")?;
    let url = expand_env_placeholders(raw_url);

    let mut headers = HeaderMap::new();
    headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
    headers.insert(
        ACCEPT,
        HeaderValue::from_static("application/json, text/event-stream"),
    );
    for (k, v) in &entry.headers {
        let expanded_v = expand_env_placeholders(v);
        if let (Ok(name), Ok(val)) = (
            HeaderName::from_bytes(k.trim().as_bytes()),
            HeaderValue::from_str(expanded_v.trim()),
        ) {
            headers.insert(name, val);
        }
    }

    let client = Client::builder()
        .timeout(timeout)
        .default_headers(headers)
        .build()
        .context("初始化 HTTP 探测客户端失败")?;

    let init_req = json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "initialize",
        "params": {
            "protocolVersion": MCP_PROTOCOL_VERSION,
            "capabilities": {},
            "clientInfo": {
                "name": "preen-doctor",
                "version": env!("CARGO_PKG_VERSION")
            }
        }
    });

    let init_http = client
        .post(&url)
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

    // Send notifications/initialized (best-effort) + tools/list
    let notif = json!({
        "jsonrpc": "2.0",
        "method": "notifications/initialized"
    });
    let mut notif_builder = client.post(&url).json(&notif);
    if let Some(ref sid) = session_id {
        notif_builder = notif_builder.header("Mcp-Session-Id", sid);
    }
    let _ = notif_builder.send();

    let tools_req = json!({
        "jsonrpc": "2.0",
        "id": 2,
        "method": "tools/list",
        "params": {}
    });
    let mut tools_builder = client.post(&url).json(&tools_req);
    if let Some(ref sid) = session_id {
        tools_builder = tools_builder.header("Mcp-Session-Id", sid);
    }
    let tools_http = tools_builder
        .send()
        .context("请求 HTTP tools/list 失败")?;
    if !tools_http.status().is_success() {
        bail!("tools/list 返回 HTTP 状态码 {}", tools_http.status());
    }
    let tools_body = tools_http.text().unwrap_or_default();
    let tools_resp = parse_json_or_sse(&tools_body).context("解析 tools/list 响应失败")?;
    let tools = extract_tools_from_response(&tools_resp)?;

    Ok((protocol_version, server_name, tools))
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
        let estimated_tokens = serialized_len.div_ceil(4) + 10;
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
}
