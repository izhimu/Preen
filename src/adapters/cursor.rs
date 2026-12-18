//! Cursor adapter (`~/.cursor/mcp.json` & `~/.cursor/skills/`).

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

pub struct CursorAdapter;

const CURSOR_SCHEMA: JsonMcpSchema = JsonMcpSchema {
    root_key: "mcpServers",
    env_syntax: EnvVarSyntax::DollarEnvBrace,
    prefer_gemini_http_url: false,
    accept_zed_nested_command: false,
    disabled_style: DisabledFieldStyle::None,
    write_style: JsonTransportWriteStyle::StandardUrl,
};

impl AgentAdapter for CursorAdapter {
    fn id(&self) -> AgentId {
        AgentId::Cursor
    }

    fn config_path(&self, paths: &PreenPaths) -> PathBuf {
        paths.home_dir.join(".cursor").join("mcp.json")
    }

    fn skills_dir(&self, paths: &PreenPaths) -> Option<PathBuf> {
        Some(paths.home_dir.join(".cursor").join("skills"))
    }

    fn project_skills_rel_dir(&self) -> Option<&'static str> {
        Some(".cursor/skills")
    }

    fn detection_status(&self, paths: &PreenPaths) -> DetectionStatus {
        let dir = paths.home_dir.join(".cursor");
        let configured = dir.join("mcp.json").exists() || dir.join("skills").exists();
        resolve_adapter_detection(paths, self.id(), configured, dir.exists())
    }

    fn read_mcp_servers_detailed(
        &self,
        paths: &PreenPaths,
    ) -> Result<BTreeMap<String, ReadMcpServer>> {
        read_json_mcp_servers_with_schema(&self.config_path(paths), &CURSOR_SCHEMA)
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
            &CURSOR_SCHEMA,
        )
    }
}
