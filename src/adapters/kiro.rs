//! Amazon Kiro adapter (`~/.kiro/settings/mcp.json` & `~/.kiro/skills/`).
//!
//! Translates env placeholders to Kiro's native `${VAR}` syntax and preserves `autoApprove` and
//! `disabled` fields in-place.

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

pub struct KiroAdapter;

const KIRO_SCHEMA: JsonMcpSchema = JsonMcpSchema {
    root_key: "mcpServers",
    env_syntax: EnvVarSyntax::DollarBrace,
    prefer_gemini_http_url: false,
    accept_zed_nested_command: false,
    disabled_style: DisabledFieldStyle::DisabledBool,
    write_style: JsonTransportWriteStyle::StandardUrl,
};

impl KiroAdapter {
    fn kiro_dir(paths: &PreenPaths) -> PathBuf {
        paths.home_dir.join(".kiro")
    }
}

impl AgentAdapter for KiroAdapter {
    fn id(&self) -> AgentId {
        AgentId::Kiro
    }

    fn config_path(&self, paths: &PreenPaths) -> PathBuf {
        Self::kiro_dir(paths).join("settings").join("mcp.json")
    }

    fn skills_dir(&self, paths: &PreenPaths) -> Option<PathBuf> {
        Some(Self::kiro_dir(paths).join("skills"))
    }

    fn project_skills_rel_dir(&self) -> Option<&'static str> {
        Some(".kiro/skills")
    }

    fn detection_status(&self, paths: &PreenPaths) -> DetectionStatus {
        let dir = Self::kiro_dir(paths);
        let configured =
            dir.join("settings").join("mcp.json").exists() || dir.join("skills").exists();
        resolve_adapter_detection(paths, self.id(), configured, dir.exists())
    }

    fn read_mcp_servers_detailed(
        &self,
        paths: &PreenPaths,
    ) -> Result<BTreeMap<String, ReadMcpServer>> {
        read_json_mcp_servers_with_schema(&self.config_path(paths), &KIRO_SCHEMA)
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
            &KIRO_SCHEMA,
        )
    }
}
