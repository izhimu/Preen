//! Host AI Agent adapters (`Claude Code`, `Codex CLI`, `Gemini CLI`, `Cursor`, `Windsurf`,
//! `OpenCode`, `Cline`) implementing format-preserving in-place MCP configuration updates and
//! existing asset discovery.

pub mod claude_code;
pub mod cline;
pub mod codex;
pub mod cursor;
pub mod gemini_cli;
pub mod opencode;
pub mod windsurf;

use std::{
    collections::{BTreeMap, hash_map::DefaultHasher},
    fs,
    hash::{Hash, Hasher},
    path::{Path, PathBuf},
    time::UNIX_EPOCH,
};

use anyhow::{Context, Result};
use serde_json::{Map, Value};

use crate::{
    core::model::{AgentId, McpServerEntry, McpTransport},
    platform::{BackupInfo, PreenPaths, atomic_write_with_backup, latest_backup_for, restore_latest_backup},
};

/// Discovered Skill folder inside an Agent's `skills/` directory during host scanning.
#[derive(Clone, Debug)]
pub struct DiscoveredAgentSkill {
    pub id: String,
    pub path: PathBuf,
    pub is_symlink: bool,
    pub symlink_target: Option<PathBuf>,
}

/// Unified adapter contract for each supported local AI coding Agent.
pub trait AgentAdapter {
    fn id(&self) -> AgentId;
    fn config_path(&self, paths: &PreenPaths) -> PathBuf;
    fn skills_dir(&self, paths: &PreenPaths) -> PathBuf;

    /// Returns `true` if the Agent's config file or parent config directory exists on this machine.
    fn is_detected(&self, paths: &PreenPaths) -> bool {
        let cfg = self.config_path(paths);
        if cfg.exists() {
            return true;
        }
        let skills = self.skills_dir(paths);
        if skills.exists() {
            return true;
        }
        if self.id() != AgentId::ClaudeCode
            && let Some(parent) = cfg.parent()
        {
            return parent.exists();
        }
        paths.home_dir.join(".claude").exists()
    }

    /// Reads all MCP server entries currently defined in the Agent's native config file.
    fn read_mcp_servers(&self, paths: &PreenPaths) -> Result<BTreeMap<String, McpServerEntry>>;

    /// Upserts (`Some(entry)`) or removes (`None`) a single MCP server key in-place inside the
    /// Agent's native config file, preserving all comments/unmanaged keys and creating a rolling backup.
    fn upsert_or_remove_mcp(
        &self,
        paths: &PreenPaths,
        server_id: &str,
        entry: Option<&McpServerEntry>,
        backup_retention: usize,
    ) -> Result<()>;

    /// Lists all valid `SKILL.md` directories currently present inside the Agent's `skills/` folder.
    fn scan_skills_dir(&self, paths: &PreenPaths) -> Vec<DiscoveredAgentSkill> {
        let dir = self.skills_dir(paths);
        let Ok(entries) = fs::read_dir(&dir) else {
            return Vec::new();
        };
        let mut out = Vec::new();
        for entry in entries.flatten() {
            let path = entry.path();
            let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            if name.starts_with('.') {
                continue;
            }
            let Ok(sym_meta) = fs::symlink_metadata(&path) else {
                continue;
            };
            let is_symlink = sym_meta.file_type().is_symlink();
            let symlink_target = if is_symlink {
                fs::read_link(&path).ok()
            } else {
                None
            };
            if path.join("SKILL.md").is_file() {
                out.push(DiscoveredAgentSkill {
                    id: name.to_string(),
                    path,
                    is_symlink,
                    symlink_target,
                });
            }
        }
        out.sort_by(|a, b| a.id.cmp(&b.id));
        out
    }

    fn latest_backup(&self, paths: &PreenPaths) -> Option<BackupInfo> {
        let cfg = self.config_path(paths);
        latest_backup_for(&cfg, &paths.agent_backup_dir(self.id()))
    }

