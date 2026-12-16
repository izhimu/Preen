//! Gemini CLI adapter (`~/.gemini/settings.json` & `~/.gemini/skills/`).

use std::{collections::BTreeMap, path::PathBuf};

use anyhow::Result;
use serde_json::{Map, Value};

use super::{AgentAdapter, mutate_json_mcp_servers, read_json_mcp_servers};
use crate::{
    core::model::{AgentId, McpServerEntry, McpTransport},
    platform::PreenPaths,
};

pub struct GeminiCliAdapter;

impl AgentAdapter for GeminiCliAdapter {
    fn id(&self) -> AgentId {
        AgentId::GeminiCli
    }

    fn config_path(&self, paths: &PreenPaths) -> PathBuf {
        paths.home_dir.join(".gemini").join("settings.json")
    }

    fn skills_dir(&self, paths: &PreenPaths) -> PathBuf {
        paths.home_dir.join(".gemini").join("skills")
    }

    fn read_mcp_servers(&self, paths: &PreenPaths) -> Result<BTreeMap<String, McpServerEntry>> {
        read_json_mcp_servers(&self.config_path(paths), true)
    }

    fn upsert_or_remove_mcp(
        &self,
        paths: &PreenPaths,
        server_id: &str,
        entry: Option<&McpServerEntry>,
        backup_retention: usize,
    ) -> Result<()> {
        let payload = entry.map(serialize_gemini_mcp);
        mutate_json_mcp_servers(
            &self.config_path(paths),
            &paths.agent_backup_dir(self.id()),
            backup_retention,
            server_id,
            payload,
        )
    }
}

fn serialize_gemini_mcp(entry: &McpServerEntry) -> Value {
    let mut obj = Map::new();
    match entry.transport {
        McpTransport::Stdio => {
            if let Some(cmd) = &entry.command {
                obj.insert("command".into(), Value::String(cmd.clone()));
            }
            if !entry.args.is_empty() {
                obj.insert(
                    "args".into(),
                    Value::Array(entry.args.iter().cloned().map(Value::String).collect()),
                );
            }
            if !entry.env.is_empty() {
                let env_map: Map<String, Value> = entry
                    .env
                    .iter()
                    .map(|(k, v)| (k.clone(), Value::String(v.clone())))
                    .collect();
                obj.insert("env".into(), Value::Object(env_map));
            }
        }
        McpTransport::Http => {
            if let Some(url) = &entry.url {
                obj.insert("httpUrl".into(), Value::String(url.clone()));
            }
            if !entry.headers.is_empty() {
                let hdr_map: Map<String, Value> = entry
                    .headers
                    .iter()
                    .map(|(k, v)| (k.clone(), Value::String(v.clone())))
                    .collect();
                obj.insert("headers".into(), Value::Object(hdr_map));
            }
        }
        McpTransport::Sse => {
            if let Some(url) = &entry.url {
                obj.insert("url".into(), Value::String(url.clone()));
            }
            if !entry.headers.is_empty() {
                let hdr_map: Map<String, Value> = entry
                    .headers
                    .iter()
                    .map(|(k, v)| (k.clone(), Value::String(v.clone())))
                    .collect();
                obj.insert("headers".into(), Value::Object(hdr_map));
            }
        }
    }
    Value::Object(obj)
}
