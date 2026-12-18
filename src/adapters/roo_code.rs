//! Roo Code adapter covering VS Code-family IDE
//! `globalStorage/rooveterinaryinc.roo-cline/settings/mcp_settings.json` and `~/.roo/skills/`.
//!
//! Emits hyphenated `"type": "streamable-http"` (required by Roo Code) and preserves `alwaysAllow`
//! and `timeout` fields in-place.

use std::{collections::BTreeMap, path::PathBuf};

use anyhow::Result;

use super::{
    AgentAdapter,
    json_util::{
        DisabledFieldStyle, JsonMcpSchema, JsonTransportWriteStyle, ReadMcpServer,
        detected_ide_extension_configs, ide_extension_config_path,
        mutate_json_mcp_server_with_schema, read_json_mcp_servers_with_schema,
        resolve_adapter_detection,
    },
};
use crate::{
    core::model::{AgentId, DetectionStatus, McpServerEntry},
    platform::PreenPaths,
    secret::EnvVarSyntax,
};

pub struct RooCodeAdapter;

const ROO_EXT_ID: &str = "rooveterinaryinc.roo-cline";
const ROO_REL_CFG: &str = "settings/mcp_settings.json";

const ROO_SCHEMA: JsonMcpSchema = JsonMcpSchema {
    root_key: "mcpServers",
    env_syntax: EnvVarSyntax::DollarEnvBrace,
    prefer_gemini_http_url: false,
    accept_zed_nested_command: false,
    disabled_style: DisabledFieldStyle::DisabledBool,
    write_style: JsonTransportWriteStyle::RooCode,
};

impl RooCodeAdapter {
    fn default_vscode_config(paths: &PreenPaths) -> PathBuf {
        ide_extension_config_path(paths, "Code", ROO_EXT_ID, ROO_REL_CFG)
    }
}

impl AgentAdapter for RooCodeAdapter {
    fn id(&self) -> AgentId {
        AgentId::RooCode
    }

    fn config_path(&self, paths: &PreenPaths) -> PathBuf {
        let all = self.all_config_paths(paths);
        if let Some(existing) = all.iter().find(|p| p.exists()) {
            return existing.clone();
        }
        all.into_iter()
            .next()
            .unwrap_or_else(|| Self::default_vscode_config(paths))
    }

    fn all_config_paths(&self, paths: &PreenPaths) -> Vec<PathBuf> {
        let mut found = detected_ide_extension_configs(paths, ROO_EXT_ID, ROO_REL_CFG);
        if found.is_empty() {
            found.push(Self::default_vscode_config(paths));
        }
        found
    }

    fn skills_dir(&self, paths: &PreenPaths) -> Option<PathBuf> {
        Some(paths.home_dir.join(".roo").join("skills"))
    }

    fn project_skills_rel_dir(&self) -> Option<&'static str> {
        Some(".roo/skills")
    }

    fn detection_status(&self, paths: &PreenPaths) -> DetectionStatus {
        let all = self.all_config_paths(paths);
        let configured =
            all.iter().any(|p| p.exists()) || paths.home_dir.join(".roo").join("skills").exists();
        let sandbox_installed = !detected_ide_extension_configs(paths, ROO_EXT_ID, ROO_REL_CFG)
            .is_empty()
            || paths.home_dir.join(".roo").exists();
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
            for (k, v) in read_json_mcp_servers_with_schema(&cfg, &ROO_SCHEMA)? {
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
        let targets = self.all_config_paths(paths);
        let root_backup = paths.agent_backup_dir(self.id());
        let multi = targets.len() > 1;
        for (idx, cfg) in targets.into_iter().enumerate() {
            let slot_dir = if multi {
                root_backup.join(roo_host_backup_slot(&cfg, idx))
            } else {
                root_backup.clone()
            };
            mutate_json_mcp_server_with_schema(
                &cfg,
                &slot_dir,
                backup_retention,
                server_id,
                entry,
                &ROO_SCHEMA,
            )?;
        }
        Ok(())
    }

    fn latest_backup(&self, paths: &PreenPaths) -> Option<crate::platform::BackupInfo> {
        let targets = self.all_config_paths(paths);
        let root_backup = paths.agent_backup_dir(self.id());
        let multi = targets.len() > 1;
        targets
            .into_iter()
            .enumerate()
            .filter_map(|(idx, cfg)| {
                let slot_dir = if multi {
                    root_backup.join(roo_host_backup_slot(&cfg, idx))
                } else {
                    root_backup.clone()
                };
                crate::platform::latest_backup_for(&cfg, &slot_dir)
                    .or_else(|| crate::platform::latest_backup_for(&cfg, &root_backup))
            })
            .max_by(|a, b| a.timestamp_label.cmp(&b.timestamp_label))
    }

    fn restore_backup(&self, paths: &PreenPaths) -> Result<PathBuf> {
        let targets = self.all_config_paths(paths);
        let root_backup = paths.agent_backup_dir(self.id());
        let multi = targets.len() > 1;
        let mut last_restored = None;
        for (idx, cfg) in targets.into_iter().enumerate() {
            let slot_dir = if multi {
                root_backup.join(roo_host_backup_slot(&cfg, idx))
            } else {
                root_backup.clone()
            };
            if crate::platform::latest_backup_for(&cfg, &slot_dir).is_some() {
                last_restored = Some(crate::platform::restore_latest_backup(&cfg, &slot_dir)?);
            } else if crate::platform::latest_backup_for(&cfg, &root_backup).is_some() {
                last_restored = Some(crate::platform::restore_latest_backup(&cfg, &root_backup)?);
            }
        }
        last_restored.ok_or_else(|| anyhow::anyhow!("未找到 Roo Code 配置文件的可用备份快照"))
    }
}

fn roo_host_backup_slot(cfg: &std::path::Path, idx: usize) -> String {
    let raw = cfg.to_string_lossy();
    for ide in super::json_util::IDE_EXTENSION_HOSTS {
        if raw.contains(&format!("/{ide}/")) || raw.contains(&format!("\\{ide}\\")) {
            return ide.to_ascii_lowercase().replace(' ', "-");
        }
    }
    format!("host-{idx}")
}
