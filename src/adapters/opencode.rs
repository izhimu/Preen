//! OpenCode adapter (`~/.config/opencode/opencode.json[c]` & `~/.config/opencode/skills/`,
//! honoring `$XDG_CONFIG_HOME` and `$OPENCODE_CONFIG`).
//!
//! OpenCode stores MCP definitions under the top-level `"mcp"` object using:
//! - `"type": "local"`, `"command": ["bin", "arg1", ...]`, `"environment": { ... }`, `"enabled": true`
//! - `"type": "remote"`, `"url": "https://..."`, `"headers": { ... }`, `"enabled": true`
//!
//! Expands environment variables via `{env:VAR}` (translated automatically from `${env:VAR}`).

use std::{collections::BTreeMap, fs, path::PathBuf};

use anyhow::{Context, Result};
use serde_json::{Map, Value};

use super::{
    AgentAdapter,
    json_util::{
        ReadMcpServer, parse_jsonc_value, render_jsonc_preserving_comments,
        resolve_adapter_detection,
    },
};
use crate::{
    core::model::{AgentId, DetectionStatus, McpServerEntry, McpTransport},
    platform::{PreenPaths, atomic_write_with_backup},
    secret::{EnvVarSyntax, normalize_env_placeholders_from, translate_env_placeholders},
};

pub struct OpenCodeAdapter;

impl OpenCodeAdapter {
    fn opencode_dir(paths: &PreenPaths) -> PathBuf {
        paths.xdg_config_dir().join("opencode")
    }
}

impl AgentAdapter for OpenCodeAdapter {
    fn id(&self) -> AgentId {
        AgentId::OpenCode
    }

    fn config_path(&self, paths: &PreenPaths) -> PathBuf {
        if let Some(custom) = paths.env_override("OPENCODE_CONFIG") {
            return PathBuf::from(custom);
        }
        let dir = Self::opencode_dir(paths);
        let jsonc = dir.join("opencode.jsonc");
        if jsonc.exists() {
            return jsonc;
        }
        dir.join("opencode.json")
    }

    fn all_config_paths(&self, paths: &PreenPaths) -> Vec<PathBuf> {
        let dir = Self::opencode_dir(paths);
        let mut out = vec![self.config_path(paths)];
        for candidate in [dir.join("opencode.jsonc"), dir.join("opencode.json")] {
            if !out.contains(&candidate) {
                out.push(candidate);
            }
        }
        out
    }

    fn skills_dir(&self, paths: &PreenPaths) -> Option<PathBuf> {
        Some(Self::opencode_dir(paths).join("skills"))
    }

    fn project_skills_rel_dir(&self) -> Option<&'static str> {
        Some(".opencode/skills")
    }

    fn detection_status(&self, paths: &PreenPaths) -> DetectionStatus {
        let dir = Self::opencode_dir(paths);
        let configured =
            self.all_config_paths(paths).iter().any(|p| p.exists()) || dir.join("skills").exists();
        resolve_adapter_detection(paths, self.id(), configured, dir.exists())
    }

    fn read_mcp_servers_detailed(
        &self,
        paths: &PreenPaths,
    ) -> Result<BTreeMap<String, ReadMcpServer>> {
        let cfg_path = self.config_path(paths);
        if !cfg_path.exists() {
            return Ok(BTreeMap::new());
        }
        let raw = fs::read_to_string(&cfg_path)
            .with_context(|| format!("读取 OpenCode 配置失败：{}", cfg_path.display()))?;
        if raw.trim().is_empty() {
            return Ok(BTreeMap::new());
        }
        let root = parse_jsonc_value(&raw).with_context(|| {
            format!("解析 OpenCode JSON/JSONC 配置失败：{}", cfg_path.display())
        })?;
        let Some(mcp_obj) = root.get("mcp").and_then(Value::as_object) else {
            return Ok(BTreeMap::new());
        };

        let mut out = BTreeMap::new();
        for (name, val) in mcp_obj {
            let Some(obj) = val.as_object() else {
                continue;
            };
            let disabled = obj.get("enabled").and_then(Value::as_bool) == Some(false)
                || obj.get("disabled").and_then(Value::as_bool) == Some(true);
            if let Some(entry) = parse_opencode_mcp(obj) {
                out.insert(name.clone(), ReadMcpServer { entry, disabled });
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

        let existing_raw = if cfg_path.exists() {
            fs::read_to_string(&cfg_path)
                .with_context(|| format!("读取 OpenCode 配置失败：{}", cfg_path.display()))?
        } else {
            String::new()
        };

        let mut root_map: Map<String, Value> = if existing_raw.trim().is_empty() {
            Map::new()
        } else {
            let parsed = parse_jsonc_value(&existing_raw).with_context(|| {
                format!(
                    "解析 OpenCode JSON/JSONC 配置失败（为保护原文件已中止写入）：{}",
                    cfg_path.display()
                )
            })?;
            match parsed {
                Value::Object(map) => map,
                _ => anyhow::bail!("OpenCode 配置根节点不是 JSON 对象：{}", cfg_path.display()),
            }
        };

        let updated_mcp_val = match entry {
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
                // Merge managed keys in-place so unmanaged fields (`timeout`, `oauth`, `cwd`) survive
                let target = mcp_map
                    .entry(server_id.to_owned())
                    .or_insert_with(|| Value::Object(Map::new()));
                if !target.is_object() {
                    *target = Value::Object(Map::new());
                }
                if let Some(obj) = target.as_object_mut() {
                    apply_opencode_mcp_in_place(obj, mcp);
                }
                Value::Object(mcp_map.clone())
            }
            None => {
                if let Some(mcp_map) = root_map.get_mut("mcp").and_then(Value::as_object_mut) {
                    if mcp_map.shift_remove(server_id).is_none() {
                        return Ok(());
                    }
                    Value::Object(mcp_map.clone())
                } else {
                    return Ok(());
                }
            }
        };

        let rendered =
            render_jsonc_preserving_comments(&existing_raw, "mcp", &updated_mcp_val, &root_map)?;
        atomic_write_with_backup(
            &cfg_path,
            &rendered,
            &paths.agent_backup_dir(self.id()),
            backup_retention,
        )?;
        Ok(())
    }
}

