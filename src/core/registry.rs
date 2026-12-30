//! Declarative `preen.toml` registry (including custom `[[skill_sources]]`) and `state.json`
//! v1/v2 ownership ledger persistence (`managed_skills`, `skill_mounts`, `managed_mcps`).

use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::PathBuf,
};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

use crate::{
    core::{
        model::{
            AgentId, ManagedMountRecord, McpServerEntry, MountPolicy, SkillEntry,
            SkillSourceDirConfig, SkillSourceDirKind, SkillTarget,
        },
        provider_quota::{ModelConfig, ProviderConfig, RoutingPolicyConfig},
        skill_catalog::{
            add_custom_skill_source, remove_custom_skill_source, resolve_custom_source_directories,
            set_custom_skill_source_enabled,
        },
        workflow::{ManagedWorkflowRecord, WorkflowRegistryEntry},
    },
    platform::{PreenPaths, acquire_exclusive_file_lock, atomic_write_secret_str},
};

/// Acquires an exclusive cross-process registry lock (`.preen-registry.lock`), reloads the
/// freshest `PreenConfig` and `OwnershipLedger`, executes `mutate_fn`, and atomically writes
/// both files back so concurrent CLI and GUI/tray operations never lose updates.
pub fn with_locked_registry_and_ledger<T>(
    paths: &PreenPaths,
    mutate_fn: impl FnOnce(&mut PreenConfig, &mut OwnershipLedger) -> Result<T>,
) -> Result<(T, PreenConfig, OwnershipLedger)> {
    let _guard = acquire_exclusive_file_lock(&paths.registry_lock_path())?;
    let mut cfg = PreenConfig::load_or_default(paths)?;
    let mut ledger = OwnershipLedger::load_or_default(paths)?;
    let out = mutate_fn(&mut cfg, &mut ledger)?;
    ledger.save_unlocked(paths)?;
    cfg.save_unlocked(paths)?;
    Ok((out, cfg, ledger))
}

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
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub skill_sources: Vec<SkillSourceDirConfig>,
    #[serde(default)]
    pub skills: BTreeMap<String, SkillEntry>,
    #[serde(default)]
    pub mcp_servers: BTreeMap<String, McpServerEntry>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub providers: BTreeMap<String, ProviderConfig>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub models: BTreeMap<String, ModelConfig>,
    #[serde(default, skip_serializing_if = "RoutingPolicyConfig::is_empty")]
    pub routing: RoutingPolicyConfig,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub workflows: BTreeMap<String, WorkflowRegistryEntry>,
}

