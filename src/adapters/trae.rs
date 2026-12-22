//! Trae adapter (`Trae/User/mcp.json` & `~/.trae/skills/`).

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

pub struct TraeAdapter;

const TRAE_SCHEMA: JsonMcpSchema = JsonMcpSchema {
    root_key: "mcpServers",
    env_syntax: EnvVarSyntax::DollarEnvBrace,
    prefer_gemini_http_url: false,
    accept_zed_nested_command: false,
    disabled_style: DisabledFieldStyle::None,
    write_style: JsonTransportWriteStyle::StandardUrl,
};

impl TraeAdapter {
    fn user_dir(paths: &PreenPaths) -> PathBuf {
        let intl = paths.roaming_config_dir().join("Trae").join("User");
        if intl.exists() {
            return intl;
        }
        let cn = paths.roaming_config_dir().join("Trae CN").join("User");
        if cn.exists() {
            return cn;
        }
        intl
    }
}

impl AgentAdapter for TraeAdapter {
    fn id(&self) -> AgentId {
        AgentId::Trae
    }

    fn config_path(&self, paths: &PreenPaths) -> PathBuf {
        Self::user_dir(paths).join("mcp.json")
    }

    fn all_config_paths(&self, paths: &PreenPaths) -> Vec<PathBuf> {
        vec![
            paths
                .roaming_config_dir()
                .join("Trae")
                .join("User")
                .join("mcp.json"),
            paths
                .roaming_config_dir()
                .join("Trae CN")
                .join("User")
                .join("mcp.json"),
        ]
    }

    fn skills_dir(&self, paths: &PreenPaths) -> Option<PathBuf> {
        let intl = paths.home_dir.join(".trae").join("skills");
        if intl.exists() {
            return Some(intl);
        }
        let cn = paths.home_dir.join(".trae-cn").join("skills");
        if cn.exists() {
            return Some(cn);
        }
        Some(intl)
    }

    fn project_skills_rel_dir(&self) -> Option<&'static str> {
        Some(".trae/skills")
    }

    fn detection_status(&self, paths: &PreenPaths) -> DetectionStatus {
        let user_dir = Self::user_dir(paths);
        let trae_home = paths.home_dir.join(".trae");
        let configured = user_dir.join("mcp.json").exists() || trae_home.join("skills").exists();
        let sandbox_installed = user_dir.join("settings.json").exists() || trae_home.exists();
        resolve_adapter_detection(paths, self.id(), configured, sandbox_installed)
    }

    fn read_mcp_servers_detailed(
        &self,
        paths: &PreenPaths,
    ) -> Result<BTreeMap<String, ReadMcpServer>> {
        read_json_mcp_servers_with_schema(&self.config_path(paths), &TRAE_SCHEMA)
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
            &TRAE_SCHEMA,
        )
    }
}