fn norm(s: &str) -> String {
    normalize_env_placeholders_from(s, EnvVarSyntax::CurlyEnvBrace)
}

fn emit_env(s: &str) -> String {
    translate_env_placeholders(s, EnvVarSyntax::CurlyEnvBrace)
}

fn parse_opencode_mcp(obj: &Map<String, Value>) -> Option<McpServerEntry> {
    let kind = obj.get("type").and_then(Value::as_str);
    let url = obj.get("url").and_then(Value::as_str);
    if matches!(kind, Some("remote")) || url.is_some() {
        let u = norm(url?);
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
                    .filter_map(|(k, v)| v.as_str().map(|s| (k.clone(), norm(s))))
                    .collect()
            })
            .unwrap_or_default();
        return Some(McpServerEntry {
            transport,
            command: None,
            args: Vec::new(),
            env: BTreeMap::new(),
            url: Some(u),
            headers,
            agents: Default::default(),
            description: None,
        });
    }

    let cmd_arr = obj.get("command").and_then(Value::as_array)?;
    let mut parts = cmd_arr.iter().filter_map(Value::as_str).map(norm);
    let command = parts.next()?;
    let args: Vec<String> = parts.collect();
    let env = obj
        .get("environment")
        .or_else(|| obj.get("env"))
        .and_then(Value::as_object)
        .map(|m| {
            m.iter()
                .filter_map(|(k, v)| v.as_str().map(|s| (k.clone(), norm(s))))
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

fn apply_opencode_mcp_in_place(obj: &mut Map<String, Value>, entry: &McpServerEntry) {
    match entry.transport {
        McpTransport::Stdio => {
            obj.shift_remove("url");
            obj.shift_remove("headers");
            obj.insert("type".into(), Value::String("local".into()));
            let mut cmd_vec = Vec::with_capacity(1 + entry.args.len());
            if let Some(cmd) = &entry.command {
                cmd_vec.push(Value::String(emit_env(cmd)));
            }
            for arg in &entry.args {
                cmd_vec.push(Value::String(emit_env(arg)));
            }
            obj.insert("command".into(), Value::Array(cmd_vec));
            if !entry.env.is_empty() {
                let mut env_map = Map::new();
                for (k, v) in &entry.env {
                    env_map.insert(k.clone(), Value::String(emit_env(v)));
                }
                obj.insert("environment".into(), Value::Object(env_map));
            } else {
                obj.shift_remove("environment");
            }
            obj.insert("enabled".into(), Value::Bool(true));
        }
        McpTransport::Http | McpTransport::Sse => {
            obj.shift_remove("command");
            obj.shift_remove("environment");
            obj.shift_remove("env");
            obj.insert("type".into(), Value::String("remote".into()));
            if let Some(url) = &entry.url {
                obj.insert("url".into(), Value::String(emit_env(url)));
            } else {
                obj.shift_remove("url");
            }
            if !entry.headers.is_empty() {
                let mut hdr_map = Map::new();
                for (k, v) in &entry.headers {
                    hdr_map.insert(k.clone(), Value::String(emit_env(v)));
                }
                obj.insert("headers".into(), Value::Object(hdr_map));
            } else {
                obj.shift_remove("headers");
            }
            obj.insert("enabled".into(), Value::Bool(true));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn opencode_reads_jsonc_translates_curly_env_and_preserves_oauth() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = PreenPaths::for_root(tmp.path());
        let jsonc = paths
            .home_dir
            .join(".config")
            .join("opencode")
            .join("opencode.jsonc");
        fs::create_dir_all(jsonc.parent().unwrap()).unwrap();
        fs::write(
            &jsonc,
            r#"{
  // OpenCode JSONC config
  "$schema": "https://opencode.ai/config.json",
  "mcp": {
    "remote-api": {
      "type": "remote",
      "url": "https://mcp.example.com/mcp",
      "headers": { "Authorization": "Bearer {env:OC_KEY}" },
      "timeout": 15000,
      "enabled": true,
    },
  },
}"#,
        )
        .unwrap();

        assert_eq!(OpenCodeAdapter.config_path(&paths), jsonc);
        let parsed = OpenCodeAdapter.read_mcp_servers(&paths).unwrap();
        assert_eq!(
            parsed["remote-api"].headers["Authorization"],
            "Bearer ${env:OC_KEY}"
        );

        OpenCodeAdapter
            .upsert_or_remove_mcp(&paths, "remote-api", Some(&parsed["remote-api"]), 5)
            .unwrap();
        let raw = fs::read_to_string(&jsonc).unwrap();
        assert!(raw.contains("// OpenCode JSONC config"));
        assert!(raw.contains("{env:OC_KEY}"));
        assert!(raw.contains("\"timeout\": 15000"));
    }
}
