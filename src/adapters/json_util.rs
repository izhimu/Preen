//! Shared JSON/JSONC parsing, format-preserving in-place MCP key merging, multi-schema snippet
//! parsing, multi-IDE `globalStorage` discovery, and `PATH` binary detection helpers.

use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
};

use anyhow::{Context, Result, bail};
use serde_json::{Map, Value};

use crate::{
    core::{
        agent_manager::{
            ManagedAgentId, has_executable_command, is_managed_agent_binary_or_app_present,
        },
        model::{AgentId, DetectionStatus, McpServerEntry, McpTransport},
    },
    platform::{PreenPaths, atomic_write_with_backup},
    secret::{
        EnvVarSyntax, normalize_env_map_entry_from, normalize_env_placeholders,
        normalize_env_placeholders_from, translate_env_placeholders,
    },
};

/// Detailed MCP server entry read from a host Agent config, retaining disabled state.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ReadMcpServer {
    pub entry: McpServerEntry,
    pub disabled: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DisabledFieldStyle {
    /// Do not emit a disabled/enabled boolean when writing (still reads both on parse).
    None,
    /// Emit `"disabled": false` when enabling (Cline, Roo Code, Kiro).
    DisabledBool,
    /// Emit `"enabled": true` when enabling (OpenCode).
    EnabledBool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum JsonTransportWriteStyle {
    /// Claude Code: explicit `"type": "stdio"|"http"|"sse"`, `command`/`args`/`env` or `url`/`headers`.
    Claude,
    /// Gemini CLI: stdio `command`/`args`/`env`; Http `httpUrl`/`headers`; Sse `url`/`headers`.
    Gemini,
    /// Standard `mcpServers` (Cursor, Claude Desktop, Trae, Kiro, Antigravity): `command`/`args`/`env` or `url`/`headers`.
    StandardUrl,
    /// Windsurf: stdio `command`/`args`/`env`; remote `serverUrl`/`headers`.
    WindsurfServerUrl,
    /// VS Code User `mcp.json`: `"servers"` root, explicit `"type": "stdio"|"http"|"sse"`.
    VsCodeServers,
    /// Cline: explicit `"type": "stdio"|"streamableHttp"|"sse"`, `"disabled": false`.
    Cline,
    /// Roo Code: explicit `"type": "stdio"|"streamable-http"|"sse"`, `"disabled": false`.
    RooCode,
    /// Zed `context_servers`: modern flat `{ command, args, env }` or `{ url, headers }`.
    Zed,
    /// Kimi Code CLI 2.11.1: explicit `"transport": "stdio"|"http"|"sse"` and `"enabled": true` (preserving `auth` & `bearerTokenEnvVar`).
    KimiTransport,
}

/// Declarative JSON/JSONC schema descriptor shared by JSON-based Agent adapters.
#[derive(Clone, Copy, Debug)]
pub struct JsonMcpSchema {
    pub root_key: &'static str,
    pub env_syntax: EnvVarSyntax,
    pub prefer_gemini_http_url: bool,
    pub accept_zed_nested_command: bool,
    pub disabled_style: DisabledFieldStyle,
    pub write_style: JsonTransportWriteStyle,
}

/// Strips UTF-8 BOM, JSONC `//` and `/* ... */` comments, and trailing commas outside string
/// literals so `serde_json` can cleanly read VS Code / OpenCode / Zed / Cursor JSONC configs.
pub fn strip_jsonc(raw: &str) -> String {
    let input = raw.strip_prefix('\u{feff}').unwrap_or(raw);
    let bytes = input.as_bytes();
    let len = bytes.len();

    // Pass 1: strip line & block comments outside double-quoted strings.
    let mut no_comments = String::with_capacity(len);
    let mut i = 0;
    let mut in_string = false;
    let mut escaped = false;

    while i < len {
        let b = bytes[i];
        if in_string {
            let ch = input[i..].chars().next().unwrap();
            no_comments.push(ch);
            if escaped {
                escaped = false;
            } else if b == b'\\' {
                escaped = true;
            } else if b == b'"' {
                in_string = false;
            }
            i += ch.len_utf8();
            continue;
        }

        if b == b'"' {
            in_string = true;
            no_comments.push('"');
            i += 1;
            continue;
        }

        if b == b'/' && i + 1 < len {
            if bytes[i + 1] == b'/' {
                i += 2;
                while i < len && bytes[i] != b'\n' {
                    i += 1;
                }
                continue;
            }
            if bytes[i + 1] == b'*' {
                i += 2;
                while i + 1 < len && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                    if bytes[i] == b'\n' {
                        no_comments.push('\n');
                    }
                    i += 1;
                }
                if i + 1 < len {
                    i += 2;
                } else {
                    i = len;
                }
                continue;
            }
        }

        let ch = input[i..].chars().next().unwrap();
        no_comments.push(ch);
        i += ch.len_utf8();
    }

    // Pass 2: strip trailing commas before `}` or `]` outside strings.
    let b2 = no_comments.as_bytes();
    let len2 = b2.len();
    let mut out = String::with_capacity(len2);
    let mut j = 0;
    in_string = false;
    escaped = false;

    while j < len2 {
        let b = b2[j];
        if in_string {
            let ch = no_comments[j..].chars().next().unwrap();
            out.push(ch);
            if escaped {
                escaped = false;
            } else if b == b'\\' {
                escaped = true;
            } else if b == b'"' {
                in_string = false;
            }
            j += ch.len_utf8();
            continue;
        }

        if b == b'"' {
            in_string = true;
            out.push('"');
            j += 1;
            continue;
        }

        if b == b',' {
            let mut k = j + 1;
            while k < len2 && b2[k].is_ascii_whitespace() {
                k += 1;
            }
            if k < len2 && matches!(b2[k], b'}' | b']') {
                j += 1;
                continue;
            }
        }

        let ch = no_comments[j..].chars().next().unwrap();
        out.push(ch);
        j += ch.len_utf8();
    }

    out
}

/// Parses a JSON or JSONC document into `serde_json::Value`.
pub fn parse_jsonc_value(raw: &str) -> Result<Value> {
    if let Ok(v) = serde_json::from_str::<Value>(raw) {
        return Ok(v);
    }
    let cleaned = strip_jsonc(raw);
    serde_json::from_str::<Value>(&cleaned).map_err(Into::into)
}

