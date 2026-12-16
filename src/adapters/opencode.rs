//! OpenCode adapter (`~/.config/opencode/opencode.json` & `~/.config/opencode/skills/`).
//!
//! OpenCode stores MCP definitions under the top-level `"mcp"` object using:
//! - `"type": "local"`, `"command": ["bin", "arg1", ...]`, `"environment": { ... }`, `"enabled": true`
//! - `"type": "remote"`, `"url": "https://..."`, `"headers": { ... }`, `"enabled": true`

use std::{collections::BTreeMap, fs, path::PathBuf};

use anyhow::{Context, Result};
use serde_json::{Map, Value};

use super::AgentAdapter;
use crate::{
    core::model::{AgentId, McpServerEntry, McpTransport},
    platform::{PreenPaths, atomic_write_with_backup},
};

pub struct OpenCodeAdapter;

impl OpenCodeAdapter {
    fn opencode_dir(paths: &PreenPaths) -> PathBuf {
        paths.home_dir.join(".config").join("opencode")
    }
}

impl AgentAdapter for OpenCodeAdapter {
    fn id(&self) -> AgentId {
        AgentId::OpenCode
    }

    fn config_path(&self, paths: &PreenPaths) -> PathBuf {
        Self::opencode_dir(paths).join("opencode.json")
    }

    fn skills_dir(&self, paths: &PreenPaths) -> PathBuf {
        Self::opencode_dir(paths).join("skills")
    }

    fn read_mcp_servers(&self, paths: &PreenPaths) -> Result<BTreeMap<String, McpServerEntry>> {
        let cfg_path = self.config_path(paths);
        if !cfg_path.exists() {
            return Ok(BTreeMap::new());
        }
        let raw = fs::read_to_string(&cfg_path)
            .with_context(|| format!("读取 OpenCode 配置失败：{}", cfg_path.display()))?;
        if raw.trim().is_empty() {
            return Ok(BTreeMap::new());
        }
        let root: Value = serde_json::from_str(&raw)
            .with_context(|| format!("解析 OpenCode JSON 配置失败：{}", cfg_path.display()))?;
        let Some(mcp_obj) = root.get("mcp").and_then(Value::as_object) else {
            return Ok(BTreeMap::new());
        };

        let mut out = BTreeMap::new();
        for (name, val) in mcp_obj {
            let Some(obj) = val.as_object() else {
                continue;
            };
            if obj.get("enabled").and_then(Value::as_bool) == Some(false) {
                continue;
            }
            if let Some(entry) = parse_opencode_mcp(obj) {
                out.insert(name.clone(), entry);
            }
        }
        Ok(out)
    }

    fn upsert_or_remove_mcp(
        &self,
        paths: &PreenPaths,
        server_id: &str,
        entry: Option<&McpServerEntry>,
        backup_retention: usize,
    ) -> Result<()> {
        let cfg_path = self.config_path(paths);
        if entry.is_none() && !cfg_path.exists() {
            return Ok(());
        }

        let mut root_map: Map<String, Value> = if cfg_path.exists() {
            let raw = fs::read_to_string(&cfg_path)
                .with_context(|| format!("读取 OpenCode 配置失败：{}", cfg_path.display()))?;
            if raw.trim().is_empty() {
                Map::new()
            } else {
                let parsed: Value = serde_json::from_str(&raw).with_context(|| {
                    format!(
                        "解析 OpenCode JSON 配置失败（为保护原文件已中止写入）：{}",
                        cfg_path.display()
                    )
                })?;
                match parsed {
                    Value::Object(map) => map,
                    _ => anyhow::bail!("OpenCode 配置根节点不是 JSON 对象：{}", cfg_path.display()),
                }
            }
        } else {
            Map::new()
        };

        match entry {
            Some(mcp) => {
                let mcp_slot = root_map
                    .entry("mcp".to_string())
                    .or_insert_with(|| Value::Object(Map::new()));
                let Some(mcp_map) = mcp_slot.as_object_mut() else {
                    anyhow::bail!(
                        "OpenCode 配置中的 `mcp` 字段不是 JSON 对象：{}",
                        cfg_path.display()
                    );
                };
                mcp_map.insert(server_id.to_owned(), serialize_opencode_mcp(mcp));
            }
            None => {
                if let Some(mcp_map) = root_map.get_mut("mcp").and_then(Value::as_object_mut) {
                    if mcp_map.shift_remove(server_id).is_none() {
                        return Ok(());
                    }
                } else {
                    return Ok(());
                }
            }
        }

        let mut rendered = serde_json::to_string_pretty(&Value::Object(root_map))
            .context("序列化 OpenCode JSON 配置失败")?;
        rendered.push('\n');
        atomic_write_with_backup(
            &cfg_path,
            &rendered,
            &paths.agent_backup_dir(self.id()),
            backup_retention,
        )?;
        Ok(())
    }
}

