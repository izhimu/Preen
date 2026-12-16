//! Declarative `preen.toml` registry and `state.json` ownership ledger persistence.

use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

use crate::{
    core::model::{AgentId, McpServerEntry, MountPolicy, SkillEntry},
    platform::{PreenPaths, atomic_write_str},
};

pub const DEFAULT_BACKUP_RETENTION: usize = 10;

fn default_version() -> u32 {
    1
}

fn default_backup_retention() -> usize {
    DEFAULT_BACKUP_RETENTION
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct PreenSettings {
    #[serde(default)]
    pub mount_policy: MountPolicy,
    #[serde(default = "default_backup_retention")]
    pub backup_retention: usize,
}

impl Default for PreenSettings {
    fn default() -> Self {
        Self {
            mount_policy: MountPolicy::SymlinkPreferred,
            backup_retention: DEFAULT_BACKUP_RETENTION,
        }
    }
}

/// Main declarative Preen registry (`~/.config/preen/preen.toml`).
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct PreenConfig {
    #[serde(default = "default_version")]
    pub version: u32,
    #[serde(default)]
    pub settings: PreenSettings,
    #[serde(default)]
    pub skills: BTreeMap<String, SkillEntry>,
    #[serde(default)]
    pub mcp_servers: BTreeMap<String, McpServerEntry>,
}

impl Default for PreenConfig {
    fn default() -> Self {
        Self {
            version: 1,
            settings: PreenSettings::default(),
            skills: BTreeMap::new(),
            mcp_servers: BTreeMap::new(),
        }
    }
}

impl PreenConfig {
    pub fn load_or_default(paths: &PreenPaths) -> Result<Self> {
        let path = paths.preen_toml_path();
        if !path.exists() {
            return Ok(Self::default());
        }
        let raw = fs::read_to_string(&path)
            .with_context(|| format!("读取主配置失败：{}", path.display()))?;
        let mut cfg: Self = toml::from_str(&raw)
            .with_context(|| format!("解析 preen.toml 失败：{}", path.display()))?;
        cfg.settings.backup_retention = cfg.settings.backup_retention.clamp(1, 50);
        Ok(cfg)
    }

    pub fn save(&self, paths: &PreenPaths) -> Result<()> {
        paths.ensure_base_dirs()?;
        let serialized = toml::to_string_pretty(self).context("序列化 preen.toml 失败")?;
        atomic_write_str(&paths.preen_toml_path(), &serialized)
    }
}

/// Ownership ledger (`~/.local/share/preen/state.json`) recording which Skill directory names
/// and MCP server keys were written by Preen in each Agent, guaranteeing non-destructive removal.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct OwnershipLedger {
    #[serde(default = "default_version")]
    pub version: u32,
    #[serde(default)]
    pub managed_skills: BTreeMap<AgentId, BTreeSet<String>>,
    #[serde(default)]
    pub managed_mcps: BTreeMap<AgentId, BTreeSet<String>>,
}

impl Default for OwnershipLedger {
    fn default() -> Self {
        Self {
            version: 1,
            managed_skills: BTreeMap::new(),
            managed_mcps: BTreeMap::new(),
        }
    }
}

impl OwnershipLedger {
    pub fn load_or_default(paths: &PreenPaths) -> Result<Self> {
        let path = paths.state_json_path();
        if !path.exists() {
            return Ok(Self::default());
        }
        let raw = fs::read_to_string(&path)
            .with_context(|| format!("读取托管账本失败：{}", path.display()))?;
        serde_json::from_str(&raw)
            .with_context(|| format!("解析 state.json 失败：{}", path.display()))
    }

    pub fn save(&self, paths: &PreenPaths) -> Result<()> {
        paths.ensure_base_dirs()?;
        let mut json = serde_json::to_string_pretty(self).context("序列化 state.json 失败")?;
        json.push('\n');
        atomic_write_str(&paths.state_json_path(), &json)
    }

    pub fn owns_skill(&self, agent: AgentId, skill_id: &str) -> bool {
        self.managed_skills
            .get(&agent)
            .is_some_and(|set| set.contains(skill_id))
    }

    pub fn record_skill(&mut self, agent: AgentId, skill_id: impl Into<String>) {
        self.managed_skills
            .entry(agent)
            .or_default()
            .insert(skill_id.into());
    }

    pub fn unrecord_skill(&mut self, agent: AgentId, skill_id: &str) {
        if let Some(set) = self.managed_skills.get_mut(&agent) {
            set.remove(skill_id);
        }
    }

    pub fn owns_mcp(&self, agent: AgentId, mcp_id: &str) -> bool {
        self.managed_mcps
            .get(&agent)
            .is_some_and(|set| set.contains(mcp_id))
    }

    pub fn record_mcp(&mut self, agent: AgentId, mcp_id: impl Into<String>) {
        self.managed_mcps
            .entry(agent)
            .or_default()
            .insert(mcp_id.into());
    }

    pub fn unrecord_mcp(&mut self, agent: AgentId, mcp_id: &str) {
        if let Some(set) = self.managed_mcps.get_mut(&agent) {
            set.remove(mcp_id);
        }
    }
}