/// Reads all MCP server entries (including disabled ones) from a JSON/JSONC config using `schema`.
pub fn read_json_mcp_servers_with_schema(
    cfg_path: &Path,
    schema: &JsonMcpSchema,
) -> Result<BTreeMap<String, ReadMcpServer>> {
    if !cfg_path.exists() {
        return Ok(BTreeMap::new());
    }
    let raw = fs::read_to_string(cfg_path)
        .with_context(|| format!("读取配置文件失败：{}", cfg_path.display()))?;
    if raw.trim().is_empty() {
        return Ok(BTreeMap::new());
    }
    let root = parse_jsonc_value(&raw)
        .with_context(|| format!("解析 JSON/JSONC 配置失败：{}", cfg_path.display()))?;
    let Some(servers_obj) = root.get(schema.root_key).and_then(Value::as_object) else {
        return Ok(BTreeMap::new());
    };
    let top_disabled: std::collections::HashSet<&str> = root
        .get("disabledServers")
        .and_then(Value::as_array)
        .map(|arr| arr.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default();

    let mut out = BTreeMap::new();
    for (name, val) in servers_obj {
        let Some(obj) = val.as_object() else {
            continue;
        };
        if let Some(mut parsed) = parse_json_mcp_object_detailed(obj, schema) {
            if top_disabled.contains(name.as_str()) {
                parsed.disabled = true;
            }
            out.insert(name.clone(), parsed);
        }
    }
    Ok(out)
}

/// Parses a single JSON MCP server object into `ReadMcpServer`, normalizing env placeholders to
/// canonical `${env:VAR}` and preserving disabled status.
pub fn parse_json_mcp_object_detailed(
    obj: &Map<String, Value>,
    schema: &JsonMcpSchema,
) -> Option<ReadMcpServer> {
    let disabled = obj.get("disabled").and_then(Value::as_bool) == Some(true)
        || obj.get("enabled").and_then(Value::as_bool) == Some(false);

    let explicit_type = obj
        .get("type")
        .or_else(|| obj.get("transport"))
        .and_then(Value::as_str);
    let http_url = obj.get("httpUrl").and_then(Value::as_str);
    let server_url = obj.get("serverUrl").and_then(Value::as_str);
    let url = obj.get("url").and_then(Value::as_str);
    let any_url = http_url.or(server_url).or(url);

    let inline_syntax = if matches!(schema.env_syntax, EnvVarSyntax::OmpNative) {
        EnvVarSyntax::DollarBrace
    } else {
        schema.env_syntax
    };

    // Support Zed legacy `{ "command": { "path": "...", "args": [...], "env": {...} } }`
    let (mut command, mut args, mut env) = if schema.accept_zed_nested_command
        && let Some(cmd_obj) = obj.get("command").and_then(Value::as_object)
    {
        let path = cmd_obj
            .get("path")
            .and_then(Value::as_str)
            .map(|s| normalize_env_placeholders_from(s, inline_syntax));
        let nested_args = extract_string_array(cmd_obj.get("args"), inline_syntax);
        let nested_env = extract_string_map(cmd_obj.get("env"), schema.env_syntax);
        (path, nested_args, nested_env)
    } else {
        let cmd = obj
            .get("command")
            .and_then(Value::as_str)
            .map(|s| normalize_env_placeholders_from(s, inline_syntax));
        let top_args = extract_string_array(obj.get("args"), inline_syntax);
        let top_env = extract_string_map(obj.get("env"), schema.env_syntax);
        (cmd, top_args, top_env)
    };

    // Merge top-level args/env if Zed mixed nested command with top-level overrides
    if args.is_empty() {
        args = extract_string_array(obj.get("args"), inline_syntax);
    }
    if env.is_empty() {
        env = extract_string_map(obj.get("env"), schema.env_syntax);
    }

    // Handle OpenCode array command format inside generic parser when used by snippet importer
    if command.is_none()
        && let Some(cmd_arr) = obj.get("command").and_then(Value::as_array)
    {
        let mut parts = cmd_arr
            .iter()
            .filter_map(Value::as_str)
            .map(|s| normalize_env_placeholders_from(s, inline_syntax));
        if let Some(first) = parts.next() {
            command = Some(first);
            args = parts.collect();
        }
        if env.is_empty() {
            env = extract_string_map(obj.get("environment"), schema.env_syntax);
        }
    }

    let transport = match explicit_type {
        Some("sse") => McpTransport::Sse,
        Some("http" | "streamable-http" | "streamableHttp" | "streamable_http") => {
            McpTransport::Http
        }
        Some("stdio" | "local") => McpTransport::Stdio,
        Some("remote") => {
            if any_url.is_some_and(|u| u.ends_with("/sse")) {
                McpTransport::Sse
            } else {
                McpTransport::Http
            }
        }
        _ if http_url.is_some() => McpTransport::Http,
        _ if schema.prefer_gemini_http_url && url.is_some() => {
            // In Gemini CLI settings.json, `httpUrl` = Streamable HTTP and `url` = SSE regardless
            // of whether the path ends in `/sse`.
            McpTransport::Sse
        }
        _ if any_url.is_some() => {
            if matches!(schema.write_style, JsonTransportWriteStyle::KimiTransport) {
                McpTransport::Http
            } else if any_url.is_some_and(|u| u.ends_with("/sse")) {
                McpTransport::Sse
            } else {
                McpTransport::Http
            }
        }
        _ if command.is_some() => McpTransport::Stdio,
        _ => return None,
    };

    let headers = extract_string_map(obj.get("headers"), schema.env_syntax);
    let normalized_url = any_url.map(|u| normalize_env_placeholders_from(u, inline_syntax));

    Some(ReadMcpServer {
        entry: McpServerEntry {
            transport,
            command,
            args,
            env,
            url: normalized_url,
            headers,
            agents: Default::default(),
            description: None,
        },
        disabled,
    })
}

/// Format-preserving, in-place JSON/JSONC MCP server mutator with rolling backup.
/// When updating an existing server key, merges managed transport fields in-place so unmanaged
/// per-server fields (`autoApprove`, `alwaysAllow`, `timeout`, `trust`, `cwd`, `oauth`, `envFile`,
/// `disabledTools`, etc.) AND any JSONC `//` or `/* */` comments outside the mutated entry
/// (crucial for Zed `settings.json`, VS Code `mcp.json`, and OpenCode `opencode.jsonc`) survive untouched.
pub fn mutate_json_mcp_server_with_schema(
    cfg_path: &Path,
    backup_dir: &Path,
    backup_retention: usize,
    server_id: &str,
    entry: Option<&McpServerEntry>,
    schema: &JsonMcpSchema,
) -> Result<()> {
    if entry.is_none() && !cfg_path.exists() {
        return Ok(());
    }

    let existing_raw = if cfg_path.exists() {
        fs::read_to_string(cfg_path)
            .with_context(|| format!("读取配置文件失败：{}", cfg_path.display()))?
    } else {
        String::new()
    };

    let mut root_map: Map<String, Value> = if existing_raw.trim().is_empty() {
        Map::new()
    } else {
        let parsed = parse_jsonc_value(&existing_raw).with_context(|| {
            format!(
                "解析 JSON/JSONC 配置失败（为保护原文件已中止写入）：{}",
                cfg_path.display()
            )
        })?;
        match parsed {
            Value::Object(map) => map,
            _ => bail!("配置文件根节点不是 JSON 对象：{}", cfg_path.display()),
        }
    };

    let mut cleared_from_top_disabled = false;
    if entry.is_some()
        && let Some(disabled_arr) = root_map
            .get_mut("disabledServers")
            .and_then(Value::as_array_mut)
    {
        let before = disabled_arr.len();
        disabled_arr.retain(|v| v.as_str() != Some(server_id));
        cleared_from_top_disabled = disabled_arr.len() != before;
    }

    let updated_servers_value = match entry {
        Some(spec) => {
            let servers_entry = root_map
                .entry(schema.root_key.to_string())
                .or_insert_with(|| Value::Object(Map::new()));
            let Some(servers_map) = servers_entry.as_object_mut() else {
                bail!(
                    "配置文件中的 `{}` 字段不是 JSON 对象：{}",
                    schema.root_key,
                    cfg_path.display()
                );
            };
            let target_slot = servers_map
                .entry(server_id.to_owned())
                .or_insert_with(|| Value::Object(Map::new()));
            if !target_slot.is_object() {
                *target_slot = Value::Object(Map::new());
            }
            if let Some(obj) = target_slot.as_object_mut() {
                apply_mcp_entry_to_json_object(obj, spec, schema);
            }
            Value::Object(servers_map.clone())
        }
        None => {
            if let Some(servers_map) = root_map
                .get_mut(schema.root_key)
                .and_then(Value::as_object_mut)
            {
                if servers_map.shift_remove(server_id).is_none() {
                    return Ok(());
                }
                Value::Object(servers_map.clone())
            } else {
                return Ok(());
            }
        }
    };

    let mut base_raw = existing_raw.clone();
    if cleared_from_top_disabled
        && let Some(disabled_val) = root_map.get("disabledServers")
        && let Some(spliced) =
            try_splice_top_level_jsonc_member(&base_raw, "disabledServers", disabled_val)
        && parse_jsonc_value(&spliced).is_ok()
    {
        base_raw = spliced;
    }

    let rendered = render_jsonc_preserving_comments(
        &base_raw,
        schema.root_key,
        &updated_servers_value,
        &root_map,
    )?;
    atomic_write_with_backup(cfg_path, &rendered, backup_dir, backup_retention)?;
    Ok(())
}

/// Surgically updates `root_key` inside a JSONC document `existing_raw` while keeping all
/// comments (`//`, `/* */`), trailing commas, and formatting on every other top-level key intact.
/// Falls back to clean `serde_json::to_string_pretty` only when `existing_raw` has no comments or
/// if surgical splicing cannot produce a valid JSONC document.
fn jsonc_has_real_comments(raw: &str) -> bool {
    let bytes = raw.as_bytes();
    let len = bytes.len();
    let mut i = 0;
    let mut in_str = false;
    let mut esc = false;
    while i < len {
        let b = bytes[i];
        if in_str {
            if esc {
                esc = false;
            } else if b == b'\\' {
                esc = true;
            } else if b == b'"' {
                in_str = false;
            }
            i += 1;
            continue;
        }
        if b == b'"' {
            in_str = true;
            i += 1;
            continue;
        }
        if b == b'/' && i + 1 < len && (bytes[i + 1] == b'/' || bytes[i + 1] == b'*') {
            return true;
        }
        i += 1;
    }
    false
}

pub fn render_jsonc_preserving_comments(
    existing_raw: &str,
    root_key: &str,
    updated_member: &Value,
    full_fallback_root: &Map<String, Value>,
) -> Result<String> {
    if !existing_raw.trim().is_empty()
        && jsonc_has_real_comments(existing_raw)
        && let Some(spliced) =
            try_splice_top_level_jsonc_member(existing_raw, root_key, updated_member)
        && parse_jsonc_value(&spliced).is_ok()
    {
        let mut out = spliced;
        if !out.ends_with('\n') {
            out.push('\n');
        }
        return Ok(out);
    }

    let mut rendered = serde_json::to_string_pretty(&Value::Object(full_fallback_root.clone()))
        .context("序列化 JSON 配置失败")?;
    rendered.push('\n');
    Ok(rendered)
}

fn indent_multiline_json(pretty_val: &str, indent: &str) -> String {
    let mut lines = pretty_val.lines();
    let Some(first) = lines.next() else {
        return String::new();
    };
    let mut out = String::from(first);
    for line in lines {
        out.push('\n');
        out.push_str(indent);
        out.push_str(line);
    }
    out
}

/// Lexes a JSONC root object (`{ ... }`) ignoring comments and string contents to either replace
/// the exact value span of top-level `target_key` or insert `"target_key": <value>` cleanly before
/// the root closing `}`.
fn try_splice_top_level_jsonc_member(
    raw: &str,
    target_key: &str,
    new_val: &Value,
) -> Option<String> {
    let pretty_val = serde_json::to_string_pretty(new_val).ok()?;
    let bytes = raw.as_bytes();
    let len = bytes.len();
    let mut i = if raw.starts_with('\u{feff}') { 3 } else { 0 };

    let skip_ws_and_comments = |mut pos: usize| -> Option<usize> {
        while pos < len {
            let b = bytes[pos];
            if b.is_ascii_whitespace() {
                pos += 1;
            } else if b == b'/' && pos + 1 < len && bytes[pos + 1] == b'/' {
                pos += 2;
                while pos < len && bytes[pos] != b'\n' {
                    pos += 1;
                }
            } else if b == b'/' && pos + 1 < len && bytes[pos + 1] == b'*' {
                pos += 2;
                while pos + 1 < len && !(bytes[pos] == b'*' && bytes[pos + 1] == b'/') {
                    pos += 1;
                }
                if pos + 1 >= len {
                    return None;
                }
                pos += 2;
            } else {
                break;
            }
        }
        Some(pos)
    };

    let parse_json_string_end = |start_quote: usize| -> Option<(String, usize)> {
        if bytes.get(start_quote) != Some(&b'"') {
            return None;
        }
        let mut p = start_quote + 1;
        let mut esc = false;
        while p < len {
            let b = bytes[p];
            if esc {
                esc = false;
                let ch = raw[p..].chars().next()?;
                p += ch.len_utf8();
                continue;
            }
            if b == b'\\' {
                esc = true;
                p += 1;
                continue;
            }
            if b == b'"' {
                let slice = &raw[start_quote..=p];
                let decoded: String = serde_json::from_str(slice).ok()?;
                return Some((decoded, p + 1));
            }
            let ch = raw[p..].chars().next()?;
            p += ch.len_utf8();
        }
        None
    };

    let skip_jsonc_value = |val_start: usize| -> Option<usize> {
        let first = *bytes.get(val_start)?;
        match first {
            b'"' => parse_json_string_end(val_start).map(|(_, end)| end),
            b'{' | b'[' => {
                let mut depth = 0usize;
                let mut p = val_start;
                while p < len {
                    p = skip_ws_and_comments(p)?;
                    if p >= len {
                        return None;
                    }
                    let b = bytes[p];
                    if b == b'"' {
                        let (_, next_p) = parse_json_string_end(p)?;
                        p = next_p;
                        continue;
                    }
                    if b == b'{' || b == b'[' {
                        depth += 1;
                        p += 1;
                    } else if b == b'}' || b == b']' {
                        depth -= 1;
                        p += 1;
                        if depth == 0 {
                            return Some(p);
                        }
                    } else {
                        let ch = raw[p..].chars().next()?;
                        p += ch.len_utf8();
                    }
                }
                None
            }
            _ => {
                let mut p = val_start;
                while p < len {
                    let b = bytes[p];
                    if b.is_ascii_whitespace() || matches!(b, b',' | b'}' | b']' | b'/') {
                        break;
                    }
                    p += 1;
                }
                (p > val_start).then_some(p)
            }
        }
    };

    i = skip_ws_and_comments(i)?;
    if bytes.get(i) != Some(&b'{') {
        return None;
    }
    i += 1;

    let mut last_value_end: Option<usize> = None;
    let mut saw_trailing_comma_after_last = false;
    let mut detected_indent = "  ".to_string();
    let root_close_pos: usize;

    loop {
        i = skip_ws_and_comments(i)?;
        if i >= len {
            return None;
        }
        if bytes[i] == b'}' {
            root_close_pos = i;
            break;
        }
        // Detect line indentation of this top-level key
        let line_start = raw[..i].rfind('\n').map(|nl| nl + 1).unwrap_or(0);
        let prefix_ws = &raw[line_start..i];
        if !prefix_ws.is_empty() && prefix_ws.bytes().all(|b| b == b' ' || b == b'\t') {
            detected_indent = prefix_ws.to_string();
        }

        let (key_name, after_key) = parse_json_string_end(i)?;
        let colon_pos = skip_ws_and_comments(after_key)?;
        if bytes.get(colon_pos) != Some(&b':') {
            return None;
        }
        let val_start = skip_ws_and_comments(colon_pos + 1)?;
        let val_end = skip_jsonc_value(val_start)?;

        if key_name == target_key {
            let existing_slice = &raw[val_start..val_end];
            if jsonc_has_real_comments(existing_slice)
                && let (Some(new_obj), Ok(Value::Object(old_obj))) =
                    (new_val.as_object(), parse_jsonc_value(existing_slice))
                && old_obj.keys().all(|k| new_obj.contains_key(k))
            {
                let mut cur_slice = existing_slice.to_string();
                let mut all_ok = true;
                for (sub_k, sub_v) in new_obj {
                    if old_obj.get(sub_k) == Some(sub_v) {
                        continue;
                    }
                    if let Some(next_slice) =
                        try_splice_top_level_jsonc_member(&cur_slice, sub_k, sub_v)
                    {
                        cur_slice = next_slice;
                    } else {
                        all_ok = false;
                        break;
                    }
                }
                if all_ok {
                    let mut out = String::with_capacity(raw.len() + cur_slice.len());
                    out.push_str(&raw[..val_start]);
                    out.push_str(&cur_slice);
                    out.push_str(&raw[val_end..]);
                    if parse_jsonc_value(&out).is_ok() {
                        return Some(out);
                    }
                }
            }
            let indented_val = indent_multiline_json(&pretty_val, &detected_indent);
            let mut out = String::with_capacity(raw.len() + indented_val.len());
            out.push_str(&raw[..val_start]);
            out.push_str(&indented_val);
            out.push_str(&raw[val_end..]);
            return Some(out);
        }

        last_value_end = Some(val_end);
        let after_val = skip_ws_and_comments(val_end)?;
        if bytes.get(after_val) == Some(&b',') {
            saw_trailing_comma_after_last = true;
            i = after_val + 1;
        } else {
            saw_trailing_comma_after_last = false;
            i = after_val;
        }
    }

    // `target_key` does not exist yet -> insert cleanly into the root object preserving all comments!
    let key_json = serde_json::to_string(target_key).ok()?;
    let indented_val = indent_multiline_json(&pretty_val, &detected_indent);
    let mut out = String::with_capacity(raw.len() + key_json.len() + indented_val.len() + 16);

    if let Some(prev_val_end) = last_value_end {
        if saw_trailing_comma_after_last {
            let tail_before_close = &raw[prev_val_end..root_close_pos];
            if let Some(nl_rel) = tail_before_close.rfind('\n') {
                let insert_at = prev_val_end + nl_rel + 1;
                out.push_str(&raw[..insert_at]);
                out.push_str(&detected_indent);
                out.push_str(&key_json);
                out.push_str(": ");
                out.push_str(&indented_val);
                out.push('\n');
                out.push_str(&raw[insert_at..]);
            } else {
                out.push_str(&raw[..root_close_pos]);
                out.push('\n');
                out.push_str(&detected_indent);
                out.push_str(&key_json);
                out.push_str(": ");
                out.push_str(&indented_val);
                out.push('\n');
                out.push_str(&raw[root_close_pos..]);
            }
        } else {
            // Insert `,` right after `prev_val_end` so any inline `// comment` after `prev_val_end` stays intact!
            out.push_str(&raw[..prev_val_end]);
            out.push(',');
            let tail_before_close = &raw[prev_val_end..root_close_pos];
            if let Some(nl_rel) = tail_before_close.rfind('\n') {
                let split_pos = prev_val_end + nl_rel + 1;
                out.push_str(&raw[prev_val_end..split_pos]);
                out.push_str(&detected_indent);
                out.push_str(&key_json);
                out.push_str(": ");
                out.push_str(&indented_val);
                out.push('\n');
                out.push_str(&raw[split_pos..]);
            } else {
                out.push('\n');
                out.push_str(&detected_indent);
                out.push_str(&key_json);
                out.push_str(": ");
                out.push_str(&indented_val);
                out.push('\n');
                out.push_str(&raw[root_close_pos..]);
            }
        }
    } else {
        // Root object had only comments `{ // empty \n }`
        out.push_str(&raw[..root_close_pos]);
        if !out.ends_with('\n') {
            out.push('\n');
        }
        out.push_str(&detected_indent);
        out.push_str(&key_json);
        out.push_str(": ");
        out.push_str(&indented_val);
        out.push('\n');
        out.push_str(&raw[root_close_pos..]);
    }

    Some(out)
}

/// Applies `entry`'s managed transport fields onto `obj` in-place while preserving unknown/unmanaged
/// per-server metadata keys.
pub fn apply_mcp_entry_to_json_object(
    obj: &mut Map<String, Value>,
    entry: &McpServerEntry,
    schema: &JsonMcpSchema,
) {
    let inline_syntax = if matches!(schema.env_syntax, EnvVarSyntax::OmpNative) {
        EnvVarSyntax::DollarBrace
    } else {
        schema.env_syntax
    };
    let translate_inline = |s: &str| translate_env_placeholders(s, inline_syntax);
    let translate_map_val = |s: &str| translate_env_placeholders(s, schema.env_syntax);

    match entry.transport {
        McpTransport::Stdio => {
            // Clear stale remote transport keys
            obj.shift_remove("url");
            obj.shift_remove("httpUrl");
            obj.shift_remove("serverUrl");
            obj.shift_remove("headers");

            match schema.write_style {
                JsonTransportWriteStyle::Claude
                | JsonTransportWriteStyle::VsCodeServers
                | JsonTransportWriteStyle::Cline
                | JsonTransportWriteStyle::RooCode => {
                    obj.insert("type".into(), Value::String("stdio".into()));
                }
                JsonTransportWriteStyle::KimiTransport => {
                    obj.shift_remove("auth");
                    obj.shift_remove("bearerTokenEnvVar");
                    if matches!(
                        obj.get("type").and_then(Value::as_str),
                        Some("stdio" | "sse" | "http" | "streamable-http" | "streamableHttp")
                    ) {
                        obj.shift_remove("type");
                    }
                    obj.insert("transport".into(), Value::String("stdio".into()));
                }
                JsonTransportWriteStyle::Gemini
                | JsonTransportWriteStyle::StandardUrl
                | JsonTransportWriteStyle::WindsurfServerUrl
                | JsonTransportWriteStyle::Zed => {
                    // Remove stale remote `type` if switching from SSE/HTTP -> stdio
                    if matches!(
                        obj.get("type").and_then(Value::as_str),
                        Some("sse" | "http" | "streamable-http" | "streamableHttp")
                    ) {
                        obj.shift_remove("type");
                    }
                }
            }

            if let Some(cmd) = &entry.command {
                obj.insert("command".into(), Value::String(translate_inline(cmd)));
            } else {
                obj.shift_remove("command");
            }

            let force_args = matches!(schema.write_style, JsonTransportWriteStyle::Claude);
            if force_args || !entry.args.is_empty() {
                obj.insert(
                    "args".into(),
                    Value::Array(
                        entry
                            .args
                            .iter()
                            .map(|a| Value::String(translate_inline(a)))
                            .collect(),
                    ),
                );
            } else {
                obj.shift_remove("args");
            }

            if !entry.env.is_empty() {
                let env_map: Map<String, Value> = entry
                    .env
                    .iter()
                    .map(|(k, v)| (k.clone(), Value::String(translate_map_val(v))))
                    .collect();
                obj.insert("env".into(), Value::Object(env_map));
            } else {
                obj.shift_remove("env");
            }
        }
        McpTransport::Http | McpTransport::Sse => {
            // Clear stale stdio keys
            obj.shift_remove("command");
            obj.shift_remove("args");
            obj.shift_remove("env");

            let url_str = entry.url.as_deref().map(translate_inline);
            match schema.write_style {
                JsonTransportWriteStyle::Claude | JsonTransportWriteStyle::VsCodeServers => {
                    obj.shift_remove("httpUrl");
                    obj.shift_remove("serverUrl");
                    obj.insert(
                        "type".into(),
                        Value::String(entry.transport.as_str().into()),
                    );
                    if let Some(u) = url_str {
                        obj.insert("url".into(), Value::String(u));
                    }
                }
                JsonTransportWriteStyle::Gemini => {
                    obj.shift_remove("serverUrl");
                    obj.shift_remove("type");
                    match entry.transport {
                        McpTransport::Http => {
                            obj.shift_remove("url");
                            if let Some(u) = url_str {
                                obj.insert("httpUrl".into(), Value::String(u));
                            }
                        }
                        McpTransport::Sse => {
                            obj.shift_remove("httpUrl");
                            if let Some(u) = url_str {
                                obj.insert("url".into(), Value::String(u));
                            }
                        }
                        McpTransport::Stdio => unreachable!(),
                    }
                }
                JsonTransportWriteStyle::WindsurfServerUrl => {
                    obj.shift_remove("url");
                    obj.shift_remove("httpUrl");
                    if entry.transport == McpTransport::Sse
                        && !url_str.as_deref().is_some_and(|u| u.ends_with("/sse"))
                    {
                        obj.insert("type".into(), Value::String("sse".into()));
                    } else if matches!(
                        obj.get("type").and_then(Value::as_str),
                        Some("stdio" | "sse" | "http" | "streamable-http" | "streamableHttp")
                    ) {
                        obj.shift_remove("type");
                    }
                    if let Some(u) = url_str {
                        obj.insert("serverUrl".into(), Value::String(u));
                    }
                }
                JsonTransportWriteStyle::Cline => {
                    obj.shift_remove("httpUrl");
                    obj.shift_remove("serverUrl");
                    let ty = if entry.transport == McpTransport::Http {
                        "streamableHttp"
                    } else {
                        "sse"
                    };
                    obj.insert("type".into(), Value::String(ty.into()));
                    if let Some(u) = url_str {
                        obj.insert("url".into(), Value::String(u));
                    }
                }
                JsonTransportWriteStyle::RooCode => {
                    obj.shift_remove("httpUrl");
                    obj.shift_remove("serverUrl");
                    let ty = if entry.transport == McpTransport::Http {
                        "streamable-http"
                    } else {
                        "sse"
                    };
                    obj.insert("type".into(), Value::String(ty.into()));
                    if let Some(u) = url_str {
                        obj.insert("url".into(), Value::String(u));
                    }
                }
                JsonTransportWriteStyle::KimiTransport => {
                    obj.shift_remove("httpUrl");
                    obj.shift_remove("serverUrl");
                    obj.shift_remove("cwd");
                    obj.shift_remove("executor");
                    obj.shift_remove("environment_id");
                    if matches!(
                        obj.get("type").and_then(Value::as_str),
                        Some("stdio" | "sse" | "http" | "streamable-http" | "streamableHttp")
                    ) {
                        obj.shift_remove("type");
                    }
                    obj.insert(
                        "transport".into(),
                        Value::String(entry.transport.as_str().into()),
                    );
                    if let Some(u) = url_str {
                        obj.insert("url".into(), Value::String(u));
                    }
                }
                JsonTransportWriteStyle::StandardUrl | JsonTransportWriteStyle::Zed => {
                    obj.shift_remove("httpUrl");
                    obj.shift_remove("serverUrl");
                    if entry.transport == McpTransport::Sse
                        && matches!(schema.write_style, JsonTransportWriteStyle::StandardUrl)
                        && !url_str.as_deref().is_some_and(|u| u.ends_with("/sse"))
                    {
                        obj.insert("type".into(), Value::String("sse".into()));
                    } else if matches!(
                        obj.get("type").and_then(Value::as_str),
                        Some("stdio" | "sse" | "http" | "streamable-http" | "streamableHttp")
                    ) {
                        obj.shift_remove("type");
                    }
                    if let Some(u) = url_str {
                        obj.insert("url".into(), Value::String(u));
                    }
                }
            }

            if !entry.headers.is_empty() {
                let hdr_map: Map<String, Value> = entry
                    .headers
                    .iter()
                    .map(|(k, v)| (k.clone(), Value::String(translate_map_val(v))))
                    .collect();
                obj.insert("headers".into(), Value::Object(hdr_map));
            } else {
                obj.shift_remove("headers");
            }
        }
    }

    match schema.disabled_style {
        DisabledFieldStyle::DisabledBool => {
            obj.insert("disabled".into(), Value::Bool(false));
        }
        DisabledFieldStyle::EnabledBool => {
            obj.insert("enabled".into(), Value::Bool(true));
        }
        DisabledFieldStyle::None => {
            if obj.get("disabled").and_then(Value::as_bool) == Some(true) {
                obj.insert("disabled".into(), Value::Bool(false));
            }
        }
    }
}

/// Parses an arbitrary user-pasted JSON/JSONC MCP snippet into canonical `McpServerEntry` map.
/// Supports:
/// - `{ "mcpServers": { "<id>": { ... } } }` (Claude, Cursor, Windsurf, Cline, Roo, Kiro, Trae, Antigravity)
/// - `{ "servers": { "<id>": { ... } } }` (VS Code User `mcp.json`)
/// - `{ "mcp": { "<id>": { ... } } }` (OpenCode)
/// - `{ "context_servers": { "<id>": { ... } } }` (Zed)
/// - `{ "<id>": { "command": ... | "url": ... } }` (direct map of server objects)
/// - `{ "command": ... }` or `{ "url": ... }` (single unnamed server object -> `"imported-server"`)
pub fn parse_mcp_json_snippet(raw: &str) -> Result<BTreeMap<String, McpServerEntry>> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        bail!("粘贴的 MCP JSON 内容为空");
    }
    let root = parse_jsonc_value(trimmed).context("解析 MCP JSON/JSONC 片段失败")?;
    let Some(root_obj) = root.as_object() else {
        bail!("MCP JSON 片段根节点必须是对象（{{ ... }}）");
    };

    let generic_schema = JsonMcpSchema {
        root_key: "mcpServers",
        env_syntax: EnvVarSyntax::DollarEnvBrace,
        prefer_gemini_http_url: false,
        accept_zed_nested_command: true,
        disabled_style: DisabledFieldStyle::None,
        write_style: JsonTransportWriteStyle::StandardUrl,
    };

    let normalize_entry = |mut e: McpServerEntry| -> McpServerEntry {
        e.command = e.command.map(|c| normalize_env_placeholders(&c));
        e.args = e
            .args
            .into_iter()
            .map(|a| normalize_env_placeholders(&a))
            .collect();
        e.env = e
            .env
            .into_iter()
            .map(|(k, v)| (k, normalize_env_placeholders(&v)))
            .collect();
        e.url = e.url.map(|u| normalize_env_placeholders(&u));
        e.headers = e
            .headers
            .into_iter()
            .map(|(k, v)| (k, normalize_env_placeholders(&v)))
            .collect();
        e
    };

    // 1. Check wrapped container keys (`mcpServers`, `servers`, `mcp`, `context_servers`)
    for container_key in ["mcpServers", "servers", "mcp", "context_servers"] {
        if let Some(container) = root_obj.get(container_key).and_then(Value::as_object) {
            let mut out = BTreeMap::new();
            for (name, val) in container {
                let Some(obj) = val.as_object() else {
                    continue;
                };
                if let Some(parsed) = parse_json_mcp_object_detailed(obj, &generic_schema) {
                    out.insert(name.clone(), normalize_entry(parsed.entry));
                }
            }
            if !out.is_empty() {
                return Ok(out);
            }
        }
    }

    // 2. Single bare server object `{ "command": ... }` / `{ "url": ... }`
    let looks_like_single_server = root_obj.contains_key("command")
        || root_obj.contains_key("url")
        || root_obj.contains_key("httpUrl")
        || root_obj.contains_key("serverUrl");
    if looks_like_single_server
        && let Some(parsed) = parse_json_mcp_object_detailed(root_obj, &generic_schema)
    {
        let mut out = BTreeMap::new();
        let name = root_obj
            .get("name")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("imported-server")
            .to_owned();
        out.insert(name, normalize_entry(parsed.entry));
        return Ok(out);
    }

    // 3. Direct named server map `{ "github": { "command": "npx", ... } }`
    let mut out = BTreeMap::new();
    for (name, val) in root_obj {
        let Some(obj) = val.as_object() else {
            continue;
        };
        if let Some(parsed) = parse_json_mcp_object_detailed(obj, &generic_schema) {
            out.insert(name.clone(), normalize_entry(parsed.entry));
        }
    }
    if out.is_empty() {
        bail!(
            "未在 JSON 片段中识别到合法的 MCP 服务配置（需包含 command 或 url/httpUrl/serverUrl）"
        );
    }
    Ok(out)
}