    fn restore_backup(&self, paths: &PreenPaths) -> Result<PathBuf> {
        let cfg = self.config_path(paths);
        restore_latest_backup(&cfg, &paths.agent_backup_dir(self.id()))
    }
}

pub fn adapter_for(id: AgentId) -> &'static dyn AgentAdapter {
    match id {
        AgentId::ClaudeCode => &claude_code::ClaudeCodeAdapter,
        AgentId::Codex => &codex::CodexAdapter,
        AgentId::GeminiCli => &gemini_cli::GeminiCliAdapter,
        AgentId::Cursor => &cursor::CursorAdapter,
        AgentId::Windsurf => &windsurf::WindsurfAdapter,
        AgentId::OpenCode => &opencode::OpenCodeAdapter,
        AgentId::Cline => &cline::ClineAdapter,
    }
}

/// Computes a lightweight metadata fingerprint (`mtime` + size + child count) across Preen's own
/// `preen.toml` / `state.json` and all 7 host Agent config files and `skills/` folders without
/// parsing file contents, enabling zero-overhead live drift detection in the desktop GUI.
pub fn compute_host_fingerprint(paths: &PreenPaths) -> u64 {
    let mut hasher = DefaultHasher::new();
    let hash_path = |p: &Path, h: &mut DefaultHasher| {
        p.hash(h);
        match fs::symlink_metadata(p) {
            Ok(meta) => {
                true.hash(h);
                meta.len().hash(h);
                if let Ok(mtime) = meta.modified()
                    && let Ok(dur) = mtime.duration_since(UNIX_EPOCH)
                {
                    dur.as_secs().hash(h);
                    dur.subsec_nanos().hash(h);
                }
            }
            Err(_) => false.hash(h),
        }
    };

    hash_path(&paths.preen_toml_path(), &mut hasher);
    hash_path(&paths.state_json_path(), &mut hasher);

    for agent in AgentId::ALL {
        let adapter = adapter_for(agent);
        hash_path(&adapter.config_path(paths), &mut hasher);
        let skills_dir = adapter.skills_dir(paths);
        hash_path(&skills_dir, &mut hasher);
        if let Ok(entries) = fs::read_dir(&skills_dir) {
            let mut names: Vec<_> = entries.flatten().map(|e| e.file_name()).collect();
            names.sort();
            names.hash(&mut hasher);
        }
    }

    hasher.finish()
}

/// Shared order-preserving JSON `mcpServers` reader used by JSON-based Agents.
pub(crate) fn read_json_mcp_servers(
    cfg_path: &Path,
    prefer_gemini_http_url: bool,
) -> Result<BTreeMap<String, McpServerEntry>> {
    if !cfg_path.exists() {
        return Ok(BTreeMap::new());
    }
    let raw = fs::read_to_string(cfg_path)
        .with_context(|| format!("读取配置文件失败：{}", cfg_path.display()))?;
    if raw.trim().is_empty() {
        return Ok(BTreeMap::new());
    }
    let root: Value = serde_json::from_str(&raw)
        .with_context(|| format!("解析 JSON 配置失败：{}", cfg_path.display()))?;
    let Some(servers_obj) = root.get("mcpServers").and_then(Value::as_object) else {
        return Ok(BTreeMap::new());
    };

    let mut out = BTreeMap::new();
    for (name, val) in servers_obj {
        let Some(obj) = val.as_object() else {
            continue;
        };
        if let Some(parsed) = parse_json_mcp_object(obj, prefer_gemini_http_url) {
            out.insert(name.clone(), parsed);
        }
    }
    Ok(out)
}

