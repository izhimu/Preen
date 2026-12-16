//! Windsurf adapter (`~/.codeium/windsurf/mcp_config.json` & `~/.codeium/windsurf/skills/`).

use std::{collections::BTreeMap, path::PathBuf};

use anyhow::Result;
use serde_json::{Map, Value};

use super::{AgentAdapter, mutate_json_mcp_servers, read_json_mcp_servers};
use crate::{
    core::model::{AgentId, McpServerEntry, McpTransport},
    platform::PreenPaths,
};

pub struct WindsurfAdapter;

impl AgentAdapter for WindsurfAdapter {
    fn id(&self) -> AgentId {
        AgentId::Windsurf
    }

    fn config_path(&self, paths: &PreenPaths) -> PathBuf {
        paths
            .home_dir
            .join(".codeium")
            .join("windsurf")
            .join("mcp_config.json")
    }

    fn skills_dir(&self, paths: &PreenPaths) -> PathBuf {
        paths
            .home_dir
            .join(".codeium")
            .join("windsurf")
            .join("skills")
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
        let payload = entry.map(serialize_windsurf_mcp);
        mutate_json_mcp_servers(
            &self.config_path(paths),
            &paths.agent_backup_dir(self.id()),
            backup_retention,
            server_id,
            payload,
        )
    }
}

fn serialize_windsurf_mcp(entry: &McpServerEntry) -> Value {
    let mut obj = Map::new();
    match entry.transport {
        McpTransport::Stdio => {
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
        }
        McpTransport::Http | McpTransport::Sse => {
            if let Some(url) = &entry.url {
                obj.insert("serverUrl".into(), Value::String(url.clone()));
            }
            if !entry.headers.is_empty() {
                let mut hdr_map = Map::new();
                for (k, v) in &entry.headers {
                    hdr_map.insert(k.clone(), Value::String(v.clone()));
                }
                obj.insert("headers".into(), Value::Object(hdr_map));
            }
        }
    }
    Value::Object(obj)
}