/// Supported VS Code-family IDE host folder names for `globalStorage/<ext_id>/...` extensions
/// (Cline, Roo Code).
pub const IDE_EXTENSION_HOSTS: [&str; 6] = [
    "Code",
    "Code - Insiders",
    "Cursor",
    "Windsurf",
    "VSCodium",
    "Trae",
];

/// Returns the default `globalStorage/<ext_id>/<rel_file>` path for a specific IDE host name.
pub fn ide_extension_config_path(
    paths: &PreenPaths,
    ide_name: &str,
    ext_id: &str,
    rel_file: &str,
) -> PathBuf {
    paths
        .roaming_config_dir()
        .join(ide_name)
        .join("User")
        .join("globalStorage")
        .join(ext_id)
        .join(rel_file)
}

/// Checks whether a specific VS Code-family IDE host is genuinely installed on the live host.
pub fn is_ide_host_installed(paths: &PreenPaths, ide_name: &str) -> bool {
    if paths.is_sandboxed() {
        return true;
    }
    match ide_name {
        "Code" | "Code - Insiders" => {
            is_managed_agent_binary_or_app_present(paths, ManagedAgentId::VsCode)
        }
        "Cursor" => is_managed_agent_binary_or_app_present(paths, ManagedAgentId::Cursor),
        "Windsurf" => is_managed_agent_binary_or_app_present(paths, ManagedAgentId::Windsurf),
        "Trae" => is_managed_agent_binary_or_app_present(paths, ManagedAgentId::Trae),
        "VSCodium" => {
            has_executable_command(paths, "codium")
                || paths.home_dir.join("Applications/VSCodium.app").exists()
                || paths
                    .home_dir
                    .join("AppData/Local/Programs/VSCodium/VSCodium.exe")
                    .exists()
                || Path::new("/Applications/VSCodium.app").exists()
                || Path::new("/usr/share/codium/codium").exists()
                || Path::new("/opt/vscodium/codium").exists()
                || Path::new(r"C:\Program Files\VSCodium\VSCodium.exe").exists()
        }
        _ => false,
    }
}