impl Default for PreenConfig {
    fn default() -> Self {
        Self {
            version: 1,
            settings: PreenSettings::default(),
            skill_sources: Vec::new(),
            skills: BTreeMap::new(),
            mcp_servers: BTreeMap::new(),
            providers: BTreeMap::new(),
            models: BTreeMap::new(),
            routing: RoutingPolicyConfig::default(),
            workflows: BTreeMap::new(),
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
        for src in &mut cfg.skill_sources {
            src.max_depth = src.max_depth.clamp(1, 5);
        }
        Ok(cfg)
    }

    pub fn save(&self, paths: &PreenPaths) -> Result<()> {
        let _guard = acquire_exclusive_file_lock(&paths.registry_lock_path())?;
        self.save_unlocked(paths)
    }

    pub(crate) fn save_unlocked(&self, paths: &PreenPaths) -> Result<()> {
        let serialized = toml::to_string_pretty(self).context("序列化 preen.toml 失败")?;
        atomic_write_secret_str(&paths.preen_toml_path(), &serialized)
    }

    /// Registers a custom external Skill directory or project workspace in `skill_sources`.
    pub fn add_skill_source(
        &mut self,
        paths: &PreenPaths,
        raw_path: &str,
        label: Option<&str>,
        kind: SkillSourceDirKind,
        recursive: bool,
        max_depth: u8,
    ) -> Result<SkillSourceDirConfig> {
        add_custom_skill_source(
            paths,
            &mut self.skill_sources,
            raw_path,
            label,
            kind,
            recursive,
            max_depth,
        )
    }

    /// Enables or disables a configured custom Skill directory source by `source_id`.
    pub fn set_skill_source_enabled(
        &mut self,
        source_id: &str,
        enabled: bool,
    ) -> Result<SkillSourceDirConfig> {
        set_custom_skill_source_enabled(&mut self.skill_sources, source_id, enabled)
    }

    /// Removes a configured custom Skill directory source by `source_id`.
    pub fn remove_skill_source(&mut self, source_id: &str) -> Result<SkillSourceDirConfig> {
        remove_custom_skill_source(&mut self.skill_sources, source_id)
    }

    /// Returns resolved filesystem paths of all enabled custom skill directories (including
    /// expanded project workspace skill folders) for fingerprinting and watching.
    pub fn enabled_skill_source_paths(&self, paths: &PreenPaths) -> Vec<PathBuf> {
        resolve_custom_source_directories(paths, &self.skill_sources)
            .into_iter()
            .filter(|d| d.enabled)
            .map(|d| d.path)
            .collect()
    }
}

/// Ownership ledger (`~/.local/share/preen/state.json`) recording which Skill mounts and MCP
/// server keys were written by Preen in each target, guaranteeing non-destructive removal and
/// accurate drift tracking across v1 (`managed_skills`) and v2 (`skill_mounts`) schemas.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct OwnershipLedger {
    #[serde(default = "default_version")]
    pub version: u32,
    #[serde(default)]
    pub managed_skills: BTreeMap<AgentId, BTreeSet<String>>,
    /// v2 mount ledger keyed by `SkillTarget::ledger_key()` (`"universal"` | agent id) ->
    /// `skill_id` -> `ManagedMountRecord`.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub skill_mounts: BTreeMap<String, BTreeMap<String, ManagedMountRecord>>,
    #[serde(default)]
    pub managed_mcps: BTreeMap<AgentId, BTreeSet<String>>,
    /// Compiled workflow trigger artifacts owned by Preen per host client (`agent` -> `workflow_id`).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub managed_workflows: BTreeMap<AgentId, BTreeMap<String, ManagedWorkflowRecord>>,
}

