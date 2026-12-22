//! Oh My Pi (`omp`) adapter (`~/.omp/agent/mcp.json` & `~/.omp/agent/skills/`).
//!
//! Honors `$PI_CODING_AGENT_DIR` / `$OMP_PROFILE` when running on a live host, preserves `$schema`,
//! `disabledServers`, `enabledServers`, and unmanaged per-server fields (`oauth`, `auth`, `timeout`,
//! etc.), and translates `${env:VAR}` into OMP's native bare env-var / `!printf` resolution rules.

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
    platform::{PreenPaths, validate_safe_slug},
    secret::EnvVarSyntax,
};

pub struct OmpAdapter;

const OMP_SCHEMA: JsonMcpSchema = JsonMcpSchema {
    root_key: "mcpServers",
    env_syntax: EnvVarSyntax::OmpNative,
    prefer_gemini_http_url: false,
    accept_zed_nested_command: false,
    disabled_style: DisabledFieldStyle::None,
    write_style: JsonTransportWriteStyle::Claude,
};

impl OmpAdapter {
    pub fn agent_dir(paths: &PreenPaths) -> PathBuf {
        if let Some(custom) = paths.env_override("OMP_CODING_AGENT_DIR") {
            return PathBuf::from(custom);
        }
        if let Some(custom) = paths.env_override("PI_CODING_AGENT_DIR") {
            let p = PathBuf::from(custom);
            let is_omp_shaped = p.components().any(|c| c.as_os_str() == ".omp")
                || p.join("config.yml").exists()
                || p.join("models.yml").exists();
            let is_pi_shaped =
                p.components().any(|c| c.as_os_str() == ".pi") || p.join("settings.json").exists();
            if is_omp_shaped || !is_pi_shaped {
                return p;
            }
        }
        let omp_root = paths.home_dir.join(".omp");
        if let Some(profile) = paths.env_override("OMP_PROFILE")
            && validate_safe_slug(&profile).is_ok()
        {
            return omp_root.join("profiles").join(profile).join("agent");
        }
        omp_root.join("agent")
    }
}

impl AgentAdapter for OmpAdapter {
    fn id(&self) -> AgentId {
        AgentId::Omp
    }

    fn config_path(&self, paths: &PreenPaths) -> PathBuf {
        Self::agent_dir(paths).join("mcp.json")
    }

    fn skills_dir(&self, paths: &PreenPaths) -> Option<PathBuf> {
        Some(Self::agent_dir(paths).join("skills"))
    }

    fn project_skills_rel_dir(&self) -> Option<&'static str> {
        Some(".omp/skills")
    }

    fn detection_status(&self, paths: &PreenPaths) -> DetectionStatus {
        let agent_dir = Self::agent_dir(paths);
        let omp_root = paths.home_dir.join(".omp");
        let configured = agent_dir.join("mcp.json").exists()
            || agent_dir.join("skills").exists()
            || agent_dir.join("config.yml").exists()
            || agent_dir.join("models.yml").exists();
        let installed_marker = agent_dir.exists() || omp_root.exists();
        resolve_adapter_detection(paths, self.id(), configured, installed_marker)
    }

    fn read_mcp_servers_detailed(
        &self,
        paths: &PreenPaths,
    ) -> Result<BTreeMap<String, ReadMcpServer>> {
        read_json_mcp_servers_with_schema(&self.config_path(paths), &OMP_SCHEMA)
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
            &OMP_SCHEMA,
        )
    }
}
