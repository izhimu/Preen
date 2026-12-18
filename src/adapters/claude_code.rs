//! Claude Code adapter (`~/.claude.json` & `~/.claude/skills/`, honoring `$CLAUDE_CONFIG_DIR`).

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

pub struct ClaudeCodeAdapter;

const CLAUDE_SCHEMA: JsonMcpSchema = JsonMcpSchema {
    root_key: "mcpServers",
    env_syntax: EnvVarSyntax::DollarBrace,
    prefer_gemini_http_url: false,
    accept_zed_nested_command: false,
    disabled_style: DisabledFieldStyle::None,
    write_style: JsonTransportWriteStyle::Claude,
};

impl ClaudeCodeAdapter {
    fn claude_dir(paths: &PreenPaths) -> PathBuf {
        paths
            .env_override("CLAUDE_CONFIG_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| paths.home_dir.join(".claude"))
    }
}

impl AgentAdapter for ClaudeCodeAdapter {
    fn id(&self) -> AgentId {
        AgentId::ClaudeCode
    }

    fn config_path(&self, paths: &PreenPaths) -> PathBuf {
        if let Some(custom_dir) = paths.env_override("CLAUDE_CONFIG_DIR") {
            PathBuf::from(custom_dir).join(".claude.json")
        } else {
            paths.home_dir.join(".claude.json")
        }
    }

    fn skills_dir(&self, paths: &PreenPaths) -> Option<PathBuf> {
        Some(Self::claude_dir(paths).join("skills"))
    }

    fn project_skills_rel_dir(&self) -> Option<&'static str> {
        Some(".claude/skills")
    }

    fn detection_status(&self, paths: &PreenPaths) -> DetectionStatus {
        let cfg = self.config_path(paths);
        let dir = Self::claude_dir(paths);
        let configured =
            cfg.exists() || dir.join("skills").exists() || dir.join("settings.json").exists();
        resolve_adapter_detection(paths, self.id(), configured, dir.exists())
    }

    fn read_mcp_servers_detailed(
        &self,
        paths: &PreenPaths,
    ) -> Result<BTreeMap<String, ReadMcpServer>> {
        read_json_mcp_servers_with_schema(&self.config_path(paths), &CLAUDE_SCHEMA)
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
            &CLAUDE_SCHEMA,
        )
    }
}
