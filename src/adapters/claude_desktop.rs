//! Claude Desktop adapter (`claude_desktop_config.json`, MCP-only client).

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

pub struct ClaudeDesktopAdapter;

const CLAUDE_DESKTOP_SCHEMA: JsonMcpSchema = JsonMcpSchema {
    root_key: "mcpServers",
    env_syntax: EnvVarSyntax::DollarEnvBrace,
    prefer_gemini_http_url: false,
    accept_zed_nested_command: false,
    disabled_style: DisabledFieldStyle::None,
    write_style: JsonTransportWriteStyle::StandardUrl,
};

impl ClaudeDesktopAdapter {
    fn app_dir(paths: &PreenPaths) -> PathBuf {
        let standard = paths.roaming_config_dir().join("Claude");
        if standard.exists() {
            return standard;
        }
        let packages_dir = paths.home_dir.join("AppData/Local/Packages");
        if let Ok(entries) = std::fs::read_dir(&packages_dir) {
            for entry in entries.flatten() {
                if entry
                    .file_name()
                    .to_str()
                    .is_some_and(|n| n.starts_with("Claude_"))
                {
                    let msix = entry.path().join("LocalCache/Roaming/Claude");
                    if msix.exists() {
                        return msix;
                    }
                }
            }
        }
        standard
    }
}

impl AgentAdapter for ClaudeDesktopAdapter {
    fn id(&self) -> AgentId {
        AgentId::ClaudeDesktop
    }

    fn config_path(&self, paths: &PreenPaths) -> PathBuf {
        Self::app_dir(paths).join("claude_desktop_config.json")
    }

    fn skills_dir(&self, _paths: &PreenPaths) -> Option<PathBuf> {
        None
    }

    fn extra_skill_read_dirs(&self, _paths: &PreenPaths) -> Vec<PathBuf> {
        Vec::new()
    }

    fn detection_status(&self, paths: &PreenPaths) -> DetectionStatus {
        let dir = Self::app_dir(paths);
        let configured = dir.join("claude_desktop_config.json").exists();
        resolve_adapter_detection(paths, self.id(), configured, dir.exists())
    }

    fn read_mcp_servers_detailed(
        &self,
        paths: &PreenPaths,
    ) -> Result<BTreeMap<String, ReadMcpServer>> {
        read_json_mcp_servers_with_schema(&self.config_path(paths), &CLAUDE_DESKTOP_SCHEMA)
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
            &CLAUDE_DESKTOP_SCHEMA,
        )
    }
}
