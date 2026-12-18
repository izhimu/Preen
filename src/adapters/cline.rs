//! Cline adapter covering VS Code-family IDE `globalStorage/saoudrizwan.claude-dev/settings/cline_mcp_settings.json`
//! (VS Code, VS Code Insiders, Cursor, Windsurf, VSCodium, Trae), Cline CLI
//! (`~/.cline/data/settings/cline_mcp_settings.json` / `$CLINE_MCP_SETTINGS_PATH`), and `~/.cline/skills/`.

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

pub struct ClineAdapter;

const CLINE_EXT_ID: &str = "saoudrizwan.claude-dev";
const CLINE_REL_CFG: &str = "settings/cline_mcp_settings.json";

const CLINE_SCHEMA: JsonMcpSchema = JsonMcpSchema {
    root_key: "mcpServers",
    env_syntax: EnvVarSyntax::DollarEnvBrace,
    prefer_gemini_http_url: false,
    accept_zed_nested_command: false,
    disabled_style: DisabledFieldStyle::DisabledBool,
    write_style: JsonTransportWriteStyle::Cline,
};

impl ClineAdapter {
    fn cli_config_path(paths: &PreenPaths) -> PathBuf {
        paths
            .env_override("CLINE_MCP_SETTINGS_PATH")
            .map(PathBuf::from)
            .unwrap_or_else(|| {
                paths
                    .home_dir
                    .join(".cline")
                    .join("data")
                    .join("settings")
                    .join("cline_mcp_settings.json")
            })
    }

    fn default_vscode_config(paths: &PreenPaths) -> PathBuf {
        ide_extension_config_path(paths, "Code", CLINE_EXT_ID, CLINE_REL_CFG)
    }
}

impl AgentAdapter for ClineAdapter {
    fn id(&self) -> AgentId {
        AgentId::Cline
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
        let mut found = detected_ide_extension_configs(paths, CLINE_EXT_ID, CLINE_REL_CFG);
        let cli_cfg = Self::cli_config_path(paths);
        let has_cli = paths.env_override("CLINE_MCP_SETTINGS_PATH").is_some()
            || cli_cfg.exists()
            || paths.home_dir.join(".cline").join("data").exists();
        if has_cli && !found.contains(&cli_cfg) {
            found.push(cli_cfg);
        }
        if found.is_empty() {
            found.push(Self::default_vscode_config(paths));
        }
        found
    }

    fn skills_dir(&self, paths: &PreenPaths) -> Option<PathBuf> {
        Some(paths.home_dir.join(".cline").join("skills"))
    }

    fn project_skills_rel_dir(&self) -> Option<&'static str> {
        Some(".cline/skills")
    }

    fn detection_status(&self, paths: &PreenPaths) -> DetectionStatus {
        let all = self.all_config_paths(paths);
        let configured =
            all.iter().any(|p| p.exists()) || paths.home_dir.join(".cline").join("skills").exists();
        let sandbox_installed = !detected_ide_extension_configs(paths, CLINE_EXT_ID, CLINE_REL_CFG)
            .is_empty()
            || paths.home_dir.join(".cline").exists();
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
            for (k, v) in read_json_mcp_servers_with_schema(&cfg, &CLINE_SCHEMA)? {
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
                root_backup.join(host_backup_slot(&cfg, idx))
            } else {
                root_backup.clone()
            };
            mutate_json_mcp_server_with_schema(
                &cfg,
                &slot_dir,
                backup_retention,
                server_id,
                entry,
                &CLINE_SCHEMA,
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
                    root_backup.join(host_backup_slot(&cfg, idx))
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
                root_backup.join(host_backup_slot(&cfg, idx))
            } else {
                root_backup.clone()
            };
            if crate::platform::latest_backup_for(&cfg, &slot_dir).is_some() {
                last_restored = Some(crate::platform::restore_latest_backup(&cfg, &slot_dir)?);
            } else if crate::platform::latest_backup_for(&cfg, &root_backup).is_some() {
                last_restored = Some(crate::platform::restore_latest_backup(&cfg, &root_backup)?);
            }
        }
        last_restored.ok_or_else(|| anyhow::anyhow!("未找到 Cline 配置文件的可用备份快照"))
    }
}

fn host_backup_slot(cfg: &std::path::Path, idx: usize) -> String {
    let raw = cfg.to_string_lossy();
    for ide in super::json_util::IDE_EXTENSION_HOSTS {
        if raw.contains(&format!("/{ide}/")) || raw.contains(&format!("\\{ide}\\")) {
            return ide.to_ascii_lowercase().replace(' ', "-");
        }
    }
    if raw.contains(".cline") {
        return "cline-cli".to_string();
    }
    format!("host-{idx}")
}