fn parse_opencode_mcp(obj: &Map<String, Value>) -> Option<McpServerEntry> {
    let kind = obj.get("type").and_then(Value::as_str);
    let url = obj.get("url").and_then(Value::as_str);
    if matches!(kind, Some("remote")) || url.is_some() {
        let u = url?;
        let transport = if u.ends_with("/sse") {
            McpTransport::Sse
        } else {
            McpTransport::Http
        };
        let headers = obj
            .get("headers")
            .and_then(Value::as_object)
            .map(|m| {
                m.iter()
                    .filter_map(|(k, v)| v.as_str().map(|s| (k.clone(), s.to_owned())))
                    .collect()
            })
            .unwrap_or_default();
        return Some(McpServerEntry {
            transport,
            command: None,
            args: Vec::new(),
            env: BTreeMap::new(),
            url: Some(u.to_owned()),
            headers,
            agents: Default::default(),
            description: None,
        });
    }

    let cmd_arr = obj.get("command").and_then(Value::as_array)?;
    let mut parts = cmd_arr.iter().filter_map(Value::as_str);
    let command = parts.next()?.to_owned();
    let args: Vec<String> = parts.map(ToOwned::to_owned).collect();
    let env = obj
        .get("environment")
        .or_else(|| obj.get("env"))
        .and_then(Value::as_object)
        .map(|m| {
            m.iter()
                .filter_map(|(k, v)| v.as_str().map(|s| (k.clone(), s.to_owned())))
                .collect()
        })
        .unwrap_or_default();

    Some(McpServerEntry {
        transport: McpTransport::Stdio,
        command: Some(command),
        args,
        env,
        url: None,
        headers: BTreeMap::new(),
        agents: Default::default(),
        description: None,
    })
}

fn serialize_opencode_mcp(entry: &McpServerEntry) -> Value {
    let mut obj = Map::new();
    match entry.transport {
        McpTransport::Stdio => {
            obj.insert("type".into(), Value::String("local".into()));
            let mut cmd_vec = Vec::with_capacity(1 + entry.args.len());
            if let Some(cmd) = &entry.command {
                cmd_vec.push(Value::String(cmd.clone()));
            }
            for arg in &entry.args {
                cmd_vec.push(Value::String(arg.clone()));
            }
            obj.insert("command".into(), Value::Array(cmd_vec));
            if !entry.env.is_empty() {
                let mut env_map = Map::new();
                for (k, v) in &entry.env {
                    env_map.insert(k.clone(), Value::String(v.clone()));
                }
                obj.insert("environment".into(), Value::Object(env_map));
            }
            obj.insert("enabled".into(), Value::Bool(true));
        }
        McpTransport::Http | McpTransport::Sse => {
            obj.insert("type".into(), Value::String("remote".into()));
            if let Some(url) = &entry.url {
                obj.insert("url".into(), Value::String(url.clone()));
            }
            if !entry.headers.is_empty() {
                let mut hdr_map = Map::new();
                for (k, v) in &entry.headers {
                    hdr_map.insert(k.clone(), Value::String(v.clone()));
                }
                obj.insert("headers".into(), Value::Object(hdr_map));
            }
            obj.insert("enabled".into(), Value::Bool(true));
        }
    }
    Value::Object(obj)
}