pub(crate) fn parse_json_mcp_object(
    obj: &Map<String, Value>,
    prefer_gemini_http_url: bool,
) -> Option<McpServerEntry> {
    if obj.get("disabled").and_then(Value::as_bool) == Some(true) {
        return None;
    }
    let explicit_type = obj.get("type").and_then(Value::as_str);
    let http_url = obj.get("httpUrl").and_then(Value::as_str);
    let server_url = obj.get("serverUrl").and_then(Value::as_str);
    let url = obj.get("url").and_then(Value::as_str);
    let any_url = http_url.or(server_url).or(url);
    let command = obj.get("command").and_then(Value::as_str);

    let transport = match explicit_type {
        Some("sse") => McpTransport::Sse,
        Some("http" | "streamable-http" | "streamableHttp") => McpTransport::Http,
        Some("stdio") => McpTransport::Stdio,
        _ if http_url.is_some() => McpTransport::Http,
        _ if any_url.is_some() => {
            let _ = prefer_gemini_http_url;
            if any_url.is_some_and(|u| u.ends_with("/sse")) {
                McpTransport::Sse
            } else {
                McpTransport::Http
            }
        }
        _ if command.is_some() => McpTransport::Stdio,
        _ => return None,
    };

    let args = obj
        .get("args")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .map(ToOwned::to_owned)
                .collect()
        })
        .unwrap_or_default();

    let env = extract_string_map(obj.get("env"));
    let headers = extract_string_map(obj.get("headers"));

    Some(McpServerEntry {
        transport,
        command: command.map(ToOwned::to_owned),
        args,
        env,
        url: any_url.map(ToOwned::to_owned),
        headers,
        agents: Default::default(),
        description: None,
    })
}

fn extract_string_map(val: Option<&Value>) -> BTreeMap<String, String> {
    let Some(map) = val.and_then(Value::as_object) else {
        return BTreeMap::new();
    };
    map.iter()
        .filter_map(|(k, v)| v.as_str().map(|s| (k.clone(), s.to_owned())))
        .collect()
}

/// Shared order-preserving JSON `mcpServers.<id>` in-place mutator with rolling backup.
pub(crate) fn mutate_json_mcp_servers(
    cfg_path: &Path,
    backup_dir: &Path,
    backup_retention: usize,
    server_id: &str,
    new_value: Option<Value>,
) -> Result<()> {
    if new_value.is_none() && !cfg_path.exists() {
        return Ok(());
    }

    let mut root_map: Map<String, Value> = if cfg_path.exists() {
        let raw = fs::read_to_string(cfg_path)
            .with_context(|| format!("读取配置文件失败：{}", cfg_path.display()))?;
        if raw.trim().is_empty() {
            Map::new()
        } else {
            let parsed: Value = serde_json::from_str(&raw)
                .with_context(|| format!("解析 JSON 配置失败（为保护原文件已中止写入）：{}", cfg_path.display()))?;
            match parsed {
                Value::Object(map) => map,
                _ => anyhow::bail!("配置文件根节点不是 JSON 对象：{}", cfg_path.display()),
            }
        }
    } else {
        Map::new()
    };

    match new_value {
        Some(server_obj) => {
            let servers_entry = root_map
                .entry("mcpServers".to_string())
                .or_insert_with(|| Value::Object(Map::new()));
            let Some(servers_map) = servers_entry.as_object_mut() else {
                anyhow::bail!("配置文件中的 `mcpServers` 字段不是 JSON 对象：{}", cfg_path.display());
            };
            servers_map.insert(server_id.to_owned(), server_obj);
        }
        None => {
            if let Some(servers_map) = root_map.get_mut("mcpServers").and_then(Value::as_object_mut)
            {
                if servers_map.shift_remove(server_id).is_none() {
                    return Ok(());
                }
            } else {
                return Ok(());
            }
        }
    }

    let mut rendered =
        serde_json::to_string_pretty(&Value::Object(root_map)).context("序列化 JSON 配置失败")?;
    rendered.push('\n');
    atomic_write_with_backup(cfg_path, &rendered, backup_dir, backup_retention)?;
    Ok(())
}
