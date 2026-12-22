//! Pi Coding Agent (`pi`) adapter (`~/.pi/agent/mcp.json` & `~/.pi/agent/skills/`).
//!
//! Pi 1.0+ (`@earendil-works/pi-coding-agent` / `@mariozechner/pi-coding-agent`) speaks stdio and
//! Streamable HTTP in `~/.pi/agent/mcp.json` (legacy SSE is rejected), resolves `${VAR}` inside
//! `env` and `headers`, preserves unknown fields (`toolExposure`, `lifecycle`, `idleTimeout`, `cwd`),
//! and reads both `~/.pi/agent/skills/` and universal `~/.agents/skills/`.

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

pub struct PiAdapter;

const PI_SCHEMA: JsonMcpSchema = JsonMcpSchema {
    root_key: "mcpServers",
    env_syntax: EnvVarSyntax::DollarBrace,
    prefer_gemini_http_url: false,
    accept_zed_nested_command: false,
    disabled_style: DisabledFieldStyle::None,
    write_style: JsonTransportWriteStyle::StandardUrl,
};

impl PiAdapter {
    pub fn agent_dir(paths: &PreenPaths) -> PathBuf {
        if let Some(custom) = paths.env_override("PI_CODING_AGENT_DIR") {
            let p = PathBuf::from(custom);
            let is_omp_only = p.components().any(|c| c.as_os_str() == ".omp")
                || ((p.join("config.yml").exists() || p.join("models.yml").exists())
                    && !p.join("settings.json").exists());
            if !is_omp_only {
                return p;
            }
        }
        paths.home_dir.join(".pi").join("agent")
    }
}

impl AgentAdapter for PiAdapter {
    fn id(&self) -> AgentId {
        AgentId::Pi
    }

    fn config_path(&self, paths: &PreenPaths) -> PathBuf {
        Self::agent_dir(paths).join("mcp.json")
    }

    fn skills_dir(&self, paths: &PreenPaths) -> Option<PathBuf> {
        Some(Self::agent_dir(paths).join("skills"))
    }

    fn project_skills_rel_dir(&self) -> Option<&'static str> {
        Some(".pi/skills")
    }

    fn detection_status(&self, paths: &PreenPaths) -> DetectionStatus {
        let agent_dir = Self::agent_dir(paths);
        let pi_root = paths.home_dir.join(".pi");
        let configured = agent_dir.join("mcp.json").exists()
            || agent_dir.join("skills").exists()
            || agent_dir.join("settings.json").exists()
            || agent_dir.join("models.json").exists();
        let installed_marker = agent_dir.exists() || pi_root.exists();
        resolve_adapter_detection(paths, self.id(), configured, installed_marker)
    }

    fn read_mcp_servers_detailed(
        &self,
        paths: &PreenPaths,
    ) -> Result<BTreeMap<String, ReadMcpServer>> {
        read_json_mcp_servers_with_schema(&self.config_path(paths), &PI_SCHEMA)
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
            &PI_SCHEMA,
        )
    }
}
