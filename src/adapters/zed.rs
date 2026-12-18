//! Zed adapter (`~/.config/zed/settings.json` on Unix / `%APPDATA%\Zed\settings.json` on Windows,
//! JSONC `"context_servers"` root, MCP-only client).
//!
//! Reads both modern flat `{ command, args, env }` and legacy `{ command: { path, args, env } }`
//! stdio server forms, plus remote `{ url, headers }`, and writes the modern flat format.

use std::{collections::BTreeMap, path::PathBuf};

use anyhow::Result;

use super::{
    AgentAdapter,
    json_util::{
        DisabledFieldStyle, JsonMcpSchema, JsonTransportWriteStyle, ReadMcpServer,
        mutate_json_mcp_server_with_schema, read_json_mcp_servers_with_schema,
        resolve_adapter_detection,
    },
};
use crate::{
    core::model::{AgentId, DetectionStatus, McpServerEntry},
    platform::PreenPaths,
    secret::EnvVarSyntax,
};

pub struct ZedAdapter;

const ZED_SCHEMA: JsonMcpSchema = JsonMcpSchema {
    root_key: "context_servers",
    env_syntax: EnvVarSyntax::DollarEnvBrace,
    prefer_gemini_http_url: false,
    accept_zed_nested_command: true,
    disabled_style: DisabledFieldStyle::None,
    write_style: JsonTransportWriteStyle::Zed,
};

impl ZedAdapter {
    fn zed_dir(paths: &PreenPaths) -> PathBuf {
        if cfg!(target_os = "windows") {
            paths.roaming_config_dir().join("Zed")
        } else {
            paths.xdg_config_dir().join("zed")
        }
    }
}

impl AgentAdapter for ZedAdapter {
    fn id(&self) -> AgentId {
        AgentId::Zed
    }

    fn config_path(&self, paths: &PreenPaths) -> PathBuf {
        Self::zed_dir(paths).join("settings.json")
    }

    fn skills_dir(&self, _paths: &PreenPaths) -> Option<PathBuf> {
        None
    }

    fn extra_skill_read_dirs(&self, _paths: &PreenPaths) -> Vec<PathBuf> {
        Vec::new()
    }

    fn detection_status(&self, paths: &PreenPaths) -> DetectionStatus {
        let dir = Self::zed_dir(paths);
        let configured = dir.join("settings.json").exists();
        resolve_adapter_detection(paths, self.id(), configured, dir.exists())
    }

    fn read_mcp_servers_detailed(
        &self,
        paths: &PreenPaths,
    ) -> Result<BTreeMap<String, ReadMcpServer>> {
        read_json_mcp_servers_with_schema(&self.config_path(paths), &ZED_SCHEMA)
    }

    fn upsert_or_remove_mcp(
        &self,
        paths: &PreenPaths,
        server_id: &str,
        entry: Option<&McpServerEntry>,
        backup_retention: usize,
    ) -> Result<()> {
        mutate_json_mcp_server_with_schema(
            &self.config_path(paths),
            &paths.agent_backup_dir(self.id()),
            backup_retention,
            server_id,
            entry,
            &ZED_SCHEMA,
        )
    }
}