/// Discovers all detected IDE hosts where the IDE itself is installed (on live hosts) and
/// `globalStorage/<ext_id>` or its settings file exists.
pub fn detected_ide_extension_configs(
    paths: &PreenPaths,
    ext_id: &str,
    rel_file: &str,
) -> Vec<PathBuf> {
    let mut found = Vec::new();
    for ide in IDE_EXTENSION_HOSTS {
        if !is_ide_host_installed(paths, ide) {
            continue;
        }
        let cfg = ide_extension_config_path(paths, ide, ext_id, rel_file);
        let ext_root = paths
            .roaming_config_dir()
            .join(ide)
            .join("User")
            .join("globalStorage")
            .join(ext_id);
        if cfg.exists() || ext_root.exists() {
            found.push(cfg);
        }
    }
    found
}

/// Checks whether a CLI binary exists in augmented executable paths (`PATH` + user shims like
/// `~/.local/bin`, `~/.bun/bin`, `fnm`, `nvm`, etc.; always returns `false` in sandboxed tests).
pub fn binary_in_path(paths: &PreenPaths, bin_name: &str) -> bool {
    if paths.is_sandboxed() {
        return false;
    }
    has_executable_command(paths, bin_name)
}

/// Verifies whether `agent`'s CLI binary or desktop application is genuinely installed on the host.
/// Returns `true` inside isolated sandbox tests (`paths.is_sandboxed()`), where host presence is
/// simulated via seeded configuration files and directories.
pub fn is_adapter_host_installed(paths: &PreenPaths, agent: AgentId) -> bool {
    if paths.is_sandboxed() {
        return true;
    }
    match agent {
        AgentId::ClaudeCode => {
            is_managed_agent_binary_or_app_present(paths, ManagedAgentId::ClaudeCode)
        }
        AgentId::Codex => is_managed_agent_binary_or_app_present(paths, ManagedAgentId::Codex),
        AgentId::GeminiCli => {
            is_managed_agent_binary_or_app_present(paths, ManagedAgentId::GeminiCli)
        }
        AgentId::Cursor => is_managed_agent_binary_or_app_present(paths, ManagedAgentId::Cursor),
        AgentId::Windsurf => {
            is_managed_agent_binary_or_app_present(paths, ManagedAgentId::Windsurf)
        }
        AgentId::OpenCode => {
            is_managed_agent_binary_or_app_present(paths, ManagedAgentId::OpenCode)
        }
        AgentId::Omp => is_managed_agent_binary_or_app_present(paths, ManagedAgentId::Omp),
        AgentId::Pi => is_managed_agent_binary_or_app_present(paths, ManagedAgentId::Pi),
        AgentId::Antigravity => {
            is_managed_agent_binary_or_app_present(paths, ManagedAgentId::Antigravity)
        }
        AgentId::KimiCli => is_managed_agent_binary_or_app_present(paths, ManagedAgentId::KimiCli),
        AgentId::ClaudeDesktop => {
            is_managed_agent_binary_or_app_present(paths, ManagedAgentId::ClaudeDesktop)
        }
        AgentId::VsCodeCopilot => {
            is_managed_agent_binary_or_app_present(paths, ManagedAgentId::VsCode)
        }
        AgentId::Zed => is_managed_agent_binary_or_app_present(paths, ManagedAgentId::Zed),
        AgentId::Trae => is_managed_agent_binary_or_app_present(paths, ManagedAgentId::Trae),
        AgentId::Kiro => is_managed_agent_binary_or_app_present(paths, ManagedAgentId::KiroCli),
        AgentId::Cline => {
            has_executable_command(paths, "cline")
                || !detected_ide_extension_configs(
                    paths,
                    "saoudrizwan.claude-dev",
                    "settings/cline_mcp_settings.json",
                )
                .is_empty()
        }
        AgentId::RooCode => !detected_ide_extension_configs(
            paths,
            "rooveterinaryinc.roo-cline",
            "settings/mcp_settings.json",
        )
        .is_empty(),
    }
}