impl Default for OwnershipLedger {
    fn default() -> Self {
        Self {
            version: 2,
            managed_skills: BTreeMap::new(),
            skill_mounts: BTreeMap::new(),
            managed_mcps: BTreeMap::new(),
            managed_workflows: BTreeMap::new(),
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
        let mut ledger: Self = serde_json::from_str(&raw)
            .with_context(|| format!("解析 state.json 失败：{}", path.display()))?;
        ledger.normalize_v1_v2();
        Ok(ledger)
    }

    pub fn save(&self, paths: &PreenPaths) -> Result<()> {
        let _guard = acquire_exclusive_file_lock(&paths.registry_lock_path())?;
        self.save_unlocked(paths)
    }

    pub(crate) fn save_unlocked(&self, paths: &PreenPaths) -> Result<()> {
        let mut copy = self.clone();
        copy.normalize_v1_v2();
        if !copy.skill_mounts.is_empty() && copy.version < 2 {
            copy.version = 2;
        }
        let mut json = serde_json::to_string_pretty(&copy).context("序列化 state.json 失败")?;
        json.push('\n');
        atomic_write_secret_str(&paths.state_json_path(), &json)
    }

    /// Keeps v1 `managed_skills` synchronized with any Agent targets recorded in v2 `skill_mounts`.
    fn normalize_v1_v2(&mut self) {
        let agent_entries: Vec<(AgentId, String)> = self
            .skill_mounts
            .iter()
            .filter_map(|(target_key, mounts)| {
                let agent = target_key.parse::<AgentId>().ok()?;
                Some(
                    mounts
                        .keys()
                        .map(move |skill_id| (agent, skill_id.clone()))
                        .collect::<Vec<_>>(),
                )
            })
            .flatten()
            .collect();
        for (agent, skill_id) in agent_entries {
            self.managed_skills
                .entry(agent)
                .or_default()
                .insert(skill_id);
        }
    }

    /// Returns `true` if `skill_id` on `agent` is owned in either v1 `managed_skills` or v2
    /// `skill_mounts`.
    pub fn owns_skill(&self, agent: AgentId, skill_id: &str) -> bool {
        self.owns_skill_target(SkillTarget::Agent(agent), skill_id)
    }

    /// Returns `true` if `skill_id` on `target` (`Universal` or `Agent`) is owned by Preen.
    pub fn owns_skill_target(&self, target: SkillTarget, skill_id: &str) -> bool {
        if self.skill_mount_for(target, skill_id).is_some() {
            return true;
        }
        match target {
            SkillTarget::Agent(agent) => self
                .managed_skills
                .get(&agent)
                .is_some_and(|set| set.contains(skill_id)),
            SkillTarget::Universal => false,
        }
    }

    pub fn record_skill(&mut self, agent: AgentId, skill_id: impl Into<String>) {
        self.managed_skills
            .entry(agent)
            .or_default()
            .insert(skill_id.into());
    }

    pub fn unrecord_skill(&mut self, agent: AgentId, skill_id: &str) {
        self.remove_skill_mount(SkillTarget::Agent(agent), skill_id);
    }

    /// Records a v2 `ManagedMountRecord` for `(target, skill_id)` and keeps v1 `managed_skills`
    /// in sync for `SkillTarget::Agent`.
    pub fn record_skill_mount(
        &mut self,
        target: SkillTarget,
        skill_id: &str,
        record: ManagedMountRecord,
    ) {
        let key = target.ledger_key();
        self.skill_mounts
            .entry(key)
            .or_default()
            .insert(skill_id.to_string(), record);
        if let SkillTarget::Agent(agent) = target {
            self.managed_skills
                .entry(agent)
                .or_default()
                .insert(skill_id.to_string());
        }
        if self.version < 2 {
            self.version = 2;
        }
    }

    /// Removes `(target, skill_id)` from both v2 `skill_mounts` and v1 `managed_skills`.
    pub fn remove_skill_mount(&mut self, target: SkillTarget, skill_id: &str) {
        let key = target.ledger_key();
        if let Some(mounts) = self.skill_mounts.get_mut(&key) {
            mounts.remove(skill_id);
            if mounts.is_empty() {
                self.skill_mounts.remove(&key);
            }
        }
        if let SkillTarget::Agent(agent) = target
            && let Some(set) = self.managed_skills.get_mut(&agent)
        {
            set.remove(skill_id);
            if set.is_empty() {
                self.managed_skills.remove(&agent);
            }
        }
    }

    /// Looks up the detailed v2 `ManagedMountRecord` for `(target, skill_id)`, if present.
    pub fn skill_mount_for(
        &self,
        target: SkillTarget,
        skill_id: &str,
    ) -> Option<&ManagedMountRecord> {
        self.skill_mounts
            .get(&target.ledger_key())
            .and_then(|mounts| mounts.get(skill_id))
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{core::model::SkillSource, platform::AppliedMountKind};
    use chrono::Utc;
    use tempfile::TempDir;

    #[test]
    fn loads_legacy_execution_fields_without_exposing_runtime_backend() {
        let tmp = TempDir::new().expect("tempdir");
        let paths = PreenPaths::for_root(tmp.path());
        paths.ensure_base_dirs().unwrap();
        fs::write(
            paths.preen_toml_path(),
            r#"
version = 1
[routing]
backend = "direct-cli"
bridge_command_template = "legacy --prompt {prompt_file}"
[routing.roles.code]
description = "Code"
"#,
        )
        .unwrap();
        let cfg = PreenConfig::load_or_default(&paths).unwrap();
        assert!(cfg.routing.roles.contains_key("code"));
        let saved = toml::to_string(&cfg).unwrap();
        assert!(!saved.contains("backend"));
        assert!(!saved.contains("bridge_command_template"));
    }

    #[test]
    fn loads_legacy_v1_preen_toml_and_roundtrips_skill_sources() {
        let tmp = TempDir::new().expect("tempdir");
        let paths = PreenPaths::for_root(tmp.path());
        paths.ensure_base_dirs().unwrap();

        // Legacy v1 preen.toml without `skill_sources` or `universal`
        let legacy_toml = r#"version = 1

[skills.rust-audit]
source = { kind = "local", path = "skills/rust-audit" }
agents = ["claude-code", "codex"]
tags = ["rust"]
"#;
        fs::write(paths.preen_toml_path(), legacy_toml).unwrap();

        let mut cfg = PreenConfig::load_or_default(&paths).unwrap();
        assert!(cfg.skill_sources.is_empty());
        let entry = cfg.skills.get("rust-audit").expect("rust-audit");
        assert!(!entry.universal);

        // Register a custom directory and an ExternalDir skill, then save & reload
        let hub = paths.home_dir.join(".skillshub");
        fs::create_dir_all(&hub).unwrap();
        let added = cfg
            .add_skill_source(
                &paths,
                "~/.skillshub",
                Some("My Hub"),
                SkillSourceDirKind::Directory,
                true,
                3,
            )
            .unwrap();
        assert_eq!(added.id, "my-hub");
        assert_eq!(cfg.enabled_skill_source_paths(&paths), vec![hub.clone()]);

        cfg.skills.insert(
            "hub-skill".to_string(),
            SkillEntry {
                source: SkillSource::ExternalDir {
                    source_id: added.id.clone(),
                    rel_path: "hub-skill".to_string(),
                },
                agents: BTreeSet::new(),
                universal: true,
                tags: vec!["shared".into()],
                description: Some("External hub skill".into()),
            },
        );
        cfg.save(&paths).unwrap();

        let reloaded = PreenConfig::load_or_default(&paths).unwrap();
        assert_eq!(reloaded.skill_sources.len(), 1);
        assert_eq!(reloaded.skill_sources[0].id, "my-hub");
        assert!(reloaded.skill_sources[0].recursive);
        let hub_entry = reloaded.skills.get("hub-skill").unwrap();
        assert!(hub_entry.universal);
        assert!(hub_entry.source.is_external_dir());

        cfg.set_skill_source_enabled("my-hub", false).unwrap();
        assert!(cfg.enabled_skill_source_paths(&paths).is_empty());
        cfg.remove_skill_source("my-hub").unwrap();
        assert!(cfg.skill_sources.is_empty());
    }

    #[test]
    fn migrates_v1_ownership_ledger_seamlessly_to_v2_skill_mounts() {
        let tmp = TempDir::new().expect("tempdir");
        let paths = PreenPaths::for_root(tmp.path());
        paths.ensure_base_dirs().unwrap();

        // Seed legacy v1 state.json (no `skill_mounts` field)
        let v1_json = r#"{
  "version": 1,
  "managed_skills": {
    "claude-code": ["legacy-skill"]
  },
  "managed_mcps": {
    "codex": ["fs"]
  }
}
"#;
        fs::write(paths.state_json_path(), v1_json).unwrap();

        let mut ledger = OwnershipLedger::load_or_default(&paths).unwrap();
        assert!(ledger.owns_skill(AgentId::ClaudeCode, "legacy-skill"));
        assert!(ledger.owns_skill_target(SkillTarget::Agent(AgentId::ClaudeCode), "legacy-skill"));
        assert!(
            ledger
                .skill_mount_for(SkillTarget::Agent(AgentId::ClaudeCode), "legacy-skill")
                .is_none()
        );
        assert!(ledger.owns_mcp(AgentId::Codex, "fs"));

        // Record v2 mount on Universal and Codex
        let rec = ManagedMountRecord {
            mount_kind: AppliedMountKind::Symlink,
            source_dir: paths.skills_store_dir().join("shared-skill"),
            content_hash: "abc123".to_string(),
            updated_at: Utc::now(),
        };
        ledger.record_skill_mount(SkillTarget::Universal, "shared-skill", rec.clone());
        ledger.record_skill_mount(
            SkillTarget::Agent(AgentId::Codex),
            "shared-skill",
            rec.clone(),
        );
        assert_eq!(ledger.version, 2);
        assert!(ledger.owns_skill_target(SkillTarget::Universal, "shared-skill"));
        assert!(ledger.owns_skill(AgentId::Codex, "shared-skill"));
        assert_eq!(
            ledger.skill_mount_for(SkillTarget::Universal, "shared-skill"),
            Some(&rec)
        );

        ledger.save(&paths).unwrap();
        let reloaded = OwnershipLedger::load_or_default(&paths).unwrap();
        assert_eq!(reloaded.version, 2);
        assert!(reloaded.owns_skill(AgentId::ClaudeCode, "legacy-skill"));
        assert!(reloaded.owns_skill(AgentId::Codex, "shared-skill"));
        assert!(reloaded.owns_skill_target(SkillTarget::Universal, "shared-skill"));

        // Removing via v1 or v2 removes from both maps cleanly
        let mut mutable = reloaded;
        mutable.unrecord_skill(AgentId::Codex, "shared-skill");
        assert!(!mutable.owns_skill(AgentId::Codex, "shared-skill"));
        assert!(
            mutable
                .skill_mount_for(SkillTarget::Agent(AgentId::Codex), "shared-skill")
                .is_none()
        );

        mutable.remove_skill_mount(SkillTarget::Universal, "shared-skill");
        assert!(!mutable.owns_skill_target(SkillTarget::Universal, "shared-skill"));
    }

    #[test]
    fn with_locked_registry_and_ledger_serializes_concurrent_mutations_without_data_loss() {
        use std::sync::Arc;
        use std::thread;

        let tmp = TempDir::new().expect("tempdir");
        let paths = Arc::new(PreenPaths::for_root(tmp.path()));
        paths.ensure_base_dirs().unwrap();

        let mut handles = Vec::new();
        for idx in 0..8 {
            let paths = Arc::clone(&paths);
            handles.push(thread::spawn(move || {
                let slug = format!("skill-{idx}");
                with_locked_registry_and_ledger(&paths, |cfg, ledger| {
                    let mut agents = BTreeSet::new();
                    agents.insert(AgentId::Codex);
                    cfg.skills.insert(
                        slug.clone(),
                        SkillEntry {
                            source: SkillSource::Local {
                                path: format!("~/.agents/skills/{slug}"),
                            },
                            agents,
                            universal: false,
                            tags: Vec::new(),
                            description: None,
                        },
                    );
                    ledger.record_skill(AgentId::Codex, &slug);
                    Ok(())
                })
                .unwrap();
            }));
        }
        for h in handles {
            h.join().unwrap();
        }

        let cfg = PreenConfig::load_or_default(&paths).unwrap();
        let ledger = OwnershipLedger::load_or_default(&paths).unwrap();
        for idx in 0..8 {
            let slug = format!("skill-{idx}");
            assert!(
                cfg.skills
                    .get(&slug)
                    .is_some_and(|e| e.agents.contains(&AgentId::Codex))
            );
            assert!(ledger.owns_skill(AgentId::Codex, &slug));
        }

        // Verify same-thread re-entrant `cfg.save` / `ledger.save` inside `with_locked_registry_and_ledger`
        // (as performed by `execute_auto_configure` / `auto_configure_or_sync_all` / `scan_host_agents`)
        // never self-deadlocks!
        with_locked_registry_and_ledger(&paths, |cfg, ledger| {
            ledger.record_skill(AgentId::ClaudeCode, "reentrant-skill");
            ledger.save(&paths)?;
            cfg.save(&paths)?;
            Ok(())
        })
        .unwrap();
        let reloaded_ledger = OwnershipLedger::load_or_default(&paths).unwrap();
        assert!(reloaded_ledger.owns_skill(AgentId::ClaudeCode, "reentrant-skill"));
    }

    #[test]
    fn preen_config_agent_args_toml_keys_and_legacy_compat() {
        use crate::core::agent_manager::ManagedAgentId;

        let tmp = TempDir::new().expect("tempdir");
        let paths = PreenPaths::for_root(tmp.path());
        paths.ensure_base_dirs().unwrap();

        let legacy = PreenConfig::load_or_default(&paths).unwrap();
        assert!(legacy.routing.agent_args.is_empty());

        let mut cfg = PreenConfig::default();
        cfg.routing
            .set_agent_args(
                ManagedAgentId::KimiCli,
                vec!["--auto".to_string(), "a b".to_string()],
            )
            .unwrap();
        cfg.save(&paths).unwrap();

        let raw = fs::read_to_string(paths.preen_toml_path()).unwrap();
        assert!(raw.contains("[routing.agent_args]"), "{raw}");
        let value: toml::Value = toml::from_str(&raw).unwrap();
        assert_eq!(
            value["routing"]["agent_args"]["kimi-cli"][0].as_str(),
            Some("--auto")
        );

        let reloaded = PreenConfig::load_or_default(&paths).unwrap();
        assert_eq!(reloaded.routing, cfg.routing);
        assert!(!reloaded.routing.is_empty());

        cfg.routing
            .set_agent_args(ManagedAgentId::KimiCli, Vec::new())
            .unwrap();
        cfg.save(&paths).unwrap();
        let raw_cleared = fs::read_to_string(paths.preen_toml_path()).unwrap();
        assert!(!raw_cleared.contains("agent_args"), "{raw_cleared}");
        assert!(!raw_cleared.contains("[routing]"), "{raw_cleared}");
        assert!(
            PreenConfig::load_or_default(&paths)
                .unwrap()
                .routing
                .is_empty()
        );
    }
}
