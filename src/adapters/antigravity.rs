//! Google Antigravity adapter with harmonized path resolution:
//! - MCP config: prefers existing `~/.gemini/antigravity/mcp_config.json`, else existing
//!   `~/.gemini/config/mcp_config.json`, else default `~/.gemini/antigravity/mcp_config.json`.
//! - Skills dir: prefers existing `~/.gemini/antigravity/skills`, else existing
//!   `~/.gemini/config/skills`, else default `~/.gemini/antigravity/skills`.
//! - Supports `stdio` and Streamable HTTP (`url` / legacy `serverUrl`); legacy SSE is unsupported.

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

pub struct AntigravityAdapter;

const ANTIGRAVITY_SCHEMA: JsonMcpSchema = JsonMcpSchema {
    root_key: "mcpServers",
    env_syntax: EnvVarSyntax::DollarEnvBrace,
    prefer_gemini_http_url: false,
    accept_zed_nested_command: false,
    disabled_style: DisabledFieldStyle::None,
    write_style: JsonTransportWriteStyle::StandardUrl,
};

impl AntigravityAdapter {
    fn legacy_mcp_path(paths: &PreenPaths) -> PathBuf {
        paths
            .home_dir
            .join(".gemini")
            .join("antigravity")
            .join("mcp_config.json")
    }

    fn unified_mcp_path(paths: &PreenPaths) -> PathBuf {
        paths
            .home_dir
            .join(".gemini")
            .join("config")
            .join("mcp_config.json")
    }

    fn legacy_skills_dir(paths: &PreenPaths) -> PathBuf {
        paths
            .home_dir
            .join(".gemini")
            .join("antigravity")
            .join("skills")
    }

    fn unified_skills_dir(paths: &PreenPaths) -> PathBuf {
        paths.home_dir.join(".gemini").join("config").join("skills")
    }
}

impl AgentAdapter for AntigravityAdapter {
    fn id(&self) -> AgentId {
        AgentId::Antigravity
    }

    fn config_path(&self, paths: &PreenPaths) -> PathBuf {
        let legacy = Self::legacy_mcp_path(paths);
        if legacy.exists() {
            return legacy;
        }
        let unified = Self::unified_mcp_path(paths);
        if unified.exists() {
            return unified;
        }
        legacy
    }

    fn all_config_paths(&self, paths: &PreenPaths) -> Vec<PathBuf> {
        vec![Self::legacy_mcp_path(paths), Self::unified_mcp_path(paths)]
    }

    fn skills_dir(&self, paths: &PreenPaths) -> Option<PathBuf> {
        let legacy = Self::legacy_skills_dir(paths);
        if legacy.exists() {
            return Some(legacy);
        }
        let unified = Self::unified_skills_dir(paths);
        if unified.exists() {
            return Some(unified);
        }
        Some(legacy)
    }

    fn extra_skill_read_dirs(&self, paths: &PreenPaths) -> Vec<PathBuf> {
        vec![
            Self::unified_skills_dir(paths),
            Self::legacy_skills_dir(paths),
            paths.home_dir.join(".gemini").join("skills"),
            paths.universal_skills_dir(),
        ]
    }

    fn project_skills_rel_dir(&self) -> Option<&'static str> {
        Some(".agent/skills")
    }

    fn detection_status(&self, paths: &PreenPaths) -> DetectionStatus {
        let configured = Self::legacy_mcp_path(paths).exists()
            || Self::unified_mcp_path(paths).exists()
            || Self::legacy_skills_dir(paths).exists()
            || Self::unified_skills_dir(paths).exists();
        let gemini = paths.home_dir.join(".gemini");
        let sandbox_installed = gemini.join("antigravity").exists()
            || gemini.join("config").exists()
            || gemini.join("antigravity-cli").exists();
        resolve_adapter_detection(paths, self.id(), configured, sandbox_installed)
    }

    fn read_mcp_servers_detailed(
        &self,
        paths: &PreenPaths,
    ) -> Result<BTreeMap<String, ReadMcpServer>> {
        let mut merged = BTreeMap::new();
        for cfg in self.all_config_paths(paths) {
            if !cfg.exists() {
                continue;
            }
            for (k, v) in read_json_mcp_servers_with_schema(&cfg, &ANTIGRAVITY_SCHEMA)? {
                merged.entry(k).or_insert(v);
            }
        }
        Ok(merged)
    }

    fn upsert_or_remove_mcp(
        &self,
        paths: &PreenPaths,
        server_id: &str,
        entry: Option<&McpServerEntry>,
        backup_retention: usize,
    ) -> Result<()> {
        let backup_dir = paths.agent_backup_dir(self.id());
        if entry.is_none() {
            // Remove from whichever Antigravity config files exist on disk
            for cfg in self.all_config_paths(paths) {
                if cfg.exists() {
                    mutate_json_mcp_server_with_schema(
                        &cfg,
                        &backup_dir,
                        backup_retention,
                        server_id,
                        None,
                        &ANTIGRAVITY_SCHEMA,
                    )?;
                }
            }
            return Ok(());
        }
        let primary = self.config_path(paths);
        mutate_json_mcp_server_with_schema(
            &primary,
            &backup_dir,
            backup_retention,
            server_id,
            entry,
            &ANTIGRAVITY_SCHEMA,
        )?;
        // Prevent split-brain when both legacy and unified mcp_config.json exist and secondary
        // also contains `server_id`.
        for cfg in self.all_config_paths(paths) {
            if cfg != primary
                && cfg.exists()
                && read_json_mcp_servers_with_schema(&cfg, &ANTIGRAVITY_SCHEMA)
                    .is_ok_and(|m| m.contains_key(server_id))
            {
                mutate_json_mcp_server_with_schema(
                    &cfg,
                    &backup_dir,
                    backup_retention,
                    server_id,
                    entry,
                    &ANTIGRAVITY_SCHEMA,
                )?;
            }
        }
        Ok(())
    }
}
