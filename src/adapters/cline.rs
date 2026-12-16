//! Cline (VS Code extension) adapter (`cline_mcp_settings.json` & `~/.cline/skills/`).

use std::{collections::BTreeMap, path::PathBuf};

use anyhow::Result;
use serde_json::{Map, Value};

use super::{AgentAdapter, mutate_json_mcp_servers, read_json_mcp_servers};
use crate::{
    core::model::{AgentId, McpServerEntry, McpTransport},
    platform::PreenPaths,
};

pub struct ClineAdapter;

impl ClineAdapter {
    fn vscode_global_storage_settings_dir(paths: &PreenPaths) -> PathBuf {
        let base = if cfg!(target_os = "macos") {
            paths
                .home_dir
                .join("Library")
                .join("Application Support")
                .join("Code")
        } else if cfg!(windows) {
            paths.home_dir.join("AppData").join("Roaming").join("Code")
        } else {
            paths.home_dir.join(".config").join("Code")
        };
        base.join("User")
            .join("globalStorage")
            .join("saoudrizwan.claude-dev")
            .join("settings")
    }
}

impl AgentAdapter for ClineAdapter {
    fn id(&self) -> AgentId {
        AgentId::Cline
    }

    fn config_path(&self, paths: &PreenPaths) -> PathBuf {
        Self::vscode_global_storage_settings_dir(paths).join("cline_mcp_settings.json")
    }

    fn skills_dir(&self, paths: &PreenPaths) -> PathBuf {
        paths.home_dir.join(".cline").join("skills")
    }

    fn is_detected(&self, paths: &PreenPaths) -> bool {
        let cfg = self.config_path(paths);
        if cfg.exists() {
            return true;
        }
        if self.skills_dir(paths).exists() || paths.home_dir.join(".cline").exists() {
            return true;
        }
        cfg.parent()
            .and_then(|p| p.parent())
            .is_some_and(|ext_dir| ext_dir.exists())
    }

    fn read_mcp_servers(&self, paths: &PreenPaths) -> Result<BTreeMap<String, McpServerEntry>> {
        read_json_mcp_servers(&self.config_path(paths), false)
    }

    fn upsert_or_remove_mcp(
        &self,
        paths: &PreenPaths,
        server_id: &str,
        entry: Option<&McpServerEntry>,
        backup_retention: usize,
    ) -> Result<()> {
        let payload = entry.map(serialize_cline_mcp);
        mutate_json_mcp_servers(
            &self.config_path(paths),
            &paths.agent_backup_dir(self.id()),
            backup_retention,
            server_id,
            payload,
        )
    }
}

fn serialize_cline_mcp(entry: &McpServerEntry) -> Value {
    let mut obj = Map::new();
    match entry.transport {
        McpTransport::Stdio => {
            obj.insert("type".into(), Value::String("stdio".into()));
            if let Some(cmd) = &entry.command {
                obj.insert("command".into(), Value::String(cmd.clone()));
            }
            if !entry.args.is_empty() {
                obj.insert(
                    "args".into(),
                    Value::Array(
                        entry
                            .args
                            .iter()
                            .cloned()
                            .map(Value::String)
                            .collect(),
                    ),
                );
            }
            if !entry.env.is_empty() {
                let mut env_map = Map::new();
                for (k, v) in &entry.env {
                    env_map.insert(k.clone(), Value::String(v.clone()));
                }
                obj.insert("env".into(), Value::Object(env_map));
            }
            obj.insert("disabled".into(), Value::Bool(false));
        }
        McpTransport::Http => {
            obj.insert("type".into(), Value::String("streamableHttp".into()));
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
            obj.insert("disabled".into(), Value::Bool(false));
        }
        McpTransport::Sse => {
            obj.insert("type".into(), Value::String("sse".into()));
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
            obj.insert("disabled".into(), Value::Bool(false));
        }
    }
    Value::Object(obj)
}