/// Unified detection status resolver across sandboxed test environments and live hosts:
/// - In sandboxed tests (`paths.is_sandboxed()`), relies purely on seeded config/directory markers.
/// - On live workstations, requires the agent's executable or desktop bundle to be installed first
///   so residual directories left behind by uninstalled agents never trigger false sync targets.
pub fn resolve_adapter_detection(
    paths: &PreenPaths,
    agent: AgentId,
    has_configured_files: bool,
    has_sandbox_install_markers: bool,
) -> DetectionStatus {
    if paths.is_sandboxed() {
        if has_configured_files {
            DetectionStatus::Configured
        } else if has_sandbox_install_markers {
            DetectionStatus::Installed
        } else {
            DetectionStatus::NotFound
        }
    } else if !is_adapter_host_installed(paths, agent) {
        DetectionStatus::NotFound
    } else if has_configured_files {
        DetectionStatus::Configured
    } else {
        DetectionStatus::Installed
    }
}

fn extract_string_array(val: Option<&Value>, syntax: EnvVarSyntax) -> Vec<String> {
    val.and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .map(|s| normalize_env_placeholders_from(s, syntax))
                .collect()
        })
        .unwrap_or_default()
}

fn extract_string_map(val: Option<&Value>, syntax: EnvVarSyntax) -> BTreeMap<String, String> {
    let Some(map) = val.and_then(Value::as_object) else {
        return BTreeMap::new();
    };
    map.iter()
        .filter_map(|(k, v)| {
            v.as_str()
                .map(|s| (k.clone(), normalize_env_map_entry_from(k, s, syntax)))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strip_jsonc_handles_comments_trailing_commas_and_urls() {
        let raw = "\u{feff}{\n  // line comment\n  \"servers\": {\n    /* block\n       comment */\n    \"remote\": {\n      \"url\": \"https://example.com/mcp\", // inline comment\n      \"args\": [\"a\", \"b\",],\n    },\n  },\n}\n";
        let val = parse_jsonc_value(raw).expect("parse jsonc");
        assert_eq!(
            val["servers"]["remote"]["url"].as_str(),
            Some("https://example.com/mcp")
        );
        assert_eq!(
            val["servers"]["remote"]["args"].as_array().unwrap().len(),
            2
        );
    }

    #[test]
    fn in_place_merge_preserves_unmanaged_per_server_fields() {
        let tmp = tempfile::tempdir().unwrap();
        let cfg = tmp.path().join("cline_mcp_settings.json");
        let bak = tmp.path().join("bak");
        fs::write(
            &cfg,
            r#"{
  "mcpServers": {
    "github": {
      "type": "stdio",
      "command": "npx",
      "args": ["-y", "old-pkg"],
      "autoApprove": ["list_issues", "get_pr"],
      "timeout": 120,
      "disabled": true
    }
  }
}"#,
        )
        .unwrap();

        let schema = JsonMcpSchema {
            root_key: "mcpServers",
            env_syntax: EnvVarSyntax::DollarEnvBrace,
            prefer_gemini_http_url: false,
            accept_zed_nested_command: false,
            disabled_style: DisabledFieldStyle::DisabledBool,
            write_style: JsonTransportWriteStyle::Cline,
        };

        let updated = McpServerEntry {
            transport: McpTransport::Http,
            url: Some("https://api.githubcopilot.com/mcp/".into()),
            headers: BTreeMap::from([("Authorization".into(), "Bearer ${env:GH_TOKEN}".into())]),
            ..Default::default()
        };

        mutate_json_mcp_server_with_schema(&cfg, &bak, 5, "github", Some(&updated), &schema)
            .unwrap();

        let after: Value = serde_json::from_str(&fs::read_to_string(&cfg).unwrap()).unwrap();
        let gh = &after["mcpServers"]["github"];
        assert_eq!(gh["type"].as_str(), Some("streamableHttp"));
        assert_eq!(
            gh["url"].as_str(),
            Some("https://api.githubcopilot.com/mcp/")
        );
        assert_eq!(gh["disabled"].as_bool(), Some(false));
        assert!(gh.get("command").is_none());
        // Unmanaged user fields survived intact!
        assert_eq!(gh["timeout"].as_i64(), Some(120));
        assert_eq!(gh["autoApprove"].as_array().unwrap().len(), 2);
    }

    #[test]
    fn parse_mcp_json_snippet_supports_all_major_formats() {
        // VS Code JSONC `servers`
        let vscode = r#"{
            // VS Code User mcp.json
            "servers": {
                "github": { "type": "http", "url": "https://api.githubcopilot.com/mcp/", },
            },
        }"#;
        let parsed = parse_mcp_json_snippet(vscode).unwrap();
        assert_eq!(parsed["github"].transport, McpTransport::Http);

        // OpenCode `mcp`
        let opencode = r#"{
            "mcp": {
                "git": {
                    "type": "local",
                    "command": ["uvx", "mcp-server-git"],
                    "environment": { "TOKEN": "{env:MY_TOK}" }
                }
            }
        }"#;
        let parsed_oc = parse_mcp_json_snippet(opencode).unwrap();
        assert_eq!(parsed_oc["git"].command.as_deref(), Some("uvx"));
        assert_eq!(parsed_oc["git"].args, vec!["mcp-server-git"]);
        assert_eq!(parsed_oc["git"].env["TOKEN"], "${env:MY_TOK}");

        // Zed legacy nested `context_servers`
        let zed = r#"{
            "context_servers": {
                "fs": { "command": { "path": "npx", "args": ["-y", "fs-mcp"] } }
            }
        }"#;
        let parsed_zed = parse_mcp_json_snippet(zed).unwrap();
        assert_eq!(parsed_zed["fs"].command.as_deref(), Some("npx"));
        assert_eq!(parsed_zed["fs"].args, vec!["-y", "fs-mcp"]);

        // Bare single object
        let bare = r#"{ "command": "node", "args": ["server.js"] }"#;
        let parsed_bare = parse_mcp_json_snippet(bare).unwrap();
        assert!(parsed_bare.contains_key("imported-server"));

        // Kimi Code CLI 2.11.1 `transport` snippet (http & sse)
        let kimi = r#"{
            "mcpServers": {
                "kimi-http": { "url": "https://example.com/sse", "transport": "http", "auth": "oauth" },
                "kimi-sse": { "url": "https://example.com/events", "transport": "sse" }
            }
        }"#;
        let parsed_kimi = parse_mcp_json_snippet(kimi).unwrap();
        assert_eq!(parsed_kimi["kimi-http"].transport, McpTransport::Http);
        assert_eq!(parsed_kimi["kimi-sse"].transport, McpTransport::Sse);
    }

    #[test]
    fn jsonc_mutation_preserves_zed_and_vscode_comments_verbatim() {
        let tmp = tempfile::tempdir().unwrap();
        let zed_cfg = tmp.path().join("settings.json");
        let bak = tmp.path().join("bak");
        fs::write(
            &zed_cfg,
            r#"// Zed user settings — do not strip my comments!
{
  "theme": "One Dark", // inline theme comment
  /* Editor typography block */
  "buffer_font_size": 15
}
"#,
        )
        .unwrap();

        let zed_schema = JsonMcpSchema {
            root_key: "context_servers",
            env_syntax: EnvVarSyntax::DollarEnvBrace,
            prefer_gemini_http_url: false,
            accept_zed_nested_command: true,
            disabled_style: DisabledFieldStyle::None,
            write_style: JsonTransportWriteStyle::Zed,
        };
        let srv = McpServerEntry {
            transport: McpTransport::Stdio,
            command: Some("npx".into()),
            args: vec!["-y".into(), "@upstash/context7-mcp".into()],
            ..Default::default()
        };

        // 1. Insert `context_servers` into a JSONC file that didn't have it yet
        mutate_json_mcp_server_with_schema(&zed_cfg, &bak, 5, "context7", Some(&srv), &zed_schema)
            .unwrap();
        let after_insert = fs::read_to_string(&zed_cfg).unwrap();
        assert!(after_insert.contains("// Zed user settings — do not strip my comments!"));
        assert!(after_insert.contains("// inline theme comment"));
        assert!(after_insert.contains("/* Editor typography block */"));
        assert!(after_insert.contains("\"context_servers\""));
        assert!(after_insert.contains("\"context7\""));

        // 2. Update existing `context_servers` key -> comments still 100% preserved!
        let srv2 = McpServerEntry {
            transport: McpTransport::Http,
            url: Some("https://mcp.context7.com/mcp".into()),
            ..Default::default()
        };
        mutate_json_mcp_server_with_schema(&zed_cfg, &bak, 5, "context7", Some(&srv2), &zed_schema)
            .unwrap();
        let after_update = fs::read_to_string(&zed_cfg).unwrap();
        assert!(after_update.contains("// Zed user settings — do not strip my comments!"));
        assert!(after_update.contains("// inline theme comment"));
        assert!(after_update.contains("https://mcp.context7.com/mcp"));
    }
}
